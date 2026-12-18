use crate::telemetry::Telemetry;
use parking_lot::Mutex;
use socket2::TcpKeepalive;
use std::io;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

const BRIDGE_BUF_SIZE: usize = 256 * 1024;
const LOOPBACK_SOCK_BUF: usize = 2 * 1024 * 1024;

struct CachedIfIndex {
    index: Option<u32>,
    gateway_ip: Option<String>,
    fetched_at: Instant,
}

static PHYSICAL_IF_CACHE: Mutex<Option<CachedIfIndex>> = Mutex::new(None);

/// Invalidates cached default physical interface index (called on network change).
pub fn invalidate_interface_cache() {
    *PHYSICAL_IF_CACHE.lock() = None;
}

/// Returns a network fingerprint string (`local_ip|gateway_ip`) for StrategyCache partitioning.
pub fn detect_network_id() -> String {
    let (_, gw) = default_physical_interface();
    let local_ip = local_outbound_ip().unwrap_or_default();
    match (local_ip.is_empty(), gw) {
        (false, Some(g)) => format!("{local_ip}|{g}"),
        (false, None) => local_ip,
        (true, Some(g)) => g,
        (true, None) => "default".to_string(),
    }
}

fn local_outbound_ip() -> Option<String> {
    let sock = std::net::UdpSocket::bind("0.0.0.0:0").ok()?;
    sock.connect("1.1.1.1:80").ok()?;
    Some(sock.local_addr().ok()?.ip().to_string())
}

/// Detects the primary physical IPv4 interface index (skipping Wintun/virtual gateways like 172.19.0.x)
/// using Win32 `GetIpForwardTable` so Relay's outbound TCP sockets bypass `RelayGameTun`.
#[cfg(windows)]
pub fn default_physical_interface() -> (Option<u32>, Option<String>) {
    {
        let guard = PHYSICAL_IF_CACHE.lock();
        if let Some(c) = guard.as_ref() {
            if c.fetched_at.elapsed() < Duration::from_secs(10) {
                return (c.index, c.gateway_ip.clone());
            }
        }
    }

    let result = query_win32_default_interface();
    *PHYSICAL_IF_CACHE.lock() = Some(CachedIfIndex {
        index: result.0,
        gateway_ip: result.1.clone(),
        fetched_at: Instant::now(),
    });
    result
}

#[cfg(not(windows))]
pub fn default_physical_interface() -> (Option<u32>, Option<String>) {
    (None, None)
}

#[cfg(windows)]
fn query_win32_default_interface() -> (Option<u32>, Option<String>) {
    use windows_sys::Win32::NetworkManagement::IpHelper::{GetIpForwardTable, MIB_IPFORWARDTABLE};

    unsafe {
        let mut size: u32 = 0;
        GetIpForwardTable(std::ptr::null_mut(), &mut size, 0);
        if size == 0 {
            return (None, None);
        }
        let mut buf = vec![0u8; size as usize];
        let table = buf.as_mut_ptr() as *mut MIB_IPFORWARDTABLE;
        if GetIpForwardTable(table, &mut size, 0) != 0 {
            return (None, None);
        }
        let count = (*table).dwNumEntries as usize;
        let rows = std::slice::from_raw_parts((*table).table.as_ptr(), count);

        let mut best: Option<(u32, u32, String)> = None; // (metric, if_index, gw_ip)
        for row in rows {
            if row.dwForwardDest != 0 || row.dwForwardMask != 0 {
                continue;
            }
            let gw = Ipv4Addr::from(row.dwForwardNextHop.to_ne_bytes());
            let octets = gw.octets();
            // Skip RelayGameTun (172.19.0.x) and loopback/unspecified gateways
            if octets[0] == 0 || octets[0] == 127 || (octets[0] == 172 && octets[1] == 19) {
                continue;
            }
            let metric = row.dwForwardMetric1;
            let if_index = row.dwForwardIfIndex;
            if best.as_ref().map(|b| metric < b.0).unwrap_or(true) {
                best = Some((metric, if_index, gw.to_string()));
            }
        }
        match best {
            Some((_, idx, gw)) => (Some(idx), Some(gw)),
            None => (None, None),
        }
    }
}

