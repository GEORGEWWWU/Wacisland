use std::collections::VecDeque;
use std::f32::consts::PI;
use std::ffi::{CStr, CString};
use std::io::{Read, Seek, SeekFrom};
use std::os::raw::{c_char, c_int, c_void};
use std::path::{Path, PathBuf};
use std::sync::{
    atomic::{AtomicBool, AtomicU64, Ordering},
    Arc, Mutex,
};
use std::thread;
use std::time::{Duration, Instant, SystemTime};

use windows::core::{Interface, GUID, HRESULT, PCWSTR, VARIANT};
use windows::Win32::Foundation::{CloseHandle, BOOL, HWND, LPARAM, RECT, WPARAM};
use windows::Win32::Media::Audio::{
    waveOutClose, waveOutOpen, waveOutPrepareHeader, waveOutReset, waveOutUnprepareHeader,
    waveOutWrite, CALLBACK_NULL, HWAVEOUT, WAVEFORMATEX, WAVEHDR, WAVE_MAPPER, WHDR_DONE,
};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_ALL, CLSCTX_INPROC_SERVER,
    CLSCTX_LOCAL_SERVER, COINIT, COINIT_APARTMENTTHREADED, COINIT_MULTITHREADED,
};
use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress, LoadLibraryW};
use windows::Win32::System::Registry::{
    RegGetValueW, HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ,
};
use windows::Win32::System::SystemInformation::GetLocalTime;
use windows::Win32::System::Threading::{
    AttachThreadInput, GetCurrentThread, GetCurrentThreadId, OpenProcess,
    QueryFullProcessImageNameW, SetThreadInformation, ThreadMemoryPriority,
    MEMORY_PRIORITY_BELOW_NORMAL, MEMORY_PRIORITY_INFORMATION, PROCESS_NAME_FORMAT,
    PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::UI::Accessibility::{
    CUIAutomation, CUIAutomation8, IUIAutomation, IUIAutomation2, IUIAutomation6,
    IUIAutomationElement, IUIAutomationInvokePattern, IUIAutomationLegacyIAccessiblePattern,
    IUIAutomationSelectionItemPattern, TreeScope_Descendants, UIA_ControlTypePropertyId,
    UIA_DocumentControlTypeId, UIA_InvokePatternId, UIA_LegacyIAccessiblePatternId,
    UIA_SelectionItemPatternId, UIA_TabControlTypeId, UIA_TabItemControlTypeId,
};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Shell::{
    ApplicationActivationManager, IApplicationActivationManager, ShellExecuteW, AO_NONE,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AllowSetForegroundWindow, BringWindowToTop, DestroyIcon, EnumWindows, GetForegroundWindow,
    GetWindow, GetWindowLongW, GetWindowRect, GetWindowTextLengthW, GetWindowTextW,
    GetWindowThreadProcessId, IsIconic, IsWindowVisible, PostMessageW, PrivateExtractIconsW,
    SetForegroundWindow, ShowWindow, ASFW_ANY, GWL_EXSTYLE, GW_OWNER, HICON, SW_RESTORE,
    SW_SHOWNORMAL, WM_APP, WS_EX_TOOLWINDOW,
};

use crate::config::ToastSound;
use crate::gfx::album_art::AlbumArt;
use crate::logger;

pub const WM_APP_TOAST_RECEIVED: u32 = WM_APP + 21;

const ACTIVATE_THREAD_STACK_BYTES: usize = 2 * 1024 * 1024;

static AUMID_ACTIVATE_IN_FLIGHT: AtomicBool = AtomicBool::new(false);
static MEDIA_ACTIVATE_IN_FLIGHT: AtomicBool = AtomicBool::new(false);

struct ComGuard {
    initialized: bool,
}

impl ComGuard {
    fn init(mode: COINIT) -> Self {
        let initialized = unsafe { CoInitializeEx(None, mode).is_ok() };
        Self { initialized }
    }
}

impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.initialized {
            unsafe {
                CoUninitialize();
            }
        }
    }
}

struct AtomicFlagGuard(&'static AtomicBool);

impl AtomicFlagGuard {
    fn try_acquire(flag: &'static AtomicBool) -> Option<Self> {
        flag.compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .ok()
            .map(|_| Self(flag))
    }
}

impl Drop for AtomicFlagGuard {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

#[derive(Clone, Debug)]
pub struct ToastNotification {
    pub id: u64,
    pub aumid: String,
    pub launch: String,
    pub activation_type: String,
    pub app_name: String,
    pub title: String,
    pub body: String,
    pub time_label: String,
    pub avatar: Option<Arc<AlbumArt>>,
    pub avatar_circle: bool,
    pub app_icon: Option<Arc<AlbumArt>>,
}

pub struct ToastController {
    latest: Arc<Mutex<Option<ToastNotification>>>,
    enabled: Arc<AtomicBool>,
    stop: Arc<AtomicBool>,
    notify_hwnd: Arc<Mutex<isize>>,
}

impl ToastController {
    pub fn start(enabled: bool) -> Self {
        let latest = Arc::new(Mutex::new(None));
        let enabled_flag = Arc::new(AtomicBool::new(enabled));
        let stop = Arc::new(AtomicBool::new(false));
        let notify_hwnd = Arc::new(Mutex::new(0isize));

        let l_clone = Arc::clone(&latest);
        let e_clone = Arc::clone(&enabled_flag);
        let s_clone = Arc::clone(&stop);
        let h_clone = Arc::clone(&notify_hwnd);

        let _ = thread::Builder::new()
            .name("wacisland-toast".into())
            .stack_size(384 * 1024)
            .spawn(move || {
                toast_worker_loop(l_clone, e_clone, s_clone, h_clone);
            });

        Self {
            latest,
            enabled: enabled_flag,
            stop,
            notify_hwnd,
        }
    }

    pub fn set_notify_hwnd(&self, hwnd: HWND) {
        if let Ok(mut guard) = self.notify_hwnd.lock() {
            *guard = hwnd.0 as isize;
        }
    }

    pub fn set_enabled(&self, enabled: bool) {
        self.enabled.store(enabled, Ordering::Relaxed);
    }

    pub fn take_latest(&self) -> Option<ToastNotification> {
        self.latest.lock().ok().and_then(|mut g| g.take())
    }

    pub fn on_shell_flash(&self, hwnd: HWND) {
        if !self.enabled.load(Ordering::Relaxed) || hwnd.0.is_null() {
            return;
        }
        unsafe {
            if wechat_exe_for_hwnd(GetForegroundWindow()).is_some() {
                return;
            }
            if GetWindow(hwnd, GW_OWNER).is_ok_and(|o| !o.is_invalid()) {
                return;
            }
            if (GetWindowLongW(hwnd, GWL_EXSTYLE) as u32 & WS_EX_TOOLWINDOW.0) != 0 {
                return;
            }
        }
        let Some(exe) = wechat_exe_for_hwnd(hwnd) else { return };
        emit_wechat_toast(&self.latest, &self.notify_hwnd, exe);
    }
}

const WECHAT_AUMID: &str = "wacisland:wechat";
const WECHAT_ICON_PNG: &[u8] = include_bytes!("../assets/wechat_icon.png");

static LAST_WECHAT_TOAST_MS: AtomicU64 = AtomicU64::new(0);
static WECHAT_TOAST_SEQ: AtomicU64 = AtomicU64::new(0x7000_0000_0000_0001);

fn monotonic_ms() -> u64 {
    static ORIGIN: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
    ORIGIN.get_or_init(Instant::now).elapsed().as_millis() as u64
}

fn is_wechat_exe_path(path: &str) -> bool {
    Path::new(path)
        .file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| n.eq_ignore_ascii_case("WeChat.exe") || n.eq_ignore_ascii_case("Weixin.exe"))
}

fn query_pid_exe(pid: u32) -> Option<String> {
    use windows::Win32::System::Threading::{
        OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32,
        PROCESS_QUERY_LIMITED_INFORMATION,
    };
    if pid == 0 { return None; }
    unsafe {
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut buf = [0u16; 512];
        let mut len = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(h, PROCESS_NAME_WIN32, windows::core::PWSTR(buf.as_mut_ptr()), &mut len).is_ok();
        let _ = CloseHandle(h);
        ok.then(|| String::from_utf16_lossy(&buf[..len as usize]))
    }
}

fn wechat_exe_for_hwnd(hwnd: HWND) -> Option<String> {
    let mut pid = 0u32;
    unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)); }
    let exe = query_pid_exe(pid)?;
    is_wechat_exe_path(&exe).then_some(exe)
}

fn emit_wechat_toast(
    latest: &Arc<Mutex<Option<ToastNotification>>>,
    notify_hwnd: &Arc<Mutex<isize>>,
    exe_path: String,
) {
    let now = monotonic_ms();
    let prev = LAST_WECHAT_TOAST_MS.load(Ordering::Relaxed);
    if prev != 0 && now.saturating_sub(prev) < 2500 {
        return;
    }
    LAST_WECHAT_TOAST_MS.store(now, Ordering::Relaxed);
    let avatar = AlbumArt::decode_toast_icon(WECHAT_ICON_PNG).ok().map(Arc::new);
    let notif = ToastNotification {
        id: WECHAT_TOAST_SEQ.fetch_add(1, Ordering::Relaxed),
        aumid: WECHAT_AUMID.to_string(),
        launch: exe_path,
        activation_type: String::new(),
        app_name: "微信".to_string(),
        title: "微信".to_string(),
        body: "收到新消息".to_string(),
        time_label: current_hhmm(),
        avatar,
        avatar_circle: true,
        app_icon: None,
    };
    if let Ok(mut guard) = latest.lock() {
        *guard = Some(notif);
    }
    post_toast_notify(notify_hwnd);
    logger::info("TOAST", "WeChat new-message alert dispatched");
}

fn poll_wechat_audio_active() -> Option<String> {
    use windows::Win32::Media::Audio::{
        eMultimedia, eRender, AudioSessionStateActive, IAudioSessionControl2,
        IAudioSessionManager2, IMMDeviceEnumerator, MMDeviceEnumerator,
    };
    unsafe {
        let enumerator: IMMDeviceEnumerator =
            CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).ok()?;
        let device = enumerator.GetDefaultAudioEndpoint(eRender, eMultimedia).ok()?;
        let mgr: IAudioSessionManager2 = device.Activate(CLSCTX_ALL, None).ok()?;
        let sessions = mgr.GetSessionEnumerator().ok()?;
        let count = sessions.GetCount().ok()?;
        for i in 0..count {
            let Ok(ctrl) = sessions.GetSession(i) else { continue };
            if ctrl.GetState().ok() != Some(AudioSessionStateActive) { continue; }
            let Ok(ctrl2) = ctrl.cast::<IAudioSessionControl2>() else { continue };
            let Ok(pid) = ctrl2.GetProcessId() else { continue };
            if let Some(exe) = query_pid_exe(pid) {
                if is_wechat_exe_path(&exe) {
                    return Some(exe);
                }
            }
        }
    }
    None
}

unsafe fn activate_wechat_window(exe_path: &str) {
    let _ = AllowSetForegroundWindow(ASFW_ANY);
    let mut found: HWND = HWND::default();
    unsafe extern "system" fn enum_cb(hwnd: HWND, lparam: LPARAM) -> BOOL {
        if !IsWindowVisible(hwnd).as_bool() && !IsIconic(hwnd).as_bool() {
            return BOOL(1);
        }
        let ex = GetWindowLongW(hwnd, GWL_EXSTYLE) as u32;
        if (ex & WS_EX_TOOLWINDOW.0) != 0 {
            return BOOL(1);
        }
        if wechat_exe_for_hwnd(hwnd).is_some() {
            *(lparam.0 as *mut HWND) = hwnd;
            return BOOL(0);
        }
        BOOL(1)
    }
    let _ = EnumWindows(Some(enum_cb), LPARAM(&mut found as *mut HWND as isize));
    if !found.0.is_null() {
        if IsIconic(found).as_bool() {
            let _ = ShowWindow(found, SW_RESTORE);
        } else {
            let _ = ShowWindow(found, SW_SHOWNORMAL);
        }
        let _ = BringWindowToTop(found);
        let _ = SetForegroundWindow(found);
        return;
    }
    if !exe_path.is_empty() && Path::new(exe_path).is_file() {
        let wide = windows::core::HSTRING::from(exe_path);
        let _ = ShellExecuteW(None, windows::core::w!("open"), &wide, None, None, SW_SHOWNORMAL);
    }
}

