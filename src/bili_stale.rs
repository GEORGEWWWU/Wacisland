use std::sync::atomic::{AtomicU8, Ordering};
use windows::core::PWSTR;
use windows::Win32::Foundation::{BOOL, CloseHandle, HWND, LPARAM};
use windows::Win32::System::Threading::{OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION};
use windows::Win32::UI::WindowsAndMessaging::{EnumWindows, GetClassNameW, GetWindowTextW, GetWindowThreadProcessId, IsWindowVisible};
static MISSES: AtomicU8 = AtomicU8::new(0);
fn client_name(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    lower.contains("bilibili") || text.contains("哔哩哔哩")
}
unsafe extern "system" fn visit(hwnd: HWND, found: LPARAM) -> BOOL {
    let mut class = [0u16; 64];
    let class_len = GetClassNameW(hwnd, &mut class);
    if !IsWindowVisible(hwnd).as_bool() || class_len <= 0 || !String::from_utf16_lossy(&class[..class_len as usize]).to_ascii_lowercase().contains("chrome_widgetwin") {
        return true.into();
    }
    let mut title = [0u16; 256];
    let title_len = GetWindowTextW(hwnd, &mut title);
    let heading = String::from_utf16_lossy(&title[..title_len as usize]).trim().to_ascii_lowercase();
    if title_len <= 0 || heading.is_empty() || heading == "bilibili" || heading == "哔哩哔哩" {
        return true.into();
    }
    let mut pid = 0u32;
    GetWindowThreadProcessId(hwnd, Some(&mut pid));
    let Ok(handle) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else { return true.into() };
    let mut path = [0u16; 260];
    let mut len = path.len() as u32;
    let ok = QueryFullProcessImageNameW(handle, PROCESS_NAME_WIN32, PWSTR(path.as_mut_ptr()), &mut len).is_ok();
    let _ = CloseHandle(handle);
    if ok && client_name(&String::from_utf16_lossy(&path[..len as usize])) {
        *(found.0 as *mut bool) = true;
        return false.into();
    }
    true.into()
}
pub fn reset() { MISSES.store(0, Ordering::Relaxed); }

pub fn is_stale() -> bool {
    let mut found = false;
    unsafe {
        let _ = EnumWindows(Some(visit), LPARAM(&mut found as *mut bool as isize));
    }
    if found {
        MISSES.store(0, Ordering::Relaxed);
        false
    } else {
        let misses = MISSES.load(Ordering::Relaxed);
        if misses < 2 { MISSES.store(misses + 1, Ordering::Relaxed); }
        misses + 1 >= 2
    }
}
