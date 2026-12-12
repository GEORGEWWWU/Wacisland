//! Locate the KuGou installation and the `libcef.dll` it actually loads.
//!
//! Ported from the NPS `NpsMediaCdp` plugin (`Shared/KugouInstall.cs`), itself translated
//! from PlayerCap's `player/kugou/watchdog` (MIT, Copyright (c) 2026 VTB-LINK).  The
//! order is the same: registry uninstall entries → running process → common install
//! directories, and both install layouts are recognised (`libcef.dll` next to
//! `KuGou.exe`, or inside a version subdirectory).

use std::ffi::c_void;
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};

use windows::core::{PCWSTR, PWSTR};
use windows::Win32::Foundation::{ERROR_MORE_DATA, ERROR_NO_MORE_ITEMS, ERROR_SUCCESS};
use windows::Win32::Storage::FileSystem::{
    GetDriveTypeW, GetFileVersionInfoSizeW, GetFileVersionInfoW, GetLogicalDrives, VerQueryValueW,
    VS_FIXEDFILEINFO,
};
use windows::Win32::System::Registry::{
    RegCloseKey, RegEnumKeyExW, RegOpenKeyExW, RegQueryValueExW, HKEY, HKEY_CURRENT_USER,
    HKEY_LOCAL_MACHINE, KEY_READ, KEY_WOW64_32KEY, KEY_WOW64_64KEY, REG_EXPAND_SZ, REG_SAM_FLAGS,
    REG_SZ, REG_VALUE_TYPE,
};

use super::process;
use super::Install;

const EXE_NAME: &str = "KuGou.exe";
const LIBCEF_NAME: &str = "libcef.dll";

/// `DRIVE_FIXED`.
const DRIVE_FIXED: u32 = 3;

/// Uninstall subkey, and its WOW6432Node fallback (the C# `??` order).
const UNINSTALL_KEY: &str = r"SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall";
const UNINSTALL_KEY_32: &str = r"SOFTWARE\WOW6432Node\Microsoft\Windows\CurrentVersion\Uninstall";

/// Registry value names are short; 512 UTF-16 units is the Windows limit plus slack.
const MAX_REG_NAME_CHARS: usize = 512;

/// Guard against a corrupt registry value reporting an absurd size.
const MAX_REG_VALUE_BYTES: u32 = 64 * 1024;

/// Locate one installation; `None` when every candidate fails.
pub(crate) fn find() -> Option<Install> {
    for dir in candidate_dirs() {
        if let Some(install) = try_from_dir(&dir) {
            return Some(install);
        }
    }
    None
}

/// Candidate installation directories in the C# priority order.
fn candidate_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();

    // ① registry uninstall entries (the most precise: the user installed it there).
    if let Some(dir) = from_registry(HKEY_CURRENT_USER, REG_SAM_FLAGS(0)) {
        dirs.push(dir);
    }
    if let Some(dir) = from_registry(HKEY_LOCAL_MACHINE, KEY_WOW64_64KEY) {
        dirs.push(dir);
    }
    if let Some(dir) = from_registry(HKEY_LOCAL_MACHINE, KEY_WOW64_32KEY) {
        dirs.push(dir);
    }

    // ② the running client (the process image path is the ground truth when readable).
    if let Some(dir) = from_process() {
        dirs.push(dir);
    }

    // ③ common install locations on every fixed drive — not only ProgramFiles on C:,
    //    real installs do live on D:/E:.
    let drives = unsafe { GetLogicalDrives() };
    for index in 0..26u32 {
        if drives & (1 << index) == 0 {
            continue;
        }
        let root = format!("{}:\\", (b'A' + index as u8) as char);
        let root_wide = wide(&root);
        if unsafe { GetDriveTypeW(PCWSTR(root_wide.as_ptr())) } != DRIVE_FIXED {
            continue;
        }
        for sub in [
            r"Program Files (x86)\KuGou",
            r"Program Files\KuGou",
            r"Program Files (x86)\Kugou",
            r"KuGou",
        ] {
            dirs.push(PathBuf::from(format!("{root}{sub}")));
        }
    }

    dirs
}

