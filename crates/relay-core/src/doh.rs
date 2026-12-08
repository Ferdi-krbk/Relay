use parking_lot::Mutex;
use serde::Deserialize;
use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::Notify;

/// Direct-IP DoH endpoints (zero bootstrap DNS dependency).
const DOH_ENDPOINTS: &[(&str, &str)] = &[
    ("https://1.1.1.1/dns-query", "cloudflare"),
    ("https://8.8.8.8/resolve", "google"),
    ("https://9.9.9.9:5053/dns-query", "quad9"),
];

const POSITIVE_TTL: Duration = Duration::from_secs(300);
const NEGATIVE_TTL: Duration = Duration::from_secs(20);
const CIRCUIT_BREAKER_THRESHOLD: u32 = 3;
const CIRCUIT_BREAKER_COOLDOWN: Duration = Duration::from_secs(45);

#[derive(Debug, Deserialize)]
struct DohResponse {
    #[serde(rename = "Status", default)]
    status: i32,
    #[serde(rename = "Answer", default)]
    answer: Vec<DohAnswer>,
}

#[derive(Debug, Deserialize)]
struct DohAnswer {
    #[serde(rename = "type", default)]
    rtype: u16,
    #[serde(default)]
    data: String,
}

#[derive(Clone)]
struct CacheEntry {
    ips: Vec<IpAddr>,
    expires_at: Instant,
}

#[derive(Default)]
struct EndpointHealth {
    consecutive_failures: u32,
    open_until: Option<Instant>,
}

pub struct DohResolver {
    client: reqwest::Client,
    enabled: AtomicBool,
    ipv6_enabled: AtomicBool,
    cache: Mutex<HashMap<String, CacheEntry>>,
    inflight: Mutex<HashMap<String, Arc<Notify>>>,
    health: Mutex<Vec<EndpointHealth>>,
    hits: AtomicU64,
    fallbacks: AtomicU64,
}

impl DohResolver {
    pub fn new(enabled: bool, ipv6_enabled: bool) -> Self {
        let client = reqwest::Client::builder()
            .no_proxy()
            .pool_idle_timeout(Duration::from_secs(45))
            .pool_max_idle_per_host(4)
            .tcp_keepalive(Duration::from_secs(15))
            .http2_keep_alive_interval(Some(Duration::from_secs(20)))
            .http2_keep_alive_timeout(Duration::from_secs(5))
            .http2_keep_alive_while_idle(true)
            .connect_timeout(Duration::from_millis(1500))
            .timeout(Duration::from_millis(2200))
            .build()
            .expect("reqwest DoH client");

        Self {
            client,
            enabled: AtomicBool::new(enabled),
            ipv6_enabled: AtomicBool::new(ipv6_enabled),
            cache: Mutex::new(HashMap::new()),
            inflight: Mutex::new(HashMap::new()),
            health: Mutex::new(vec![
                EndpointHealth::default(),
                EndpointHealth::default(),
                EndpointHealth::default(),
            ]),
            hits: AtomicU64::new(0),
            fallbacks: AtomicU64::new(0),
        }
    }

    pub fn is_enabled(&self) -> bool {
        self.enabled.load(Ordering::Relaxed)
    }

    pub fn set_enabled(&self, enabled: bool) {
        self.enabled.store(enabled, Ordering::Relaxed);
    }

    pub fn set_ipv6_enabled(&self, enabled: bool) {
        self.ipv6_enabled.store(enabled, Ordering::Relaxed);
    }

    pub fn hits(&self) -> u64 {
        self.hits.load(Ordering::Relaxed)
    }

    pub fn fallbacks(&self) -> u64 {
        self.fallbacks.load(Ordering::Relaxed)
    }

    pub fn flush(&self) {
        self.cache.lock().clear();
        for h in self.health.lock().iter_mut() {
            h.consecutive_failures = 0;
            h.open_until = None;
        }
    }

    pub async fn prewarm(&self) {
        if !self.is_enabled() {
            return;
        }
        let _ = self.resolve_all("cloudflare.com").await;
    }

    /// Resolves primary IP (preferring IPv4 first or interleaving IPv6 for Happy Eyeballs).
    pub async fn resolve(&self, host: &str) -> Option<IpAddr> {
        self.resolve_all(host).await.into_iter().next()
    }

