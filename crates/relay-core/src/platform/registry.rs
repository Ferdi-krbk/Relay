use crate::config::{default_data_dir, PROXY_HOST};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::fs;
use std::path::{Path, PathBuf};

const LOCAL_BYPASS_LIST: &str =
    "localhost;127.0.0.1;127.*;[::1];::1;10.*;172.16.*;172.17.*;172.18.*;172.19.*;172.20.*;172.21.*;172.22.*;172.23.*;172.24.*;172.25.*;172.26.*;172.27.*;172.28.*;172.29.*;172.30.*;172.31.*;192.168.*;*.local;<local>";

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
pub struct ProxyBaseline {
    #[serde(default)]
    pub proxy_enable: Option<u32>,
    #[serde(default)]
    pub proxy_server: Option<String>,
    #[serde(default)]
    pub proxy_override: Option<String>,
    #[serde(default)]
    pub auto_config_url: Option<String>,
}

impl ProxyBaseline {
    /// Parses both Relay v3 object JSON and Relay v2 list-of-entries JSON seamlessly.
    pub fn parse_compat(raw: &str) -> Option<Self> {
        let clean = raw.trim_start_matches('\u{feff}');
        let val: Value = serde_json::from_str(clean).ok()?;
        if let Some(arr) = val.as_array() {
            let mut b = ProxyBaseline::default();
            for item in arr {
                let name = item.get("Name").and_then(|v| v.as_str()).unwrap_or("");
                let exists = item.get("Exists").and_then(|v| v.as_bool()).unwrap_or(false);
                if !exists {
                    continue;
                }
                match name {
                    "ProxyEnable" => {
                        b.proxy_enable = item.get("Value").and_then(|v| v.as_u64()).map(|n| n as u32);
                    }
                    "ProxyServer" => {
                        b.proxy_server = item.get("Value").and_then(|v| v.as_str()).map(|s| s.to_string());
                    }
                    "ProxyOverride" => {
                        b.proxy_override = item.get("Value").and_then(|v| v.as_str()).map(|s| s.to_string());
                    }
                    "AutoConfigURL" => {
                        b.auto_config_url = item.get("Value").and_then(|v| v.as_str()).map(|s| s.to_string());
                    }
                    _ => {}
                }
            }
            return Some(b);
        }
        serde_json::from_value(val).ok()
    }

    /// Strips any stale Relay loopback entries so we never restore a dead local proxy.
    fn sanitize_relay_entries(&mut self) {
        if self
            .proxy_server
            .as_deref()
            .map(is_relay_loopback_proxy)
            .unwrap_or(false)
        {
            self.proxy_enable = Some(0);
            self.proxy_server = None;
            self.proxy_override = None;
        }
        if self
            .auto_config_url
            .as_deref()
            .map(is_relay_pac_url)
            .unwrap_or(false)
        {
            self.auto_config_url = None;
        }
    }
}

fn is_relay_loopback_proxy(s: &str) -> bool {
    (11888..=11899).any(|p| s.contains(&format!("{PROXY_HOST}:{p}")))
}

fn is_relay_pac_url(s: &str) -> bool {
    s.starts_with(&format!("http://{PROXY_HOST}:")) && s.ends_with("/proxy.pac")
}

pub struct WindowsProxyManager {
    baseline_path: PathBuf,
}

impl WindowsProxyManager {
    pub fn new(data_dir: impl AsRef<Path>) -> Self {
        Self {
            baseline_path: data_dir.as_ref().join("browser-settings.json"),
        }
    }

    pub fn default_manager() -> Self {
        Self::new(default_data_dir())
    }

    pub fn baseline_path(&self) -> &Path {
        &self.baseline_path
    }

    pub fn is_relay_proxy_active(&self, port: u16) -> bool {
        let current = read_wininet_settings();
        let expected_srv = format!("{PROXY_HOST}:{port}");
        current.proxy_enable == Some(1)
            && current
                .proxy_server
                .as_deref()
                .map(|s| s.contains(&expected_srv))
                .unwrap_or(false)
    }