/// Registry uninstall entry whose display name mentions KuGou; returns the directory of
/// its `DisplayIcon`, else its `InstallLocation`.
fn from_registry(root: HKEY, view: REG_SAM_FLAGS) -> Option<PathBuf> {
    let access = REG_SAM_FLAGS(KEY_READ.0 | view.0);

    unsafe {
        let uninstall = match open_subkey(root, UNINSTALL_KEY, access) {
            Some(key) => key,
            None => open_subkey(root, UNINSTALL_KEY_32, access)?,
        };

        let mut result = None;
        let mut index = 0u32;
        loop {
            let mut name = [0u16; MAX_REG_NAME_CHARS];
            let mut length = name.len() as u32;
            let status = RegEnumKeyExW(
                uninstall,
                index,
                PWSTR(name.as_mut_ptr()),
                &mut length,
                None,
                PWSTR::null(),
                None,
                None,
            );
            if status == ERROR_NO_MORE_ITEMS {
                break;
            }
            if status != ERROR_SUCCESS && status != ERROR_MORE_DATA {
                break;
            }
            index += 1;
            if status == ERROR_MORE_DATA {
                continue; // name longer than our buffer: not a KuGou entry we care about
            }

            let name = String::from_utf16_lossy(&name[..length as usize]);
            let Some(item) = open_subkey(uninstall, &name, KEY_READ) else {
                continue;
            };

            let display_name = read_string(item, "DisplayName").unwrap_or_default();
            let lowercase = display_name.to_lowercase();
            if !lowercase.contains("酷狗") && !lowercase.contains("kugou") {
                let _ = RegCloseKey(item);
                continue;
            }

            if let Some(icon) = read_string(item, "DisplayIcon") {
                let icon = icon.trim_matches('"');
                if !icon.is_empty() {
                    if let Some(parent) = Path::new(icon).parent() {
                        if !parent.as_os_str().is_empty() {
                            result = Some(parent.to_path_buf());
                        }
                    }
                }
            }
            if result.is_none() {
                if let Some(location) = read_string(item, "InstallLocation") {
                    if !location.is_empty() {
                        result = Some(PathBuf::from(location));
                    }
                }
            }

            let _ = RegCloseKey(item);
            break;
        }

        let _ = RegCloseKey(uninstall);
        result
    }
}

/// Directory of a running KuGou process.
fn from_process() -> Option<PathBuf> {
    for (_, path) in process::kugou_processes() {
        if let Some(parent) = path.parent() {
            return Some(parent.to_path_buf());
        }
    }
    None
}

/// Build an [`Install`] from one directory, or `None` when it is not a KuGou layout.
pub(crate) fn try_from_dir(dir: &Path) -> Option<Install> {
    if !dir.is_dir() {
        return None;
    }

    let exe_path = dir.join(EXE_NAME);
    if !exe_path.is_file() {
        return None;
    }

    let libcef_path = find_libcef(dir)?;
    let version = read_version(&exe_path);

    Some(Install {
        exe_path,
        dir: dir.to_path_buf(),
        version,
        libcef_path,
    })
}

/// Find `libcef.dll`: directly in the install dir, or in a version subdirectory.
///
/// When several version subdirectories exist, picking "the first one" is wrong: upgrades
/// leave old version directories behind and the loaded DLL is the current one.  Prefer
/// subdirectories that also contain `KuGou.exe` (a complete, launchable version dir); for
/// equally complete candidates take the most recently written `libcef.dll`.
fn find_libcef(dir: &Path) -> Option<PathBuf> {
    let direct = dir.join(LIBCEF_NAME);
    if direct.is_file() {
        return Some(direct);
    }

    let entries = std::fs::read_dir(dir).ok()?;
    let mut best: Option<(PathBuf, i32, std::time::SystemTime)> = None;

    for entry in entries.flatten() {
        let subdir = entry.path();
        if !subdir.is_dir() {
            continue;
        }
        let candidate = subdir.join(LIBCEF_NAME);
        if !candidate.is_file() {
            continue;
        }

        let rank = i32::from(subdir.join(EXE_NAME).is_file());
        let written = std::fs::metadata(&candidate)
            .and_then(|metadata| metadata.modified())
            .unwrap_or(std::time::UNIX_EPOCH);

        let better = match &best {
            None => true,
            Some((_, best_rank, best_written)) => {
                rank > *best_rank || (rank == *best_rank && written > *best_written)
            }
        };
        if better {
            best = Some((candidate, rank, written));
        }
    }

    best.map(|(path, _, _)| path)
}

/// File version (`FileVersionInfo.FileVersion` equivalent), falling back to the version
/// directory name.
pub(crate) fn read_version(exe_path: &Path) -> Option<String> {
    if let Some(version) = file_version(exe_path) {
        return Some(version);
    }
    exe_path
        .parent()
        .and_then(Path::file_name)
        .map(|name| name.to_string_lossy().into_owned())
        .filter(|name| !name.is_empty())
}

