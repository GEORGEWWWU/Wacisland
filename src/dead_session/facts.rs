//! Win32 fact collection: top-level `Chrome_WidgetWin*` windows of tracked clients.
//!
//! Every call is best-effort: enumeration failures, protected processes and
//! closed handles degrade to an empty result instead of panicking.

use windows::core::PWSTR;
use windows::Win32::Foundation::{CloseHandle, BOOL, HWND, LPARAM, RECT};
use windows::Win32::System::Threading::{
    OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetClassNameW, GetForegroundWindow, GetWindowRect, GetWindowTextLengthW,
    GetWindowTextW, GetWindowThreadProcessId, IsIconic, IsWindowVisible,
};

use super::WindowFact;

/// Only Chromium/CEF widget windows are considered (client + player windows).
const WINDOW_CLASS_FILTER: &str = "Chrome_WidgetWin";
const MAX_TITLE_CHARS: usize = 512;
const MAX_CLASS_CHARS: usize = 256;
const MAX_PROCESS_PATH_CHARS: usize = 1024;

struct EnumContext {
    /// Lowercased process names without the `.exe` suffix.
    process_names: Vec<String>,
    windows: Vec<WindowFact>,
}

/// Enumerate the tracked client processes' top-level `Chrome_WidgetWin*` windows.
pub fn client_windows(process_names: &[&str]) -> Vec<WindowFact> {
    let process_names: Vec<String> = process_names
        .iter()
        .map(|name| normalize_process_name(name))
        .filter(|name| !name.is_empty())
        .collect();
    if process_names.is_empty() {
        return Vec::new();
    }
    let mut context = EnumContext {
        process_names,
        windows: Vec::new(),
    };
    unsafe {
        let lparam = LPARAM(std::ptr::from_mut(&mut context) as isize);
        // The callback always returns TRUE, so this only fails when enumeration
        // itself cannot start; the partially collected list is still returned.
        let _ = EnumWindows(Some(enum_window), lparam);
    }
    context.windows
}

/// True when a separate player/content window (title without the client name) is
/// visible.
pub fn has_player_window(process_names: &[&str], client_keywords: &[&str]) -> bool {
    let keywords: Vec<String> = client_keywords
        .iter()
        .map(|keyword| keyword.trim().to_lowercase())
        .filter(|keyword| !keyword.is_empty())
        .collect();
    client_windows(process_names).into_iter().any(|window| {
        if !window.visible || window.title.trim().is_empty() {
            return false;
        }
        let title = window.title.to_lowercase();
        !keywords.iter().any(|keyword| title.contains(keyword))
    })
}

unsafe extern "system" fn enum_window(hwnd: HWND, lparam: LPARAM) -> BOOL {
    // Keep enumerating even when an individual window cannot be inspected.
    let context = &mut *(lparam.0 as *mut EnumContext);
    if hwnd.0.is_null() {
        return BOOL(1);
    }

    let mut pid = 0u32;
    if GetWindowThreadProcessId(hwnd, Some(&mut pid)) == 0 || pid == 0 {
        return BOOL(1);
    }
    let Some(process_name) = query_process_name(pid) else {
        return BOOL(1);
    };
    if !context
        .process_names
        .iter()
        .any(|name| name == &process_name)
    {
        return BOOL(1);
    }

    let class = window_class(hwnd);
    if !class.contains(WINDOW_CLASS_FILTER) {
        return BOOL(1);
    }
    let title = window_title(hwnd);
    if title.trim().is_empty() {
        return BOOL(1);
    }
    let (width, height) = window_size(hwnd);
    let foreground = GetForegroundWindow() == hwnd;

    context.windows.push(WindowFact {
        visible: IsWindowVisible(hwnd).0 != 0,
        iconic: IsIconic(hwnd).0 != 0,
        foreground,
        title,
        class,
        width,
        height,
    });
    BOOL(1)
}

/// Lowercased executable file name without `.exe`, or `None` when the process
/// cannot be opened/queried (elevated or protected process).
unsafe fn query_process_name(pid: u32) -> Option<String> {
    let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
    let mut buffer = [0u16; MAX_PROCESS_PATH_CHARS];
    let mut length = buffer.len() as u32;
    let result = QueryFullProcessImageNameW(
        handle,
        PROCESS_NAME_WIN32,
        PWSTR(buffer.as_mut_ptr()),
        &mut length,
    );
    let _ = CloseHandle(handle);
    result.ok()?;
    if length == 0 || length as usize > buffer.len() {
        return None;
    }
    let path = String::from_utf16_lossy(&buffer[..length as usize]);
    let file = path
        .rsplit(|character| character == '\\' || character == '/')
        .next()
        .unwrap_or(&path);
    Some(normalize_process_name(file))
}

unsafe fn window_title(hwnd: HWND) -> String {
    let length = GetWindowTextLengthW(hwnd);
    if length <= 0 {
        return String::new();
    }
    let size = (length as usize + 1).min(MAX_TITLE_CHARS);
    let mut buffer = vec![0u16; size];
    let copied = GetWindowTextW(hwnd, &mut buffer);
    if copied <= 0 {
        return String::new();
    }
    String::from_utf16_lossy(&buffer[..(copied as usize).min(buffer.len())])
}

unsafe fn window_class(hwnd: HWND) -> String {
    let mut buffer = [0u16; MAX_CLASS_CHARS];
    let copied = GetClassNameW(hwnd, &mut buffer);
    if copied <= 0 {
        return String::new();
    }
    String::from_utf16_lossy(&buffer[..(copied as usize).min(buffer.len())])
}

unsafe fn window_size(hwnd: HWND) -> (i32, i32) {
    let mut rect = RECT::default();
    if GetWindowRect(hwnd, &mut rect).is_err() {
        return (0, 0);
    }
    (
        rect.right.saturating_sub(rect.left),
        rect.bottom.saturating_sub(rect.top),
    )
}

/// Case-insensitive comparison key for a process name (`哔哩哔哩.exe` -> `哔哩哔哩`).
fn normalize_process_name(name: &str) -> String {
    let trimmed = name.trim();
    let lower = trimmed.to_lowercase();
    let normalized = if lower.ends_with(".exe") {
        &trimmed[..trimmed.len() - ".exe".len()]
    } else {
        trimmed
    };
    normalized.to_lowercase()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn process_names_normalize_case_and_exe() {
        assert_eq!(normalize_process_name("哔哩哔哩.exe"), "哔哩哔哩");
        assert_eq!(normalize_process_name("BiliBili.EXE"), "bilibili");
        assert_eq!(normalize_process_name("  BiliBili  "), "bilibili");
    }

    #[test]
    fn empty_inputs_degrade_gracefully() {
        assert!(client_windows(&[]).is_empty());
        assert!(!has_player_window(&[], &[]));
    }
}
