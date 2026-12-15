use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileKind {
    Folder,
    Image,
    Video,
    Audio,
    Archive,
    Code,
    Document,
    Other,
}

impl FileKind {
    pub fn from_path(path: &Path, is_dir: bool) -> Self {
        if is_dir {
            return Self::Folder;
        }
        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        match ext.as_str() {
            "png" | "jpg" | "jpeg" | "webp" | "gif" | "bmp" | "ico" | "svg" | "heic" | "avif" => {
                Self::Image
            }
            "mp4" | "mkv" | "mov" | "avi" | "webm" | "wmv" | "flv" => Self::Video,
            "mp3" | "flac" | "wav" | "ogg" | "m4a" | "aac" | "opus" => Self::Audio,
            "zip" | "7z" | "rar" | "tar" | "gz" | "xz" | "zst" => Self::Archive,
            "rs" | "ts" | "tsx" | "js" | "jsx" | "py" | "go" | "c" | "cpp" | "h" | "hpp"
            | "java" | "cs" | "json" | "toml" | "yaml" | "yml" | "xml" | "html" | "css" | "sh"
            | "ps1" => Self::Code,
            "pdf" | "doc" | "docx" | "xls" | "xlsx" | "ppt" | "pptx" | "txt" | "md" | "csv" => {
                Self::Document
            }
            _ => Self::Other,
        }
    }

    pub fn badge_rgb(self, dark: bool) -> (f32, f32, f32) {
        match (self, dark) {
            (Self::Folder, true) => (0.98, 0.75, 0.14),
            (Self::Folder, false) => (0.85, 0.47, 0.02),
            (Self::Image, true) => (0.22, 0.74, 0.97),
            (Self::Image, false) => (0.01, 0.52, 0.78),
            (Self::Video, true) => (0.65, 0.55, 0.98),
            (Self::Video, false) => (0.49, 0.23, 0.93),
            (Self::Audio, true) => (0.98, 0.44, 0.52),
            (Self::Audio, false) => (0.88, 0.11, 0.28),
            (Self::Archive, true) => (0.98, 0.57, 0.24),
            (Self::Archive, false) => (0.92, 0.35, 0.05),
            (Self::Code, true) => (0.20, 0.83, 0.60),
            (Self::Code, false) => (0.02, 0.59, 0.41),
            (Self::Document, true) => (0.38, 0.65, 0.98),
            (Self::Document, false) => (0.15, 0.39, 0.92),
            (Self::Other, true) => (0.65, 0.70, 0.78),
            (Self::Other, false) => (0.38, 0.43, 0.50),
        }
    }
}

#[derive(Debug, Clone)]
pub struct StagedFile {
    pub id: u64,
    pub path: PathBuf,
    pub name: String,
    pub ext: String,
    pub size_bytes: u64,
    pub size_label: String,
    pub kind: FileKind,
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
            let ext = if is_dir {
                "DIR".to_string()
            } else {
                path.extension()
                    .and_then(|e| e.to_str())
                    .map(|e| e.chars().take(4).collect::<String>().to_ascii_uppercase())
                    .filter(|e| !e.is_empty())
                    .unwrap_or_else(|| "FILE".to_string())
            };
            let kind = FileKind::from_path(path, is_dir);
            let size_label = if is_dir {
                "文件夹".to_string()
            } else {
                format_file_size(size_bytes)
            };
            self.next_id = self.next_id.wrapping_add(1).max(1);
            self.items.insert(
                0,
                StagedFile {
                    id: self.next_id,
                    path: path.clone(),
                    name,
                    ext,
                    size_bytes,
                    size_label,
                    kind,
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
            format!("{} 个文件夹", self.items.len())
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn store_deduplicates_paths_and_removes_moved_items() {
        let mut store = FileRelayStore::default();
        let p1 = PathBuf::from("I:\\Demo\\report.pdf");
        let p2 = PathBuf::from("I:\\Demo\\photo.PNG");
        assert_eq!(store.add_paths(&[p1.clone(), p2.clone()]), 2);
        // Case-insensitive dedup on Windows
        assert_eq!(store.add_paths(&[PathBuf::from("i:\\demo\\report.pdf")]), 0);
        assert_eq!(store.len(), 2);
        assert_eq!(store.snapshot().items[0].ext, "PNG");
        assert_eq!(store.snapshot().items[0].kind, FileKind::Image);
        assert_eq!(store.snapshot().items[1].ext, "PDF");
        assert_eq!(store.snapshot().items[1].kind, FileKind::Document);

        assert_eq!(store.remove_paths(&[p1]), 1);
        assert_eq!(store.len(), 1);
        assert!(store.clear());
        assert!(store.is_empty());
    }

    #[test]
    fn format_file_size_formats_units_cleanly() {
        assert_eq!(format_file_size(512), "512 B");
        assert_eq!(format_file_size(2048), "2 KB");
        assert_eq!(format_file_size(3 * 1024 * 1024), "3.0 MB");
        assert_eq!(format_file_size(2 * 1024 * 1024 * 1024), "2.0 GB");
    }
}
