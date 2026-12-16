use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use windows::core::PCWSTR;
use windows::Win32::System::Registry::{
    RegCloseKey, RegOpenKeyExW, RegQueryValueExW, HKEY, HKEY_CLASSES_ROOT, HKEY_CURRENT_USER,
    KEY_READ, REG_EXPAND_SZ, REG_SZ, REG_VALUE_TYPE,
};
use windows::Win32::UI::WindowsAndMessaging::{DestroyIcon, PrivateExtractIconsW, HICON};

use crate::gfx::album_art::AlbumArt;

pub const MAX_STAGED_FILES: usize = 32;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum FileRelayCompactStyle {
    #[default]
    IconCount,
    IconOnly,
}

impl FileRelayCompactStyle {
    pub fn label_zh(self) -> &'static str {
        match self {
            Self::IconCount => "图标与数量",
            Self::IconOnly => "极简图标",
        }
    }
}

#[derive(Debug, Clone)]
pub struct StagedFile {
    pub id: u64,
    pub path: PathBuf,
    pub name: String,
    pub size_bytes: u64,
    pub is_dir: bool,
    pub icon_key: String,
}

#[derive(Debug, Clone, Default)]
pub struct FileRelaySnapshot {
    pub items: Vec<StagedFile>,
    pub total_size_label: String,
    pub drag_hovering: bool,
    pub revision: u64,
}

#[derive(Default)]
pub struct FileRelayStore {
    next_id: u64,
    revision: u64,
    items: Vec<StagedFile>,
    drag_hovering: bool,
}

