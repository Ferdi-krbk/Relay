use parking_lot::Mutex;
use serde::Deserialize;
use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::Notify;
use tokio::task::JoinSet;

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
/// If the fastest healthy DoH endpoint does not respond within this delay, hedge the next one.
/// Keeps healthy lookups at 1 request (zero spam) while avoiding 2.2s stalls on degraded peers.
const HEDGE_DELAY: Duration = Duration::from_millis(250);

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
    ewma_ms: Option<u64>,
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
            h.ewma_ms = None;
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

    /// Returns healthy endpoint indices ordered by lowest EWMA RTT (unmeasured = 100 ms).
    /// Falls back to all endpoints if every circuit breaker is currently open.
    fn ordered_healthy_endpoints(&self) -> Vec<usize> {
        let now = Instant::now();
        let mut h = self.health.lock();
        let mut healthy: Vec<(usize, u64)> = Vec::with_capacity(DOH_ENDPOINTS.len());
        for (idx, entry) in h.iter_mut().enumerate() {
            if let Some(until) = entry.open_until {
                if now < until {
                    continue;
                }
                entry.open_until = None;
                entry.consecutive_failures = 0;
            }
            healthy.push((idx, entry.ewma_ms.unwrap_or(100)));
        }
        if healthy.is_empty() {
            return (0..DOH_ENDPOINTS.len()).collect();
        }
        healthy.sort_by_key(|&(idx, rtt)| (rtt, idx));
        healthy.into_iter().map(|(idx, _)| idx).collect()
    }

    async fn query_with_failover(&self, host: &str) -> Vec<IpAddr> {
        let use_v6 = self.ipv6_enabled.load(Ordering::Relaxed);
        let order = self.ordered_healthy_endpoints();
        if order.is_empty() {
            return Vec::new();
        }

        let started_all = Instant::now();
        let mut join_set: JoinSet<(usize, u64, Result<Vec<IpAddr>, reqwest::Error>)> = JoinSet::new();
        let mut next_pos = 0usize;

        let spawn_next = |pos: usize,
                          set: &mut JoinSet<(usize, u64, Result<Vec<IpAddr>, reqwest::Error>)>| {
            let idx = order[pos];
            let base_url = DOH_ENDPOINTS[idx].0;
            let client = self.client.clone();
            let host_owned = host.to_string();
            set.spawn(async move {
                let t0 = Instant::now();
                let res = query_endpoint(&client, base_url, &host_owned, use_v6).await;
                let elapsed_ms = t0.elapsed().as_millis().min(u64::MAX as u128) as u64;
                (idx, elapsed_ms, res)
            });
        };

        // Launch fastest healthy endpoint immediately.
        spawn_next(next_pos, &mut join_set);
        next_pos += 1;

        let hedge_sleep = tokio::time::sleep(HEDGE_DELAY);
        tokio::pin!(hedge_sleep);

        while next_pos < order.len() || !join_set.is_empty() {
            tokio::select! {
                res = join_set.join_next(), if !join_set.is_empty() => {
                    match res {
                        Some(Ok((idx, elapsed_ms, Ok(ips)))) => {
                            self.record_success(idx, elapsed_ms);
                            if idx != order[0] {
                                // Nudge the bypassed leader's RTT so subsequent queries prefer the faster winner.
                                let total_ms = started_all.elapsed().as_millis().min(u64::MAX as u128) as u64;
                                self.note_slow(order[0], total_ms);
                            }
                            if !ips.is_empty() {
                                self.hits.fetch_add(1, Ordering::Relaxed);
                            }
                            join_set.abort_all();
                            return ips;
                        }
                        Some(Ok((idx, _, Err(_)))) => {
                            self.record_failure(idx);
                            if next_pos < order.len() {
                                self.fallbacks.fetch_add(1, Ordering::Relaxed);
                                spawn_next(next_pos, &mut join_set);
                                next_pos += 1;
                                hedge_sleep.as_mut().reset(tokio::time::Instant::now() + HEDGE_DELAY);
                            }
                        }
                        Some(Err(_)) => {}
                        None => break,
                    }
                }
                _ = &mut hedge_sleep, if next_pos < order.len() => {
                    self.fallbacks.fetch_add(1, Ordering::Relaxed);
                    spawn_next(next_pos, &mut join_set);
                    next_pos += 1;
                    hedge_sleep.as_mut().reset(tokio::time::Instant::now() + HEDGE_DELAY);
                }
            }
        }
        Vec::new()
    }

    fn record_success(&self, idx: usize, elapsed_ms: u64) {
        let mut h = self.health.lock();
        let entry = &mut h[idx];
        entry.consecutive_failures = 0;
        entry.open_until = None;
        entry.ewma_ms = Some(match entry.ewma_ms {
            Some(prev) => (prev * 3 + elapsed_ms) / 4,
            None => elapsed_ms,
        });
    }

    fn note_slow(&self, idx: usize, observed_ms: u64) {
        let mut h = self.health.lock();
        let entry = &mut h[idx];
        let floor = observed_ms.max(HEDGE_DELAY.as_millis() as u64);
        entry.ewma_ms = Some(match entry.ewma_ms {
            Some(prev) => prev.max(floor),
            None => floor,
        });
    }

    fn record_failure(&self, idx: usize) {
        let mut h = self.health.lock();
        let entry = &mut h[idx];
        entry.consecutive_failures += 1;
        entry.ewma_ms = Some(match entry.ewma_ms {
            Some(prev) => (prev + 1000).min(4000),
            None => 1500,
        });
        if entry.consecutive_failures >= CIRCUIT_BREAKER_THRESHOLD {
            entry.open_until = Some(Instant::now() + CIRCUIT_BREAKER_COOLDOWN);
        }
    }
}

async fn query_endpoint(
    client: &reqwest::Client,
    base_url: &str,
    host: &str,
    use_v6: bool,
) -> Result<Vec<IpAddr>, reqwest::Error> {
    // Fast path: query A first (IPv4 is preferred for DPI fragmentation);
    // only fall back to AAAA if A returns empty so we never wait on slower AAAA RTT.
    let v4 = query_single(client, base_url, host, "A").await?;
    if !v4.is_empty() {
        return Ok(v4);
    }
    if use_v6 {
        let v6 = query_single(client, base_url, host, "AAAA").await?;
        return Ok(v6);
    }
    Ok(Vec::new())
}

async fn query_single(
    client: &reqwest::Client,
    base_url: &str,
    host: &str,
    qtype: &str,
) -> Result<Vec<IpAddr>, reqwest::Error> {
    let resp = client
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

    #[test]
    fn ewma_ordering_demotes_slow_or_failed_endpoint() {
        let r = DohResolver::new(true, false);
        assert_eq!(r.ordered_healthy_endpoints(), vec![0, 1, 2]);
        // Endpoint 0 stalls and gets hedged out by endpoint 1 (35ms).
        r.note_slow(0, 320);
        r.record_success(1, 35);
        assert_eq!(r.ordered_healthy_endpoints(), vec![1, 2, 0]);
        // Endpoint 1 fails once -> demoted below 2 (unmeasured 100ms) and 0 (320ms).
        r.record_failure(1);
        assert_eq!(r.ordered_healthy_endpoints()[0], 2);
        // flush resets EWMA scores back to default order.
        r.flush();
        assert_eq!(r.ordered_healthy_endpoints(), vec![0, 1, 2]);
    }
}
