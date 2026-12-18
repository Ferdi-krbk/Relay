use crate::config::{
    default_data_dir, AppConfig, NetworkMode, PROXY_HOST, STRICT_DIRECT_DOMAINS, TUNNEL_PORT,
};
use crate::doh::DohResolver;
use crate::dpi::{
    exchange_hello, race_client_hello, read_client_hello, RaceOptions, Strategy, StrategyCache,
};
use crate::pac::{domain_matches, domain_matches_static, generate_pac};
use crate::pipe::{
    bridge_streams, detect_network_id, invalidate_interface_cache, open_upstream, tune_tcp_stream,
};
use crate::telemetry::{Telemetry, TelemetrySnapshot};
use crate::tunnel::{open_socks5_upstream, MasqueTunnel};
use parking_lot::{Mutex, RwLock};
use std::collections::{HashMap, HashSet};
use std::io;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch;

struct LiveConfig {
    mode: NetworkMode,
    bypass_domains: Vec<String>,
    force_fragment_domains: Vec<String>,
}

pub struct ProxyServer {
    port: u16,
    live: RwLock<LiveConfig>,
    pub resolver: Arc<DohResolver>,
    pub strategies: Arc<StrategyCache>,
    pub telemetry: Arc<Telemetry>,
    tunnel: Option<Arc<MasqueTunnel>>,
    tunnel_ready: AtomicBool,
    tunnel_restarting: AtomicBool,
    tunnel_failures: AtomicU32,
    doh_hosts: Mutex<HashSet<String>>,
    direct_hosts: Mutex<HashSet<String>>,
    frag_roots: Mutex<HashSet<String>>,
    root_frag_strategy: Mutex<HashMap<String, Strategy>>,
    tunnel_hosts: Mutex<HashSet<String>>,
    tunnel_fallback_counts: Mutex<HashMap<String, (u32, Instant)>>,
    shutdown_tx: watch::Sender<bool>,
    shutdown_rx: watch::Receiver<bool>,
    bound_port: Mutex<u16>,
}

impl ProxyServer {
    pub fn new(cfg: &AppConfig, enable_tunnel: bool) -> Arc<Self> {
        let net_id = detect_network_id();
        let learned = default_data_dir().join("learned-strategies.json");
        let (tx, rx) = watch::channel(false);
        let tunnel = if enable_tunnel {
            Some(Arc::new(MasqueTunnel::new(TUNNEL_PORT, Some(default_data_dir()))))
        } else {
            None
        };
        let srv = Arc::new(Self {
            port: cfg.port,
            live: RwLock::new(LiveConfig {
                mode: cfg.mode,
                bypass_domains: cfg.bypass_domains.clone(),
                force_fragment_domains: cfg.force_fragment_domains.clone(),
            }),
            resolver: Arc::new(DohResolver::new(cfg.doh_enabled, cfg.ipv6_happy_eyeballs)),
            strategies: Arc::new(StrategyCache::new(Some(learned), net_id)),
            telemetry: Arc::new(Telemetry::new(cfg.mode.as_str(), cfg.doh_enabled)),
            tunnel,
            tunnel_ready: AtomicBool::new(false),
            tunnel_restarting: AtomicBool::new(false),
            tunnel_failures: AtomicU32::new(0),
            doh_hosts: Mutex::new(HashSet::new()),
            direct_hosts: Mutex::new(HashSet::new()),
            frag_roots: Mutex::new(HashSet::new()),
            root_frag_strategy: Mutex::new(HashMap::new()),
            tunnel_hosts: Mutex::new(HashSet::new()),
            tunnel_fallback_counts: Mutex::new(HashMap::new()),
            shutdown_tx: tx,
            shutdown_rx: rx,
            bound_port: Mutex::new(cfg.port),
        });
        srv.seed_root_strategies_from_cache();
        srv
    }

    /// Seeds `root_frag_strategy` and `frag_roots` from persisted `StrategyCache` entries so
    /// unseen subdomains under already-learned roots (e.g. new Discord/Roblox CDN hosts) skip
    /// cold strategy racing on first launch without any artificial prewarm requests.
    fn seed_root_strategies_from_cache(&self) {
        let entries = self.strategies.learned_frag_entries();
        if entries.is_empty() {
            return;
        }
        let mut roots = self.frag_roots.lock();
        let mut root_strats = self.root_frag_strategy.lock();
        for (host, strat) in entries {
            let root = root_domain(&host);
            roots.insert(root.clone());
            root_strats.entry(root).or_insert(strat);
        }
    }

    pub fn bound_port(&self) -> u16 {
        *self.bound_port.lock()
    }

    pub fn apply_live_config(&self, cfg: &AppConfig) {
        {
            let mut live = self.live.write();
            live.mode = cfg.mode;
            live.bypass_domains = cfg.bypass_domains.clone();
            live.force_fragment_domains = cfg.force_fragment_domains.clone();
        }
        self.resolver.set_enabled(cfg.doh_enabled);
        self.resolver.set_ipv6_enabled(cfg.ipv6_happy_eyeballs);
        self.telemetry.set_mode(cfg.mode.as_str());
        self.telemetry.set_doh_enabled(cfg.doh_enabled);
    }