impl Drop for ToastController {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

fn current_hhmm() -> String {
    unsafe {
        let st = GetLocalTime();
        format!("{:02}:{:02}", st.wHour, st.wMinute)
    }
}

fn post_toast_notify(notify_hwnd: &Arc<Mutex<isize>>) {
    if let Ok(raw) = notify_hwnd.lock() {
        let ptr = *raw;
        if ptr != 0 {
            unsafe {
                let _ = PostMessageW(
                    HWND(ptr as *mut _),
                    WM_APP_TOAST_RECEIVED,
                    WPARAM(0),
                    LPARAM(0),
                );
            }
        }
    }
}

type Sqlite3OpenV2 = unsafe extern "C" fn(*const c_char, *mut *mut c_void, c_int, *const c_char) -> c_int;
type Sqlite3Close = unsafe extern "C" fn(*mut c_void) -> c_int;
type Sqlite3PrepareV2 = unsafe extern "C" fn(*mut c_void, *const c_char, c_int, *mut *mut c_void, *mut *const c_char) -> c_int;
type Sqlite3Step = unsafe extern "C" fn(*mut c_void) -> c_int;
type Sqlite3Finalize = unsafe extern "C" fn(*mut c_void) -> c_int;
type Sqlite3ColumnInt64 = unsafe extern "C" fn(*mut c_void, c_int) -> i64;
type Sqlite3ColumnText = unsafe extern "C" fn(*mut c_void, c_int) -> *const u8;
type Sqlite3ColumnBytes = unsafe extern "C" fn(*mut c_void, c_int) -> c_int;
type Sqlite3BusyTimeout = unsafe extern "C" fn(*mut c_void, c_int) -> c_int;
type Sqlite3Exec = unsafe extern "C" fn(*mut c_void, *const c_char, *const c_void, *mut c_void, *mut *mut c_char) -> c_int;
type Sqlite3ReleaseMemory = unsafe extern "C" fn(c_int) -> c_int;

const SQLITE_OK: c_int = 0;
const SQLITE_ROW: c_int = 100;
const SQLITE_OPEN_READONLY: c_int = 0x0000_0001;

struct WinSqlite {
    open_v2: Sqlite3OpenV2,
    close: Sqlite3Close,
    prepare_v2: Sqlite3PrepareV2,
    step: Sqlite3Step,
    finalize: Sqlite3Finalize,
    column_int64: Sqlite3ColumnInt64,
    column_text: Sqlite3ColumnText,
    column_bytes: Sqlite3ColumnBytes,
    busy_timeout: Sqlite3BusyTimeout,
    exec: Option<Sqlite3Exec>,
    release_memory: Option<Sqlite3ReleaseMemory>,
}

struct RawToastRow {
    id: i64,
    primary_id: String,
    asset_display_name: String,
    asset_icon_uri: String,
    asset_launch_args: String,
    payload: String,
}

impl WinSqlite {
    fn load() -> Option<Self> {
        unsafe {
            let hmod = LoadLibraryW(windows::core::w!("winsqlite3.dll")).ok()?;
            let open_v2: Sqlite3OpenV2 = std::mem::transmute(GetProcAddress(hmod, windows::core::s!("sqlite3_open_v2"))?);
            let close: Sqlite3Close = std::mem::transmute(GetProcAddress(hmod, windows::core::s!("sqlite3_close"))?);
            let prepare_v2: Sqlite3PrepareV2 = std::mem::transmute(GetProcAddress(hmod, windows::core::s!("sqlite3_prepare_v2"))?);
            let step: Sqlite3Step = std::mem::transmute(GetProcAddress(hmod, windows::core::s!("sqlite3_step"))?);
            let finalize: Sqlite3Finalize = std::mem::transmute(GetProcAddress(hmod, windows::core::s!("sqlite3_finalize"))?);
            let column_int64: Sqlite3ColumnInt64 = std::mem::transmute(GetProcAddress(hmod, windows::core::s!("sqlite3_column_int64"))?);
            let column_text: Sqlite3ColumnText = std::mem::transmute(GetProcAddress(hmod, windows::core::s!("sqlite3_column_text"))?);
            let column_bytes: Sqlite3ColumnBytes = std::mem::transmute(GetProcAddress(hmod, windows::core::s!("sqlite3_column_bytes"))?);
            let busy_timeout: Sqlite3BusyTimeout = std::mem::transmute(GetProcAddress(hmod, windows::core::s!("sqlite3_busy_timeout"))?);
            let exec: Option<Sqlite3Exec> = GetProcAddress(hmod, windows::core::s!("sqlite3_exec")).map(|f| std::mem::transmute(f));
            let release_memory: Option<Sqlite3ReleaseMemory> = GetProcAddress(hmod, windows::core::s!("sqlite3_release_memory")).map(|f| std::mem::transmute(f));
            Some(Self {
                open_v2,
                close,
                prepare_v2,
                step,
                finalize,
                column_int64,
                column_text,
                column_bytes,
                busy_timeout,
                exec,
                release_memory,
            })
        }
    }