    /// Captures original user proxy settings once (never overwrites baseline with Relay's own settings),
    /// then applies clean System Proxy (without racing AutoConfigURL) + `INTERNET_OPTION_PER_CONNECTION_OPTION`
    /// so Chrome/Edge/Discord pick up the change in <1 ms.
    pub fn apply_proxy(&self, port: u16, bypass_domains: &[String]) -> Result<(), String> {
        let current = read_wininet_settings();
        let already_relay = current
            .proxy_server
            .as_deref()
            .map(is_relay_loopback_proxy)
            .unwrap_or(false)
            || current
                .auto_config_url
                .as_deref()
                .map(is_relay_pac_url)
                .unwrap_or(false);

        if !self.baseline_path.is_file() && !already_relay {
            if let Some(parent) = self.baseline_path.parent() {
                let _ = fs::create_dir_all(parent);
            }
            if let Ok(json) = serde_json::to_string_pretty(&current) {
                let tmp = self.baseline_path.with_extension("json.tmp");
                if fs::write(&tmp, json).is_ok() {
                    let _ = fs::rename(&tmp, &self.baseline_path);
                }
            }
        }

        let mut overrides: Vec<String> = LOCAL_BYPASS_LIST.split(';').map(|s| s.to_string()).collect();
        for d in bypass_domains {
            let clean = d.trim().trim_matches('.');
            if !clean.is_empty() {
                overrides.push(clean.to_string());
                overrides.push(format!("*.{clean}"));
            }
        }
        let override_str = overrides.join(";");
        let proxy_server = format!("{PROXY_HOST}:{port}");

        // Never set BOTH ProxyEnable=1 and AutoConfigURL (avoids Chromium PAC cold-start race).
        let target = ProxyBaseline {
            proxy_enable: Some(1),
            proxy_server: Some(proxy_server),
            proxy_override: Some(override_str),
            auto_config_url: None,
        };
        write_wininet_settings(&target)?;
        apply_wininet_per_connection(&target);
        notify_wininet_refresh();
        Ok(())
    }

    /// Restores the saved baseline (or disables Relay's own proxy if still set) and removes baseline file.
    /// Idempotent: if already restored and Windows proxy is NOT pointing at Relay, does nothing
    /// (preserves any pre-existing user/corporate proxy!).
    pub fn restore_proxy(&self) -> Result<(), String> {
        let has_baseline = self.baseline_path.is_file();
        let current = read_wininet_settings();
        let pointing_to_relay = current
            .proxy_server
            .as_deref()
            .map(is_relay_loopback_proxy)
            .unwrap_or(false)
            || current
                .auto_config_url
                .as_deref()
                .map(is_relay_pac_url)
                .unwrap_or(false);

        if !has_baseline && !pointing_to_relay {
            return Ok(());
        }

        let mut baseline = if has_baseline {
            fs::read_to_string(&self.baseline_path)
                .ok()
                .and_then(|s| ProxyBaseline::parse_compat(&s))
                .unwrap_or(ProxyBaseline {
                    proxy_enable: Some(0),
                    proxy_server: None,
                    proxy_override: None,
                    auto_config_url: None,
                })
        } else {
            ProxyBaseline {
                proxy_enable: Some(0),
                proxy_server: None,
                proxy_override: None,
                auto_config_url: None,
            }
        };
        baseline.sanitize_relay_entries();

        write_wininet_settings(&baseline)?;
        apply_wininet_per_connection(&baseline);
        notify_wininet_refresh();
        let _ = fs::remove_file(&self.baseline_path);
        Ok(())
    }
}

#[cfg(windows)]
fn to_wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

#[cfg(windows)]
fn read_reg_string(hkey: windows_sys::Win32::System::Registry::HKEY, name: &str) -> Option<String> {
    use windows_sys::Win32::System::Registry::{RegQueryValueExW, REG_SZ};
    let wname = to_wide(name);
    let mut rtype: u32 = 0;
    let mut size: u32 = 0;
    let rc = unsafe {
        RegQueryValueExW(
            hkey,
            wname.as_ptr(),
            std::ptr::null_mut(),
            &mut rtype,
            std::ptr::null_mut(),
            &mut size,
        )
    };
    if rc != 0 || rtype != REG_SZ || size < 2 {
        return None;
    }
    let mut buf = vec![0u16; (size as usize) / 2];
    let rc = unsafe {
        RegQueryValueExW(
            hkey,
            wname.as_ptr(),
            std::ptr::null_mut(),
            &mut rtype,
            buf.as_mut_ptr() as *mut u8,
            &mut size,
        )
    };
    if rc != 0 {
        return None;
    }
    while buf.last() == Some(&0) {
        buf.pop();
    }
    String::from_utf16(&buf).ok()
}

#[cfg(windows)]
fn read_reg_dword(hkey: windows_sys::Win32::System::Registry::HKEY, name: &str) -> Option<u32> {
    use windows_sys::Win32::System::Registry::{RegQueryValueExW, REG_DWORD};
    let wname = to_wide(name);
    let mut rtype: u32 = 0;
    let mut val: u32 = 0;
    let mut size: u32 = 4;
    let rc = unsafe {
        RegQueryValueExW(
            hkey,
            wname.as_ptr(),
            std::ptr::null_mut(),
            &mut rtype,
            &mut val as *mut u32 as *mut u8,
            &mut size,
        )
    };
    if rc == 0 && rtype == REG_DWORD {
        Some(val)
    } else {
        None
    }
}