    pub fn flush_caches(&self, clear_persisted: bool) {
        invalidate_interface_cache();
        self.strategies.clear(clear_persisted);
        self.doh_hosts.lock().clear();
        self.direct_hosts.lock().clear();
        self.frag_roots.lock().clear();
        self.root_frag_strategy.lock().clear();
        self.tunnel_hosts.lock().clear();
        self.tunnel_fallback_counts.lock().clear();
        self.resolver.flush();
    }

    fn note_tunnel_fallback(&self, hostname: &str) {
        self.note_tunnel_fallback_at(hostname, Instant::now());
    }

    fn note_tunnel_fallback_at(&self, hostname: &str, now: Instant) {
        let is_direct = self.direct_hosts.lock().contains(hostname);
        let root = root_domain(hostname);
        // For already-proven DIRECT hosts (e.g. fafda.to under heavy download load), require 3 spaced
        // failures (>= 5s apart, with no intervening DIRECT success) before evicting to tunnel_hosts.
        // For subdomains under a root that already works via TCP/TLS fragment, require 2 spaced failures.
        let required = if is_direct {
            3
        } else if self.frag_roots.lock().contains(&root) {
            2
        } else {
            1
        };
        if required > 1 {
            let count = {
                let mut map = self.tunnel_fallback_counts.lock();
                match map.get_mut(hostname) {
                    Some((cnt, last_at)) => {
                        if now.saturating_duration_since(*last_at) >= Duration::from_secs(5) {
                            *cnt += 1;
                            *last_at = now;
                        }
                        *cnt
                    }
                    None => {
                        map.insert(hostname.to_string(), (1, now));
                        1
                    }
                }
            };
            if count < required {
                return;
            }
            if is_direct {
                self.direct_hosts.lock().remove(hostname);
            }
        }
        self.tunnel_hosts.lock().insert(hostname.to_string());
        self.strategies.set(hostname, Strategy::Tunnel, false);
    }

    pub fn on_network_change(&self) {
        invalidate_interface_cache();
        let net_id = detect_network_id();
        self.doh_hosts.lock().clear();
        self.direct_hosts.lock().clear();
        self.frag_roots.lock().clear();
        self.root_frag_strategy.lock().clear();
        self.tunnel_hosts.lock().clear();
        self.tunnel_fallback_counts.lock().clear();
        self.resolver.flush();
        self.strategies.set_network_id(net_id);
        self.seed_root_strategies_from_cache();
        let resolver = self.resolver.clone();
        if let Ok(h) = tokio::runtime::Handle::try_current() {
            h.spawn(async move {
                resolver.prewarm().await;
            });
        }
    }

    pub fn snapshot(&self) -> TelemetrySnapshot {
        self.telemetry.snapshot(
            self.resolver.hits(),
            self.resolver.fallbacks(),
            self.strategies.len(),
        )
    }

    pub fn stop(&self) {
        let _ = self.shutdown_tx.send(true);
        if let Some(t) = &self.tunnel {
            t.stop();
        }
        self.tunnel_ready.store(false, Ordering::Relaxed);
        self.telemetry.set_tunnel_ready(false);
    }

