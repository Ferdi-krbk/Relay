# Relay v3

[![Rust](https://img.shields.io/badge/Core-Rust%20%2B%20Tokio-DEA584?logo=rust&logoColor=white)](https://www.rust-lang.org/)
[![Tauri](https://img.shields.io/badge/Desktop-Tauri%20v2%20%2B%20React-24C8DB?logo=tauri&logoColor=white)](https://v2.tauri.app/)
[![Platform](https://img.shields.io/badge/Platform-Windows%2010%2F11-0078D6?logo=windows&logoColor=white)](#)
[![Architecture](https://img.shields.io/badge/Architecture-User--Space%20%2B%20Opt--in%20Split--TUN-16A34A)](#)
[![License: MIT](https://img.shields.io/badge/License-MIT-F59E0B)](LICENSE)

**Relay v3** is a native Windows desktop **adaptive DPI-bypass proxy & per-app Split-TUN controller** rewritten from the ground up in **Rust (`tokio`)** and **Tauri v2** (with a React + TypeScript + Tailwind UI).

> The previous Python / PySide6 v2 codebase remains preserved on the [`v2-python`](https://github.com/Ferdi-krbk/Relay/tree/v2-python) branch.

---

## Verified Benchmarks (v2 Python vs v3 Rust)

Measured on Windows 11 (`x86_64`) against identical workloads:

| Metric | Relay v2 (Python + PySide6) | Relay v3 (Rust + Tauri v2) | Delta |
|---|---:|---:|---:|
| **Background Tray RAM** (Lazy WebView2 destroyed on hide) | `~395 MB` | **`14.8 MB`** | **-96%** |
| **Pure Engine Throughput Ceiling** (512 MB loopback stream) | `3,026 Mbps` | **`6,073 Mbps`** | **2.0× faster** |
| **Live Internet Throughput** (4 × 100 MB parallel Google CDN) | `531.7 Mbps` | **`502.6 Mbps`** (Direct: `382 Mbps`) | Line-rate |
| **Main Executable Size** (`Relay.exe`) | `~80 MB` | **`6.58 MB`** | **-92%** |
| **Offline-Ready Installer** (`RelaySetup.exe` incl. `usque`, `sing-box`, `wintun`) | `86 MB` | **`31.56 MB`** | **-63%** |

---

## Key Features

- **User-Space by Default (No Admin Required):** Browsers and apps route through an in-process Tokio HTTP/CONNECT proxy (`127.0.0.1:11893`) with zero kernel drivers and zero virtual NICs.
- **Lazy WebView2 Tray Architecture:** Closing the window hides Relay to the Windows system tray and completely destroys the WebView2 renderer process, keeping background memory around `~15 MB` while the Rust Tokio proxy keeps running uninterrupted.
- **High-Precision Adaptive DPI Engine:**
  - Multi-cut SNI TCP segmentation (`[1, 2, sni_start, sni_mid, sni_end]`) and TLS sub-record splitting (`[5+2, sni_mid]`) with `0x16` `ServerHello` validation.
  - Uses Win32 `CreateWaitableTimerExW(CREATE_WAITABLE_TIMER_HIGH_RESOLUTION)` for accurate 8 ms SNI pacing instead of coarse 15.6 ms Windows timer ticks.
  - Direct-IP pooled HTTP/2 Keep-Alive **DNS-over-HTTPS** (`1.1.1.1` / `8.8.8.8` / `9.9.9.9`) using Windows native root certificates (`rustls-tls-native-roots`), IPv4-first resolution with IPv6 fallback, in-flight deduplication, and 3-failure circuit breaking.
  - Automatic loopback **MASQUE (`usque.exe --http2`)** fallback on restrictive networks, managed inside a Windows `KILL_ON_JOB_CLOSE` Job Object with automatic crash recovery.
- **Opt-In Per-App Split-TUN (Game / App Mode):**
  - Routes only user-selected `.exe` processes (such as `RobloxPlayerBeta.exe` or `Discord.exe`) through an on-demand `sing-box` v1.12+ + `Wintun` adapter into a native Tokio **SOCKS5 TCP + UDP ASSOCIATE** MASQUE shim.
  - Includes a Win32 `EnumWindows` running-app scanner, `SELF_PROCESSES` + LAN/loopback route exclusions, `KILL_ON_JOB_CLOSE` Job Object, and a parent-PID watchdog so the virtual adapter always tears down cleanly.
- **Native Windows Integration:**
  - Instant network roaming & sleep/wake detection via Win32 `NotifyIpInterfaceChange` + wall-clock drift guard.
  - Clean `HKCU\...\Internet Settings` proxy management via `INTERNET_OPTION_PER_CONNECTION_OPTION`, atomic backups, `WM_QUERYENDSESSION` / `WM_ENDSESSION` shutdown guard, single-instance named mutex, and COM `IShellLinkW` Startup shortcut support.
  - Warm editorial desktop UI (`700×468`) with Light & Dark themes, Turkish / English localization, live Bezier throughput sparkline, parallel reachability diagnostics, filterable live connection stream, and zero external font/icon network requests.

---

## Architecture

```mermaid
flowchart LR
    UI["Tauri v2 Lazy WebView2 UI<br/>(React · TypeScript · Tailwind)"] <-->|In-Process IPC| SVC["RelayService Orchestrator<br/>(System Tray · Win32 Lifecycle)"]
    SVC --> REG["WinInet Registry Store<br/>(Atomic Backup & Restore)"]
    SVC --> PROXY["Tokio ProxyServer<br/>127.0.0.1:11893"]
    SVC -.->|Opt-in Split-TUN| GAME["GameTunnel Supervisor<br/>(sing-box + Wintun + UDP Shim)"]
    PROXY --> DOH["Pooled HTTP/2 DoH<br/>(1.1.1.1 / 8.8.8.8 / 9.9.9.9)"]
    PROXY --> DPI["Adaptive DPI & Racer<br/>(Direct · TCP · TLS · MASQUE)"]
    DPI -->|Physical NIC IP_UNICAST_IF| NET["Internet"]
    DPI -->|Fallback| TUN["Loopback MASQUE SOCKS5<br/>127.0.0.1:11894"]
    GAME -->|Selected .exe Processes| TUN
    TUN -->|TCP 443 HTTP/2 MASQUE| NET
```

### Workspace Layout

```text
Relay/
├── Cargo.toml                         # Rust workspace root
├── crates/relay-core/                 # Pure Rust async engine & Win32 platform layer
│   ├── src/
│   │   ├── config.rs                  # Typed AppConfig, v2 schema migration & atomic JSON store
│   │   ├── doh.rs                     # Direct-IP pooled HTTP/2 DoH resolver (native roots)
│   │   ├── dpi.rs                     # Multi-cut SNI TCP/TLS fragmentation, Win32 hi-res timer, StrategyCache
│   │   ├── gametunnel.rs              # sing-box v1.12+ Split-TUN + Tokio SOCKS5 TCP/UDP MASQUE shim
│   │   ├── pac.rs                     # Zero-DNS PAC script generator
│   │   ├── pipe.rs                    # Win32 physical NIC binding (IP_UNICAST_IF), 128 KB bridge, stall guard
│   │   ├── server.rs                  # Tokio HTTP/CONNECT proxy, /health & /proxy.pac
│   │   ├── service.rs                 # In-process RelayService controller
│   │   ├── telemetry.rs               # Lock-free atomic metrics, 40-event ring buffer & 30-pt sparkline
│   │   ├── tunnel.rs                  # RFC 1928 SOCKS5 client & Job-Object managed usque supervisor
│   │   └── platform/                  # Win32 registry, COM startup, netwatch, EnumWindows, diagnostics, updater
│   └── tests/live_e2e.rs              # Live DoH, DPI bypass, Win32 NIC & sing-box config check tests
├── src-tauri/                         # Tauri v2 host (Lazy WebView2, tray, single-instance, shutdown guard)
├── ui/                                # React 19 + TypeScript + Tailwind v4 frontend (bundled offline fonts/icons)
└── scripts/
    ├── build_v3.ps1                   # Full UI + Cargo release + Inno Setup build pipeline
    └── RelaySetup.iss                 # Inno Setup 6 installer script (v3.0.0)
```

---

## Network Profiles

| Profile | UI Label | Description |
|---|---|---|
| `auto` | **Oto** (`Otomatik`) | Default smart profile. Fast direct / SNI-split DPI bypass first, automatic MASQUE tunnel fallback when required. |
| `strict` | **Tünel** (`Sıkı · Tünel`) | Priority TLS fragmentation and MASQUE tunnel for strict / campus networks. |
| `fast` | **TCP** (`Hızlı · TCP`) | Minimum latency via direct multi-cut TCP SNI fragmentation. |
| `compat` | **TLS** (`Uyumlu · TLS`) | TLS sub-record splitting for middleboxes that reassemble TCP segments. |

---

## Development & Build

### Prerequisites
- Windows 10 / 11 (`x86_64`)
- Rust toolchain (`stable-x86_64-pc-windows-gnu` or `msvc`)
- Node.js 20+ & npm
- Optional for installer packaging: Inno Setup 6 (`ISCC.exe`) and network binaries (`usque.exe`, `sing-box.exe`, `wintun.dll`) in `./bin/`

### Run Tests

```powershell
# Run all unit & live E2E tests (15 unit + 4 live E2E)
cargo test --workspace
```

### Build Release & Installer

```powershell
# Builds UI, compiles release Relay.exe, stages dist\Relay-v3, and compiles dist\installer\RelaySetup.exe
powershell -ExecutionPolicy Bypass -File scripts/build_v3.ps1
```

> Note: If your repo path contains non-ASCII characters when using the `windows-gnu` toolchain, set `$env:CARGO_TARGET_DIR = "$env:USERPROFILE\.cargo-target\relay-v3"` (handled automatically by `scripts/build_v3.ps1`).

---

## Third-Party Acknowledgments

- Optional user-space MASQUE (`HTTP/2`) SOCKS5 fallback powered by [Diniboy1123/usque](https://github.com/Diniboy1123/usque) (MIT License).
- Optional per-app Split-TUN routing powered by [SagerNet/sing-box](https://github.com/SagerNet/sing-box) (GPL-3.0) and [Wintun](https://www.wintun.net/) (WireGuard LLC).

## License

Released under the [MIT License](LICENSE).