impl FileRelayStore {
    pub fn len(&self) -> usize {
        self.items.len()
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    pub fn set_drag_hovering(&mut self, hovering: bool) -> bool {
        if self.drag_hovering == hovering {
            return false;
        }
        self.drag_hovering = hovering;
        self.revision = self.revision.wrapping_add(1);
        true
    }

    /// Records source file paths only — never copies, locks, or modifies file contents.
    pub fn add_paths(&mut self, paths: &[PathBuf]) -> usize {
        let mut added = 0usize;
        for path in paths {
            if path.as_os_str().is_empty() {
                continue;
            }
            let key = path.to_string_lossy().to_ascii_lowercase();
            if self
                .items
                .iter()
                .any(|item| item.path.to_string_lossy().to_ascii_lowercase() == key)
            {
                continue;
            }
            let meta = std::fs::metadata(path).ok();
            let is_dir = meta.as_ref().is_some_and(|m| m.is_dir());
            let size_bytes = if is_dir {
                0
            } else {
                meta.as_ref().map_or(0, |m| m.len())
            };
            let name = path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .filter(|n| !n.is_empty())
                .unwrap_or_else(|| path.to_string_lossy().into_owned());
            let icon_key = compute_icon_key(path, is_dir);
            self.next_id = self.next_id.wrapping_add(1).max(1);
            self.items.insert(
                0,
                StagedFile {
                    id: self.next_id,
                    path: path.clone(),
                    name,
                    size_bytes,
                    is_dir,
                    icon_key,
                },
            );
            added += 1;
        }
        if self.items.len() > MAX_STAGED_FILES {
            self.items.truncate(MAX_STAGED_FILES);
        }
        if added > 0 {
            self.revision = self.revision.wrapping_add(1);
        }
        added
    }

    pub fn remove_id(&mut self, id: u64) -> bool {
        let before = self.items.len();
        self.items.retain(|i| i.id != id);
        if self.items.len() != before {
            self.revision = self.revision.wrapping_add(1);
            true
        } else {
            false
        }
    }

    pub fn remove_paths(&mut self, paths: &[PathBuf]) -> usize {
        if paths.is_empty() {
            return 0;
        }
        let keys: Vec<String> = paths
            .iter()
            .map(|p| p.to_string_lossy().to_ascii_lowercase())
            .collect();
        let before = self.items.len();
        self.items.retain(|i| {
            let k = i.path.to_string_lossy().to_ascii_lowercase();
            !keys.iter().any(|target| target == &k)
        });
        let removed = before.saturating_sub(self.items.len());
        if removed > 0 {
            self.revision = self.revision.wrapping_add(1);
        }
        removed
    }

    pub fn clear(&mut self) -> bool {
        if self.items.is_empty() {
            return false;
        }
        self.items.clear();
        self.revision = self.revision.wrapping_add(1);
        true
    }

    pub fn prune_missing(&mut self) -> bool {
        let before = self.items.len();
        self.items.retain(|i| i.path.exists());
        if self.items.len() != before {
            self.revision = self.revision.wrapping_add(1);
            true
        } else {
            false
        }
    }

    pub fn path_by_index(&self, index: usize) -> Option<PathBuf> {
        self.items.get(index).map(|i| i.path.clone())
    }

    pub fn all_paths(&self) -> Vec<PathBuf> {
        self.items.iter().map(|i| i.path.clone()).collect()
    }

    pub fn snapshot(&self) -> FileRelaySnapshot {
        let total_bytes: u64 = self.items.iter().map(|i| i.size_bytes).sum();
        let total_size_label = if self.items.is_empty() {
            String::new()
        } else if total_bytes > 0 {
            format_file_size(total_bytes)
        } else {
            if crate::i18n::is_english() {
                format!("{} folders", self.items.len())
            } else {
                format!("{} 个文件夹", self.items.len())
            }
        };
        FileRelaySnapshot {
            items: self.items.clone(),
            total_size_label,
            drag_hovering: self.drag_hovering,
            revision: self.revision,
        }
    }
}

pub fn format_file_size(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = 1024.0 * 1024.0;
    const GB: f64 = 1024.0 * 1024.0 * 1024.0;
    let b = bytes as f64;
    if b >= GB {
        format!("{:.1} GB", b / GB)
    } else if b >= MB {
        format!("{:.1} MB", b / MB)
    } else if b >= KB {
        format!("{:.0} KB", (b / KB).max(1.0))
    } else {
        format!("{} B", bytes)
    }
}

fn compute_icon_key(path: &Path, is_dir: bool) -> String {
    if is_dir {
        return "@dir".to_string();
    }
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    match ext.as_str() {
        "exe" | "ico" | "cur" | "scr" | "msi" | "lnk" => {
            path.to_string_lossy().to_ascii_lowercase()
        }
        "" => "@file".to_string(),
        _ => format!(".{ext}"),
    }
}

/// Zero-Shell native icon extractor: resolves the file's real Windows icon via
/// `RegOpenKeyExW` + `PrivateExtractIconsW` (never loads heavy Shell/XAML/ThumbCache DLLs).
/// Caller caches bitmaps only while the FileRelay card is open and releases on collapse.
pub fn extract_file_icon(path: &Path, is_dir: bool) -> Option<AlbumArt> {
    if is_dir {
        return extract_icon_at("%SystemRoot%\\System32\\imageres.dll", -3)
            .or_else(|| extract_icon_at("%SystemRoot%\\System32\\shell32.dll", -4));
    }

    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();

    if matches!(ext.as_str(), "exe" | "ico" | "cur" | "scr") {
        if let Some(s) = path.to_str() {
            if let Some(art) = extract_icon_at(s, 0) {
                return Some(art);
            }
        }
    }

    if !ext.is_empty() {
        let dot_ext = format!(".{ext}");
        let prog_id = read_reg_string(
            HKEY_CURRENT_USER,
            &format!("Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\FileExts\\{dot_ext}\\UserChoice"),
            Some("ProgId"),
        )
        .or_else(|| read_reg_string(HKEY_CLASSES_ROOT, &dot_ext, None));

        if let Some(pid) = prog_id.filter(|s| !s.is_empty()) {
            if let Some(spec) = read_reg_string(HKEY_CLASSES_ROOT, &format!("{pid}\\DefaultIcon"), None) {
                if let Some((file, idx)) = parse_icon_location(&spec) {
                    if file != "%1" {
                        if let Some(art) = extract_icon_at(&file, idx) {
                            return Some(art);
                        }
                    }
                }
            }
            if let Some(cmd) = read_reg_string(
                HKEY_CLASSES_ROOT,
                &format!("{pid}\\shell\\open\\command"),
                None,
            ) {
                if let Some(exe) = parse_command_exe(&cmd) {
                    if let Some(art) = extract_icon_at(&exe, 0) {
                        return Some(art);
                    }
                }
            }
        }
    }

    extract_icon_at("%SystemRoot%\\System32\\imageres.dll", -2)
        .or_else(|| extract_icon_at("%SystemRoot%\\System32\\shell32.dll", 0))
}

fn expand_env_vars(raw: &str) -> String {
    if !raw.contains('%') {
        return raw.to_string();
    }
    let mut out = String::with_capacity(raw.len());
    let mut rest = raw;
    while let Some(start) = rest.find('%') {
        out.push_str(&rest[..start]);
        let after = &rest[start + 1..];
        if let Some(end) = after.find('%') {
            let var = &after[..end];
            if !var.is_empty() {
                if let Ok(val) = std::env::var(var) {
                    out.push_str(&val);
                } else {
                    out.push('%');
                    out.push_str(var);
                    out.push('%');
                }
            }
            rest = &after[end + 1..];
        } else {
            out.push('%');
            rest = after;
            break;
        }
    }
    out.push_str(rest);
    out
}

fn parse_icon_location(raw: &str) -> Option<(String, i32)> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let (path_part, idx_part) = match trimmed.rfind(',') {
        Some(comma) => (&trimmed[..comma], Some(trimmed[comma + 1..].trim())),
        None => (trimmed, None),
    };
    let clean_path = path_part.trim().trim_matches('"').trim();
    if clean_path.is_empty() {
        return None;
    }
    let index = idx_part.and_then(|s| s.parse::<i32>().ok()).unwrap_or(0);
    Some((clean_path.to_string(), index))
}

