use crate::config::{default_data_dir, TUNNEL_PORT};
use crate::gametunnel::{assign_pid_to_job, close_job, create_kill_on_close_job};
use crate::pipe::tune_tcp_stream;
use parking_lot::Mutex;
use std::io;
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Opens a TCP connection through a local RFC 1928 SOCKS5 upstream (e.g., `usque.exe`).
pub async fn open_socks5_upstream(
    socks_host: &str,
    socks_port: u16,
    target_host: &str,
    target_port: u16,
    timeout: Duration,
) -> io::Result<TcpStream> {
    tokio::time::timeout(timeout, async move {
        let mut stream = TcpStream::connect((socks_host, socks_port)).await?;
        tune_tcp_stream(&stream);

        // Greeting: VER=5, NMETHODS=1, NO_AUTH=0
        stream.write_all(&[0x05, 0x01, 0x00]).await?;
        let mut greeting_resp = [0u8; 2];
        stream.read_exact(&mut greeting_resp).await?;
        if greeting_resp != [0x05, 0x00] {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "SOCKS5 auth negotiation failed",
            ));
        }

        // CONNECT request
        let mut req = Vec::with_capacity(6 + target_host.len());
        req.extend_from_slice(&[0x05, 0x01, 0x00]);
        if let Ok(ip) = target_host.parse::<IpAddr>() {
            match ip {
                IpAddr::V4(v4) => {
                    req.push(0x01);
                    req.extend_from_slice(&v4.octets());
                }
                IpAddr::V6(v6) => {
                    req.push(0x04);
                    req.extend_from_slice(&v6.octets());
                }
            }
        } else {
            let bytes = target_host.as_bytes();
            if bytes.len() > 255 {
                return Err(io::Error::new(io::ErrorKind::InvalidInput, "hostname too long"));
            }
            req.push(0x03);
            req.push(bytes.len() as u8);
            req.extend_from_slice(bytes);
        }
        req.extend_from_slice(&target_port.to_be_bytes());
        stream.write_all(&req).await?;
        stream.flush().await?;

        // Response header: VER, REP, RSV, ATYP
        let mut hdr = [0u8; 4];
        stream.read_exact(&mut hdr).await?;
        if hdr[0] != 0x05 || hdr[1] != 0x00 {
            return Err(io::Error::new(
                io::ErrorKind::ConnectionRefused,
                format!("SOCKS5 connect rejected: code={}", hdr[1]),
            ));
        }
        match hdr[3] {
            0x01 => {
                let mut skip = [0u8; 6];
                stream.read_exact(&mut skip).await?;
            }
            0x04 => {
                let mut skip = [0u8; 18];
                stream.read_exact(&mut skip).await?;
            }
            0x03 => {
                let mut len = [0u8; 1];
                stream.read_exact(&mut len).await?;
                let mut skip = vec![0u8; len[0] as usize + 2];
                stream.read_exact(&mut skip).await?;
            }
            _ => {
                return Err(io::Error::new(io::ErrorKind::InvalidData, "invalid SOCKS5 ATYP"));
            }
        }

        Ok(stream)
    })
    .await
    .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "SOCKS5 upstream timed out"))?
}

/// Locates `usque.exe` beside the executable, in `bin/`, repo root, or `%LOCALAPPDATA%\Relay\bin`.
pub fn resolve_usque_binary(data_dir: &Path) -> Option<PathBuf> {
    let mut candidates = Vec::new();
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            candidates.push(dir.join("bin").join("usque.exe"));
            candidates.push(dir.join("usque.exe"));
            if let Some(parent) = dir.parent() {
                candidates.push(parent.join("bin").join("usque.exe"));
            }
        }
    }
    if let Ok(cwd) = std::env::current_dir() {
        candidates.push(cwd.join("bin").join("usque.exe"));
        candidates.push(cwd.join("usque.exe"));
    }
    candidates.push(data_dir.join("bin").join("usque.exe"));
    candidates.push(data_dir.join("usque.exe"));

    candidates.into_iter().find(|p| p.is_file())
}

pub struct MasqueTunnel {
    host: String,
    port: u16,
    data_dir: PathBuf,
    child: Mutex<Option<Child>>,
    job: isize,
}

impl MasqueTunnel {
    pub fn new(port: u16, data_dir: Option<PathBuf>) -> Self {
        Self {
            host: "127.0.0.1".to_string(),
            port,
            data_dir: data_dir.unwrap_or_else(default_data_dir),
            child: Mutex::new(None),
            job: create_kill_on_close_job(),
        }
    }

    pub fn default_web() -> Self {
        Self::new(TUNNEL_PORT, None)
    }

    pub fn host(&self) -> &str {
        &self.host
    }

    pub fn port(&self) -> u16 {
        self.port
    }

    pub fn pid(&self) -> Option<u32> {
        self.child.lock().as_ref().map(|c| c.id())
    }

    pub fn is_alive(&self) -> bool {
        let mut guard = self.child.lock();
        if let Some(child) = guard.as_mut() {
            match child.try_wait() {
                Ok(None) => return true,
                _ => {
                    *guard = None;
                }
            }
        }
        false
    }

    pub fn is_port_ready(&self) -> bool {
        std::net::TcpStream::connect_timeout(
            &format!("{}:{}", self.host, self.port).parse().unwrap(),
            Duration::from_millis(250),
        )
        .is_ok()
    }

    fn ensure_registered(&self, usque_exe: &Path, cfg_path: &Path) -> bool {
        if cfg_path.is_file() {
            return true;
        }
        let _ = std::fs::create_dir_all(&self.data_dir);
        let mut cmd = Command::new(usque_exe);
        cmd.args(["register", "-a", "-c", &cfg_path.to_string_lossy()])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }
        let _ = cmd.status();
        cfg_path.is_file()
    }

    /// Starts `usque.exe socks` (HTTP/2 MASQUE over port 443) and waits up to 4.5s for SOCKS port.
    pub fn start(&self) -> bool {
        if self.is_alive() && self.is_port_ready() {
            return true;
        }
        self.stop();

        let Some(usque_exe) = resolve_usque_binary(&self.data_dir) else {
            return false;
        };
        let cfg_path = self.data_dir.join("usque-config.json");
        if !self.ensure_registered(&usque_exe, &cfg_path) {
            return false;
        }

        let mut cmd = Command::new(&usque_exe);
        cmd.args([
            "socks",
            "-b",
            &self.host,
            "-p",
            &self.port.to_string(),
            "--http2",
            "-s",
            "cloudflare.com",
            "--always-reconnect",
            "-k",
            "10s",
            "-c",
            &cfg_path.to_string_lossy(),
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());

        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }

        let Ok(child) = cmd.spawn() else {
            return false;
        };
        assign_pid_to_job(self.job, child.id());
        *self.child.lock() = Some(child);

        let deadline = Instant::now() + Duration::from_millis(4500);
        while Instant::now() < deadline {
            if !self.is_alive() {
                return false;
            }
            if self.is_port_ready() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(120));
        }
        self.is_port_ready()
    }

    pub fn stop(&self) {
        if let Some(mut child) = self.child.lock().take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

impl Drop for MasqueTunnel {
    fn drop(&mut self) {
        self.stop();
        close_job(self.job);
    }
}
