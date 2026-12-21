use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use windows::core::w;
use windows::Win32::System::Registry::{
    RegCloseKey, RegDeleteValueW, RegOpenKeyExW, RegQueryValueExW, RegSetValueExW, HKEY,
    HKEY_CURRENT_USER, KEY_READ, KEY_SET_VALUE, REG_SZ, REG_VALUE_TYPE,
};

const RUN_KEY_PATH: windows::core::PCWSTR =
    w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run");
const RUN_VALUE_NAME: windows::core::PCWSTR = w!("Driftframe");

fn to_wide_null(s: &str) -> Vec<u16> {
    OsStr::new(s).encode_wide().chain(std::iter::once(0)).collect()
}

pub fn current_exe_command_line() -> Result<String, String> {
    let exe = std::env::current_exe().map_err(|e| format!("Failed to locate executable: {e}"))?;
    Ok(format!("\"{}\" --quiet", exe.display()))
}

pub fn is_start_with_windows_enabled() -> bool {
    unsafe {
        let mut hkey = HKEY::default();
        if RegOpenKeyExW(HKEY_CURRENT_USER, RUN_KEY_PATH, 0, KEY_READ, &mut hkey).is_err() {
            return false;
        }
        let mut ty = REG_VALUE_TYPE::default();
        let mut len: u32 = 0;
        let res = RegQueryValueExW(hkey, RUN_VALUE_NAME, None, Some(&mut ty), None, Some(&mut len));
        let _ = RegCloseKey(hkey);
        res.is_ok() && ty == REG_SZ && len > 2
    }
}

pub fn set_start_with_windows(enabled: bool) -> Result<(), String> {
    unsafe {
        let mut hkey = HKEY::default();
        let err = RegOpenKeyExW(
            HKEY_CURRENT_USER,
            RUN_KEY_PATH,
            0,
            KEY_SET_VALUE,
            &mut hkey,
        );
        if err.is_err() {
            return Err("Failed to open HKCU Run registry key.".to_string());
        }
        let res = if enabled {
            let cmd = current_exe_command_line()?;
            let wide = to_wide_null(&cmd);
            let bytes = std::slice::from_raw_parts(wide.as_ptr() as *const u8, wide.len() * 2);
            RegSetValueExW(hkey, RUN_VALUE_NAME, 0, REG_SZ, Some(bytes))
                .ok()
                .map_err(|e| format!("Failed to write startup entry: {e}"))
        } else {
            let del = RegDeleteValueW(hkey, RUN_VALUE_NAME);
            // Deleting a value that doesn't exist is fine.
            if del.is_ok() || del.0 == 2 /* ERROR_FILE_NOT_FOUND */ {
                Ok(())
            } else {
                Err(format!("Failed to remove startup entry: code {}", del.0))
            }
        };
        let _ = RegCloseKey(hkey);
        res
    }
}