    unsafe fn apply_low_memory_pragmas(&self, db: *mut c_void) {
        if let Some(exec) = self.exec {
            let _ = exec(
                db,
                b"PRAGMA cache_size=-64;PRAGMA mmap_size=0;\0".as_ptr().cast(),
                std::ptr::null(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            );
        }
    }

    unsafe fn release_sqlite_memory(&self) {
        if let Some(rel) = self.release_memory {
            let _ = rel(i32::MAX);
        }
    }

    fn query_max_id(&self, db_path: &Path) -> Option<i64> {
        let path_c = CString::new(db_path.to_string_lossy().as_bytes()).ok()?;
        let sql_c = CString::new("SELECT COALESCE(MAX(Id), 0) FROM Notification WHERE Type = 'toast'").ok()?;
        unsafe {
            let mut db: *mut c_void = std::ptr::null_mut();
            if (self.open_v2)(path_c.as_ptr(), &mut db, SQLITE_OPEN_READONLY, std::ptr::null()) != SQLITE_OK || db.is_null() {
                if !db.is_null() { (self.close)(db); }
                return None;
            }
            (self.busy_timeout)(db, 150);
            self.apply_low_memory_pragmas(db);
            let mut stmt: *mut c_void = std::ptr::null_mut();
            let mut max_id = None;
            if (self.prepare_v2)(db, sql_c.as_ptr(), -1, &mut stmt, std::ptr::null_mut()) == SQLITE_OK && !stmt.is_null() {
                if (self.step)(stmt) == SQLITE_ROW {
                    max_id = Some((self.column_int64)(stmt, 0));
                }
                (self.finalize)(stmt);
            }
            (self.close)(db);
            self.release_sqlite_memory();
            max_id
        }
    }

    fn query_new_toasts(&self, db_path: &Path, after_id: i64) -> Vec<RawToastRow> {
        let mut results = Vec::new();
        let Ok(path_c) = CString::new(db_path.to_string_lossy().as_bytes()) else {
            return results;
        };
        let sql = format!(
            "SELECT n.Id, COALESCE(h.PrimaryId, ''), \
                    COALESCE((SELECT a.AssetValue FROM HandlerAssets a WHERE a.HandlerId = n.HandlerId AND a.AssetKey = 'DisplayName' LIMIT 1), ''), \
                    COALESCE((SELECT a.AssetValue FROM HandlerAssets a WHERE a.HandlerId = n.HandlerId AND a.AssetKey = 'IconUri' LIMIT 1), ''), \
                    COALESCE((SELECT a.AssetValue FROM HandlerAssets a WHERE a.HandlerId = n.HandlerId AND a.AssetKey = 'LaunchArgs' LIMIT 1), ''), \
                    COALESCE(CAST(n.Payload AS TEXT), '') \
             FROM Notification n \
             LEFT JOIN NotificationHandler h ON n.HandlerId = h.RecordId \
             WHERE n.Type = 'toast' AND n.Id > {} \
             ORDER BY n.Id ASC LIMIT 8",
            after_id
        );
        let Ok(sql_c) = CString::new(sql) else {
            return results;
        };
        unsafe {
            let mut db: *mut c_void = std::ptr::null_mut();
            if (self.open_v2)(path_c.as_ptr(), &mut db, SQLITE_OPEN_READONLY, std::ptr::null()) != SQLITE_OK || db.is_null() {
                if !db.is_null() { (self.close)(db); }
                return results;
            }
            (self.busy_timeout)(db, 150);
            self.apply_low_memory_pragmas(db);
            let mut stmt: *mut c_void = std::ptr::null_mut();
            if (self.prepare_v2)(db, sql_c.as_ptr(), -1, &mut stmt, std::ptr::null_mut()) == SQLITE_OK && !stmt.is_null() {
                while (self.step)(stmt) == SQLITE_ROW {
                    results.push(RawToastRow {
                        id: (self.column_int64)(stmt, 0),
                        primary_id: self.col_string(stmt, 1),
                        asset_display_name: self.col_string(stmt, 2),
                        asset_icon_uri: self.col_string(stmt, 3),
                        asset_launch_args: self.col_string(stmt, 4),
                        payload: self.col_string(stmt, 5),
                    });
                }
                (self.finalize)(stmt);
            }
            (self.close)(db);
            self.release_sqlite_memory();
        }
        results
    }

    unsafe fn col_string(&self, stmt: *mut c_void, col: c_int) -> String {
        let ptr = (self.column_text)(stmt, col);
        if ptr.is_null() {
            return String::new();
        }
        let len = (self.column_bytes)(stmt, col);
        if len > 0 {
            let slice = std::slice::from_raw_parts(ptr, len as usize);
            String::from_utf8_lossy(slice).into_owned()
        } else {
            CStr::from_ptr(ptr as *const c_char).to_string_lossy().into_owned()
        }
    }
}

fn wpndatabase_path() -> Option<PathBuf> {
    let local_app_data = std::env::var_os("LOCALAPPDATA")?;
    let p = PathBuf::from(local_app_data)
        .join("Microsoft")
        .join("Windows")
        .join("Notifications")
        .join("wpndatabase.db");
    p.exists().then_some(p)
}

fn file_stamp(path: &Path) -> (u64, Option<SystemTime>) {
    std::fs::metadata(path)
        .map(|m| (m.len(), m.modified().ok()))
        .unwrap_or((0, None))
}

fn unescape_xml(s: &str) -> String {
    s.replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
}

fn read_registry_string(root: HKEY, subkey: &str, value: &str) -> Option<String> {
    let subkey_w = windows::core::HSTRING::from(subkey);
    let value_w = windows::core::HSTRING::from(value);
    let mut size: u32 = 0;
    unsafe {
        if RegGetValueW(root, &subkey_w, &value_w, RRF_RT_REG_SZ, None, None, Some(&mut size)).is_err() || size < 2 {
            return None;
        }
        let mut buf = vec![0u16; (size as usize + 1) / 2];
        if RegGetValueW(
            root,
            &subkey_w,
            &value_w,
            RRF_RT_REG_SZ,
            None,
            Some(buf.as_mut_ptr().cast()),
            Some(&mut size),
        )
        .is_err()
        {
            return None;
        }
        let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        let s = String::from_utf16_lossy(&buf[..len]).trim().to_string();
        (!s.is_empty()).then_some(s)
    }
}

fn lookup_aumid_registry(primary_id: &str) -> (Option<String>, Option<String>) {
    if primary_id.trim().is_empty() {
        return (None, None);
    }
    let key = format!("Software\\Classes\\AppUserModelId\\{}", primary_id.trim());
    let name = read_registry_string(HKEY_CURRENT_USER, &key, "DisplayName")
        .or_else(|| read_registry_string(HKEY_LOCAL_MACHINE, &key, "DisplayName"));
    let icon = read_registry_string(HKEY_CURRENT_USER, &key, "IconUri")
        .or_else(|| read_registry_string(HKEY_LOCAL_MACHINE, &key, "IconUri"));
    (name, icon)
}

fn extract_xml_attr(tag: &str, attr: &str) -> Option<String> {
    let needle = format!("{}=\"", attr);
    if let Some(pos) = tag.find(&needle) {
        let rest = &tag[pos + needle.len()..];
        if let Some(end) = rest.find('"') {
            return Some(unescape_xml(&rest[..end]));
        }
    }
    let needle_sq = format!("{}='", attr);
    if let Some(pos) = tag.find(&needle_sq) {
        let rest = &tag[pos + needle_sq.len()..];
        if let Some(end) = rest.find('\'') {
            return Some(unescape_xml(&rest[..end]));
        }
    }
    None
}

fn parse_toast_xml(xml: &str) -> (String, String, Option<String>, bool, String, String) {
    let mut launch = String::new();
    let mut activation_type = String::new();
    if let Some(pos) = xml.find("<toast") {
        let rest = &xml[pos + 6..];
        if let Some(end) = rest.find('>') {
            let tag = &rest[..end];
            launch = extract_xml_attr(tag, "launch").unwrap_or_default();
            activation_type = extract_xml_attr(tag, "activationType").unwrap_or_default();
        }
    }

    let mut texts: Vec<String> = Vec::new();
    let mut rest = xml;
    while let Some(start_tag) = rest.find("<text") {
        rest = &rest[start_tag + 5..];
        let Some(tag_end) = rest.find('>') else { break };
        if tag_end > 0 && rest.as_bytes()[tag_end - 1] == b'/' {
            rest = &rest[tag_end + 1..];
            continue;
        }
        rest = &rest[tag_end + 1..];
        let Some(close_tag) = rest.find("</text>") else { break };
        let inner = unescape_xml(rest[..close_tag].trim());
        if !inner.is_empty() {
            texts.push(inner);
        }
        rest = &rest[close_tag + 7..];
    }

    let mut avatar_src: Option<String> = None;
    let mut avatar_circle = true;
    let mut fallback_img: Option<String> = None;
    let mut img_rest = xml;
    while let Some(start_tag) = img_rest.find("<image") {
        img_rest = &img_rest[start_tag + 6..];
        let Some(tag_end) = img_rest.find('>') else { break };
        let tag = &img_rest[..tag_end];
        if let Some(src) = extract_xml_attr(tag, "src") {
            let placement = extract_xml_attr(tag, "placement").unwrap_or_default();
            let crop = extract_xml_attr(tag, "hint-crop").unwrap_or_default();
            if placement.eq_ignore_ascii_case("appLogoOverride") {
                avatar_src = Some(src);
                avatar_circle = !crop.eq_ignore_ascii_case("none");
                break;
            } else if fallback_img.is_none() && !placement.eq_ignore_ascii_case("hero") {
                fallback_img = Some(src);
            }
        }
        img_rest = &img_rest[tag_end + 1..];
    }

    let mut it = texts.into_iter();
    let title = it.next().unwrap_or_default();
    let body = it.collect::<Vec<_>>().join(" ");
    (title, body, avatar_src.or(fallback_img), avatar_circle, launch, activation_type)
}

fn normalize_local_image_path(uri: &str) -> Option<PathBuf> {
    let trimmed = uri.trim();
    if trimmed.is_empty() || trimmed.starts_with("http://") || trimmed.starts_with("https://") {
        return None;
    }
    let stripped = trimmed
        .strip_prefix("file:///")
        .or_else(|| trimmed.strip_prefix("file://"))
        .unwrap_or(trimmed);
    let decoded = stripped.replace("%20", " ").replace('/', "\\");
    let path = PathBuf::from(decoded);
    path.is_file().then_some(path)
}

fn decode_local_image(uri: &str) -> Option<Arc<AlbumArt>> {
    let path = normalize_local_image_path(uri)?;
    let bytes = std::fs::read(&path).ok()?;
    if bytes.is_empty() || bytes.len() > 8 * 1024 * 1024 {
        return None;
    }
    AlbumArt::decode_toast_icon(&bytes).ok().map(Arc::new)
}

fn extract_exe_icon(path: &str) -> Option<Arc<AlbumArt>> {
    let utf16: Vec<u16> = path.encode_utf16().collect();
    if utf16.is_empty() || utf16.len() >= 260 {
        return None;
    }
    let mut path_buf = [0u16; 260];
    path_buf[..utf16.len()].copy_from_slice(&utf16);
    unsafe {
        let mut hicons = [HICON::default()];
        let mut icon_id = 0u32;
        let count = PrivateExtractIconsW(
            &path_buf,
            0,
            64,
            64,
            Some(&mut hicons),
            Some(&mut icon_id),
            0,
        );
        if count == 0 || count == u32::MAX || hicons[0].is_invalid() {
            return None;
        }
        let art = AlbumArt::from_hicon(hicons[0]).map(Arc::new);
        let _ = DestroyIcon(hicons[0]);
        art
    }
}

fn resolve_package_install_dir(package_family_name: &str) -> Option<PathBuf> {
    type GetPackagesByFamilyFn = unsafe extern "system" fn(
        *const u16,
        *mut u32,
        *mut *mut u16,
        *mut u32,
        *mut u16,
    ) -> i32;
    type GetPackagePathFn = unsafe extern "system" fn(*const u16, *mut u32, *mut u16) -> i32;

    const ERROR_INSUFFICIENT_BUFFER: i32 = 122;
    const ERROR_SUCCESS: i32 = 0;

    let fallback = || -> Option<PathBuf> {
        let windir = std::env::var_os("SystemRoot").or_else(|| std::env::var_os("WINDIR"))?;
        let dir = PathBuf::from(windir)
            .join("SystemApps")
            .join(package_family_name);
        dir.is_dir().then_some(dir)
    };

    unsafe {
        let Some(k32) = GetModuleHandleW(windows::core::w!("kernel32.dll")).ok() else {
            return fallback();
        };
        let Some(get_pkgs_sym) = GetProcAddress(k32, windows::core::s!("GetPackagesByPackageFamily")) else {
            return fallback();
        };
        let Some(get_path_sym) = GetProcAddress(k32, windows::core::s!("GetPackagePathByFullName")) else {
            return fallback();
        };
        let get_pkgs: GetPackagesByFamilyFn = std::mem::transmute(get_pkgs_sym);
        let get_path: GetPackagePathFn = std::mem::transmute(get_path_sym);

        let family_w: Vec<u16> = package_family_name.encode_utf16().chain(Some(0)).collect();
        let mut count = 0u32;
        let mut buf_len = 0u32;
        let rc = get_pkgs(
            family_w.as_ptr(),
            &mut count,
            std::ptr::null_mut(),
            &mut buf_len,
            std::ptr::null_mut(),
        );
        if rc != ERROR_INSUFFICIENT_BUFFER || count == 0 || buf_len == 0 {
            return fallback();
        }
        let mut ptrs = vec![std::ptr::null_mut::<u16>(); count as usize];
        let mut buf = vec![0u16; buf_len as usize];
        if get_pkgs(
            family_w.as_ptr(),
            &mut count,
            ptrs.as_mut_ptr(),
            &mut buf_len,
            buf.as_mut_ptr(),
        ) != ERROR_SUCCESS
            || count == 0
            || ptrs[0].is_null()
        {
            return fallback();
        }

        let full_name = ptrs[0];
        let mut path_len = 0u32;
        let rc2 = get_path(full_name, &mut path_len, std::ptr::null_mut());
        if rc2 != ERROR_INSUFFICIENT_BUFFER || path_len == 0 {
            return fallback();
        }
        let mut path_buf = vec![0u16; path_len as usize];
        if get_path(full_name, &mut path_len, path_buf.as_mut_ptr()) != ERROR_SUCCESS {
            return fallback();
        }
        let nul = path_buf.iter().position(|&c| c == 0).unwrap_or(path_buf.len());
        let dir = PathBuf::from(String::from_utf16_lossy(&path_buf[..nul]));
        dir.is_dir().then_some(dir).or_else(fallback)
    }
}

fn resolve_scaled_asset(install_dir: &Path, rel_logo: &str) -> Option<PathBuf> {
    let rel_clean = rel_logo.trim().replace('/', "\\");
    let rel_path = Path::new(&rel_clean);
    let direct = install_dir.join(rel_path);
    if direct.is_file() {
        return Some(direct);
    }
    let parent = direct.parent()?;
    let stem = direct.file_stem()?.to_str()?;
    let ext = direct.extension().and_then(|e| e.to_str()).unwrap_or("png");
    const SUFFIXES: &[&str] = &[
        "targetsize-48",
        "targetsize-64",
        "targetsize-48_altform-unplated",
        "targetsize-32",
        "scale-200",
        "scale-150",
        "scale-125",
        "scale-100",
        "scale-400",
    ];
    for suffix in SUFFIXES {
        let candidate = parent.join(format!("{}.{}.{}", stem, suffix, ext));
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    let prefix = format!("{}.", stem.to_ascii_lowercase());
    let ext_lower = ext.to_ascii_lowercase();
    let entries = std::fs::read_dir(parent).ok()?;
    for entry in entries.flatten() {
        let p = entry.path();
        if !p.is_file() {
            continue;
        }
        let Some(name) = p.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        let lower = name.to_ascii_lowercase();
        if lower.starts_with(&prefix) && lower.ends_with(&ext_lower) {
            return Some(p);
        }
    }
    None
}

fn extract_uwp_package_icon(aumid: &str) -> Option<Arc<AlbumArt>> {
    let (family, app_id) = aumid.split_once('!')?;
    let install_dir = resolve_package_install_dir(family)?;
    let manifest_path = install_dir.join("AppxManifest.xml");
    let manifest = std::fs::read_to_string(&manifest_path).ok()?;

    let mut logo_rel: Option<String> = None;
    let id_needle = format!("Id=\"{}\"", app_id);
    if let Some(pos) = manifest.find(&id_needle) {
        let section = &manifest[pos..];
        let end = section.find("</Application>").unwrap_or(section.len());
        let app_block = &section[..end];
        for attr in ["Square44x44Logo", "Square150x150Logo", "Logo"] {
            if let Some(val) = extract_xml_attr(app_block, attr) {
                logo_rel = Some(val);
                break;
            }
        }
    }
    if logo_rel.is_none() {
        if let Some(s) = manifest.find("<Logo>") {
            let rest = &manifest[s + 6..];
            if let Some(e) = rest.find("</Logo>") {
                let v = rest[..e].trim();
                if !v.is_empty() {
                    logo_rel = Some(v.to_string());
                }
            }
        }
    }
    let rel = logo_rel?;
    let asset_path = resolve_scaled_asset(&install_dir, &rel)?;
    let bytes = std::fs::read(&asset_path).ok()?;
    if bytes.is_empty() || bytes.len() > 8 * 1024 * 1024 {
        return None;
    }
    AlbumArt::decode_toast_icon(&bytes).ok().map(Arc::new)
}

pub fn extract_app_icon_by_aumid(aumid: &str, icon_uri: Option<&str>) -> Option<Arc<AlbumArt>> {
    if let Some(uri) = icon_uri {
        if let Some(art) = decode_local_image(uri) {
            return Some(art);
        }
        if let Some(p) = normalize_local_image_path(uri) {
            if let Some(s) = p.to_str() {
                if let Some(art) = extract_exe_icon(s) {
                    return Some(art);
                }
            }
        }
    }
    let clean = aumid.trim();
    if clean.is_empty() {
        return None;
    }
    if Path::new(clean).is_file() {
        if let Some(art) = extract_exe_icon(clean) {
            return Some(art);
        }
    }
    if clean.contains('!') {
        if let Some(art) = extract_uwp_package_icon(clean) {
            return Some(art);
        }
    }
    let exe_name = if clean.to_ascii_lowercase().ends_with(".exe") {
        clean.to_string()
    } else {
        format!("{}.exe", clean)
    };
    let app_path_key = format!(
        "Software\\Microsoft\\Windows\\CurrentVersion\\App Paths\\{}",
        exe_name
    );
    if let Some(exe_path) = read_registry_string(HKEY_CURRENT_USER, &app_path_key, "")
        .or_else(|| read_registry_string(HKEY_LOCAL_MACHINE, &app_path_key, ""))
    {
        let trimmed = exe_path.trim().trim_matches('"');
        if Path::new(trimmed).is_file() {
            if let Some(art) = extract_exe_icon(trimmed) {
                return Some(art);
            }
        }
    }
    None
}

fn friendly_app_name(primary_id: &str, asset_name: &str, reg_name: Option<&str>) -> String {
    if !asset_name.trim().is_empty() && !asset_name.starts_with("ms-resource:") {
        return asset_name.trim().to_string();
    }
    if let Some(rn) = reg_name {
        if !rn.trim().is_empty() && !rn.starts_with('@') {
            return rn.trim().to_string();
        }
    }
    let raw = primary_id.trim();
    if raw.is_empty() {
        return "系统通知".to_string();
    }
    let lower = raw.to_ascii_lowercase();
    if lower.contains("wechat") || lower.contains("weixin") {
        return "微信".to_string();
    }
    if lower.contains("tencent.qq") || lower.ends_with("\\qq.exe") || lower == "qq" {
        return "QQ".to_string();
    }
    if lower.contains("telegram") {
        return "Telegram".to_string();
    }
    if lower.contains("sechealthui") {
        return "Windows 安全中心".to_string();
    }
    if lower.contains("microsoft.windows.shell") || lower.contains("explorer") {
        return "Windows".to_string();
    }
    if lower.contains("msedge") {
        return "Edge".to_string();
    }
    if lower.contains("chrome") {
        return "Chrome".to_string();
    }
    if lower.contains("discord") {
        return "Discord".to_string();
    }
    if lower.contains("cloudmusic") {
        return "网易云音乐".to_string();
    }
    let tail = raw.rsplit(['\\', '/', '!']).next().unwrap_or(raw);
    let cleaned = tail
        .strip_suffix(".exe")
        .or_else(|| tail.strip_suffix(".EXE"))
        .unwrap_or(tail);
    let seg = cleaned.split('_').next().unwrap_or(cleaned);
    let short = seg.rsplit('.').next().unwrap_or(seg).trim();
    if short.is_empty() || short.starts_with('{') {
        "系统通知".to_string()
    } else {
        short.to_string()
    }
}

fn toast_worker_loop(
    latest: Arc<Mutex<Option<ToastNotification>>>,
    enabled: Arc<AtomicBool>,
    stop: Arc<AtomicBool>,
    notify_hwnd: Arc<Mutex<isize>>,
) {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let priority = MEMORY_PRIORITY_INFORMATION {
            MemoryPriority: MEMORY_PRIORITY_BELOW_NORMAL,
        };
        let _ = SetThreadInformation(
            GetCurrentThread(),
            ThreadMemoryPriority,
            (&priority as *const MEMORY_PRIORITY_INFORMATION).cast(),
            std::mem::size_of_val(&priority) as u32,
        );
    }

    let Some(db_path) = wpndatabase_path() else {
        logger::warn("TOAST", "wpndatabase.db not found; Toast listener disabled");
        unsafe { CoUninitialize(); }
        return;
    };
    let wal_path = PathBuf::from(format!("{}-wal", db_path.display()));

    while !stop.load(Ordering::Relaxed) && !enabled.load(Ordering::Relaxed) {
        thread::sleep(Duration::from_millis(800));
    }
    if stop.load(Ordering::Relaxed) {
        unsafe { CoUninitialize(); }
        return;
    }

    let Some(sqlite) = WinSqlite::load() else {
        logger::warn("TOAST", "winsqlite3.dll unavailable; Toast listener disabled");
        unsafe { CoUninitialize(); }
        return;
    };

    let mut last_id = sqlite.query_max_id(&db_path).unwrap_or(0);
    let mut last_db_stamp = file_stamp(&db_path);
    let mut last_wal_stamp = file_stamp(&wal_path);
    let mut wechat_audio_was_active = false;
    logger::info("TOAST", &format!("wpndatabase.db listener active (baseline Id={})", last_id));

    while !stop.load(Ordering::Relaxed) {
        if !enabled.load(Ordering::Relaxed) {
            thread::sleep(Duration::from_millis(800));
            continue;
        }

        let cur_db = file_stamp(&db_path);
        let cur_wal = file_stamp(&wal_path);
        if cur_db != last_db_stamp || cur_wal != last_wal_stamp {
            last_db_stamp = cur_db;
            last_wal_stamp = cur_wal;

            let rows = sqlite.query_new_toasts(&db_path, last_id);
            for row in rows {
                if row.id > last_id {
                    last_id = row.id;
                }
                let (mut title, body, avatar_src, avatar_circle, xml_launch, activation_type) =
                    parse_toast_xml(&row.payload);
                if title.is_empty() && body.is_empty() {
                    continue;
                }
                let launch = if !xml_launch.is_empty() {
                    xml_launch
                } else {
                    row.asset_launch_args.clone()
                };
                let (reg_name, reg_icon) = lookup_aumid_registry(&row.primary_id);
                let app_name = friendly_app_name(&row.primary_id, &row.asset_display_name, reg_name.as_deref());
                if title.is_empty() {
                    title = app_name.clone();
                }

                let avatar = avatar_src.as_deref().and_then(decode_local_image);
                let icon_uri = if !row.asset_icon_uri.is_empty() {
                    Some(row.asset_icon_uri.as_str())
                } else {
                    reg_icon.as_deref()
                };
                let app_icon = extract_app_icon_by_aumid(&row.primary_id, icon_uri);

                let time_label = current_hhmm();
                logger::info(
                    "TOAST",
                    &format!(
                        "Id={} app='{}' aumid='{}' title='{}' body='{}' time='{}' act='{}' launch='{}' avatar='{}'(ok={}) app_icon='{}'(ok={})",
                        row.id,
                        app_name,
                        row.primary_id,
                        title,
                        body,
                        time_label,
                        activation_type,
                        launch,
                        avatar_src.as_deref().unwrap_or("-"),
                        avatar.is_some(),
                        icon_uri.unwrap_or("-"),
                        app_icon.is_some(),
                    ),
                );

                let lower_id = row.primary_id.to_ascii_lowercase();
                if lower_id.contains("wechat") || lower_id.contains("weixin") {
                    LAST_WECHAT_TOAST_MS.store(monotonic_ms(), Ordering::Relaxed);
                }
                let notif = ToastNotification {
                    id: row.id as u64,
                    aumid: row.primary_id,
                    launch,
                    activation_type,
                    app_name,
                    title,
                    body,
                    time_label,
                    avatar,
                    avatar_circle,
                    app_icon,
                };
                if let Ok(mut guard) = latest.lock() {
                    *guard = Some(notif);
                }
                post_toast_notify(&notify_hwnd);
            }
        }

        if let Some(exe) = poll_wechat_audio_active() {
            if !wechat_audio_was_active {
                wechat_audio_was_active = true;
                if wechat_exe_for_hwnd(unsafe { GetForegroundWindow() }).is_none() {
                    emit_wechat_toast(&latest, &notify_hwnd, exe);
                }
            }
        } else {
            wechat_audio_was_active = false;
        }

        thread::sleep(Duration::from_millis(300));
    }

    unsafe {
        CoUninitialize();
    }
}

fn looks_like_protocol_uri(s: &str) -> bool {
    let t = s.trim();
    if t.contains("://") {
        return true;
    }
    let lower = t.to_ascii_lowercase();
    lower.starts_with("ms-settings:")
        || lower.starts_with("ms-windows-store:")
        || lower.starts_with("mailto:")
        || lower.starts_with("tel:")
}

#[repr(C)]
struct NotificationUserInputData { key: PCWSTR, value: PCWSTR }

#[windows::core::interface("53E31837-6600-4A81-9395-75CFFE746F94")]
unsafe trait INotificationActivationCallback: windows::core::IUnknown {
    fn activate(&self, aumid: PCWSTR, args: PCWSTR, data: *const NotificationUserInputData, count: u32) -> HRESULT;
}

const APPUSERMODEL_PROPSTORE_MAGIC: [u8; 20] = [
    0x31, 0x53, 0x50, 0x53, 0x55, 0x28, 0x4C, 0x9F, 0x79, 0x9F,
    0x39, 0x4B, 0xA8, 0xD0, 0xE1, 0xD4, 0x2D, 0xE1, 0xD5, 0xF3,
];

fn parse_guid_str(raw: &str) -> Option<GUID> {
    let s = raw.trim().trim_start_matches('{').trim_end_matches('}').trim();
    let b = s.as_bytes();
    if b.len() != 36 || !s.is_ascii() || b[8] != b'-' || b[13] != b'-' || b[18] != b'-' || b[23] != b'-' { return None; }
    let mut d4 = [0u8; 8];
    d4[0..2].copy_from_slice(&u16::from_str_radix(&s[19..23], 16).ok()?.to_be_bytes());
    d4[2..8].copy_from_slice(&u64::from_str_radix(&s[24..36], 16).ok()?.to_be_bytes()[2..8]);
    let g = GUID::from_values(u32::from_str_radix(&s[0..8], 16).ok()?, u16::from_str_radix(&s[9..13], 16).ok()?, u16::from_str_radix(&s[14..18], 16).ok()?, d4);
    (g != GUID::zeroed()).then_some(g)
}

fn utf16le_eq_aumid(raw: &[u8], target: &str) -> bool {
    let norm = |c: u16| match c { 92 => 47, 65..=90 => c + 32, _ => c };
    raw.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).take_while(|&u| u != 0).map(norm)
        .eq(target.trim().encode_utf16().map(norm))
}

fn parse_lnk_propstore_slice(buf: &[u8], target_aumid: &str) -> Option<GUID> {
    if buf.len() < 24 { return None; }
    let u32_le = |s: &[u8]| u32::from_le_bytes([s[0], s[1], s[2], s[3]]);
    let mut from = 4usize;
    while let Some(rel) = buf[from..].windows(20).position(|w| w == APPUSERMODEL_PROPSTORE_MAGIC) {
        let pos = from + rel;
        let end = (pos - 4).saturating_add(u32_le(&buf[pos - 4..pos]) as usize).min(buf.len());
        let (mut cur, mut matched, mut clsid) = (pos + 20, false, None);
        while cur + 13 <= end {
            let sz = u32_le(&buf[cur..cur + 4]) as usize;
            if sz < 13 || cur + sz > end { break; }
            let (pid, vt, val) = (u32_le(&buf[cur + 4..cur + 8]), u16::from_le_bytes([buf[cur + 9], buf[cur + 10]]), &buf[cur + 13..cur + sz]);
            if pid == 5 && vt == 31 && val.len() >= 4 {
                let n = (u32_le(&val[0..4]) as usize).saturating_mul(2);
                matched = val.len() >= 4 + n && utf16le_eq_aumid(&val[4..4 + n], target_aumid);
            } else if pid == 26 && vt == 72 && val.len() >= 16 {
                let g = GUID::from_values(u32_le(&val[0..4]), u16::from_le_bytes([val[4], val[5]]), u16::from_le_bytes([val[6], val[7]]), val[8..16].try_into().ok()?);
                if g != GUID::zeroed() { clsid = Some(g); }
            } else if pid == 26 && vt == 31 && val.len() >= 4 {
                let (mut ascii, mut len) = ([0u8; 40], 0);
                for c in val[4..].chunks_exact(2).take(40) {
                    let u = u16::from_le_bytes([c[0], c[1]]);
                    if u == 0 || u > 127 { break; }
                    ascii[len] = u as u8; len += 1;
                }
                clsid = std::str::from_utf8(&ascii[..len]).ok().and_then(parse_guid_str);
            }
            cur += sz;
        }
        if matched && clsid.is_some() { return clsid; }
        from = pos + 20;
    }
    None
}

#[cfg(test)]
fn parse_lnk_toast_activator(buf: &[u8], target_aumid: &str) -> Option<GUID> {
    if buf.len() < 76 || buf[0..4] != [0x4C, 0x00, 0x00, 0x00] { return None; }
    parse_lnk_propstore_slice(buf, target_aumid)
}

fn read_exact_up_to(reader: &mut impl Read, buf: &mut [u8]) -> usize {
    let mut n = 0;
    while n < buf.len() {
        match reader.read(&mut buf[n..]) {
            Ok(0) => break,
            Ok(k) => n += k,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => break,
        }
    }
    n
}

fn read_lnk_toast_activator(reader: &mut (impl Read + Seek), buf: &mut [u8; 8192], target_aumid: &str) -> Option<GUID> {
    let n = read_exact_up_to(reader, buf);
    if n < 76 || buf[0..4] != [0x4C, 0x00, 0x00, 0x00] {
        return None;
    }
    if let Some(g) = parse_lnk_propstore_slice(&buf[..n], target_aumid) {
        return Some(g);
    }
    if n == buf.len() {
        if let Ok(file_len) = reader.seek(SeekFrom::End(0)) {
            if file_len > buf.len() as u64
                && reader.seek(SeekFrom::End(-(buf.len() as i64))).is_ok()
            {
                let tail_n = read_exact_up_to(reader, buf);
                return parse_lnk_propstore_slice(&buf[..tail_n], target_aumid);
            }
        }
    }
    None
}

fn scan_start_menu_dir(dir: &Path, aumid: &str, buf: &mut [u8; 8192], depth: u8) -> Option<GUID> {
    if depth == 0 { return None; }
    for entry in std::fs::read_dir(dir).ok()?.flatten() {
        let Ok(ft) = entry.file_type() else { continue };
        if ft.is_symlink() { continue; }
        let path = entry.path();
        if ft.is_dir() {
            if let Some(g) = scan_start_menu_dir(&path, aumid, buf, depth - 1) { return Some(g); }
        } else if ft.is_file() && path.extension().and_then(|e| e.to_str()).is_some_and(|e| e.eq_ignore_ascii_case("lnk")) {
            let Ok(mut f) = std::fs::File::open(&path) else { continue };
            if let Some(g) = read_lnk_toast_activator(&mut f, buf, aumid) { return Some(g); }
        }
    }
    None
}

const CUSTOM_ACTIVATOR_CACHE_CAP: usize = 16;

/// 仅缓存命中的 CustomActivator GUID（不缓存 None），避免新注册或修复后的应用永久失效
struct CustomActivatorCache {
    entries: Vec<(String, GUID)>,
}

impl CustomActivatorCache {
    const fn new() -> Self {
        Self {
            entries: Vec::new(),
        }
    }

