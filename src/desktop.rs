use std::os::windows::ffi::OsStrExt;
use std::sync::atomic::{AtomicIsize, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

use windows::core::{s, Result, PCWSTR};
use windows::Win32::Foundation::{
    BOOL, ERROR_FILENAME_EXCED_RANGE, ERROR_FILE_NOT_FOUND, E_NOTIMPL, HINSTANCE, HWND, LPARAM,
    RECT, WPARAM,
};
use windows::Win32::Foundation::CloseHandle;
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
use windows::Win32::System::Threading::{OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION};
use windows::Win32::UI::Accessibility::{SetWinEventHook, UnhookWinEvent, HWINEVENTHOOK};
use windows::Win32::UI::Shell::{
    SHQueryUserNotificationState, QUNS_PRESENTATION_MODE, QUNS_RUNNING_D3D_FULL_SCREEN,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, GetClassNameW, GetDesktopWindow, GetForegroundWindow, GetShellWindow,
    GetWindow, GetWindowLongW, GetWindowRect, GetWindowThreadProcessId, IsIconic, IsWindow,
    IsWindowVisible, PostMessageW, SetWindowDisplayAffinity, SetWindowPos,
    EVENT_SYSTEM_DESKTOPSWITCH, EVENT_SYSTEM_FOREGROUND, EVENT_SYSTEM_MINIMIZEEND,
    EVENT_SYSTEM_SWITCHEND, GWL_EXSTYLE, GW_HWNDPREV, HWND_NOTOPMOST, HWND_TOPMOST,
    SWP_NOACTIVATE, SWP_NOCOPYBITS, SWP_NOMOVE, SWP_NOOWNERZORDER, SWP_NOREDRAW,
    SWP_NOSENDCHANGING, SWP_NOSIZE, WDA_EXCLUDEFROMCAPTURE, WDA_NONE, WINDOW_EX_STYLE,
    WINDOW_STYLE, WINEVENT_OUTOFCONTEXT, WINEVENT_SKIPOWNPROCESS, WS_EX_TOPMOST, WS_EX_TRANSPARENT,
};
use windows::Win32::UI::WindowsAndMessaging::{EnumWindows, GetClipCursor, GetWindowTextW, IsZoomed, GWL_STYLE, GW_OWNER, WS_CAPTION, WS_EX_TOOLWINDOW, WS_THICKFRAME};

pub const WM_APP_ZORDER_SYNC: u32 = 0x8000 + 206;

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
        let Some(_pid) = valid_foreground_pid(foreground) else {
            return false;
        };
        let fg_class = ClassNameBuf::from_hwnd(foreground);
        if is_desktop_host_class_buf(&fg_class) {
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
        monitor_rect_if_covered(foreground, island_monitor).is_some()
    }
}

unsafe fn valid_foreground_pid(fg: HWND) -> Option<u32> {
    if fg.is_invalid() || fg == GetDesktopWindow() || fg == GetShellWindow() || IsIconic(fg).as_bool() {
        return None;
    }
    let mut pid = 0u32;
    GetWindowThreadProcessId(fg, Some(&mut pid));
    (pid != 0 && pid != std::process::id()).then_some(pid)
}

