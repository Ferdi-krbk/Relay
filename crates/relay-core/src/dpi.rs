use crate::pipe::open_upstream;
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::io;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

const STRATEGY_TTL: Duration = Duration::from_secs(3600);
const PERSIST_TTL_SECS: u64 = 7 * 24 * 3600;
const MAX_CACHE_ENTRIES: usize = 2048;
const MIN_SNI_SPLIT_PAUSE: Duration = Duration::from_millis(8);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Strategy {
    Direct,
    TcpFrag,
    TlsRecord,
    Tunnel,
}

impl Strategy {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Direct => "direct",
            Self::TcpFrag => "tcp_frag",
            Self::TlsRecord => "tls_record",
            Self::Tunnel => "tunnel",
        }
    }

    pub fn from_str_lossy(s: &str) -> Option<Self> {
        match s {
            "direct" => Some(Self::Direct),
            "tcp_frag" => Some(Self::TcpFrag),
            "tls_record" => Some(Self::TlsRecord),
            "tunnel" => Some(Self::Tunnel),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct PersistedEntry {
    strategy: String,
    #[serde(default)]
    ts: u64,
    #[serde(default)]
    expires_at: f64,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct PersistedFile {
    #[serde(default)]
    networks: HashMap<String, HashMap<String, PersistedEntry>>,
    // Relay v2 compatibility fields
    #[serde(default)]
    network_id: Option<String>,
    #[serde(default)]
    entries: HashMap<String, PersistedEntry>,
}

struct CachedStrategy {
    strategy: Strategy,
    expires_at: Instant,
}

/// Bounded thread-safe per-host strategy cache with non-blocking 7-day disk persistence.
/// Reads both Relay v2 (`network_id`/`entries`) and v3 (`networks`) schemas seamlessly.
pub struct StrategyCache {
    mem: Mutex<HashMap<String, CachedStrategy>>,
    network_id: Mutex<String>,
    persist_path: Option<PathBuf>,
    disk_lock: Arc<Mutex<()>>,
}

impl StrategyCache {
    pub fn new(persist_path: Option<PathBuf>, network_id: String) -> Self {
        let cache = Self {
            mem: Mutex::new(HashMap::new()),
            network_id: Mutex::new(network_id),
            persist_path,
            disk_lock: Arc::new(Mutex::new(())),
        };
        cache.load_from_disk();
        cache
    }

    pub fn len(&self) -> usize {
        self.mem.lock().len()
    }

    pub fn is_empty(&self) -> bool {
        self.mem.lock().is_empty()
    }

    /// Returns all currently valid learned DPI fragmentation entries (`TcpFrag` / `TlsRecord`)
    /// so `ProxyServer` can immediately seed root-domain strategy inheritance on startup.
    pub fn learned_frag_entries(&self) -> Vec<(String, Strategy)> {
        let now = Instant::now();
        self.mem
            .lock()
            .iter()
            .filter(|(_, v)| {
                v.expires_at > now && matches!(v.strategy, Strategy::TcpFrag | Strategy::TlsRecord)
            })
            .map(|(h, v)| (h.clone(), v.strategy))
            .collect()
    }

    pub fn set_network_id(&self, net_id: String) {
        {
            let mut cur = self.network_id.lock();
            if *cur == net_id {
                return;
            }
            *cur = net_id;
        }
        self.mem.lock().clear();
        self.load_from_disk();
    }

    pub fn get(&self, host: &str) -> Option<Strategy> {
        let mut mem = self.mem.lock();
        if let Some(entry) = mem.get(host) {
            if Instant::now() < entry.expires_at {
                return Some(entry.strategy);
            }
            mem.remove(host);
        }
        None
    }

    pub fn set(&self, host: &str, strategy: Strategy, persist: bool) {
        let prev = {
            let mut mem = self.mem.lock();
            if mem.len() >= MAX_CACHE_ENTRIES {
                let now = Instant::now();
                mem.retain(|_, v| v.expires_at > now);
                if mem.len() >= MAX_CACHE_ENTRIES {
                    mem.clear();
                }
            }
            let prev = mem.get(host).map(|e| e.strategy);
            mem.insert(
                host.to_string(),
                CachedStrategy {
                    strategy,
                    expires_at: Instant::now() + STRATEGY_TTL,
                },
            );
            prev
        };
        if persist && prev != Some(strategy) && matches!(strategy, Strategy::TcpFrag | Strategy::TlsRecord) {
            self.save_entry_to_disk_async(host.to_string(), strategy);
        }
    }

    pub fn invalidate(&self, host: &str) {
        self.mem.lock().remove(host);
    }

    pub fn clear(&self, include_persisted: bool) {
        self.mem.lock().clear();
        if include_persisted {
            if let Some(p) = &self.persist_path {
                let _guard = self.disk_lock.lock();
                let _ = std::fs::remove_file(p);
            }
        }
    }

    fn load_from_disk(&self) {
        let Some(path) = &self.persist_path else {
            return;
        };
        let Ok(raw) = std::fs::read_to_string(path) else {
            return;
        };
        let clean_raw = raw.trim_start_matches('\u{feff}');
        let Ok(file) = serde_json::from_str::<PersistedFile>(clean_raw) else {
            return;
        };
        let net_id = self.network_id.lock().clone();
        let now = now_unix();
        let mut mem = self.mem.lock();

        // 1. Load v3 multi-network bucket
        if let Some(hosts) = file.networks.get(&net_id) {
            for (h, entry) in hosts {
                if is_entry_valid(entry, now) {
                    if let Some(strat) = Strategy::from_str_lossy(&entry.strategy) {
                        mem.insert(
                            h.clone(),
                            CachedStrategy {
                                strategy: strat,
                                expires_at: Instant::now() + STRATEGY_TTL,
                            },
                        );
                    }
                }
            }
        }

        // 2. Fallback: import matching v2 single-network `entries`
        if mem.is_empty() && !file.entries.is_empty() {
            let saved_net = file.network_id.as_deref().unwrap_or("");
            if saved_net.is_empty() || saved_net == net_id {
                for (h, entry) in &file.entries {
                    if is_entry_valid(entry, now) {
                        if let Some(strat) = Strategy::from_str_lossy(&entry.strategy) {
                            mem.insert(
                                h.clone(),
                                CachedStrategy {
                                    strategy: strat,
                                    expires_at: Instant::now() + STRATEGY_TTL,
                                },
                            );
                        }
                    }
                }
            }
        }
    }

    fn save_entry_to_disk_async(&self, host: String, strategy: Strategy) {
        let Some(path) = self.persist_path.clone() else {
            return;
        };
        let net_id = self.network_id.lock().clone();
        let lock = self.disk_lock.clone();

        let write_job = move || {
            let _guard = lock.lock();
            let mut file = std::fs::read_to_string(&path)
                .ok()
                .and_then(|s| serde_json::from_str::<PersistedFile>(s.trim_start_matches('\u{feff}')).ok())
                .unwrap_or_default();

            let now = now_unix();
            let bucket = file.networks.entry(net_id).or_default();
            bucket.insert(
                host,
                PersistedEntry {
                    strategy: strategy.as_str().to_string(),
                    ts: now,
                    expires_at: (now + PERSIST_TTL_SECS) as f64,
                },
            );
            bucket.retain(|_, v| is_entry_valid(v, now));

            if let Some(parent) = path.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            if let Ok(json) = serde_json::to_string_pretty(&file) {
                let tmp = path.with_extension("json.tmp");
                if std::fs::write(&tmp, json).is_ok() {
                    let _ = std::fs::rename(&tmp, &path);
                }
            }
        };

        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            handle.spawn_blocking(write_job);
        } else {
            write_job();
        }
    }
}

fn is_entry_valid(entry: &PersistedEntry, now: u64) -> bool {
    if entry.ts > 0 && now.saturating_sub(entry.ts) <= PERSIST_TTL_SECS {
        return true;
    }
    if entry.expires_at > (now as f64) {
        return true;
    }
    false
}

fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// High-resolution wait on Windows (`CREATE_WAITABLE_TIMER_HIGH_RESOLUTION`) so an 8 ms SNI
/// split pause sleeps ~8 ms instead of Windows' sloppy 15.6–31.2 ms default timer tick,
/// with ZERO global timer/battery penalty!
async fn precise_sleep(dur: Duration) {
    if dur.is_zero() {
        return;
    }
    #[cfg(windows)]
    {
        if dur <= Duration::from_millis(50) {
            let ok = tokio::task::spawn_blocking(move || win32_high_res_sleep(dur))
                .await
                .unwrap_or(false);
            if ok {
                return;
            }
        }
    }
    tokio::time::sleep(dur).await;
}

#[cfg(windows)]
fn win32_high_res_sleep(dur: Duration) -> bool {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Threading::{
        CreateWaitableTimerExW, SetWaitableTimer, WaitForSingleObject,
        CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, INFINITE,
    };
    const TIMER_ALL_ACCESS: u32 = 0x001F_0003;

    unsafe {
        let timer = CreateWaitableTimerExW(
            std::ptr::null(),
            std::ptr::null(),
            CREATE_WAITABLE_TIMER_HIGH_RESOLUTION,
            TIMER_ALL_ACCESS,
        );
        if timer.is_null() {
            return false;
        }
        // Negative 100-nanosecond intervals = relative due time
        let due_time: i64 = -((dur.as_nanos() / 100).max(1) as i64);
        let set_ok = SetWaitableTimer(timer, &due_time, 0, None, std::ptr::null(), 0);
        if set_ok != 0 {
            WaitForSingleObject(timer, INFINITE);
        }
        CloseHandle(timer);
        set_ok != 0
    }
}

/// Reads the initial client payload (consuming any buffered `prefix` bytes first)
/// and determines whether it is a complete TLS ClientHello record.
pub async fn read_client_hello(
    stream: &mut TcpStream,
    prefix: &[u8],
) -> io::Result<(Vec<u8>, bool)> {
    let mut header = [0u8; 5];
    let mut offset = 0usize;
    let take_hdr = prefix.len().min(5);
    header[..take_hdr].copy_from_slice(&prefix[..take_hdr]);
    offset += take_hdr;
    if offset < 5 {
        tokio::time::timeout(Duration::from_secs(10), stream.read_exact(&mut header[offset..]))
            .await
            .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "ClientHello header timeout"))??;
    }

    let extra_after_hdr = if prefix.len() > 5 { &prefix[5..] } else { &[] };

    let is_tls_handshake = header[0] == 0x16 && header[1] == 0x03 && header[2] <= 0x04;
    if !is_tls_handshake {
        let mut out = Vec::with_capacity(5 + extra_after_hdr.len());
        out.extend_from_slice(&header);
        out.extend_from_slice(extra_after_hdr);
        return Ok((out, false));
    }

    let rec_len = u16::from_be_bytes([header[3], header[4]]) as usize;
    if rec_len == 0 || rec_len > 16384 + 2048 {
        let mut out = Vec::with_capacity(5 + extra_after_hdr.len());
        out.extend_from_slice(&header);
        out.extend_from_slice(extra_after_hdr);
        return Ok((out, false));
    }

    let mut payload = vec![0u8; 5 + rec_len];
    payload[..5].copy_from_slice(&header);
    let take_body = extra_after_hdr.len().min(rec_len);
    payload[5..5 + take_body].copy_from_slice(&extra_after_hdr[..take_body]);
    if take_body < rec_len {
        tokio::time::timeout(
            Duration::from_secs(10),
            stream.read_exact(&mut payload[5 + take_body..]),
        )
        .await
        .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "ClientHello body timeout"))??;
    }

    let is_client_hello = payload.len() > 5 && payload[5] == 0x01;
    Ok((payload, is_client_hello))
}