    fn get(&mut self, key: &str) -> Option<GUID> {
        let pos = self.entries.iter().position(|(k, _)| k == key)?;
        let entry = self.entries.remove(pos);
        let val = entry.1;
        self.entries.push(entry);
        Some(val)
    }

    fn put(&mut self, key: String, val: GUID) {
        if let Some(pos) = self.entries.iter().position(|(k, _)| k == &key) {
            self.entries.remove(pos);
        } else if self.entries.len() >= CUSTOM_ACTIVATOR_CACHE_CAP {
            self.entries.remove(0);
        }
        self.entries.push((key, val));
    }

    fn invalidate(&mut self, key: &str) {
        if let Some(pos) = self.entries.iter().position(|(k, _)| k == key) {
            self.entries.remove(pos);
        }
    }
}

static CUSTOM_ACTIVATOR_CACHE: Mutex<CustomActivatorCache> =
    Mutex::new(CustomActivatorCache::new());

fn normalize_aumid_cache_key(aumid: &str) -> String {
    aumid
        .trim()
        .chars()
        .map(|c| if c == '\\' { '/' } else { c.to_ascii_lowercase() })
        .collect()
}

fn aumid_registry_candidates(t: &str) -> (Option<String>, Option<String>) {
    let fwd = t.contains('\\').then(|| t.replace('\\', "/"));
    let back = t.contains('/').then(|| t.replace('/', "\\"));
    (fwd, back)
}

fn invalidate_custom_activator_cache(aumid: &str) {
    let key = normalize_aumid_cache_key(aumid);
    if let Ok(mut cache) = CUSTOM_ACTIVATOR_CACHE.lock() {
        cache.invalidate(&key);
    }
}

fn resolve_custom_activator_clsid_uncached(t: &str) -> Option<GUID> {
    let (fwd, back) = aumid_registry_candidates(t);
    for cand in std::iter::once(t).chain(fwd.as_deref()).chain(back.as_deref()) {
        let key = format!("Software\\Classes\\AppUserModelId\\{}", cand);
        let raw = read_registry_string(HKEY_CURRENT_USER, &key, "CustomActivator")
            .or_else(|| read_registry_string(HKEY_LOCAL_MACHINE, &key, "CustomActivator"));
        if let Some(g) = raw.as_deref().and_then(parse_guid_str) { return Some(g); }
    }
    let mut buf = [0u8; 8192];
    ["APPDATA", "ProgramData"].into_iter().find_map(|k| {
        let dir = PathBuf::from(std::env::var(k).ok()?).join("Microsoft\\Windows\\Start Menu\\Programs");
        dir.is_dir().then(|| scan_start_menu_dir(&dir, t, &mut buf, 4)).flatten()
    })
}

fn resolve_custom_activator_clsid(aumid: &str) -> Option<GUID> {
    let t = aumid.trim();
    if t.is_empty() { return None; }
    let key = normalize_aumid_cache_key(t);
    if let Ok(mut cache) = CUSTOM_ACTIVATOR_CACHE.lock() {
        if let Some(hit) = cache.get(&key) {
            return Some(hit);
        }
    }
    let resolved = resolve_custom_activator_clsid_uncached(t)?;
    if let Ok(mut cache) = CUSTOM_ACTIVATOR_CACHE.lock() {
        cache.put(key, resolved);
    }
    Some(resolved)
}

#[inline]
fn should_try_custom_activator(aumid: &str, launch: &str, act_type: &str) -> bool {
    !aumid.is_empty() && !launch.is_empty() && !act_type.eq_ignore_ascii_case("system")
}

unsafe fn try_activate_custom_activator(clsid: &GUID, aumid: &str, launch: &str, app_name: &str) -> bool {
    let _ = AllowSetForegroundWindow(ASFW_ANY);
    let Ok(cb) = CoCreateInstance::<_, INotificationActivationCallback>(clsid, None, CLSCTX_LOCAL_SERVER) else {
        return false;
    };
    let (aumid_w, args_w) = (windows::core::HSTRING::from(aumid), windows::core::HSTRING::from(launch));
    let empty = NotificationUserInputData { key: PCWSTR::null(), value: PCWSTR::null() };
    let hr = cb.activate(PCWSTR(aumid_w.as_ptr()), PCWSTR(args_w.as_ptr()), &empty, 0);
    if hr.is_ok() {
        logger::info("TOAST", &format!("Activated CustomActivator {:?} for '{}'", clsid, app_name));
        true
    } else {
        logger::warn("TOAST", &format!("CustomActivator failed for '{}' ({:?}): 0x{:08X}", app_name, clsid, hr.0 as u32));
        false
    }
}

pub fn activate_toast(notif: &ToastNotification) {
    logger::info(
        "TOAST",
        &format!(
            "Clicked toast app='{}' aumid='{}' act='{}' launch='{}'",
            notif.app_name, notif.aumid, notif.activation_type, notif.launch
        ),
    );
    activate_aumid(
        &notif.aumid,
        &notif.launch,
        &notif.activation_type,
        &notif.app_name,
    );
}

fn activate_aumid_sync(aumid: &str, launch: &str, activation_type: &str, app_name: &str) {
    let aumid = aumid.trim();
    let launch = launch.trim();
    let act_type = activation_type.trim();

    if aumid.is_empty() && launch.is_empty() {
        return;
    }

    let _com = ComGuard::init(COINIT_APARTMENTTHREADED);

    unsafe {
        if aumid == WECHAT_AUMID {
            activate_wechat_window(launch);
            return;
        }

        if !launch.is_empty()
            && (act_type.eq_ignore_ascii_case("protocol") || looks_like_protocol_uri(launch))
        {
            let wide = windows::core::HSTRING::from(launch);
            let res = ShellExecuteW(None, windows::core::w!("open"), &wide, None, None, SW_SHOWNORMAL);
            if res.0 as isize > 32 {
                logger::info(
                    "TOAST",
                    &format!(
                        "Activated protocol for '{}' -> {}",
                        app_name,
                        launch
                    ),
                );
                return;
            }
        }

        if should_try_custom_activator(aumid, launch, act_type) {
            if let Some(clsid) = resolve_custom_activator_clsid(aumid) {
                if try_activate_custom_activator(&clsid, aumid, launch, app_name) {
                    return;
                }
                // 任意失败均失效缓存并重查一次，仅在 CLSID 更新时重试
                invalidate_custom_activator_cache(aumid);
                if let Some(fresh) = resolve_custom_activator_clsid(aumid).filter(|g| *g != clsid) {
                    if try_activate_custom_activator(&fresh, aumid, launch, app_name) {
                        return;
                    }
                }
            }
        }

        if !aumid.is_empty() {
            let _ = AllowSetForegroundWindow(ASFW_ANY);
            if let Ok(mgr) = CoCreateInstance::<_, IApplicationActivationManager>(
                &ApplicationActivationManager,
                None,
                CLSCTX_LOCAL_SERVER,
            ) {
                let aumid_w = windows::core::HSTRING::from(aumid);
                let args_w = windows::core::HSTRING::from(launch);
                match mgr.ActivateApplication(&aumid_w, &args_w, AO_NONE) {
                    Ok(pid) => {
                        logger::info(
                            "TOAST",
                            &format!("Activated AUMID '{}' for '{}' (pid={})", aumid, app_name, pid),
                        );
                        return;
                    }
                    Err(err) => {
                        logger::warn(
                            "TOAST",
                            &format!("ActivateApplication failed for '{}': {:?}", aumid, err),
                        );
                    }
                }
            }

            let target = if Path::new(aumid).is_file() {
                aumid.to_string()
            } else {
                format!("shell:AppsFolder\\{}", aumid)
            };
            let target_w = windows::core::HSTRING::from(target.as_str());
            let args_w = windows::core::HSTRING::from(launch);
            let params = if launch.is_empty() {
                windows::core::PCWSTR::null()
            } else {
                windows::core::PCWSTR(args_w.as_ptr())
            };
            let res = ShellExecuteW(None, windows::core::w!("open"), &target_w, params, None, SW_SHOWNORMAL);
            logger::info(
                "TOAST",
                &format!("ShellExecute fallback for '{}' -> {} (rc={})", app_name, target, res.0 as isize),
            );
        }
    }
}

pub fn activate_aumid(aumid: &str, launch: &str, activation_type: &str, app_name: &str) {
    let aumid = aumid.trim().to_string();
    let launch = launch.trim().to_string();
    let act_type = activation_type.trim().to_string();
    let app_name = app_name.to_string();

    if aumid.is_empty() && launch.is_empty() {
        return;
    }

    let Some(in_flight) = AtomicFlagGuard::try_acquire(&AUMID_ACTIVATE_IN_FLIGHT) else {
        return;
    };

    unsafe { let _ = AllowSetForegroundWindow(ASFW_ANY); }

    let _ = thread::Builder::new()
        .name("wacisland-activate".into())
        .stack_size(ACTIVATE_THREAD_STACK_BYTES)
        .spawn(move || {
            let _guard = in_flight;
            activate_aumid_sync(&aumid, &launch, &act_type, &app_name);
        });
}

#[derive(Clone, Debug)]
struct BrowserWindow {
    hwnd: HWND,
    title: String,
    is_iconic: bool,
    title_score: u32,
}

const AUDIO_ONLY_SCORE: u32 = 20;
const TOP_TAB_STRIP_BONUS: u32 = 25;
const TEXT_MATCH_MIN_SCORE: u32 = 50;
const SATISFACTORY_TAB_SCORE: u32 = 700;

const AUDIO_PLAYING_BADGES: &[&str] = &[
    "正在播放音訊",
    "正在播放音频",
    "正在播放声音",
    "聲音播放中",
    "audio playing",
    "playing audio",
    "音声を再生中",
    "音声再生中",
    "오디오 재생 중",
];

fn has_word_token(text: &str, needle: &str) -> bool {
    text.split(|c: char| !c.is_ascii_alphanumeric())
        .any(|tok| tok.eq_ignore_ascii_case(needle))
}

fn matches_exe_or_exact_lower(lower: &str, exact_name: &str, exe_name: &str) -> bool {
    let trimmed = lower.trim_matches('"');
    if trimmed.is_empty() {
        return false;
    }
    let tail = trimmed.rsplit(['\\', '/', '!']).next().unwrap_or(trimmed);
    tail == exe_name || tail == exact_name
}

fn resolve_browser_exe(aumid: &str, source_app: &str) -> Option<&'static str> {
    struct BrowserRule {
        exe: &'static str,
        exact: &'static [&'static str],
        word: Option<&'static str>,
        contains: &'static [&'static str],
    }

    const RULES: &[BrowserRule] = &[
        BrowserRule { exe: "chrome.exe", exact: &["chrome"], word: Some("chrome"), contains: &[] },
        BrowserRule {
            exe: "msedge.exe",
            exact: &["msedge", "edge"],
            word: Some("edge"),
            contains: &["msedge", "microsoft edge"],
        },
        BrowserRule { exe: "brave.exe", exact: &["brave"], word: Some("brave"), contains: &["bravesoftware"] },
        BrowserRule { exe: "firefox.exe", exact: &["firefox"], word: None, contains: &["firefox"] },
        BrowserRule { exe: "vivaldi.exe", exact: &["vivaldi"], word: Some("vivaldi"), contains: &[] },
        BrowserRule { exe: "opera.exe", exact: &["opera"], word: Some("opera"), contains: &[] },
        BrowserRule {
            exe: "arc.exe",
            exact: &["arc", "arc browser"],
            word: None,
            contains: &["thebrowsercompany.arc"],
        },
        BrowserRule {
            exe: "zen.exe",
            exact: &["zen", "zen browser"],
            word: None,
            contains: &["zen-browser", "zenbrowser", "zen.browser"],
        },
    ];

    let aumid_lower = aumid.trim().to_ascii_lowercase();
    let src_lower = source_app.trim().to_ascii_lowercase();
    let inputs = [aumid_lower.as_str(), src_lower.as_str()];

    RULES.iter().find_map(|r| {
        let matched = inputs.iter().any(|s| {
            r.exact.iter().any(|&ex| matches_exe_or_exact_lower(s, ex, r.exe))
                || r.word.is_some_and(|w| has_word_token(s, w))
                || r.contains.iter().any(|&sub| s.contains(sub))
        });
        matched.then_some(r.exe)
    })
}

