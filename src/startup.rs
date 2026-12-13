//! Windows logon startup registration (`HKCU\...\Run`), single-instance lock,
//! and helper to open Windows Sound Settings.

use anyhow::{Context, Result};
use windows::Win32::Foundation::{CloseHandle, ERROR_ALREADY_EXISTS, GetLastError, HANDLE};
use windows::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, KEY_READ, KEY_SET_VALUE, REG_SZ, RegCloseKey, RegDeleteValueW,
    RegOpenKeyExW, RegQueryValueExW, RegSetValueExW,
};
use windows::Win32::System::Threading::CreateMutexW;
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
use windows::core::PCWSTR;

const RUN_KEY: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Run";
const VALUE_NAME: &str = "Surround51";

fn to_wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

/// Checks whether Surround51 is currently registered to start at Windows logon.
pub fn is_enabled() -> bool {
    let subkey = to_wide(RUN_KEY);
    let name = to_wide(VALUE_NAME);
    let mut hkey = HKEY::default();
    unsafe {
        if RegOpenKeyExW(HKEY_CURRENT_USER, PCWSTR(subkey.as_ptr()), Some(0), KEY_READ, &mut hkey)
            .is_err()
        {
            return false;
        }
        let mut size = 0u32;
        let exists = RegQueryValueExW(
            hkey,
            PCWSTR(name.as_ptr()),
            None,
            None,
            None,
            Some(&mut size),
        )
        .is_ok();
        let _ = RegCloseKey(hkey);
        exists
    }
}

/// Enables or disables starting Surround51 minimized in the system tray at Windows logon.
pub fn set_enabled(enable: bool) -> Result<()> {
    let subkey = to_wide(RUN_KEY);
    let name = to_wide(VALUE_NAME);
    let mut hkey = HKEY::default();
    unsafe {
        RegOpenKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(subkey.as_ptr()),
            Some(0),
            KEY_SET_VALUE,
            &mut hkey,
        )
        .ok()
        .context("Failed to open Windows Startup registry key")?;

        let res = if enable {
            let exe = std::env::current_exe().context("Failed to locate current executable")?;
            let cmd = format!("\"{}\" --minimized", exe.display());
            let wide = to_wide(&cmd);
            let bytes = std::slice::from_raw_parts(wide.as_ptr() as *const u8, wide.len() * 2);
            RegSetValueExW(hkey, PCWSTR(name.as_ptr()), Some(0), REG_SZ, Some(bytes))
                .ok()
                .context("Failed to write Startup registry entry")
        } else {
            let r = RegDeleteValueW(hkey, PCWSTR(name.as_ptr()));
            // Ignore ERROR_FILE_NOT_FOUND when already absent.
            let _ = r;
            Ok(())
        };

        let _ = RegCloseKey(hkey);
        res
    }
}

/// Opens Windows Sound Settings so the user can pick "CABLE Input" as default output.
pub fn open_sound_settings() {
    let verb = to_wide("open");
    let target = to_wide("ms-settings:sound");
    unsafe {
        ShellExecuteW(
            None,
            PCWSTR(verb.as_ptr()),
            PCWSTR(target.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        );
    }
}

/// Holds a named Win32 mutex so only one instance of Surround51 runs at a time.
pub struct SingleInstance {
    handle: HANDLE,
}

impl SingleInstance {
    /// Returns `Some(guard)` if this is the sole running instance, or `None` if already running.
    pub fn acquire() -> Option<Self> {
        let name = to_wide("Local\\Surround51_SingleInstance_v1");
        unsafe {
            let handle = CreateMutexW(None, false, PCWSTR(name.as_ptr())).ok()?;
            if GetLastError() == ERROR_ALREADY_EXISTS {
                let _ = CloseHandle(handle);
                return None;
            }
            Some(Self { handle })
        }
    }
}

impl Drop for SingleInstance {
    fn drop(&mut self) {
        if !self.handle.is_invalid() {
            unsafe {
                let _ = CloseHandle(self.handle);
            }
        }
    }
}
