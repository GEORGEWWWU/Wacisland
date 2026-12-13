use std::fs;
use std::path::{Path, PathBuf};

use windows::core::{Interface, GUID, HSTRING, PCWSTR};
use windows::Win32::Storage::FileSystem::WIN32_FIND_DATAW;
use windows::Win32::System::Com::{CoCreateInstance, IPersistFile, CLSCTX_INPROC_SERVER, STGM_READWRITE};
use windows::Win32::UI::Shell::IShellLinkW;

const CLSID_SHELL_LINK: GUID = GUID::from_u128(0x00021401_0000_0000_c000_000000000046);
const NETEASE_FLAGS: &str = "--remote-debugging-port=9222 --disable-backgrounding-occluded-windows --disable-renderer-backgrounding --disable-background-timer-throttling";
const BILIBILI_FLAGS: &str = "--remote-debugging-port=9333";

fn shortcut_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    for key in ["APPDATA", "ProgramData"] {
        if let Ok(base) = std::env::var(key) {
            dirs.push(PathBuf::from(base).join("Microsoft\\Windows\\Start Menu\\Programs"));
        }
    }
    for key in ["USERPROFILE", "PUBLIC"] {
        if let Ok(base) = std::env::var(key) {
            dirs.push(PathBuf::from(base).join("Desktop"));
        }
    }
    dirs
}

fn collect_links(dir: &Path, depth: u8, out: &mut Vec<PathBuf>) {
    if depth == 0 {
        return;
    }
    let Ok(entries) = fs::read_dir(dir) else { return };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_links(&path, depth - 1, out);
        } else if path.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("lnk")) {
            out.push(path);
        }
    }
}

fn load(path: &Path) -> Option<(IShellLinkW, IPersistFile)> {
    unsafe {
        let link: IShellLinkW = CoCreateInstance(&CLSID_SHELL_LINK, None, CLSCTX_INPROC_SERVER).ok()?;
        let persist: IPersistFile = link.cast().ok()?;
        persist.Load(&HSTRING::from(path.as_os_str()), STGM_READWRITE).ok()?;
        Some((link, persist))
    }
}

fn wide_len(buffer: &[u16]) -> usize {
    buffer.iter().position(|&unit| unit == 0).unwrap_or(buffer.len())
}

fn read_path(link: &IShellLinkW) -> Option<String> {
    let mut buffer = [0u16; 1024];
    let mut data = WIN32_FIND_DATAW::default();
    unsafe {
        link.GetPath(&mut buffer, &mut data, 0).ok()?;
    }
    let len = wide_len(&buffer);
    (len > 0).then(|| String::from_utf16_lossy(&buffer[..len]))
}

fn read_args(link: &IShellLinkW) -> String {
    let mut buffer = [0u16; 2048];
    if unsafe { link.GetArguments(&mut buffer) }.is_err() {
        return String::new();
    }
    String::from_utf16_lossy(&buffer[..wide_len(&buffer)])
}

fn write_args(link: &IShellLinkW, persist: &IPersistFile, path: &Path, args: &str) -> Result<(), String> {
    let wide: Vec<u16> = args.encode_utf16().chain(std::iter::once(0)).collect();
    unsafe {
        link.SetArguments(PCWSTR(wide.as_ptr())).map_err(|error| error.to_string())?;
        persist
            .Save(&HSTRING::from(path.as_os_str()), true)
            .map_err(|error| error.to_string())?;
    }
    Ok(())
}

/// Adds the CDP flag to existing Netease / Bilibili shortcuts so future launches open the
/// debug port themselves. Existing clients are never restarted or modified.
pub fn update_player_shortcuts() -> Result<String, String> {
    let mut links = Vec::new();
    for dir in shortcut_dirs() {
        collect_links(&dir, 3, &mut links);
    }
    let mut updated = 0usize;
    let mut found = 0usize;
    for path in links {
        let Some((link, persist)) = load(&path) else { continue };
        let Some(target) = read_path(&link) else { continue };
        let name = target.to_ascii_lowercase();
        let flags = if name.contains("cloudmusic") {
            NETEASE_FLAGS
        } else if name.contains("bilibili") || target.contains("哔哩哔哩") {
            BILIBILI_FLAGS
        } else {
            continue;
        };
        found += 1;
        let args = read_args(&link);
        if args.contains("--remote-debugging-port=") {
            continue;
        }
        let backup = path.with_extension("lnk.wacisland-backup");
        if !backup.is_file() {
            let _ = fs::copy(&path, &backup);
        }
        let merged = if args.trim().is_empty() {
            flags.to_string()
        } else {
            format!("{} {}", flags, args.trim())
        };
        if write_args(&link, &persist, &path, &merged).is_ok() {
            updated += 1;
        }
    }
    if found == 0 {
        return Err("未找到网易云音乐 / 哔哩哔哩的开始菜单或桌面快捷方式".to_string());
    }
    if updated == 0 {
        Ok(format!("已检查 {found} 个快捷方式，均已带调试端口参数"))
    } else {
        Ok(format!("已更新 {updated}/{found} 个快捷方式，下次启动客户端会自动打开调试端口"))
    }
}
