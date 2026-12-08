use crate::config::{
    default_data_dir, normalize_app_names, DEFAULT_GAME_APPS, GAME_CONTROL_PORT,
    GAME_SOCKS_SHIM_PORT, GAME_TUNNEL_PORT, TUNNEL_PORT,
};
use crate::tunnel::MasqueTunnel;
use serde_json::{json, Value};
use std::fs;
use std::io;
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream, UdpSocket};
use tokio::sync::watch;

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Networks that must NEVER be captured by the Wintun default route:
/// - Loopback & RFC1918 LAN (prevents router/Kaspersky/local loops)
/// - Cloudflare MASQUE endpoints (162.159.192.0/21)
/// - Public DoH resolvers (1.1.1.1, 8.8.8.8, 9.9.9.9 etc.)
const TUN_EXCLUDE_CIDRS: &[&str] = &[
    "127.0.0.0/8",
    "10.0.0.0/8",
    "172.16.0.0/12",
    "192.168.0.0/16",
    "169.254.0.0/16",
    "162.159.192.0/21",
    "1.1.1.1/32",
    "1.0.0.1/32",
    "8.8.8.8/32",
    "8.8.4.4/32",
    "9.9.9.9/32",
    "9.9.9.10/32",
    "149.112.112.112/32",
];

const SELF_PROCESSES: &[&str] = &["usque.exe", "Relay.exe", "sing-box.exe"];

/// Locates `(sing-box.exe, wintun.dll)` in `bin/`, beside exe, repo root, or `data_dir`.
pub fn resolve_game_binaries(data_dir: &Path) -> Option<(PathBuf, PathBuf)> {
    let mut dirs = Vec::new();
    if let Ok(exe) = std::env::current_exe() {
        if let Some(d) = exe.parent() {
            dirs.push(d.join("bin"));
            dirs.push(d.to_path_buf());
            if let Some(p) = d.parent() {
                dirs.push(p.join("bin"));
            }
        }
    }
    if let Ok(cwd) = std::env::current_dir() {
        dirs.push(cwd.join("bin"));
        dirs.push(cwd);
    }
    dirs.push(data_dir.join("bin"));
    dirs.push(data_dir.to_path_buf());

    for dir in dirs {
        let sb = dir.join("sing-box.exe");
        let wt = dir.join("wintun.dll");
        if sb.is_file() && wt.is_file() {
            return Some((sb, wt));
        }
    }
    None
}

/// Builds a sing-box v1.12+ split-tunnel config routing ONLY listed apps via MASQUE SOCKS5
/// while excluding loopback/LAN/Cloudflare MASQUE/DoH CIDRs and Relay's own binaries.
pub fn build_singbox_config(apps: &[String], socks_port: u16) -> Value {
    let mut clean_apps = normalize_app_names(apps);
    if clean_apps.is_empty() {
        clean_apps = DEFAULT_GAME_APPS.iter().map(|s| (*s).to_string()).collect();
    }

    json!({
        "log": {
            "level": "warn",
            "timestamp": true
        },
        "dns": {
            "servers": [
                {
                    "tag": "doh",
                    "type": "https",
                    "server": "1.1.1.1",
                    "server_port": 443,
                    "path": "/dns-query",
                    "tls": {
                        "enabled": true,
                        "server_name": "cloudflare-dns.com"
                    }
                },
                {
                    "tag": "local",
                    "type": "local"
                }
            ],
            "rules": [
                {
                    "process_name": SELF_PROCESSES,
                    "server": "local"
                },
                {
                    "process_name": clean_apps,
                    "server": "doh"
                }
            ],
            "final": "local"
        },
        "inbounds": [
            {
                "type": "tun",
                "tag": "tun-in",
                "interface_name": "RelayGameTun",
                "address": ["172.19.0.1/30"],
                "mtu": 1400,
                "auto_route": true,
                "strict_route": false,
                "route_exclude_address": TUN_EXCLUDE_CIDRS,
                "stack": "mixed"
            }
        ],
        "outbounds": [
            {
                "type": "direct",
                "tag": "direct"
            },
            {
                "type": "socks",
                "tag": "usque-socks",
                "server": "127.0.0.1",
                "server_port": socks_port,
                "version": "5",
                "udp_over_tcp": false
            }
        ],
        "route": {
            "auto_detect_interface": true,
            "default_domain_resolver": "local",
            "rules": [
                {
                    "action": "sniff"
                },
                {
                    "process_name": SELF_PROCESSES,
                    "action": "route",
                    "outbound": "direct"
                },
                {
                    "protocol": "dns",
                    "action": "hijack-dns"
                },
                {
                    "port": 53,
                    "action": "hijack-dns"
                },
                {
                    "ip_is_private": true,
                    "action": "route",
                    "outbound": "direct"
                },
                {
                    "process_name": clean_apps,
                    "action": "route",
                    "outbound": "usque-socks"
                }
            ],
            "final": "direct"
        }
    })
}

