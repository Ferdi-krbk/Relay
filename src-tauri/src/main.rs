#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use relay_core::config::{default_data_dir, AppConfig, GAME_CONTROL_PORT};
use relay_core::gametunnel::run_game_tunnel_supervisor;
use relay_core::platform::apps::RunningApp;
use relay_core::platform::diagnostics::DiagnosticTarget;
use relay_core::platform::registry::WindowsProxyManager;
use relay_core::platform::updater::UpdateInfo;
use relay_core::service::{RelayService, ServiceStatus};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Duration;
use tauri::menu::{Menu, MenuItem, PredefinedMenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, Emitter, Manager, RunEvent, State, WebviewUrl, WebviewWindowBuilder, Wry};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

struct TrayHandles {
    open: MenuItem<Wry>,
    toggle: MenuItem<Wry>,
    quit: MenuItem<Wry>,
}

struct AppState {
    service: Arc<RelayService>,
    quitting: AtomicBool,
    opening_window: AtomicBool,
    tray_items: OnceLock<TrayHandles>,
}

static SHUTDOWN_SERVICE: OnceLock<Arc<RelayService>> = OnceLock::new();

fn sync_tray_labels(state: &AppState) {
    let Some(items) = state.tray_items.get() else {
        return;
    };
    let is_en = state.service.config().language == "en";
    let connected = state.service.is_connected();
    let _ = items.open.set_text(if is_en { "Open Relay" } else { "Relay'i Aç" });
    let _ = items.toggle.set_text(match (is_en, connected) {
        (true, true) => "Disconnect",
        (true, false) => "Connect",
        (false, true) => "Bağlantıyı Kes",
        (false, false) => "Bağlan",
    });
    let _ = items.quit.set_text(if is_en { "Quit" } else { "Çıkış" });
}

fn focus_window_front(win: &tauri::WebviewWindow) {
    let _ = win.unminimize();
    let _ = win.show();
    let _ = win.set_always_on_top(true);
    let _ = win.set_always_on_top(false);
    let _ = win.set_focus();
}

/// Opens or focuses the main window safely OFF the Win32 tray callback thread.
/// In Tauri v2 on Windows, calling `WebviewWindowBuilder::build()` synchronously inside
/// `on_tray_icon_event` / `on_menu_event` deadlocks WebView2 COM STA creation!
fn open_or_focus_main_window(app: &AppHandle, is_reopen: bool) {
    if let Some(win) = app.get_webview_window("main") {
        let _ = app.emit("relay://shown", ());
        focus_window_front(&win);
        return;
    }

    let st = app.state::<AppState>();
    if st
        .opening_window
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        return;
    }

    let handle = app.clone();
    std::thread::spawn(move || {
        let url = if is_reopen {
            "index.html?reopen=1"
        } else {
            "index.html"
        };
        let built = WebviewWindowBuilder::new(&handle, "main", WebviewUrl::App(url.into()))
            .title("Relay")
            .inner_size(700.0, 468.0)
            .resizable(false)
            .decorations(false)
            .transparent(true)
            .shadow(false)
            .center()
            .visible(true)
            .build();
        if let Ok(win) = built {
            focus_window_front(&win);
        }
        let st = handle.state::<AppState>();
        st.opening_window.store(false, Ordering::Release);
    });
}

/// Pure Win32 Single-Instance Mutex guard (`Local\RelayV3SingleInstance`).
/// If already running, wakes the existing instance via its loopback wake port (works even in Lazy WebView2 tray mode!).
#[cfg(windows)]
struct SingleInstanceGuard {
    handle: windows_sys::Win32::Foundation::HANDLE,
    port_file: PathBuf,
}

#[cfg(windows)]
impl SingleInstanceGuard {
    fn acquire_or_wake_existing() -> Option<Self> {
        use windows_sys::Win32::Foundation::{CloseHandle, GetLastError, ERROR_ALREADY_EXISTS};
        use windows_sys::Win32::System::Threading::CreateMutexW;

        let name: Vec<u16> = "Local\\RelayV3SingleInstance"
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        let handle = unsafe { CreateMutexW(std::ptr::null(), 0, name.as_ptr()) };
        if handle.is_null() {
            return None;
        }
        let port_file = default_data_dir().join("instance.port");
        if unsafe { GetLastError() } == ERROR_ALREADY_EXISTS {
            if let Ok(port_str) = std::fs::read_to_string(&port_file) {
                if let Ok(port) = port_str.trim().parse::<u16>() {
                    if let Ok(mut s) = std::net::TcpStream::connect_timeout(
                        &std::net::SocketAddr::from(([127, 0, 0, 1], port)),
                        Duration::from_millis(500),
                    ) {
                        use std::io::Write;
                        let _ = s.write_all(b"SHOW\n");
                    }
                }
            }
            unsafe {
                CloseHandle(handle);
            }
            return None;
        }
        Some(Self { handle, port_file })
    }
}

