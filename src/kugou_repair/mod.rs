#![allow(dead_code)]
use std::fs::{self, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};
use windows::core::PWSTR;
use windows::Win32::Foundation::CloseHandle;
use windows::Win32::System::ProcessStatus::EnumProcesses;
use windows::Win32::System::Threading::{
    OpenProcess, QueryFullProcessImageNameW, TerminateProcess, PROCESS_NAME_WIN32,
    PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_TERMINATE,
};
use crate::logger;
const TAG: &str = "KUGOU";
const PORT: u32 = 12233;
const PATCHES: [(u32, &[u8], &[u8]); 9] = [
    (0x58C63EB, &[0xC7, 0x06, 0xAA, 0xAA, 0xAA, 0xAA], &[0xC7, 0x06, 0xC9, 0x2F, 0x00, 0x00]),
    (0x58C6415, &[0xE8, 0x96, 0xA9, 0xE9, 0xFC], &[0x90, 0x90, 0x90, 0x90, 0x90]),
    (0x58C6420, &[0x0F, 0x87, 0x96, 0x01, 0x00, 0x00], &[0x90, 0x90, 0x90, 0x90, 0x90, 0x90]),
    (0x58C6428, &[0x0F, 0x84, 0x8E, 0x01, 0x00, 0x00], &[0x90, 0x90, 0x90, 0x90, 0x90, 0x90]),
    (0x4BC180E, &[0x8B, 0x95, 0x7C, 0x01, 0x00, 0x00], &[0xBA, 0xC9, 0x2F, 0x00, 0x00, 0x90]),
    (0x4BEDE41, &[0x0F, 0x84, 0x70, 0x01, 0x00, 0x00], &[0x90, 0x90, 0x90, 0x90, 0x90, 0x90]),
    (0x4BEDE4C, &[0x41, 0xC7, 0x07, 0xAA, 0xAA, 0xAA, 0xAA], &[0x41, 0xC7, 0x07, 0xC9, 0x2F, 0x00, 0x00]),
    (0x4BEDEB5, &[0xE8, 0xF6, 0x2E, 0xB7, 0xFD], &[0x90, 0x90, 0x90, 0x90, 0x90]),
    (0x4BEDED0, &[0x0F, 0x44, 0xDA], &[0x90, 0x90, 0x90]),
];
#[derive(Debug, Clone, Default)]
pub struct Install {
    pub exe_path: PathBuf,
    pub dir: PathBuf,
    pub version: Option<String>,
    pub libcef_path: PathBuf,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PatchState {
    #[default]
    UnknownVersion,
    Original,
    Patched,
    Unreadable,
}
#[derive(Debug, Clone, Default)]
pub struct Inspection {
    pub state: PatchState,
    pub libcef_path: PathBuf,
    pub detail: String,
}
fn processes() -> Vec<(u32, PathBuf)> {
    let mut pids = [0u32; 4096];
    let mut needed = 0u32;
    let count = unsafe {
        if EnumProcesses(pids.as_mut_ptr(), std::mem::size_of_val(&pids) as u32, &mut needed).is_err() {
            return Vec::new();
        }
        (needed as usize / 4).min(pids.len())
    };
    let mut out = Vec::new();
    for &pid in &pids[..count] {
        if pid == 0 {
            continue;
        }
        let Ok(handle) = (unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }) else { continue };
        let mut buf = [0u16; 1024];
        let mut len = buf.len() as u32;
        let ok = unsafe { QueryFullProcessImageNameW(handle, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len) }.is_ok();
        let _ = unsafe { CloseHandle(handle) };
        if ok && len > 0 {
            out.push((pid, PathBuf::from(String::from_utf16_lossy(&buf[..len as usize]))));
        }
    }
    out
}
fn is_kugou(name: &str) -> bool {
    let n = name.trim_end_matches(".exe").trim_end_matches(".EXE").to_lowercase();
    n.contains("kugou") || n.contains("kgmusic") || n.contains("酷狗")
}
fn kugou_processes() -> Vec<(u32, PathBuf)> {
    processes().into_iter().filter(|(_, p)| {
        p.file_name().and_then(|n| n.to_str()).map(is_kugou).unwrap_or(false)
    }).collect()
}
pub fn find_install() -> Result<Install, String> {
    let exe = kugou_processes().into_iter().next().map(|(_, p)| p)
        .ok_or_else(|| "请先启动酷狗音乐，再点「修复」".to_string())?;
    let dir = exe.parent().ok_or_else(|| "无法确定酷狗安装目录".to_string())?.to_path_buf();
    let mut libcef = dir.join("libcef.dll");
    if !libcef.is_file() {
        let mut best: Option<(std::time::SystemTime, PathBuf)> = None;
        if let Ok(entries) = fs::read_dir(&dir) {
            for entry in entries.flatten() {
                let candidate = entry.path().join("libcef.dll");
                if !candidate.is_file() { continue; }
                let stamp = fs::metadata(&candidate).and_then(|m| m.modified()).unwrap_or(std::time::UNIX_EPOCH);
                if best.as_ref().is_none_or(|(s, _)| stamp > *s) { best = Some((stamp, candidate)); }
            }
        }
        libcef = best.ok_or_else(|| format!("未找到 libcef.dll（{}）", dir.display()))?.1;
    }
    Ok(Install { exe_path: exe, dir, version: None, libcef_path: libcef })
}
fn read_at(file: &mut fs::File, offset: u32, len: usize) -> Option<Vec<u8>> {
    let mut bytes = vec![0u8; len];
    file.seek(SeekFrom::Start(u64::from(offset))).ok()?;
    file.read_exact(&mut bytes).ok()?;
    Some(bytes)
}
fn classify(original: &[u8], patched: &[u8], current: &[u8]) -> Option<bool> {
    if current == patched { Some(true) } else if current == original { Some(false) } else { None }
}
pub fn inspect(install: &Install) -> Inspection {
    let mut file = match fs::File::open(&install.libcef_path) {
        Ok(file) => file,
        Err(error) => return Inspection { state: PatchState::Unreadable, libcef_path: install.libcef_path.clone(), detail: format!("无法读取 libcef.dll：{error}") },
    };
    let mut patched = 0;
    for (offset, original, applied) in PATCHES {
        let Some(current) = read_at(&mut file, offset, original.len()) else {
            return Inspection { state: PatchState::UnknownVersion, libcef_path: install.libcef_path.clone(), detail: format!("libcef.dll 版本不认识，已拒绝写入（偏移 0x{offset:X} 读取失败）｜{}", install.libcef_path.display()) };
        };
        match classify(original, applied, &current) {
            Some(true) => patched += 1,
            Some(false) => {}
            None => return Inspection { state: PatchState::UnknownVersion, libcef_path: install.libcef_path.clone(), detail: format!("libcef.dll 版本不认识，已拒绝写入（偏移 0x{offset:X} 字节不匹配）｜{}｜如急需修复请在 NPS 插件里执行一次", install.libcef_path.display()) },
        }
    }
    if patched == PATCHES.len() {
        Inspection { state: PatchState::Patched, libcef_path: install.libcef_path.clone(), detail: format!("调试端口已是补丁态（{})", install.libcef_path.display()) }
    } else if patched == 0 {
        Inspection { state: PatchState::Original, libcef_path: install.libcef_path.clone(), detail: format!("可修复（原版 libcef.dll）｜{}", install.libcef_path.display()) }
    } else {
        Inspection { state: PatchState::UnknownVersion, libcef_path: install.libcef_path.clone(), detail: format!("libcef.dll 处于未知的混合补丁态（{patched}/{}），已拒绝写入｜{}", PATCHES.len(), install.libcef_path.display()) }
    }
}
fn backup_path_for(libcef: &Path) -> PathBuf {
    let mut path = libcef.as_os_str().to_owned();
    path.push(".wacisland-backup");
    PathBuf::from(path)
}
pub fn stop_processes(_install: &Install, timeout: Duration) -> Result<usize, String> {
    let pids: Vec<u32> = kugou_processes().into_iter().map(|(pid, _)| pid).collect();
    if pids.is_empty() { return Ok(0); }
    for pid in &pids {
        if let Ok(handle) = unsafe { OpenProcess(PROCESS_TERMINATE, false, *pid) } {
            let _ = unsafe { TerminateProcess(handle, 1) };
            let _ = unsafe { CloseHandle(handle) };
        }
    }
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if kugou_processes().is_empty() { return Ok(pids.len()); }
        std::thread::sleep(Duration::from_millis(150));
    }
    for (pid, _) in kugou_processes() {
        let _ = Command::new("taskkill.exe").args(["/F", "/T", "/PID", &pid.to_string()])
            .stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).status();
    }
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        if kugou_processes().is_empty() { return Ok(pids.len()); }
        std::thread::sleep(Duration::from_millis(150));
    }
    Err("无法结束酷狗音乐进程（可能以管理员身份启动），请手动退出后重试".to_string())
}
pub fn start_process(install: &Install) -> Result<(), String> {
    let mut command = Command::new(&install.exe_path);
    command.current_dir(&install.dir).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    #[cfg(windows)] {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000);
    }
    command.spawn().map(|_| ()).map_err(|error| format!("无法启动酷狗音乐：{error}"))
}
pub fn apply_with_backup(install: &Install) -> Result<String, String> {
    if !kugou_processes().is_empty() {
        return Err("酷狗音乐仍在运行，请先退出后再修复".to_string());
    }
    let inspection = inspect(install);
    if inspection.state == PatchState::Patched {
        return Ok("libcef.dll 已是补丁态，无需修补（未写任何字节）".to_string());
    }
    if inspection.state != PatchState::Original {
        return Err(inspection.detail);
    }
    let backup = backup_path_for(&install.libcef_path);
    if !backup.is_file() {
        fs::copy(&install.libcef_path, &backup).map_err(|error| format!("无法备份 libcef.dll：{error}"))?;
    }
    let mut file = OpenOptions::new().read(true).write(true).open(&install.libcef_path)
        .map_err(|error| format!("无法写入 libcef.dll：{error}"))?;
    let result = (|| {
        for (offset, original, applied) in PATCHES {
            let current = read_at(&mut file, offset, original.len()).ok_or_else(|| "读取 libcef.dll 失败".to_string())?;
            if classify(original, applied, &current) != Some(false) {
                return Err(format!("偏移 0x{offset:X} 的字节已变化，已中止写入"));
            }
            file.seek(SeekFrom::Start(u64::from(offset))).map_err(|error| error.to_string())?;
            file.write_all(applied).map_err(|error| error.to_string())?;
        }
        file.sync_all().map_err(|error| error.to_string())?;
        Ok(())
    })();
    drop(file);
    if result.is_err() {
        let _ = fs::copy(&backup, &install.libcef_path);
        return Err(format!("修补失败，已回滚：{}", result.err().unwrap_or_default()));
    }
    let mut verify = fs::File::open(&install.libcef_path).map_err(|error| format!("无法复读 libcef.dll：{error}"))?;
    for (offset, _, applied) in PATCHES {
        let current = read_at(&mut verify, offset, applied.len()).ok_or_else(|| "复读失败".to_string())?;
        if current != applied {
            let _ = fs::copy(&backup, &install.libcef_path);
            return Err("写后自校验失败，已回滚（可能被杀毒软件拦截）".to_string());
        }
    }
    logger::info(TAG, &format!("libcef.dll 已修补 9 处（端口 {PORT}），备份 {}", backup.display()));
    Ok(format!("已修补 9 处字节，调试端口 {PORT} 已开启（原 DLL 备份为 {}）", backup.display()))
}
