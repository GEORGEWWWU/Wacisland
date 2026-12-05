use std::os::windows::ffi::OsStrExt;
use std::sync::atomic::{AtomicIsize, Ordering};

use windows::core::{s, Result, PCWSTR};
use windows::Win32::Foundation::{
    BOOL, ERROR_FILENAME_EXCED_RANGE, ERROR_FILE_NOT_FOUND, E_NOTIMPL, HINSTANCE, HWND, LPARAM,
    RECT, WPARAM,
};
use windows::Win32::Graphics::Dwm::{
    DwmGetWindowAttribute, DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS,
};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MonitorFromWindow, MONITORINFO, MONITOR_DEFAULTTONULL,
};
use windows::Win32::System::LibraryLoader::{GetModuleHandleA, GetProcAddress};
use windows::Win32::System::Registry::{
    RegCloseKey, RegCreateKeyExW, RegDeleteValueW, RegGetValueW, RegSetValueExW, HKEY,
    HKEY_CURRENT_USER, KEY_SET_VALUE, REG_OPTION_NON_VOLATILE, REG_SZ, RRF_RT_REG_SZ,
};
use windows::Win32::UI::Accessibility::{SetWinEventHook, UnhookWinEvent, HWINEVENTHOOK};
use windows::Win32::UI::Shell::{
    SHQueryUserNotificationState, QUNS_PRESENTATION_MODE, QUNS_RUNNING_D3D_FULL_SCREEN,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, GetClassNameW, GetDesktopWindow, GetForegroundWindow, GetShellWindow,
    GetWindow, GetWindowLongW, GetWindowRect, GetWindowThreadProcessId, IsIconic, IsWindow,
    PostMessageW, SetWindowDisplayAffinity, SetWindowPos, EVENT_SYSTEM_DESKTOPSWITCH,
    EVENT_SYSTEM_FOREGROUND, EVENT_SYSTEM_MINIMIZEEND, GWL_EXSTYLE, GW_HWNDPREV, HWND_NOTOPMOST,
    HWND_TOPMOST, SWP_NOACTIVATE, SWP_NOCOPYBITS, SWP_NOMOVE, SWP_NOOWNERZORDER, SWP_NOREDRAW,
    SWP_NOSENDCHANGING, SWP_NOSIZE, WDA_EXCLUDEFROMCAPTURE, WDA_NONE, WINDOW_EX_STYLE,
    WINDOW_STYLE, WINEVENT_OUTOFCONTEXT, WINEVENT_SKIPOWNPROCESS, WS_EX_TOPMOST,
};

pub const WM_APP_ZORDER_SYNC: u32 = 0x8000 + 206;

/// Windows internal Z-order band IDs (`user32!CreateWindowInBand` / `GetWindowBand`).
pub const ZBID_DESKTOP: u32 = 1;
pub const ZBID_UIACCESS: u32 = 2;

static ZORDER_NOTIFY_HWND: AtomicIsize = AtomicIsize::new(0);