/// Finds the byte range of the SNI hostname inside a TLS ClientHello packet.
pub fn find_sni_offset(hello: &[u8], hostname: &str) -> Option<(usize, usize)> {
    let needle = hostname.as_bytes();
    if needle.is_empty() || hello.len() < needle.len() + 5 {
        return None;
    }
    hello
        .windows(needle.len())
        .position(|w| w.eq_ignore_ascii_case(needle))
        .map(|pos| (pos, pos + needle.len()))
}

/// Plans multi-cut TCP fragments matching Relay's proven Turkish DPI bypass:
/// cuts at `[1, 2, sni_start, sni_mid, sni_end, len]` and returns `(chunks, sni_mid_chunk_idx)`.
pub fn plan_tcp_fragments(hello: &[u8], hostname: &str) -> (Vec<Vec<u8>>, Option<usize>) {
    if hello.len() < 16 {
        return (vec![hello.to_vec()], None);
    }
    let mut points = vec![1usize, 2usize];
    let sni_mid = if let Some((start, end)) = find_sni_offset(hello, hostname) {
        let mid = start + ((end - start) / 2).max(1);
        points.push(start);
        points.push(mid);
        points.push(end);
        Some(mid)
    } else {
        let mut p = 8;
        while p < hello.len().min(96) {
            points.push(p);
            p += 8;
        }
        None
    };
    points.push(hello.len());
    points.sort_unstable();
    points.dedup();

    let mut chunks = Vec::with_capacity(points.len());
    let mut sni_idx = None;
    let mut start = 0usize;
    for end in points {
        if end <= start || end > hello.len() {
            continue;
        }
        chunks.push(hello[start..end].to_vec());
        if Some(end) == sni_mid {
            sni_idx = Some(chunks.len() - 1);
        }
        start = end;
    }
    (chunks, sni_idx)
}