/// Generates or loads a per-install control token used for the elevated Game Mode `/stop` endpoint.
pub fn load_or_create_token(data_dir: &Path) -> String {
    let path = data_dir.join("game.token");
    if let Ok(s) = fs::read_to_string(&path) {
        let t = s.trim().to_string();
        if t.len() >= 16 {
            return t;
        }
    }
    let _ = fs::create_dir_all(data_dir);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let token = format!("rly-{:x}-{:x}", std::process::id(), nanos);
    let _ = fs::write(&path, &token);
    token
}

/// Raw loopback HTTP helper (zero reqwest, zero TLS, zero Windows cert-store scans, <0.2ms!).
async fn loopback_http(port: u16, request: &str, timeout: Duration) -> Option<String> {
    let fut = async move {
        let mut s = TcpStream::connect(("127.0.0.1", port)).await.ok()?;
        s.write_all(request.as_bytes()).await.ok()?;
        let mut buf = vec![0u8; 1024];
        let n = s.read(&mut buf).await.ok()?;
        if n == 0 {
            return None;
        }
        Some(String::from_utf8_lossy(&buf[..n]).to_string())
    };
    tokio::time::timeout(timeout, fut).await.ok().flatten()
}

pub struct GameTunnelClient {
    data_dir: PathBuf,
    control_port: u16,
    socks_port: u16,
}

impl GameTunnelClient {
    pub fn new(data_dir: impl AsRef<Path>) -> Self {
        Self {
            data_dir: data_dir.as_ref().to_path_buf(),
            control_port: GAME_CONTROL_PORT,
            socks_port: GAME_SOCKS_SHIM_PORT,
        }
    }

    pub fn default_client() -> Self {
        Self::new(default_data_dir())
    }

    pub fn is_available(&self) -> bool {
        resolve_game_binaries(&self.data_dir).is_some()
    }

    /// Ultra-lightweight loopback check (<0.2ms, zero TLS / cert-store overhead).
    pub async fn is_running(&self) -> bool {
        let req = "GET /health HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n";
        match loopback_http(self.control_port, req, Duration::from_millis(250)).await {
            Some(resp) => resp.starts_with("HTTP/1.1 200") && resp.contains("\"ok\":true"),
            None => false,
        }
    }

    pub async fn stop(&self) -> bool {
        if !self.is_running().await {
            return true;
        }
        let token = load_or_create_token(&self.data_dir);
        let req = format!(
            "POST /stop HTTP/1.1\r\nHost: 127.0.0.1\r\nX-Relay-Token: {token}\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{{}}"
        );
        let _ = loopback_http(self.control_port, &req, Duration::from_secs(2)).await;
        for _ in 0..25 {
            if !self.is_running().await {
                return true;
            }
            tokio::time::sleep(Duration::from_millis(120)).await;
        }
        !self.is_running().await
    }