/// Version string from the PE version resource, e.g. `20.1.22.27795`.
fn file_version(path: &Path) -> Option<String> {
    let path_wide = wide_path(path);

    unsafe {
        let size = GetFileVersionInfoSizeW(PCWSTR(path_wide.as_ptr()), None);
        if size == 0 {
            return None;
        }

        let mut block = vec![0u8; size as usize];
        if GetFileVersionInfoW(
            PCWSTR(path_wide.as_ptr()),
            0,
            size,
            block.as_mut_ptr() as *mut c_void,
        )
        .is_err()
        {
            return None;
        }

        let mut pointer: *mut c_void = std::ptr::null_mut();
        let mut length = 0u32;
        let query = wide("\\");
        if !VerQueryValueW(
            block.as_ptr() as *const c_void,
            PCWSTR(query.as_ptr()),
            &mut pointer,
            &mut length,
        )
        .as_bool()
        {
            return None;
        }
        if pointer.is_null() || (length as usize) < std::mem::size_of::<VS_FIXEDFILEINFO>() {
            return None;
        }

        let info = std::ptr::read_unaligned(pointer as *const VS_FIXEDFILEINFO);
        let ms = info.dwFileVersionMS;
        let ls = info.dwFileVersionLS;
        Some(format!(
            "{}.{}.{}.{}",
            ms >> 16,
            ms & 0xFFFF,
            ls >> 16,
            ls & 0xFFFF
        ))
    }
}

/// The 10.x line and the 20.x the patch targets are not the same CEF baseline.  Rejecting
/// it explicitly gives a much more useful message than the fingerprint layer's "version
/// unknown".
pub(crate) fn is_unsupported_major(version: Option<&str>) -> bool {
    match version {
        Some(version) => version.trim_start().starts_with("10."),
        None => false,
    }
}

// ---- small Win32 helpers ----

unsafe fn open_subkey(root: HKEY, subkey: &str, access: REG_SAM_FLAGS) -> Option<HKEY> {
    let subkey = wide(subkey);
    let mut handle = HKEY(std::ptr::null_mut());
    let status = unsafe { RegOpenKeyExW(root, PCWSTR(subkey.as_ptr()), 0, access, &mut handle) };
    if status == ERROR_SUCCESS {
        Some(handle)
    } else {
        None
    }
}

/// Read a `REG_SZ` / `REG_EXPAND_SZ` value as a string (expanding `%VAR%` for the latter,
/// which is what `RegistryKey.GetValue` does).
fn read_string(key: HKEY, name: &str) -> Option<String> {
    let name = wide(name);

    unsafe {
        let mut value_type = REG_VALUE_TYPE(0);
        let mut size = 0u32;
        let status = RegQueryValueExW(
            key,
            PCWSTR(name.as_ptr()),
            None,
            Some(&mut value_type),
            None,
            Some(&mut size),
        );
        if status != ERROR_SUCCESS || size == 0 || size > MAX_REG_VALUE_BYTES {
            return None;
        }

        let mut data = vec![0u8; size as usize];
        let mut read = size;
        let status = RegQueryValueExW(
            key,
            PCWSTR(name.as_ptr()),
            None,
            Some(&mut value_type),
            Some(data.as_mut_ptr()),
            Some(&mut read),
        );
        if status != ERROR_SUCCESS {
            return None;
        }
        if value_type != REG_SZ && value_type != REG_EXPAND_SZ {
            return None;
        }

        data.truncate(read as usize);
        let units: Vec<u16> = data
            .chunks_exact(2)
            .map(|pair| u16::from_le_bytes([pair[0], pair[1]]))
            .collect();
        let end = units
            .iter()
            .position(|&unit| unit == 0)
            .unwrap_or(units.len());
        let text = String::from_utf16_lossy(&units[..end]);

        if value_type == REG_EXPAND_SZ {
            Some(expand_env_vars(&text))
        } else {
            Some(text)
        }
    }
}

/// Expand `%NAME%` in a registry string.  `RegistryKey.GetValue` does this for
/// `REG_EXPAND_SZ`; only the environment of the current process is consulted.
fn expand_env_vars(value: &str) -> String {
    let mut expanded = String::with_capacity(value.len());
    let mut rest = value;

    while let Some(start) = rest.find('%') {
        let after = &rest[start + 1..];
        let Some(end) = after.find('%') else {
            break;
        };
        let variable = &after[..end];

        match std::env::var(variable) {
            Ok(replacement) => {
                expanded.push_str(&rest[..start]);
                expanded.push_str(&replacement);
                rest = &after[end + 1..];
            }
            Err(_) => {
                expanded.push_str(&rest[..=start]);
                rest = &rest[start + 1..];
            }
        }
    }

    expanded.push_str(rest);
    expanded
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

fn wide_path(path: &Path) -> Vec<u16> {
    path.as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}