    pub async fn start_and_serve(self: Arc<Self>) -> io::Result<u16> {
        let addr: SocketAddr = format!("{PROXY_HOST}:{}", self.port).parse().unwrap();
        let listener = TcpListener::bind(addr).await?;
        let actual_port = listener.local_addr()?.port();
        *self.bound_port.lock() = actual_port;

        // Prewarm DoH HTTP/2 connection in background
        let resolver = self.resolver.clone();
        tokio::spawn(async move {
            resolver.prewarm().await;
        });

        // Start managed usque MASQUE tunnel in background blocking thread
        if let Some(t) = self.tunnel.clone() {
            let srv = self.clone();
            tokio::task::spawn_blocking(move || {
                let ok = t.start();
                srv.tunnel_ready.store(ok, Ordering::Relaxed);
                srv.telemetry.set_tunnel_ready(ok);
            });
        }

        let srv = self.clone();
        let mut rx = self.shutdown_rx.clone();
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    changed = rx.changed() => {
                        if changed.is_err() || *rx.borrow() {
                            break;
                        }
                    }
                    accepted = listener.accept() => {
                        match accepted {
                            Ok((stream, _peer)) => {
                                let s = srv.clone();
                                tokio::spawn(async move {
                                    s.handle_client(stream).await;
                                });
                            }
                            Err(_) => {
                                tokio::time::sleep(Duration::from_millis(20)).await;
                            }
                        }
                    }
                }
            }
        });

        Ok(actual_port)
    }

    async fn open_tunnel(self: &Arc<Self>, hostname: &str, port: u16) -> io::Result<TcpStream> {
        let Some(t) = &self.tunnel else {
            return Err(io::Error::new(io::ErrorKind::NotConnected, "tunnel disabled"));
        };
        if self.tunnel_restarting.load(Ordering::Acquire)
            || (!self.tunnel_ready.load(Ordering::Relaxed) && !t.is_port_ready())
        {
            return Err(io::Error::new(io::ErrorKind::NotConnected, "tunnel not ready"));
        }
        let target = if self.resolver.is_enabled() {
            self.resolver
                .resolve(hostname)
                .await
                .map(|ip| ip.to_string())
                .unwrap_or_else(|| hostname.to_string())
        } else {
            hostname.to_string()
        };
        match open_socks5_upstream(t.host(), t.port(), &target, port, Duration::from_millis(3500)).await {
            Ok(s) => {
                // Do NOT reset tunnel_failures here: usque can accept SOCKS5 locally while its
                // underlying MASQUE/UDP tunnel is dead (0 bytes on TLS ServerHello).
                Ok(s)
            }
            Err(e) => {
                self.record_tunnel_failure(t);
                Err(e)
            }
        }
    }

    fn record_tunnel_failure(self: &Arc<Self>, t: &Arc<MasqueTunnel>) {
        let fails = self.tunnel_failures.fetch_add(1, Ordering::Relaxed) + 1;
        if (fails >= 3 || !t.is_alive())
            && !self.tunnel_restarting.swap(true, Ordering::AcqRel)
        {
            let srv = self.clone();
            let t_clone = t.clone();
            srv.tunnel_ready.store(false, Ordering::Relaxed);
            srv.telemetry.set_tunnel_ready(false);
            srv.tunnel_hosts.lock().clear();
            tokio::task::spawn_blocking(move || {
                // Force stop first: MasqueTunnel::start() short-circuits if the local SOCKS5 port
                // is still listening, which happens when usque's upstream MASQUE session is dead.
                t_clone.stop();
                let ok = t_clone.start();
                srv.tunnel_ready.store(ok, Ordering::Relaxed);
                srv.telemetry.set_tunnel_ready(ok);
                srv.tunnel_failures.store(0, Ordering::Relaxed);
                srv.tunnel_restarting.store(false, Ordering::Release);
            });
        }
    }

    async fn handle_client(self: Arc<Self>, mut client: TcpStream) {
        tune_tcp_stream(&client);

        let Ok((req_bytes, trailing)) = read_http_head_buffered(&mut client).await else {
            return;
        };
        // Start timing ONLY after the browser actually sends its CONNECT/HTTP request
        // (excludes idle pre-opened proxy sockets held in Chrome's connection pool).
        let started = Instant::now();
        let first_line = req_bytes
            .split(|&b| b == b'\n')
            .next()
            .map(|l| String::from_utf8_lossy(l).trim().to_string())
            .unwrap_or_default();
        let parts: Vec<&str> = first_line.splitn(3, ' ').collect();
        if parts.len() < 3 {
            return;
        }
        let (method, authority, version) = (parts[0], parts[1], parts[2]);

        // Lightweight local endpoints (/health and /proxy.pac only — UI uses in-process IPC!)
        if method == "GET" && authority == "/health" {
            let body = serde_json::json!({
                "ok": true,
                "port": self.bound_port(),
                "mode": self.live.read().mode.as_str(),
                "doh": self.resolver.is_enabled(),
                "tunnel": self.tunnel_ready.load(Ordering::Relaxed),
            })
            .to_string();
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            let _ = client.write_all(resp.as_bytes()).await;
            return;
        }

        if method == "GET" && authority == "/proxy.pac" {
            let bypass = self.live.read().bypass_domains.clone();
            let pac = generate_pac(self.bound_port(), &bypass);
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/x-ns-proxy-autoconfig\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n{}",
                pac.len(),
                pac
            );
            let _ = client.write_all(resp.as_bytes()).await;
            return;
        }

        if method != "CONNECT" && authority.to_ascii_lowercase().starts_with("http://") {
            self.handle_plain_http(
                method,
                authority,
                version,
                &req_bytes,
                &trailing,
                client,
                started,
            )
            .await;
            return;
        }

        if method != "CONNECT" {
            let _ = client
                .write_all(b"HTTP/1.1 405 Method Not Allowed\r\nConnection: close\r\n\r\n")
                .await;
            return;
        }

        let Some((raw_host, port_str)) = authority.rsplit_once(':') else {
            return;
        };
        let hostname = raw_host.trim_matches(|c| c == '[' || c == ']').to_ascii_lowercase();
        let Ok(port) = port_str.parse::<u16>() else {
            return;
        };

        self.telemetry.on_connection_open();
        let res = self
            .handle_connect(client, hostname.clone(), port, &trailing, started)
            .await;
        self.telemetry.on_connection_close();

        if let Err(e) = res {
            if e.kind() != io::ErrorKind::UnexpectedEof {
                self.telemetry.record_event(
                    &hostname,
                    "failed",
                    false,
                    started.elapsed().as_millis() as u64,
                    &e.to_string(),
                );
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn handle_plain_http(
        &self,
        method: &str,
        authority: &str,
        version: &str,
        req_bytes: &[u8],
        trailing_body: &[u8],
        mut client: TcpStream,
        started: Instant,
    ) {
        let Ok(parsed) = url::Url::parse(authority) else {
            let _ = client
                .write_all(b"HTTP/1.1 400 Bad Request\r\nConnection: close\r\n\r\n")
                .await;
            return;
        };
        let Some(host_str) = parsed.host_str() else {
            return;
        };
        let hostname = host_str.to_ascii_lowercase();
        let port = parsed.port().unwrap_or(80);
        let mut rel = parsed.path().to_string();
        if rel.is_empty() {
            rel = "/".to_string();
        }
        if let Some(q) = parsed.query() {
            rel.push('?');
            rel.push_str(q);
        }

        self.telemetry.on_connection_open();
        let force = {
            let live = self.live.read();
            domain_matches(&hostname, &live.force_fragment_domains)
        };
        let target = if force && self.resolver.is_enabled() {
            self.resolver
                .resolve(&hostname)
                .await
                .map(|ip| ip.to_string())
                .unwrap_or_else(|| hostname.clone())
        } else {
            hostname.clone()
        };

        if let Ok(mut upstream) = open_upstream(&target, port, Duration::from_secs(6)).await {
            let text = String::from_utf8_lossy(req_bytes);
            let mut out = format!("{method} {rel} {version}\r\n");
            for line in text.split("\r\n").skip(1) {
                if line.is_empty() {
                    continue;
                }
                let lower = line.to_ascii_lowercase();
                if lower.starts_with("proxy-connection:") || lower.starts_with("connection:") {
                    continue;
                }
                out.push_str(line);
                out.push_str("\r\n");
            }
            out.push_str("Connection: close\r\n\r\n");
            let mut payload = out.into_bytes();
            if !trailing_body.is_empty() {
                payload.extend_from_slice(trailing_body);
            }
            if upstream.write_all(&payload).await.is_ok() {
                self.telemetry.record_event(
                    &hostname,
                    "direct",
                    true,
                    started.elapsed().as_millis() as u64,
                    "http",
                );
                bridge_streams(client, upstream, self.telemetry.clone(), None).await;
            }
        } else {
            let _ = client
                .write_all(b"HTTP/1.1 502 Bad Gateway\r\nConnection: close\r\n\r\n")
                .await;
        }
        self.telemetry.on_connection_close();
    }

    async fn handle_connect(
        self: &Arc<Self>,
        mut client: TcpStream,
        hostname: String,
        port: u16,
        trailing: &[u8],
        started: Instant,
    ) -> io::Result<()> {
        let (mode, bypass_domains, force_domains) = {
            let live = self.live.read();
            (
                live.mode,
                live.bypass_domains.clone(),
                live.force_fragment_domains.clone(),
            )
        };

        // Loopback & user bypass rules ALWAYS go direct
        let is_loopback = hostname == "localhost"
            || hostname == "127.0.0.1"
            || hostname == "::1"
            || hostname.starts_with("127.");
        let is_bypass = domain_matches(&hostname, &bypass_domains);
        if is_loopback || is_bypass {
            let mut upstream = open_upstream(&hostname, port, Duration::from_secs(4)).await?;
            client
                .write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n")
                .await?;
            if !trailing.is_empty() {
                upstream.write_all(trailing).await?;
            }
            self.telemetry.record_event(
                &hostname,
                "direct",
                true,
                started.elapsed().as_millis() as u64,
                if is_bypass { "bypass" } else { "loopback" },
            );
            bridge_streams(client, upstream, self.telemetry.clone(), None).await;
            return Ok(());
        }

        let preset = mode.preset();
        let root = root_domain(&hostname);
        let force_frag = domain_matches(&hostname, &force_domains);
        let cached = self.strategies.get(&hostname).or_else(|| {
            if force_frag {
                self.root_frag_strategy.lock().get(&root).copied()
            } else {
                None
            }
        });
        let tunnel_available = self.tunnel_ready.load(Ordering::Relaxed);
        let is_strict_direct = domain_matches_static(&hostname, STRICT_DIRECT_DOMAINS);
        let is_known_direct =
            cached == Some(Strategy::Direct) || self.direct_hosts.lock().contains(&hostname);
        let connect_timeout = if is_strict_direct || !tunnel_available {
            Duration::from_secs(6)
        } else if is_known_direct {
            Duration::from_millis(3200)
        } else {
            Duration::from_millis(3000)
        };

        let mut via_tunnel = false;
        let mut resolved_ip: Option<String> = None;
        let mut target_host = hostname.clone();
        let mut connect_rtt = Duration::from_millis(120);

        let should_tunnel_first = tunnel_available
            && !is_strict_direct
            && (cached == Some(Strategy::Tunnel) || self.tunnel_hosts.lock().contains(&hostname));

        let mut upstream = if should_tunnel_first {
            match self.open_tunnel(&hostname, port).await {
                Ok(s) => {
                    via_tunnel = true;
                    Some(s)
                }
                Err(_) => {
                    self.strategies.invalidate(&hostname);
                    self.tunnel_hosts.lock().remove(&hostname);
                    None
                }
            }
        } else {
            None
        };

        if upstream.is_none() {
            let use_doh_first = force_frag || self.doh_hosts.lock().contains(&hostname);
            if use_doh_first && self.resolver.is_enabled() {
                if let Some(ip) = self.resolver.resolve(&hostname).await {
                    resolved_ip = Some(ip.to_string());
                    target_host = ip.to_string();
                }
            }
            let t0 = Instant::now();
            match open_upstream(&target_host, port, connect_timeout).await {
                Ok(s) => {
                    connect_rtt = t0.elapsed().max(Duration::from_millis(10));
                    upstream = Some(s);
                }
                Err(_) => {
                    if resolved_ip.is_none() && self.resolver.is_enabled() {
                        if let Some(ip) = self.resolver.resolve(&hostname).await {
                            let ip_s = ip.to_string();
                            let t1 = Instant::now();
                            if let Ok(s) = open_upstream(&ip_s, port, connect_timeout).await {
                                connect_rtt = t1.elapsed().max(Duration::from_millis(10));
                                resolved_ip = Some(ip_s.clone());
                                target_host = ip_s;
                                self.doh_hosts.lock().insert(hostname.clone());
                                upstream = Some(s);
                            }
                        }
                    }
                    if upstream.is_none()
                        && !is_strict_direct
                        && self.tunnel_ready.load(Ordering::Relaxed)
                    {
                        let s = self.open_tunnel(&hostname, port).await?;
                        via_tunnel = true;
                        self.note_tunnel_fallback(&hostname);
                        upstream = Some(s);
                    }
                }
            }
        }

        let upstream = match upstream {
            Some(s) => s,
            None => {
                let _ = client
                    .write_all(b"HTTP/1.1 502 Bad Gateway\r\nConnection: close\r\n\r\n")
                    .await;
                return Err(io::Error::new(io::ErrorKind::ConnectionRefused, "upstream unreachable"));
            }
        };

        client
            .write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n")
            .await?;

        // Exclude browser speculative idle preconnect time while waiting for ClientHello
        let pre_hello_elapsed = started.elapsed();
        let (hello, is_tls) = read_client_hello(&mut client, trailing).await?;
        let tls_started = Instant::now();
        if !is_tls {
            let mut u = upstream;
            u.write_all(&hello).await?;
            if !via_tunnel {
                self.direct_hosts.lock().insert(hostname.clone());
            }
            let strat = if via_tunnel { "tunnel" } else { "direct" };
            let latency_ms = (pre_hello_elapsed + tls_started.elapsed()).as_millis() as u64;
            self.telemetry.record_event(
                &hostname,
                strat,
                true,
                latency_ms,
                if via_tunnel { "MASQUE" } else { "plain" },
            );
            bridge_streams(client, u, self.telemetry.clone(), None).await;
            return Ok(());
        }

        let tunnel_now = self.tunnel_ready.load(Ordering::Relaxed);
        let hello_timeout = if is_strict_direct || !tunnel_now {
            Duration::from_secs(5)
        } else if is_known_direct {
            Duration::from_millis(3200)
        } else {
            Duration::from_millis((connect_rtt.as_millis() as u64 * 8).clamp(1000, 2200))
        };

        let (final_upstream, first_resp, used_strategy) = if via_tunnel {
            match exchange_hello(
                upstream,
                &hello,
                &hostname,
                Duration::ZERO,
                Strategy::Tunnel,
                Duration::from_millis(2200),
            )
            .await
            {
                Ok((u, resp)) => {
                    self.tunnel_failures.store(0, Ordering::Relaxed);
                    (u, resp, Strategy::Tunnel)
                }
                Err(_) => {
                    // Tunnel stalled (e.g. usque MASQUE/UDP dropped while local SOCKS5 still accepts):
                    // count toward dead-tunnel circuit breaker, evict host, and fall back to DoH + TCP immediately.
                    if let Some(t) = &self.tunnel {
                        self.record_tunnel_failure(t);
                    }
                    self.tunnel_hosts.lock().remove(&hostname);
                    self.strategies.invalidate(&hostname);
                    let mut fallback_target = hostname.clone();
                    if self.resolver.is_enabled() {
                        if let Some(ip) = self.resolver.resolve(&hostname).await {
                            let ip_s = ip.to_string();
                            resolved_ip = Some(ip_s.clone());
                            fallback_target = ip_s;
                            self.doh_hosts.lock().insert(hostname.clone());
                        }
                    }
                    let delay = Duration::from_millis(preset.delay_ms);
                    let race_delay = Duration::from_millis(preset.race_delay_ms);
                    if let Ok(fresh) = open_upstream(&fallback_target, port, Duration::from_millis(2500)).await {
                        if let Ok((u, resp, strat)) = race_client_hello(
                            fresh,
                            hello.clone(),
                            hostname.clone(),
                            fallback_target,
                            port,
                            RaceOptions {
                                delay,
                                race_delay,
                                prefer_tls_records: preset.prefer_tls_records,
                                race_both: preset.race_both,
                                force_fragment: true,
                                hello_timeout: Duration::from_millis(3000),
                                connect_timeout: Duration::from_millis(2500),
                            },
                        )
                        .await
                        {
                            self.strategies.set(&hostname, strat, strat != Strategy::Direct);
                            (u, resp, strat)
                        } else {
                            let retry_u = self.open_tunnel(&hostname, port).await?;
                            let (u, resp) = exchange_hello(
                                retry_u,
                                &hello,
                                &hostname,
                                Duration::ZERO,
                                Strategy::Tunnel,
                                Duration::from_millis(6000),
                            )
                            .await?;
                            (u, resp, Strategy::Tunnel)
                        }
                    } else {
                        let retry_u = self.open_tunnel(&hostname, port).await?;
                        let (u, resp) = exchange_hello(
                            retry_u,
                            &hello,
                            &hostname,
                            Duration::ZERO,
                            Strategy::Tunnel,
                            Duration::from_millis(6000),
                        )
                        .await?;
                        (u, resp, Strategy::Tunnel)
                    }
                }
            }
        } else {
            let delay = Duration::from_millis(preset.delay_ms);
            let race_delay = Duration::from_millis(
                preset
                    .race_delay_ms
                    .max((connect_rtt.as_millis() as u64 * 5 / 2).min(550)),
            );
            let can_hedge = tunnel_now && !is_strict_direct && !is_known_direct;
            let hedge_delay = compute_hedge_delay(connect_rtt);
            let early_tunnel = Arc::new(tokio::sync::Notify::new());
            let early_tunnel_rx = early_tunnel.clone();

            let resolved_ip_initial = resolved_ip.clone();
            let primary_fut = async {
                let mut local_resolved_ip = resolved_ip_initial;
                let handshake_res = if let Some(cached_strat) = cached.filter(|&s| s != Strategy::Tunnel) {
                    match exchange_hello(upstream, &hello, &hostname, delay, cached_strat, hello_timeout).await {
                        Ok((u, resp)) => Ok((u, resp, cached_strat)),
                        Err(e) if is_known_direct && tunnel_now && !is_strict_direct => {
                            // Avoid stacking 3x sequential timeouts (5s + 6s + 5s = 17s) on a stalled direct host.
                            Err(e)
                        }
                        Err(_) => {
                            self.strategies.invalidate(&hostname);
                            match open_upstream(&target_host, port, connect_timeout).await {
                                Ok(fresh) => {
                                    race_client_hello(
                                        fresh,
                                        hello.clone(),
                                        hostname.clone(),
                                        target_host.clone(),
                                        port,
                                        RaceOptions {
                                            delay,
                                            race_delay,
                                            prefer_tls_records: preset.prefer_tls_records,
                                            race_both: preset.race_both,
                                            force_fragment: force_frag,
                                            hello_timeout,
                                            connect_timeout,
                                        },
                                    )
                                    .await
                                }
                                Err(e) => Err(e),
                            }
                        }
                    }
                } else {
                    race_client_hello(
                        upstream,
                        hello.clone(),
                        hostname.clone(),
                        target_host.clone(),
                        port,
                        RaceOptions {
                            delay,
                            race_delay,
                            prefer_tls_records: preset.prefer_tls_records,
                            race_both: preset.race_both,
                            force_fragment: force_frag,
                            hello_timeout,
                            connect_timeout,
                        },
                    )
                    .await
                };

                match handshake_res {
                    Ok((u, resp, strat)) => Ok((u, resp, strat, local_resolved_ip)),
                    Err(first_err) => {
                        if !is_known_direct && local_resolved_ip.is_none() && self.resolver.is_enabled() {
                            if let Some(ip) = self.resolver.resolve(&hostname).await {
                                let ip_s = ip.to_string();
                                if let Ok(fresh) = open_upstream(&ip_s, port, connect_timeout).await {
                                    if let Ok((u, resp, strat)) = race_client_hello(
                                        fresh,
                                        hello.clone(),
                                        hostname.clone(),
                                        ip_s.clone(),
                                        port,
                                        RaceOptions {
                                            delay,
                                            race_delay,
                                            prefer_tls_records: preset.prefer_tls_records,
                                            race_both: preset.race_both,
                                            force_fragment: true,
                                            hello_timeout,
                                            connect_timeout,
                                        },
                                    )
                                    .await
                                    {
                                        local_resolved_ip = Some(ip_s);
                                        return Ok((u, resp, strat, local_resolved_ip));
                                    }
                                }
                            }
                        }
                        early_tunnel.notify_one();
                        Err(first_err)
                    }
                }
            };

            let hedge_fut = async {
                if !can_hedge {
                    std::future::pending::<io::Result<(TcpStream, Vec<u8>)>>().await
                } else {
                    tokio::select! {
                        _ = tokio::time::sleep(hedge_delay) => {}
                        _ = early_tunnel_rx.notified() => {}
                    }
                    let tun = self.open_tunnel(&hostname, port).await?;
                    let res = exchange_hello(
                        tun,
                        &hello,
                        &hostname,
                        Duration::ZERO,
                        Strategy::Tunnel,
                        Duration::from_millis(7500),
                    )
                    .await;
                    if let Some(t) = &self.tunnel {
                        if res.is_ok() {
                            self.tunnel_failures.store(0, Ordering::Relaxed);
                        } else {
                            self.record_tunnel_failure(t);
                        }
                    }
                    res
                }
            };

            tokio::pin!(primary_fut);
            tokio::pin!(hedge_fut);

            let race_winner: io::Result<(TcpStream, Vec<u8>, Strategy, Option<String>)> = if can_hedge {
                let mut primary_done = false;
                let mut hedge_done = false;
                let mut primary_err: Option<io::Error> = None;
                let mut hedge_err: Option<io::Error> = None;
                loop {
                    tokio::select! {
                        res = &mut primary_fut, if !primary_done => {
                            primary_done = true;
                            match res {
                                Ok(ok) => break Ok(ok),
                                Err(e) => {
                                    primary_err = Some(e);
                                    if hedge_done {
                                        break Err(primary_err.unwrap_or_else(|| hedge_err.unwrap()));
                                    }
                                }
                            }
                        }
                        res = &mut hedge_fut, if !hedge_done => {
                            hedge_done = true;
                            match res {
                                Ok((u, resp)) => break Ok((u, resp, Strategy::Tunnel, resolved_ip.clone())),
                                Err(e) => {
                                    hedge_err = Some(e);
                                    if primary_done {
                                        break Err(primary_err.unwrap_or_else(|| hedge_err.unwrap()));
                                    }
                                }
                            }
                        }
                    }
                }
            } else {
                match primary_fut.await {
                    Ok(ok) => Ok(ok),
                    Err(first_err) => {
                        if !is_strict_direct && self.tunnel_ready.load(Ordering::Relaxed) {
                            let tun = self.open_tunnel(&hostname, port).await?;
                            let (u, resp) = exchange_hello(
                                tun,
                                &hello,
                                &hostname,
                                Duration::ZERO,
                                Strategy::Tunnel,
                                Duration::from_millis(7500),
                            )
                            .await?;
                            Ok((u, resp, Strategy::Tunnel, resolved_ip.clone()))
                        } else {
                            Err(first_err)
                        }
                    }
                }
            };

            let (u, resp, strat, final_resolved_ip) = race_winner?;
            if final_resolved_ip.is_some() && resolved_ip.is_none() {
                resolved_ip = final_resolved_ip;
                self.doh_hosts.lock().insert(hostname.clone());
            }
            if strat == Strategy::Tunnel {
                self.note_tunnel_fallback(&hostname);
            } else {
                self.tunnel_fallback_counts.lock().remove(&hostname);
                if strat == Strategy::Direct {
                    // Only mark genuinely fast DIRECT hosts (< 1200 ms) so slow/borderline-blocked
                    // campus hosts (e.g. 2500 ms fluke) don't get stuck in direct_hosts.
                    if (pre_hello_elapsed + tls_started.elapsed()) < Duration::from_millis(1200) {
                        self.direct_hosts.lock().insert(hostname.clone());
                    }
                } else {
                    self.frag_roots.lock().insert(root.clone());
                    self.root_frag_strategy.lock().insert(root.clone(), strat);
                }
                let persist = strat != Strategy::Direct
                    && (force_frag || self.doh_hosts.lock().contains(&hostname));
                self.strategies.set(&hostname, strat, persist);
            }
            (u, resp, strat)
        };

        let first_resp_len = first_resp.len();
        let note = if used_strategy == Strategy::Tunnel {
            "MASQUE"
        } else if resolved_ip.is_some() {
            "DoH"
        } else {
            ""
        };
        let latency_ms = (pre_hello_elapsed + tls_started.elapsed()).as_millis() as u64;
        self.telemetry.record_event(
            &hostname,
            used_strategy.as_str(),
            true,
            latency_ms,
            note,
        );
        self.telemetry.add_bytes(first_resp_len as u64, false);
        client.write_all(&first_resp).await?;
        client.flush().await?;

        let stall_watch = if used_strategy != Strategy::Tunnel
            && self.tunnel_ready.load(Ordering::Relaxed)
            && self.frag_roots.lock().is_empty()
            && first_resp_len < 200
            && !is_known_direct
            && !domain_matches_static(&hostname, STRICT_DIRECT_DOMAINS)
        {
            Some(Duration::from_millis(4500))
        } else {
            None
        };

        let stalled = bridge_streams(client, final_upstream, self.telemetry.clone(), stall_watch).await;
        if stalled {
            self.tunnel_hosts.lock().insert(hostname);
        }
        Ok(())
    }
}

/// Reads HTTP request headers in 4 KB chunks (1 syscall instead of ~400) and returns
/// `(header_bytes_including_crlfcrlf, any_trailing_bytes_in_same_packet)`.
async fn read_http_head_buffered(stream: &mut TcpStream) -> io::Result<(Vec<u8>, Vec<u8>)> {
    let mut buf = Vec::with_capacity(1024);
    let mut chunk = [0u8; 4096];
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let n = stream.read(&mut chunk).await?;
            if n == 0 {
                return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "eof before header end"));
            }
            let prev_len = buf.len();
            buf.extend_from_slice(&chunk[..n]);
            let search_from = prev_len.saturating_sub(3);
            if let Some(pos) = buf[search_from..].windows(4).position(|w| w == b"\r\n\r\n") {
                let split = search_from + pos + 4;
                let trailing = buf.split_off(split);
                return Ok((buf, trailing));
            }
            if buf.len() > 16384 {
                return Err(io::Error::new(io::ErrorKind::InvalidData, "header too large"));
            }
        }
    })
    .await
    .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "request header timeout"))?
}