    pub async fn start(&self, apps: &[String]) -> Result<(), String> {
        if self.is_running().await {
            self.stop().await;
        }
        let Some((singbox_exe, _)) = resolve_game_binaries(&self.data_dir) else {
            return Err("Oyun Modu dosyaları (sing-box.exe / wintun.dll) bulunamadı.".to_string());
        };
        let _ = fs::create_dir_all(&self.data_dir);
        let cfg_path = self.data_dir.join("singbox-game.json");
        let cfg = build_singbox_config(apps, self.socks_port);
        let tmp = cfg_path.with_extension("json.tmp");
        fs::write(&tmp, serde_json::to_string_pretty(&cfg).unwrap())
            .map_err(|e| e.to_string())?;
        fs::rename(&tmp, &cfg_path).map_err(|e| e.to_string())?;

        let token = load_or_create_token(&self.data_dir);
        let parent_pid = std::process::id();
        let exe = std::env::current_exe().map_err(|e| e.to_string())?;
        let args = format!(
            "--game-tunnel --config \"{}\" --control-port {} --parent-pid {} --token \"{}\"",
            cfg_path.display(),
            self.control_port,
            parent_pid,
            token
        );
        let work_dir = singbox_exe.parent().unwrap_or(&self.data_dir);
        launch_elevated(&exe, &args, work_dir)?;

        for _ in 0..50 {
            if self.is_running().await {
                return Ok(());
            }
            tokio::time::sleep(Duration::from_millis(150)).await;
        }
        Err("Oyun Modu tüneli zamanında başlamadı (singbox-game.log kontrol et).".to_string())
    }
}

#[cfg(windows)]
fn launch_elevated(exe: &Path, args: &str, work_dir: &Path) -> Result<(), String> {
    use windows_sys::Win32::UI::Shell::ShellExecuteW;

    let to_w = |s: &str| -> Vec<u16> { s.encode_utf16().chain(std::iter::once(0)).collect() };
    let verb = to_w("runas");
    let w_exe = to_w(&exe.to_string_lossy());
    let w_args = to_w(args);
    let w_dir = to_w(&work_dir.to_string_lossy());

    let rc = unsafe {
        ShellExecuteW(
            std::ptr::null_mut(),
            verb.as_ptr(),
            w_exe.as_ptr(),
            w_args.as_ptr(),
            w_dir.as_ptr(),
            0, // SW_HIDE
        ) as isize
    };
    if rc <= 32 {
        return Err("Oyun Modu için Yönetici izni iptal edildi veya başlatılamadı.".to_string());
    }
    Ok(())
}

#[cfg(not(windows))]
fn launch_elevated(_exe: &Path, _args: &str, _work_dir: &Path) -> Result<(), String> {
    Err("Game Mode is Windows-only".to_string())
}

async fn read_socks_addr(stream: &mut TcpStream, atyp: u8) -> io::Result<Vec<u8>> {
    match atyp {
        0x01 => {
            let mut b = [0u8; 6];
            stream.read_exact(&mut b).await?;
            Ok(b.to_vec())
        }
        0x04 => {
            let mut b = [0u8; 18];
            stream.read_exact(&mut b).await?;
            Ok(b.to_vec())
        }
        0x03 => {
            let mut len = [0u8; 1];
            stream.read_exact(&mut len).await?;
            let mut b = vec![0u8; len[0] as usize + 2];
            stream.read_exact(&mut b).await?;
            let mut out = Vec::with_capacity(1 + b.len());
            out.push(len[0]);
            out.extend_from_slice(&b);
            Ok(out)
        }
        _ => Err(io::Error::new(io::ErrorKind::InvalidData, "unsupported SOCKS5 ATYP")),
    }
}

/// Loopback SOCKS5 TCP + UDP shim bridging `sing-box` to `usque.exe` MASQUE SOCKS5.
/// Fixes `usque`'s strict UDP ASSOCIATE check: `sing-box` sends `0.0.0.0:0`, so the shim
/// binds a real `(127.0.0.1, up_port)` socket and registers that exact endpoint with `usque`,
/// forwarding all game UDP datagrams THROUGH Cloudflare WARP MASQUE.
pub async fn run_socks5_shim(
    listen_port: u16,
    upstream_port: u16,
    mut stop_rx: watch::Receiver<bool>,
) -> io::Result<u16> {
    let listener = TcpListener::bind(("127.0.0.1", listen_port)).await?;
    let bound = listener.local_addr()?.port();
    tokio::spawn(async move {
        loop {
            tokio::select! {
                _ = stop_rx.changed() => {
                    if *stop_rx.borrow() { break; }
                }
                accepted = listener.accept() => {
                    if let Ok((client, _)) = accepted {
                        tokio::spawn(async move {
                            let _ = handle_shim_conn(client, upstream_port).await;
                        });
                    }
                }
            }
        }
    });
    Ok(bound)
}

