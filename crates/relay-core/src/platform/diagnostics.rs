use crate::config::PROXY_HOST;
use serde::Serialize;
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Serialize)]
pub struct DiagnosticTarget {
    pub name: String,
    pub url: String,
    pub ok: bool,
    pub status_code: u16,
    pub latency_ms: u64,
    pub detail: String,
}

const TARGETS: &[(&str, &str)] = &[
    ("Discord", "https://discord.com/api/v10/gateway"),
    ("Roblox", "https://www.roblox.com/"),
    ("Steam Store", "https://store.steampowered.com/"),
    ("Epic Games", "https://store.epicgames.com/"),
    ("Cloudflare DoH", "https://1.1.1.1/dns-query?name=cloudflare.com&type=A"),
];

/// Runs parallel HTTPS reachability and latency probes through the active Relay proxy (or direct if offline).
pub async fn run_diagnostics(proxy_port: Option<u16>) -> Vec<DiagnosticTarget> {
    let mut builder = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(5))
        .timeout(Duration::from_secs(8))
        .user_agent("Relay/3.0");

    if let Some(port) = proxy_port {
        if let Ok(p) = reqwest::Proxy::all(format!("http://{PROXY_HOST}:{port}")) {
            builder = builder.proxy(p);
        }
    } else {
        builder = builder.no_proxy();
    }

    let Ok(client) = builder.build() else {
        return Vec::new();
    };

    let mut handles = Vec::with_capacity(TARGETS.len());
    for &(name, url) in TARGETS {
        let client = client.clone();
        handles.push(tokio::spawn(async move {
            let started = Instant::now();
            let req = if name == "Cloudflare DoH" {
                client.get(url).header("accept", "application/dns-json")
            } else {
                client.get(url)
            };
            match req.send().await {
                Ok(resp) => {
                    let code = resp.status().as_u16();
                    let ok = code < 500;
                    DiagnosticTarget {
                        name: name.to_string(),
                        url: url.to_string(),
                        ok,
                        status_code: code,
                        latency_ms: started.elapsed().as_millis() as u64,
                        detail: if ok { format!("HTTP {code}") } else { format!("HTTP {code}") },
                    }
                }
                Err(e) => DiagnosticTarget {
                    name: name.to_string(),
                    url: url.to_string(),
                    ok: false,
                    status_code: 0,
                    latency_ms: started.elapsed().as_millis() as u64,
                    detail: e.to_string(),
                },
            }
        }));
    }

    let mut out = Vec::with_capacity(handles.len());
    for h in handles {
        if let Ok(item) = h.await {
            out.push(item);
        }
    }
    out
}