fn parse_command_exe(cmd: &str) -> Option<String> {
    let s = cmd.trim();
    if let Some(rest) = s.strip_prefix('"') {
        let end = rest.find('"')?;
        let exe = rest[..end].trim();
        (!exe.is_empty()).then(|| exe.to_string())
    } else {
        let exe = s.split_whitespace().next()?;
        (!exe.is_empty()).then(|| exe.to_string())
    }
}

fn read_reg_string(root: HKEY, subkey: &str, value_name: Option<&str>) -> Option<String> {
    let sub_w: Vec<u16> = subkey.encode_utf16().chain(Some(0)).collect();
    let val_w: Option<Vec<u16>> = value_name.map(|v| v.encode_utf16().chain(Some(0)).collect());
    unsafe {
        let mut hkey = HKEY::default();
        if RegOpenKeyExW(root, PCWSTR(sub_w.as_ptr()), 0, KEY_READ, &mut hkey).is_err() {
            return None;
        }
        let mut kind = REG_VALUE_TYPE(0);
        let mut bytes = [0u8; 1024];
        let mut len = bytes.len() as u32;
        let ok = RegQueryValueExW(
            hkey,
            val_w.as_ref().map_or(PCWSTR::null(), |v| PCWSTR(v.as_ptr())),
            None,
            Some(&mut kind),
            Some(bytes.as_mut_ptr()),
            Some(&mut len),
        )
        .is_ok();
        let _ = RegCloseKey(hkey);
        if !ok || len < 2 || (kind != REG_SZ && kind != REG_EXPAND_SZ) {
            return None;
        }
        let u16_len = (len as usize) / 2;
        let mut wbuf = Vec::with_capacity(u16_len);
        for chunk in bytes[..u16_len * 2].chunks_exact(2) {
            let ch = u16::from_le_bytes([chunk[0], chunk[1]]);
            if ch == 0 {
                break;
            }
            wbuf.push(ch);
        }
        let s = String::from_utf16_lossy(&wbuf);
        (!s.is_empty()).then_some(s)
    }
}

fn extract_icon_at(path: &str, index: i32) -> Option<AlbumArt> {
    let expanded = expand_env_vars(path);
    let utf16: Vec<u16> = expanded.encode_utf16().collect();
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
            index,
            48,
            48,
            Some(&mut hicons),
            Some(&mut icon_id),
            0,
        );
        if count == 0 || count == u32::MAX || hicons[0].is_invalid() {
            return None;
        }
        let art = AlbumArt::from_hicon(hicons[0]);
        let _ = DestroyIcon(hicons[0]);
        art
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn store_deduplicates_paths_and_removes_moved_items() {
        let mut store = FileRelayStore::default();
        let p1 = PathBuf::from("I:\\Demo\\report.pdf");
        let p2 = PathBuf::from("I:\\Demo\\photo.PNG");
        assert_eq!(store.add_paths(&[p1.clone(), p2.clone()]), 2);
        assert_eq!(store.add_paths(&[PathBuf::from("i:\\demo\\report.pdf")]), 0);
        assert_eq!(store.len(), 2);
        assert_eq!(store.snapshot().items[0].icon_key, ".png");
        assert_eq!(store.snapshot().items[1].icon_key, ".pdf");

        assert_eq!(store.remove_paths(&[p1]), 1);
        assert_eq!(store.len(), 1);
        assert!(store.clear());
        assert!(store.is_empty());
    }

    #[test]
    fn parse_icon_location_handles_quotes_and_negative_indices() {
        assert_eq!(
            parse_icon_location("\"%SystemRoot%\\System32\\imageres.dll\",-3"),
            Some(("%SystemRoot%\\System32\\imageres.dll".to_string(), -3))
        );
        assert_eq!(
            parse_icon_location("C:\\App\\tool.exe,0"),
            Some(("C:\\App\\tool.exe".to_string(), 0))
        );
    }

    #[test]
    fn format_file_size_formats_units_cleanly() {
        assert_eq!(format_file_size(512), "512 B");
        assert_eq!(format_file_size(2048), "2 KB");
        assert_eq!(format_file_size(3 * 1024 * 1024), "3.0 MB");
        assert_eq!(format_file_size(2 * 1024 * 1024 * 1024), "2.0 GB");
    }
}
