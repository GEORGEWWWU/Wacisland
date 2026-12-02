use std::os::windows::ffi::OsStrExt;

use windows::core::{w, Result};
use windows::Win32::Foundation::{
    ERROR_FILENAME_EXCED_RANGE, ERROR_FILE_NOT_FOUND, E_NOTIMPL, HWND, RECT,
};
use windows::Win32::Graphics::Dwm::{
    DwmGetWindowAttribute, DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS,
};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MonitorFromWindow, MONITORINFO, MONITOR_DEFAULTTONULL,
};
use windows::Win32::System::Registry::{
    RegCloseKey, RegCreateKeyExW, RegDeleteValueW, RegGetValueW, RegSetValueExW, HKEY,
    HKEY_CURRENT_USER, KEY_SET_VALUE, REG_OPTION_NON_VOLATILE, REG_SZ, RRF_RT_REG_SZ,
};
use windows::Win32::UI::Shell::{SHQueryUserNotificationState, QUNS_RUNNING_D3D_FULL_SCREEN};
use windows::Win32::UI::WindowsAndMessaging::{
    GetDesktopWindow, GetForegroundWindow, GetShellWindow, GetWindowRect, GetWindowThreadProcessId,
    IsIconic, SetWindowDisplayAffinity, WDA_EXCLUDEFROMCAPTURE, WDA_NONE,
};

const RUN_KEY: windows::core::PCWSTR = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run");
const RUN_NAME: windows::core::PCWSTR = w!("Wacisland");

pub fn starts_at_sign_in() -> bool {
    let mut bytes = 0;
    unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            RUN_KEY,
            RUN_NAME,
            RRF_RT_REG_SZ,
            None,
            None,
            Some(&mut bytes),
        )
        .is_ok()
    }
}

pub fn set_start_at_sign_in(enabled: bool) -> Result<()> {
    let command = if enabled {
        let exe = std::env::current_exe()?;
        let mut command = Vec::new();
        command.push(u16::from(b'"'));
        command.extend(exe.as_os_str().encode_wide());
        command.push(u16::from(b'"'));
        command.extend(" --autostart".encode_utf16());
        if command.len() > 260 {
            return Err(windows::core::Error::from_hresult(
                ERROR_FILENAME_EXCED_RANGE.to_hresult(),
            ));
        }
        command.push(0);
        command
    } else {
        Vec::new()
    };
    unsafe {
        let mut key = HKEY::default();
        RegCreateKeyExW(
            HKEY_CURRENT_USER,
            RUN_KEY,
            0,
            None,
            REG_OPTION_NON_VOLATILE,
            KEY_SET_VALUE,
            None,
            &mut key,
            None,
        )
        .ok()?;
        let result = if enabled {
            let data = std::slice::from_raw_parts(command.as_ptr().cast::<u8>(), command.len() * 2);
            RegSetValueExW(key, RUN_NAME, 0, REG_SZ, Some(data)).ok()
        } else {
            let status = RegDeleteValueW(key, RUN_NAME);
            if status == ERROR_FILE_NOT_FOUND {
                Ok(())
            } else {
                status.ok()
            }
        };
        let _ = RegCloseKey(key);
        result
    }
}

pub fn exclude_from_capture(hwnd: HWND, enabled: bool) -> Result<()> {
    if enabled && !supports_capture_exclusion() {
        return Err(windows::core::Error::from_hresult(E_NOTIMPL));
    }
    unsafe {
        SetWindowDisplayAffinity(
            hwnd,
            if enabled {
                WDA_EXCLUDEFROMCAPTURE
            } else {
                WDA_NONE
            },
        )
    }
}

pub fn supports_capture_exclusion() -> bool {
    crate::gfx::windows_version().build >= 19041
}

pub fn fullscreen_on_island_monitor(island: HWND) -> bool {
    unsafe {
        if SHQueryUserNotificationState().is_ok_and(|state| state == QUNS_RUNNING_D3D_FULL_SCREEN) {
            return true;
        }
        let foreground = GetForegroundWindow();
        if foreground.is_invalid()
            || foreground == GetDesktopWindow()
            || foreground == GetShellWindow()
            || IsIconic(foreground).as_bool()
        {
            return false;
        }
        let mut pid = 0;
        GetWindowThreadProcessId(foreground, Some(&mut pid));
        if pid == std::process::id() {
            return false;
        }
        let mut cloaked = 0u32;
        if DwmGetWindowAttribute(
            foreground,
            DWMWA_CLOAKED,
            (&mut cloaked as *mut u32).cast(),
            4,
        )
        .is_ok()
            && cloaked != 0
        {
            return false;
        }
        let monitor = MonitorFromWindow(island, MONITOR_DEFAULTTONULL);
        if monitor.is_invalid() || monitor != MonitorFromWindow(foreground, MONITOR_DEFAULTTONULL) {
            return false;
        }
        let mut info = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if !GetMonitorInfoW(monitor, &mut info).as_bool() {
            return false;
        }
        let mut frame = RECT::default();
        if DwmGetWindowAttribute(
            foreground,
            DWMWA_EXTENDED_FRAME_BOUNDS,
            (&mut frame as *mut RECT).cast(),
            std::mem::size_of::<RECT>() as u32,
        )
        .is_err()
            && GetWindowRect(foreground, &mut frame).is_err()
        {
            return false;
        }
        covers_monitor(frame, info.rcMonitor)
    }
}

fn covers_monitor(frame: RECT, monitor: RECT) -> bool {
    frame.left <= monitor.left
        && frame.top <= monitor.top
        && frame.right >= monitor.right
        && frame.bottom >= monitor.bottom
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fullscreen_uses_physical_monitor_bounds_including_negative_origins() {
        let monitor = RECT {
            left: -1920,
            top: 0,
            right: 0,
            bottom: 1080,
        };
        assert!(covers_monitor(monitor, monitor));
        assert!(!covers_monitor(
            RECT {
                bottom: 1032,
                ..monitor
            },
            monitor
        ));
        assert!(!covers_monitor(RECT { left: 0, ..monitor }, monitor));
    }
}
