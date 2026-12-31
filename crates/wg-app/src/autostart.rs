use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SUCCESS};
use windows::Win32::System::Registry::{
    RegCloseKey, RegDeleteValueW, RegOpenKeyExW, RegQueryValueExW, RegSetValueExW, HKEY,
    HKEY_CURRENT_USER, KEY_READ, KEY_WRITE, REG_EXPAND_SZ, REG_SZ, REG_VALUE_TYPE,
};

const RUN_SUBKEY: PCWSTR = w!(r"Software\Microsoft\Windows\CurrentVersion\Run");
const VALUE_NAME: PCWSTR = w!("WatchGame");

struct RegKeyGuard(HKEY);

impl Drop for RegKeyGuard {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            unsafe {
                let _ = RegCloseKey(self.0);
            }
        }
    }
}

pub fn read_command() -> Option<String> {
    let mut hkey = HKEY::default();
    let status = unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, RUN_SUBKEY, 0, KEY_READ, &mut hkey) };
    if status != ERROR_SUCCESS {
        return None;
    }
    let _guard = RegKeyGuard(hkey);

    let mut val_type = REG_VALUE_TYPE::default();
    let mut cb_data = 0u32;
    let status = unsafe {
        RegQueryValueExW(
            hkey,
            VALUE_NAME,
            None,
            Some(&mut val_type),
            None,
            Some(&mut cb_data),
        )
    };
    if status != ERROR_SUCCESS || cb_data == 0 {
        return None;
    }
    if val_type != REG_SZ && val_type != REG_EXPAND_SZ {
        return None;
    }

    let mut buf = vec![0u8; cb_data as usize];
    let status = unsafe {
        RegQueryValueExW(
            hkey,
            VALUE_NAME,
            None,
            Some(&mut val_type),
            Some(buf.as_mut_ptr()),
            Some(&mut cb_data),
        )
    };
    if status != ERROR_SUCCESS {
        return None;
    }

    let u16_len = (cb_data as usize) / 2;
    let wide: Vec<u16> = buf[..u16_len * 2]
        .as_chunks::<2>()
        .0
        .iter()
        .map(|&c| u16::from_le_bytes(c))
        .take_while(|&ch| ch != 0)
        .collect();
    let s = String::from_utf16_lossy(&wide).trim().to_string();
    (!s.is_empty()).then_some(s)
}

pub fn is_enabled() -> bool {
    read_command().is_some()
}

pub fn desired_command(exe_path: &std::path::Path, delay_secs: u32) -> String {
    let clamped = delay_secs.min(300);
    if clamped > 0 {
        format!("\"{}\" --minimized --startup-delay {clamped}", exe_path.display())
    } else {
        format!("\"{}\" --minimized", exe_path.display())
    }
}

pub fn set_enabled(enabled: bool, delay_secs: u32) -> Result<(), String> {
    let mut hkey = HKEY::default();
    let status = unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, RUN_SUBKEY, 0, KEY_WRITE, &mut hkey) };
    if status != ERROR_SUCCESS {
        return Err(format!("打开开机自启注册表项失败 (code={})", status.0));
    }
    let _guard = RegKeyGuard(hkey);

    if enabled {
        let exe_path =
            std::env::current_exe().map_err(|e| format!("获取当前程序路径失败: {e}"))?;
        let cmd = desired_command(&exe_path, delay_secs);
        let wide: Vec<u16> = cmd.encode_utf16().chain(std::iter::once(0)).collect();
        let bytes =
            unsafe { std::slice::from_raw_parts(wide.as_ptr() as *const u8, wide.len() * 2) };
        let status = unsafe { RegSetValueExW(hkey, VALUE_NAME, 0, REG_SZ, Some(bytes)) };
        if status != ERROR_SUCCESS {
            return Err(format!("写入开机自启注册表失败 (code={})", status.0));
        }
    } else {
        let status = unsafe { RegDeleteValueW(hkey, VALUE_NAME) };
        if status != ERROR_SUCCESS && status != ERROR_FILE_NOT_FOUND {
            return Err(format!("移除开机自启注册表失败 (code={})", status.0));
        }
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn desired_command_formats_delay_flag() {
        let exe = Path::new(r"C:\Apps\WatchGame.exe");
        assert_eq!(desired_command(exe, 0), r#""C:\Apps\WatchGame.exe" --minimized"#);
        assert_eq!(
            desired_command(exe, 30),
            r#""C:\Apps\WatchGame.exe" --minimized --startup-delay 30"#
        );
        assert_eq!(
            desired_command(exe, 999),
            r#""C:\Apps\WatchGame.exe" --minimized --startup-delay 300"#
        );
    }
}
