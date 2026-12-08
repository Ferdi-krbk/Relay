use serde::Serialize;
use std::collections::BTreeMap;

#[derive(Debug, Clone, Serialize)]
pub struct RunningApp {
    pub exe_name: String,
    pub title: String,
}

/// Lists visible desktop applications via pure Win32 `EnumWindows` + `QueryFullProcessImageNameW`
/// (<1 ms, zero PowerShell/WMI subprocesses).
#[cfg(windows)]
pub fn list_running_apps() -> Vec<RunningApp> {
    use windows_sys::Win32::Foundation::{CloseHandle, BOOL, HWND, LPARAM};
    use windows_sys::Win32::System::Threading::{
        OpenProcess, QueryFullProcessImageNameW, PROCESS_QUERY_LIMITED_INFORMATION,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        EnumWindows, GetWindowTextLengthW, GetWindowTextW, GetWindowThreadProcessId, IsWindowVisible,
    };

    const SKIP_EXES: &[&str] = &[
        "explorer.exe",
        "applicationframehost.exe",
        "textinputhost.exe",
        "shellexperiencehost.exe",
        "startmenuexperiencehost.exe",
        "searchhost.exe",
        "systemsettings.exe",
        "relay.exe",
    ];

    let mut found: BTreeMap<String, RunningApp> = BTreeMap::new();

    unsafe extern "system" fn enum_cb(hwnd: HWND, lparam: LPARAM) -> BOOL {
        if IsWindowVisible(hwnd) == 0 {
            return 1;
        }
        let title_len = GetWindowTextLengthW(hwnd);
        if title_len <= 0 {
            return 1;
        }
        let mut title_buf = vec![0u16; (title_len + 1) as usize];
        let copied = GetWindowTextW(hwnd, title_buf.as_mut_ptr(), title_buf.len() as i32);
        if copied <= 0 {
            return 1;
        }
        let title = String::from_utf16_lossy(&title_buf[..copied as usize]).trim().to_string();
        if title.is_empty() {
            return 1;
        }

        let mut pid: u32 = 0;
        GetWindowThreadProcessId(hwnd, &mut pid);
        if pid == 0 {
            return 1;
        }

        let proc = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if proc.is_null() {
            return 1;
        }
        let mut path_buf = vec![0u16; 512];
        let mut path_len = path_buf.len() as u32;
        let ok = QueryFullProcessImageNameW(proc, 0, path_buf.as_mut_ptr(), &mut path_len);
        CloseHandle(proc);
        if ok == 0 || path_len == 0 {
            return 1;
        }

        let full = String::from_utf16_lossy(&path_buf[..path_len as usize]);
        let exe_name = std::path::Path::new(&full)
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("")
            .to_string();
        if exe_name.is_empty() {
            return 1;
        }
        let key = exe_name.to_ascii_lowercase();
        if SKIP_EXES.contains(&key.as_str()) {
            return 1;
        }

        let map = &mut *(lparam as *mut BTreeMap<String, RunningApp>);
        map.entry(key).or_insert(RunningApp { exe_name, title });
        1
    }

    unsafe {
        EnumWindows(Some(enum_cb), (&mut found as *mut BTreeMap<String, RunningApp>) as LPARAM);
    }
    found.into_values().collect()
}

#[cfg(not(windows))]
pub fn list_running_apps() -> Vec<RunningApp> {
    Vec::new()
}