/// Splits a single TLS ClientHello record into valid TLS sub-records (`[5+2, sni_mid, len]`).
pub fn plan_tls_record_fragments(hello: &[u8], hostname: &str) -> (Vec<Vec<u8>>, Option<usize>) {
    if hello.len() <= 7 || hello[0] != 0x16 {
        return plan_tcp_fragments(hello, hostname);
    }
    let prefix = &hello[..3];
    let mut cuts = vec![5 + 2];
    let sni_mid = if let Some((start, end)) = find_sni_offset(hello, hostname) {
        let mid = start + ((end - start) / 2).max(1);
        if mid > 5 {
            cuts.push(mid);
            Some(mid)
        } else {
            cuts.push(hello.len().min(5 + 40));
            None
        }
    } else {
        cuts.push(hello.len().min(5 + 40));
        None
    };
    cuts.push(hello.len());
    cuts.sort_unstable();
    cuts.dedup();

    let mut frames = Vec::with_capacity(cuts.len());
    let mut sni_idx = None;
    let mut start = 5usize;
    for end in cuts {
        if end <= start || end > hello.len() {
            continue;
        }
        let payload = &hello[start..end];
        let mut rec = Vec::with_capacity(5 + payload.len());
        rec.extend_from_slice(prefix);
        rec.extend_from_slice(&(payload.len() as u16).to_be_bytes());
        rec.extend_from_slice(payload);
        frames.push(rec);
        if Some(end) == sni_mid {
            sni_idx = Some(frames.len() - 1);
        }
        start = end;
    }
    (frames, sni_idx)
}