async fn handle_shim_conn(mut client: TcpStream, upstream_port: u16) -> io::Result<()> {
    let _ = client.set_nodelay(true);

    // 1. Client SOCKS5 greeting
    let mut ver = [0u8; 2];
    tokio::time::timeout(Duration::from_secs(5), client.read_exact(&mut ver))
        .await
        .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "shim greeting timeout"))??;
    if ver[0] != 0x05 {
        return Ok(());
    }
    let mut methods = vec![0u8; ver[1] as usize];
    client.read_exact(&mut methods).await?;
    client.write_all(&[0x05, 0x00]).await?;

    // 2. Client SOCKS5 request header
    let mut hdr = [0u8; 4];
    client.read_exact(&mut hdr).await?;
    if hdr[0] != 0x05 {
        return Ok(());
    }
    let cmd = hdr[1];
    let addr_tail = read_socks_addr(&mut client, hdr[3]).await?;

    // 3. Open upstream SOCKS5 control channel to usque.exe
    let mut up = tokio::time::timeout(
        Duration::from_secs(5),
        TcpStream::connect(("127.0.0.1", upstream_port)),
    )
    .await
    .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "usque connect timeout"))??;
    let _ = up.set_nodelay(true);

    up.write_all(&[0x05, 0x01, 0x00]).await?;
    let mut u_greet = [0u8; 2];
    up.read_exact(&mut u_greet).await?;
    if u_greet != [0x05, 0x00] {
        let _ = client
            .write_all(&[0x05, 0x01, 0x00, 0x01, 0, 0, 0, 0, 0, 0])
            .await;
        return Ok(());
    }

    if cmd == 0x01 {
        // TCP CONNECT: transparent splice to usque SOCKS5
        up.write_all(&hdr).await?;
        up.write_all(&addr_tail).await?;
        let _ = tokio::io::copy_bidirectional(&mut client, &mut up).await;
        return Ok(());
    }

    if cmd != 0x03 {
        let _ = client
            .write_all(&[0x05, 0x07, 0x00, 0x01, 0, 0, 0, 0, 0, 0])
            .await;
        return Ok(());
    }

    // 4. UDP ASSOCIATE: bind client-facing & upstream-facing loopback UDP sockets,
    // register exact `(127.0.0.1, up_port)` with usque so usque accepts our datagrams!
    let client_udp = UdpSocket::bind("127.0.0.1:0").await?;
    let up_udp = UdpSocket::bind("127.0.0.1:0").await?;
    let c_port = client_udp.local_addr()?.port();
    let u_port = up_udp.local_addr()?.port();

    let mut assoc_req = vec![0x05, 0x03, 0x00, 0x01, 127, 0, 0, 1];
    assoc_req.extend_from_slice(&u_port.to_be_bytes());
    up.write_all(&assoc_req).await?;

    let mut u_rep_hdr = [0u8; 4];
    tokio::time::timeout(Duration::from_secs(5), up.read_exact(&mut u_rep_hdr))
        .await
        .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "usque UDP assoc timeout"))??;
    let u_rep_addr = read_socks_addr(&mut up, u_rep_hdr[3]).await?;
    if u_rep_hdr[1] != 0x00 {
        let _ = client
            .write_all(&[0x05, 0x01, 0x00, 0x01, 0, 0, 0, 0, 0, 0])
            .await;
        return Ok(());
    }

    let usque_udp_addr: SocketAddr = if u_rep_hdr[3] == 0x01 && u_rep_addr.len() >= 6 {
        let mut ip = Ipv4Addr::new(u_rep_addr[0], u_rep_addr[1], u_rep_addr[2], u_rep_addr[3]);
        if ip.is_unspecified() {
            ip = Ipv4Addr::LOCALHOST;
        }
        let port = u16::from_be_bytes([u_rep_addr[4], u_rep_addr[5]]);
        SocketAddr::V4(SocketAddrV4::new(ip, port))
    } else {
        SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::LOCALHOST, upstream_port))
    };

    // Tell sing-box our local client-facing UDP port
    let mut reply = vec![0x05, 0x00, 0x00, 0x01, 127, 0, 0, 1];
    reply.extend_from_slice(&c_port.to_be_bytes());
    client.write_all(&reply).await?;

    // Relay raw SOCKS5 UDP packets bidirectionally between sing-box and usque MASQUE
    let mut c_ctl = [0u8; 16];
    let mut u_ctl = [0u8; 16];
    let mut c_pkt = vec![0u8; 65535];
    let mut u_pkt = vec![0u8; 65535];
    let mut singbox_udp_addr: Option<SocketAddr> = None;

    loop {
        tokio::select! {
            res = client.read(&mut c_ctl) => {
                match res {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {}
                }
            }
            res = up.read(&mut u_ctl) => {
                match res {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {}
                }
            }
            res = client_udp.recv_from(&mut c_pkt) => {
                if let Ok((n, src)) = res {
                    singbox_udp_addr = Some(src);
                    let _ = up_udp.send_to(&c_pkt[..n], usque_udp_addr).await;
                }
            }
            res = up_udp.recv_from(&mut u_pkt) => {
                if let (Ok((n, _src)), Some(cli)) = (res, singbox_udp_addr) {
                    let _ = client_udp.send_to(&u_pkt[..n], cli).await;
                }
            }
        }
    }
    Ok(())
}

