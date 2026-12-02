use std::f32::consts::PI;
use std::ffi::{CStr, CString};
use std::os::raw::{c_char, c_int, c_void};
use std::path::{Path, PathBuf};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc, Mutex,
};
use std::thread;
use std::time::{Duration, Instant, SystemTime};

use windows::Win32::Foundation::{HWND, LPARAM, SIZE, WPARAM};
use windows::Win32::Graphics::Gdi::DeleteObject;
use windows::Win32::Media::Audio::{
    waveOutClose, waveOutOpen, waveOutPrepareHeader, waveOutUnprepareHeader, waveOutWrite,
    CALLBACK_NULL, HWAVEOUT, WAVEFORMATEX, WAVEHDR, WAVE_MAPPER,
};
use windows::Win32::Media::Multimedia::mciSendStringW;
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_LOCAL_SERVER, COINIT_APARTMENTTHREADED,
    COINIT_MULTITHREADED,
};
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
use windows::Win32::System::Registry::{
    RegGetValueW, HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ,
};
use windows::Win32::System::SystemInformation::GetLocalTime;
use windows::Win32::System::Threading::{
    GetCurrentThread, SetThreadInformation, ThreadMemoryPriority, MEMORY_PRIORITY_BELOW_NORMAL,
    MEMORY_PRIORITY_INFORMATION,
};
use windows::Win32::UI::Shell::{
    ApplicationActivationManager, IApplicationActivationManager, IShellItemImageFactory,
    SHCreateItemFromParsingName, ShellExecuteW, AO_NONE, SIIGBF_BIGGERSIZEOK, SIIGBF_ICONONLY,
};
use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, SW_SHOWNORMAL, WM_APP};

use crate::config::ToastSound;
use crate::gfx::album_art::AlbumArt;
use crate::logger;

pub const WM_APP_TOAST_RECEIVED: u32 = WM_APP + 21;

#[derive(Clone, Debug)]
#[allow(dead_code)]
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
    pub received_at: Instant,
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

// Dynamic loader for Windows' built-in System32\winsqlite3.dll (0 KB binary overhead)
type Sqlite3OpenV2 = unsafe extern "C" fn(*const c_char, *mut *mut c_void, c_int, *const c_char) -> c_int;
type Sqlite3Close = unsafe extern "C" fn(*mut c_void) -> c_int;
type Sqlite3PrepareV2 = unsafe extern "C" fn(*mut c_void, *const c_char, c_int, *mut *mut c_void, *mut *const c_char) -> c_int;
type Sqlite3Step = unsafe extern "C" fn(*mut c_void) -> c_int;
type Sqlite3Finalize = unsafe extern "C" fn(*mut c_void) -> c_int;
type Sqlite3ColumnInt64 = unsafe extern "C" fn(*mut c_void, c_int) -> i64;
type Sqlite3ColumnText = unsafe extern "C" fn(*mut c_void, c_int) -> *const u8;
type Sqlite3ColumnBytes = unsafe extern "C" fn(*mut c_void, c_int) -> c_int;
type Sqlite3BusyTimeout = unsafe extern "C" fn(*mut c_void, c_int) -> c_int;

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
            })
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
            let mut stmt: *mut c_void = std::ptr::null_mut();
            let mut max_id = None;
            if (self.prepare_v2)(db, sql_c.as_ptr(), -1, &mut stmt, std::ptr::null_mut()) == SQLITE_OK && !stmt.is_null() {
                if (self.step)(stmt) == SQLITE_ROW {
                    max_id = Some((self.column_int64)(stmt, 0));
                }
                (self.finalize)(stmt);
            }
            (self.close)(db);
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

/// Extracts `<toast launch="..." activationType="...">`, `<text>`, and sender avatar from Toast XML.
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
    // Basic percent-decoding for spaces (%20) and forward slashes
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
    AlbumArt::decode(&bytes).ok().map(Arc::new)
}

fn decode_shell_item_icon(parsing_name: &str) -> Option<Arc<AlbumArt>> {
    let wide = windows::core::HSTRING::from(parsing_name);
    unsafe {
        let factory: IShellItemImageFactory =
            SHCreateItemFromParsingName(&wide, None).ok()?;
        let hbmp = factory
            .GetImage(
                SIZE { cx: 64, cy: 64 },
                SIIGBF_ICONONLY | SIIGBF_BIGGERSIZEOK,
            )
            .ok()?;
        let art = AlbumArt::from_hbitmap(hbmp);
        let _ = DeleteObject(hbmp);
        art.map(Arc::new)
    }
}