unsafe fn monitor_rect_if_covered(
    hwnd: HWND,
    monitor: windows::Win32::Graphics::Gdi::HMONITOR,
) -> Option<RECT> {
    let mut info = MONITORINFO {
        cbSize: std::mem::size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    if !GetMonitorInfoW(monitor, &mut info).as_bool() {
        return None;
    }
    let mut frame = RECT::default();
    if DwmGetWindowAttribute(
        hwnd,
        DWMWA_EXTENDED_FRAME_BOUNDS,
        (&mut frame as *mut RECT).cast(),
        std::mem::size_of::<RECT>() as u32,
    )
    .is_err()
        && GetWindowRect(hwnd, &mut frame).is_err()
    {
        return None;
    }
    covers_monitor(frame, info.rcMonitor).then_some(info.rcMonitor)
}

#[derive(Default)]
pub struct GameModeDetector { cached_hwnd: isize, cached_pid: u32, cached_exe: String, cached_non_game: bool, last_reason: &'static str }

impl GameModeDetector {
    pub fn clear_cache(&mut self) { self.cached_hwnd = 0; self.cached_pid = 0; self.cached_exe.clear(); self.cached_non_game = false; self.last_reason = ""; }
    pub fn last_match(&self) -> (&str, &'static str) { (&self.cached_exe, self.last_reason) }

    /// 两层前景游戏检测：先校验同屏幕后再匹配自定义名单，避免副屏窗口化游戏误触发主屏穿透；
    /// 未命中名单时再检测独占 D3D 或非最大化无边框全屏（排除常见非游戏软件）。
    pub fn is_game_active(&mut self, island: HWND, custom_processes: &str) -> bool {
        self.last_reason = "";
        unsafe {
            let fg = GetForegroundWindow();
            let Some(pid) = valid_foreground_pid(fg) else { return false; };
            if is_shell_or_cloaked_window(fg) { return false; }
            let (island_mon, fg_mon) = (MonitorFromWindow(island, MONITOR_DEFAULTTONULL), MonitorFromWindow(fg, MONITOR_DEFAULTTONULL));
            if island_mon.is_invalid() || island_mon != fg_mon { return false; }
            // cached_exe 为空时不锁死缓存，允许下次轮询重试进程名查询
            if self.cached_hwnd != fg.0 as isize || self.cached_pid != pid || self.cached_exe.is_empty() {
                self.cached_hwnd = fg.0 as isize; self.cached_pid = pid; self.cached_exe.clear();
                query_process_exe_basename(pid, &mut self.cached_exe, true);
                self.cached_non_game = is_non_game_fullscreen_exe(&self.cached_exe);
            }
            let exe = self.cached_exe.as_str();
            if !exe.is_empty() && crate::config::matches_game_process_list(custom_processes, exe) { self.last_reason = "custom_list"; return true; }
            if is_maximized_framed_style(IsZoomed(fg).as_bool(), GetWindowLongW(fg, GWL_STYLE) as u32) { return false; }
            let non_game = self.cached_non_game;
            if !non_game && SHQueryUserNotificationState().is_ok_and(|s| s == QUNS_RUNNING_D3D_FULL_SCREEN) {
                self.last_reason = "d3d_fullscreen";
                return true;
            }
            let Some(mon_rect) = monitor_rect_if_covered(fg, island_mon) else { return false; };
            if non_game {
                let mut clip = RECT::default();
                if GetClipCursor(&mut clip).is_ok() && is_cursor_strictly_confined(clip, mon_rect) { self.last_reason = "cursor_confined"; return true; }
                return false;
            }
            self.last_reason = "borderless_fullscreen";
            true
        }
    }
}

unsafe fn is_shell_or_cloaked_window(hwnd: HWND) -> bool {
    let cls = ClassNameBuf::from_hwnd(hwnd);
    let mut cloaked = 0u32;
    is_desktop_host_class_buf(&cls) || is_taskbar_class_buf(&cls) || is_shell_flyout_class_buf(&cls)
        || (DwmGetWindowAttribute(hwnd, DWMWA_CLOAKED, (&mut cloaked as *mut u32).cast(), 4).is_ok() && cloaked != 0)
}

#[repr(C)]
struct NtUnicodeString {
    length: u16,
    maximum_length: u16,
    buffer: *mut u16,
}

#[repr(C)]
struct SystemProcessIdInformation {
    process_id: *mut core::ffi::c_void,
    image_name: NtUnicodeString,
}

type NtQuerySystemInformationFn = unsafe extern "system" fn(
    u32,
    *mut core::ffi::c_void,
    u32,
    *mut u32,
) -> i32;

/// 透過 ntdll `NtQuerySystemInformation(SystemProcessIdInformation = 88)` 免開啟進程句柄取得映像路徑，
/// 相容內核反作弊（EAC / Vanguard / BattlEye 等 PPL）保護的遊戲進程。
unsafe fn query_process_image_via_ntdll(pid: u32, buf: &mut [u16]) -> usize {
    const SYSTEM_PROCESS_ID_INFORMATION: u32 = 88;
    static NT_QUERY_FN: OnceLock<Option<NtQuerySystemInformationFn>> = OnceLock::new();
    let Some(nt_query) = *NT_QUERY_FN.get_or_init(|| {
        GetModuleHandleA(s!("ntdll.dll"))
            .ok()
            .and_then(|m| GetProcAddress(m, s!("NtQuerySystemInformation")))
            .map(|f| std::mem::transmute::<_, NtQuerySystemInformationFn>(f))
    }) else {
        return 0;
    };
    let mut info = SystemProcessIdInformation {
        process_id: pid as usize as *mut core::ffi::c_void,
        image_name: NtUnicodeString {
            length: 0,
            maximum_length: (buf.len() * 2).min(u16::MAX as usize) as u16,
            buffer: buf.as_mut_ptr(),
        },
    };
    let mut ret_len = 0u32;
    let status = nt_query(
        SYSTEM_PROCESS_ID_INFORMATION,
        (&mut info as *mut SystemProcessIdInformation).cast(),
        std::mem::size_of::<SystemProcessIdInformation>() as u32,
        &mut ret_len,
    );
    if status >= 0 && info.image_name.length > 0 {
        ((info.image_name.length as usize) / 2).min(buf.len())
    } else {
        0
    }
}

fn push_basename_from_utf16(slice: &[u16], out: &mut String, lowercase: bool) {
    if slice.is_empty() { return; }
    let start = slice.iter().rposition(|&c| c == b'\\' as u16 || c == b'/' as u16).map_or(0, |i| i + 1);
    for c in std::char::decode_utf16(slice[start..].iter().copied()).flatten() {
        out.push(if lowercase { c.to_ascii_lowercase() } else { c });
    }
}

fn query_process_exe_basename(pid: u32, out: &mut String, lowercase: bool) {
    unsafe {
        let mut buf = [0u16; 1024];
        let mut len = 0usize;
        if let Ok(h) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) {
            let mut qlen = buf.len() as u32;
            let ok = QueryFullProcessImageNameW(h, PROCESS_NAME_WIN32, windows::core::PWSTR(buf.as_mut_ptr()), &mut qlen).is_ok();
            let _ = CloseHandle(h);
            if ok && qlen > 0 {
                len = (qlen as usize).min(buf.len());
            }
        }
        if len == 0 {
            len = query_process_image_via_ntdll(pid, &mut buf);
        }
        if len > 0 {
            push_basename_from_utf16(&buf[..len], out, lowercase);
        }
    }
}

fn sort_and_truncate_window_processes(items: &mut Vec<(String, String)>, custom_processes: &str) {
    items.sort_by_cached_key(|(exe, _)| {
        let in_list = crate::config::matches_game_process_list(custom_processes, exe);
        let lower = exe.to_ascii_lowercase();
        let non_game = is_non_game_fullscreen_exe(&lower);
        (!in_list, non_game, lower)
    });
    // 上限 12 条，避免下拉菜单高度超出下方可用区域而翻转遮挡顶部标题与按钮
    items.truncate(12);
}

pub fn enumerate_running_window_processes(custom_processes: &str) -> Vec<(String, String)> {
    const IGNORED: &[&str] = &["explorer.exe", "applicationframehost.exe", "shellexperiencehost.exe", "startmenuexperiencehost.exe", "searchhost.exe", "textinputhost.exe", "lockapp.exe", "systemsettings.exe"];
    unsafe extern "system" fn enum_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
        if !IsWindowVisible(hwnd).as_bool()
            || (GetWindowLongW(hwnd, GWL_EXSTYLE) as u32 & WS_EX_TOOLWINDOW.0) != 0
            || GetWindow(hwnd, GW_OWNER).is_ok_and(|owner| !owner.is_invalid())
            || is_shell_or_cloaked_window(hwnd)
        {
            return BOOL(1);
        }
        let (mut pid, mut tbuf) = (0u32, [0u16; 96]);
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        let tlen = GetWindowTextW(hwnd, &mut tbuf);
        if pid == 0 || pid == std::process::id() || tlen <= 0 { return BOOL(1); }
        let (title_raw, mut exe) = (String::from_utf16_lossy(&tbuf[..tlen as usize]), String::new());
        let title = title_raw.trim();
        query_process_exe_basename(pid, &mut exe, false);
        if title.is_empty() || exe.is_empty() || IGNORED.iter().any(|s| s.eq_ignore_ascii_case(&exe)) { return BOOL(1); }
        let out = &mut *(lparam.0 as *mut Vec<(String, String)>);
        if !out.iter().any(|(e, _)| e.eq_ignore_ascii_case(&exe)) {
            let short = if title.chars().count() > 16 { format!("{}…", title.chars().take(15).collect::<String>()) } else { title.into() };
            out.push((exe.clone(), format!("{short} ({exe})")));
        }
        BOOL(1)
    }
    let mut items: Vec<(String, String)> = Vec::new();
    unsafe { let _ = EnumWindows(Some(enum_proc), LPARAM((&mut items as *mut Vec<(String, String)>) as isize)); }
    sort_and_truncate_window_processes(&mut items, custom_processes);
    items
}

fn is_maximized_framed_style(zoomed: bool, style: u32) -> bool { zoomed && ((style & WS_CAPTION.0) == WS_CAPTION.0 || (style & WS_THICKFRAME.0) != 0) }

fn is_non_game_fullscreen_exe(exe_lower: &str) -> bool {
    // 常見非遊戲全螢幕程式（保留 Parsec / Moonlight 等串流遊戲工具不排除）
    const EXES: &[&str] = &[
        "chrome.exe", "msedge.exe", "firefox.exe", "brave.exe", "opera.exe", "vivaldi.exe", "arc.exe", "360chrome.exe", "360chromex.exe", "360se.exe", "qqbrowser.exe",
        "discord.exe", "discordptb.exe", "discordcanary.exe", "qq.exe", "weixin.exe", "wechat.exe", "telegram.exe", "line.exe", "slack.exe", "teams.exe", "ms-teams.exe", "zoom.exe", "feishu.exe", "lark.exe", "dingtalk.exe", "kook.exe", "oopz.exe", "ts3client_win64.exe", "teamspeak-client.exe",
        "potplayermini64.exe", "potplayermini.exe", "vlc.exe", "mpv.exe", "mpc-hc64.exe", "mpc-be64.exe", "video.ui.exe", "microsoft.media.player.exe", "bilibili.exe", "iqiyi.exe", "qqlive.exe", "youkumedia.exe", "kodi.exe", "plex.exe", "obs64.exe",
        "spotify.exe", "cloudmusic.exe", "qqmusic.exe", "kugou.exe", "lx-music-desktop.exe", "applemusic.exe",
        "code.exe", "cursor.exe", "antigravity.exe", "windsurf.exe", "devenv.exe", "idea64.exe", "pycharm64.exe", "webstorm64.exe", "clion64.exe", "rustrover64.exe", "goland64.exe", "rider64.exe", "windowsterminal.exe", "wezterm-gui.exe", "alacritty.exe", "obsidian.exe", "notion.exe",
        "steam.exe", "steamwebhelper.exe", "epicgameslauncher.exe", "battle.net.exe", "riotclientux.exe", "riotclientservices.exe", "eadesktop.exe", "upc.exe", "hoyoplay.exe",
        "powerpnt.exe", "winword.exe", "excel.exe", "wps.exe", "wpp.exe", "mstsc.exe", "anydesk.exe", "teamviewer.exe", "todesk.exe", "sunloginclient.exe", "explorer.exe", "photos.exe", "applicationframehost.exe",
    ];
    EXES.contains(&exe_lower)
}

fn is_cursor_strictly_confined(clip: RECT, mon: RECT) -> bool {
    let (cw, ch, mw, mh) = (clip.right - clip.left, clip.bottom - clip.top, mon.right - mon.left, mon.bottom - mon.top);
    cw > 0 && ch > 0 && clip.left >= mon.left && clip.top >= mon.top && clip.right <= mon.right && clip.bottom <= mon.bottom && (cw < mw || ch < mh)
}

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

#[derive(Default)]
struct OverlayRaiseBackoff { last_hwnd: isize, window_start_ms: u64, attempts: u32, until_ms: u64, shift: u8 }

impl OverlayRaiseBackoff {
    fn should_skip(&self, hwnd: isize, now_ms: u64) -> bool { hwnd != 0 && self.last_hwnd == hwnd && now_ms < self.until_ms }
    fn record(&mut self, hwnd: isize, now_ms: u64, still_covered: bool) {
        if hwnd == 0 { return; }
        if self.last_hwnd != hwnd || now_ms.saturating_sub(self.until_ms.max(self.window_start_ms)) > 15_000 { self.shift = 0; }
        if still_covered {
            let wait = (10_000u64 << self.shift.min(3)).min(60_000);
            *self = Self { last_hwnd: hwnd, until_ms: now_ms.saturating_add(wait), shift: (self.shift + 1).min(4), ..Default::default() };
            return;
        }
        if self.last_hwnd != hwnd || now_ms.saturating_sub(self.window_start_ms) > 3_000 {
            self.last_hwnd = hwnd; self.window_start_ms = now_ms; self.attempts = 1; self.until_ms = 0;
        } else if { self.attempts += 1; self.attempts >= 4 } {
            let wait = (5_000u64 << self.shift.min(4)).min(60_000);
            self.attempts = 0; self.until_ms = now_ms.saturating_add(wait); self.shift = (self.shift + 1).min(4);
        }
    }
}

static OVERLAY_BACKOFF: Mutex<OverlayRaiseBackoff> = Mutex::new(OverlayRaiseBackoff { last_hwnd: 0, window_start_ms: 0, attempts: 0, until_ms: 0, shift: 0 });
fn monotonic_now_ms() -> u64 { static START: OnceLock<Instant> = OnceLock::new(); START.get_or_init(Instant::now).elapsed().as_millis() as u64 + 1 }

pub fn ensure_window_topmost_if_needed(
    island: HWND,
    own_overlay: Option<HWND>,
) -> TopmostCheckResult {
    unsafe {
        if island.is_invalid() || !IsWindow(island).as_bool() {
            return TopmostCheckResult::AlreadyTopmost;
        }
        let is_fullscreen = fullscreen_on_island_monitor(island);
        if is_fullscreen && SHQueryUserNotificationState().is_ok_and(|s| s == QUNS_RUNNING_D3D_FULL_SCREEN || s == QUNS_PRESENTATION_MODE) { return TopmostCheckResult::YieldedFullscreen; }

        let ex_style = GetWindowLongW(island, GWL_EXSTYLE) as u32;
        let has_topmost = (ex_style & WS_EX_TOPMOST.0) != 0;

        let fg = GetForegroundWindow();
        let fg_valid = !fg.is_invalid() && fg != island && own_overlay != Some(fg);
        let fg_class = if fg_valid {
            ClassNameBuf::from_hwnd(fg)
        } else {
            ClassNameBuf::empty()
        };

        if fg_valid && is_shell_flyout_class_buf(&fg_class) && has_topmost {
            return TopmostCheckResult::YieldedShellFlyout;
        }

        let island_monitor = MonitorFromWindow(island, MONITOR_DEFAULTTONULL);
        let fg_to_check = if fg_valid && !is_shell_flyout_class_buf(&fg_class) {
            Some(fg)
        } else {
            None
        };
        let (covered_by_fg, mut covered_by_taskbar, mut covered_by_overlay) =
            scan_covering_windows(island, island_monitor, fg_to_check, own_overlay);

        // 无边框全屏下：前景已压过或无有效 NV 性能监测遮挡（含被 band/退避过滤）则继续退让。
        if is_fullscreen && covered_by_fg { return TopmostCheckResult::YieldedFullscreen; }
        if is_fullscreen { covered_by_taskbar = None; }
        if covered_by_taskbar.is_some() || covered_by_overlay.is_some() {
            let island_band = query_window_band(island).unwrap_or(ZBID_DESKTOP);
            let higher = |h| query_window_band(h).unwrap_or(ZBID_DESKTOP) > island_band;
            if covered_by_taskbar.is_some_and(higher) { covered_by_taskbar = None; }
            if covered_by_overlay.is_some_and(higher) { covered_by_overlay = None; }
        }
        let now_ms = if covered_by_overlay.is_some() { monotonic_now_ms() } else { 0 };
        if covered_by_overlay.is_some_and(|ov| OVERLAY_BACKOFF.lock().is_ok_and(|b| b.should_skip(ov.0 as isize, now_ms))) { covered_by_overlay = None; }
        if is_fullscreen && covered_by_overlay.is_none() { return TopmostCheckResult::YieldedFullscreen; }
        if has_topmost && !covered_by_fg && covered_by_taskbar.is_none() && covered_by_overlay.is_none() { return TopmostCheckResult::AlreadyTopmost; }

        let gentle_flags = SWP_NOMOVE
            | SWP_NOSIZE
            | SWP_NOACTIVATE
            | SWP_NOSENDCHANGING
            | SWP_NOOWNERZORDER
            | SWP_NOCOPYBITS;
        let _ = SetWindowPos(island, HWND_TOPMOST, 0, 0, 0, 0, gentle_flags);

        let need_fg_reset = covered_by_fg && {
            let fg_is_topmost = ((GetWindowLongW(fg, GWL_EXSTYLE) as u32) & WS_EX_TOPMOST.0) != 0;
            (!fg_is_topmost || is_desktop_host_class_buf(&fg_class)) && is_window_above(fg, island)
        };
        let need_taskbar_reset =
            covered_by_taskbar.is_some_and(|tb| is_window_above(tb, island));
        let need_overlay_reset = covered_by_overlay.is_some_and(|ov| is_window_above(ov, island));
        let did_reset = need_fg_reset || need_taskbar_reset || need_overlay_reset;
        if did_reset {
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
        }
        if let Some(ov) = covered_by_overlay {
            let still = if did_reset { is_window_above(ov, island) } else { need_overlay_reset };
            if let Ok(mut b) = OVERLAY_BACKOFF.lock() { b.record(ov.0 as isize, now_ms, still); }
        }
        if did_reset { TopmostCheckResult::ResetStuckBit } else { TopmostCheckResult::Restored }
    }
}

pub struct TopmostEventGuard {
    hooks: [HWINEVENTHOOK; 4],
}

impl TopmostEventGuard {
    pub fn install(island: HWND) -> Self {
        ZORDER_NOTIFY_HWND.store(island.0 as isize, Ordering::Release);
        let events = [
            EVENT_SYSTEM_FOREGROUND,
            EVENT_SYSTEM_MINIMIZEEND,
            EVENT_SYSTEM_DESKTOPSWITCH,
            EVENT_SYSTEM_SWITCHEND,
        ];
        let mut hooks = [HWINEVENTHOOK::default(); 4];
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

fn scan_covering_windows(
    island: HWND,
    island_monitor: windows::Win32::Graphics::Gdi::HMONITOR,
    fg: Option<HWND>,
    own_overlay: Option<HWND>,
) -> (bool, Option<HWND>, Option<HWND>) {
    let mut covered_by_fg = false;
    let mut covered_by_taskbar: Option<HWND> = None;
    let mut covered_by_overlay: Option<HWND> = None;
    unsafe {
        let mut cur = island;
        for _ in 0..256 {
            let Ok(prev) = GetWindow(cur, GW_HWNDPREV) else {
                break;
            };
            if prev.is_invalid() || prev == cur {
                break;
            }
            if fg == Some(prev) {
                covered_by_fg = true;
            }
            if (covered_by_taskbar.is_none() || covered_by_overlay.is_none())
                && own_overlay != Some(prev)
                && IsWindowVisible(prev).as_bool()
            {
                let cls = ClassNameBuf::from_hwnd(prev);
                let same_mon = || island_monitor.is_invalid() || MonitorFromWindow(prev, MONITOR_DEFAULTTONULL) == island_monitor;
                if covered_by_taskbar.is_none() && is_taskbar_class_buf(&cls) && same_mon() { covered_by_taskbar = Some(prev); }
                else if covered_by_overlay.is_none() && cls.eq_ascii("CEF-OSC-WIDGET") && is_nv_perf_overlay_window(prev) && same_mon() { covered_by_overlay = Some(prev); }
            }
            if (fg.is_none() || covered_by_fg) && covered_by_taskbar.is_some() && covered_by_overlay.is_some() { break; }
            cur = prev;
        }
    }
    (covered_by_fg, covered_by_taskbar, covered_by_overlay)
}

/// 识别点击穿透的 NVIDIA 性能监测 HUD（排除 Alt+Z 交互设置菜单）。
unsafe fn is_nv_perf_overlay_window(hwnd: HWND) -> bool {
    let mut cloaked = 0u32;
    if (GetWindowLongW(hwnd, GWL_EXSTYLE) as u32 & WS_EX_TRANSPARENT.0) == 0
        || (DwmGetWindowAttribute(hwnd, DWMWA_CLOAKED, (&mut cloaked as *mut u32).cast(), 4).is_ok() && cloaked != 0)
    { return false; }
    let mut tbuf = [0u16; 64];
    let tlen = GetWindowTextW(hwnd, &mut tbuf);
    tlen > 0 && is_nv_perf_overlay_title_utf16(&tbuf[..(tlen as usize).min(tbuf.len())])
}

fn eq_ascii_ignore_case_utf16(slice: &[u16], expected: &str) -> bool {
    let bytes = expected.as_bytes();
    slice.len() == bytes.len() && slice.iter().zip(bytes).all(|(&u, &b)| u <= 0x7F && (u as u8).eq_ignore_ascii_case(&b))
}

fn is_nv_perf_overlay_title_utf16(title: &[u16]) -> bool {
    eq_ascii_ignore_case_utf16(title, "NVIDIA GeForce Overlay DT") || eq_ascii_ignore_case_utf16(title, "NVIDIA Overlay DT")
}

struct ClassNameBuf {
    buf: [u16; 96],
    len: usize,
}

impl ClassNameBuf {
    const fn empty() -> Self {
        Self {
            buf: [0u16; 96],
            len: 0,
        }
    }

    fn from_hwnd(hwnd: HWND) -> Self {
        let mut buf = [0u16; 96];
        let len = unsafe { GetClassNameW(hwnd, &mut buf) };
        Self {
            buf,
            len: if len > 0 { len as usize } else { 0 },
        }
    }

    fn eq_ascii(&self, expected: &str) -> bool {
        let bytes = expected.as_bytes();
        if self.len != bytes.len() {
            return false;
        }
        self.buf[..self.len]
            .iter()
            .zip(bytes.iter())
            .all(|(&u, &b)| u == u16::from(b))
    }

    fn eq_ascii_ignore_case(&self, expected: &str) -> bool {
        eq_ascii_ignore_case_utf16(&self.buf[..self.len], expected)
    }
}

fn is_desktop_host_class_buf(class_name: &ClassNameBuf) -> bool {
    class_name.eq_ascii_ignore_case("Progman") || class_name.eq_ascii_ignore_case("WorkerW")
}

fn is_taskbar_class_buf(class_name: &ClassNameBuf) -> bool {
    class_name.eq_ascii("Shell_TrayWnd") || class_name.eq_ascii("Shell_SecondaryTrayWnd")
}

fn is_shell_flyout_class_buf(class_name: &ClassNameBuf) -> bool {
    class_name.eq_ascii("Windows.UI.Core.CoreWindow")
        || class_name.eq_ascii("XamlExplorerHostIslandWindow")
        || class_name.eq_ascii("MultitaskingViewFrame")
        || class_name.eq_ascii("TaskListThumbnailWnd")
        || class_name.eq_ascii("NotifyIconOverflowWindow")
        || class_name.eq_ascii("TopLevelWindowForOverflowXamlIsland")
}

#[cfg(test)]
fn is_taskbar_class(class_name: &str) -> bool {
    matches!(class_name, "Shell_TrayWnd" | "Shell_SecondaryTrayWnd")
}

#[cfg(test)]
fn is_desktop_host_class(class_name: &str) -> bool {
    class_name.eq_ignore_ascii_case("Progman") || class_name.eq_ignore_ascii_case("WorkerW")
}

#[cfg(test)]
fn is_shell_flyout_class(class_name: &str) -> bool {
    matches!(
        class_name,
        "Windows.UI.Core.CoreWindow"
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
    fn desktop_host_taskbar_and_shell_flyout_classification_matches_win10_win11() {
        assert!(is_desktop_host_class("Progman"));
        assert!(is_desktop_host_class("WorkerW"));
        assert!(!is_desktop_host_class("Chrome_WidgetWin_1"));

        assert!(is_taskbar_class("Shell_TrayWnd"));
        assert!(is_taskbar_class("Shell_SecondaryTrayWnd"));
        assert!(!is_shell_flyout_class("Shell_TrayWnd"));
        assert!(!is_shell_flyout_class("Shell_SecondaryTrayWnd"));

        assert!(is_shell_flyout_class("Windows.UI.Core.CoreWindow"));
        assert!(is_shell_flyout_class("XamlExplorerHostIslandWindow"));
        assert!(is_shell_flyout_class("TaskListThumbnailWnd"));
        assert!(!is_shell_flyout_class("Progman"));
        assert!(!is_shell_flyout_class("WorkerW"));
        assert!(!is_shell_flyout_class("CabinetWClass"));

        assert_eq!(window_band_name(ZBID_DESKTOP), "ZBID_DESKTOP");
        assert_eq!(window_band_name(ZBID_UIACCESS), "ZBID_UIACCESS");
    }

    #[test]
    fn shell_tray_wnd_band_is_desktop_when_explorer_is_running() {
        use windows::Win32::UI::WindowsAndMessaging::FindWindowW;
        let tray = unsafe { FindWindowW(windows::core::w!("Shell_TrayWnd"), None) };
        if let Ok(hwnd) = tray {
            if !hwnd.is_invalid() {
                if let Some(band) = query_window_band(hwnd) {
                    assert_eq!(band, ZBID_DESKTOP);
                }
            }
        }
    }

    #[test]
    fn non_game_fullscreen_and_cursor_confinement_classify_accurately() {
        assert!(["chrome.exe", "discord.exe", "discordptb.exe", "code.exe", "steam.exe", "potplayermini64.exe", "powerpnt.exe"].iter().all(|e| is_non_game_fullscreen_exe(e)));
        assert!(["genshinimpact.exe", "parsec.exe", ""].iter().all(|e| !is_non_game_fullscreen_exe(e)));
        assert!(is_maximized_framed_style(true, WS_CAPTION.0) && is_maximized_framed_style(true, WS_THICKFRAME.0) && !is_maximized_framed_style(false, WS_CAPTION.0 | WS_THICKFRAME.0) && !is_maximized_framed_style(true, 0x8000_0000) && !is_maximized_framed_style(true, 0x0080_0000));
        let mon = RECT { left: 0, top: 0, right: 1920, bottom: 1080 };
        assert!(!is_cursor_strictly_confined(mon, mon) && is_cursor_strictly_confined(RECT { left: 100, top: 100, right: 1820, bottom: 980 }, mon) && !is_cursor_strictly_confined(RECT { left: -1920, top: 0, right: 1920, bottom: 1080 }, mon));
    }

    #[test]
    fn ntdll_process_image_and_window_priority_sort_work() {
        let mut buf = [0u16; 1024];
        let len = unsafe { query_process_image_via_ntdll(std::process::id(), &mut buf) };
        let mut nt_exe = String::new();
        push_basename_from_utf16(&buf[..len], &mut nt_exe, true);
        assert!(nt_exe.ends_with(".exe"), "ntdll basename should end with .exe, got {nt_exe:?}");

        let mut items: Vec<(String, String)> = (0..18)
            .map(|i| {
                let exe = match i {
                    0 => "chrome.exe".to_string(),
                    1 => "discord.exe".to_string(),
                    2 => "code.exe".to_string(),
                    3 => "steam.exe".to_string(),
                    4 => "Valorant.exe".to_string(),
                    5 => "ZzzGame.exe".to_string(),
                    6 => "spotify.exe".to_string(),
                    _ => format!("app{i:02}.exe"),
                };
                (exe.clone(), exe)
            })
            .collect();
        sort_and_truncate_window_processes(&mut items, "chrome.exe");
        // 截断测试：18 条应截为 12 条，自定义名单排第一，常见非游戏进程被截在末尾之外
        assert_eq!(items.len(), 12);
        assert_eq!(items[0].0, "chrome.exe");
        assert!(!items.iter().any(|(e, _)| e == "discord.exe"));
        assert!(!items.iter().any(|(e, _)| e == "steam.exe"));

        // 排序优先级测试：自定义名单 > 游戏/未知进程 > 常见非游戏进程
        let mut small = vec![
            ("discord.exe".to_string(), "discord.exe".to_string()),
            ("ZzzGame.exe".to_string(), "ZzzGame.exe".to_string()),
            ("Valorant.exe".to_string(), "Valorant.exe".to_string()),
            ("chrome.exe".to_string(), "chrome.exe".to_string()),
        ];
        sort_and_truncate_window_processes(&mut small, "chrome.exe");
        assert_eq!(small[0].0, "chrome.exe");
        assert_eq!(small[1].0, "Valorant.exe");
        assert_eq!(small[2].0, "ZzzGame.exe");
        assert_eq!(small[3].0, "discord.exe");
    }

    #[test]
    fn nv_perf_overlay_classification_and_backoff_work() {
        let hit = |s: &str| is_nv_perf_overlay_title_utf16(&s.encode_utf16().collect::<Vec<_>>());
        assert!(["NVIDIA GeForce Overlay DT", "nvidia geforce overlay dt", "NVIDIA Overlay DT"].iter().all(|s| hit(s)));
        assert!(["NVIDIA GeForce Overlay", "Discord Overlay", ""].iter().all(|s| !hit(s)));
        let mut b = OverlayRaiseBackoff::default();
        b.record(100, 1_000, false); assert!(!b.should_skip(100, 1_250));
        // 连续互抢按 5s -> 10s -> 60s 封顶指数退避，稳定超 15s 自动重置
        for (start, expected_wait) in [(5_000u64, 5_000u64), (11_500, 10_000), (23_000, 20_000), (44_500, 40_000), (86_000, 60_000)] {
            for i in 0..4 { b.record(100, start + i * 500, false); }
            let end = start + 1_500 + expected_wait;
            assert!(b.should_skip(100, end - 1) && !b.should_skip(100, end) && !b.should_skip(200, end - 1));
        }
        // 稳定 >15s 后退避阶数重置回 5s
        for i in 0..4 { b.record(100, 170_000 + i * 500, false); }
        assert!(b.should_skip(100, 176_499) && !b.should_skip(100, 176_500));
        b.record(200, 20_000, true);
        assert!(b.should_skip(200, 29_999) && !b.should_skip(200, 30_000));
    }
}