/// Applies TCP_NODELAY and TCP keepalive (15s idle, 5s interval) without clamping Windows Auto-Tuning buffers
/// on WAN upstream sockets. Enlarges SO_SNDBUF/SO_RCVBUF on local loopback sockets (default 64 KB on Windows)
/// to avoid backpressure stalls on high-throughput (>300 Mbps) downloads.
pub fn tune_tcp_stream(stream: &TcpStream) {
    let _ = stream.set_nodelay(true);
    let sock_ref = socket2::SockRef::from(stream);
    let ka = TcpKeepalive::new()
        .with_time(Duration::from_secs(15))
        .with_interval(Duration::from_secs(5));
    let _ = sock_ref.set_tcp_keepalive(&ka);
    if stream.peer_addr().map(|a| a.ip().is_loopback()).unwrap_or(false) {
        let _ = sock_ref.set_send_buffer_size(LOOPBACK_SOCK_BUF);
        let _ = sock_ref.set_recv_buffer_size(LOOPBACK_SOCK_BUF);
    }
}

/// Binds an outbound IPv4 socket to the physical NIC via `IP_UNICAST_IF` on Windows so it never loops into Wintun.
#[cfg(windows)]
fn bind_to_physical_nic_raw(raw_socket: usize, target_ip: IpAddr) {
    use windows_sys::Win32::Networking::WinSock::{setsockopt, IPPROTO_IP, IP_UNICAST_IF};

    if let IpAddr::V4(v4) = target_ip {
        if v4.is_loopback() {
            return;
        }
        if let (Some(if_index), _) = default_physical_interface() {
            // Windows IP_UNICAST_IF expects interface index in network byte order (big-endian u32).
            let net_order = if_index.to_be();
            unsafe {
                setsockopt(
                    raw_socket,
                    IPPROTO_IP as i32,
                    IP_UNICAST_IF as i32,
                    &net_order as *const u32 as *const u8,
                    std::mem::size_of::<u32>() as i32,
                );
            }
        }
    }
}

#[cfg(not(windows))]
fn bind_to_physical_nic_raw(_raw_socket: usize, _target_ip: IpAddr) {}

/// Opens an upstream TCP connection (with physical NIC binding on Windows & timeout).
pub async fn open_upstream_addr(addr: SocketAddr, timeout: Duration) -> io::Result<TcpStream> {
    let fut = async move {
        let tokio_sock = if addr.is_ipv6() {
            tokio::net::TcpSocket::new_v6()?
        } else {
            tokio::net::TcpSocket::new_v4()?
        };
        #[cfg(windows)]
        {
            use std::os::windows::io::AsRawSocket;
            bind_to_physical_nic_raw(tokio_sock.as_raw_socket() as usize, addr.ip());
        }
        let stream = tokio_sock.connect(addr).await?;
        tune_tcp_stream(&stream);
        Ok::<TcpStream, io::Error>(stream)
    };
    tokio::time::timeout(timeout, fut)
        .await
        .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "upstream connect timed out"))?
}