fn strip_leading_unread_count(s: &str) -> &str {
    for (open, close) in [('(', ')'), ('（', '）')] {
        if let Some(after_open) = s.strip_prefix(open) {
            if let Some(end) = after_open.find(close) {
                let inside = &after_open[..end];
                if !inside.is_empty() && inside.chars().all(|c| c.is_ascii_digit() || c == '+') {
                    return after_open[end + close.len_utf8()..].trim_start();
                }
            }
        }
    }
    s
}

fn split_parenthesized_alias(s: &str) -> Option<(&str, &str)> {
    for (open, close) in [('(', ')'), ('（', '）')] {
        if let Some((head, tail)) = s.split_once(open) {
            let inner = tail.split_once(close).map_or(tail, |(inside, _)| inside);
            return Some((head.trim(), inner.trim()));
        }
    }
    None
}

fn is_zero_width_char(c: char) -> bool {
    matches!(c, '\u{200b}' | '\u{200c}' | '\u{200d}' | '\u{feff}')
}

fn contains_ascii_word_phrase(hay: &str, needle: &str) -> bool {
    if needle.is_empty() {
        return false;
    }
    let bytes = hay.as_bytes();
    for (idx, _) in hay.match_indices(needle) {
        let before_ok = idx == 0 || !bytes[idx - 1].is_ascii_alphanumeric();
        let end = idx + needle.len();
        let after_ok = end == bytes.len() || !bytes[end].is_ascii_alphanumeric();
        if before_ok && after_ok {
            return true;
        }
    }
    false
}

fn split_media_title_segments(title_norm: &str) -> Vec<&str> {
    let mut segs = Vec::new();
    let mut start = 0usize;
    let mut iter = title_norm.char_indices().peekable();
    while let Some((idx, ch)) = iter.next() {
        if matches!(ch, '|' | '｜' | '—') {
            let s = title_norm[start..idx].trim();
            if !s.is_empty() {
                segs.push(s);
            }
            start = idx + ch.len_utf8();
        } else if ch == ' ' && title_norm[idx..].starts_with(" - ") {
            // 仅按带空格的 " - " 切分，避免把 "Lo-Fi"/"Re-Zero"/"In-Game" 词内连字符切碎
            let s = title_norm[start..idx].trim();
            if !s.is_empty() {
                segs.push(s);
            }
            start = idx + 3;
            iter.next();
            iter.next();
        }
    }
    let tail = title_norm[start..].trim();
    if !tail.is_empty() {
        segs.push(tail);
    }
    segs
}

fn normalize_media_match_text_with_audio(text: &str) -> (String, bool) {
    // 过滤 Edge 等浏览器标题中的零宽空白字符，避免后缀剥除失效
    let cleaned: String = text.chars().filter(|&c| !is_zero_width_char(c)).collect();
    let mut s = strip_leading_unread_count(cleaned.trim()).to_ascii_lowercase();
    const SUFFIX_TOKENS: &[&str] = &[
        " - google chrome",
        " - microsoft edge",
        " - brave",
        " - mozilla firefox",
        " - vivaldi",
        " - opera",
        " - arc",
        " - zen browser",
        " - youtube",
        " - twitch",
    ];
    for tok in SUFFIX_TOKENS {
        if s.contains(tok) {
            s = s.replace(tok, " ");
        }
    }
    let mut has_audio = false;
    for badge in AUDIO_PLAYING_BADGES {
        if s.contains(badge) {
            has_audio = true;
            s = s.replace(badge, " ");
        }
    }
    let mut out = String::with_capacity(s.len());
    let mut prev_dash = false;
    for word in s.split_whitespace() {
        if word == "-" {
            if out.is_empty() || prev_dash {
                continue;
            }
            out.push_str(" -");
            prev_dash = true;
            continue;
        }
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(word);
        prev_dash = false;
    }
    if prev_dash && out.ends_with(" -") {
        out.truncate(out.len() - 2);
    }
    (out, has_audio)
}

struct MediaMatchQuery {
    title_norm: String,
    title_chars: usize,
    artist_norm: String,
    artist_chars: usize,
}

impl MediaMatchQuery {
    fn new(title: &str, artist: &str) -> Self {
        let (title_norm, _) = normalize_media_match_text_with_audio(title);
        let (artist_norm, _) = normalize_media_match_text_with_audio(artist);
        let title_chars = title_norm.chars().count();
        let artist_chars = artist_norm.chars().count();
        Self {
            title_norm,
            title_chars,
            artist_norm,
            artist_chars,
        }
    }

    fn score(&self, candidate: &str) -> u32 {
        let (cand_norm, has_audio) = normalize_media_match_text_with_audio(candidate);

        let mut text_score = 0u32;
        let cand_chars = cand_norm.chars().count();

        if cand_chars >= 2 && self.title_chars >= 2 {
            if cand_norm.contains(&self.title_norm) {
                text_score += 200 + (self.title_chars.min(60) as u32);
            } else if cand_chars >= 4
                && cand_chars.saturating_mul(5) >= self.title_chars.saturating_mul(2)
                && self.title_norm.contains(&cand_norm)
            {
                text_score += 150;
            } else {
                let mut seg_hits = 0u32;
                for seg_t in split_media_title_segments(&self.title_norm) {
                    let matched = if seg_t.is_ascii() {
                        seg_t.len() >= 4 && contains_ascii_word_phrase(&cand_norm, seg_t)
                    } else {
                        seg_t.chars().count() >= 2 && cand_norm.contains(seg_t)
                    };
                    if matched {
                        text_score += if seg_hits == 0 { 110 } else { 20 };
                        seg_hits += 1;
                    }
                }
            }
        }

        if self.artist_chars >= 2 && cand_chars >= 2 {
            if cand_norm.contains(&self.artist_norm) {
                text_score += 65;
            } else if let Some((head_t, tail_t)) = split_parenthesized_alias(&self.artist_norm) {
                if head_t.chars().count() >= 2 && cand_norm.contains(head_t) {
                    text_score += 50;
                }
                if tail_t.chars().count() >= 2 && cand_norm.contains(tail_t) {
                    text_score += 50;
                }
            }
        }

        if has_audio {
            if text_score > 0 {
                text_score + 500
            } else {
                AUDIO_ONLY_SCORE
            }
        } else {
            text_score
        }
    }
}

