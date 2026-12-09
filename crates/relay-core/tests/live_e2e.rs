use relay_core::config::{AppConfig, GAME_SOCKS_SHIM_PORT};
use relay_core::doh::DohResolver;
use relay_core::gametunnel::{build_singbox_config, resolve_game_binaries};
use relay_core::pipe::default_physical_interface;
use relay_core::platform::apps::list_running_apps;
use relay_core::server::ProxyServer;
use std::process::Command;
use std::time::{Duration, Instant};

#[allow(deprecated)]
fn init_crypto() {
    let _ = rustls::crypto::ring::default_provider().install_default();
}

#[tokio::test]
async fn live_doh_resolves_discord_and_roblox() {
    init_crypto();
    let resolver = DohResolver::new(true, true);

    let discord_ips = resolver.resolve_all("discord.com").await;
    assert!(!discord_ips.is_empty(), "DoH failed to resolve discord.com");
    let roblox_ips = resolver.resolve_all("www.roblox.com").await;
    assert!(!roblox_ips.is_empty(), "DoH failed to resolve www.roblox.com");
    assert!(resolver.hits() >= 2);
    println!(
        "[LIVE DoH OK] discord.com={:?} roblox.com={:?} hits={}",
        discord_ips,
        roblox_ips,
        resolver.hits()
    );
}

#[tokio::test]
async fn live_proxy_bypasses_dpi_for_discord_and_roblox_cold_and_warm() {
    init_crypto();

    let mut cfg = AppConfig::default();
    cfg.port = 0;
    cfg.doh_enabled = true;
    cfg.ipv6_happy_eyeballs = true;

    let srv = ProxyServer::new(&cfg, false);
    let port = srv.clone().start_and_serve().await.expect("start proxy");
    tokio::time::sleep(Duration::from_millis(150)).await;
    println!("[LIVE PROXY] Listening on 127.0.0.1:{port}");

    let direct = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(5))
        .build()
        .unwrap();

    let health = direct
        .get(format!("http://127.0.0.1:{port}/health"))
        .send()
        .await
        .expect("/health failed");
    assert!(health.status().is_success());

    let pac_text = direct
        .get(format!("http://127.0.0.1:{port}/proxy.pac"))
        .send()
        .await
        .expect("/proxy.pac failed")
        .text()
        .await
        .unwrap();
    assert!(pac_text.contains(&format!("PROXY 127.0.0.1:{port}")));
    assert!(!pac_text.contains("isInNet"));

    let proxied = reqwest::Client::builder()
        .proxy(reqwest::Proxy::all(format!("http://127.0.0.1:{port}")).unwrap())
        .connect_timeout(Duration::from_secs(8))
        .timeout(Duration::from_secs(12))
        .user_agent("Relay-E2E/3.0")
        .build()
        .unwrap();

    // Cold hit Discord
    let t0 = Instant::now();
    let discord_resp = proxied
        .get("https://discord.com/api/v10/gateway")
        .send()
        .await
        .expect("Discord cold request failed");
    let code = discord_resp.status().as_u16();
    let body = discord_resp.text().await.unwrap_or_default();
    let cold_dc_ms = t0.elapsed().as_millis();
    println!("[LIVE DISCORD COLD] HTTP {code} in {cold_dc_ms}ms body={body}");
    assert_eq!(code, 200);
    assert!(body.contains("gateway.discord.gg"));

    // Warm hit Discord (new TCP/TLS connection using cached DoH + cached tcp_frag!)
    let proxied2 = reqwest::Client::builder()
        .proxy(reqwest::Proxy::all(format!("http://127.0.0.1:{port}")).unwrap())
        .connect_timeout(Duration::from_secs(8))
        .timeout(Duration::from_secs(12))
        .build()
        .unwrap();
    let t_warm = Instant::now();
    let dc_warm = proxied2
        .get("https://discord.com/api/v10/gateway")
        .send()
        .await
        .expect("Discord warm request failed");
    println!(
        "[LIVE DISCORD WARM] HTTP {} in {}ms",
        dc_warm.status().as_u16(),
        t_warm.elapsed().as_millis()
    );
    assert_eq!(dc_warm.status().as_u16(), 200);

    // Roblox
    let t1 = Instant::now();
    let roblox_resp = proxied
        .get("https://www.roblox.com/")
        .send()
        .await
        .expect("Roblox request failed");
    let rb_code = roblox_resp.status().as_u16();
    println!("[LIVE ROBLOX] HTTP {rb_code} in {}ms", t1.elapsed().as_millis());
    assert!(rb_code < 500);

    let snap = srv.snapshot();
    println!(
        "[LIVE TELEMETRY] total={} tcp_frag={} tls_record={} tunnel={} direct={} down={}B up={}B",
        snap.total_connections,
        snap.tcp_frag_count,
        snap.tls_record_count,
        snap.tunnel_count,
        snap.direct_count,
        snap.bytes_down,
        snap.bytes_up
    );
    assert!(snap.total_connections >= 3);
    assert!(snap.bytes_down > 100);
    srv.stop();
}

