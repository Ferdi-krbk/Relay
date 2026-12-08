use std::path::{Path, PathBuf};

/// Returns `%APPDATA%\Microsoft\Windows\Start Menu\Programs\Startup\Relay.lnk`.
pub fn startup_shortcut_path() -> Option<PathBuf> {
    let appdata = std::env::var("APPDATA").ok()?;
    Some(
        PathBuf::from(appdata)
            .join("Microsoft")
            .join("Windows")
            .join("Start Menu")
            .join("Programs")
            .join("Startup")
            .join("Relay.lnk"),
    )
}

pub fn is_startup_enabled() -> bool {
    startup_shortcut_path().map(|p| p.is_file()).unwrap_or(false)
}

/// Pure Win32 COM `IShellLinkW` Startup `.lnk` manager (zero PowerShell, zero Registry Run keys — Kaspersky-safe).
pub fn set_startup_enabled(enabled: bool) -> Result<(), String> {
    let Some(lnk_path) = startup_shortcut_path() else {
        return Err("APPDATA not available".to_string());
    };
    if !enabled {
        if lnk_path.is_file() {
            let _ = std::fs::remove_file(&lnk_path);
        }
        return Ok(());
    }
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    create_shortcut(&lnk_path, &exe, "--minimized")
}

#[cfg(windows)]
pub fn create_shortcut(lnk_path: &Path, target_exe: &Path, args: &str) -> Result<(), String> {
    use windows::core::{Interface, HSTRING};
    use windows::Win32::System::Com::{
        CoCreateInstance, CoInitializeEx, CoUninitialize, IPersistFile, CLSCTX_INPROC_SERVER,
        COINIT_APARTMENTTHREADED,
    };
    use windows::Win32::UI::Shell::{IShellLinkW, ShellLink};

    if let Some(parent) = lnk_path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }

    unsafe {
        let hr = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let should_uninit = hr.is_ok();

        let res = (|| -> Result<(), String> {
            let link: IShellLinkW =
                CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).map_err(|e| e.to_string())?;
            link.SetPath(&HSTRING::from(target_exe.as_os_str()))
                .map_err(|e| e.to_string())?;
            link.SetArguments(&HSTRING::from(args))
                .map_err(|e| e.to_string())?;
            if let Some(dir) = target_exe.parent() {
                link.SetWorkingDirectory(&HSTRING::from(dir.as_os_str()))
                    .map_err(|e| e.to_string())?;
            }
            link.SetDescription(&HSTRING::from("Relay Network Protection"))
                .map_err(|e| e.to_string())?;

            let persist: IPersistFile = link.cast().map_err(|e| e.to_string())?;
            persist
                .Save(&HSTRING::from(lnk_path.as_os_str()), true)
                .map_err(|e| e.to_string())?;
            Ok(())
        })();

        if should_uninit {
            CoUninitialize();
        }
        res
    }
}

#[cfg(not(windows))]
pub fn create_shortcut(_lnk_path: &Path, _target_exe: &Path, _args: &str) -> Result<(), String> {
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn com_shortcut_creates_valid_lnk_file() {
        let dir = tempfile::tempdir().unwrap();
        let lnk = dir.path().join("RelayTest.lnk");
        let exe = std::env::current_exe().unwrap();
        create_shortcut(&lnk, &exe, "--minimized").unwrap();
        assert!(lnk.is_file());
        assert!(std::fs::metadata(&lnk).unwrap().len() > 64);
    }
}