/// Elevated entry point for `Relay.exe --game-tunnel`: runs `sing-box.exe` + dedicated `usque.exe`
/// inside a Windows `KILL_ON_JOB_CLOSE` Job Object with HTTP `/health` & `/stop` + parent PID watchdog.
pub async fn run_game_tunnel_supervisor(
    config_path: PathBuf,
    control_port: u16,
    parent_pid: u32,
    expected_token: String,
) {
    let data_dir = default_data_dir();
    let Some((singbox_exe, _)) = resolve_game_binaries(&data_dir) else {
        return;
    };

    let job = create_kill_on_close_job();
    let (stop_tx, mut stop_rx) = watch::channel(false);

    // Start dedicated Game Mode MASQUE tunnel on GAME_TUNNEL_PORT
    let game_masque = MasqueTunnel::new(GAME_TUNNEL_PORT, Some(data_dir.clone()));
    let upstream_socks = if game_masque.start() {
        if let Some(pid) = game_masque.pid() {
            assign_pid_to_job(job, pid);
        }
        GAME_TUNNEL_PORT
    } else {
        TUNNEL_PORT
    };

    // Start Tokio SOCKS5 TCP+UDP shim on GAME_SOCKS_SHIM_PORT
    let _ = run_socks5_shim(GAME_SOCKS_SHIM_PORT, upstream_socks, stop_rx.clone()).await;

    // Launch sing-box.exe inside Job Object
    let log_path = data_dir.join("singbox-game.log");
    let log_file = fs::OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(true)
        .open(&log_path)
        .ok();

    let mut cmd = Command::new(&singbox_exe);
    cmd.args(["run", "-c", &config_path.to_string_lossy()])
        .current_dir(singbox_exe.parent().unwrap_or(&data_dir))
        .stdin(Stdio::null());
    if let Some(f) = log_file {
        if let Ok(f2) = f.try_clone() {
            cmd.stdout(Stdio::from(f)).stderr(Stdio::from(f2));
        }
    } else {
        cmd.stdout(Stdio::null()).stderr(Stdio::null());
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }

    let Ok(mut sb_child) = cmd.spawn() else {
        game_masque.stop();
        close_job(job);
        return;
    };
    assign_pid_to_job(job, sb_child.id());

    // Local control server (/health and POST /stop)
    let stop_tx_http = stop_tx.clone();
    let sb_pid = sb_child.id();
    if let Ok(listener) = TcpListener::bind(("127.0.0.1", control_port)).await {
        let mut http_stop = stop_rx.clone();
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    _ = http_stop.changed() => {
                        if *http_stop.borrow() { break; }
                    }
                    accepted = listener.accept() => {
                        if let Ok((mut s, _)) = accepted {
                            let tok = expected_token.clone();
                            let tx = stop_tx_http.clone();
                            tokio::spawn(async move {
                                let mut buf = vec![0u8; 2048];
                                if let Ok(n) = tokio::time::timeout(Duration::from_secs(2), s.read(&mut buf)).await.unwrap_or(Ok(0)) {
                                    let req = String::from_utf8_lossy(&buf[..n]);
                                    if req.starts_with("GET /health") {
                                        let body = format!(r#"{{"ok":true,"pid":{},"singbox_pid":{}}}"#, std::process::id(), sb_pid);
                                        let resp = format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}", body.len(), body);
                                        let _ = s.write_all(resp.as_bytes()).await;
                                    } else if req.starts_with("POST /stop") {
                                        let has_browser_origin = req.lines().any(|l| {
                                            let lo = l.to_ascii_lowercase();
                                            lo.starts_with("origin:") || lo.starts_with("sec-fetch-site:")
                                        });
                                        let authorized = !has_browser_origin
                                            && (tok.is_empty()
                                                || req.lines().any(|l| {
                                                    l.to_ascii_lowercase().starts_with("x-relay-token:")
                                                        && l.split_once(':')
                                                            .map(|(_, v)| v.trim() == tok)
                                                            .unwrap_or(false)
                                                }));
                                        if authorized {
                                            let body = r#"{"ok":true,"stopped":true}"#;
                                            let resp = format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}", body.len(), body);
                                            let _ = s.write_all(resp.as_bytes()).await;
                                            let _ = tx.send(true);
                                        } else {
                                            let _ = s.write_all(b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").await;
                                        }
                                    }
                                }
                            });
                        }
                    }
                }
            }
        });
    }

    // Main watchdog loop: exits cleanly if /stop received, sing-box exits, or parent Relay exits
    let start_ts = Instant::now();
    loop {
        if *stop_rx.borrow() {
            break;
        }
        if let Ok(Some(_)) = sb_child.try_wait() {
            break;
        }
        if parent_pid > 0 && start_ts.elapsed() > Duration::from_secs(2) && !is_pid_alive(parent_pid) {
            break;
        }
        tokio::select! {
            _ = stop_rx.changed() => {}
            _ = tokio::time::sleep(Duration::from_millis(300)) => {}
        }
    }

    let _ = stop_tx.send(true);
    let _ = sb_child.kill();
    let _ = sb_child.wait();
    game_masque.stop();
    close_job(job);
}