#[test]
fn live_singbox_v112_config_passes_real_singbox_check() {
    let manifest_dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let repo_root = manifest_dir.parent().unwrap().parent().unwrap();
    let Some((sb_exe, _)) = resolve_game_binaries(repo_root) else {
        eprintln!("[SING-BOX CHECK] Skipped: bin/sing-box.exe not present in this checkout.");
        return;
    };

    let dir = tempfile::tempdir().unwrap();
    let cfg_path = dir.path().join("singbox-check.json");
    let cfg = build_singbox_config(
        &["RobloxPlayerBeta.exe".to_string(), "Discord.exe".to_string()],
        GAME_SOCKS_SHIM_PORT,
    );
    std::fs::write(&cfg_path, serde_json::to_string_pretty(&cfg).unwrap()).unwrap();

    let out = Command::new(&sb_exe)
        .args(["check", "-c", &cfg_path.to_string_lossy()])
        .output()
        .expect("run sing-box check");
    let stderr = String::from_utf8_lossy(&out.stderr);
    println!("[SING-BOX CHECK] status={} stderr={}", out.status, stderr.trim());
    assert!(
        out.status.success(),
        "sing-box.exe rejected generated config: {stderr}"
    );
}

#[test]
fn live_win32_physical_nic_and_running_apps() {
    let (if_idx, gw) = default_physical_interface();
    println!("[LIVE NIC] if_index={:?} gateway={:?}", if_idx, gw);
    assert!(if_idx.is_some(), "Should detect physical Windows NIC");

    let t0 = Instant::now();
    let apps = list_running_apps();
    println!(
        "[LIVE APPS] {} visible apps enumerated in {}ms",
        apps.len(),
        t0.elapsed().as_millis()
    );
    assert!(t0.elapsed().as_millis() < 200);
}

#[tokio::test]
#[ignore]
async fn live_roblox_4x_f5_stress_with_tunnel() {
    init_crypto();

    let mut cfg = AppConfig::default();
    cfg.port = 0;
    cfg.doh_enabled = true;
    cfg.ipv6_happy_eyeballs = true;

    let srv = ProxyServer::new(&cfg, true);
    let port = srv.clone().start_and_serve().await.expect("start proxy");
    for _ in 0..20 {
        if srv.snapshot().tunnel_ready {
            break;
        }
        tokio::time::sleep(Duration::from_millis(300)).await;
    }
    srv.flush_caches(false);
    println!(
        "[STRESS] Proxy 127.0.0.1:{port} tunnel_ready={}",
        srv.snapshot().tunnel_ready
    );

    let urls = [
        "https://www.roblox.com/",
        "https://apis.roblox.com/",
        "https://presence.roblox.com/",
        "https://friends.roblox.com/",
        "https://thumbnails.roblox.com/",
    ];

    let mut prev_tcp = 0u64;
    let mut prev_tun = 0u64;
    for round in 1..=4 {
        let mut handles = Vec::new();
        for &u in &urls {
            let p = port;
            handles.push(tokio::spawn(async move {
                let client = reqwest::Client::builder()
                    .proxy(reqwest::Proxy::all(format!("http://127.0.0.1:{p}")).unwrap())
                    .connect_timeout(Duration::from_secs(8))
                    .timeout(Duration::from_secs(10))
                    .build()
                    .unwrap();
                let t0 = Instant::now();
                let res = client.get(u).send().await;
                let ms = t0.elapsed().as_millis();
                match res {
                    Ok(r) => Ok((u, r.status().as_u16(), ms)),
                    Err(e) => Err((u, e.to_string(), ms)),
                }
            }));
        }
        println!("--- F5 ROUND {round} ---");
        for h in handles {
            match h.await.unwrap() {
                Ok((u, code, ms)) => println!("  [OK]  {u:<32} HTTP {code} in {ms}ms"),
                Err((u, e, ms)) => panic!("Round {round} FAILED {u} in {ms}ms: {e}"),
            }
        }
        let s = srv.snapshot();
        println!(
            "  => round delta: tcp_frag=+{} tunnel=+{}",
            s.tcp_frag_count - prev_tcp,
            s.tunnel_count - prev_tun
        );
        prev_tcp = s.tcp_frag_count;
        prev_tun = s.tunnel_count;
        tokio::time::sleep(Duration::from_millis(800)).await;
    }

    let snap = srv.snapshot();
    println!(
        "[STRESS SUMMARY] total={} tcp_frag={} tls={} tunnel={} direct={}",
        snap.total_connections,
        snap.tcp_frag_count,
        snap.tls_record_count,
        snap.tunnel_count,
        snap.direct_count
    );
    srv.stop();
}
