use std::collections::HashMap;
use std::ffi::c_void;
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use windows::core::Interface;
use windows::ApplicationModel::DataTransfer::{
    Clipboard, ClipboardHistoryItemsResultStatus, StandardDataFormats,
};
use windows::Storage::Streams::{Buffer, InputStreamOptions, RandomAccessStreamReference};
use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Imaging::{
    CLSID_WICImagingFactory, GUID_WICPixelFormat32bppPBGRA, IWICBitmapSource, IWICImagingFactory,
    WICBitmapDitherTypeNone, WICBitmapInterpolationModeFant, WICBitmapPaletteTypeCustom,
    WICDecodeMetadataCacheOnDemand,
};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED,
};
use windows::Win32::System::WinRT::IBufferByteAccess;
use windows::Win32::UI::Shell::SHCreateMemStream;

pub const WM_CLIPBOARDUPDATE: u32 = 0x031D;
const CF_DIB: u32 = 8;
const CF_UNICODETEXT: u32 = 13;
const GMEM_MOVEABLE: u32 = 0x0002;
const MAX_PREVIEW_CHARS: usize = 200;
const MAX_FALLBACK_TEXT_CHARS: usize = 4096;
const MAX_FALLBACK_DIB_BYTES: usize = 4 * 1024 * 1024;
const MAX_STREAM_READ_BYTES: usize = 24 * 1024 * 1024;
const MAX_THUMB_W: u32 = 112;
const MAX_THUMB_H: u32 = 64;
const MAX_PINNED_PERSIST: usize = 24;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum ClipboardWidgetStyle {
    /// Ultra-flat monochrome count badge (default, minimal footprint).
    #[default]
    MinimalBadge,
    /// Flat monochrome clipboard icon + item count.
    IconCount,
    /// Flat monochrome clipboard icon + short single-line preview of latest item.
    IconPreview,
}

impl ClipboardWidgetStyle {
    pub const ALL: [Self; 3] = [Self::MinimalBadge, Self::IconCount, Self::IconPreview];

    pub fn label_zh(self) -> &'static str {
        match self {
            Self::MinimalBadge => "极简计数胶囊（默认）",
            Self::IconCount => "图标 + 计数",
            Self::IconPreview => "图标 + 短摘要",
        }
    }

    pub fn subtitle_zh(self) -> &'static str {
        match self {
            Self::MinimalBadge => "纯平面计数微胶囊，最省宽度",
            Self::IconCount => "黑白极简图标与历史条数",
            Self::IconPreview => "图标与最新一条极短预览",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum ClipboardExpandedStyle {
    /// Flat monochrome 4-row list with mouse-wheel scroll, click-to-copy, pin & delete.
    #[default]
    FlatList,
    /// Flat monochrome 3-column card grid with mouse-wheel scroll.
    FlatGrid,
}

impl ClipboardExpandedStyle {
    pub const ALL: [Self; 2] = [Self::FlatList, Self::FlatGrid];

    pub fn label_zh(self) -> &'static str {
        match self {
            Self::FlatList => "极简列表（默认）",
            Self::FlatGrid => "三列平面卡",
        }
    }
}

#[derive(Debug, Clone)]
pub struct ClipboardThumb {
    pub width: u32,
    pub height: u32,
    pub orig_width: u32,
    pub orig_height: u32,
    /// Premultiplied 32bpp PBGRA thumbnail pixels (<= 112x64, <= 28 KB).
    pub pixels: Arc<[u8]>,
}