#[cfg(windows)]
impl Drop for SingleInstanceGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.port_file);
        unsafe {
            if !self.handle.is_null() {
                windows_sys::Win32::Foundation::CloseHandle(self.handle);
            }
        }
    }
}

/// Spawns a tiny hidden Win32 top-level window listening for `WM_QUERYENDSESSION` / `WM_ENDSESSION`
/// so Windows fast shutdown/logoff ALWAYS restores the user's proxy baseline cleanly.
#[cfg(windows)]
fn install_windows_shutdown_guard(service: Arc<RelayService>) {
    let _ = SHUTDOWN_SERVICE.set(service);
    std::thread::spawn(|| {
        use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
        use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DefWindowProcW, DispatchMessageW, GetMessageW, RegisterClassW,
            TranslateMessage, MSG, WM_ENDSESSION, WM_QUERYENDSESSION, WNDCLASSW, WS_OVERLAPPED,
        };

        unsafe extern "system" fn wnd_proc(
            hwnd: HWND,
            msg: u32,
            wparam: WPARAM,
            lparam: LPARAM,
        ) -> LRESULT {
            if msg == WM_QUERYENDSESSION || (msg == WM_ENDSESSION && wparam != 0) {
                if let Some(svc) = SHUTDOWN_SERVICE.get() {
                    svc.restore_system_proxy_sync();
                }
                return 1;
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }

        unsafe {
            let hinst = GetModuleHandleW(std::ptr::null());
            let class_name: Vec<u16> = "RelayShutdownGuardClass"
                .encode_utf16()
                .chain(std::iter::once(0))
                .collect();
            let wc = WNDCLASSW {
                style: 0,
                lpfnWndProc: Some(wnd_proc),
                cbClsExtra: 0,
                cbWndExtra: 0,
                hInstance: hinst,
                hIcon: std::ptr::null_mut(),
                hCursor: std::ptr::null_mut(),
                hbrBackground: std::ptr::null_mut(),
                lpszMenuName: std::ptr::null(),
                lpszClassName: class_name.as_ptr(),
            };
            RegisterClassW(&wc);
            let hwnd = CreateWindowExW(
                0,
                class_name.as_ptr(),
                class_name.as_ptr(),
                WS_OVERLAPPED,
                0,
                0,
                0,
                0,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                hinst,
                std::ptr::null(),
            );
            if !hwnd.is_null() {
                let mut msg: MSG = std::mem::zeroed();
                while GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {
                    TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            }
        }
    });
}

#[tauri::command]
async fn get_status(state: State<'_, AppState>) -> Result<ServiceStatus, String> {
    Ok(state.service.status().await)
}

#[tauri::command]
async fn connect(state: State<'_, AppState>) -> Result<ServiceStatus, String> {
    let res = state.service.enable().await;
    sync_tray_labels(&state);
    res
}

#[tauri::command]
async fn disconnect(state: State<'_, AppState>) -> Result<ServiceStatus, String> {
    let res = state.service.disable().await;
    sync_tray_labels(&state);
    res
}

#[tauri::command]
async fn update_config(state: State<'_, AppState>, config: AppConfig) -> Result<ServiceStatus, String> {
    let res = state.service.update_config(config).await;
    sync_tray_labels(&state);
    res
}

#[tauri::command]
async fn flush_caches(state: State<'_, AppState>, clear_persisted: bool) -> Result<(), String> {
    state.service.flush_caches(clear_persisted);
    Ok(())
}

#[tauri::command]
async fn set_game_mode(state: State<'_, AppState>, enable: bool) -> Result<ServiceStatus, String> {
    state.service.set_game_mode(enable).await
}

#[tauri::command]
async fn run_diagnostics(state: State<'_, AppState>) -> Result<Vec<DiagnosticTarget>, String> {
    Ok(state.service.run_diagnostics().await)
}

#[tauri::command]
async fn list_running_apps(state: State<'_, AppState>) -> Result<Vec<RunningApp>, String> {
    Ok(state.service.running_apps())
}

#[tauri::command]
async fn check_updates(state: State<'_, AppState>) -> Result<UpdateInfo, String> {
    state.service.check_updates().await
}

/// Lazy WebView2 tray hide: returns immediately so WebView2's JS IPC finishes cleanly,
/// then destroys the WebView2 window off the IPC stack so background RAM drops to ~15 MB
/// without COM teardown stalls.
#[tauri::command]
async fn hide_to_tray(app: AppHandle) {
    let handle = app.clone();
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(25));
        if let Some(win) = handle.get_webview_window("main") {
            let _ = win.destroy();
        }
    });
}