#[cfg(test)]
fn score_tab_or_title(candidate: &str, title: &str, artist: &str) -> u32 {
    MediaMatchQuery::new(title, artist).score(candidate)
}

unsafe fn window_matches_exe(hwnd: HWND, target: &str) -> bool {
    let mut pid = 0u32;
    GetWindowThreadProcessId(hwnd, Some(&mut pid));
    if pid == 0 {
        return false;
    }
    let Ok(handle) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
        return false;
    };
    let mut buf = [0u16; 512];
    let mut len = buf.len() as u32;
    let ok = QueryFullProcessImageNameW(
        handle,
        PROCESS_NAME_FORMAT(0),
        windows::core::PWSTR(buf.as_mut_ptr()),
        &mut len,
    )
    .is_ok();
    let _ = CloseHandle(handle);
    if !ok || len == 0 {
        return false;
    }
    let slice = &buf[..len as usize];
    let start = slice
        .iter()
        .rposition(|&c| c == b'\\' as u16 || c == b'/' as u16)
        .map_or(0, |i| i + 1);
    let name = &slice[start..];
    let tb = target.as_bytes();
    name.len() == tb.len()
        && name
            .iter()
            .zip(tb.iter())
            .all(|(&w, &b)| w <= 0x7F && (w as u8).eq_ignore_ascii_case(&b))
}

unsafe fn window_title_string(hwnd: HWND) -> String {
    let len = GetWindowTextLengthW(hwnd);
    if len <= 0 {
        return String::new();
    }
    let mut buf = vec![0u16; (len as usize) + 1];
    let copied = GetWindowTextW(hwnd, &mut buf);
    if copied <= 0 {
        return String::new();
    }
    String::from_utf16_lossy(&buf[..copied as usize])
}

struct EnumBrowserCtx {
    exe_name: &'static str,
    out: Vec<BrowserWindow>,
}

unsafe extern "system" fn enum_browser_windows_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
    let ctx = &mut *(lparam.0 as *mut EnumBrowserCtx);
    if !IsWindowVisible(hwnd).as_bool() {
        return BOOL(1);
    }
    if GetWindow(hwnd, GW_OWNER).is_ok_and(|owner| !owner.is_invalid()) {
        return BOOL(1);
    }
    let ex = GetWindowLongW(hwnd, GWL_EXSTYLE) as u32;
    if (ex & WS_EX_TOOLWINDOW.0) != 0 {
        return BOOL(1);
    }
    if window_matches_exe(hwnd, ctx.exe_name) {
        ctx.out.push(BrowserWindow {
            hwnd,
            title: window_title_string(hwnd),
            is_iconic: IsIconic(hwnd).as_bool(),
            title_score: 0,
        });
    }
    BOOL(1)
}

unsafe fn enumerate_browser_windows(exe_name: &'static str) -> Vec<BrowserWindow> {
    let mut ctx = EnumBrowserCtx {
        exe_name,
        out: Vec::new(),
    };
    let _ = EnumWindows(
        Some(enum_browser_windows_proc),
        LPARAM(&mut ctx as *mut _ as isize),
    );
    ctx.out
}

unsafe fn bring_window_to_foreground(hwnd: HWND) {
    let _ = AllowSetForegroundWindow(ASFW_ANY);
    if IsIconic(hwnd).as_bool() {
        let _ = ShowWindow(hwnd, SW_RESTORE);
    }
    let fg = GetForegroundWindow();
    let fg_tid = if !fg.is_invalid() {
        GetWindowThreadProcessId(fg, None)
    } else {
        0
    };
    let target_tid = GetWindowThreadProcessId(hwnd, None);
    let self_tid = GetCurrentThreadId();
    let attached_fg = fg_tid != 0 && fg_tid != self_tid && AttachThreadInput(self_tid, fg_tid, true).as_bool();
    let attached_target =
        target_tid != 0 && target_tid != self_tid && target_tid != fg_tid && AttachThreadInput(self_tid, target_tid, true).as_bool();

    let _ = BringWindowToTop(hwnd);
    let _ = SetForegroundWindow(hwnd);

    if attached_target {
        let _ = AttachThreadInput(self_tid, target_tid, false);
    }
    if attached_fg {
        let _ = AttachThreadInput(self_tid, fg_tid, false);
    }
}

unsafe fn select_tab_element(el: &IUIAutomationElement) -> (&'static str, bool) {
    if let Ok(sel) =
        el.GetCurrentPatternAs::<IUIAutomationSelectionItemPattern>(UIA_SelectionItemPatternId)
    {
        if sel.CurrentIsSelected().is_ok_and(|b| b.as_bool()) {
            return ("already_selected", true);
        }
        if sel.Select().is_ok() && sel.CurrentIsSelected().is_ok_and(|b| b.as_bool()) {
            return ("selection_item", true);
        }
    }
    if let Ok(leg) = el
        .GetCurrentPatternAs::<IUIAutomationLegacyIAccessiblePattern>(UIA_LegacyIAccessiblePatternId)
    {
        if leg.DoDefaultAction().is_ok() {
            return ("legacy_default_action", true);
        }
    }
    if let Ok(inv) = el.GetCurrentPatternAs::<IUIAutomationInvokePattern>(UIA_InvokePatternId) {
        if inv.Invoke().is_ok() {
            return ("invoke", true);
        }
    }
    ("none", false)
}

fn top_tab_band_px_for_dpi(dpi: u32) -> i32 {
    let effective_dpi = if dpi == 0 { 96 } else { dpi };
    ((140i64 * effective_dpi as i64) / 96).max(140) as i32
}

fn is_valid_top_tab_rect(r: RECT, win_top: i32, top_band_px: i32) -> bool {
    r.right > r.left
        && r.bottom > r.top
        && r.top >= win_top - 16
        && r.top <= win_top + top_band_px
}

fn should_prefer_iconic_window(visible_best_score: Option<u32>, best_iconic_title_score: u32) -> bool {
    let visible_has_text_match =
        visible_best_score.is_some_and(|s| s >= TEXT_MATCH_MIN_SCORE);
    !visible_has_text_match && best_iconic_title_score >= TEXT_MATCH_MIN_SCORE
}

unsafe fn evaluate_tab_element(
    el: IUIAutomationElement,
    win_top: Option<i32>,
    top_band_px: i32,
    query: &MediaMatchQuery,
    scanned: &mut usize,
    best: &mut Option<(IUIAutomationElement, String, u32)>,
) {
    *scanned += 1;
    let Ok(bname) = el.CurrentName() else {
        return;
    };
    let name = bname.to_string();
    let mut score = query.score(&name);
    if score > 0 {
        if let Some(top_y) = win_top {
            if let Ok(r) = el.CurrentBoundingRectangle() {
                if is_valid_top_tab_rect(r, top_y, top_band_px) {
                    score += TOP_TAB_STRIP_BONUS;
                }
            }
        }
        if best.as_ref().is_none_or(|(_, _, bs)| score > *bs) {
            *best = Some((el, name, score));
        }
    }
}

unsafe fn create_uia_client() -> Option<IUIAutomation> {
    if let Ok(uia6) =
        CoCreateInstance::<_, IUIAutomation6>(&CUIAutomation8, None, CLSCTX_INPROC_SERVER)
    {
        if let Ok(uia2) = uia6.cast::<IUIAutomation2>() {
            let _ = uia2.SetTransactionTimeout(1500);
            let _ = uia2.SetConnectionTimeout(1500);
        }
        if let Ok(base) = uia6.cast::<IUIAutomation>() {
            return Some(base);
        }
    }
    CoCreateInstance::<_, IUIAutomation>(&CUIAutomation, None, CLSCTX_INPROC_SERVER).ok()
}

unsafe fn find_best_tab_in_window(
    uia: &IUIAutomation,
    hwnd: HWND,
    query: &MediaMatchQuery,
    total_deadline: Instant,
) -> (usize, Option<(IUIAutomationElement, String, u32)>) {
    const MAX_WALK_DEPTH: usize = 10;
    const MAX_VISITED_NODES: usize = 320;
    const MAX_CHILDREN_PER_NODE: usize = 64;
    const WALK_TIME_BUDGET: Duration = Duration::from_millis(600);

    let now = Instant::now();
    if now >= total_deadline {
        return (0, None);
    }
    let walk_deadline = (now + WALK_TIME_BUDGET).min(total_deadline);

    let Ok(root) = uia.ElementFromHandle(hwnd) else {
        return (0, None);
    };
    let mut win_rect = RECT::default();
    let win_top = GetWindowRect(hwnd, &mut win_rect)
        .is_ok()
        .then_some(win_rect.top);
    let top_band_px = top_tab_band_px_for_dpi(GetDpiForWindow(hwnd));

    let Ok(tab_item_cond) = uia.CreatePropertyCondition(
        UIA_ControlTypePropertyId,
        &VARIANT::from(UIA_TabItemControlTypeId.0),
    ) else {
        return (0, None);
    };

    let Ok(walker) = uia.ControlViewWalker() else {
        return (0, None);
    };

    let mut scanned = 0usize;
    let mut best: Option<(IUIAutomationElement, String, u32)> = None;
    let mut queue: VecDeque<(IUIAutomationElement, usize)> = VecDeque::with_capacity(32);
    queue.push_back((root, 0));

    let mut visited = 0usize;

    while let Some((node, depth)) = queue.pop_front() {
        if visited >= MAX_VISITED_NODES || Instant::now() >= walk_deadline {
            break;
        }
        visited += 1;

        if depth > 0 {
            if let Ok(ctrl_type) = node.CurrentControlType() {
                if ctrl_type == UIA_DocumentControlTypeId {
                    continue;
                }
                if ctrl_type == UIA_TabControlTypeId {
                    if let Ok(items) = node.FindAll(TreeScope_Descendants, &tab_item_cond) {
                        let len = items.Length().unwrap_or(0).max(0);
                        for i in 0..len {
                            if Instant::now() >= walk_deadline {
                                break;
                            }
                            if let Ok(el) = items.GetElement(i) {
                                evaluate_tab_element(el, win_top, top_band_px, query, &mut scanned, &mut best);
                                if best.as_ref().is_some_and(|(_, _, s)| *s >= SATISFACTORY_TAB_SCORE) {
                                    return (scanned, best);
                                }
                            }
                        }
                    }
                    continue;
                }
                if ctrl_type == UIA_TabItemControlTypeId {
                    evaluate_tab_element(node, win_top, top_band_px, query, &mut scanned, &mut best);
                    if best.as_ref().is_some_and(|(_, _, s)| *s >= SATISFACTORY_TAB_SCORE) {
                        return (scanned, best);
                    }
                    continue;
                }
            }
        }

        if depth >= MAX_WALK_DEPTH {
            continue;
        }

        let mut child_opt = walker.GetFirstChildElement(&node).ok();
        let mut enqueued_here = 0usize;
        while let Some(child) = child_opt {
            if enqueued_here >= MAX_CHILDREN_PER_NODE
                || visited + queue.len() >= MAX_VISITED_NODES
                || Instant::now() >= walk_deadline
            {
                break;
            }
            let next = walker.GetNextSiblingElement(&child).ok();
            queue.push_back((child, depth + 1));
            enqueued_here += 1;
            child_opt = next;
        }
    }

    (scanned, best)
}

struct TabFocusCtx<'a> {
    action: &'a str,
    source_app: &'a str,
    win_count: usize,
    total_tabs_scanned: usize,
    tab_name: &'a str,
    score: u32,
}

fn should_select_restored_tab(tab_score: u32, window_title_score: u32) -> bool {
    tab_score >= TEXT_MATCH_MIN_SCORE || window_title_score < TEXT_MATCH_MIN_SCORE
}

unsafe fn focus_and_select_tab(
    hwnd: HWND,
    already_foreground: bool,
    tab_el: &IUIAutomationElement,
    ctx: TabFocusCtx<'_>,
) {
    if !already_foreground {
        bring_window_to_foreground(hwnd);
    }
    let (method, switched) = select_tab_element(tab_el);
    logger::info(
        "UI",
        &format!(
            "{} '{}' (windows={}, tabs_scanned={}, method={}, switched={}, score={}, tab='{}')",
            ctx.action, ctx.source_app, ctx.win_count, ctx.total_tabs_scanned, method, switched, ctx.score, ctx.tab_name
        ),
    );
}

unsafe fn restore_and_find_tab(
    uia: &IUIAutomation,
    hwnd: HWND,
    query: &MediaMatchQuery,
    total_tabs_scanned: &mut usize,
    total_deadline: Instant,
) -> Option<(IUIAutomationElement, String, u32)> {
    bring_window_to_foreground(hwnd);
    thread::sleep(Duration::from_millis(80));
    let (scanned, tab_hit) = find_best_tab_in_window(uia, hwnd, query, total_deadline);
    *total_tabs_scanned += scanned;
    tab_hit
}

