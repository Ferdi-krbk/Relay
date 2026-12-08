use parking_lot::Mutex;
use serde::Serialize;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

const MAX_EVENTS: usize = 40;
const MAX_SPARKLINE: usize = 30;

#[derive(Debug, Clone, Serialize)]
pub struct ConnectionEvent {
    pub timestamp: u64,
    pub host: String,
    pub strategy: String,
    pub ok: bool,
    pub latency_ms: u64,
    pub note: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct TelemetrySnapshot {
    pub uptime_sec: u64,
    pub mode: String,
    pub doh_enabled: bool,
    pub tunnel_ready: bool,
    pub active_connections: u64,
    pub total_connections: u64,
    pub bytes_up: u64,
    pub bytes_down: u64,
    pub bps_up: u64,
    pub bps_down: u64,
    pub sparkline_down: Vec<u64>,
    pub sparkline_up: Vec<u64>,
    pub direct_count: u64,
    pub tcp_frag_count: u64,
    pub tls_record_count: u64,
    pub tunnel_count: u64,
    pub failed_count: u64,
    pub doh_hits: u64,
    pub doh_fallbacks: u64,
    pub cached_hosts: usize,
    pub events: Vec<ConnectionEvent>,
}

struct RateState {
    last_sample: Instant,
    last_up: u64,
    last_down: u64,
    bps_up: u64,
    bps_down: u64,
    sparkline_down: VecDeque<u64>,
    sparkline_up: VecDeque<u64>,
}

pub struct Telemetry {
    started_at: Instant,
    mode: Mutex<String>,
    doh_enabled: AtomicBool,
    tunnel_ready: AtomicBool,
    active_connections: AtomicU64,
    total_connections: AtomicU64,
    bytes_up: AtomicU64,
    bytes_down: AtomicU64,
    direct_count: AtomicU64,
    tcp_frag_count: AtomicU64,
    tls_record_count: AtomicU64,
    tunnel_count: AtomicU64,
    failed_count: AtomicU64,
    events: Mutex<VecDeque<ConnectionEvent>>,
    rate: Mutex<RateState>,
}

impl Telemetry {
    pub fn new(mode: &str, doh_enabled: bool) -> Self {
        Self {
            started_at: Instant::now(),
            mode: Mutex::new(mode.to_string()),
            doh_enabled: AtomicBool::new(doh_enabled),
            tunnel_ready: AtomicBool::new(false),
            active_connections: AtomicU64::new(0),
            total_connections: AtomicU64::new(0),
            bytes_up: AtomicU64::new(0),
            bytes_down: AtomicU64::new(0),
            direct_count: AtomicU64::new(0),
            tcp_frag_count: AtomicU64::new(0),
            tls_record_count: AtomicU64::new(0),
            tunnel_count: AtomicU64::new(0),
            failed_count: AtomicU64::new(0),
            events: Mutex::new(VecDeque::with_capacity(MAX_EVENTS)),
            rate: Mutex::new(RateState {
                last_sample: Instant::now(),
                last_up: 0,
                last_down: 0,
                bps_up: 0,
                bps_down: 0,
                sparkline_down: VecDeque::from(vec![0; MAX_SPARKLINE]),
                sparkline_up: VecDeque::from(vec![0; MAX_SPARKLINE]),
            }),
        }
    }

    pub fn set_mode(&self, mode: &str) {
        *self.mode.lock() = mode.to_string();
    }

    pub fn set_doh_enabled(&self, enabled: bool) {
        self.doh_enabled.store(enabled, Ordering::Relaxed);
    }

    pub fn set_tunnel_ready(&self, ready: bool) {
        self.tunnel_ready.store(ready, Ordering::Relaxed);
    }

    pub fn on_connection_open(&self) {
        self.active_connections.fetch_add(1, Ordering::Relaxed);
        self.total_connections.fetch_add(1, Ordering::Relaxed);
    }

    pub fn on_connection_close(&self) {
        let _ = self
            .active_connections
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |v| Some(v.saturating_sub(1)));
    }

    pub fn add_bytes(&self, count: u64, is_upload: bool) {
        if is_upload {
            self.bytes_up.fetch_add(count, Ordering::Relaxed);
        } else {
            self.bytes_down.fetch_add(count, Ordering::Relaxed);
        }
    }