/// Sends ClientHello using the chosen strategy and reads the initial ServerHello response.
/// Rejects any non-Handshake response (`resp[0] != 0x16`, e.g. DPI TLS Alert `0x15` or HTTP block page).
pub async fn exchange_hello(
    mut upstream: TcpStream,
    hello: &[u8],
    hostname: &str,
    delay: Duration,
    strategy: Strategy,
    timeout: Duration,
) -> io::Result<(TcpStream, Vec<u8>)> {
    let (chunks, sni_idx) = match strategy {
        Strategy::Direct | Strategy::Tunnel => (vec![hello.to_vec()], None),
        Strategy::TcpFrag => plan_tcp_fragments(hello, hostname),
        Strategy::TlsRecord => plan_tls_record_fragments(hello, hostname),
    };

    let last = chunks.len().saturating_sub(1);
    for (idx, chunk) in chunks.iter().enumerate() {
        tokio::time::timeout(timeout, upstream.write_all(chunk))
            .await
            .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "write ClientHello timeout"))??;
        let _ = upstream.flush().await;
        if idx < last {
            let pause = if Some(idx) == sni_idx {
                delay.max(MIN_SNI_SPLIT_PAUSE)
            } else if strategy == Strategy::TlsRecord {
                delay.max(Duration::from_millis(2))
            } else {
                delay
            };
            if !pause.is_zero() {
                precise_sleep(pause).await;
            }
        }
    }

    let mut resp = vec![0u8; 65536];
    let n = tokio::time::timeout(timeout, upstream.read(&mut resp))
        .await
        .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "ServerHello timeout"))??;

    if n == 0 {
        return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "EOF waiting for ServerHello"));
    }
    resp.truncate(n);

    if resp[0] != 0x16 {
        return Err(io::Error::new(
            io::ErrorKind::ConnectionReset,
            format!("Non-handshake TLS record 0x{:02x}", resp[0]),
        ));
    }

    Ok((upstream, resp))
}