#[cfg(windows)]
pub fn create_kill_on_close_job() -> isize {
    use windows_sys::Win32::System::JobObjects::{
        CreateJobObjectW, JobObjectExtendedLimitInformation, SetInformationJobObject,
        JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    };
    unsafe {
        let job = CreateJobObjectW(std::ptr::null(), std::ptr::null());
        if job.is_null() {
            return 0;
        }
        let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
        info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        SetInformationJobObject(
            job,
            JobObjectExtendedLimitInformation,
            &info as *const _ as *const core::ffi::c_void,
            std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
        );
        job as isize
    }
}

#[cfg(windows)]
pub fn assign_pid_to_job(job: isize, pid: u32) {
    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
    use windows_sys::Win32::System::JobObjects::AssignProcessToJobObject;
    use windows_sys::Win32::System::Threading::{OpenProcess, PROCESS_SET_QUOTA, PROCESS_TERMINATE};
    if job == 0 {
        return;
    }
    unsafe {
        let proc = OpenProcess(PROCESS_SET_QUOTA | PROCESS_TERMINATE, 0, pid);
        if !proc.is_null() {
            AssignProcessToJobObject(job as HANDLE, proc);
            CloseHandle(proc);
        }
    }
}

#[cfg(windows)]
pub fn close_job(job: isize) {
    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
    if job != 0 {
        unsafe {
            CloseHandle(job as HANDLE);
        }
    }
}

#[cfg(windows)]
fn is_pid_alive(pid: u32) -> bool {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Threading::{
        GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
    };
    const STILL_ACTIVE: u32 = 259;
    unsafe {
        let proc = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if proc.is_null() {
            return false;
        }
        let mut code: u32 = 0;
        let ok = GetExitCodeProcess(proc, &mut code);
        CloseHandle(proc);
        ok != 0 && code == STILL_ACTIVE
    }
}

