//! KuGou `libcef.dll` debug-port repair.
//!
//! Ported from the NPS `NpsMediaCdp` plugin (`Shared/LibcefPatch.cs`,
//! `Shared/KugouInstall.cs`, `Shared/PeImage.cs`).  KuGou has no command line switch for
//! remote debugging: its embedded CEF only opens the DevTools port after nine small
//! in-place byte patches.  This module only *locates, inspects, backs up and patches*;
//! the UAC helper / UI flow lives in the app layer.
//!
//! The patch numbers themselves are **not** invented here: offsets, original bytes,
//! patched bytes and the three code signatures are byte-for-byte the ones from the C#
//! implementation (which translated them from `VTB-LINK/Metabox-Nexus-PlayerCap`).  Never
//! write a byte that the fingerprint check did not explicitly approve.

#![allow(dead_code)]

mod install;
mod patch;
mod pe;
mod process;

#[cfg(test)]
mod tests;

use std::fs::OpenOptions;
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::logger;

/// Log tag used for every line this module emits.
const LOG_MODULE: &str = "KUGOU";

/// Result of locating one KuGou installation.
#[derive(Debug, Clone, Default)]
pub struct Install {
    pub exe_path: PathBuf,
    pub dir: PathBuf,
    pub version: Option<String>,
    pub libcef_path: PathBuf,
}

/// Fingerprint verdict for one `libcef.dll`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PatchState {
    /// Neither the reference offsets nor the code signatures recognise this build; the
    /// module refuses to write ("宁可不支持，也不盲写").
    #[default]
    UnknownVersion,
    /// All nine sites still hold the original bytes — safe (and idempotent) to patch.
    Original,
    /// All nine sites already hold the patched bytes — nothing to do.
    Patched,
    /// The file could not be read (missing, locked, shorter than the offsets …).
    Unreadable,
}

/// One inspection result, with a Chinese `detail` meant to be shown in the UI as-is.
#[derive(Debug, Clone, Default)]
pub struct Inspection {
    pub state: PatchState,
    pub libcef_path: PathBuf,
    pub detail: String,
}

/// Locate the installed KuGou client and its `libcef.dll`
/// (registry → running process → known install directories).
pub fn find_install() -> Result<Install, String> {
    match install::find() {
        Some(found) => {
            logger::info(
                LOG_MODULE,
                &format!(
                    "已定位酷狗：exe={} libcef={} 版本={}",
                    found.exe_path.display(),
                    found.libcef_path.display(),
                    found.version.as_deref().unwrap_or("未知")
                ),
            );
            Ok(found)
        }
        None => {
            logger::warn(
                LOG_MODULE,
                "未找到酷狗安装（KuGou.exe 或 libcef.dll 不存在）",
            );
            Err("未找到酷狗安装（KuGou.exe 或 libcef.dll 不存在）。\
排查提示：①确认酷狗音乐已安装并能正常启动；②若装在非固定盘或自定义目录，先手动启动酷狗再点修复\
（模块会从运行中的进程反查安装目录）；③若安装目录被移动/删除，请重新安装酷狗后再试。"
                .to_string())
        }
    }
}

/// PIDs of the running KuGou client instances (`KuGou.exe` / `KGMusic.exe` / `酷狗音乐.exe`).
pub fn process_running(install: &Install) -> Vec<u32> {
    process::running_pids(install)
}

/// Terminate all KuGou instances and wait until they are gone (max `timeout`).
/// Returns how many processes were actually terminated.
pub fn stop_processes(install: &Install, timeout: Duration) -> Result<usize, String> {
    let stopped = process::stop_all(install, timeout)?;
    logger::info(LOG_MODULE, &format!("已终止 {stopped} 个酷狗进程"));
    Ok(stopped)
}

/// Start KuGou from its install directory in the current user context
/// (`CREATE_NO_WINDOW`, working directory = install dir).  Does not wait for boot.
pub fn start_process(install: &Install) -> Result<(), String> {
    process::start(install)?;
    logger::info(
        LOG_MODULE,
        &format!("已启动酷狗：{}", install.exe_path.display()),
    );
    Ok(())
}