pub struct RaceOptions {
    pub delay: Duration,
    pub race_delay: Duration,
    pub prefer_tls_records: bool,
    pub race_both: bool,
    pub force_fragment: bool,
    pub hello_timeout: Duration,
    pub connect_timeout: Duration,
}

/// Races DPI bypass strategies concurrently using Tokio tasks and returns the first valid ServerHello.
pub async fn race_client_hello(
    initial_upstream: TcpStream,
    hello: Vec<u8>,
    hostname: String,
    target_host: String,
    port: u16,
    opts: RaceOptions,
) -> io::Result<(TcpStream, Vec<u8>, Strategy)> {
    let primary_frag = if opts.prefer_tls_records {
        Strategy::TlsRecord
    } else {
        Strategy::TcpFrag
    };
    let secondary_frag = if opts.prefer_tls_records {
        Strategy::TcpFrag
    } else {
        Strategy::TlsRecord
    };

    let strategies: Vec<Strategy> = if opts.force_fragment {
        if opts.race_both {
            vec![primary_frag, secondary_frag]
        } else {
            vec![primary_frag]
        }
    } else if opts.race_both {
        vec![Strategy::Direct, primary_frag, secondary_frag]
    } else {
        vec![Strategy::Direct, primary_frag]
    };

    let (tx, mut rx) = tokio::sync::mpsc::channel::<io::Result<(TcpStream, Vec<u8>, Strategy)>>(strategies.len());
    let mut handles = Vec::with_capacity(strategies.len());

    let mut first_stream = Some(initial_upstream);
    for (idx, strat) in strategies.iter().copied().enumerate() {
        let tx = tx.clone();
        let hello = hello.clone();
        let hostname = hostname.clone();
        let target_host = target_host.clone();
        let delay = opts.delay;
        let hello_timeout = opts.hello_timeout;
        let connect_timeout = opts.connect_timeout;
        let stagger = opts.race_delay * (idx as u32);
        let pre_opened = if idx == 0 { first_stream.take() } else { None };

        let h = tokio::spawn(async move {
            if !stagger.is_zero() {
                tokio::time::sleep(stagger).await;
            }
            let stream = match pre_opened {
                Some(s) => s,
                None => match open_upstream(&target_host, port, connect_timeout).await {
                    Ok(s) => s,
                    Err(e) => {
                        let _ = tx.send(Err(e)).await;
                        return;
                    }
                },
            };
            let res = exchange_hello(stream, &hello, &hostname, delay, strat, hello_timeout)
                .await
                .map(|(s, resp)| (s, resp, strat));
            let _ = tx.send(res).await;
        });
        handles.push(h);
    }
    drop(tx);

    let mut last_err = io::Error::new(io::ErrorKind::ConnectionReset, "all DPI strategies failed");
    while let Some(res) = rx.recv().await {
        match res {
            Ok(winner) => {
                for h in handles {
                    h.abort();
                }
                return Ok(winner);
            }
            Err(e) => last_err = e,
        }
    }

    Err(last_err)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fake_client_hello(sni: &str) -> Vec<u8> {
        let mut body = vec![0x01, 0x00, 0x00, 0x40];
        body.extend_from_slice(&[0x03, 0x03]);
        body.extend_from_slice(&[0u8; 32]);
        body.extend_from_slice(sni.as_bytes());
        body.extend_from_slice(&[0x00, 0x01, 0x02, 0x03]);
        let mut rec = vec![0x16, 0x03, 0x01];
        rec.extend_from_slice(&(body.len() as u16).to_be_bytes());
        rec.extend_from_slice(&body);
        rec
    }

    #[test]
    fn tcp_fragment_splits_inside_sni() {
        let hello = fake_client_hello("discord.com");
        let (parts, sni_idx) = plan_tcp_fragments(&hello, "discord.com");
        assert!(parts.len() >= 4);
        assert!(sni_idx.is_some());
        let joined: Vec<u8> = parts.concat();
        assert_eq!(joined, hello);
        for p in &parts {
            assert!(!p.windows(11).any(|w| w == b"discord.com"));
        }
    }

    #[test]
    fn tls_record_fragment_creates_valid_records_splitting_sni() {
        let hello = fake_client_hello("roblox.com");
        let (recs, sni_idx) = plan_tls_record_fragments(&hello, "roblox.com");
        assert!(recs.len() >= 3);
        assert!(sni_idx.is_some());
        for r in &recs {
            assert_eq!(r[0], 0x16);
            let len = u16::from_be_bytes([r[3], r[4]]) as usize;
            assert_eq!(len, r.len() - 5);
            assert!(!r.windows(10).any(|w| w == b"roblox.com"));
        }
        let reassembled: Vec<u8> = recs.iter().flat_map(|r| r[5..].iter().copied()).collect();
        assert_eq!(reassembled, &hello[5..]);
    }

    #[test]
    fn strategy_cache_imports_v2_schema_and_persists_v3() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("learned-strategies.json");
        let future = now_unix() + 86400;
        let v2_json = format!(
            r#"{{"network_id":"192.168.1.5|192.168.1.1","entries":{{"discord.com":{{"strategy":"tcp_frag","expires_at":{future}.0}}}}}}"#
        );
        std::fs::write(&path, v2_json).unwrap();

        let cache = StrategyCache::new(Some(path.clone()), "192.168.1.5|192.168.1.1".into());
        assert_eq!(cache.get("discord.com"), Some(Strategy::TcpFrag));

        cache.set("roblox.com", Strategy::TlsRecord, true);
        let reloaded = StrategyCache::new(Some(path), "192.168.1.5|192.168.1.1".into());
        assert_eq!(reloaded.get("roblox.com"), Some(Strategy::TlsRecord));
    }

    #[tokio::test]
    async fn high_res_sleep_is_accurate_within_bounds() {
        let t0 = Instant::now();
        precise_sleep(Duration::from_millis(8)).await;
        let elapsed_ms = t0.elapsed().as_millis();
        assert!(elapsed_ms >= 7 && elapsed_ms < 25, "precise_sleep(8ms) took {elapsed_ms}ms");
    }
}