#[derive(Debug, Clone)]
pub enum ClipboardContent {
    Text {
        preview: String,
        char_count: usize,
        /// Populated only in Win32-fallback mode when system clipboard history API is unavailable.
        fallback_text: Option<String>,
    },
    Image {
        thumb: Option<ClipboardThumb>,
        label: String,
        /// Populated only in Win32-fallback mode when system clipboard history API is unavailable.
        fallback_dib: Option<Arc<[u8]>>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ClipboardCategory {
    #[default]
    Text,
    Image,
    Link,
    Password,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ClipboardFilter {
    #[default]
    All,
    Pinned,
    Image,
    Link,
    Password,
}

impl ClipboardFilter {
    /// Returns the segmented tab index (`0.0` Image, `1.0` Link, `2.0` Password) when a category tab is active.
    pub fn category_tab_index(self) -> Option<f32> {
        match self {
            Self::Image => Some(0.0),
            Self::Link => Some(1.0),
            Self::Password => Some(2.0),
            Self::All | Self::Pinned => None,
        }
    }
}

#[derive(Debug, Clone)]
pub struct ClipboardEntry {
    pub id: u64,
    /// Native Windows `ClipboardHistoryItem::Id()` (empty only in Win32 fallback mode).
    pub system_id: String,
    pub content: ClipboardContent,
    pub category: ClipboardCategory,
    pub compact_preview: String,
    pub pinned: bool,
}

impl ClipboardEntry {
    pub fn is_image(&self) -> bool {
        matches!(self.content, ClipboardContent::Image { .. })
    }

    pub fn display_text(&self) -> &str {
        match &self.content {
            ClipboardContent::Text { preview, .. } => preview.as_str(),
            ClipboardContent::Image { label, .. } => label.as_str(),
        }
    }

    pub fn meta_label(&self) -> String {
        match &self.content {
            ClipboardContent::Text { char_count, .. } => format!("{} 字", char_count),
            ClipboardContent::Image { thumb, .. } => {
                if let Some(t) = thumb {
                    format!("图片 {}×{}", t.orig_width, t.orig_height)
                } else {
                    "图片".to_string()
                }
            }
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct ClipboardSnapshot {
    pub entries: Vec<ClipboardEntry>,
    pub revision: u64,
    pub just_copied_until: Option<Instant>,
    pub system_history_enabled: bool,
    pub using_system_history: bool,
}

impl ClipboardSnapshot {
    pub fn total_count(&self) -> usize {
        self.entries.len()
    }

    pub fn pinned_count(&self) -> usize {
        self.entries.iter().filter(|e| e.pinned).count()
    }

    pub fn latest_compact_preview(&self) -> &str {
        self.entries
            .first()
            .map(|e| e.compact_preview.as_str())
            .unwrap_or("")
    }

    pub fn just_copied_active(&self) -> bool {
        self.just_copied_until
            .is_some_and(|until| Instant::now() < until)
    }

    pub fn filtered_indices(&self, filter: ClipboardFilter) -> Vec<usize> {
        self.entries
            .iter()
            .enumerate()
            .filter(|(_, e)| match filter {
                ClipboardFilter::All => true,
                ClipboardFilter::Pinned => e.pinned,
                ClipboardFilter::Image => e.category == ClipboardCategory::Image,
                ClipboardFilter::Link => e.category == ClipboardCategory::Link,
                ClipboardFilter::Password => e.category == ClipboardCategory::Password,
            })
            .map(|(i, _)| i)
            .collect()
    }
}

enum SystemHistoryQuery {
    Success(Vec<ClipboardEntry>),
    Disabled,
    AccessDenied,
}

enum LiveClipboardData {
    Text(String),
    Image {
        thumb: Option<ClipboardThumb>,
        dib: Arc<[u8]>,
    },
}

/// Event-driven (`WM_CLIPBOARDUPDATE`) native Windows System Clipboard (`Win+V`) bridge.
/// Uses Windows' own `Clipboard::GetHistoryItemsAsync` as the single source of truth whenever
/// available, with seamless live Win32 clipboard (text + image) fallback if Win+V history is off.
pub struct ClipboardStore {
    snapshot: ClipboardSnapshot,
    pinned_ids: Vec<String>,
    next_id: u64,
    last_seq: u32,
    exclude_fmt: u32,
    history_fmt: u32,
    listening: bool,
}

impl ClipboardStore {
    pub fn new(initial_pinned_ids: &[String]) -> Self {
        let pinned_ids = initial_pinned_ids
            .iter()
            .filter(|s| !s.trim().is_empty())
            .take(MAX_PINNED_PERSIST)
            .cloned()
            .collect();
        let mut store = Self {
            snapshot: ClipboardSnapshot::default(),
            pinned_ids,
            next_id: 1,
            last_seq: get_clipboard_sequence_number(),
            exclude_fmt: register_format("ExcludeClipboardContentFromMonitorProcessing"),
            history_fmt: register_format("CanIncludeInClipboardHistory"),
            listening: false,
        };
        store.sync_from_system(20);
        store
    }

    pub fn snapshot(&self) -> &ClipboardSnapshot {
        &self.snapshot
    }

    pub fn sync_listener(&mut self, hwnd: HWND, enabled: bool) {
        if enabled == self.listening {
            return;
        }
        if enabled {
            if add_clipboard_listener(hwnd) {
                self.listening = true;
                self.last_seq = get_clipboard_sequence_number();
            }
        } else {
            remove_clipboard_listener(hwnd);
            self.listening = false;
        }
    }

    pub fn detach_listener(&mut self, hwnd: HWND) {
        if self.listening {
            remove_clipboard_listener(hwnd);
            self.listening = false;
        }
    }

    /// Synchronizes directly from Windows System Clipboard History (`Win+V`),
    /// falling back to the live Win32 system clipboard (text or image) if history is disabled.
    pub fn sync_from_system(&mut self, max_items: usize) -> bool {
        let limit = max_items.clamp(5, 100);
        let existing_by_sys: HashMap<String, ClipboardEntry> = self
            .snapshot
            .entries
            .iter()
            .filter(|e| !e.system_id.is_empty())
            .map(|e| (e.system_id.clone(), e.clone()))
            .collect();

        let query = run_on_mta(move || query_system_clipboard_history(limit, &existing_by_sys));

        match query {
            SystemHistoryQuery::Success(mut sys_entries) => {
                // Assign stable local IDs and preserve exact Windows system chronological order
                // (pinned items are NOT hoisted to the top of `All`; they are accessed via `Pinned`).
                for e in &mut sys_entries {
                    if e.id == 0 {
                        e.id = self.alloc_id();
                    }
                    e.pinned = self.pinned_ids.iter().any(|p| p == &e.system_id);
                }
                self.snapshot.entries = sys_entries;
                self.snapshot.system_history_enabled = true;
                self.snapshot.using_system_history = true;
                self.snapshot.revision = self.snapshot.revision.wrapping_add(1);
                true
            }
            SystemHistoryQuery::Disabled => {
                self.snapshot.system_history_enabled = false;
                self.snapshot.using_system_history = false;
                self.sync_live_win32_single()
            }
            SystemHistoryQuery::AccessDenied => {
                self.snapshot.system_history_enabled = is_system_history_enabled();
                self.snapshot.using_system_history = false;
                // Keep existing entries if any and update top with live system clipboard.
                self.capture_live_win32_into_fallback(limit)
            }
        }
    }

    /// Ultra-cheap 50ns check for whether the OS clipboard sequence counter changed
    /// since our last sync (catches missed `WM_CLIPBOARDUPDATE` from elevated apps).
    pub fn has_sequence_changed(&self) -> bool {
        let seq = get_clipboard_sequence_number();
        seq != 0 && seq != self.last_seq
    }

    /// Called directly from `WM_CLIPBOARDUPDATE` (0% polling overhead).
    pub fn on_clipboard_update(&mut self, max_items: usize) -> bool {
        let seq = get_clipboard_sequence_number();
        if seq != 0 && seq == self.last_seq {
            return false;
        }
        self.last_seq = seq;

        if self.is_current_clipboard_excluded() {
            return false;
        }
        self.sync_from_system(max_items)
    }

    pub fn enforce_limit(&mut self, max_items: usize) -> bool {
        let limit = max_items.clamp(5, 100);
        if self.snapshot.entries.len() > limit {
            self.snapshot.entries.truncate(limit);
            self.snapshot.revision = self.snapshot.revision.wrapping_add(1);
            true
        } else {
            false
        }
    }

    /// Restores entry `id` back to the Windows system clipboard (full original text or image).
    pub fn copy_entry_by_id(&mut self, id: u64) -> bool {
        let Some(entry) = self.snapshot.entries.iter().find(|e| e.id == id).cloned() else {
            return false;
        };

        let ok = if !entry.system_id.is_empty() {
            let sys_id = entry.system_id.clone();
            run_on_mta(move || set_system_history_item(&sys_id))
        } else {
            match &entry.content {
                ClipboardContent::Text {
                    fallback_text: Some(t),
                    ..
                } => write_system_clipboard_text(t),
                ClipboardContent::Image {
                    fallback_dib: Some(dib),
                    ..
                } => write_system_clipboard_dib(dib),
                _ => false,
            }
        };

        if ok {
            self.last_seq = get_clipboard_sequence_number();
            self.snapshot.just_copied_until = Some(Instant::now() + Duration::from_millis(1200));
            self.snapshot.revision = self.snapshot.revision.wrapping_add(1);
        }
        ok
    }

    /// Toggles pinned state of entry `id`. Returns `true` if changed.
    pub fn toggle_pin_by_id(&mut self, id: u64) -> bool {
        let Some(pos) = self.snapshot.entries.iter().position(|e| e.id == id) else {
            return false;
        };
        let entry = &mut self.snapshot.entries[pos];
        entry.pinned = !entry.pinned;
        let sys_id = entry.system_id.clone();
        let is_pinned = entry.pinned;

        if !sys_id.is_empty() {
            if is_pinned {
                if !self.pinned_ids.iter().any(|p| p == &sys_id) {
                    self.pinned_ids.insert(0, sys_id);
                    self.pinned_ids.truncate(MAX_PINNED_PERSIST);
                }
            } else {
                self.pinned_ids.retain(|p| p != &sys_id);
            }
        }
        self.snapshot.revision = self.snapshot.revision.wrapping_add(1);
        true
    }

    /// Deletes entry `id` directly from Windows system clipboard history.
    /// Returns `Some(was_pinned)` if deleted.
    pub fn delete_by_id(&mut self, id: u64) -> Option<bool> {
        let pos = self.snapshot.entries.iter().position(|e| e.id == id)?;
        let removed = self.snapshot.entries.remove(pos);
        if !removed.system_id.is_empty() {
            let sys_id = removed.system_id.clone();
            let _ = run_on_mta(move || delete_system_history_item(&sys_id));
            self.pinned_ids.retain(|p| p != &removed.system_id);
        } else if self.snapshot.entries.is_empty() {
            empty_system_clipboard();
            self.last_seq = get_clipboard_sequence_number();
        }
        self.snapshot.revision = self.snapshot.revision.wrapping_add(1);
        Some(removed.pinned)
    }

    /// Clears all unpinned items directly from Windows system clipboard history.
    pub fn clear_unpinned(&mut self) -> bool {
        let before = self.snapshot.entries.len();
        if self.snapshot.using_system_history {
            let pinned = self.pinned_ids.clone();
            let _ = run_on_mta(move || clear_system_history(&pinned));
        } else if self.snapshot.entries.iter().all(|e| !e.pinned) {
            empty_system_clipboard();
            self.last_seq = get_clipboard_sequence_number();
        }
        self.snapshot.entries.retain(|e| e.pinned);
        if self.snapshot.entries.len() != before {
            self.snapshot.revision = self.snapshot.revision.wrapping_add(1);
            true
        } else {
            false
        }
    }

    pub fn export_pinned(&self) -> Vec<String> {
        self.pinned_ids.iter().take(MAX_PINNED_PERSIST).cloned().collect()
    }

    fn alloc_id(&mut self) -> u64 {
        let id = self.next_id;
        self.next_id = self.next_id.wrapping_add(1).max(1);
        id
    }

    /// Fallback when Windows Clipboard History (`Win+V`) is disabled: reflect live system clipboard only.
    fn sync_live_win32_single(&mut self) -> bool {
        let Some(live) = read_system_clipboard_live() else {
            if !self.snapshot.entries.is_empty() {
                self.snapshot.entries.clear();
                self.snapshot.revision = self.snapshot.revision.wrapping_add(1);
                return true;
            }
            return false;
        };
        let entry = self.entry_from_live(live);
        self.snapshot.entries.clear();
        self.snapshot.entries.push(entry);
        self.snapshot.revision = self.snapshot.revision.wrapping_add(1);
        true
    }

    /// Fallback when WinRT `GetHistoryItemsAsync` returns `AccessDenied` in background.
    fn capture_live_win32_into_fallback(&mut self, max_items: usize) -> bool {
        let Some(live) = read_system_clipboard_live() else {
            return false;
        };
        let entry = self.entry_from_live(live);
        // Deduplicate by preview/label against fallback entries.
        if let Some(pos) = self.snapshot.entries.iter().position(|e| {
            e.system_id.is_empty() && e.display_text() == entry.display_text() && e.is_image() == entry.is_image()
        }) {
            let was_pinned = self.snapshot.entries[pos].pinned;
            self.snapshot.entries.remove(pos);
            let mut e = entry;
            e.pinned = was_pinned;
            self.snapshot.entries.insert(0, e);
        } else {
            self.snapshot.entries.insert(0, entry);
        }
        while self.snapshot.entries.len() > max_items {
            if let Some(idx) = self.snapshot.entries.iter().rposition(|e| !e.pinned) {
                self.snapshot.entries.remove(idx);
            } else {
                break;
            }
        }
        self.snapshot.revision = self.snapshot.revision.wrapping_add(1);
        true
    }

    fn entry_from_live(&mut self, live: LiveClipboardData) -> ClipboardEntry {
        let id = self.alloc_id();
        match live {
            LiveClipboardData::Text(raw) => {
                let char_count = raw.chars().count();
                let category = classify_clipboard_text(&raw);
                let preview = build_preview(&raw, MAX_PREVIEW_CHARS);
                let compact_preview = build_compact_preview(&raw);
                let fallback_text = Some(truncate_chars(&raw, MAX_FALLBACK_TEXT_CHARS));
                ClipboardEntry {
                    id,
                    system_id: String::new(),
                    content: ClipboardContent::Text {
                        preview,
                        char_count,
                        fallback_text,
                    },
                    category,
                    compact_preview,
                    pinned: false,
                }
            }
            LiveClipboardData::Image { thumb, dib } => {
                let label = image_label(thumb.as_ref());
                ClipboardEntry {
                    id,
                    system_id: String::new(),
                    content: ClipboardContent::Image {
                        thumb,
                        label,
                        fallback_dib: Some(dib),
                    },
                    category: ClipboardCategory::Image,
                    compact_preview: "图片".to_string(),
                    pinned: false,
                }
            }
        }
    }

    fn is_current_clipboard_excluded(&self) -> bool {
        #[link(name = "user32")]
        extern "system" {
            fn IsClipboardFormatAvailable(format: u32) -> i32;
            fn OpenClipboard(hwnd: *mut c_void) -> i32;
            fn CloseClipboard() -> i32;
            fn GetClipboardData(format: u32) -> *mut c_void;
        }
        #[link(name = "kernel32")]
        extern "system" {
            fn GlobalLock(hmem: *mut c_void) -> *const u16;
            fn GlobalUnlock(hmem: *mut c_void) -> i32;
        }
        unsafe {
            if self.exclude_fmt != 0 && IsClipboardFormatAvailable(self.exclude_fmt) != 0 {
                return true;
            }
            if self.history_fmt != 0 && IsClipboardFormatAvailable(self.history_fmt) != 0 {
                if OpenClipboard(std::ptr::null_mut()) != 0 {
                    let h = GetClipboardData(self.history_fmt);
                    let mut blocked = false;
                    if !h.is_null() {
                        let ptr = GlobalLock(h) as *const u32;
                        if !ptr.is_null() {
                            blocked = *ptr == 0;
                            let _ = GlobalUnlock(h);
                        }
                    }
                    let _ = CloseClipboard();
                    if blocked {
                        return true;
                    }
                }
            }
        }
        false
    }
}

fn image_label(thumb: Option<&ClipboardThumb>) -> String {
    if let Some(t) = thumb {
        format!("图片 {}×{}", t.orig_width, t.orig_height)
    } else {
        "图片".to_string()
    }
}

/// Runs a short WinRT Clipboard operation on a slim 256KB MTA thread so STA UI message
/// loops never deadlock or hit `RPC_E_CANTCALLOUT_ININPUTSYNCCALL`.
fn run_on_mta<T, F>(f: F) -> T
where
    T: Send + 'static,
    F: FnOnce() -> T + Send + 'static,
{
    let handle = std::thread::Builder::new()
        .name("wac-clip-mta".into())
        .stack_size(256 * 1024)
        .spawn(move || {
            let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
            let out = f();
            if hr.is_ok() {
                unsafe { CoUninitialize() };
            }
            out
        });
    match handle {
        Ok(h) => h.join().unwrap_or_else(|_| unreachable!()),
        Err(_) => {
            // Extreme fallback if thread spawn fails
            panic!("failed to spawn clipboard MTA helper");
        }
    }
}

fn is_system_history_enabled() -> bool {
    Clipboard::IsHistoryEnabled().unwrap_or(false)
}

fn query_system_clipboard_history(
    max_items: usize,
    existing_by_sys: &HashMap<String, ClipboardEntry>,
) -> SystemHistoryQuery {
    if !is_system_history_enabled() {
        return SystemHistoryQuery::Disabled;
    }
    let Ok(op) = Clipboard::GetHistoryItemsAsync() else {
        return SystemHistoryQuery::AccessDenied;
    };
    let Ok(result) = op.get() else {
        return SystemHistoryQuery::AccessDenied;
    };
    let Ok(status) = result.Status() else {
        return SystemHistoryQuery::AccessDenied;
    };
    if status == ClipboardHistoryItemsResultStatus::ClipboardHistoryDisabled {
        return SystemHistoryQuery::Disabled;
    }
    if status != ClipboardHistoryItemsResultStatus::Success {
        return SystemHistoryQuery::AccessDenied;
    }
    let Ok(items) = result.Items() else {
        return SystemHistoryQuery::Success(Vec::new());
    };

    let count = (items.Size().unwrap_or(0) as usize).min(max_items);
    let mut out = Vec::with_capacity(count);
    let bmp_fmt = StandardDataFormats::Bitmap().ok();
    let txt_fmt = StandardDataFormats::Text().ok();

    for i in 0..count {
        let Ok(item) = items.GetAt(i as u32) else {
            continue;
        };
        let Ok(sys_id_h) = item.Id() else {
            continue;
        };
        let sys_id = sys_id_h.to_string();
        if sys_id.is_empty() {
            continue;
        }
        // Reuse already-decoded entry (and its tiny thumbnail) to avoid redundant WIC decodes!
        if let Some(cached) = existing_by_sys.get(&sys_id) {
            out.push(cached.clone());
            continue;
        }
        let Ok(content) = item.Content() else {
            continue;
        };

        let has_bmp = bmp_fmt
            .as_ref()
            .is_some_and(|fmt| content.Contains(fmt).unwrap_or(false));
        let has_txt = txt_fmt
            .as_ref()
            .is_some_and(|fmt| content.Contains(fmt).unwrap_or(false));

        if has_bmp {
            let thumb = content
                .GetBitmapAsync()
                .ok()
                .and_then(|op| op.get().ok())
                .and_then(|sref| read_stream_ref_bytes(&sref))
                .and_then(|bytes| decode_wic_thumbnail(&bytes));
            let label = image_label(thumb.as_ref());
            out.push(ClipboardEntry {
                id: 0,
                system_id: sys_id,
                content: ClipboardContent::Image {
                    thumb,
                    label,
                    fallback_dib: None,
                },
                category: ClipboardCategory::Image,
                compact_preview: "图片".to_string(),
                pinned: false,
            });
        } else if has_txt {
            if let Some(raw) = content
                .GetTextAsync()
                .ok()
                .and_then(|op| op.get().ok())
                .map(|s| s.to_string())
            {
                if raw.trim().is_empty() {
                    continue;
                }
                let char_count = raw.chars().count();
                let category = classify_clipboard_text(&raw);
                let preview = build_preview(&raw, MAX_PREVIEW_CHARS);
                let compact_preview = build_compact_preview(&raw);
                out.push(ClipboardEntry {
                    id: 0,
                    system_id: sys_id,
                    content: ClipboardContent::Text {
                        preview,
                        char_count,
                        fallback_text: None,
                    },
                    category,
                    compact_preview,
                    pinned: false,
                });
            }
        }
    }

    SystemHistoryQuery::Success(out)
}

fn set_system_history_item(system_id: &str) -> bool {
    let Ok(op) = Clipboard::GetHistoryItemsAsync() else {
        return false;
    };
    let Ok(result) = op.get() else {
        return false;
    };
    if result.Status().ok() != Some(ClipboardHistoryItemsResultStatus::Success) {
        return false;
    }
    let Ok(items) = result.Items() else {
        return false;
    };
    let count = items.Size().unwrap_or(0);
    for i in 0..count {
        if let Ok(item) = items.GetAt(i) {
            if item.Id().ok().is_some_and(|id| id.to_string() == system_id) {
                return Clipboard::SetHistoryItemAsContent(&item).is_ok();
            }
        }
    }
    false
}

fn delete_system_history_item(system_id: &str) -> bool {
    let Ok(op) = Clipboard::GetHistoryItemsAsync() else {
        return false;
    };
    let Ok(result) = op.get() else {
        return false;
    };
    if result.Status().ok() != Some(ClipboardHistoryItemsResultStatus::Success) {
        return false;
    }
    let Ok(items) = result.Items() else {
        return false;
    };
    let count = items.Size().unwrap_or(0);
    for i in 0..count {
        if let Ok(item) = items.GetAt(i) {
            if item.Id().ok().is_some_and(|id| id.to_string() == system_id) {
                return Clipboard::DeleteItemFromHistory(&item).unwrap_or(false);
            }
        }
    }
    false
}

fn clear_system_history(pinned_ids: &[String]) -> bool {
    if pinned_ids.is_empty() {
        return Clipboard::ClearHistory().unwrap_or(false);
    }
    let Ok(op) = Clipboard::GetHistoryItemsAsync() else {
        return false;
    };
    let Ok(result) = op.get() else {
        return false;
    };
    if result.Status().ok() != Some(ClipboardHistoryItemsResultStatus::Success) {
        return false;
    }
    let Ok(items) = result.Items() else {
        return false;
    };
    let count = items.Size().unwrap_or(0);
    let mut removed = false;
    for i in 0..count {
        if let Ok(item) = items.GetAt(i) {
            let sys_id = item.Id().ok().map(|s| s.to_string()).unwrap_or_default();
            if !pinned_ids.iter().any(|p| p == &sys_id)
                && Clipboard::DeleteItemFromHistory(&item).unwrap_or(false)
            {
                removed = true;
            }
        }
    }
    removed
}

fn read_stream_ref_bytes(stream_ref: &RandomAccessStreamReference) -> Option<Vec<u8>> {
    let stream = stream_ref.OpenReadAsync().ok()?.get().ok()?;
    let size = stream.Size().ok()? as usize;
    if size == 0 || size > MAX_STREAM_READ_BYTES {
        return None;
    }
    let buf = Buffer::Create(size as u32).ok()?;
    let filled = stream
        .ReadAsync(&buf, size as u32, InputStreamOptions::None)
        .ok()?
        .get()
        .ok()?;
    let len = filled.Length().ok()? as usize;
    if len == 0 {
        return None;
    }
    let access: IBufferByteAccess = filled.cast().ok()?;
    let ptr = unsafe { access.Buffer().ok()? };
    if ptr.is_null() {
        return None;
    }
    let slice = unsafe { std::slice::from_raw_parts(ptr, len) };
    Some(slice.to_vec())
}

fn decode_wic_thumbnail(bytes: &[u8]) -> Option<ClipboardThumb> {
    unsafe {
        let factory: IWICImagingFactory =
            CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER).ok()?;
        let stream = SHCreateMemStream(Some(bytes))?;
        let decoder = factory
            .CreateDecoderFromStream(&stream, std::ptr::null(), WICDecodeMetadataCacheOnDemand)
            .ok()?;
        let frame = decoder.GetFrame(0).ok()?;
        let mut orig_w = 0u32;
        let mut orig_h = 0u32;
        frame.GetSize(&mut orig_w, &mut orig_h).ok()?;
        if orig_w == 0 || orig_h == 0 || u64::from(orig_w) * u64::from(orig_h) > 36_000_000 {
            return None;
        }
        let scale = (MAX_THUMB_W as f32 / orig_w as f32)
            .min(MAX_THUMB_H as f32 / orig_h as f32)
            .min(1.0);
        let tw = ((orig_w as f32 * scale).round() as u32).clamp(1, MAX_THUMB_W);
        let th = ((orig_h as f32 * scale).round() as u32).clamp(1, MAX_THUMB_H);

        let source: IWICBitmapSource = if tw < orig_w || th < orig_h {
            let scaler = factory.CreateBitmapScaler().ok()?;
            scaler
                .Initialize(&frame, tw, th, WICBitmapInterpolationModeFant)
                .ok()?;
            scaler.cast().ok()?
        } else {
            frame.cast().ok()?
        };

        let converter = factory.CreateFormatConverter().ok()?;
        converter
            .Initialize(
                &source,
                &GUID_WICPixelFormat32bppPBGRA,
                WICBitmapDitherTypeNone,
                None,
                0.0,
                WICBitmapPaletteTypeCustom,
            )
            .ok()?;
        let stride = tw * 4;
        let mut pixels = vec![0u8; (stride * th) as usize];
        converter
            .CopyPixels(std::ptr::null(), stride, &mut pixels)
            .ok()?;
        Some(ClipboardThumb {
            width: tw,
            height: th,
            orig_width: orig_w,
            orig_height: orig_h,
            pixels: Arc::from(pixels),
        })
    }
}

/// Wraps raw Win32 `CF_DIB` payload with a 14-byte `BITMAPFILEHEADER` so WIC decodes all bit depths cleanly.
fn decode_dib_thumbnail(dib: &[u8]) -> Option<ClipboardThumb> {
    if dib.len() < 40 {
        return None;
    }
    let header_size = u32::from_le_bytes(dib[0..4].try_into().ok()?);
    let bit_count = u16::from_le_bytes(dib[14..16].try_into().ok()?);
    let compression = u32::from_le_bytes(dib[16..20].try_into().ok()?);
    let clr_used = u32::from_le_bytes(dib[32..36].try_into().ok()?);
    let palette_bytes = if clr_used > 0 {
        clr_used * 4
    } else if bit_count <= 8 {
        (1u32 << bit_count) * 4
    } else if compression == 3 && header_size == 40 {
        12 // BI_BITFIELDS masks
    } else {
        0
    };
    let pixel_offset = 14u32.saturating_add(header_size).saturating_add(palette_bytes);
    let file_size = 14u32.saturating_add(dib.len() as u32);
    let mut bmp = Vec::with_capacity(14 + dib.len());
    bmp.extend_from_slice(b"BM");
    bmp.extend_from_slice(&file_size.to_le_bytes());
    bmp.extend_from_slice(&0u32.to_le_bytes());
    bmp.extend_from_slice(&pixel_offset.to_le_bytes());
    bmp.extend_from_slice(dib);
    decode_wic_thumbnail(&bmp)
}

fn truncate_chars(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        s.to_string()
    } else {
        s.chars().take(max_chars).collect()
    }
}

/// Strict web-only TLD allowlist for schemeless bare domains (explicitly excludes file extensions
/// such as `.md`, `.exe`, `.rs`, `.py`, `.js`, `.ts`, `.go`, `.sh`, `.cc`, `.txt`, `.png`, `.zip`, etc.).
const BARE_DOMAIN_TLDS: &[&str] = &[
    "com", "cn", "net", "org", "gov", "edu", "io", "ai", "app", "dev", "co", "tv", "gg", "xyz",
    "top", "vip", "info", "biz", "uk", "jp", "kr", "de", "fr", "hk", "tw", "sg", "au", "ca", "us",
    "eu", "ru", "shop", "site", "online", "store", "tech", "cloud", "live", "blog", "wiki", "icu",
    "fun", "club", "wang", "pub", "work", "ltd", "group", "team", "space", "page",
];

/// Common file extensions that must never be misclassified as links or passwords.
const COMMON_FILE_EXTS: &[&str] = &[
    "md", "exe", "dll", "msi", "bat", "cmd", "ps1", "sh", "lnk", "txt", "log", "ini", "cfg",
    "conf", "env", "json", "yaml", "yml", "toml", "xml", "csv", "sql", "db", "bak", "tmp", "lock",
    "html", "htm", "css", "scss", "js", "mjs", "cjs", "ts", "tsx", "jsx", "vue", "svelte", "rs",
    "py", "go", "java", "kt", "c", "h", "cpp", "hpp", "cc", "cs", "rb", "php", "swift", "dart",
    "pdf", "doc", "docx", "xls", "xlsx", "ppt", "pptx", "zip", "rar", "7z", "tar", "gz", "bz2",
    "xz", "png", "jpg", "jpeg", "gif", "webp", "svg", "ico", "bmp", "tiff", "mp3", "wav", "flac",
    "aac", "ogg", "mp4", "mkv", "avi", "mov", "webm", "apk", "ipa", "dmg", "iso", "img",
];

fn has_common_file_extension(s: &str) -> bool {
    let tail = s.rsplit(['/', '\\']).next().unwrap_or(s);
    if let Some((stem, ext)) = tail.rsplit_once('.') {
        if !stem.is_empty() && !ext.is_empty() && ext.len() <= 6 {
            let ext_lower = ext.to_ascii_lowercase();
            return COMMON_FILE_EXTS.contains(&ext_lower.as_str());
        }
    }
    false
}

fn is_valid_dns_label(label: &str) -> bool {
    let b = label.as_bytes();
    (1..=63).contains(&b.len())
        && b[0].is_ascii_alphanumeric()
        && b[b.len() - 1].is_ascii_alphanumeric()
        && b.iter().all(|c| c.is_ascii_alphanumeric() || *c == b'-')
}

fn is_url_link(s: &str) -> bool {
    if s.chars().any(char::is_whitespace) || s.len() < 4 {
        return false;
    }
    let lower = s.to_ascii_lowercase();
    // 1. Explicit URL schemes with non-empty authority/target
    for scheme in ["http://", "https://", "ftp://", "ftps://", "ws://", "wss://"] {
        if let Some(rest) = lower.strip_prefix(scheme) {
            return !rest.is_empty() && !rest.starts_with('/');
        }
    }
    if let Some(rest) = lower.strip_prefix("mailto:") {
        return rest.contains('@') && rest.contains('.');
    }
    if lower.starts_with("magnet:?") {
        return lower.len() > 12;
    }

    // 2. Reject Windows/Unix file paths, emails, and obvious filenames
    if s.contains('\\') || s.starts_with('/') || s.starts_with('.') || s.contains('@') {
        return false;
    }

    // 3. Extract host[:port] before first '/', '?', '#'
    let host_port = s.split(['/', '?', '#']).next().unwrap_or("");
    let host = match host_port.rsplit_once(':') {
        Some((h, port)) if !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit()) => h,
        _ => host_port,
    };
    let labels: Vec<&str> = host.split('.').collect();
    if labels.len() < 2 || !labels.iter().all(|l| is_valid_dns_label(l)) {
        return false;
    }
    let tld = labels.last().unwrap().to_ascii_lowercase();
    // Reject if the whole string has no path/query and matches a file extension
    if !s.contains('/') && !s.contains('?') && COMMON_FILE_EXTS.contains(&tld.as_str()) {
        return false;
    }

    // `www.<domain>.<tld>` with at least 3 labels
    if labels[0].eq_ignore_ascii_case("www") && labels.len() >= 3 {
        return (2..=12).contains(&tld.len()) && tld.bytes().all(|b| b.is_ascii_alphabetic());
    }

    // Bare domain without scheme: require curated web TLD allowlist + alphabetic domain body
    let has_alpha_host = labels[..labels.len() - 1]
        .iter()
        .any(|l| l.bytes().any(|b| b.is_ascii_alphabetic()));
    has_alpha_host && BARE_DOMAIN_TLDS.contains(&tld.as_str())
}

/// Classifies clipboard text into `Link`, `Password` (digits, 4/6/8-digit OTP codes, mixed secrets), or `Text`.
pub fn classify_clipboard_text(raw: &str) -> ClipboardCategory {
    let s = raw.trim();
    if s.is_empty() {
        return ClipboardCategory::Text;
    }

    if is_url_link(s) {
        return ClipboardCategory::Link;
    }

    if is_password_or_otp(s) {
        return ClipboardCategory::Password;
    }

    ClipboardCategory::Text
}

fn is_password_or_otp(s: &str) -> bool {
    // 1. SMS / message containing explicit verification-code keyword + 4..8-char code token
    let lower = s.to_ascii_lowercase();
    let has_otp_keyword = s.contains("验证码")
        || s.contains("校验码")
        || s.contains("动态码")
        || s.contains("安全码")
        || s.contains("取件码")
        || s.contains("提取码")
        || s.contains("登录码")
        || lower.contains("verification code")
        || lower.contains("security code")
        || lower.contains("passcode")
        || lower.contains("otp");
    if has_otp_keyword {
        for tok in s.split(|c: char| !c.is_ascii_alphanumeric()) {
            let len = tok.len();
            if (4..=8).contains(&len) && tok.bytes().any(|b| b.is_ascii_digit()) {
                return true;
            }
        }
    }

    // 2. Exclude dates, times, IPv4, SemVer / versions, decimals, emails, paths, and filenames
    if is_date_or_time(s) || is_ipv4_or_semver(s) || has_common_file_extension(s) {
        return false;
    }

    // 3. Pure digit string (4..=32 digits, allowing optional '-' or ' ' group separators like "4829", "839201", "123 456")
    let digit_count = s.bytes().filter(|b| b.is_ascii_digit()).count();
    let only_digits_and_sep = s
        .bytes()
        .all(|b| b.is_ascii_digit() || b == b'-' || b == b' ');
    if only_digits_and_sep && (4..=32).contains(&digit_count) && s.len() <= 40 {
        return true;
    }

    // 4. Single-token mixed secret / alphanumeric password (6..=64 ASCII printable chars, or 4..=8 alphanumeric OTP)
    if !s.chars().any(char::is_whitespace) && (4..=64).contains(&s.len()) {
        if s.contains('\\') || s.starts_with('/') || s.contains(":/") || is_email_address(s) {
            return false;
        }
        let all_ascii_printable = s.bytes().all(|b| (0x21..=0x7E).contains(&b));
        if all_ascii_printable {
            let has_digit = s.bytes().any(|b| b.is_ascii_digit());
            let has_alpha = s.bytes().any(|b| b.is_ascii_alphabetic());
            let has_upper = s.bytes().any(|b| b.is_ascii_uppercase());
            let has_lower = s.bytes().any(|b| b.is_ascii_lowercase());
            let has_sym = s.bytes().any(|b| {
                matches!(
                    b,
                    b'!' | b'@' | b'#' | b'$' | b'%' | b'^' | b'&' | b'*' | b'_' | b'-' | b'+' | b'=' | b'?' | b'~'
                )
            });

            // Mixed digits + letters:
            // - length >= 6 (e.g. "Pass2026", "abc123", "aB39xK", "sk-abc12345")
            // - OR 4..=5 char OTP codes with >= 2 digits or mixed case + digit (excludes e.g. "Win11" if only 1 upper + lower + 2 digits? Wait: "A3K9" has 2 digits & upper)
            if has_digit && has_alpha {
                if s.len() >= 6 {
                    return true;
                }
                // Short 4-5 char alphanumeric code: require at least 2 digits and no normal TitleCase word pattern
                let title_word = s.as_bytes()[0].is_ascii_uppercase()
                    && s.bytes().skip(1).take_while(|b| b.is_ascii_alphabetic()).all(|b| b.is_ascii_lowercase())
                    && s.bytes().skip(1).take_while(|b| b.is_ascii_alphabetic()).count() >= 2;
                if digit_count >= 2 && !title_word {
                    return true;
                }
            }
            // Digits + symbols (e.g. "1234#5678")
            if has_digit && has_sym && s.len() >= 5 {
                return true;
            }
            // Mixed-case letters + password symbols (e.g. "MyPass!@#", length >= 6)
            if has_upper && has_lower && has_sym && s.len() >= 6 {
                return true;
            }
        }
    }

    false
}

fn is_email_address(s: &str) -> bool {
    let Some((local, domain)) = s.split_once('@') else {
        return false;
    };
    if local.is_empty() || domain.is_empty() || domain.contains('@') {
        return false;
    }
    let local_ok = local
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-' | b'+'));
    let labels: Vec<&str> = domain.split('.').collect();
    let domain_ok = labels.len() >= 2
        && labels.iter().all(|l| is_valid_dns_label(l))
        && labels
            .last()
            .is_some_and(|tld| (2..=12).contains(&tld.len()) && tld.bytes().all(|b| b.is_ascii_alphabetic()));
    local_ok && domain_ok
}

fn is_ipv4_or_semver(s: &str) -> bool {
    let trimmed = s.strip_prefix('v').or_else(|| s.strip_prefix('V')).unwrap_or(s);
    let parts: Vec<&str> = trimmed.split('.').collect();
    // Version numbers like 0.9.0 / v1.2.3 / 10.0.26200.1 or IPv4 like 192.168.1.1
    if (2..=4).contains(&parts.len())
        && parts
            .iter()
            .all(|p| !p.is_empty() && p.len() <= 5 && p.bytes().all(|b| b.is_ascii_digit()))
    {
        return true;
    }
    false
}

fn is_date_or_time(s: &str) -> bool {
    let b = s.as_bytes();
    // YYYY-MM-DD or YYYY/MM/DD
    if b.len() == 10
        && (b[4] == b'-' || b[4] == b'/')
        && b[7] == b[4]
        && b[0..4].iter().all(|c| c.is_ascii_digit())
        && b[5..7].iter().all(|c| c.is_ascii_digit())
        && b[8..10].iter().all(|c| c.is_ascii_digit())
    {
        return true;
    }
    // HH:MM:SS
    if b.len() == 8
        && b[2] == b':'
        && b[5] == b':'
        && b[0..2].iter().all(|c| c.is_ascii_digit())
        && b[3..5].iter().all(|c| c.is_ascii_digit())
        && b[6..8].iter().all(|c| c.is_ascii_digit())
    {
        return true;
    }
    false
}

fn collapse_whitespace(s: &str, max_chars: usize) -> String {
    let mut out = String::with_capacity(s.len().min(256));
    let mut prev_space = false;
    let mut count = 0usize;
    for ch in s.trim().chars() {
        if ch.is_whitespace() {
            if !prev_space {
                out.push(' ');
                prev_space = true;
                count += 1;
            }
        } else {
            out.push(ch);
            prev_space = false;
            count += 1;
        }
        if count >= max_chars {
            break;
        }
    }
    out
}

fn build_preview(text: &str, max_chars: usize) -> String {
    let clean = collapse_whitespace(text, max_chars + 1);
    if clean.chars().count() <= max_chars {
        clean
    } else {
        let mut s: String = clean.chars().take(max_chars.saturating_sub(1)).collect();
        s.push('…');
        s
    }
}

fn build_compact_preview(text: &str) -> String {
    let clean = collapse_whitespace(text, 64);
    if let Some(rest) = clean
        .strip_prefix("https://")
        .or_else(|| clean.strip_prefix("http://"))
    {
        let host = rest.split('/').next().unwrap_or(rest);
        let host = host.strip_prefix("www.").unwrap_or(host);
        return build_preview(host, 10);
    }
    build_preview(&clean, 7)
}

fn register_format(name: &str) -> u32 {
    #[link(name = "user32")]
    extern "system" {
        fn RegisterClipboardFormatW(lpszformat: *const u16) -> u32;
    }
    let wide: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
    unsafe { RegisterClipboardFormatW(wide.as_ptr()) }
}

fn get_clipboard_sequence_number() -> u32 {
    #[link(name = "user32")]
    extern "system" {
        fn GetClipboardSequenceNumber() -> u32;
    }
    unsafe { GetClipboardSequenceNumber() }
}

fn add_clipboard_listener(hwnd: HWND) -> bool {
    #[link(name = "user32")]
    extern "system" {
        fn AddClipboardFormatListener(hwnd: *mut c_void) -> i32;
    }
    unsafe { AddClipboardFormatListener(hwnd.0) != 0 }
}

fn remove_clipboard_listener(hwnd: HWND) {
    #[link(name = "user32")]
    extern "system" {
        fn RemoveClipboardFormatListener(hwnd: *mut c_void) -> i32;
    }
    unsafe {
        let _ = RemoveClipboardFormatListener(hwnd.0);
    }
}

fn empty_system_clipboard() {
    #[link(name = "user32")]
    extern "system" {
        fn OpenClipboard(hwnd: *mut c_void) -> i32;
        fn EmptyClipboard() -> i32;
        fn CloseClipboard() -> i32;
    }
    unsafe {
        if OpenClipboard(std::ptr::null_mut()) != 0 {
            let _ = EmptyClipboard();
            let _ = CloseClipboard();
        }
    }
}

fn read_system_clipboard_live() -> Option<LiveClipboardData> {
    #[link(name = "user32")]
    extern "system" {
        fn IsClipboardFormatAvailable(format: u32) -> i32;
        fn OpenClipboard(hwnd: *mut c_void) -> i32;
        fn CloseClipboard() -> i32;
        fn GetClipboardData(format: u32) -> *mut c_void;
    }
    #[link(name = "kernel32")]
    extern "system" {
        fn GlobalLock(hmem: *mut c_void) -> *const u16;
        fn GlobalUnlock(hmem: *mut c_void) -> i32;
        fn GlobalSize(hmem: *mut c_void) -> usize;
    }
    unsafe {
        let has_dib = IsClipboardFormatAvailable(CF_DIB) != 0;
        let has_txt = IsClipboardFormatAvailable(CF_UNICODETEXT) != 0;
        if !has_dib && !has_txt {
            return None;
        }
        if OpenClipboard(std::ptr::null_mut()) == 0 {
            return None;
        }
        let result = if has_dib {
            let handle = GetClipboardData(CF_DIB);
            if !handle.is_null() {
                let sz = GlobalSize(handle);
                if sz >= 40 && sz <= MAX_FALLBACK_DIB_BYTES {
                    let ptr = GlobalLock(handle) as *const u8;
                    let out = if !ptr.is_null() {
                        let bytes = std::slice::from_raw_parts(ptr, sz).to_vec();
                        let _ = GlobalUnlock(handle);
                        let thumb = decode_dib_thumbnail(&bytes);
                        Some(LiveClipboardData::Image {
                            thumb,
                            dib: Arc::from(bytes),
                        })
                    } else {
                        None
                    };
                    out
                } else {
                    None
                }
            } else {
                None
            }
        } else {
            let handle = GetClipboardData(CF_UNICODETEXT);
            if !handle.is_null() {
                let ptr = GlobalLock(handle);
                let out = if !ptr.is_null() {
                    let mut len = 0usize;
                    while len < MAX_FALLBACK_TEXT_CHARS && *ptr.add(len) != 0 {
                        len += 1;
                    }
                    let text = String::from_utf16_lossy(std::slice::from_raw_parts(ptr, len));
                    let _ = GlobalUnlock(handle);
                    if text.trim().is_empty() {
                        None
                    } else {
                        Some(LiveClipboardData::Text(text))
                    }
                } else {
                    None
                };
                out
            } else {
                None
            }
        };
        let _ = CloseClipboard();
        result
    }
}

fn write_system_clipboard_text(text: &str) -> bool {
    #[link(name = "user32")]
    extern "system" {
        fn OpenClipboard(hwnd: *mut c_void) -> i32;
        fn EmptyClipboard() -> i32;
        fn CloseClipboard() -> i32;
        fn SetClipboardData(format: u32, hmem: *mut c_void) -> *mut c_void;
    }
    #[link(name = "kernel32")]
    extern "system" {
        fn GlobalAlloc(flags: u32, bytes: usize) -> *mut c_void;
        fn GlobalFree(hmem: *mut c_void) -> *mut c_void;
        fn GlobalLock(hmem: *mut c_void) -> *const u16;
        fn GlobalUnlock(hmem: *mut c_void) -> i32;
    }
    let wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
    let bytes = wide.len() * std::mem::size_of::<u16>();
    unsafe {
        if OpenClipboard(std::ptr::null_mut()) == 0 {
            return false;
        }
        let _ = EmptyClipboard();
        let hmem = GlobalAlloc(GMEM_MOVEABLE, bytes);
        if hmem.is_null() {
            let _ = CloseClipboard();
            return false;
        }
        let dst = GlobalLock(hmem) as *mut u16;
        if dst.is_null() {
            let _ = GlobalFree(hmem);
            let _ = CloseClipboard();
            return false;
        }
        std::ptr::copy_nonoverlapping(wide.as_ptr(), dst, wide.len());
        let _ = GlobalUnlock(hmem);
        let ok = !SetClipboardData(CF_UNICODETEXT, hmem).is_null();
        if !ok {
            let _ = GlobalFree(hmem);
        }
        let _ = CloseClipboard();
        ok
    }
}

fn write_system_clipboard_dib(dib: &[u8]) -> bool {
    #[link(name = "user32")]
    extern "system" {
        fn OpenClipboard(hwnd: *mut c_void) -> i32;
        fn EmptyClipboard() -> i32;
        fn CloseClipboard() -> i32;
        fn SetClipboardData(format: u32, hmem: *mut c_void) -> *mut c_void;
    }
    #[link(name = "kernel32")]
    extern "system" {
        fn GlobalAlloc(flags: u32, bytes: usize) -> *mut c_void;
        fn GlobalFree(hmem: *mut c_void) -> *mut c_void;
        fn GlobalLock(hmem: *mut c_void) -> *const u16;
        fn GlobalUnlock(hmem: *mut c_void) -> i32;
    }
    unsafe {
        if OpenClipboard(std::ptr::null_mut()) == 0 {
            return false;
        }
        let _ = EmptyClipboard();
        let hmem = GlobalAlloc(GMEM_MOVEABLE, dib.len());
        if hmem.is_null() {
            let _ = CloseClipboard();
            return false;
        }
        let dst = GlobalLock(hmem) as *mut u8;
        if dst.is_null() {
            let _ = GlobalFree(hmem);
            let _ = CloseClipboard();
            return false;
        }
        std::ptr::copy_nonoverlapping(dib.as_ptr(), dst, dib.len());
        let _ = GlobalUnlock(hmem);
        let ok = !SetClipboardData(CF_DIB, hmem).is_null();
        if !ok {
            let _ = GlobalFree(hmem);
        }
        let _ = CloseClipboard();
        ok
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compact_preview_extracts_url_host_and_collapses_whitespace() {
        assert_eq!(
            build_compact_preview("https://www.github.com/GEORGEWWWU/Wacisland"),
            "github.com"
        );
        assert_eq!(build_compact_preview("  hello\n\tworld  "), "hello …");
    }

    #[test]
    fn all_filter_preserves_chronological_order_without_hoisting_pinned() {
        let snap = ClipboardSnapshot {
            entries: vec![
                ClipboardEntry {
                    id: 1,
                    system_id: "a".into(),
                    content: ClipboardContent::Text {
                        preview: "Newest".into(),
                        char_count: 6,
                        fallback_text: None,
                    },
                    category: ClipboardCategory::Text,
                    compact_preview: "Newest".into(),
                    pinned: false,
                },
                ClipboardEntry {
                    id: 2,
                    system_id: "b".into(),
                    content: ClipboardContent::Text {
                        preview: "PinnedOld".into(),
                        char_count: 9,
                        fallback_text: None,
                    },
                    category: ClipboardCategory::Text,
                    compact_preview: "Pinned".into(),
                    pinned: true,
                },
                ClipboardEntry {
                    id: 3,
                    system_id: "c".into(),
                    content: ClipboardContent::Text {
                        preview: "Oldest".into(),
                        char_count: 6,
                        fallback_text: None,
                    },
                    category: ClipboardCategory::Text,
                    compact_preview: "Oldest".into(),
                    pinned: false,
                },
            ],
            ..Default::default()
        };
        assert_eq!(snap.filtered_indices(ClipboardFilter::All), vec![0, 1, 2]);
        assert_eq!(snap.filtered_indices(ClipboardFilter::Pinned), vec![1]);
    }

    #[test]
    fn auto_classifies_links_passwords_otps_and_excludes_filenames() {
        // Real links
        assert_eq!(
            classify_clipboard_text("https://github.com/GEORGEWWWU/Wacisland"),
            ClipboardCategory::Link
        );
        assert_eq!(
            classify_clipboard_text("www.openai.com/docs"),
            ClipboardCategory::Link
        );
        assert_eq!(
            classify_clipboard_text("github.com/GEORGEWWWU/Wacisland"),
            ClipboardCategory::Link
        );
        // Filenames must NEVER be classified as links or passwords!
        assert_eq!(classify_clipboard_text("WacDesign.md"), ClipboardCategory::Text);
        assert_eq!(classify_clipboard_text("Wacisland.exe"), ClipboardCategory::Text);
        assert_eq!(classify_clipboard_text("Wacisland-0.9.0.exe"), ClipboardCategory::Text);
        assert_eq!(classify_clipboard_text("main.rs"), ClipboardCategory::Text);
        assert_eq!(classify_clipboard_text("Cargo.toml"), ClipboardCategory::Text);
        assert_eq!(classify_clipboard_text("config_v2.json"), ClipboardCategory::Text);
        assert_eq!(classify_clipboard_text("README.md"), ClipboardCategory::Text);
        // Dates, versions, IPs, emails are plain text
        assert_eq!(classify_clipboard_text("2026-12-10"), ClipboardCategory::Text);
        assert_eq!(classify_clipboard_text("v0.9.0"), ClipboardCategory::Text);
        assert_eq!(classify_clipboard_text("192.168.1.1"), ClipboardCategory::Text);
        assert_eq!(classify_clipboard_text("Win11"), ClipboardCategory::Text);
        assert_eq!(classify_clipboard_text("user123@example.com"), ClipboardCategory::Text);
        // Passwords & OTPs
        assert_eq!(classify_clipboard_text("4829"), ClipboardCategory::Password);
        assert_eq!(classify_clipboard_text("839201"), ClipboardCategory::Password);
        assert_eq!(classify_clipboard_text("12345678"), ClipboardCategory::Password);
        assert_eq!(classify_clipboard_text("Wac@2026!"), ClipboardCategory::Password);
        assert_eq!(classify_clipboard_text("aB39xK"), ClipboardCategory::Password);
        assert_eq!(classify_clipboard_text("A3K9"), ClipboardCategory::Password);
        assert_eq!(
            classify_clipboard_text("【测试】您的验证码是 692418，5分钟内有效"),
            ClipboardCategory::Password
        );
        assert_eq!(
            classify_clipboard_text("这是一段普通中文备忘录"),
            ClipboardCategory::Text
        );
    }

    #[test]
    fn system_clipboard_history_query_does_not_panic() {
        let enabled = is_system_history_enabled();
        let res = run_on_mta(|| query_system_clipboard_history(10, &HashMap::new()));
        match res {
            SystemHistoryQuery::Success(items) => {
                eprintln!("WinRT system clipboard history SUCCESS: enabled={enabled}, count={}", items.len());
            }
            SystemHistoryQuery::Disabled => {
                eprintln!("WinRT system clipboard history DISABLED: enabled={enabled}");
            }
            SystemHistoryQuery::AccessDenied => {
                eprintln!("WinRT system clipboard history ACCESS_DENIED: enabled={enabled}");
            }
        }
    }
}