    pub fn record_event(&self, host: &str, strategy: &str, ok: bool, latency_ms: u64, note: &str) {
        match strategy {
            "direct" => {
                self.direct_count.fetch_add(1, Ordering::Relaxed);
            }
            "tcp_frag" => {
                self.tcp_frag_count.fetch_add(1, Ordering::Relaxed);
            }
            "tls_record" => {
                self.tls_record_count.fetch_add(1, Ordering::Relaxed);
            }
            "tunnel" => {
                self.tunnel_count.fetch_add(1, Ordering::Relaxed);
            }
            _ => {
                self.failed_count.fetch_add(1, Ordering::Relaxed);
            }
        }

        let ts = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);

        let mut ev = self.events.lock();
        if ev.len() >= MAX_EVENTS {
            ev.pop_back();
        }
        ev.push_front(ConnectionEvent {
            timestamp: ts,
            host: host.to_string(),
            strategy: strategy.to_string(),
            ok,
            latency_ms,
            note: note.to_string(),
        });
    }

    pub fn sample_rates(&self) -> (u64, u64) {
        let up = self.bytes_up.load(Ordering::Relaxed);
        let down = self.bytes_down.load(Ordering::Relaxed);
        let mut r = self.rate.lock();
        let elapsed = r.last_sample.elapsed().as_secs_f64();
        if elapsed >= 0.45 {
            let bps_up = ((up.saturating_sub(r.last_up)) as f64 / elapsed) as u64;
            let bps_down = ((down.saturating_sub(r.last_down)) as f64 / elapsed) as u64;
            r.bps_up = bps_up;
            r.bps_down = bps_down;
            r.last_up = up;
            r.last_down = down;
            r.last_sample = Instant::now();
            if r.sparkline_down.len() >= MAX_SPARKLINE {
                r.sparkline_down.pop_front();
            }
            r.sparkline_down.push_back(bps_down);
            if r.sparkline_up.len() >= MAX_SPARKLINE {
                r.sparkline_up.pop_front();
            }
            r.sparkline_up.push_back(bps_up);
        }
        (r.bps_up, r.bps_down)
    }

    pub fn snapshot(&self, doh_hits: u64, doh_fallbacks: u64, cached_hosts: usize) -> TelemetrySnapshot {
        let (bps_up, bps_down) = self.sample_rates();
        let (spark_down, spark_up) = {
            let r = self.rate.lock();
            (
                r.sparkline_down.iter().copied().collect(),
                r.sparkline_up.iter().copied().collect(),
            )
        };
        let events = self.events.lock().iter().cloned().collect();
        TelemetrySnapshot {
            uptime_sec: self.started_at.elapsed().as_secs(),
            mode: self.mode.lock().clone(),
            doh_enabled: self.doh_enabled.load(Ordering::Relaxed),
            tunnel_ready: self.tunnel_ready.load(Ordering::Relaxed),
            active_connections: self.active_connections.load(Ordering::Relaxed),
            total_connections: self.total_connections.load(Ordering::Relaxed),
            bytes_up: self.bytes_up.load(Ordering::Relaxed),
            bytes_down: self.bytes_down.load(Ordering::Relaxed),
            bps_up,
            bps_down,
            sparkline_down: spark_down,
            sparkline_up: spark_up,
            direct_count: self.direct_count.load(Ordering::Relaxed),
            tcp_frag_count: self.tcp_frag_count.load(Ordering::Relaxed),
            tls_record_count: self.tls_record_count.load(Ordering::Relaxed),
            tunnel_count: self.tunnel_count.load(Ordering::Relaxed),
            failed_count: self.failed_count.load(Ordering::Relaxed),
            doh_hits,
            doh_fallbacks,
            cached_hosts,
            events,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ring_buffer_caps_at_40_and_counts_strategies() {
        let t = Telemetry::new("auto", true);
        for i in 0..55 {
            t.record_event(&format!("h{i}.example.com"), "tcp_frag", true, 25, "DoH");
        }
        let snap = t.snapshot(10, 1, 5);
        assert_eq!(snap.events.len(), 40);
        assert_eq!(snap.tcp_frag_count, 55);
        assert_eq!(snap.events[0].host, "h54.example.com");
    }
}
