use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tokio::sync::{mpsc, watch};

/// Event-driven Windows network interface change watcher (`NotifyIpInterfaceChange`)
/// combined with a zero-overhead wake-from-sleep wall-clock drift guard.
pub struct NetworkWatcher {
    #[cfg(windows)]
    handle: windows_sys::Win32::Foundation::HANDLE,
    #[cfg(windows)]
    ctx_raw: *const mpsc::UnboundedSender<()>,
    stop_tx: watch::Sender<bool>,
}

unsafe impl Send for NetworkWatcher {}
unsafe impl Sync for NetworkWatcher {}

impl NetworkWatcher {
    #[cfg(windows)]
    pub fn start(on_change: Arc<dyn Fn() + Send + Sync>) -> Option<Self> {
        use windows_sys::Win32::NetworkManagement::IpHelper::NotifyIpInterfaceChange;
        use windows_sys::Win32::Networking::WinSock::AF_UNSPEC;

        let (tx, mut rx) = mpsc::unbounded_channel::<()>();
        let (stop_tx, mut stop_rx) = watch::channel(false);

        // Background debounced handler + sleep/wake wall-clock drift detector (checks every 10s)
        let on_change_cb = on_change.clone();
        let tx_sleep = tx.clone();
        tokio::spawn(async move {
            let mut last_mono = Instant::now();
            let mut last_wall = now_wall_secs();
            let mut sleep_tick = tokio::time::interval(Duration::from_secs(10));
            sleep_tick.tick().await;
            loop {
                tokio::select! {
                    _ = stop_rx.changed() => {
                        if *stop_rx.borrow() { break; }
                    }
                    _ = sleep_tick.tick() => {
                        let now_mono = Instant::now();
                        let now_wall = now_wall_secs();
                        let mono_dt = now_mono.duration_since(last_mono).as_secs_f64();
                        let wall_dt = (now_wall - last_wall).abs();
                        if (wall_dt - mono_dt).abs() > 15.0 {
                            let _ = tx_sleep.send(());
                        }
                        last_mono = now_mono;
                        last_wall = now_wall;
                    }
                    ev = rx.recv() => {
                        if ev.is_none() { break; }
                        tokio::time::sleep(Duration::from_millis(800)).await;
                        while rx.try_recv().is_ok() {}
                        if !*stop_rx.borrow() {
                            on_change_cb();
                        }
                    }
                }
            }
        });

        let ctx_arc = Arc::new(tx);
        let ctx_raw = Arc::into_raw(ctx_arc);
        let mut handle: windows_sys::Win32::Foundation::HANDLE = std::ptr::null_mut();

        unsafe extern "system" fn callback(
            caller_context: *const core::ffi::c_void,
            _row: *const windows_sys::Win32::NetworkManagement::IpHelper::MIB_IPINTERFACE_ROW,
            _notification_type: windows_sys::Win32::NetworkManagement::IpHelper::MIB_NOTIFICATION_TYPE,
        ) {
            if !caller_context.is_null() {
                let tx = &*(caller_context as *const mpsc::UnboundedSender<()>);
                let _ = tx.send(());
            }
        }

        let rc = unsafe {
            NotifyIpInterfaceChange(
                AF_UNSPEC,
                Some(callback),
                ctx_raw as *const core::ffi::c_void,
                0,
                &mut handle,
            )
        };
        if rc != 0 || handle.is_null() {
            unsafe {
                let _ = Arc::from_raw(ctx_raw);
            }
            let _ = stop_tx.send(true);
            return None;
        }
        Some(Self {
            handle,
            ctx_raw,
            stop_tx,
        })
    }

    #[cfg(not(windows))]
    pub fn start(_on_change: Arc<dyn Fn() + Send + Sync>) -> Option<Self> {
        let (stop_tx, _stop_rx) = watch::channel(false);
        Some(Self { stop_tx })
    }
}

fn now_wall_secs() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

impl Drop for NetworkWatcher {
    fn drop(&mut self) {
        let _ = self.stop_tx.send(true);
        #[cfg(windows)]
        unsafe {
            // Cancel notification FIRST so OS guarantees no in-flight callbacks remain,
            // THEN safely reclaim the Arc context pointer.
            if !self.handle.is_null() {
                windows_sys::Win32::NetworkManagement::IpHelper::CancelMibChangeNotify2(self.handle);
                self.handle = std::ptr::null_mut();
            }
            if !self.ctx_raw.is_null() {
                let _ = Arc::from_raw(self.ctx_raw);
                self.ctx_raw = std::ptr::null();
            }
        }
    }
}