#[tauri::command]
fn minimize_window(app: AppHandle) {
    if let Some(win) = app.get_webview_window("main") {
        let _ = win.minimize();
    }
}

#[tauri::command]
fn open_data_folder() {
    let dir = default_data_dir();
    let _ = std::fs::create_dir_all(&dir);
    #[cfg(windows)]
    {
        let _ = std::process::Command::new("explorer.exe").arg(&dir).spawn();
    }
}

#[tauri::command]
fn open_external_url(url: String) {
    if url.starts_with("https://") {
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            let _ = std::process::Command::new("cmd")
                .args(["/C", "start", "", &url])
                .creation_flags(0x0800_0000)
                .spawn();
        }
    }
}

#[tauri::command]
async fn quit_app(app: AppHandle, state: State<'_, AppState>) -> Result<(), String> {
    state.quitting.store(true, Ordering::SeqCst);
    let _ = state.service.disable().await;
    app.exit(0);
    Ok(())
}

fn parse_arg_value(args: &[String], flag: &str) -> Option<String> {
    args.windows(2)
        .find(|w| w[0] == flag)
        .map(|w| w[1].clone())
}

#[allow(deprecated)]
fn install_crypto_provider() {
    let _ = rustls::crypto::ring::default_provider().install_default();
}

fn main() {
    install_crypto_provider();

    let args: Vec<String> = std::env::args().collect();

    // Fast CLI mode 1: restore Windows proxy baseline and exit immediately
    if args.iter().any(|a| a == "--restore-proxy") {
        let _ = WindowsProxyManager::default_manager().restore_proxy();
        return;
    }

    // Fast CLI mode 2: elevated Game Tunnel supervisor (zero WebView2 / zero GUI)
    if args.iter().any(|a| a == "--game-tunnel") {
        let cfg = parse_arg_value(&args, "--config").unwrap_or_default();
        let control_port = parse_arg_value(&args, "--control-port")
            .and_then(|v| v.parse::<u16>().ok())
            .unwrap_or(GAME_CONTROL_PORT);
        let parent_pid = parse_arg_value(&args, "--parent-pid")
            .and_then(|v| v.parse::<u32>().ok())
            .unwrap_or(0);
        let token = parse_arg_value(&args, "--token").unwrap_or_default();
        if !cfg.is_empty() {
            let rt = tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .build()
                .expect("tokio runtime");
            rt.block_on(run_game_tunnel_supervisor(
                PathBuf::from(cfg),
                control_port,
                parent_pid,
                token,
            ));
        }
        return;
    }

    // Single-Instance check: if Relay is already running, focus/reopen its window and exit cleanly.
    #[cfg(windows)]
    let _single_instance = match SingleInstanceGuard::acquire_or_wake_existing() {
        Some(g) => g,
        None => return,
    };

    let start_minimized = args.iter().any(|a| a == "--minimized");
    let service = RelayService::new();

    #[cfg(windows)]
    install_windows_shutdown_guard(service.clone());

    let state = AppState {
        service: service.clone(),
        quitting: AtomicBool::new(false),
        opening_window: AtomicBool::new(false),
        tray_items: OnceLock::new(),
    };

    let app = tauri::Builder::default()
        .manage(state)
        .invoke_handler(tauri::generate_handler![
            get_status,
            connect,
            disconnect,
            update_config,
            flush_caches,
            set_game_mode,
            run_diagnostics,
            list_running_apps,
            check_updates,
            hide_to_tray,
            minimize_window,
            open_data_folder,
            open_external_url,
            quit_app,
        ])
        .setup(move |app| {
            let open_item = MenuItem::with_id(app, "open", "Relay'i Aç", true, None::<&str>)?;
            let toggle_item =
                MenuItem::with_id(app, "toggle", "Bağlan", true, None::<&str>)?;
            let sep = PredefinedMenuItem::separator(app)?;
            let quit_item = MenuItem::with_id(app, "quit", "Çıkış", true, None::<&str>)?;
            let menu = Menu::with_items(app, &[&open_item, &toggle_item, &sep, &quit_item])?;

            let st = app.state::<AppState>();
            let _ = st.tray_items.set(TrayHandles {
                open: open_item,
                toggle: toggle_item,
                quit: quit_item,
            });
            sync_tray_labels(&st);

            let icon = tauri::image::Image::from_bytes(include_bytes!("../icons/icon.png"))?;
            let _tray = TrayIconBuilder::with_id("relay-tray")
                .icon(icon)
                .tooltip("Relay")
                .menu(&menu)
                .show_menu_on_left_click(false)
                .on_tray_icon_event(|tray, event| match event {
                    TrayIconEvent::Click {
                        button: MouseButton::Left,
                        button_state: MouseButtonState::Up,
                        ..
                    }
                    | TrayIconEvent::DoubleClick {
                        button: MouseButton::Left,
                        ..
                    } => {
                        open_or_focus_main_window(tray.app_handle(), true);
                    }
                    _ => {}
                })
                .on_menu_event(|app, event| match event.id().as_ref() {
                    "open" => open_or_focus_main_window(app, true),
                    "toggle" => {
                        let handle = app.clone();
                        tauri::async_runtime::spawn(async move {
                            let st = handle.state::<AppState>();
                            if st.service.is_connected() {
                                let _ = st.service.disable().await;
                            } else {
                                let _ = st.service.enable().await;
                            }
                            sync_tray_labels(&st);
                            if handle.get_webview_window("main").is_some() {
                                let status = st.service.status().await;
                                let _ = handle.emit("relay://status", status);
                            }
                        });
                    }
                    "quit" => {
                        let handle = app.clone();
                        tauri::async_runtime::spawn(async move {
                            let st = handle.state::<AppState>();
                            st.quitting.store(true, Ordering::SeqCst);
                            let _ = st.service.disable().await;
                            handle.exit(0);
                        });
                    }
                    _ => {}
                })
                .build(app)?;

            // Start local single-instance wake listener (reopens window when user clicks shortcut again)
            let wake_handle = app.handle().clone();
            tauri::async_runtime::spawn(async move {
                if let Ok(listener) = TcpListener::bind("127.0.0.1:0").await {
                    if let Ok(addr) = listener.local_addr() {
                        let dir = default_data_dir();
                        let _ = std::fs::create_dir_all(&dir);
                        let _ = std::fs::write(dir.join("instance.port"), addr.port().to_string());
                    }
                    loop {
                        if let Ok((mut s, _)) = listener.accept().await {
                            let mut buf = [0u8; 32];
                            if let Ok(n) = s.read(&mut buf).await {
                                if buf[..n].starts_with(b"SHOW") {
                                    open_or_focus_main_window(&wake_handle, true);
                                    let _ = s.write_all(b"OK\n").await;
                                }
                            }
                        }
                    }
                }
            });

            // Auto-connect if enabled (or started via Windows startup --minimized)
            let auto_connect = service.config().auto_connect || start_minimized;
            if auto_connect {
                let handle = app.handle().clone();
                tauri::async_runtime::spawn(async move {
                    let st = handle.state::<AppState>();
                    let _ = st.service.enable().await;
                    sync_tray_labels(&st);
                });
            }

            // Lazy WebView2: only spawn the window if NOT started with --minimized
            if !start_minimized {
                open_or_focus_main_window(app.handle(), false);
            }

            // Live telemetry push ONLY when the window is open (0% idle CPU in tray!)
            let handle_for_push = app.handle().clone();
            let srv_for_push = service.clone();
            tauri::async_runtime::spawn(async move {
                let mut ticker = tokio::time::interval(Duration::from_millis(800));
                loop {
                    ticker.tick().await;
                    if handle_for_push.get_webview_window("main").is_some() {
                        let snap = srv_for_push.status().await;
                        let _ = handle_for_push.emit("relay://status", snap);
                    }
                }
            });

            Ok(())
        })
        .build(tauri::generate_context!())
        .expect("error building Relay v3");

    app.run(|app_handle, event| match event {
        RunEvent::ExitRequested { api, .. } => {
            let st = app_handle.state::<AppState>();
            if !st.quitting.load(Ordering::SeqCst) {
                api.prevent_exit();
            }
        }
        RunEvent::Exit => {
            let st = app_handle.state::<AppState>();
            st.service.restore_system_proxy_sync();
        }
        _ => {}
    });
}
