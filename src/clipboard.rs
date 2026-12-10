use std::ffi::c_void;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use windows::Win32::Foundation::HWND;

pub const WM_CLIPBOARDUPDATE: u32 = 0x031D;
const CF_UNICODETEXT: u32 = 13;
const GMEM_MOVEABLE: u32 = 0x0002;
const MAX_ENTRY_CHARS: usize = 2048;
const MAX_PINNED_PERSIST: usize = 16;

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
    /// Flat monochrome 3-row list with mouse-wheel scroll, click-to-copy, pin & delete.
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

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClipboardEntry {
    pub id: u64,
    pub text: String,
    pub preview: String,
    pub compact_preview: String,
    pub pinned: bool,
}

#[derive(Debug, Clone, Default)]
pub struct ClipboardSnapshot {
    pub entries: Vec<ClipboardEntry>,
    pub revision: u64,
    pub just_copied_until: Option<Instant>,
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

    pub fn filtered_indices(&self, pinned_only: bool) -> Vec<usize> {
        self.entries
            .iter()
            .enumerate()
            .filter(|(_, e)| !pinned_only || e.pinned)
            .map(|(i, _)| i)
            .collect()
    }
}

/// Zero-thread, event-driven (`WM_CLIPBOARDUPDATE`) local clipboard history store.
pub struct ClipboardStore {
    snapshot: ClipboardSnapshot,
    next_id: u64,
    last_seq: u32,
    exclude_fmt: u32,
    history_fmt: u32,
    listening: bool,
}

impl ClipboardStore {
    pub fn new(initial_pinned: &[String]) -> Self {
        let mut store = Self {
            snapshot: ClipboardSnapshot::default(),
            next_id: 1,
            last_seq: get_clipboard_sequence_number(),
            exclude_fmt: register_format("ExcludeClipboardContentFromMonitorProcessing"),
            history_fmt: register_format("CanIncludeInClipboardHistory"),
            listening: false,
        };
        for text in initial_pinned.iter().take(MAX_PINNED_PERSIST) {
            store.insert_text(text.clone(), true, 50);
        }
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
        let Some(text) = read_system_clipboard_text() else {
            return false;
        };
        self.insert_text(text, false, max_items)
    }

    pub fn insert_text(&mut self, raw: String, pinned: bool, max_items: usize) -> bool {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return false;
        }
        let text = truncate_chars(&raw, MAX_ENTRY_CHARS);
        let max_items = max_items.clamp(5, 100);

        // Deduplicate: if exact text already exists, preserve its pinned state and bubble to top of its group.
        let mut preserve_pin = pinned;
        if let Some(pos) = self.snapshot.entries.iter().position(|e| e.text == text) {
            preserve_pin |= self.snapshot.entries[pos].pinned;
            self.snapshot.entries.remove(pos);
        }

        let preview = build_preview(&text, 56);
        let compact_preview = build_compact_preview(&text);
        let id = self.next_id;
        self.next_id = self.next_id.wrapping_add(1);
        let entry = ClipboardEntry {
            id,
            text,
            preview,
            compact_preview,
            pinned: preserve_pin,
        };

        if preserve_pin {
            self.snapshot.entries.insert(0, entry);
        } else {
            let insert_at = self
                .snapshot
                .entries
                .iter()
                .position(|e| !e.pinned)
                .unwrap_or(self.snapshot.entries.len());
            self.snapshot.entries.insert(insert_at, entry);
        }