#[cfg(windows)]
fn set_reg_dword(
    hkey: windows_sys::Win32::System::Registry::HKEY,
    name: &str,
    val: u32,
) -> Result<(), String> {
    use windows_sys::Win32::System::Registry::{RegSetValueExW, REG_DWORD};
    let wname = to_wide(name);
    let rc = unsafe {
        RegSetValueExW(
            hkey,
            wname.as_ptr(),
            0,
            REG_DWORD,
            &val as *const u32 as *const u8,
            4,
        )
    };
    if rc == 0 {
        Ok(())
    } else {
        Err(format!("RegSetValueExW({name}) failed: {rc}"))
    }
}

#[cfg(windows)]
fn set_or_delete_reg_string(
    hkey: windows_sys::Win32::System::Registry::HKEY,
    name: &str,
    val: Option<&str>,
) -> Result<(), String> {
    use windows_sys::Win32::System::Registry::{RegDeleteValueW, RegSetValueExW, REG_SZ};
    let wname = to_wide(name);
    match val {
        Some(s) if !s.is_empty() => {
            let wval = to_wide(s);
            let rc = unsafe {
                RegSetValueExW(
                    hkey,
                    wname.as_ptr(),
                    0,
                    REG_SZ,
                    wval.as_ptr() as *const u8,
                    (wval.len() * 2) as u32,
                )
            };
            if rc == 0 {
                Ok(())
            } else {
                Err(format!("RegSetValueExW({name}) failed: {rc}"))
            }
        }
        _ => {
            unsafe {
                RegDeleteValueW(hkey, wname.as_ptr());
            }
            Ok(())
        }
    }
}

#[cfg(windows)]
pub fn read_wininet_settings() -> ProxyBaseline {
    use windows_sys::Win32::System::Registry::{
        RegCloseKey, RegOpenKeyExW, HKEY_CURRENT_USER, KEY_READ,
    };
    let subkey = to_wide(r"Software\Microsoft\Windows\CurrentVersion\Internet Settings");
    let mut hkey = std::ptr::null_mut();
    let rc = unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, subkey.as_ptr(), 0, KEY_READ, &mut hkey) };
    if rc != 0 {
        return ProxyBaseline::default();
    }
    let out = ProxyBaseline {
        proxy_enable: read_reg_dword(hkey, "ProxyEnable"),
        proxy_server: read_reg_string(hkey, "ProxyServer"),
        proxy_override: read_reg_string(hkey, "ProxyOverride"),
        auto_config_url: read_reg_string(hkey, "AutoConfigURL"),
    };
    unsafe {
        RegCloseKey(hkey);
    }
    out
}

#[cfg(windows)]
fn write_wininet_settings(settings: &ProxyBaseline) -> Result<(), String> {
    use windows_sys::Win32::System::Registry::{
        RegCloseKey, RegOpenKeyExW, HKEY_CURRENT_USER, KEY_SET_VALUE,
    };
    let subkey = to_wide(r"Software\Microsoft\Windows\CurrentVersion\Internet Settings");
    let mut hkey = std::ptr::null_mut();
    let rc = unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, subkey.as_ptr(), 0, KEY_SET_VALUE, &mut hkey) };
    if rc != 0 {
        return Err(format!("RegOpenKeyExW failed: {rc}"));
    }
    let res = (|| {
        set_reg_dword(hkey, "ProxyEnable", settings.proxy_enable.unwrap_or(0))?;
        set_or_delete_reg_string(hkey, "ProxyServer", settings.proxy_server.as_deref())?;
        set_or_delete_reg_string(hkey, "ProxyOverride", settings.proxy_override.as_deref())?;
        set_or_delete_reg_string(hkey, "AutoConfigURL", settings.auto_config_url.as_deref())?;
        Ok(())
    })();
    unsafe {
        RegCloseKey(hkey);
    }
    res
}