pub fn activate_media_source(aumid: &str, source_app: &str, title: &str, artist: &str) {
    let Some(exe_name) = resolve_browser_exe(aumid, source_app) else {
        activate_aumid(aumid, "", "", source_app);
        return;
    };

    let Some(in_flight) = AtomicFlagGuard::try_acquire(&MEDIA_ACTIVATE_IN_FLIGHT) else {
        return;
    };

    // 主线程 spawn 前先授予前台窗口权限，避免后台线程首次调用被系统拒绝
    unsafe { let _ = AllowSetForegroundWindow(ASFW_ANY); }

    let aumid = aumid.trim().to_string();
    let source_app = source_app.to_string();
    let title = title.trim().to_string();
    let artist = artist.trim().to_string();

    let _ = thread::Builder::new()
        .name("wacisland-media-activate".into())
        .stack_size(ACTIVATE_THREAD_STACK_BYTES)
        .spawn(move || {
            let _guard = in_flight;
            unsafe {
                let mem_prio = MEMORY_PRIORITY_INFORMATION {
                    MemoryPriority: MEMORY_PRIORITY_BELOW_NORMAL,
                };
                let _ = SetThreadInformation(
                    GetCurrentThread(),
                    ThreadMemoryPriority,
                    &mem_prio as *const _ as *const c_void,
                    std::mem::size_of::<MEMORY_PRIORITY_INFORMATION>() as u32,
                );
            }

            let mut windows = unsafe { enumerate_browser_windows(exe_name) };
            let win_count = windows.len();
            if windows.is_empty() {
                activate_aumid_sync(&aumid, "", "", &source_app);
                return;
            }

            let query = MediaMatchQuery::new(&title, &artist);
            for w in &mut windows {
                w.title_score = query.score(&w.title);
            }

            if let Some(win) = windows
                .iter()
                .filter(|w| w.title_score >= 200)
                .max_by_key(|w| (w.title_score, u32::from(!w.is_iconic)))
            {
                unsafe { bring_window_to_foreground(win.hwnd) };
                logger::info(
                    "UI",
                    &format!(
                        "Focused existing '{}' active tab without UIA (windows={}, title_score={}, title='{}')",
                        source_app, win_count, win.title_score, win.title
                    ),
                );
                return;
            }

            let _com = ComGuard::init(COINIT_MULTITHREADED);

            unsafe {
                let Some(uia) = create_uia_client() else {
                    if let Some(best_win) = windows
                        .iter()
                        .max_by_key(|w| (w.title_score, u32::from(!w.is_iconic)))
                    {
                        bring_window_to_foreground(best_win.hwnd);
                        logger::info(
                            "UI",
                            &format!("Focused existing '{}' window via Win32 fallback", source_app),
                        );
                    }
                    return;
                };

                let total_deadline = Instant::now() + Duration::from_millis(1500);
                let mut total_tabs_scanned = 0usize;
                let mut visible_best: Option<(HWND, IUIAutomationElement, String, u32)> = None;
                for win in windows.iter().filter(|w| !w.is_iconic) {
                    if Instant::now() >= total_deadline {
                        break;
                    }
                    let (scanned, tab_hit) =
                        find_best_tab_in_window(&uia, win.hwnd, &query, total_deadline);
                    total_tabs_scanned += scanned;
                    if let Some((tab_el, tab_name, score)) = tab_hit {
                        if visible_best.as_ref().is_none_or(|(_, _, _, bs)| score > *bs) {
                            visible_best = Some((win.hwnd, tab_el, tab_name, score));
                        }
                        if score >= SATISFACTORY_TAB_SCORE {
                            break;
                        }
                    }
                }

                if let Some((hwnd, tab_el, tab_name, score)) = visible_best
                    .as_ref()
                    .filter(|(_, _, _, s)| *s >= TEXT_MATCH_MIN_SCORE)
                {
                    focus_and_select_tab(
                        *hwnd,
                        false,
                        tab_el,
                        TabFocusCtx {
                            action: "Focused existing window & tab",
                            source_app: &source_app,
                            win_count,
                            total_tabs_scanned,
                            tab_name,
                            score: *score,
                        },
                    );
                    return;
                }

                if let Some(iconic_win) = windows
                    .iter()
                    .filter(|w| w.is_iconic)
                    .max_by_key(|w| w.title_score)
                    .filter(|w| {
                        should_prefer_iconic_window(visible_best.as_ref().map(|(_, _, _, v)| *v), w.title_score)
                    })
                {
                    if let Some((tab_el, tab_name, score)) = restore_and_find_tab(
                        &uia,
                        iconic_win.hwnd,
                        &query,
                        &mut total_tabs_scanned,
                        total_deadline,
                    )
                    .filter(|(_, _, s)| should_select_restored_tab(*s, iconic_win.title_score))
                    {
                        focus_and_select_tab(
                            iconic_win.hwnd,
                            true,
                            &tab_el,
                            TabFocusCtx {
                                action: "Restored minimized & switched tab",
                                source_app: &source_app,
                                win_count,
                                total_tabs_scanned,
                                tab_name: &tab_name,
                                score,
                            },
                        );
                    } else {
                        logger::info(
                            "UI",
                            &format!(
                                "Restored minimized '{}' window ('{}', windows={}, tabs_scanned={}, title_score={})",
                                source_app, iconic_win.title, win_count, total_tabs_scanned, iconic_win.title_score
                            ),
                        );
                    }
                    return;
                }

                if let Some((hwnd, tab_el, tab_name, score)) = visible_best {
                    focus_and_select_tab(
                        hwnd,
                        false,
                        &tab_el,
                        TabFocusCtx {
                            action: "Focused audio-fallback tab",
                            source_app: &source_app,
                            win_count,
                            total_tabs_scanned,
                            tab_name: &tab_name,
                            score,
                        },
                    );
                    return;
                }

                if let Some(best_win) = windows
                    .iter()
                    .max_by_key(|w| (w.title_score, u32::from(!w.is_iconic)))
                {
                    if best_win.is_iconic {
                        if let Some((tab_el, tab_name, score)) = restore_and_find_tab(
                            &uia,
                            best_win.hwnd,
                            &query,
                            &mut total_tabs_scanned,
                            total_deadline,
                        )
                        .filter(|(_, _, s)| should_select_restored_tab(*s, best_win.title_score))
                        {
                            focus_and_select_tab(
                                best_win.hwnd,
                                true,
                                &tab_el,
                                TabFocusCtx {
                                    action: "Restored & switched tab",
                                    source_app: &source_app,
                                    win_count,
                                    total_tabs_scanned,
                                    tab_name: &tab_name,
                                    score,
                                },
                            );
                            return;
                        }
                    } else {
                        bring_window_to_foreground(best_win.hwnd);
                    }
                    logger::info(
                        "UI",
                        &format!(
                            "Focused existing '{}' window ('{}', windows={}, tabs_scanned={}, title='{}', artist='{}') without opening new window",
                            source_app, best_win.title, win_count, total_tabs_scanned, title, artist
                        ),
                    );
                }
            }
        });
}

const TELEGRAM_IMA: &[u8] = include_bytes!("../assets/telegram_msg_incoming.ima");

pub fn play_toast_sound(sound: ToastSound, volume_percent: u32) {
    if sound == ToastSound::Mute || volume_percent == 0 {
        return;
    }
    let vol = volume_percent.clamp(0, 100);
    let _ = thread::Builder::new()
        .name("wacisland-chime".into())
        .stack_size(128 * 1024)
        .spawn(move || {
            if sound == ToastSound::Telegram {
                if let Some((sample_rate, pcm)) = decode_ima_adpcm(TELEGRAM_IMA, vol as f32 / 100.0) {
                    play_pcm_mono(&pcm, sample_rate);
                    return;
                }
            }
            let gain = (vol as f32 / 100.0) * 0.42;
            let pcm = synthesize_chime_pcm(sound, gain);
            play_pcm_mono(&pcm, 44100);
        });
}

fn decode_ima_adpcm(data: &[u8], gain: f32) -> Option<(u32, Vec<i16>)> {
    const INDEX_TABLE: [i32; 16] = [-1, -1, -1, -1, 2, 4, 6, 8, -1, -1, -1, -1, 2, 4, 6, 8];
    const STEP_TABLE: [i32; 89] = [
        7, 8, 9, 10, 11, 12, 13, 14, 16, 17, 19, 21, 23, 25, 28, 31, 34, 37, 41, 45, 50, 55, 60,
        66, 73, 80, 88, 97, 107, 118, 130, 143, 157, 173, 190, 209, 230, 253, 279, 307, 337, 371,
        408, 449, 494, 544, 598, 658, 724, 796, 876, 963, 1060, 1166, 1282, 1411, 1552, 1707,
        1878, 2066, 2272, 2499, 2749, 3024, 3327, 3660, 4026, 4428, 4871, 5358, 5894, 6484, 7132,
        7845, 8630, 9493, 10442, 11487, 12635, 13899, 15289, 16818, 18500, 20350, 22385, 24623,
        27086, 29794, 32767,
    ];
    if data.len() < 11 {
        return None;
    }
    let sample_rate = u32::from_le_bytes(data[0..4].try_into().ok()?);
    let total_samples = i32::from_le_bytes(data[4..8].try_into().ok()?) as usize;
    let mut predictor = i16::from_le_bytes(data[8..10].try_into().ok()?) as i32;
    let mut index = (data[10] as i32).clamp(0, 88);
    if sample_rate == 0 || total_samples == 0 || total_samples > 220_500 {
        return None;
    }
    let gain = gain.clamp(0.0, 1.0);
    let mut out = Vec::with_capacity(total_samples);
    out.push((predictor as f32 * gain).clamp(-32768.0, 32767.0) as i16);

    for &byte in &data[11..] {
        for shift in [0u8, 4u8] {
            if out.len() >= total_samples {
                break;
            }
            let code = ((byte >> shift) & 0x0F) as usize;
            let step = STEP_TABLE[index as usize];
            let mut diff = step >> 3;
            if (code & 4) != 0 {
                diff += step;
            }
            if (code & 2) != 0 {
                diff += step >> 1;
            }
            if (code & 1) != 0 {
                diff += step >> 2;
            }
            if (code & 8) != 0 {
                predictor -= diff;
            } else {
                predictor += diff;
            }
            predictor = predictor.clamp(-32768, 32767);
            index = (index + INDEX_TABLE[code]).clamp(0, 88);
            out.push((predictor as f32 * gain).clamp(-32768.0, 32767.0) as i16);
        }
    }
    Some((sample_rate, out))
}

fn synthesize_chime_pcm(sound: ToastSound, gain: f32) -> Vec<i16> {
    const SAMPLE_RATE: usize = 44100;
    let duration_ms: usize = match sound {
        ToastSound::Crisp => 180,
        ToastSound::Gentle => 260,
        ToastSound::Telegram | ToastSound::Mute => return Vec::new(),
    };
    let total_samples = SAMPLE_RATE * duration_ms / 1000;
    let mut out = Vec::with_capacity(total_samples);

    for i in 0..total_samples {
        let t = i as f32 / SAMPLE_RATE as f32;
        let sample = match sound {
            ToastSound::Crisp => {
                let env = (t / 0.005).min(1.0) * (-t * 24.0).exp();
                ((2.0 * PI * 987.77 * t).sin() * 0.75 + (2.0 * PI * 1975.53 * t).sin() * 0.25) * env
            }
            ToastSound::Gentle => {
                let env = (t / 0.015).min(1.0) * (-t * 14.0).exp();
                let f = if t < 0.10 { 587.33 } else { 739.99 };
                (2.0 * PI * f * t).sin() * env
            }
            ToastSound::Telegram | ToastSound::Mute => 0.0,
        };
        let v = (sample * gain).clamp(-1.0, 1.0);
        out.push((v * i16::MAX as f32) as i16);
    }
    out
}

fn play_pcm_mono(samples: &[i16], sample_rate: u32) {
    if samples.is_empty() || sample_rate == 0 {
        return;
    }
    unsafe {
        let fmt = WAVEFORMATEX {
            wFormatTag: 1,
            nChannels: 1,
            nSamplesPerSec: sample_rate,
            nAvgBytesPerSec: sample_rate * 2,
            nBlockAlign: 2,
            wBitsPerSample: 16,
            cbSize: 0,
        };
        let mut hwo = HWAVEOUT::default();
        if waveOutOpen(Some(&mut hwo), WAVE_MAPPER, &fmt, 0, 0, CALLBACK_NULL) != 0 {
            return;
        }
        let mut hdr = WAVEHDR {
            lpData: windows::core::PSTR(samples.as_ptr() as *mut u8),
            dwBufferLength: (samples.len() * 2) as u32,
            ..Default::default()
        };
        if waveOutPrepareHeader(hwo, &mut hdr, std::mem::size_of::<WAVEHDR>() as u32) == 0 {
            if waveOutWrite(hwo, &mut hdr, std::mem::size_of::<WAVEHDR>() as u32) == 0 {
                let dur_ms = samples.len() as u64 * 1000 / sample_rate as u64;
                thread::sleep(Duration::from_millis(dur_ms + 20));
                let deadline = Instant::now() + Duration::from_millis(1500);
                let is_done = |h: &WAVEHDR| {
                    std::sync::atomic::compiler_fence(Ordering::Acquire);
                    (std::ptr::addr_of!(h.dwFlags).read_unaligned() & WHDR_DONE) != 0
                };
                while !is_done(&hdr) && Instant::now() < deadline {
                    thread::sleep(Duration::from_millis(15));
                }
                if !is_done(&hdr) {
                    let _ = waveOutReset(hwo);
                }
            }
            let _ = waveOutUnprepareHeader(hwo, &mut hdr, std::mem::size_of::<WAVEHDR>() as u32);
        }
        let _ = waveOutClose(hwo);
    }
}