        self.trim_to_limit(max_items);
        self.snapshot.revision = self.snapshot.revision.wrapping_add(1);
        true
    }

    pub fn enforce_limit(&mut self, max_items: usize) -> bool {
        let before = self.snapshot.entries.len();
        self.trim_to_limit(max_items.clamp(5, 100));
        if self.snapshot.entries.len() != before {
            self.snapshot.revision = self.snapshot.revision.wrapping_add(1);
            true
        } else {
            false
        }
    }

    fn trim_to_limit(&mut self, max_items: usize) {
        while self.snapshot.entries.len() > max_items {
            // Evict oldest unpinned entry first; never evict pinned entries unless pinned > max_items.
            if let Some(idx) = self.snapshot.entries.iter().rposition(|e| !e.pinned) {
                self.snapshot.entries.remove(idx);
            } else {
                break;
            }
        }
    }

    /// Copies the entry with `id` back to the Windows clipboard without re-triggering capture.
    pub fn copy_entry_by_id(&mut self, id: u64) -> bool {
        let Some(text) = self
            .snapshot
            .entries
            .iter()
            .find(|e| e.id == id)
            .map(|e| e.text.clone())
        else {
            return false;
        };
        if write_system_clipboard_text(&text) {
            self.last_seq = get_clipboard_sequence_number();
            self.snapshot.just_copied_until = Some(Instant::now() + Duration::from_millis(1200));
            self.snapshot.revision = self.snapshot.revision.wrapping_add(1);
            true
        } else {
            false
        }
    }

    /// Toggles pinned state of entry `id`. Returns `true` if changed.
    pub fn toggle_pin_by_id(&mut self, id: u64) -> bool {
        let Some(pos) = self.snapshot.entries.iter().position(|e| e.id == id) else {
            return false;
        };
        let mut entry = self.snapshot.entries.remove(pos);
        entry.pinned = !entry.pinned;
        if entry.pinned {
            self.snapshot.entries.insert(0, entry);
        } else {
            let insert_at = self
                .snapshot
                .entries
                .iter()
                .position(|e| !e.pinned)
                .unwrap_or(self.snapshot.entries.len());
            self.snapshot.entries.insert(insert_at, entry);
        }
        self.snapshot.revision = self.snapshot.revision.wrapping_add(1);
        true
    }

    /// Deletes entry `id`. Returns `true` if it was pinned (so config can persist).
    pub fn delete_by_id(&mut self, id: u64) -> Option<bool> {
        let pos = self.snapshot.entries.iter().position(|e| e.id == id)?;
        let removed = self.snapshot.entries.remove(pos);
        self.snapshot.revision = self.snapshot.revision.wrapping_add(1);
        Some(removed.pinned)
    }

    /// Clears all unpinned entries. Returns `true` if any were removed.
    pub fn clear_unpinned(&mut self) -> bool {
        let before = self.snapshot.entries.len();
        self.snapshot.entries.retain(|e| e.pinned);
        if self.snapshot.entries.len() != before {
            self.snapshot.revision = self.snapshot.revision.wrapping_add(1);
            true
        } else {
            false
        }
    }

    pub fn export_pinned(&self) -> Vec<String> {
        self.snapshot
            .entries
            .iter()
            .filter(|e| e.pinned)
            .take(MAX_PINNED_PERSIST)
            .map(|e| e.text.clone())
            .collect()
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

fn truncate_chars(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        s.to_string()
    } else {
        s.chars().take(max_chars).collect()
    }
}

fn collapse_whitespace(s: &str) -> String {
    let mut out = String::with_capacity(s.len().min(128));
    let mut prev_space = false;
    for ch in s.trim().chars() {
        if ch.is_whitespace() {
            if !prev_space {
                out.push(' ');
                prev_space = true;
            }
        } else {
            out.push(ch);
            prev_space = false;
        }
        if out.len() >= 160 {
            break;
        }
    }
    out
}

fn build_preview(text: &str, max_chars: usize) -> String {
    let clean = collapse_whitespace(text);
    if clean.chars().count() <= max_chars {
        clean
    } else {
        let mut s: String = clean.chars().take(max_chars.saturating_sub(1)).collect();
        s.push('…');
        s
    }
}

fn build_compact_preview(text: &str) -> String {
    let clean = collapse_whitespace(text);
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

fn read_system_clipboard_text() -> Option<String> {
    #[link(name = "user32")]
    extern "system" {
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
        if OpenClipboard(std::ptr::null_mut()) == 0 {
            return None;
        }
        let handle = GetClipboardData(CF_UNICODETEXT);
        let text = if !handle.is_null() {
            let ptr = GlobalLock(handle);
            let out = if !ptr.is_null() {
                let mut len = 0usize;
                while len < MAX_ENTRY_CHARS && *ptr.add(len) != 0 {
                    len += 1;
                }
                let slice = std::slice::from_raw_parts(ptr, len);
                Some(String::from_utf16_lossy(slice))
            } else {
                None
            };
            let _ = GlobalUnlock(handle);
            out
        } else {
            None
        };
        let _ = CloseClipboard();
        text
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dedupes_respects_limit_and_keeps_pinned_items_on_top() {
        let mut store = ClipboardStore::new(&["Pinned 1".to_string()]);
        assert_eq!(store.snapshot().total_count(), 1);
        assert!(store.snapshot().entries[0].pinned);

        store.insert_text("Alpha".into(), false, 5);
        store.insert_text("Beta".into(), false, 5);
        store.insert_text("Alpha".into(), false, 5); // dedupe bubbles to top of unpinned
        assert_eq!(store.snapshot().entries.len(), 3);
        assert_eq!(store.snapshot().entries[0].text, "Pinned 1");
        assert_eq!(store.snapshot().entries[1].text, "Alpha");
        assert_eq!(store.snapshot().entries[2].text, "Beta");

        // Clear unpinned preserves pinned
        assert!(store.clear_unpinned());
        assert_eq!(store.snapshot().entries.len(), 1);
        assert_eq!(store.snapshot().entries[0].text, "Pinned 1");
    }

    #[test]
    fn compact_preview_extracts_url_host_and_collapses_whitespace() {
        assert_eq!(
            build_compact_preview("https://www.github.com/GEORGEWWWU/Wacisland"),
            "github.com"
        );
        assert_eq!(build_compact_preview("  hello\n\tworld  "), "hello …");
    }
}