#[cfg(not(windows))]
pub fn create_kill_on_close_job() -> isize { 0 }
#[cfg(not(windows))]
pub fn assign_pid_to_job(_job: isize, _pid: u32) {}
#[cfg(not(windows))]
pub fn close_job(_job: isize) {}
#[cfg(not(windows))]
fn is_pid_alive(_pid: u32) -> bool { true }

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn singbox_v112_config_has_excludes_and_self_bypass() {
        let cfg = build_singbox_config(
            &["RobloxPlayerBeta.exe".to_string(), "Discord.exe".to_string()],
            GAME_SOCKS_SHIM_PORT,
        );
        assert_eq!(cfg["inbounds"][0]["interface_name"], "RelayGameTun");
        assert_eq!(cfg["inbounds"][0]["address"][0], "172.19.0.1/30");
        assert_eq!(cfg["inbounds"][0]["stack"], "mixed");
        let excludes = cfg["inbounds"][0]["route_exclude_address"].as_array().unwrap();
        assert!(excludes.iter().any(|v| v == "162.159.192.0/21"));
        assert!(excludes.iter().any(|v| v == "1.1.1.1/32"));
        assert_eq!(cfg["route"]["final"], "direct");
        let rules = cfg["route"]["rules"].as_array().unwrap();
        assert!(rules.iter().any(|r| r["action"] == "sniff"));
        assert!(rules.iter().any(|r| r["action"] == "hijack-dns" && r["protocol"] == "dns"));
        assert!(rules.iter().any(|r| r["outbound"] == "direct" && r["process_name"].is_array()));
        let game_rule = rules
            .iter()
            .find(|r| r["outbound"] == "usque-socks")
            .expect("game route rule");
        assert_eq!(game_rule["process_name"].as_array().unwrap().len(), 2);
        assert_eq!(cfg["outbounds"][1]["server_port"], GAME_SOCKS_SHIM_PORT);
    }

    #[tokio::test]
    async fn socks5_udp_shim_registers_real_port_and_relays_datagrams() {
        // Fake upstream SOCKS5 server (simulates usque's strict port check!)
        let up_tcp = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let up_port = up_tcp.local_addr().unwrap().port();
        let up_udp_echo = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let up_udp_port = up_udp_echo.local_addr().unwrap().port();

        tokio::spawn(async move {
            let (mut s, _) = up_tcp.accept().await.unwrap();
            let mut g = [0u8; 3];
            s.read_exact(&mut g).await.unwrap();
            s.write_all(&[0x05, 0x00]).await.unwrap();
            let mut req = [0u8; 10];
            s.read_exact(&mut req).await.unwrap();
            assert_eq!(req[1], 0x03); // UDP ASSOCIATE
            let registered_port = u16::from_be_bytes([req[8], req[9]]);
            assert!(registered_port > 0, "shim must register real non-zero UDP port with usque");
            let mut rep = vec![0x05, 0x00, 0x00, 0x01, 127, 0, 0, 1];
            rep.extend_from_slice(&up_udp_port.to_be_bytes());
            s.write_all(&rep).await.unwrap();

            // Echo one UDP packet ONLY if source port matches registered_port!
            let mut buf = [0u8; 256];
            let (n, src) = up_udp_echo.recv_from(&mut buf).await.unwrap();
            assert_eq!(src.port(), registered_port);
            up_udp_echo.send_to(&buf[..n], src).await.unwrap();

            let mut hold = [0u8; 8];
            let _ = s.read(&mut hold).await;
        });

        let (tx, rx) = watch::channel(false);
        let shim_port = run_socks5_shim(0, up_port, rx).await.unwrap();

        // Client simulates sing-box sending 0.0.0.0:0 UDP ASSOCIATE
        let mut cli = TcpStream::connect(("127.0.0.1", shim_port)).await.unwrap();
        cli.write_all(&[0x05, 0x01, 0x00]).await.unwrap();
        let mut g = [0u8; 2];
        cli.read_exact(&mut g).await.unwrap();
        cli.write_all(&[0x05, 0x03, 0x00, 0x01, 0, 0, 0, 0, 0, 0]).await.unwrap();
        let mut rep = [0u8; 10];
        cli.read_exact(&mut rep).await.unwrap();
        assert_eq!(rep[1], 0x00);
        let shim_udp_port = u16::from_be_bytes([rep[8], rep[9]]);

        let cli_udp = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let payload = b"\x00\x00\x00\x01\x01\x01\x01\x01\x00\x35hello-masque-udp";
        cli_udp
            .send_to(payload, ("127.0.0.1", shim_udp_port))
            .await
            .unwrap();
        let mut echoed = [0u8; 256];
        let (n, _) = tokio::time::timeout(Duration::from_secs(2), cli_udp.recv_from(&mut echoed))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(&echoed[..n], payload);
        let _ = tx.send(true);
    }
}