/// Opens an upstream TCP connection to a hostname or IP string with:
/// - Strict shared total deadline (never `N * timeout` sequential stalls!)
/// - Capped OS DNS lookup (`<= 900 ms`) so slow OS/TUN DNS fails over immediately to pooled DoH
/// - IPv4-first ordering (prevents IPv6 blackhole stalls on IPv4-only ISPs)
/// - Staggered Happy Eyeballs race across up to 3 candidate IPs (200 ms stagger)
pub async fn open_upstream(host: &str, port: u16, timeout: Duration) -> io::Result<TcpStream> {
    if let Ok(ip) = host.parse::<IpAddr>() {
        return open_upstream_addr(SocketAddr::new(ip, port), timeout).await;
    }

    let deadline = Instant::now() + timeout;
    let dns_timeout = timeout.min(Duration::from_millis(900));
    let mut addrs: Vec<SocketAddr> =
        tokio::time::timeout(dns_timeout, tokio::net::lookup_host((host, port)))
            .await
            .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "DNS lookup timed out"))??
            .collect();
    if addrs.is_empty() {
        return Err(io::Error::new(io::ErrorKind::NotFound, "no addresses resolved"));
    }

    // Prefer IPv4 first (avoids IPv6 connect stalls on IPv4-only networks & binds physical NIC IP_UNICAST_IF)
    addrs.sort_by_key(|a| if a.is_ipv4() { 0u8 } else { 1u8 });
    addrs.dedup();
    let candidates: Vec<SocketAddr> = addrs.into_iter().take(3).collect();

    if candidates.len() == 1 {
        let rem = deadline.saturating_duration_since(Instant::now());
        if rem.is_zero() {
            return Err(io::Error::new(io::ErrorKind::TimedOut, "upstream connect timed out"));
        }
        return open_upstream_addr(candidates[0], rem).await;
    }

    // Happy Eyeballs staggered race within the single shared deadline
    let (tx, mut rx) = tokio::sync::mpsc::channel::<io::Result<TcpStream>>(candidates.len());
    let mut handles = Vec::with_capacity(candidates.len());
    for (idx, addr) in candidates.into_iter().enumerate() {
        let tx = tx.clone();
        let h = tokio::spawn(async move {
            if idx > 0 {
                tokio::time::sleep(Duration::from_millis(200 * idx as u64)).await;
            }
            let rem = deadline.saturating_duration_since(Instant::now());
            if rem.is_zero() {
                let _ = tx
                    .send(Err(io::Error::new(
                        io::ErrorKind::TimedOut,
                        "upstream connect timed out",
                    )))
                    .await;
                return;
            }
            let res = open_upstream_addr(addr, rem).await;
            let _ = tx.send(res).await;
        });
        handles.push(h);
    }
    drop(tx);

    let mut last_err = io::Error::new(io::ErrorKind::TimedOut, "upstream connect timed out");
    let wait_res = tokio::time::timeout_at(tokio::time::Instant::from_std(deadline), async {
        while let Some(res) = rx.recv().await {
            match res {
                Ok(s) => return Ok(s),
                Err(e) => last_err = e,
            }
        }
        Err(last_err)
    })
    .await;

    for h in handles {
        h.abort();
    }

    match wait_res {
        Ok(res) => res,
        Err(_) => Err(io::Error::new(io::ErrorKind::TimedOut, "upstream connect timed out")),
    }
}

/// Bidirectional zero-allocation stream bridge with telemetry accounting and optional
/// post-ServerHello silent blackhole (`stall_timeout`) detection.
/// Returns `true` if a silent upstream stall was detected.
pub async fn bridge_streams(
    client: TcpStream,
    upstream: TcpStream,
    telemetry: Arc<Telemetry>,
    stall_timeout: Option<Duration>,
) -> bool {
    let (mut c_read, mut c_write) = client.into_split();
    let (mut u_read, mut u_write) = upstream.into_split();

    let tel_up = telemetry.clone();
    let tel_down = telemetry;

    let c2u = async move {
        let mut buf = vec![0u8; BRIDGE_BUF_SIZE];
        loop {
            let n = match c_read.read(&mut buf).await {
                Ok(0) | Err(_) => break,
                Ok(n) => n,
            };
            tel_up.add_bytes(n as u64, true);
            if u_write.write_all(&buf[..n]).await.is_err() {
                break;
            }
        }
        let _ = u_write.shutdown().await;
    };

    let u2c = async move {
        let mut buf = vec![0u8; BRIDGE_BUF_SIZE];
        let mut got_any_upstream_bytes = false;
        let mut stalled = false;

        loop {
            let read_res = if !got_any_upstream_bytes {
                if let Some(limit) = stall_timeout {
                    match tokio::time::timeout(limit, u_read.read(&mut buf)).await {
                        Ok(r) => r,
                        Err(_) => {
                            stalled = true;
                            break;
                        }
                    }
                } else {
                    u_read.read(&mut buf).await
                }
            } else {
                u_read.read(&mut buf).await
            };

            let n = match read_res {
                Ok(0) | Err(_) => break,
                Ok(n) => n,
            };
            got_any_upstream_bytes = true;
            tel_down.add_bytes(n as u64, false);
            if c_write.write_all(&buf[..n]).await.is_err() {
                break;
            }
        }
        let _ = c_write.shutdown().await;
        stalled
    };

    let (_, stalled) = tokio::join!(c2u, u2c);
    stalled
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn open_upstream_respects_shared_deadline() {
        // RFC 5737 TEST-NET-1 blackhole IP: should fail strictly within timeout (never N * timeout)
        let t0 = Instant::now();
        let res = open_upstream("192.0.2.1", 443, Duration::from_millis(350)).await;
        let elapsed = t0.elapsed();
        assert!(res.is_err());
        assert!(
            elapsed < Duration::from_millis(900),
            "open_upstream exceeded deadline: {:?}",
            elapsed
        );
    }
}