/// Resolves an application's real icon by AUMID / IconUri:
/// 1. Direct local image file in `IconUri`
/// 2. Official Windows Shell `shell:AppsFolder\<aumid>` via `IShellItemImageFactory`
///    (works for UWP, MSIX, Win32 Start Menu apps like QQ / WeChat / NetEase, and GUID AUMIDs)
/// 3. Direct executable/file path via `IShellItemImageFactory`
pub fn extract_app_icon_by_aumid(aumid: &str, icon_uri: Option<&str>) -> Option<Arc<AlbumArt>> {
    if let Some(uri) = icon_uri {
        if let Some(art) = decode_local_image(uri) {
            return Some(art);
        }
    }
    let clean = aumid.trim();
    if clean.is_empty() {
        return None;
    }
    if let Some(art) = decode_shell_item_icon(&format!("shell:AppsFolder\\{}", clean)) {
        return Some(art);
    }
    if Path::new(clean).exists() {
        if let Some(art) = decode_shell_item_icon(clean) {
            return Some(art);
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

    let Some(sqlite) = WinSqlite::load() else {
        logger::warn("TOAST", "winsqlite3.dll unavailable; Toast listener disabled");
        unsafe { CoUninitialize(); }
        return;
    };
    let Some(db_path) = wpndatabase_path() else {
        logger::warn("TOAST", "wpndatabase.db not found; Toast listener disabled");
        unsafe { CoUninitialize(); }
        return;
    };
    let wal_path = PathBuf::from(format!("{}-wal", db_path.display()));

    let mut last_id = sqlite.query_max_id(&db_path).unwrap_or(0);
    let mut last_db_stamp = file_stamp(&db_path);
    let mut last_wal_stamp = file_stamp(&wal_path);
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
                    received_at: Instant::now(),
                };
                if let Ok(mut guard) = latest.lock() {
                    *guard = Some(notif);
                }
                post_toast_notify(&notify_hwnd);
            }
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

/// Activates the source app / target page when the user clicks a Toast notification on the island.
/// Priority:
/// 1. Protocol URI (`activationType="protocol"` or URI scheme in `launch`, e.g. `ntqq-notification://...`)
/// 2. Official Windows `IApplicationActivationManager::ActivateApplication(aumid, launch_args)`
/// 3. Shell `shell:AppsFolder\<aumid>` or direct executable fallback
pub fn activate_toast(notif: &ToastNotification) {
    activate_aumid(
        &notif.aumid,
        &notif.launch,
        &notif.activation_type,
        &notif.app_name,
    );
}

pub fn activate_aumid(aumid: &str, launch: &str, activation_type: &str, app_name: &str) {
    let aumid = aumid.trim().to_string();
    let launch = launch.trim().to_string();
    let act_type = activation_type.trim().to_string();
    let app_name = app_name.to_string();

    if aumid.is_empty() && launch.is_empty() {
        return;
    }

    let _ = thread::Builder::new()
        .name("wacisland-activate".into())
        .stack_size(128 * 1024)
        .spawn(move || unsafe {
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);

            // 1. Direct protocol URI launch (e.g. QQ chat deep-link, browser URL, ms-settings)
            if !launch.is_empty()
                && (act_type.eq_ignore_ascii_case("protocol") || looks_like_protocol_uri(&launch))
            {
                let wide = windows::core::HSTRING::from(launch.as_str());
                let res = ShellExecuteW(None, windows::core::w!("open"), &wide, None, None, SW_SHOWNORMAL);
                if res.0 as isize > 32 {
                    logger::info("TOAST", &format!("Activated protocol for '{}' -> {}", app_name, launch));
                    CoUninitialize();
                    return;
                }
            }

            // 2. Official Windows Shell AUMID activation with launch arguments
            if !aumid.is_empty() {
                if let Ok(mgr) = CoCreateInstance::<_, IApplicationActivationManager>(
                    &ApplicationActivationManager,
                    None,
                    CLSCTX_LOCAL_SERVER,
                ) {
                    let aumid_w = windows::core::HSTRING::from(aumid.as_str());
                    let args_w = windows::core::HSTRING::from(launch.as_str());
                    match mgr.ActivateApplication(&aumid_w, &args_w, AO_NONE) {
                        Ok(pid) => {
                            logger::info(
                                "TOAST",
                                &format!("Activated AUMID '{}' for '{}' (pid={})", aumid, app_name, pid),
                            );
                            CoUninitialize();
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

                // 3. Fallback: shell:AppsFolder\<aumid> or direct path
                let target = if Path::new(&aumid).is_file() {
                    aumid.clone()
                } else {
                    format!("shell:AppsFolder\\{}", aumid)
                };
                let target_w = windows::core::HSTRING::from(target.as_str());
                let args_w = windows::core::HSTRING::from(launch.as_str());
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

            CoUninitialize();
        });
}

const TELEGRAM_MP3: &[u8] = include_bytes!("../assets/telegram_msg_incoming.mp3");

/// Plays the selected notification sound (official Telegram Desktop MP3 or built-in PCM) in a detached thread.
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
                if play_embedded_telegram_mp3(vol) {
                    return;
                }
            }
            let gain = (vol as f32 / 100.0) * 0.42;
            let pcm = synthesize_chime_pcm(sound, gain);
            play_pcm_44100_mono(&pcm);
        });
}