#[cfg(test)]
mod toast_icon_tests {
    use super::*;

    #[test]
    fn extracts_real_app_icon_without_loading_shell_xaml_or_mci_dlls() {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        }
        let explorer = extract_app_icon_by_aumid(r"C:\Windows\explorer.exe", None);
        assert!(explorer.is_some(), "should extract real icon from explorer.exe");

        let uwp_candidates = [
            "Microsoft.WindowsNotepad_8wekyb3d8bbwe!App",
            "Microsoft.WindowsTerminal_8wekyb3d8bbwe!App",
            "Microsoft.Windows.SecHealthUI_cw5n1h2txyewy!SecHealthUI",
        ];
        let mut extracted_uwp = None;
        for aumid in uwp_candidates {
            if extract_app_icon_by_aumid(aumid, None).is_some() {
                extracted_uwp = Some(aumid);
                break;
            }
        }
        eprintln!("[TEST] UWP app_icon extracted = {:?}", extracted_uwp);
        assert!(
            extracted_uwp.is_some(),
            "should extract at least one UWP/MSIX package icon via kernel32 + AppxManifest.xml"
        );

        let decoded = decode_ima_adpcm(TELEGRAM_IMA, 0.5).expect("should decode TELEGRAM_IMA");
        assert_eq!(decoded.0, 22050);
        assert!(decoded.1.len() > 20_000);

        for forbidden in [
            windows::core::w!("Windows.UI.Xaml.dll"),
            windows::core::w!("StartTileData.dll"),
            windows::core::w!("Windows.StateRepository.dll"),
            windows::core::w!("QUARTZ.dll"),
            windows::core::w!("mfplat.DLL"),
        ] {
            let loaded = unsafe { GetModuleHandleW(forbidden).is_ok() };
            assert!(
                !loaded,
                "forbidden heavy DLL {:?} must NOT be loaded by Toast subsystem",
                forbidden
            );
        }

        unsafe {
            CoUninitialize();
        }
    }

    #[test]
    fn browser_media_source_resolution_and_tab_scoring() {
        assert_eq!(resolve_browser_exe("Chrome", "Chrome"), Some("chrome.exe"));
        assert_eq!(resolve_browser_exe("msedge", "Microsoft Edge"), Some("msedge.exe"));
        assert_eq!(resolve_browser_exe("Edge", "Edge"), Some("msedge.exe"));
        assert_eq!(resolve_browser_exe("cloudmusic.exe", "网易云音乐"), None);

        assert_eq!(resolve_browser_exe("Arc.exe", "Arc"), Some("arc.exe"));
        assert_eq!(
            resolve_browser_exe("TheBrowserCompany.Arc_ttt1ap7aakyb4!Arc", "Arc"),
            Some("arc.exe")
        );
        assert_eq!(resolve_browser_exe("zen.exe", "Zen Browser"), Some("zen.exe"));
        assert_eq!(resolve_browser_exe("StarCraft.exe", "StarCraft II"), None);
        assert_eq!(resolve_browser_exe("SearchHost.exe", "Windows Search"), None);
        assert_eq!(resolve_browser_exe("ArchivePlayer.exe", "Archive"), None);
        assert_eq!(resolve_browser_exe("ZenlessZoneZero.exe", "ZenlessZoneZero"), None);
        assert_eq!(resolve_browser_exe("FrozenPlayer.exe", "Frozen"), None);
        assert_eq!(resolve_browser_exe("RyzenMaster.exe", "AMD Ryzen"), None);

        let title = "【老皮】歐齁";
        let artist = "老皮 (mobilmobil)";
        let s_exact_audio = score_tab_or_title("【老皮】歐齁 - Twitch - 正在播放音訊", title, artist);
        let s_exact_silent = score_tab_or_title("【老皮】歐齁 - Twitch", title, artist);
        let s_audio_only = score_tab_or_title("其他實況 - Twitch - Audio playing", title, artist);
        let s_unrelated = score_tab_or_title("Google 搜尋", title, artist);

        assert!(s_exact_audio > s_exact_silent);
        assert!(s_exact_silent > s_audio_only);
        assert_eq!(s_audio_only, AUDIO_ONLY_SCORE);
        assert!(s_audio_only + TOP_TAB_STRIP_BONUS < TEXT_MATCH_MIN_SCORE);
        assert_eq!(s_unrelated, 0);

        let s_hiyumii = score_tab_or_title("(1) HiYumii - Twitch", "[優米] 小唱歌~~ 12/5", "HiYumii");
        let s_hiyumii_fw =
            score_tab_or_title("（12）HiYumii - Twitch", "[優米] 小唱歌~~ 12/5", "HiYumii");
        let s_baha = score_tab_or_title("巴哈姆特電玩資訊站", "[優米] 小唱歌~~ 12/5", "HiYumii");
        assert!(s_hiyumii >= 65);
        assert_eq!(s_hiyumii_fw, s_hiyumii);
        assert_eq!(s_baha, 0);

        assert!(s_hiyumii > s_audio_only + TOP_TAB_STRIP_BONUS);

        let s_simple = score_tab_or_title(
            "simpleps3 - Twitch - 正在播放音訊",
            "【12/5】今天能不能破完ㄋ",
            "紀秊 (simpleps3)",
        );
        let s_jinian = score_tab_or_title(
            "紀秊 - Twitch",
            "【12/5】今天能不能破完ㄋ",
            "紀秊 (simpleps3)",
        );
        let s_jinian_fw = score_tab_or_title(
            "simpleps3 - Twitch",
            "【12/5】今天能不能破完ㄋ",
            "紀秊（simpleps3）",
        );
        assert!(s_simple >= 550);
        assert!(s_jinian >= TEXT_MATCH_MIN_SCORE);
        assert!(s_jinian_fw >= TEXT_MATCH_MIN_SCORE);
        assert!(s_jinian > s_audio_only + TOP_TAB_STRIP_BONUS);

        let long_title = "Today Live News Report From Global Studio 2026 Special";
        assert_eq!(score_tab_or_title("news", long_title, ""), 0);
        assert_eq!(
            score_tab_or_title("Today Live News Report From", long_title, ""),
            150
        );

        // 验证仅按带空格的 " - " 切段，避免词内连字符误匹配无关标签页
        let mv_title = "Artist - Song (Official MV)";
        let s_seg_song = score_tab_or_title("Song (Official MV) [4K] - Bilibili", mv_title, "");
        let s_seg_artist = score_tab_or_title("Artist Live Concert - Arc", mv_title, "");
        let s_seg_zen = score_tab_or_title("Artist - Song (Official MV) - Zen Browser", mv_title, "");
        assert_eq!(s_seg_song, 110, "expected exact ' - ' segment match for song");
        assert_eq!(s_seg_artist, 110, "expected exact ' - ' segment match for artist");
        assert!(s_seg_zen >= 200, "expected full match after stripping Zen suffix, got {s_seg_zen}");

        for hyphen_title in ["Lo-Fi Beats", "Re-Zero", "In-Game Music"] {
            for bad_tab in ["Login - GitHub", "Discord", "Report"] {
                assert_eq!(
                    score_tab_or_title(bad_tab, hyphen_title, ""),
                    0,
                    "title '{hyphen_title}' must not false-match tab '{bad_tab}'"
                );
            }
        }

        // Edge 标题含零宽空白时仍应正确剥除浏览器后缀
        let (edge_norm, _) =
            normalize_media_match_text_with_audio("My Song\u{200b} - \u{200c}Microsoft\u{feff} Edge");
        assert_eq!(edge_norm, "my song");
    }

    #[test]
    fn top_tab_rect_dpi_scaling_and_iconic_preference() {
        assert_eq!(top_tab_band_px_for_dpi(96), 140);
        assert_eq!(top_tab_band_px_for_dpi(144), 210);
        assert_eq!(top_tab_band_px_for_dpi(192), 280);
        assert!(!is_valid_top_tab_rect(
            RECT { left: 0, top: 0, right: 0, bottom: 0 },
            0,
            140
        ));
        assert!(!is_valid_top_tab_rect(
            RECT { left: 100, top: 20, right: 100, bottom: 50 },
            0,
            140
        ));
        assert!(is_valid_top_tab_rect(
            RECT { left: 10, top: 200, right: 200, bottom: 232 },
            0,
            top_tab_band_px_for_dpi(192)
        ));
        assert!(!is_valid_top_tab_rect(
            RECT { left: 10, top: 200, right: 200, bottom: 232 },
            0,
            top_tab_band_px_for_dpi(96)
        ));

        assert!(should_prefer_iconic_window(
            Some(AUDIO_ONLY_SCORE + TOP_TAB_STRIP_BONUS),
            TEXT_MATCH_MIN_SCORE
        ));
        assert!(!should_prefer_iconic_window(Some(65), 200));
        assert!(!should_prefer_iconic_window(Some(AUDIO_ONLY_SCORE), 0));

        // 还原的最小化窗口若自身标题已高分匹配，不得被 20 分纯音频标签页覆盖
        assert!(!should_select_restored_tab(AUDIO_ONLY_SCORE, TEXT_MATCH_MIN_SCORE));
        assert!(should_select_restored_tab(TEXT_MATCH_MIN_SCORE, 200));
        assert!(should_select_restored_tab(AUDIO_ONLY_SCORE, 0));
    }

    #[test]
    fn custom_activator_guid_and_lnk_propstore_parsing() {
        let g = GUID::from_u128(0x53e31837_6600_4a81_9395_75cffe746f94);
        assert_eq!(parse_guid_str("{53E31837-6600-4A81-9395-75CFFE746F94}"), Some(g));
        assert_eq!(parse_guid_str(" 53e31837-6600-4a81-9395-75cffe746f94 "), Some(g));
        assert_eq!(parse_guid_str("{00000000-0000-0000-0000-000000000000}"), None);
        assert_eq!(parse_guid_str("bad"), None);

        let mut lnk = vec![0u8; 80];
        lnk[0] = 0x4C;
        lnk.extend_from_slice(&APPUSERMODEL_PROPSTORE_MAGIC);
        lnk.extend_from_slice(&[29, 0, 0, 0, 26, 0, 0, 0, 0, 72, 0, 0, 0]);
        lnk.extend_from_slice(&g.data1.to_le_bytes());
        lnk.extend_from_slice(&g.data2.to_le_bytes());
        lnk.extend_from_slice(&g.data3.to_le_bytes());
        lnk.extend_from_slice(&g.data4);
        let id: Vec<u16> = "Chrome\\App\0".encode_utf16().collect();
        lnk.extend_from_slice(&((17 + id.len() * 2) as u32).to_le_bytes());
        lnk.extend_from_slice(&[5, 0, 0, 0, 0, 31, 0, 0, 0]);
        lnk.extend_from_slice(&(id.len() as u32).to_le_bytes());
        for u in id { lnk.extend_from_slice(&u.to_le_bytes()); }
        lnk.extend_from_slice(&[0u8; 4]);
        let sz = (lnk.len() - 76) as u32;
        lnk[76..80].copy_from_slice(&sz.to_le_bytes());
        assert_eq!(parse_lnk_toast_activator(&lnk, "chrome/app"), Some(g));
        assert_eq!(parse_lnk_toast_activator(&lnk, "MSEdge"), None);
        assert!(!should_try_custom_activator("com.squirrel.Discord.Discord", "", ""));
        assert!(!should_try_custom_activator("Chrome", "arg=1", "system"));
        assert!(should_try_custom_activator("Chrome", "0|Default|https://example.com", ""));

        // 验证 >8KB .lnk 校验文件头后能从文件尾 8192 字节解析 PropertyStore
        let mut big_lnk = vec![0u8; 10_000];
        big_lnk[0] = 0x4C;
        let tail_payload = &lnk[76..];
        big_lnk.extend_from_slice(tail_payload);
        let mut buf = [0u8; 8192];
        assert_eq!(
            read_lnk_toast_activator(&mut std::io::Cursor::new(&big_lnk), &mut buf, "chrome/app"),
            Some(g)
        );
        // 损坏文件头的大文件必须被拒绝
        big_lnk[0] = 0x00;
        assert_eq!(
            read_lnk_toast_activator(&mut std::io::Cursor::new(&big_lnk), &mut buf, "chrome/app"),
            None
        );

        // 验证 \ <-> / 双向归一化与 16 笔有界缓存淘汰
        assert_eq!(
            aumid_registry_candidates("App/Sub"),
            (None, Some("App\\Sub".to_string()))
        );
        assert_eq!(
            aumid_registry_candidates("App\\Sub"),
            (Some("App/Sub".to_string()), None)
        );
        let mut cache = CustomActivatorCache::new();
        for i in 0..20 {
            cache.put(format!("app/{i}"), g);
        }
        assert_eq!(cache.entries.len(), CUSTOM_ACTIVATOR_CACHE_CAP);
        assert_eq!(cache.get("app/0"), None);
        assert_eq!(cache.get("app/19"), Some(g));
        cache.invalidate("app/19");
        assert_eq!(cache.get("app/19"), None);
    }

    #[test]
    fn wechat_exe_matching_and_icon_decode() {
        assert!(is_wechat_exe_path(r"C:\Program Files\Tencent\WeChat\WeChat.exe"));
        assert!(is_wechat_exe_path(r"D:\Apps\Weixin\Weixin.exe"));
        assert!(!is_wechat_exe_path(r"C:\Program Files\Tencent\WeChat\WeChatAppEx.exe"));
        assert!(!is_wechat_exe_path(r"C:\Windows\explorer.exe"));
        assert!(AlbumArt::decode_toast_icon(WECHAT_ICON_PNG).is_ok());
    }
}