    /// Resolves ordered list of IPs (Happy Eyeballs RFC 8305 interleaved IPv6/IPv4 when enabled).
    pub async fn resolve_all(&self, host: &str) -> Vec<IpAddr> {
        if !self.is_enabled() {
            return Vec::new();
        }
        let clean = host.trim().trim_end_matches('.').to_ascii_lowercase();
        if clean.is_empty() {
            return Vec::new();
        }
        if let Ok(ip) = clean.parse::<IpAddr>() {
            return vec![ip];
        }

        // Fast cache check
        if let Some(ips) = self.get_cached(&clean) {
            return ips;
        }

        // In-flight deduplication
        let (notify, is_leader) = {
            let mut map = self.inflight.lock();
            if let Some(existing) = map.get(&clean) {
                (existing.clone(), false)
            } else {
                let n = Arc::new(Notify::new());
                map.insert(clean.clone(), n.clone());
                (n, true)
            }
        };

        if !is_leader {
            notify.notified().await;
            return self.get_cached(&clean).unwrap_or_default();
        }

        let result = self.query_with_failover(&clean).await;
        {
            let mut cache = self.cache.lock();
            let ttl = if result.is_empty() { NEGATIVE_TTL } else { POSITIVE_TTL };
            cache.insert(
                clean.clone(),
                CacheEntry {
                    ips: result.clone(),
                    expires_at: Instant::now() + ttl,
                },
            );
        }
        {
            let mut map = self.inflight.lock();
            map.remove(&clean);
        }
        notify.notify_waiters();
        result
    }

    fn get_cached(&self, host: &str) -> Option<Vec<IpAddr>> {
        let mut cache = self.cache.lock();
        if let Some(entry) = cache.get(host) {
            if Instant::now() < entry.expires_at {
                return Some(entry.ips.clone());
            }
            cache.remove(host);
        }
        None
    }

    async fn query_with_failover(&self, host: &str) -> Vec<IpAddr> {
        let use_v6 = self.ipv6_enabled.load(Ordering::Relaxed);
        for (idx, (base_url, _name)) in DOH_ENDPOINTS.iter().enumerate() {
            if self.is_circuit_open(idx) {
                continue;
            }
            if idx > 0 {
                self.fallbacks.fetch_add(1, Ordering::Relaxed);
            }
            // Fast path: query A first (IPv4 is preferred for DPI fragmentation);
            // only fall back to AAAA if A returns empty so we never wait on slower AAAA RTT.
            match self.query_single(base_url, host, "A").await {
                Ok(v4) if !v4.is_empty() => {
                    self.record_success(idx);
                    self.hits.fetch_add(1, Ordering::Relaxed);
                    return v4;
                }
                Ok(_) if use_v6 => {
                    if let Ok(v6) = self.query_single(base_url, host, "AAAA").await {
                        if !v6.is_empty() {
                            self.record_success(idx);
                            self.hits.fetch_add(1, Ordering::Relaxed);
                            return v6;
                        }
                    }
                    self.record_success(idx);
                    return Vec::new();
                }
                Ok(_) => {
                    self.record_success(idx);
                    return Vec::new();
                }
                Err(_) => {
                    self.record_failure(idx);
                }
            }
        }
        Vec::new()
    }

    async fn query_single(&self, base_url: &str, host: &str, qtype: &str) -> Result<Vec<IpAddr>, reqwest::Error> {
        let resp = self
            .client
            .get(base_url)
            .header("accept", "application/dns-json")
            .query(&[("name", host), ("type", qtype)])
            .send()
            .await?
            .error_for_status()?
            .json::<DohResponse>()
            .await?;

        if resp.status != 0 {
            return Ok(Vec::new());
        }
        let wanted_type: u16 = if qtype == "AAAA" { 28 } else { 1 };
        let ips = resp
            .answer
            .into_iter()
            .filter(|a| a.rtype == wanted_type)
            .filter_map(|a| a.data.parse::<IpAddr>().ok())
            .collect();
        Ok(ips)
    }

    fn is_circuit_open(&self, idx: usize) -> bool {
        let mut h = self.health.lock();
        if let Some(until) = h[idx].open_until {
            if Instant::now() < until {
                return true;
            }
            h[idx].open_until = None;
            h[idx].consecutive_failures = 0;
        }
        false
    }

    fn record_success(&self, idx: usize) {
        let mut h = self.health.lock();
        h[idx].consecutive_failures = 0;
        h[idx].open_until = None;
    }

    fn record_failure(&self, idx: usize) {
        let mut h = self.health.lock();
        h[idx].consecutive_failures += 1;
        if h[idx].consecutive_failures >= CIRCUIT_BREAKER_THRESHOLD {
            h[idx].open_until = Some(Instant::now() + CIRCUIT_BREAKER_COOLDOWN);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::Ipv4Addr;

    #[tokio::test]
    async fn literal_ip_bypasses_network() {
        let r = DohResolver::new(true, true);
        let ip = r.resolve("1.1.1.1").await;
        assert_eq!(ip, Some(IpAddr::V4(Ipv4Addr::new(1, 1, 1, 1))));
    }
}