const RUN_KEY: PCWSTR = windows::core::w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run");
const RUN_NAME: PCWSTR = windows::core::w!("Wacisland");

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
        let island_monitor = MonitorFromWindow(island, MONITOR_DEFAULTTONULL);
        let foreground = GetForegroundWindow();
        let fg_monitor = if !foreground.is_invalid() {
            MonitorFromWindow(foreground, MONITOR_DEFAULTTONULL)
        } else {
            windows::Win32::Graphics::Gdi::HMONITOR::default()
        };

        if SHQueryUserNotificationState().is_ok_and(|state| {
            state == QUNS_RUNNING_D3D_FULL_SCREEN || state == QUNS_PRESENTATION_MODE
        }) {
            // SHQueryUserNotificationState is system-wide; scope it to the island's monitor so
            // a fullscreen game on the primary display does not hide an island placed on a secondary.
            if !island_monitor.is_invalid() && !fg_monitor.is_invalid() {
                return island_monitor == fg_monitor;
            }
            if !island_monitor.is_invalid() {
                let mut info = MONITORINFO {
                    cbSize: std::mem::size_of::<MONITORINFO>() as u32,
                    ..Default::default()
                };
                if GetMonitorInfoW(island_monitor, &mut info).as_bool() {
                    return (info.dwFlags & 1) != 0;
                }
            }
            return true;
        }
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
        // Desktop host windows (`Progman` / `WorkerW`) cover the entire monitor when focused
        // (e.g. clicking the desktop or pressing Win+D) and must NEVER be treated as fullscreen apps.
        let fg_class = window_class_name(foreground);
        if is_desktop_host_class(&fg_class) {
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
        if island_monitor.is_invalid() || island_monitor != fg_monitor {
            return false;
        }
        let mut info = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if !GetMonitorInfoW(island_monitor, &mut info).as_bool() {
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

/// Attempts to create the island window in Windows's `ZBID_UIACCESS` band when the process
/// holds a UIAccess token (signed install in a protected directory), and transparently falls
/// back to standard `CreateWindowExW` (`ZBID_DESKTOP`) for portable unsigned builds.
#[allow(clippy::too_many_arguments)]
pub unsafe fn create_island_window_with_band(
    ex_style: WINDOW_EX_STYLE,
    class_name: PCWSTR,
    window_name: PCWSTR,
    style: WINDOW_STYLE,
    x: i32,
    y: i32,
    width: i32,
    height: i32,
    hinstance: HINSTANCE,
) -> Result<(HWND, u32)> {
    type CreateWindowInBandFn = unsafe extern "system" fn(
        u32,
        PCWSTR,
        PCWSTR,
        u32,
        i32,
        i32,
        i32,
        i32,
        HWND,
        windows::Win32::UI::WindowsAndMessaging::HMENU,
        HINSTANCE,
        *const core::ffi::c_void,
        u32,
    ) -> HWND;

    if let Ok(user32) = GetModuleHandleA(s!("user32.dll")) {
        if let Some(proc_fn) = GetProcAddress(user32, s!("CreateWindowInBand")) {
            let create_in_band: CreateWindowInBandFn = std::mem::transmute(proc_fn);
            let hwnd = create_in_band(
                ex_style.0,
                class_name,
                window_name,
                style.0,
                x,
                y,
                width,
                height,
                HWND::default(),
                windows::Win32::UI::WindowsAndMessaging::HMENU::default(),
                hinstance,
                core::ptr::null(),
                ZBID_UIACCESS,
            );
            if !hwnd.is_invalid() {
                let band = query_window_band(hwnd).unwrap_or(ZBID_UIACCESS);
                return Ok((hwnd, band));
            }
        }
    }

    let hwnd = CreateWindowExW(
        ex_style,
        class_name,
        window_name,
        style,
        x,
        y,
        width,
        height,
        None,
        None,
        hinstance,
        None,
    )?;
    let band = query_window_band(hwnd).unwrap_or(ZBID_DESKTOP);
    Ok((hwnd, band))
}

pub fn query_window_band(hwnd: HWND) -> Option<u32> {
    type GetWindowBandFn = unsafe extern "system" fn(HWND, *mut u32) -> BOOL;
    unsafe {
        let user32 = GetModuleHandleA(s!("user32.dll")).ok()?;
        let proc_fn = GetProcAddress(user32, s!("GetWindowBand"))?;
        let get_band: GetWindowBandFn = std::mem::transmute(proc_fn);
        let mut band = 0u32;
        if get_band(hwnd, &mut band).as_bool() {
            Some(band)
        } else {
            None
        }
    }
}

pub fn window_band_name(band: u32) -> &'static str {
    match band {
        ZBID_DESKTOP => "ZBID_DESKTOP",
        ZBID_UIACCESS => "ZBID_UIACCESS",
        _ => "ZBID_OTHER",
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TopmostCheckResult {
    AlreadyTopmost,
    YieldedFullscreen,
    YieldedShellFlyout,
    Restored,
    ResetStuckBit,
}

/// Event-driven, non-intrusive topmost verifier.
///
/// - Never calls `SetWindowPos` when a fullscreen app, exclusive D3D game, NVIDIA overlay,
///   or fullscreen screenshot/capture tool is active on the island's monitor.
/// - Never calls `SetWindowPos` when the island already holds `WS_EX_TOPMOST` and sits
///   above the current foreground window (zero redundant DWM composition churn).
/// - Repairs Z-order cleanly with `SWP_NOACTIVATE | SWP_NOCOPYBITS | SWP_NOSENDCHANGING`
///   when Windows strips `WS_EX_TOPMOST` or demotes the island behind a normal window / desktop.
pub fn ensure_window_topmost_if_needed(
    island: HWND,
    own_overlay: Option<HWND>,
) -> TopmostCheckResult {
    unsafe {
        if island.is_invalid() || !IsWindow(island).as_bool() {
            return TopmostCheckResult::AlreadyTopmost;
        }
        if fullscreen_on_island_monitor(island) {
            return TopmostCheckResult::YieldedFullscreen;
        }

        let ex_style = GetWindowLongW(island, GWL_EXSTYLE) as u32;
        let has_topmost = (ex_style & WS_EX_TOPMOST.0) != 0;

        let fg = GetForegroundWindow();
        let fg_valid = !fg.is_invalid() && fg != island && own_overlay != Some(fg);
        let fg_class = if fg_valid {
            window_class_name(fg)
        } else {
            String::new()
        };

        if fg_valid && is_shell_flyout_class(&fg_class) && has_topmost {
            return TopmostCheckResult::YieldedShellFlyout;
        }

        let covered_by_fg = fg_valid && !is_shell_flyout_class(&fg_class) && is_window_above(fg, island);
        if has_topmost && !covered_by_fg {
            return TopmostCheckResult::AlreadyTopmost;
        }

        let gentle_flags = SWP_NOMOVE
            | SWP_NOSIZE
            | SWP_NOACTIVATE
            | SWP_NOSENDCHANGING
            | SWP_NOOWNERZORDER
            | SWP_NOCOPYBITS;
        let _ = SetWindowPos(island, HWND_TOPMOST, 0, 0, 0, 0, gentle_flags);

        // Rare Win10/11 quirk (especially after Win+D / Show Desktop): Windows keeps the
        // WS_EX_TOPMOST bit set internally and treats SetWindowPos(HWND_TOPMOST) as a no-op
        // even though a normal non-topmost window or WorkerW is still sitting above us.
        if covered_by_fg {
            let fg_is_topmost = ((GetWindowLongW(fg, GWL_EXSTYLE) as u32) & WS_EX_TOPMOST.0) != 0;
            if (!fg_is_topmost || is_desktop_host_class(&fg_class)) && is_window_above(fg, island) {
                let _ = SetWindowPos(
                    island,
                    HWND_NOTOPMOST,
                    0,
                    0,
                    0,
                    0,
                    gentle_flags | SWP_NOREDRAW,
                );
                let _ = SetWindowPos(island, HWND_TOPMOST, 0, 0, 0, 0, gentle_flags);
                return TopmostCheckResult::ResetStuckBit;
            }
        }

        TopmostCheckResult::Restored
    }
}

/// Zero-polling, out-of-context WinEvent observer for discrete OS Z-order transitions
/// (`EVENT_SYSTEM_FOREGROUND`, `EVENT_SYSTEM_MINIMIZEEND`, `EVENT_SYSTEM_DESKTOPSWITCH`).
pub struct TopmostEventGuard {
    hooks: [HWINEVENTHOOK; 3],
}

impl TopmostEventGuard {
    pub fn install(island: HWND) -> Self {
        ZORDER_NOTIFY_HWND.store(island.0 as isize, Ordering::Release);
        let events = [
            EVENT_SYSTEM_FOREGROUND,
            EVENT_SYSTEM_MINIMIZEEND,
            EVENT_SYSTEM_DESKTOPSWITCH,
        ];
        let mut hooks = [HWINEVENTHOOK::default(); 3];
        unsafe {
            for (slot, ev) in hooks.iter_mut().zip(events) {
                *slot = SetWinEventHook(
                    ev,
                    ev,
                    None,
                    Some(topmost_win_event_proc),
                    0,
                    0,
                    WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS,
                );
            }
        }
        Self { hooks }
    }

    pub fn update_target(&self, island: HWND) {
        ZORDER_NOTIFY_HWND.store(island.0 as isize, Ordering::Release);
    }
}

impl Drop for TopmostEventGuard {
    fn drop(&mut self) {
        ZORDER_NOTIFY_HWND.store(0, Ordering::Release);
        unsafe {
            for hook in self.hooks {
                if !hook.is_invalid() {
                    let _ = UnhookWinEvent(hook);
                }
            }
        }
    }
}

unsafe extern "system" fn topmost_win_event_proc(
    _hook: HWINEVENTHOOK,
    event: u32,
    hwnd: HWND,
    _id_object: i32,
    _id_child: i32,
    _event_thread: u32,
    _event_time: u32,
) {
    let target = HWND(ZORDER_NOTIFY_HWND.load(Ordering::Acquire) as *mut core::ffi::c_void);
    if !target.is_invalid() && target != hwnd {
        let _ = PostMessageW(
            target,
            WM_APP_ZORDER_SYNC,
            WPARAM(event as usize),
            LPARAM(hwnd.0 as isize),
        );
    }
}

fn is_window_above(candidate: HWND, reference: HWND) -> bool {
    if candidate.is_invalid() || reference.is_invalid() || candidate == reference {
        return false;
    }
    unsafe {
        let mut cur = reference;
        for _ in 0..256 {
            let Ok(prev) = GetWindow(cur, GW_HWNDPREV) else {
                break;
            };
            if prev.is_invalid() || prev == cur {
                break;
            }
            if prev == candidate {
                return true;
            }
            cur = prev;
        }
    }
    false
}

fn window_class_name(hwnd: HWND) -> String {
    let mut buf = [0u16; 96];
    let len = unsafe { GetClassNameW(hwnd, &mut buf) };
    if len <= 0 {
        return String::new();
    }
    String::from_utf16_lossy(&buf[..len as usize])
}

fn is_desktop_host_class(class_name: &str) -> bool {
    class_name.eq_ignore_ascii_case("Progman") || class_name.eq_ignore_ascii_case("WorkerW")
}

fn is_shell_flyout_class(class_name: &str) -> bool {
    matches!(
        class_name,
        "Shell_TrayWnd"
            | "Shell_SecondaryTrayWnd"
            | "Windows.UI.Core.CoreWindow"
            | "XamlExplorerHostIslandWindow"
            | "MultitaskingViewFrame"
            | "TaskListThumbnailWnd"
            | "NotifyIconOverflowWindow"
            | "TopLevelWindowForOverflowXamlIsland"
    )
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

    #[test]
    fn desktop_host_and_shell_flyout_classification_matches_win10_win11() {
        assert!(is_desktop_host_class("Progman"));
        assert!(is_desktop_host_class("WorkerW"));
        assert!(!is_desktop_host_class("Chrome_WidgetWin_1"));

        assert!(is_shell_flyout_class("Shell_TrayWnd"));
        assert!(is_shell_flyout_class("Windows.UI.Core.CoreWindow"));
        assert!(is_shell_flyout_class("XamlExplorerHostIslandWindow"));
        assert!(!is_shell_flyout_class("Progman"));
        assert!(!is_shell_flyout_class("WorkerW"));
        assert!(!is_shell_flyout_class("CabinetWClass"));

        assert_eq!(window_band_name(ZBID_DESKTOP), "ZBID_DESKTOP");
        assert_eq!(window_band_name(ZBID_UIACCESS), "ZBID_UIACCESS");
    }
}