fn play_embedded_telegram_mp3(volume_percent: u32) -> bool {
    let path = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.join("logs").join("telegram_notify.mp3")));
    let Some(mp3_path) = path else {
        return false;
    };
    if let Some(parent) = mp3_path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let need_write = std::fs::metadata(&mp3_path)
        .map(|m| m.len() != TELEGRAM_MP3.len() as u64)
        .unwrap_or(true);
    if need_write && std::fs::write(&mp3_path, TELEGRAM_MP3).is_err() {
        return false;
    }

    let path_str = mp3_path.to_string_lossy();
    let mci_vol = volume_percent.clamp(0, 100) * 10;
    let alias = "wac_tg_notify";
    unsafe {
        let close_cmd = windows::core::HSTRING::from(format!("close {}", alias));
        let _ = mciSendStringW(&close_cmd, None, HWND::default());

        let open_cmd = windows::core::HSTRING::from(format!(
            "open \"{}\" type mpegvideo alias {}",
            path_str, alias
        ));
        if mciSendStringW(&open_cmd, None, HWND::default()) != 0 {
            return false;
        }
        let vol_cmd = windows::core::HSTRING::from(format!(
            "setaudio {} volume to {}",
            alias, mci_vol
        ));
        let _ = mciSendStringW(&vol_cmd, None, HWND::default());

        let play_cmd = windows::core::HSTRING::from(format!("play {} wait", alias));
        let ok = mciSendStringW(&play_cmd, None, HWND::default()) == 0;
        let _ = mciSendStringW(&close_cmd, None, HWND::default());
        ok
    }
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

fn play_pcm_44100_mono(samples: &[i16]) {
    if samples.is_empty() {
        return;
    }
    unsafe {
        let fmt = WAVEFORMATEX {
            wFormatTag: 1,
            nChannels: 1,
            nSamplesPerSec: 44100,
            nAvgBytesPerSec: 44100 * 2,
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
                let ms = (samples.len() as u64 * 1000 / 44100) + 40;
                thread::sleep(Duration::from_millis(ms));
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
    fn extracts_real_app_icon_from_windows_shell() {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        }
        // Verify real Windows Shell icon extraction works on standard Windows executables & AppsFolder AUMIDs
        let explorer = extract_app_icon_by_aumid(r"C:\Windows\explorer.exe", None);
        assert!(explorer.is_some(), "should extract real icon from explorer.exe");

        // Also test QQ if installed on this machine (non-fatal if absent, logged for verification)
        let qq = extract_app_icon_by_aumid("QQ", None);
        eprintln!("[TEST] QQ app_icon extracted = {}", qq.is_some());

        // Test Windows Security AUMID
        let sec = extract_app_icon_by_aumid(
            "Microsoft.Windows.SecHealthUI_cw5n1h2txyewy!SecHealthUI",
            None,
        );
        eprintln!("[TEST] SecHealthUI app_icon extracted = {}", sec.is_some());
        assert!(
            qq.is_some() || sec.is_some(),
            "should extract at least one real AppsFolder AUMID icon"
        );
        unsafe {
            CoUninitialize();
        }
    }
}