/// Inspect whether `libcef.dll` is original / patched / unknown (version or signature mismatch).
pub fn inspect(install: &Install) -> Inspection {
    let libcef_path = install.libcef_path.clone();
    let version = install.version.as_deref().unwrap_or("未知版本");

    let (state, detail) = if install::is_unsupported_major(install.version.as_deref()) {
        // Negative gate: the 10.x line is a different CEF baseline.  Report the path and
        // the bytes actually found so a screenshot is enough to diagnose it.
        (
            PatchState::UnknownVersion,
            format!(
                "酷狗 {version} 属 10.x 系列，补丁只针对 {}，暂不支持｜libcef.dll：{}｜实际字节：{}",
                patch::KNOWN_VERSION,
                libcef_path.display(),
                patch::actual_bytes_hint(&libcef_path)
            ),
        )
    } else {
        let check = patch::inspect_path(&libcef_path);
        let detail = describe_check(install, &check);
        (check.state, detail)
    };

    match state {
        PatchState::Original => logger::info(LOG_MODULE, "libcef.dll 为原版，可以修补"),
        PatchState::Patched => logger::info(LOG_MODULE, "libcef.dll 已是补丁态"),
        PatchState::Unreadable => logger::warn(LOG_MODULE, &format!("读不了 libcef.dll：{detail}")),
        PatchState::UnknownVersion => {
            logger::warn(LOG_MODULE, &format!("libcef.dll 版本不认识：{detail}"))
        }
    }

    Inspection {
        state,
        libcef_path,
        detail,
    }
}

/// Apply the nine patches: pre-check → exclusive-open probe → backup → write →
/// read-back self check → rollback on any failure.
///
/// Returns a short Chinese success message.  KuGou must not be running; the caller stops
/// it first (this function also checks and refuses, so a mistake cannot corrupt a mapped
/// DLL).
pub fn apply_with_backup(install: &Install) -> Result<String, String> {
    let libcef = install.libcef_path.as_path();
    let version = install.version.as_deref().unwrap_or("未知版本");

    // ⓪ Must not be running: a mapped DLL cannot be written, and a half-done patch would
    //    be the worst outcome.  The upper layer stops the processes and retries.
    let running = process::running_pids(install);
    if !running.is_empty() {
        return Err(format!(
            "酷狗仍在运行（PID {}），请先停止酷狗后再修补（未改动任何文件）",
            format_pids(&running)
        ));
    }

    // ⓪.5 Negative gate, same as inspect (kept here so the failure reason is precise even
    //      if the caller skips inspect).
    if install::is_unsupported_major(install.version.as_deref()) {
        return Err(format!(
            "酷狗 {version} 属 10.x 系列，补丁只针对 {}，暂不支持（未改动任何文件）｜libcef.dll：{}｜实际字节：{}",
            patch::KNOWN_VERSION,
            libcef.display(),
            patch::actual_bytes_hint(libcef)
        ));
    }

    // ① Re-check the fingerprint right before writing.  The upper layer may have waited
    //    for UAC or for KuGou to start; the DLL could have been replaced in between.
    let check = patch::inspect_path(libcef);
    match check.state {
        PatchState::Unreadable => {
            return Err(format!(
                "落笔前复检读不了 libcef.dll：{}｜{}",
                check.detail,
                libcef.display()
            ));
        }
        PatchState::UnknownVersion => {
            return Err(format!(
                "落笔前复检：{}｜酷狗 {version}｜{}，拒绝写入（未改任何字节）",
                check.detail,
                libcef.display()
            ));
        }
        PatchState::Patched => {
            return Ok("libcef.dll 已是补丁态，无需修补（未写任何字节）".to_string());
        }
        PatchState::Original => {}
    }

    // ② Exclusive-write probe.  This must happen **before** the backup: while KuGou runs
    //    the DLL is mapped, the copy would succeed, the write would fail and the rollback
    //    would fail too — leaving a 145 MB .bak and a scary message for zero changes.
    if !libcef.is_file() {
        return Err("libcef.dll 不存在（酷狗可能正在升级/重装），未做任何改动".to_string());
    }
    if let Err(error) = OpenOptions::new()
        .read(true)
        .write(true)
        .share_mode(0)
        .open(libcef)
    {
        return Err(format!(
            "libcef.dll 仍被占用（酷狗没完全退出，或杀毒软件正在扫描），未做任何改动：{error}"
        ));
    }

    // ③ Backup.  An existing backup is never overwritten: it may be the only pristine copy
    //    left after an earlier failed attempt — but it is then also the rollback source, so
    //    it has to actually contain the original bytes at every site.
    let offsets = check
        .offsets
        .clone()
        .unwrap_or_else(|| patch::REFERENCE_OFFSETS.to_vec());
    let backup = backup_path_for(libcef);

    if backup.exists() {
        if let Err(reason) = patch::backup_matches_original(&backup, &patch::ENTRIES, &offsets) {
            return Err(format!(
                "已存在备份文件，但它与当前 libcef.dll 不匹配（{reason}），为安全起见拒绝写入（未改动任何文件）。\
请人工确认后删除或改名该备份：{}",
                backup.display()
            ));
        }
        logger::warn(
            LOG_MODULE,
            &format!("备份已存在且校验为原版，保留不覆盖：{}", backup.display()),
        );
    } else if let Err(error) = std::fs::copy(libcef, &backup) {
        return Err(format!(
            "备份 libcef.dll 失败：{error}（目标：{}）",
            backup.display()
        ));
    }

    // ④ Write the nine sites (write-time byte check included), then read back.
    if let Err(error) = patch::write_patches(libcef, &patch::ENTRIES, &offsets) {
        let rolled_back = patch::rollback(&backup, libcef);
        let note = rollback_note(rolled_back, &backup);
        logger::error(LOG_MODULE, &format!("写补丁失败（{note}）：{error}"));
        return Err(format!("写补丁失败（{note}）：{error}"));
    }

    let after = patch::inspect_path(libcef);
    match after.state {
        PatchState::Patched => {}
        PatchState::Unreadable => {
            let rolled_back = patch::rollback(&backup, libcef);
            let note = rollback_note(rolled_back, &backup);
            return Err(format!(
                "写后校验读不了 libcef.dll（{note}）：{}",
                after.detail
            ));
        }
        _ => {
            let rolled_back = patch::rollback(&backup, libcef);
            let note = rollback_note(rolled_back, &backup);
            return Err(format!(
                "写后校验失败：字节没按预期变化（{note}；常见原因是杀毒软件静默拦截写入）"
            ));
        }
    }

    logger::info(LOG_MODULE, "已修补 9 处字节，写后自校验通过");
    Ok(format!(
        "已修补 9 处字节（libcef.dll 已备份到 {}）",
        backup.display()
    ))
}