/// Computes the adaptive speculative-tunnel stagger delay from observed TCP connect RTT.
/// Fast fiber (~30 ms RTT) hedges at 1.1 s; slower campus/mobile (~350 ms RTT) waits up to 1.7 s
/// so working DIRECT/DPI sites finish cleanly without waiting on sequential timeouts.
fn compute_hedge_delay(connect_rtt: Duration) -> Duration {
    Duration::from_millis((connect_rtt.as_millis() as u64 * 4).clamp(1100, 1700))
}

fn root_domain(host: &str) -> String {
    let parts: Vec<&str> = host.split('.').collect();
    if parts.len() >= 2 {
        format!("{}.{}", parts[parts.len() - 2], parts[parts.len() - 1])
    } else {
        host.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tunnel_promotion_learns_unseen_blocked_hosts_immediately_and_never_locks_direct_hosts() {
        let srv = ProxyServer::new(&AppConfig::default(), false);
        let t0 = Instant::now();

        // An unseen host that never succeeded DIRECT promotes on first tunnel fallback
        // so repeat requests (e.g. F5) skip the hedge wait and open at raw tunnel RTT.
        srv.note_tunnel_fallback_at("cdn.example.org", t0);
        assert!(srv.tunnel_hosts.lock().contains("cdn.example.org"));
        assert_eq!(srv.strategies.get("cdn.example.org"), Some(Strategy::Tunnel));

        // A host already proven DIRECT resists parallel burst timeouts (e.g. 5 simultaneous download segments)
        srv.direct_hosts.lock().insert("fafda.to".to_string());
        for _ in 0..5 {
            srv.note_tunnel_fallback_at("fafda.to", t0);
        }
        assert!(!srv.tunnel_hosts.lock().contains("fafda.to"));
        assert!(srv.direct_hosts.lock().contains("fafda.to"));

        // But if DIRECT genuinely keeps failing 3 separate times (>= 5s apart) with zero DIRECT successes,
        // it cleanly evicts from direct_hosts and promotes to tunnel_hosts.
        srv.note_tunnel_fallback_at("fafda.to", t0 + Duration::from_secs(6));
        assert!(!srv.tunnel_hosts.lock().contains("fafda.to"));
        srv.note_tunnel_fallback_at("fafda.to", t0 + Duration::from_secs(12));
        assert!(srv.tunnel_hosts.lock().contains("fafda.to"));
        assert!(!srv.direct_hosts.lock().contains("fafda.to"));
    }

    #[test]
    fn google_and_youtube_match_strict_direct_domains() {
        assert!(domain_matches_static("www.google.com", STRICT_DIRECT_DOMAINS));
        assert!(domain_matches_static(
            "oauthaccountmanager.googleapis.com",
            STRICT_DIRECT_DOMAINS
        ));
        assert!(domain_matches_static("rr1---sn.googlevideo.com", STRICT_DIRECT_DOMAINS));
        assert!(!domain_matches_static("discord.com", STRICT_DIRECT_DOMAINS));
    }

    #[test]
    fn adaptive_hedge_delay_stays_within_safe_bounds() {
        assert_eq!(compute_hedge_delay(Duration::from_millis(25)), Duration::from_millis(1100));
        assert_eq!(compute_hedge_delay(Duration::from_millis(350)), Duration::from_millis(1400));
        assert_eq!(compute_hedge_delay(Duration::from_millis(900)), Duration::from_millis(1700));
    }

    #[test]
    fn root_strategy_seeding_inherits_for_unseen_subdomains() {
        let srv = ProxyServer::new(&AppConfig::default(), false);
        srv.flush_caches(false);
        srv.strategies.set("cdn.example-dpi.net", Strategy::TcpFrag, false);
        srv.seed_root_strategies_from_cache();
        assert_eq!(
            srv.root_frag_strategy.lock().get("example-dpi.net").copied(),
            Some(Strategy::TcpFrag)
        );
        assert!(srv.frag_roots.lock().contains("example-dpi.net"));
    }
}