/// Synchronizes WinINet `Connections\DefaultConnectionSettings` immediately via
/// `INTERNET_OPTION_PER_CONNECTION_OPTION` so Chromium/Edge/WinINet apps react in <1 ms.
#[cfg(windows)]
fn apply_wininet_per_connection(settings: &ProxyBaseline) {
    use windows_sys::Win32::Networking::WinInet::{
        InternetSetOptionW, INTERNET_OPTION_PER_CONNECTION_OPTION, INTERNET_PER_CONN_AUTOCONFIG_URL,
        INTERNET_PER_CONN_FLAGS, INTERNET_PER_CONN_OPTIONW, INTERNET_PER_CONN_OPTIONW_0,
        INTERNET_PER_CONN_OPTION_LISTW, INTERNET_PER_CONN_PROXY_BYPASS,
        INTERNET_PER_CONN_PROXY_SERVER, PROXY_TYPE_AUTO_PROXY_URL, PROXY_TYPE_DIRECT,
        PROXY_TYPE_PROXY,
    };

    let mut flags = PROXY_TYPE_DIRECT;
    let srv = settings.proxy_server.as_deref().unwrap_or("");
    let ovr = settings.proxy_override.as_deref().unwrap_or("");
    let pac = settings.auto_config_url.as_deref().unwrap_or("");

    if settings.proxy_enable == Some(1) && !srv.is_empty() {
        flags |= PROXY_TYPE_PROXY;
    }
    if !pac.is_empty() {
        flags |= PROXY_TYPE_AUTO_PROXY_URL;
    }

    let mut w_srv = to_wide(srv);
    let mut w_ovr = to_wide(ovr);
    let mut w_pac = to_wide(pac);

    let mut opts = [
        INTERNET_PER_CONN_OPTIONW {
            dwOption: INTERNET_PER_CONN_FLAGS,
            Value: INTERNET_PER_CONN_OPTIONW_0 { dwValue: flags },
        },
        INTERNET_PER_CONN_OPTIONW {
            dwOption: INTERNET_PER_CONN_PROXY_SERVER,
            Value: INTERNET_PER_CONN_OPTIONW_0 {
                pszValue: w_srv.as_mut_ptr(),
            },
        },
        INTERNET_PER_CONN_OPTIONW {
            dwOption: INTERNET_PER_CONN_PROXY_BYPASS,
            Value: INTERNET_PER_CONN_OPTIONW_0 {
                pszValue: w_ovr.as_mut_ptr(),
            },
        },
        INTERNET_PER_CONN_OPTIONW {
            dwOption: INTERNET_PER_CONN_AUTOCONFIG_URL,
            Value: INTERNET_PER_CONN_OPTIONW_0 {
                pszValue: w_pac.as_mut_ptr(),
            },
        },
    ];

    let mut list = INTERNET_PER_CONN_OPTION_LISTW {
        dwSize: std::mem::size_of::<INTERNET_PER_CONN_OPTION_LISTW>() as u32,
        pszConnection: std::ptr::null_mut(),
        dwOptionCount: opts.len() as u32,
        dwOptionError: 0,
        pOptions: opts.as_mut_ptr(),
    };

    unsafe {
        InternetSetOptionW(
            std::ptr::null_mut(),
            INTERNET_OPTION_PER_CONNECTION_OPTION,
            &mut list as *mut _ as *mut core::ffi::c_void,
            list.dwSize,
        );
    }
}

#[cfg(windows)]
fn notify_wininet_refresh() {
    use windows_sys::Win32::Networking::WinInet::{
        InternetSetOptionW, INTERNET_OPTION_REFRESH, INTERNET_OPTION_SETTINGS_CHANGED,
    };
    unsafe {
        InternetSetOptionW(
            std::ptr::null_mut(),
            INTERNET_OPTION_SETTINGS_CHANGED,
            std::ptr::null_mut(),
            0,
        );
        InternetSetOptionW(
            std::ptr::null_mut(),
            INTERNET_OPTION_REFRESH,
            std::ptr::null_mut(),
            0,
        );
    }
}

#[cfg(not(windows))]
pub fn read_wininet_settings() -> ProxyBaseline {
    ProxyBaseline::default()
}
#[cfg(not(windows))]
fn write_wininet_settings(_settings: &ProxyBaseline) -> Result<(), String> {
    Ok(())
}
#[cfg(not(windows))]
fn apply_wininet_per_connection(_settings: &ProxyBaseline) {}
#[cfg(not(windows))]
fn notify_wininet_refresh() {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_legacy_v2_list_baseline_and_sanitizes_relay() {
        let v2 = r#"[
            {"Name": "ProxyEnable", "Exists": true, "Value": 1, "Kind": 4},
            {"Name": "ProxyServer", "Exists": true, "Value": "corp.proxy:8080", "Kind": 1},
            {"Name": "AutoConfigURL", "Exists": false}
        ]"#;
        let b = ProxyBaseline::parse_compat(v2).unwrap();
        assert_eq!(b.proxy_enable, Some(1));
        assert_eq!(b.proxy_server.as_deref(), Some("corp.proxy:8080"));

        let mut stale = ProxyBaseline {
            proxy_enable: Some(1),
            proxy_server: Some("127.0.0.1:11893".to_string()),
            proxy_override: Some("<local>".to_string()),
            auto_config_url: Some("http://127.0.0.1:11893/proxy.pac".to_string()),
        };
        stale.sanitize_relay_entries();
        assert_eq!(stale.proxy_enable, Some(0));
        assert!(stale.proxy_server.is_none());
        assert!(stale.auto_config_url.is_none());
    }
}
