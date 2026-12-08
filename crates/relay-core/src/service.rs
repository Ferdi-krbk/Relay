use crate::config::{AppConfig, ConfigStore};
use crate::gametunnel::GameTunnelClient;
use crate::platform::apps::{list_running_apps, RunningApp};
use crate::platform::diagnostics::{run_diagnostics, DiagnosticTarget};
use crate::platform::netwatch::NetworkWatcher;
use crate::platform::registry::WindowsProxyManager;
use crate::platform::startup::{is_startup_enabled, set_startup_enabled};
use crate::platform::updater::{check_for_updates, UpdateInfo};
use crate::server::ProxyServer;
use crate::telemetry::TelemetrySnapshot;
use crate::APP_VERSION;
use parking_lot::Mutex;
use serde::Serialize;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

#[derive(Debug, Clone, Serialize)]
pub struct ServiceStatus {
    pub version: String,
    pub connected: bool,
    pub port: u16,
    pub game_mode_active: bool,
    pub game_mode_available: bool,
    pub startup_enabled: bool,
    pub config: AppConfig,
    pub telemetry: Option<TelemetrySnapshot>,
}

/// Top-level in-process Relay v3 orchestrator (zero worker subprocess, zero HTTP polling).
pub struct RelayService {
    store: ConfigStore,
    proxy_mgr: WindowsProxyManager,
    game_client: GameTunnelClient,
    config: Mutex<AppConfig>,
    server: Mutex<Option<Arc<ProxyServer>>>,
    watcher: Mutex<Option<NetworkWatcher>>,
    proxy_applied: AtomicBool,
}

impl RelayService {
    pub fn new() -> Arc<Self> {
        let store = ConfigStore::default_store();
        let mut cfg = store.load();
        cfg.start_with_windows = is_startup_enabled();
        let proxy_mgr = WindowsProxyManager::default_manager();
        // Crash / Task-Manager kill recovery: if a stale baseline from an abrupt termination
        // is still on disk pointing Windows at a dead local proxy, restore it immediately.
        if proxy_mgr.baseline_path().is_file() {
            let _ = proxy_mgr.restore_proxy();
        }
        Arc::new(Self {
            store,
            proxy_mgr,
            game_client: GameTunnelClient::default_client(),
            config: Mutex::new(cfg),
            server: Mutex::new(None),
            watcher: Mutex::new(None),
            proxy_applied: AtomicBool::new(false),
        })
    }

    pub fn config(&self) -> AppConfig {
        self.config.lock().clone()
    }

    pub fn is_connected(&self) -> bool {
        self.server.lock().is_some()
    }

    pub async fn status(&self) -> ServiceStatus {
        let cfg = self.config();
        let (connected, port, telemetry) = {
            let guard = self.server.lock();
            match guard.as_ref() {
                Some(srv) => (true, srv.bound_port(), Some(srv.snapshot())),
                None => (false, cfg.port, None),
            }
        };
        let game_mode_active = self.game_client.is_running().await;
        ServiceStatus {
            version: APP_VERSION.to_string(),
            connected,
            port,
            game_mode_active,
            game_mode_available: self.game_client.is_available(),
            startup_enabled: is_startup_enabled(),
            config: cfg,
            telemetry,
        }
    }

    pub async fn enable(&self) -> Result<ServiceStatus, String> {
        if self.is_connected() {
            return Ok(self.status().await);
        }
        let cfg = self.config();
        let srv = ProxyServer::new(&cfg, true);
        let bound_port = srv
            .clone()
            .start_and_serve()
            .await
            .map_err(|e| format!("Proxy başlatılamadı (port {}): {e}", cfg.port))?;

        if let Err(e) = self.proxy_mgr.apply_proxy(bound_port, &cfg.bypass_domains) {
            srv.stop();
            return Err(format!("Windows sistem proxy ayarlanamadı: {e}"));
        }
        self.proxy_applied.store(true, Ordering::SeqCst);

        // Attach event-driven Win32 NotifyIpInterfaceChange + wake-from-sleep watcher
        let srv_weak = Arc::downgrade(&srv);
        let watcher = NetworkWatcher::start(Arc::new(move || {
            if let Some(s) = srv_weak.upgrade() {
                s.on_network_change();
            }
        }));
        *self.watcher.lock() = watcher;
        *self.server.lock() = Some(srv);

        Ok(self.status().await)
    }

    pub async fn disable(&self) -> Result<ServiceStatus, String> {
        *self.watcher.lock() = None;
        if let Some(srv) = self.server.lock().take() {
            srv.stop();
        }
        let _ = self.game_client.stop().await;
        if self.proxy_applied.swap(false, Ordering::SeqCst) || self.proxy_mgr.baseline_path().is_file() {
            self.proxy_mgr.restore_proxy()?;
        }
        Ok(self.status().await)
    }

    /// Synchronous safety net for OS shutdown/exit — idempotent (never double-restores!).
    pub fn restore_system_proxy_sync(&self) {
        *self.watcher.lock() = None;
        if let Some(srv) = self.server.lock().take() {
            srv.stop();
        }
        if self.proxy_applied.swap(false, Ordering::SeqCst) || self.proxy_mgr.baseline_path().is_file() {
            let _ = self.proxy_mgr.restore_proxy();
        }
    }

    pub async fn update_config(&self, mut next: AppConfig) -> Result<ServiceStatus, String> {
        next.normalize();
        let prev_startup = self.config.lock().start_with_windows;
        if next.start_with_windows != prev_startup {
            set_startup_enabled(next.start_with_windows)?;
        }
        self.store.save(&next).map_err(|e| e.to_string())?;
        *self.config.lock() = next.clone();

        // Instant in-process live config reload (zero restarts, zero dropped connections!)
        let maybe_srv = self.server.lock().clone();
        if let Some(srv) = maybe_srv {
            srv.apply_live_config(&next);
            let _ = self.proxy_mgr.apply_proxy(srv.bound_port(), &next.bypass_domains);
        }

        Ok(self.status().await)
    }

    pub fn flush_caches(&self, clear_persisted: bool) {
        if let Some(srv) = self.server.lock().as_ref() {
            srv.flush_caches(clear_persisted);
        }
    }

    pub async fn set_game_mode(&self, enable: bool) -> Result<ServiceStatus, String> {
        if enable {
            let apps = self.config().game_apps;
            self.game_client.start(&apps).await?;
        } else {
            self.game_client.stop().await;
        }
        Ok(self.status().await)
    }

    pub async fn run_diagnostics(&self) -> Vec<DiagnosticTarget> {
        let port = self.server.lock().as_ref().map(|s| s.bound_port());
        run_diagnostics(port).await
    }

    pub fn running_apps(&self) -> Vec<RunningApp> {
        list_running_apps()
    }

    pub async fn check_updates(&self) -> Result<UpdateInfo, String> {
        check_for_updates().await
    }
}
