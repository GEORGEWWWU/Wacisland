use std::os::windows::ffi::OsStrExt;
use std::sync::atomic::{AtomicIsize, Ordering};

use windows::core::{s, Result, PCWSTR};
use windows::Win32::Foundation::{
    CloseHandle, BOOL, ERROR_FILENAME_EXCED_RANGE, ERROR_FILE_NOT_FOUND, E_NOTIMPL, HINSTANCE,
    HWND, LPARAM, RECT, WPARAM,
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
use windows::Win32::System::Threading::{
    OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::UI::Accessibility::{SetWinEventHook, UnhookWinEvent, HWINEVENTHOOK};
use windows::Win32::UI::Shell::{
    SHQueryUserNotificationState, QUNS_PRESENTATION_MODE, QUNS_RUNNING_D3D_FULL_SCREEN,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, EnumWindows, GetClassNameW, GetClipCursor, GetDesktopWindow,
    GetForegroundWindow, GetShellWindow, GetWindow, GetWindowLongW, GetWindowRect,
    GetWindowTextW, GetWindowThreadProcessId, IsIconic, IsWindow, IsWindowVisible, IsZoomed,
    PostMessageW, SetWindowDisplayAffinity, SetWindowPos, EVENT_SYSTEM_DESKTOPSWITCH,
    EVENT_SYSTEM_FOREGROUND, EVENT_SYSTEM_MINIMIZEEND, EVENT_SYSTEM_SWITCHEND, GWL_EXSTYLE,
    GWL_STYLE, GW_HWNDPREV, HWND_NOTOPMOST, HWND_TOPMOST, SWP_NOACTIVATE, SWP_NOCOPYBITS,
    SWP_NOMOVE, SWP_NOOWNERZORDER, SWP_NOREDRAW, SWP_NOSENDCHANGING, SWP_NOSIZE,
    WDA_EXCLUDEFROMCAPTURE, WDA_NONE, WINDOW_EX_STYLE, WINDOW_STYLE, WINEVENT_OUTOFCONTEXT,
    WINEVENT_SKIPOWNPROCESS, WS_CAPTION, WS_EX_TOPMOST, WS_THICKFRAME,
};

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

/// 兩層前景遊戲偵測器（快取前景進程檔名，避免 200ms 輪詢重複 OpenProcess）
#[derive(Default)]
pub struct GameModeDetector {
    cached_hwnd: isize,
    cached_pid: u32,
    cached_exe: String,
    last_reason: &'static str,
}

impl GameModeDetector {
    pub fn clear_cache(&mut self) {
        self.cached_hwnd = 0;
        self.cached_pid = 0;
        self.cached_exe.clear();
        self.last_reason = "";
    }

    pub fn last_match(&self) -> (&str, &'static str) {
        (self.cached_exe.as_str(), self.last_reason)
    }

    /// 判斷目前前景視窗是否處於遊戲中：
    /// 1) 層 2（進程名單）：命中使用者自訂進程即啟用（涵蓋視窗化／模擬器／無邊框／全螢幕）；
    /// 2) 層 1（自動全螢幕遊戲）：獨佔 D3D 全螢幕，或靈動島所在螢幕的無邊框全螢幕，
    ///    並排除一般最大化視窗（防自動隱藏工作列／無工作列副螢幕／Electron 最大化誤判）
    ///    與常見瀏覽器／通訊／影音／開發／啟動器程式。
    /// 只要焦點切換離開該遊戲視窗，立即回傳 false。
    pub fn is_game_active(&mut self, island: HWND, custom_processes: &str) -> bool {
        self.last_reason = "";
        unsafe {
            let foreground = GetForegroundWindow();
            if foreground.is_invalid()
                || foreground == GetDesktopWindow()
                || foreground == GetShellWindow()
                || IsIconic(foreground).as_bool()
            {
                return false;
            }
            let mut pid = 0u32;
            GetWindowThreadProcessId(foreground, Some(&mut pid));
            if pid == 0 || pid == std::process::id() {
                return false;
            }
            let fg_class = ClassNameBuf::from_hwnd(foreground);
            if is_desktop_host_class_buf(&fg_class)
                || is_taskbar_class_buf(&fg_class)
                || is_shell_flyout_class_buf(&fg_class)
            {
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

            let fg_key = foreground.0 as isize;
            if self.cached_hwnd != fg_key || self.cached_pid != pid {
                self.cached_hwnd = fg_key;
                self.cached_pid = pid;
                self.cached_exe.clear();
                query_process_exe_basename(pid, &mut self.cached_exe);
            }
            let exe = self.cached_exe.as_str();

            // 層 2：自訂進程名單（精準涵蓋視窗化與模擬器遊戲）
            if !exe.is_empty() && crate::config::matches_game_process_list(custom_processes, exe) {
                self.last_reason = "custom_list";
                return true;
            }

            // 層 1：靈動島所在螢幕的全螢幕遊戲自動偵測
            let island_monitor = MonitorFromWindow(island, MONITOR_DEFAULTTONULL);
            let fg_monitor = MonitorFromWindow(foreground, MONITOR_DEFAULTTONULL);
            if island_monitor.is_invalid() || island_monitor != fg_monitor {
                return false;
            }
            if is_maximized_framed_window(foreground) {
                // 一般最大化桌面視窗（含自動隱藏工作列／副螢幕無工作列／Electron 自繪無邊框最大化）
                // 不視為無邊框全螢幕遊戲；若確為最大化視窗化遊戲可由層 2 名單覆蓋
                return false;
            }
            if SHQueryUserNotificationState()
                .is_ok_and(|state| state == QUNS_RUNNING_D3D_FULL_SCREEN)
            {
                if !is_non_game_fullscreen_exe(exe) {
                    self.last_reason = "d3d_fullscreen";
                    return true;
                }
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
            if !covers_monitor(frame, info.rcMonitor) {
                return false;
            }
            if is_non_game_fullscreen_exe(exe) {
                // 瀏覽器／通訊／影音等非遊戲程式全螢幕（如 YouTube / Discord 直播 / PotPlayer）
                // 預設不誤觸，僅在明確鎖鼠於視窗子區域（如雲端遊戲／網頁 FPS）時才視為遊戲
                let mut clip = RECT::default();
                if GetClipCursor(&mut clip).is_ok()
                    && is_cursor_strictly_confined(clip, info.rcMonitor)
                {
                    self.last_reason = "cursor_confined";
                    return true;
                }
                return false;
            }
            self.last_reason = "borderless_fullscreen";
            true
        }
    }
}

fn query_process_exe_basename(pid: u32, out: &mut String) {
    query_process_exe_basename_cased(pid, out, true);
}

fn query_process_exe_basename_cased(pid: u32, out: &mut String, lowercase: bool) {
    unsafe {
        let Ok(handle) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
            return;
        };
        let mut buf = [0u16; 260];
        let mut len = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(
            handle,
            PROCESS_NAME_WIN32,
            windows::core::PWSTR(buf.as_mut_ptr()),
            &mut len,
        )
        .is_ok();
        let _ = CloseHandle(handle);
        if !ok || len == 0 {
            return;
        }
        let slice = &buf[..len as usize];
        let start = slice
            .iter()
            .rposition(|&c| c == b'\\' as u16 || c == b'/' as u16)
            .map_or(0, |i| i + 1);
        for ch in std::char::decode_utf16(slice[start..].iter().copied()) {
            if let Ok(c) = ch {
                out.push(if lowercase { c.to_ascii_lowercase() } else { c });
            }
        }
    }
}

/// 枚舉目前正在執行的頂層可見視窗進程，供設定頁遊戲進程名單快速勾選（按需掃描，不常駐記憶體）
pub fn enumerate_running_window_processes() -> Vec<(String, String)> {
    unsafe extern "system" fn enum_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
        if !IsWindowVisible(hwnd).as_bool() {
            return BOOL(1);
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        if pid == 0 || pid == std::process::id() {
            return BOOL(1);
        }
        let cls = ClassNameBuf::from_hwnd(hwnd);
        if is_desktop_host_class_buf(&cls)
            || is_taskbar_class_buf(&cls)
            || is_shell_flyout_class_buf(&cls)
        {
            return BOOL(1);
        }
        let mut cloaked = 0u32;
        if DwmGetWindowAttribute(hwnd, DWMWA_CLOAKED, (&mut cloaked as *mut u32).cast(), 4).is_ok()
            && cloaked != 0
        {
            return BOOL(1);
        }
        let mut title_buf = [0u16; 96];
        let title_len = GetWindowTextW(hwnd, &mut title_buf);
        if title_len <= 0 {
            return BOOL(1);
        }
        let title = String::from_utf16_lossy(&title_buf[..title_len as usize]);
        let title = title.trim();
        if title.is_empty() {
            return BOOL(1);
        }
        let mut exe = String::new();
        query_process_exe_basename_cased(pid, &mut exe, false);
        if exe.is_empty() {
            return BOOL(1);
        }
        let lower = exe.to_ascii_lowercase();
        if matches!(
            lower.as_str(),
            "explorer.exe"
                | "applicationframehost.exe"
                | "shellexperiencehost.exe"
                | "startmenuexperiencehost.exe"
                | "searchhost.exe"
                | "textinputhost.exe"
                | "lockapp.exe"
                | "systemsettings.exe"
        ) {
            return BOOL(1);
        }
        let out = &mut *(lparam.0 as *mut Vec<(String, String)>);
        if out.iter().any(|(existing, _)| existing.eq_ignore_ascii_case(&exe)) {
            return BOOL(1);
        }
        let short_title: String = if title.chars().count() > 16 {
            let mut s: String = title.chars().take(15).collect();
            s.push('…');
            s
        } else {
            title.to_string()
        };
        let label = format!("{short_title} ({exe})");
        out.push((exe, label));
        BOOL(1)
    }

    let mut items: Vec<(String, String)> = Vec::new();
    unsafe {
        let _ = EnumWindows(Some(enum_proc), LPARAM((&mut items as *mut Vec<(String, String)>) as isize));
    }
    items.sort_by(|a, b| a.0.to_ascii_lowercase().cmp(&b.0.to_ascii_lowercase()));
    items.truncate(16);
    items
}

fn is_maximized_framed_style(zoomed: bool, style: u32) -> bool {
    if !zoomed {
        return false;
    }
    let caption = WS_CAPTION.0;
    let thickframe = WS_THICKFRAME.0;
    (style & caption) == caption || (style & thickframe) != 0
}

unsafe fn is_maximized_framed_window(hwnd: HWND) -> bool {
    if !IsZoomed(hwnd).as_bool() {
        return false;
    }
    let style = GetWindowLongW(hwnd, GWL_STYLE) as u32;
    is_maximized_framed_style(true, style)
}

fn is_non_game_fullscreen_exe(exe_lower: &str) -> bool {
    matches!(
        exe_lower,
        // 瀏覽器
        "chrome.exe"
            | "msedge.exe"
            | "firefox.exe"
            | "brave.exe"
            | "opera.exe"
            | "vivaldi.exe"
            | "arc.exe"
            | "360chrome.exe"
            | "360chromex.exe"
            | "360se.exe"
            | "qqbrowser.exe"
            // 通訊與會議（含語音／螢幕分享全螢幕）
            | "discord.exe"
            | "discordptb.exe"
            | "discordcanary.exe"
            | "qq.exe"
            | "weixin.exe"
            | "wechat.exe"
            | "telegram.exe"
            | "line.exe"
            | "slack.exe"
            | "teams.exe"
            | "ms-teams.exe"
            | "zoom.exe"
            | "feishu.exe"
            | "lark.exe"
            | "dingtalk.exe"
            | "kook.exe"
            | "oopz.exe"
            | "ts3client_win64.exe"
            | "teamspeak-client.exe"
            // 影音與串流播放
            | "potplayermini64.exe"
            | "potplayermini.exe"
            | "vlc.exe"
            | "mpv.exe"
            | "mpc-hc64.exe"
            | "mpc-be64.exe"
            | "video.ui.exe"
            | "microsoft.media.player.exe"
            | "bilibili.exe"
            | "iqiyi.exe"
            | "qqlive.exe"
            | "youkumedia.exe"
            | "kodi.exe"
            | "plex.exe"
            | "obs64.exe"
            // 音樂播放器
            | "spotify.exe"
            | "cloudmusic.exe"
            | "qqmusic.exe"
            | "kugou.exe"
            | "lx-music-desktop.exe"
            | "applemusic.exe"
            // 開發與筆記工具
            | "code.exe"
            | "cursor.exe"
            | "antigravity.exe"
            | "windsurf.exe"
            | "devenv.exe"
            | "idea64.exe"
            | "pycharm64.exe"
            | "webstorm64.exe"
            | "clion64.exe"
            | "rustrover64.exe"
            | "goland64.exe"
            | "rider64.exe"
            | "windowsterminal.exe"
            | "wezterm-gui.exe"
            | "alacritty.exe"
            | "obsidian.exe"
            | "notion.exe"
            // 遊戲啟動器本體（非遊戲進程）
            | "steam.exe"
            | "steamwebhelper.exe"
            | "epicgameslauncher.exe"
            | "battle.net.exe"
            | "riotclientux.exe"
            | "riotclientservices.exe"
            | "eadesktop.exe"
            | "upc.exe"
            | "hoyoplay.exe"
            // 辦公、遠端桌面與系統（保留 Parsec / Moonlight 等串流遊戲工具不排除）
            | "powerpnt.exe"
            | "winword.exe"
            | "excel.exe"
            | "wps.exe"
            | "wpp.exe"
            | "mstsc.exe"
            | "anydesk.exe"
            | "teamviewer.exe"
            | "todesk.exe"
            | "sunloginclient.exe"
            | "explorer.exe"
            | "photos.exe"
            | "applicationframehost.exe"
    )
}

fn is_cursor_strictly_confined(clip: RECT, monitor: RECT) -> bool {
    let cw = clip.right - clip.left;
    let ch = clip.bottom - clip.top;
    let mw = monitor.right - monitor.left;
    let mh = monitor.bottom - monitor.top;
    cw > 0
        && ch > 0
        && clip.left >= monitor.left
        && clip.top >= monitor.top
        && clip.right <= monitor.right
        && clip.bottom <= monitor.bottom
        && (cw < mw || ch < mh)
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
        let (covered_by_fg, mut covered_by_taskbar) =
            scan_covering_windows(island, island_monitor, fg_to_check, own_overlay);

        if let Some(tb) = covered_by_taskbar {
            let island_band = query_window_band(island).unwrap_or(ZBID_DESKTOP);
            let tb_band = query_window_band(tb).unwrap_or(ZBID_DESKTOP);
            if tb_band > island_band {
                covered_by_taskbar = None;
            }
        }

        if has_topmost && !covered_by_fg && covered_by_taskbar.is_none() {
            return TopmostCheckResult::AlreadyTopmost;
        }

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

        if need_fg_reset || need_taskbar_reset {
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

        TopmostCheckResult::Restored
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
) -> (bool, Option<HWND>) {
    let mut covered_by_fg = false;
    let mut covered_by_taskbar: Option<HWND> = None;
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
            if covered_by_taskbar.is_none()
                && own_overlay != Some(prev)
                && IsWindowVisible(prev).as_bool()
            {
                let cls = ClassNameBuf::from_hwnd(prev);
                if is_taskbar_class_buf(&cls)
                    && (island_monitor.is_invalid()
                        || MonitorFromWindow(prev, MONITOR_DEFAULTTONULL) == island_monitor)
                {
                    covered_by_taskbar = Some(prev);
                }
            }
            if (fg.is_none() || covered_by_fg) && covered_by_taskbar.is_some() {
                break;
            }
            cur = prev;
        }
    }
    (covered_by_fg, covered_by_taskbar)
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
        let bytes = expected.as_bytes();
        if self.len != bytes.len() {
            return false;
        }
        self.buf[..self.len]
            .iter()
            .zip(bytes.iter())
            .all(|(&u, &b)| u <= 0x7F && (u as u8).eq_ignore_ascii_case(&b))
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
        assert!(is_non_game_fullscreen_exe("chrome.exe"));
        assert!(is_non_game_fullscreen_exe("discord.exe"));
        assert!(is_non_game_fullscreen_exe("discordptb.exe"));
        assert!(is_non_game_fullscreen_exe("code.exe"));
        assert!(is_non_game_fullscreen_exe("steam.exe"));
        assert!(is_non_game_fullscreen_exe("potplayermini64.exe"));
        assert!(is_non_game_fullscreen_exe("powerpnt.exe"));
        assert!(!is_non_game_fullscreen_exe("genshinimpact.exe"));
        assert!(!is_non_game_fullscreen_exe("parsec.exe"));
        assert!(!is_non_game_fullscreen_exe(""));

        // 一般最大化（含 Electron 自繪無邊框）應識別為桌面最大化而非全螢幕遊戲
        assert!(is_maximized_framed_style(true, WS_CAPTION.0));
        assert!(is_maximized_framed_style(true, WS_THICKFRAME.0));
        assert!(is_maximized_framed_style(true, WS_CAPTION.0 | WS_THICKFRAME.0));
        // 無邊框 WS_POPUP 遊戲（不含完整 WS_CAPTION 與 WS_THICKFRAME）或非最大化不得排除
        assert!(!is_maximized_framed_style(false, WS_CAPTION.0 | WS_THICKFRAME.0));
        assert!(!is_maximized_framed_style(true, 0x8000_0000)); // WS_POPUP
        assert!(!is_maximized_framed_style(true, 0x0080_0000)); // 僅 WS_BORDER，非完整 WS_CAPTION

        let mon = RECT { left: 0, top: 0, right: 1920, bottom: 1080 };
        assert!(!is_cursor_strictly_confined(mon, mon));
        assert!(is_cursor_strictly_confined(
            RECT { left: 100, top: 100, right: 1820, bottom: 980 },
            mon
        ));
        assert!(!is_cursor_strictly_confined(
            RECT { left: -1920, top: 0, right: 1920, bottom: 1080 },
            mon
        ));
    }
}