/// `<libcef>.npsmediacdp.bak` — backup path used by the C# implementation.
pub fn backup_path_for(libcef_path: &std::path::Path) -> std::path::PathBuf {
    patch::backup_path_for(libcef_path)
}

// ---- shared formatting ----

/// Compose the UI-facing Chinese detail from a raw fingerprint check.
fn describe_check(install: &Install, check: &patch::CheckResult) -> String {
    let path = install.libcef_path.display();
    let version = install.version.as_deref().unwrap_or("未知版本");

    match check.state {
        PatchState::Original => {
            let base = "libcef.dll 为原版（9 处补丁位都是原版字节），可以安全修补";
            if check.detail.is_empty() {
                base.to_string()
            } else {
                format!("{base}；{}", check.detail)
            }
        }
        PatchState::Patched => {
            let base = "libcef.dll 已是补丁态（9 处均已修补），无需再写";
            if check.detail.is_empty() {
                base.to_string()
            } else {
                format!("{base}；{}", check.detail)
            }
        }
        PatchState::Unreadable => format!("读不了 libcef.dll：{}｜{path}", check.detail),
        PatchState::UnknownVersion => format!(
            "libcef.dll 版本不认识，已拒绝写入（未改任何字节）｜酷狗 {version}｜{path}｜{}",
            check.detail
        ),
    }
}

/// Turn a rollback attempt into one honest sentence for the error message.
/// The backup is a *copy*, so restoring means copying it back over `libcef.dll`, not
/// renaming it (the original file is still in place; renaming would displace it).
fn rollback_note(rolled_back: bool, backup: &Path) -> String {
    if rolled_back {
        "已回滚".to_string()
    } else {
        format!(
            "回滚失败，文件可能已被部分写入，请用备份覆盖回 libcef.dll（复制，不是改名）：{}",
            backup.display()
        )
    }
}

fn format_pids(pids: &[u32]) -> String {
    pids.iter()
        .map(u32::to_string)
        .collect::<Vec<_>>()
        .join(", ")
}
