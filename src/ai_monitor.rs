use std::fs;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use windows::Win32::Foundation::{CloseHandle, FILETIME, STILL_ACTIVE};
use windows::Win32::Storage::FileSystem::FileTimeToLocalFileTime;
use windows::Win32::System::ProcessStatus::EnumProcesses;
use windows::Win32::System::Threading::{
    GetExitCodeProcess, OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32,
    PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::System::Time::FileTimeToSystemTime;

use crate::logger;
use crate::lyrics::http::{http_get, http_post_local};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum AiCompactStyle {
    #[default]
    TagDualRing,
    CompactRing,
    NamePercent,
    MinimalDot,
}

impl AiCompactStyle {
    pub const ALL: [Self; 4] = [
        Self::TagDualRing,
        Self::CompactRing,
        Self::NamePercent,
        Self::MinimalDot,
    ];

    pub fn label_zh(self) -> &'static str {
        match self {
            Self::TagDualRing => "简称双环与余量",
            Self::CompactRing => "双环与余量",
            Self::NamePercent => "简称与倒计时",
            Self::MinimalDot => "极简百分比",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum AiExpandedStyle {
    #[default]
    DetailCards,
    OverviewList,
}

impl AiExpandedStyle {
    pub const ALL: [Self; 2] = [Self::DetailCards, Self::OverviewList];

    pub fn label_zh(self) -> &'static str {
        match self {
            Self::DetailCards => "双窗详情",
            Self::OverviewList => "多平台总览",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum AiPlatformKind {
    #[default]
    Antigravity,
    Codex,
    ClaudeCode,
    WorkBuddy,
    Cursor,
}

impl AiPlatformKind {
    pub fn display_name(self) -> &'static str {
        match self {
            Self::Antigravity => "Antigravity",
            Self::Codex => "Codex",
            Self::ClaudeCode => "Claude",
            Self::WorkBuddy => "WorkBuddy",
            Self::Cursor => "Cursor",
        }
    }

    pub fn short_tag(self) -> &'static str {
        match self {
            Self::Antigravity => "AGI",
            Self::Codex => "CDX",
            Self::ClaudeCode => "CC",
            Self::WorkBuddy => "WB",
            Self::Cursor => "Cursor",
        }
    }

    pub fn accent_rgb(self, dark: bool) -> (f32, f32, f32) {
        match (self, dark) {
            (Self::Antigravity, true) => (0.220, 0.741, 0.973), // #38BDF8
            (Self::Antigravity, false) => (0.008, 0.518, 0.780), // #0284C7
            (Self::Codex, true) => (0.204, 0.827, 0.600), // #34D399
            (Self::Codex, false) => (0.020, 0.588, 0.412), // #059669
            (Self::ClaudeCode, true) => (0.984, 0.573, 0.235), // #FB923C
            (Self::ClaudeCode, false) => (0.918, 0.345, 0.047), // #EA580C
            (Self::WorkBuddy, true) => (0.655, 0.545, 0.980), // #A78BFA
            (Self::WorkBuddy, false) => (0.486, 0.227, 0.929), // #7C3AED
            (Self::Cursor, true) => (0.220, 0.894, 0.780), // #38E4C7
            (Self::Cursor, false) => (0.051, 0.580, 0.533), // #0D9488
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AiPlatformStatus {
    #[default]
    Live,
    Cached,
    RunningNoQuota,
    InstalledIdle,
    AuthRequired,
    Error,
}

impl AiPlatformStatus {
    pub fn label_zh(self) -> &'static str {
        match self {
            Self::Live => "实时",
            Self::Cached => "缓存",
            Self::RunningNoQuota => "运行中",
            Self::InstalledIdle => "未运行",
            Self::AuthRequired => "待登录",
            Self::Error => "拉取失败",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AiQuotaTone {
    Ok,
    Tight,
    Low,
    Exhausted,
    Muted,
}

impl AiQuotaTone {
    pub fn rgb(self, dark: bool) -> (f32, f32, f32) {
        match (self, dark) {
            (Self::Ok, true) => (0.204, 0.827, 0.600), // #34D399
            (Self::Ok, false) => (0.020, 0.588, 0.412), // #059669
            (Self::Tight, true) => (0.984, 0.749, 0.141), // #FBBF24
            (Self::Tight, false) => (0.851, 0.467, 0.024), // #D97706
            (Self::Low | Self::Exhausted, true) => (0.984, 0.443, 0.522), // #FB7185
            (Self::Low | Self::Exhausted, false) => (0.882, 0.114, 0.282), // #E11D48
            (Self::Muted, true) => (0.60, 0.64, 0.72),
            (Self::Muted, false) => (0.42, 0.45, 0.52),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct AiQuotaBucket {
    pub label: String,
    /// Remaining fraction in [0.0, 1.0].
    pub remaining_fraction: f32,
    /// Unix epoch seconds when this bucket resets (0 if unknown).
    pub reset_at_epoch: i64,
}

impl AiQuotaBucket {
    pub fn remaining_pct(&self, now_epoch: i64, is_cached: bool) -> u8 {
        if is_cached && self.reset_at_epoch > 0 && now_epoch >= self.reset_at_epoch {
            return 100;
        }
        (self.remaining_fraction.clamp(0.0, 1.0) * 100.0).round() as u8
    }

    pub fn effective_fraction(&self, now_epoch: i64, is_cached: bool) -> f32 {
        if is_cached && self.reset_at_epoch > 0 && now_epoch >= self.reset_at_epoch {
            return 1.0;
        }
        self.remaining_fraction.clamp(0.0, 1.0)
    }

    pub fn tone(&self, now_epoch: i64, is_cached: bool) -> AiQuotaTone {
        let pct = self.remaining_pct(now_epoch, is_cached);
        if pct == 0 {
            AiQuotaTone::Exhausted
        } else if pct <= 15 {
            AiQuotaTone::Low
        } else if pct <= 35 {
            AiQuotaTone::Tight
        } else {
            AiQuotaTone::Ok
        }
    }

    pub fn eta_text(&self, now_epoch: i64, is_cached: bool) -> String {
        if self.reset_at_epoch <= 0 {
            return String::new();
        }
        let remain = self.reset_at_epoch - now_epoch;
        if remain <= 0 {
            return if is_cached {
                "已重置".to_string()
            } else {
                "即将刷新".to_string()
            };
        }
        format_compact_eta(remain as u64)
    }

    pub fn reset_clock_text(&self, now_epoch: i64) -> String {
        if self.reset_at_epoch <= 0 {
            return String::new();
        }
        format_local_reset_clock(self.reset_at_epoch, now_epoch)
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct AiModelGroup {
    pub id: String,
    pub label: String,
    pub primary: Option<AiQuotaBucket>,
    pub secondary: Option<AiQuotaBucket>,
}

impl AiModelGroup {
    pub fn has_any_bucket(&self) -> bool {
        self.primary.is_some() || self.secondary.is_some()
    }

    pub fn min_pct(&self, now_epoch: i64, is_cached: bool) -> Option<u8> {
        match (&self.primary, &self.secondary) {
            (Some(a), Some(b)) => Some(a.remaining_pct(now_epoch, is_cached).min(b.remaining_pct(now_epoch, is_cached))),
            (Some(a), None) => Some(a.remaining_pct(now_epoch, is_cached)),
            (None, Some(b)) => Some(b.remaining_pct(now_epoch, is_cached)),
            (None, None) => None,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct AiPlatformQuota {
    pub kind: AiPlatformKind,
    pub status: AiPlatformStatus,
    pub account_label: String,
    pub plan_badge: String,
    pub detail_note: String,
    pub groups: Vec<AiModelGroup>,
    pub updated_epoch: i64,
}

impl AiPlatformQuota {
    pub fn has_quota(&self) -> bool {
        self.groups.iter().any(AiModelGroup::has_any_bucket)
    }

    pub fn is_cached(&self) -> bool {
        self.status == AiPlatformStatus::Cached
    }

    pub fn active_group(&self, group_idx: usize) -> Option<&AiModelGroup> {
        if self.groups.is_empty() {
            None
        } else {
            self.groups.get(group_idx).or_else(|| self.groups.first())
        }
    }

    pub fn headline_bucket(&self, group_idx: usize) -> Option<&AiQuotaBucket> {
        let g = self.active_group(group_idx)?;
        g.primary.as_ref().or(g.secondary.as_ref())
    }

    pub fn pace_label(&self, group_idx: usize, now_epoch: i64) -> (&'static str, AiQuotaTone) {
        if let Some(g) = self.active_group(group_idx) {
            if let Some(min_p) = g.min_pct(now_epoch, self.is_cached()) {
                return if min_p == 0 {
                    ("已用尽", AiQuotaTone::Exhausted)
                } else if min_p <= 15 {
                    ("额度偏低", AiQuotaTone::Low)
                } else if min_p <= 35 {
                    ("余量偏紧", AiQuotaTone::Tight)
                } else {
                    ("额度充裕", AiQuotaTone::Ok)
                };
            }
        }
        (self.status.label_zh(), AiQuotaTone::Muted)
    }
}

#[derive(Debug, Clone, Default)]
pub struct AiQuotaSnapshot {
    pub platforms: Vec<AiPlatformQuota>,
    pub selected_platform: usize,
    pub selected_group: usize,
    pub list_scroll: usize,
    pub refreshing: bool,
    pub generation: u64,
}

#[derive(Debug, Clone)]
pub struct AiCompactSummary {
    pub kind: AiPlatformKind,
    pub primary_pct: Option<u8>,
    pub primary_tone: AiQuotaTone,
    pub secondary_pct: Option<u8>,
    pub secondary_tone: AiQuotaTone,
    pub eta: String,
}

impl AiQuotaSnapshot {
    pub fn active_platform(&self) -> Option<&AiPlatformQuota> {
        if self.platforms.is_empty() {
            None
        } else {
            self.platforms
                .get(self.selected_platform)
                .or_else(|| self.platforms.first())
        }
    }

    pub fn compact_summary(&self, now_epoch: i64) -> Option<AiCompactSummary> {
        // Prefer currently selected platform if it has quota, otherwise first platform with quota, else first detected.
        let plat = self
            .active_platform()
            .filter(|p| p.has_quota())
            .or_else(|| self.platforms.iter().find(|p| p.has_quota()))
            .or_else(|| self.platforms.first())?;
        let g_idx = if self
            .active_platform()
            .is_some_and(|a| a.kind == plat.kind)
        {
            self.selected_group
        } else {
            0
        };
        let is_cached = plat.is_cached();
        if let Some(group) = plat.active_group(g_idx) {
            if let Some(primary) = group.primary.as_ref().or(group.secondary.as_ref()) {
                let primary_pct = primary.remaining_pct(now_epoch, is_cached);
                let primary_tone = primary.tone(now_epoch, is_cached);
                let eta = primary.eta_text(now_epoch, is_cached);
                let (secondary_pct, secondary_tone) = match (&group.primary, &group.secondary) {
                    (Some(_), Some(sec)) => (
                        Some(sec.remaining_pct(now_epoch, is_cached)),
                        sec.tone(now_epoch, is_cached),
                    ),
                    _ => (None, AiQuotaTone::Muted),
                };
                return Some(AiCompactSummary {
                    kind: plat.kind,
                    primary_pct: Some(primary_pct),
                    primary_tone,
                    secondary_pct,
                    secondary_tone,
                    eta,
                });
            }
        }
        Some(AiCompactSummary {
            kind: plat.kind,
            primary_pct: None,
            primary_tone: AiQuotaTone::Muted,
            secondary_pct: None,
            secondary_tone: AiQuotaTone::Muted,
            eta: plat.status.label_zh().to_string(),
        })
    }
}

struct SharedAiState {
    platforms: Vec<AiPlatformQuota>,
    refreshing: bool,
    generation: u64,
    claude_backoff_until: Option<Instant>,
    claude_cached: Option<AiPlatformQuota>,
}

pub struct AiMonitorService {
    shared: Arc<Mutex<SharedAiState>>,
    cancel: Arc<AtomicBool>,
    last_trigger: Option<Instant>,
    selected_platform: usize,
    selected_group: usize,
    list_scroll: usize,
    last_applied_gen: u64,
}

impl AiMonitorService {
    pub fn new() -> Self {
        Self {
            shared: Arc::new(Mutex::new(SharedAiState {
                platforms: Vec::new(),
                refreshing: false,
                generation: 0,
                claude_backoff_until: None,
                claude_cached: None,
            })),
            cancel: Arc::new(AtomicBool::new(false)),
            last_trigger: None,
            selected_platform: 0,
            selected_group: 0,
            list_scroll: 0,
            last_applied_gen: 0,
        }
    }

    pub fn request_refresh(&mut self, force: bool, interval_secs: u64) {
        let interval = Duration::from_secs(interval_secs.clamp(15, 600));
        if !force {
            if let Some(last) = self.last_trigger {
                if last.elapsed() < interval {
                    return;
                }
            }
        }
        {
            let Ok(mut guard) = self.shared.lock() else {
                return;
            };
            if guard.refreshing {
                return;
            }
            guard.refreshing = true;
        }
        self.last_trigger = Some(Instant::now());

        let shared = Arc::clone(&self.shared);
        let cancel = Arc::clone(&self.cancel);
        let _ = std::thread::Builder::new()
            .name("wac-ai-quota".into())
            .stack_size(1024 * 1024)
            .spawn(move || {
                crate::logger::ensure_thread_stack_guarantee();
                let (claude_backoff, claude_cached) = {
                    let g = shared.lock().ok();
                    (
                        g.as_ref().and_then(|s| s.claude_backoff_until),
                        g.as_ref().and_then(|s| s.claude_cached.clone()),
                    )
                };
                let (platforms, next_backoff, next_claude_cache) =
                    discover_all_platforms(&cancel, claude_backoff, claude_cached);
                if let Ok(mut guard) = shared.lock() {
                    guard.platforms = platforms;
                    guard.refreshing = false;
                    guard.generation = guard.generation.wrapping_add(1);
                    guard.claude_backoff_until = next_backoff;
                    if next_claude_cache.is_some() {
                        guard.claude_cached = next_claude_cache;
                    }
                }
            });
    }

    pub fn poll_snapshot(&mut self, enabled: bool, interval_secs: u64) -> Option<AiQuotaSnapshot> {
        if !enabled {
            return None;
        }
        self.request_refresh(false, interval_secs);
        let shared = Arc::clone(&self.shared);
        let guard = shared.lock().ok()?;
        if guard.generation != self.last_applied_gen {
            self.last_applied_gen = guard.generation;
            self.clamp_selection(&guard.platforms);
            return Some(self.build_snapshot(&guard));
        }
        None
    }

    pub fn current_snapshot(&mut self) -> AiQuotaSnapshot {
        let shared = Arc::clone(&self.shared);
        if let Ok(guard) = shared.lock() {
            self.clamp_selection(&guard.platforms);
            return self.build_snapshot(&guard);
        }
        AiQuotaSnapshot::default()
    }

    pub fn select_platform(&mut self, index: usize) -> AiQuotaSnapshot {
        self.selected_platform = index;
        self.selected_group = 0;
        self.current_snapshot()
    }

    pub fn select_group(&mut self, index: usize) -> AiQuotaSnapshot {
        self.selected_group = index;
        self.current_snapshot()
    }

    pub fn scroll_list(&mut self, delta: i32) -> AiQuotaSnapshot {
        if delta > 0 {
            self.list_scroll = self.list_scroll.saturating_add(1);
        } else if delta < 0 {
            self.list_scroll = self.list_scroll.saturating_sub(1);
        }
        self.current_snapshot()
    }

    fn clamp_selection(&mut self, platforms: &[AiPlatformQuota]) {
        if platforms.is_empty() {
            self.selected_platform = 0;
            self.selected_group = 0;
            self.list_scroll = 0;
            return;
        }
        if self.selected_platform >= platforms.len() {
            self.selected_platform = 0;
        }
        let g_len = platforms[self.selected_platform].groups.len();
        if g_len == 0 || self.selected_group >= g_len {
            self.selected_group = 0;
        }
        let max_scroll = platforms.len().saturating_sub(3);
        if self.list_scroll > max_scroll {
            self.list_scroll = max_scroll;
        }
    }

    fn build_snapshot(&self, guard: &SharedAiState) -> AiQuotaSnapshot {
        AiQuotaSnapshot {
            platforms: guard.platforms.clone(),
            selected_platform: self.selected_platform,
            selected_group: self.selected_group,
            list_scroll: self.list_scroll,
            refreshing: guard.refreshing,
            generation: guard.generation,
        }
    }
}

impl Drop for AiMonitorService {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

// ============================================================================
// Multi-platform Auto Discovery (Zero manual binding, 100% real local data)
// ============================================================================

struct RunningProcs {
    antigravity: bool,
    codex: bool,
    claude: bool,
    workbuddy: bool,
    cursor: bool,
}

fn scan_running_agent_processes() -> RunningProcs {
    let mut res = RunningProcs {
        antigravity: false,
        codex: false,
        claude: false,
        workbuddy: false,
        cursor: false,
    };
    let mut pids = [0u32; 1024];
    let mut bytes_returned = 0u32;
    let ok = unsafe {
        EnumProcesses(
            pids.as_mut_ptr(),
            (pids.len() * std::mem::size_of::<u32>()) as u32,
            &mut bytes_returned,
        )
        .is_ok()
    };
    if !ok {
        return res;
    }
    let count = (bytes_returned as usize / std::mem::size_of::<u32>()).min(pids.len());
    let mut path_buf = [0u16; 260];
    for &pid in &pids[..count] {
        if pid == 0 {
            continue;
        }
        unsafe {
            let Ok(handle) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
                continue;
            };
            let mut len = path_buf.len() as u32;
            let got = QueryFullProcessImageNameW(
                handle,
                PROCESS_NAME_WIN32,
                windows::core::PWSTR(path_buf.as_mut_ptr()),
                &mut len,
            )
            .is_ok();
            let _ = CloseHandle(handle);
            if !got || len == 0 {
                continue;
            }
            let full = String::from_utf16_lossy(&path_buf[..len as usize]);
            let exe = full
                .rsplit('\\')
                .next()
                .unwrap_or(&full)
                .to_ascii_lowercase();
            if exe.contains("antigravity") || exe.contains("language_server") {
                res.antigravity = true;
            }
            if exe.contains("codex") {
                res.codex = true;
            }
            if exe == "claude.exe" || exe.starts_with("claude-") {
                res.claude = true;
            }
            if exe.contains("workbuddy") || exe.contains("codebuddy") {
                res.workbuddy = true;
            }
            if exe == "cursor.exe" {
                res.cursor = true;
            }
        }
    }
    res
}

fn is_pid_alive(pid: u32) -> bool {
    if pid == 0 {
        return false;
    }
    unsafe {
        let Ok(handle) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
            return false;
        };
        let mut code: u32 = 0;
        let alive = GetExitCodeProcess(handle, &mut code).is_ok() && code == STILL_ACTIVE.0 as u32;
        let _ = CloseHandle(handle);
        alive
    }
}

fn user_profile_dir() -> Option<PathBuf> {
    std::env::var_os("USERPROFILE").map(PathBuf::from)
}

fn appdata_dir() -> Option<PathBuf> {
    std::env::var_os("APPDATA").map(PathBuf::from)
}

fn local_appdata_dir() -> Option<PathBuf> {
    std::env::var_os("LOCALAPPDATA").map(PathBuf::from)
}

fn discover_all_platforms(
    cancel: &AtomicBool,
    claude_backoff: Option<Instant>,
    claude_cached: Option<AiPlatformQuota>,
) -> (Vec<AiPlatformQuota>, Option<Instant>, Option<AiPlatformQuota>) {
    let procs = scan_running_agent_processes();
    let now_epoch = current_unix_secs();
    let mut list = Vec::new();

    if let Some(ag) = probe_antigravity(cancel, procs.antigravity, now_epoch) {
        list.push(ag);
    }
    if let Some(codex) = probe_codex(cancel, procs.codex, now_epoch) {
        list.push(codex);
    }
    let (claude_opt, next_claude_backoff, next_claude_cache) =
        probe_claude_code(cancel, procs.claude, now_epoch, claude_backoff, claude_cached);
    if let Some(claude) = claude_opt {
        list.push(claude);
    }
    if let Some(wb) = probe_workbuddy(procs.workbuddy, now_epoch) {
        list.push(wb);
    }
    if let Some(cur) = probe_cursor(procs.cursor, now_epoch) {
        list.push(cur);
    }

    if !list.is_empty() {
        let summary: Vec<String> = list
            .iter()
            .map(|p| {
                let pct = p
                    .headline_bucket(0)
                    .map(|b| format!("{}%", b.remaining_pct(now_epoch, p.is_cached())))
                    .unwrap_or_else(|| "-".to_string());
                format!("{}({:?}:{})", p.kind.short_tag(), p.status, pct)
            })
            .collect();
        logger::info("AI", &format!("Detected: {}", summary.join(", ")));
    }

    (list, next_claude_backoff, next_claude_cache)
}

// ---------------- 1. Antigravity ----------------

#[derive(Deserialize)]
struct AgyDaemonInfo {
    pid: Option<u32>,
    #[serde(rename = "httpPort")]
    http_port: Option<u16>,
    #[serde(rename = "httpsPort")]
    https_port: Option<u16>,
    #[serde(rename = "csrfToken")]
    csrf_token: Option<String>,
}

fn find_live_antigravity_endpoint() -> Option<(String, u16, bool, String)> {
    // Priority 1: Explicit environment variables (when launched under Antigravity session)
    if let (Ok(addr), Ok(csrf)) = (
        std::env::var("ANTIGRAVITY_LS_ADDRESS"),
        std::env::var("ANTIGRAVITY_CSRF_TOKEN"),
    ) {
        let csrf = csrf.trim().to_string();
        if !csrf.is_empty() {
            if let Some((host, port_s)) = addr.trim().rsplit_once(':') {
                if let Ok(port) = port_s.parse::<u16>() {
                    return Some((host.to_string(), port, false, csrf));
                }
            }
        }
    }

    // Priority 2: Official daemon discovery files in ~/.gemini/antigravity/daemon/*.json
    let home = user_profile_dir()?;
    let daemon_dir = home.join(".gemini").join("antigravity").join("daemon");
    let entries = fs::read_dir(&daemon_dir).ok()?;
    let mut files: Vec<(SystemTime, PathBuf)> = entries
        .flatten()
        .filter_map(|e| {
            let p = e.path();
            if p.extension().and_then(|s| s.to_str()) != Some("json") {
                return None;
            }
            let mtime = e.metadata().ok()?.modified().ok()?;
            Some((mtime, p))
        })
        .collect();
    files.sort_by(|a, b| b.0.cmp(&a.0));

    for (_, path) in files.into_iter().take(16) {
        let Ok(raw) = fs::read_to_string(&path) else {
            continue;
        };
        let Ok(info) = serde_json::from_str::<AgyDaemonInfo>(&raw) else {
            continue;
        };
        let Some(csrf) = info.csrf_token.filter(|s| !s.trim().is_empty()) else {
            continue;
        };
        if let Some(pid) = info.pid {
            if !is_pid_alive(pid) {
                continue;
            }
        }
        if let Some(port) = info.http_port.filter(|&p| p > 0) {
            return Some(("127.0.0.1".to_string(), port, false, csrf));
        }
        if let Some(port) = info.https_port.filter(|&p| p > 0) {
            return Some(("127.0.0.1".to_string(), port, true, csrf));
        }
    }
    None
}

fn call_antigravity_rpc(
    host: &str,
    port: u16,
    secure: bool,
    csrf: &str,
    method: &str,
    cancel: &AtomicBool,
) -> Option<Value> {
    let path = format!("/exa.language_server_pb.LanguageServerService/{method}");
    let headers = format!("Content-Type: application/json\r\nx-codeium-csrf-token: {csrf}\r\n");
    let deadline = Instant::now() + Duration::from_millis(2800);
    let (status, body) = http_post_local(host, port, secure, &path, &headers, b"{}", cancel, deadline)?;
    if !(200..300).contains(&status) {
        return None;
    }
    serde_json::from_slice::<Value>(&body).ok()
}

pub fn parse_antigravity_payload(
    quota_val: Option<&Value>,
    user_val: Option<&Value>,
    now_epoch: i64,
) -> Option<AiPlatformQuota> {
    let user = user_val
        .and_then(|v| {
            v.get("userStatus")
                .or_else(|| v.get("response").and_then(|r| r.get("userStatus")))
                .or(Some(v))
        });

    let email = user
        .and_then(|u| u.get("email"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    let name = user
        .and_then(|u| u.get("name"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    let tier_raw = user
        .and_then(|u| {
            u.pointer("/userTier/name")
                .or_else(|| u.pointer("/userTier/description"))
                .or_else(|| u.pointer("/planStatus/planInfo/planName"))
        })
        .and_then(Value::as_str)
        .unwrap_or("");

    let mut gemini = AiModelGroup {
        id: "gemini".to_string(),
        label: "Gemini".to_string(),
        primary: None,
        secondary: None,
    };
    let mut claude = AiModelGroup {
        id: "claude".to_string(),
        label: "Claude".to_string(),
        primary: None,
        secondary: None,
    };

    let raw_groups = quota_val
        .and_then(|v| {
            v.pointer("/response/groups")
                .or_else(|| v.get("groups"))
        })
        .and_then(Value::as_array);

    if let Some(arr) = raw_groups {
        for g in arr {
            let g_name = g
                .get("displayName")
                .or_else(|| g.get("id"))
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_ascii_lowercase();
            let is_claude = g_name.contains("claude")
                || g_name.contains("gpt")
                || g_name.contains("3p")
                || g_name.contains("anthropic")
                || g_name.contains("openai");
            let target = if is_claude { &mut claude } else { &mut gemini };

            if let Some(buckets) = g.get("buckets").and_then(Value::as_array) {
                for b in buckets {
                    let Some(frac) = parse_json_fraction(b.get("remainingFraction")) else {
                        continue;
                    };
                    let reset_epoch = parse_json_timestamp_epoch(b.get("resetTime")).unwrap_or(0);
                    let win = b.get("window").and_then(Value::as_str).unwrap_or("");
                    let bid = b
                        .get("bucketId")
                        .or_else(|| b.get("displayName"))
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_ascii_lowercase();
                    let is_weekly = win.eq_ignore_ascii_case("weekly")
                        || bid.contains("weekly")
                        || bid.contains("week")
                        || bid.contains("7d");
                    if is_weekly {
                        target.secondary = Some(AiQuotaBucket {
                            label: "周额度".to_string(),
                            remaining_fraction: frac,
                            reset_at_epoch: reset_epoch,
                        });
                    } else {
                        target.primary = Some(AiQuotaBucket {
                            label: "5h 窗口".to_string(),
                            remaining_fraction: frac,
                            reset_at_epoch: reset_epoch,
                        });
                    }
                }
            }
        }
    }

    let mut groups = Vec::new();
    if gemini.has_any_bucket() {
        groups.push(gemini);
    }
    if claude.has_any_bucket() {
        groups.push(claude);
    }
    if groups.is_empty() && email.is_empty() && name.is_empty() {
        return None;
    }

    let account_label = if !name.is_empty() {
        name.to_string()
    } else if let Some(prefix) = email.split('@').next().filter(|s| !s.is_empty()) {
        prefix.to_string()
    } else {
        "本机登录".to_string()
    };

    Some(AiPlatformQuota {
        kind: AiPlatformKind::Antigravity,
        status: if groups.is_empty() {
            AiPlatformStatus::RunningNoQuota
        } else {
            AiPlatformStatus::Live
        },
        account_label,
        plan_badge: short_plan_badge(tier_raw),
        detail_note: String::new(),
        groups,
        updated_epoch: now_epoch,
    })
}

fn read_agy_quota_card_cache(now_epoch: i64) -> Option<AiPlatformQuota> {
    let home = user_profile_dir()?;
    let path = home
        .join(".gemini")
        .join("config")
        .join("plugins")
        .join("agy-quota-card")
        .join(".quota-accounts.json");
    let raw = fs::read_to_string(path).ok()?;
    let val: Value = serde_json::from_str(&raw).ok()?;
    let acc = val
        .get("localAccounts")
        .and_then(Value::as_array)
        .and_then(|a| a.first())?;

    let mut groups = Vec::new();
    for (key, label) in [("gemini", "Gemini"), ("claude", "Claude")] {
        if let Some(g) = acc.pointer(&format!("/groups/{key}")) {
            let primary = g.get("fiveHour").and_then(|b| {
                let frac = parse_json_fraction(b.get("remainingFraction"))?;
                let reset = parse_json_timestamp_epoch(b.get("resetTime")).unwrap_or(0);
                Some(AiQuotaBucket {
                    label: "5h 窗口".to_string(),
                    remaining_fraction: frac,
                    reset_at_epoch: reset,
                })
            });
            let secondary = g.get("weekly").and_then(|b| {
                let frac = parse_json_fraction(b.get("remainingFraction"))?;
                let reset = parse_json_timestamp_epoch(b.get("resetTime")).unwrap_or(0);
                Some(AiQuotaBucket {
                    label: "周额度".to_string(),
                    remaining_fraction: frac,
                    reset_at_epoch: reset,
                })
            });
            if primary.is_some() || secondary.is_some() {
                groups.push(AiModelGroup {
                    id: key.to_string(),
                    label: label.to_string(),
                    primary,
                    secondary,
                });
            }
        }
    }
    if groups.is_empty() {
        return None;
    }

    let name = acc
        .get("name")
        .or_else(|| acc.get("email"))
        .and_then(Value::as_str)
        .unwrap_or("本地缓存")
        .to_string();
    let plan = acc
        .get("planBadge")
        .or_else(|| acc.get("planName"))
        .and_then(Value::as_str)
        .unwrap_or("");

    Some(AiPlatformQuota {
        kind: AiPlatformKind::Antigravity,
        status: AiPlatformStatus::Cached,
        account_label: name,
        plan_badge: short_plan_badge(plan),
        detail_note: "读取自最近一次本地快照".to_string(),
        groups,
        updated_epoch: now_epoch,
    })
}

fn probe_antigravity(
    cancel: &AtomicBool,
    proc_running: bool,
    now_epoch: i64,
) -> Option<AiPlatformQuota> {
    if let Some((host, port, secure, csrf)) = find_live_antigravity_endpoint() {
        let quota = call_antigravity_rpc(&host, port, secure, &csrf, "RetrieveUserQuotaSummary", cancel);
        let user = call_antigravity_rpc(&host, port, secure, &csrf, "GetUserStatus", cancel);
        if let Some(parsed) = parse_antigravity_payload(quota.as_ref(), user.as_ref(), now_epoch) {
            return Some(parsed);
        }
    }

    if let Some(cached) = read_agy_quota_card_cache(now_epoch) {
        return Some(cached);
    }

    let installed = user_profile_dir()
        .is_some_and(|h| h.join(".gemini").join("antigravity").exists())
        || appdata_dir().is_some_and(|a| a.join("Antigravity").exists());
    if proc_running || installed {
        return Some(AiPlatformQuota {
            kind: AiPlatformKind::Antigravity,
            status: if proc_running {
                AiPlatformStatus::RunningNoQuota
            } else {
                AiPlatformStatus::InstalledIdle
            },
            account_label: String::new(),
            plan_badge: String::new(),
            detail_note: if proc_running {
                "等待本地服务返回额度".to_string()
            } else {
                "启动 Antigravity 后自动同步额度".to_string()
            },
            groups: Vec::new(),
            updated_epoch: now_epoch,
        });
    }
    None
}

// ---------------- 2. Codex (OpenAI) ----------------

fn find_codex_homes() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    let mut push_unique = |p: PathBuf| {
        if p.is_dir() && !dirs.iter().any(|existing: &PathBuf| existing == &p) {
            dirs.push(p);
        }
    };

    if let Some(ch) = std::env::var_os("CODEX_HOME") {
        push_unique(PathBuf::from(ch));
    }
    if let Some(home) = user_profile_dir() {
        push_unique(home.join(".codex"));
    }
    if let Some(app) = appdata_dir() {
        push_unique(app.join("Codex"));
    }
    if let Some(local) = local_appdata_dir() {
        push_unique(local.join("codex"));
        push_unique(local.join("Codex"));
        // Microsoft Store / MSIX Codex Desktop (e.g. OpenAI.Codex_2p2nqsd0c76g0)
        let pkgs = local.join("Packages");
        if let Ok(entries) = fs::read_dir(&pkgs) {
            for entry in entries.flatten() {
                let name = entry.file_name();
                let name_s = name.to_string_lossy();
                if name_s.starts_with("OpenAI.Codex_") {
                    let root = entry.path();
                    push_unique(root.join("LocalCache").join("Local").join(".codex"));
                    push_unique(root.join("LocalCache").join("Roaming").join(".codex"));
                    push_unique(root.join("LocalCache").join("Local").join("Codex"));
                    push_unique(root.join("LocalState").join(".codex"));
                    push_unique(root.join("LocalState"));
                    push_unique(root.join("RoamingState"));
                }
            }
        }
    }
    dirs
}

fn find_codex_auth_files(homes: &[PathBuf]) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for dir in homes {
        let p = dir.join("auth.json");
        if p.is_file() {
            out.push(p);
        }
    }
    out
}

fn parse_codex_window(win: &Value, default_label: &str, now_epoch: i64) -> Option<AiQuotaBucket> {
    let used = win
        .get("used_percent")
        .or_else(|| win.get("usedPercent"))
        .and_then(Value::as_f64)?;
    let remaining = (1.0 - (used / 100.0)).clamp(0.0, 1.0) as f32;
    let reset_at = win
        .get("reset_at")
        .or_else(|| win.get("resets_at"))
        .or_else(|| win.get("resetsAt"))
        .or_else(|| win.get("resetAt"))
        .and_then(parse_json_timestamp_epoch_opt)
        .or_else(|| {
            win.get("reset_after_seconds")
                .or_else(|| win.get("resetAfterSeconds"))
                .and_then(Value::as_i64)
                .filter(|&s| s > 0)
                .map(|s| now_epoch + s)
        })
        .unwrap_or(0);
    // 优先按窗口时长识别标签，缺失或非常规时长时回退至字段位置默认标签
    let parse_pos_i64 = |v: &Value| -> Option<i64> {
        v.as_i64().filter(|&n| n > 0).or_else(|| {
            v.as_f64()
                .filter(|f| f.is_finite() && *f > 0.0 && *f < (i64::MAX as f64))
                .map(|f| f.round() as i64)
                .filter(|&n| n > 0)
        })
    };
    let window_secs = ["window_minutes", "windowMinutes"]
        .into_iter()
        .find_map(|k| {
            win.get(k)
                .and_then(parse_pos_i64)
                .and_then(|m| m.checked_mul(60))
        })
        .or_else(|| {
            [
                "limit_window_seconds",
                "limitWindowSeconds",
                "window_seconds",
                "windowSeconds",
            ]
            .into_iter()
            .find_map(|k| win.get(k).and_then(parse_pos_i64))
        });
    let label = match window_secs {
        Some(18_000) => "5h 窗口",
        Some(604_800) => "周额度",
        _ => default_label,
    };
    Some(AiQuotaBucket {
        label: label.to_string(),
        remaining_fraction: remaining,
        reset_at_epoch: reset_at,
    })
}

pub fn parse_codex_usage_payload(val: &Value, now_epoch: i64) -> Option<AiPlatformQuota> {
    let plan = val
        .get("plan_type")
        .or_else(|| val.get("planType"))
        .and_then(Value::as_str)
        .unwrap_or("");
    let rl = val
        .get("rate_limit")
        .or_else(|| val.get("rate_limits"))
        .or_else(|| val.get("rateLimits"))?;

    let primary = rl
        .get("primary_window")
        .or_else(|| rl.get("primary"))
        .and_then(|w| parse_codex_window(w, "5h 窗口", now_epoch));
    let secondary = rl
        .get("secondary_window")
        .or_else(|| rl.get("secondary"))
        .and_then(|w| parse_codex_window(w, "周额度", now_epoch));
    if primary.is_none() && secondary.is_none() {
        return None;
    }

    Some(AiPlatformQuota {
        kind: AiPlatformKind::Codex,
        status: AiPlatformStatus::Live,
        account_label: "OpenAI".to_string(),
        plan_badge: short_plan_badge(plan),
        detail_note: String::new(),
        groups: vec![AiModelGroup {
            id: "codex".to_string(),
            label: "Codex".to_string(),
            primary,
            secondary,
        }],
        updated_epoch: now_epoch,
    })
}

/// Parses a single JSONL line from Codex `sessions/**/*.jsonl` for embedded `rate_limits`.
pub fn parse_codex_session_jsonl_line(
    line: &str,
    now_epoch: i64,
    is_cached: bool,
) -> Option<AiPlatformQuota> {
    if !line.contains("rate_limits") && !line.contains("rateLimits") {
        return None;
    }
    let v: Value = serde_json::from_str(line).ok()?;
    let rl = v
        .pointer("/payload/rate_limits")
        .or_else(|| v.pointer("/payload/rateLimits"))
        .or_else(|| v.get("rate_limits"))
        .or_else(|| v.get("rateLimits"))?;
    let plan = rl
        .get("plan_type")
        .or_else(|| rl.get("planType"))
        .or_else(|| v.pointer("/payload/plan_type"))
        .and_then(Value::as_str)
        .unwrap_or("");

    let primary = rl
        .get("primary")
        .or_else(|| rl.get("primary_window"))
        .and_then(|w| parse_codex_window(w, "5h 窗口", now_epoch));
    let secondary = rl
        .get("secondary")
        .or_else(|| rl.get("secondary_window"))
        .and_then(|w| parse_codex_window(w, "周额度", now_epoch));
    if primary.is_none() && secondary.is_none() {
        return None;
    }

    Some(AiPlatformQuota {
        kind: AiPlatformKind::Codex,
        status: if is_cached {
            AiPlatformStatus::Cached
        } else {
            AiPlatformStatus::Live
        },
        account_label: "OpenAI".to_string(),
        plan_badge: short_plan_badge(plan),
        detail_note: if is_cached {
            "读取自本地 Codex 会话快照".to_string()
        } else {
            String::new()
        },
        groups: vec![AiModelGroup {
            id: "codex".to_string(),
            label: "Codex".to_string(),
            primary,
            secondary,
        }],
        updated_epoch: now_epoch,
    })
}

fn collect_recent_jsonl_files(dir: &Path, depth: usize, out: &mut Vec<(SystemTime, PathBuf)>) {
    if depth > 4 {
        return;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let mut subdirs: Vec<(SystemTime, PathBuf)> = Vec::new();
    for entry in entries.flatten() {
        let p = entry.path();
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        let mtime = meta.modified().unwrap_or(UNIX_EPOCH);
        if meta.is_dir() {
            subdirs.push((mtime, p));
        } else if p.extension().and_then(|e| e.to_str()) == Some("jsonl") {
            out.push((mtime, p));
        }
    }
    // Sort newest directories first and cap traversal to recent date folders for O(1) latency
    subdirs.sort_by(|a, b| b.0.cmp(&a.0));
    for (_, sub) in subdirs.into_iter().take(6) {
        collect_recent_jsonl_files(&sub, depth + 1, out);
    }
}

fn read_tail_utf8(path: &Path, max_bytes: u64) -> Option<String> {
    let mut file = fs::File::open(path).ok()?;
    let len = file.metadata().ok()?.len();
    if len == 0 {
        return None;
    }
    if len > max_bytes {
        file.seek(SeekFrom::Start(len - max_bytes)).ok()?;
    }
    let mut buf = Vec::with_capacity(len.min(max_bytes) as usize);
    file.read_to_end(&mut buf).ok()?;
    Some(String::from_utf8_lossy(&buf).into_owned())
}

fn probe_codex_session_logs(homes: &[PathBuf], now_epoch: i64) -> Option<AiPlatformQuota> {
    let mut files: Vec<(SystemTime, PathBuf)> = Vec::new();
    for home in homes {
        for sub in ["sessions", "archived_sessions"] {
            let d = home.join(sub);
            if d.is_dir() {
                collect_recent_jsonl_files(&d, 0, &mut files);
            }
        }
    }
    if files.is_empty() {
        return None;
    }
    files.sort_by(|a, b| b.0.cmp(&a.0));
    for (mtime, path) in files.into_iter().take(8) {
        let age_secs = SystemTime::now()
            .duration_since(mtime)
            .map(|d| d.as_secs())
            .unwrap_or(3600);
        let is_cached = age_secs > 1200;
        let Some(tail) = read_tail_utf8(&path, 256 * 1024) else {
            continue;
        };
        for line in tail.lines().rev() {
            if let Some(parsed) = parse_codex_session_jsonl_line(line, now_epoch, is_cached) {
                return Some(parsed);
            }
        }
    }
    None
}

fn probe_codex(cancel: &AtomicBool, proc_running: bool, now_epoch: i64) -> Option<AiPlatformQuota> {
    let homes = find_codex_homes();
    let auth_files = find_codex_auth_files(&homes);
    let mut saw_auth_token = false;
    let mut saw_auth_expired = false;

    for auth_path in &auth_files {
        let Ok(raw) = fs::read_to_string(auth_path) else {
            continue;
        };
        let Ok(v) = serde_json::from_str::<Value>(&raw) else {
            continue;
        };
        let token = v
            .pointer("/tokens/access_token")
            .or_else(|| v.get("access_token"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim();
        let account_id = v
            .pointer("/tokens/account_id")
            .or_else(|| v.get("account_id"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim();
        if token.is_empty() {
            continue;
        }
        saw_auth_token = true;
        let mut headers = format!(
            "Authorization: Bearer {token}\r\noriginator: Codex Desktop\r\nOAI-Product-Sku: CODEX\r\nAccept: application/json\r\n"
        );
        if !account_id.is_empty() {
            headers.push_str(&format!("ChatGPT-Account-Id: {account_id}\r\n"));
        }
        let deadline = Instant::now() + Duration::from_millis(3200);
        if let Some((status, body)) = http_get(
            "chatgpt.com",
            "/backend-api/wham/usage",
            &headers,
            cancel,
            deadline,
        ) {
            if (200..300).contains(&status) {
                if let Ok(json) = serde_json::from_slice::<Value>(&body) {
                    if let Some(parsed) = parse_codex_usage_payload(&json, now_epoch) {
                        return Some(parsed);
                    }
                }
            } else if status == 401 {
                saw_auth_expired = true;
            }
        }
    }

    // Fallback 2 (Zero network dependency): latest real `rate_limits` from Codex Desktop / CLI session JSONL logs
    if let Some(from_sessions) = probe_codex_session_logs(&homes, now_epoch) {
        return Some(from_sessions);
    }

    if saw_auth_expired {
        return Some(AiPlatformQuota {
            kind: AiPlatformKind::Codex,
            status: AiPlatformStatus::AuthRequired,
            account_label: "OpenAI".to_string(),
            plan_badge: String::new(),
            detail_note: "登录凭据已过期，请在 Codex 重新登录".to_string(),
            groups: Vec::new(),
            updated_epoch: now_epoch,
        });
    }

    if saw_auth_token {
        return Some(AiPlatformQuota {
            kind: AiPlatformKind::Codex,
            status: AiPlatformStatus::RunningNoQuota,
            account_label: "OpenAI".to_string(),
            plan_badge: String::new(),
            detail_note: "已识别登录态，等待网络或新对话同步额度".to_string(),
            groups: Vec::new(),
            updated_epoch: now_epoch,
        });
    }

    let installed = !homes.is_empty();
    if proc_running || installed {
        return Some(AiPlatformQuota {
            kind: AiPlatformKind::Codex,
            status: if proc_running {
                AiPlatformStatus::RunningNoQuota
            } else {
                AiPlatformStatus::InstalledIdle
            },
            account_label: String::new(),
            plan_badge: String::new(),
            detail_note: if proc_running {
                "已在运行，完成一次对话或登录 Codex CLI 后自动同步额度".to_string()
            } else {
                "启动 Codex 后自动同步额度".to_string()
            },
            groups: Vec::new(),
            updated_epoch: now_epoch,
        });
    }
    None
}

// ---------------- 3. Claude Code (Anthropic) ----------------

pub fn parse_claude_usage_payload(
    val: &Value,
    plan_hint: &str,
    now_epoch: i64,
) -> Option<AiPlatformQuota> {
    let parse_bucket = |obj: &Value, label: &str| -> Option<AiQuotaBucket> {
        let util = obj.get("utilization").and_then(Value::as_f64)?;
        let frac = if util <= 1.0 {
            (1.0 - util).clamp(0.0, 1.0)
        } else {
            (1.0 - util / 100.0).clamp(0.0, 1.0)
        } as f32;
        let reset = parse_json_timestamp_epoch(obj.get("resets_at")).unwrap_or(0);
        Some(AiQuotaBucket {
            label: label.to_string(),
            remaining_fraction: frac,
            reset_at_epoch: reset,
        })
    };

    let primary = val
        .get("five_hour")
        .and_then(|o| parse_bucket(o, "5h 窗口"));
    let secondary = val
        .get("seven_day")
        .and_then(|o| parse_bucket(o, "周额度"));
    if primary.is_none() && secondary.is_none() {
        return None;
    }

    Some(AiPlatformQuota {
        kind: AiPlatformKind::ClaudeCode,
        status: AiPlatformStatus::Live,
        account_label: "Anthropic".to_string(),
        plan_badge: short_plan_badge(plan_hint),
        detail_note: String::new(),
        groups: vec![AiModelGroup {
            id: "claude".to_string(),
            label: "Claude".to_string(),
            primary,
            secondary,
        }],
        updated_epoch: now_epoch,
    })
}

fn probe_claude_code(
    cancel: &AtomicBool,
    proc_running: bool,
    now_epoch: i64,
    backoff_until: Option<Instant>,
    cached: Option<AiPlatformQuota>,
) -> (Option<AiPlatformQuota>, Option<Instant>, Option<AiPlatformQuota>) {
    let Some(home) = user_profile_dir() else {
        return (None, backoff_until, None);
    };
    let claude_dir = home.join(".claude");
    let cred_path = [
        claude_dir.join(".credentials.json"),
        claude_dir.join("credentials.json"),
    ]
    .into_iter()
    .find(|p| p.is_file());

    if let Some(path) = cred_path {
        // Respect strict rate-limit backoff / 120s minimum poll cadence for Anthropic OAuth usage
        if let Some(until) = backoff_until {
            if Instant::now() < until {
                if let Some(mut c) = cached {
                    c.status = AiPlatformStatus::Cached;
                    return (Some(c), backoff_until, None);
                }
            }
        }
        if let Some(ref c) = cached {
            if now_epoch.saturating_sub(c.updated_epoch) < 120 {
                return (Some(c.clone()), backoff_until, None);
            }
        }

        if let Ok(raw) = fs::read_to_string(&path) {
            if let Ok(v) = serde_json::from_str::<Value>(&raw) {
                let token = v
                    .pointer("/claudeAiOauth/accessToken")
                    .or_else(|| v.get("accessToken"))
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .trim();
                let plan = v
                    .pointer("/claudeAiOauth/subscriptionType")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                if !token.is_empty() {
                    let headers = format!(
                        "Authorization: Bearer {token}\r\nanthropic-beta: oauth-2025-04-20\r\nAccept: application/json\r\n"
                    );
                    let deadline = Instant::now() + Duration::from_millis(3200);
                    if let Some((status, body)) = http_get(
                        "api.anthropic.com",
                        "/api/oauth/usage",
                        &headers,
                        cancel,
                        deadline,
                    ) {
                        if (200..300).contains(&status) {
                            if let Ok(json) = serde_json::from_slice::<Value>(&body) {
                                if let Some(parsed) = parse_claude_usage_payload(&json, plan, now_epoch) {
                                    return (Some(parsed.clone()), None, Some(parsed));
                                }
                            }
                        } else if status == 429 {
                            let next_bo = Some(Instant::now() + Duration::from_secs(300));
                            if let Some(mut c) = cached {
                                c.status = AiPlatformStatus::Cached;
                                c.detail_note = "已触发限流保护，5 分钟后自动重试".to_string();
                                return (Some(c), next_bo, None);
                            }
                            return (
                                Some(AiPlatformQuota {
                                    kind: AiPlatformKind::ClaudeCode,
                                    status: AiPlatformStatus::Error,
                                    account_label: "Anthropic".to_string(),
                                    plan_badge: short_plan_badge(plan),
                                    detail_note: "接口限流，5 分钟后自动重试".to_string(),
                                    groups: Vec::new(),
                                    updated_epoch: now_epoch,
                                }),
                                next_bo,
                                None,
                            );
                        }
                    }
                }
            }
        }
    }

    if proc_running || claude_dir.exists() {
        return (
            Some(AiPlatformQuota {
                kind: AiPlatformKind::ClaudeCode,
                status: if proc_running {
                    AiPlatformStatus::RunningNoQuota
                } else {
                    AiPlatformStatus::InstalledIdle
                },
                account_label: String::new(),
                plan_badge: String::new(),
                detail_note: "登录 Claude Code 后自动同步额度".to_string(),
                groups: Vec::new(),
                updated_epoch: now_epoch,
            }),
            backoff_until,
            None,
        );
    }
    (None, backoff_until, None)
}

// ---------------- 4. WorkBuddy / CodeBuddy ----------------

fn probe_workbuddy(proc_running: bool, now_epoch: i64) -> Option<AiPlatformQuota> {
    let home = user_profile_dir();
    let wb_dir = home.as_ref().map(|h| h.join(".workbuddy"));
    let cb_dir = home.as_ref().map(|h| h.join(".codebuddy"));
    let app_dir = appdata_dir().map(|a| a.join("WorkBuddy"));

    let installed = wb_dir.as_ref().is_some_and(|p| p.exists())
        || cb_dir.as_ref().is_some_and(|p| p.exists())
        || app_dir.as_ref().is_some_and(|p| p.exists());
    if !proc_running && !installed {
        return None;
    }

    let mut model_count = 0usize;
    if let Some(ref cb) = cb_dir {
        let models_path = cb.join("models.json");
        if let Ok(raw) = fs::read_to_string(models_path) {
            if let Ok(v) = serde_json::from_str::<Value>(&raw) {
                if let Some(arr) = v.as_array() {
                    model_count = arr.len();
                } else if let Some(arr) = v.get("models").and_then(Value::as_array) {
                    model_count = arr.len();
                } else if let Some(obj) = v.as_object() {
                    model_count = obj.len();
                }
            }
        }
    }

    let note = if model_count > 0 {
        if crate::i18n::is_english() {
            format!("Detected · {model_count} models")
        } else {
            format!("本地已识别 · 已配置 {model_count} 个模型")
        }
    } else if proc_running {
        "本地进程运行中 · 暂未开放额度接口".to_string()
    } else {
        "已检测到本地安装 · 暂未开放额度接口".to_string()
    };

    Some(AiPlatformQuota {
        kind: AiPlatformKind::WorkBuddy,
        status: if proc_running {
            AiPlatformStatus::RunningNoQuota
        } else {
            AiPlatformStatus::InstalledIdle
        },
        account_label: "本地已检测".to_string(),
        plan_badge: if proc_running {
            "在线".to_string()
        } else {
            "本地".to_string()
        },
        detail_note: note,
        groups: Vec::new(),
        updated_epoch: now_epoch,
    })
}

// ---------------- 5. Cursor ----------------

fn probe_cursor(proc_running: bool, now_epoch: i64) -> Option<AiPlatformQuota> {
    let installed = appdata_dir().is_some_and(|a| a.join("Cursor").exists())
        || user_profile_dir().is_some_and(|h| h.join(".cursor").exists());
    if !proc_running && !installed {
        return None;
    }
    Some(AiPlatformQuota {
        kind: AiPlatformKind::Cursor,
        status: if proc_running {
            AiPlatformStatus::RunningNoQuota
        } else {
            AiPlatformStatus::InstalledIdle
        },
        account_label: "本地已检测".to_string(),
        plan_badge: if proc_running {
            "在线".to_string()
        } else {
            "本地".to_string()
        },
        detail_note: "已检测到本地环境".to_string(),
        groups: Vec::new(),
        updated_epoch: now_epoch,
    })
}

// ============================================================================
// Pure Integer Time & Parsing Utilities (Zero chrono / regex dependencies)
// ============================================================================

pub fn current_unix_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

fn short_plan_badge(raw: &str) -> String {
    let s = raw.trim();
    if s.is_empty() {
        return String::new();
    }
    let lower = s.to_ascii_lowercase();
    if lower.contains("ultra") {
        "Ultra".to_string()
    } else if lower.contains("enterprise") {
        "Ent".to_string()
    } else if lower.contains("team") {
        "Team".to_string()
    } else if lower.contains("max") {
        "Max".to_string()
    } else if lower.contains("plus") {
        "Plus".to_string()
    } else if lower.contains("pro") {
        "Pro".to_string()
    } else if lower.contains("free") || lower.contains("hobby") || lower.contains("starter") {
        "Free".to_string()
    } else {
        s.chars().take(10).collect()
    }
}

fn parse_json_fraction(v: Option<&Value>) -> Option<f32> {
    let v = v?;
    if let Some(n) = v.as_f64() {
        if n.is_finite() && (0.0..=1.0).contains(&n) {
            return Some(n as f32);
        }
    }
    if let Some(s) = v.as_str() {
        let t = s.trim();
        if let Some(pct) = t.strip_suffix('%') {
            if let Ok(n) = pct.trim().parse::<f64>() {
                if n.is_finite() {
                    return Some((n / 100.0).clamp(0.0, 1.0) as f32);
                }
            }
        } else if let Ok(n) = t.parse::<f64>() {
            if n.is_finite() && (0.0..=1.0).contains(&n) {
                return Some(n as f32);
            }
        }
    }
    None
}

fn parse_json_timestamp_epoch(v: Option<&Value>) -> Option<i64> {
    parse_json_timestamp_epoch_opt(v?)
}

fn parse_json_timestamp_epoch_opt(v: &Value) -> Option<i64> {
    if let Some(n) = v.as_i64() {
        if n <= 0 {
            return None;
        }
        return Some(if n > 1_000_000_000_000 { n / 1000 } else { n });
    }
    if let Some(n) = v.as_f64() {
        if !n.is_finite() || n <= 0.0 {
            return None;
        }
        return Some(if n > 1e12 { (n / 1000.0) as i64 } else { n as i64 });
    }
    if let Some(s) = v.as_str() {
        let t = s.trim();
        if t.is_empty() {
            return None;
        }
        if let Ok(n) = t.parse::<i64>() {
            if n > 0 {
                return Some(if n > 1_000_000_000_000 { n / 1000 } else { n });
            }
        }
        return parse_iso8601_utc_epoch(t);
    }
    None
}

/// Parses RFC 3339 / ISO-8601 UTC or offset timestamps like `2026-12-15T23:15:00Z`
/// or `2026-12-15T23:15:00.123+08:00` into Unix epoch seconds.
pub fn parse_iso8601_utc_epoch(s: &str) -> Option<i64> {
    let b = s.trim().as_bytes();
    if b.len() < 19 || b[4] != b'-' || b[7] != b'-' || (b[10] != b'T' && b[10] != b' ') || b[13] != b':' || b[16] != b':' {
        return None;
    }
    let year: i64 = s.get(0..4)?.parse().ok()?;
    let month: i64 = s.get(5..7)?.parse().ok()?;
    let day: i64 = s.get(8..10)?.parse().ok()?;
    let hour: i64 = s.get(11..13)?.parse().ok()?;
    let min: i64 = s.get(14..16)?.parse().ok()?;
    let sec: i64 = s.get(17..19)?.parse().ok()?;
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) || hour > 23 || min > 59 || sec > 60 {
        return None;
    }

    // Parse optional fractional seconds and timezone offset
    let mut i = 19;
    if i < b.len() && b[i] == b'.' {
        i += 1;
        while i < b.len() && b[i].is_ascii_digit() {
            i += 1;
        }
    }
    let mut tz_offset_secs: i64 = 0;
    if i < b.len() {
        match b[i] {
            b'Z' | b'z' => {}
            b'+' | b'-' => {
                let sign = if b[i] == b'+' { 1 } else { -1 };
                let rest = s.get(i + 1..)?;
                let (oh, om) = if let Some((h, m)) = rest.split_once(':') {
                    (h.parse::<i64>().ok()?, m.get(0..2)?.parse::<i64>().ok()?)
                } else if rest.len() >= 4 {
                    (rest[0..2].parse::<i64>().ok()?, rest[2..4].parse::<i64>().ok()?)
                } else {
                    return None;
                };
                tz_offset_secs = sign * (oh * 3600 + om * 60);
            }
            _ => {}
        }
    }

    let days = days_from_civil(year, month, day);
    Some(days * 86400 + hour * 3600 + min * 60 + sec - tz_offset_secs)
}

/// Howard Hinnant's civil-to-days algorithm (days since 1970-01-01).
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let doy = (153 * (m + if m > 2 { -3 } else { 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
}

pub fn format_compact_eta(total_secs: u64) -> String {
    if total_secs == 0 {
        return crate::i18n::pick("即将刷新", "Soon").to_string();
    }
    let days = total_secs / 86400;
    let hours = (total_secs % 86400) / 3600;
    let mins = (total_secs % 3600) / 60;
    if crate::i18n::is_english() {
        if days > 0 {
            format!("{days}d {hours}h")
        } else if hours > 0 {
            format!("{hours}h {mins:02}m")
        } else {
            format!("{}m", mins.max(1))
        }
    } else if days > 0 {
        format!("{days}天{hours}时")
    } else if hours > 0 {
        format!("{hours}时{mins:02}分")
    } else {
        format!("{}分", mins.max(1))
    }
}

fn epoch_to_local_ymdhm(epoch_secs: i64) -> Option<(u16, u16, u16, u16, u16)> {
    const EPOCH_DIFF_100NS: u64 = 116_444_736_000_000_000;
    let ticks = (epoch_secs.max(0) as u64)
        .checked_mul(10_000_000)?
        .checked_add(EPOCH_DIFF_100NS)?;
    let ft = FILETIME {
        dwLowDateTime: (ticks & 0xFFFF_FFFF) as u32,
        dwHighDateTime: (ticks >> 32) as u32,
    };
    unsafe {
        let mut local_ft = FILETIME::default();
        FileTimeToLocalFileTime(&ft, &mut local_ft).ok()?;
        let mut st = windows::Win32::Foundation::SYSTEMTIME::default();
        FileTimeToSystemTime(&local_ft, &mut st).ok()?;
        Some((st.wYear, st.wMonth, st.wDay, st.wHour, st.wMinute))
    }
}

pub fn format_local_reset_clock(reset_epoch: i64, now_epoch: i64) -> String {
    let Some((ty, tm, td, th, tmin)) = epoch_to_local_ymdhm(reset_epoch) else {
        return String::new();
    };
    let Some((ny, nm, nd, _, _)) = epoch_to_local_ymdhm(now_epoch) else {
        return format!("{tm:02}/{td:02} {th:02}:{tmin:02}");
    };
    let day_diff =
        days_from_civil(ty as i64, tm as i64, td as i64) - days_from_civil(ny as i64, nm as i64, nd as i64);
    match day_diff {
        0 => if crate::i18n::is_english() { format!("Today {th:02}:{tmin:02}") } else { format!("今日 {th:02}:{tmin:02}") },
        1 => if crate::i18n::is_english() { format!("Tmrw {th:02}:{tmin:02}") } else { format!("明日 {th:02}:{tmin:02}") },
        _ => format!("{tm:02}/{td:02} {th:02}:{tmin:02}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn iso8601_utc_and_offset_parse_accurately() {
        assert_eq!(parse_iso8601_utc_epoch("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(
            parse_iso8601_utc_epoch("2026-12-15T16:00:00Z"),
            parse_iso8601_utc_epoch("2026-12-16T00:00:00+08:00")
        );
        assert_eq!(
            parse_iso8601_utc_epoch("2026-12-15T16:00:00.999Z"),
            parse_iso8601_utc_epoch("2026-12-15T16:00:00Z")
        );
    }

    #[test]
    fn antigravity_payload_parses_gemini_and_claude_buckets() {
        let quota: Value = serde_json::from_str(
            r#"{
                "groups": [
                    {
                        "id": "gemini",
                        "displayName": "Gemini",
                        "buckets": [
                            {"window": "5h", "remainingFraction": 0.84, "resetTime": "2026-12-15T20:00:00Z"},
                            {"window": "weekly", "remainingFraction": 0.62, "resetTime": "2026-12-20T00:00:00Z"}
                        ]
                    },
                    {
                        "id": "claude",
                        "displayName": "Claude & GPT",
                        "buckets": [
                            {"window": "5h", "remainingFraction": 0.30, "resetTime": "2026-12-15T18:30:00Z"}
                        ]
                    }
                ]
            }"#,
        )
        .unwrap();
        let user: Value = serde_json::from_str(
            r#"{
                "userStatus": {
                    "email": "dev@example.com",
                    "name": "Dev",
                    "userTier": {"name": "Google AI Pro"}
                }
            }"#,
        )
        .unwrap();
        let parsed = parse_antigravity_payload(Some(&quota), Some(&user), 1_797_340_000).unwrap();
        assert_eq!(parsed.kind, AiPlatformKind::Antigravity);
        assert_eq!(parsed.status, AiPlatformStatus::Live);
        assert_eq!(parsed.plan_badge, "Pro");
        assert_eq!(parsed.account_label, "Dev");
        assert_eq!(parsed.groups.len(), 2);
        assert_eq!(parsed.groups[0].primary.as_ref().unwrap().remaining_pct(0, false), 84);
        assert_eq!(parsed.groups[0].secondary.as_ref().unwrap().remaining_pct(0, false), 62);
        assert_eq!(parsed.groups[1].primary.as_ref().unwrap().remaining_pct(0, false), 30);
        assert_eq!(AiPlatformKind::Antigravity.short_tag(), "AGI");
        assert_eq!(AiPlatformKind::Codex.short_tag(), "CDX");
        assert_eq!(AiPlatformKind::ClaudeCode.short_tag(), "CC");
        assert_eq!(AiPlatformKind::WorkBuddy.short_tag(), "WB");
        assert_eq!(AiPlatformKind::Cursor.short_tag(), "Cursor");
        assert_eq!(AiCompactStyle::default(), AiCompactStyle::TagDualRing);
    }

    #[test]
    fn codex_payload_parses_windows_and_remaining_percent() {
        let payload: Value = serde_json::from_str(
            r#"{
                "plan_type": "pro",
                "rate_limit": {
                    "primary_window": {"used_percent": 15, "reset_after_seconds": 7200},
                    "secondary_window": {"used_percent": 40, "reset_at": 1797500000}
                }
            }"#,
        )
        .unwrap();
        let parsed = parse_codex_usage_payload(&payload, 1_797_340_000).unwrap();
        assert_eq!(parsed.kind, AiPlatformKind::Codex);
        assert_eq!(parsed.plan_badge, "Pro");
        assert_eq!(parsed.groups[0].primary.as_ref().unwrap().remaining_pct(1_797_340_000, false), 85);
        assert_eq!(parsed.groups[0].secondary.as_ref().unwrap().remaining_pct(1_797_340_000, false), 60);
    }

    #[test]
    fn codex_session_jsonl_parses_embedded_rate_limits() {
        let line = r#"{"type":"event_msg","payload":{"type":"token_count","rate_limits":{"plan_type":"plus","primary":{"used_percent":28.0,"window_minutes":300,"resets_at":1797400000},"secondary":{"used_percent":12.0,"window_minutes":10080,"resets_at":1797900000}}}}"#;
        let parsed = parse_codex_session_jsonl_line(line, 1_797_340_000, false).unwrap();
        assert_eq!(parsed.kind, AiPlatformKind::Codex);
        assert_eq!(parsed.status, AiPlatformStatus::Live);
        assert_eq!(parsed.plan_badge, "Plus");
        assert_eq!(parsed.groups[0].primary.as_ref().unwrap().remaining_pct(1_797_340_000, false), 72);
        assert_eq!(parsed.groups[0].secondary.as_ref().unwrap().remaining_pct(1_797_340_000, false), 88);

        let camel_line = r#"{"rateLimits":{"planType":"pro","primary":{"usedPercent":55,"resetsAt":1797400000}}}"#;
        let parsed2 = parse_codex_session_jsonl_line(camel_line, 1_797_340_000, true).unwrap();
        assert_eq!(parsed2.status, AiPlatformStatus::Cached);
        assert_eq!(parsed2.plan_badge, "Pro");
        assert_eq!(parsed2.groups[0].primary.as_ref().unwrap().remaining_pct(1_797_340_000, true), 45);
        assert_eq!(parsed2.groups[0].primary.as_ref().unwrap().label, "5h 窗口");
    }

    #[test]
    fn codex_weekly_only_primary_window_uses_weekly_label() {
        // 仅返回周额度窗口时，会话日志与在线响应均应按时长识别为「周额度」
        let jsonl = r#"{"type":"event_msg","payload":{"type":"token_count","rate_limits":{"primary":{"used_percent":25,"window_minutes":10080},"secondary":null}}}"#;
        let parsed_jsonl = parse_codex_session_jsonl_line(jsonl, 0, false).unwrap();
        let primary_jsonl = parsed_jsonl.groups[0].primary.as_ref().unwrap();
        assert_eq!(primary_jsonl.label, "周额度");
        assert_eq!(primary_jsonl.remaining_pct(0, false), 75);
        assert!(parsed_jsonl.groups[0].secondary.is_none());

        let camel_jsonl = r#"{"rateLimits":{"primary":{"usedPercent":25,"windowMinutes":10080},"secondary":null}}"#;
        let parsed_camel = parse_codex_session_jsonl_line(camel_jsonl, 0, false).unwrap();
        assert_eq!(parsed_camel.groups[0].primary.as_ref().unwrap().label, "周额度");

        let api_weekly: Value = serde_json::from_str(
            r#"{"rate_limit":{"primary_window":{"limit_window_seconds":604800,"used_percent":25},"secondary_window":null}}"#,
        )
        .unwrap();
        let parsed_api = parse_codex_usage_payload(&api_weekly, 0).unwrap();
        let primary_api = parsed_api.groups[0].primary.as_ref().unwrap();
        assert_eq!(primary_api.label, "周额度");
        assert_eq!(primary_api.remaining_pct(0, false), 75);
        assert!(parsed_api.groups[0].secondary.is_none());

        let api_5h: Value = serde_json::from_str(
            r#"{"rate_limit":{"primary_window":{"limit_window_seconds":18000,"used_percent":25},"secondary_window":null}}"#,
        )
        .unwrap();
        let parsed_5h = parse_codex_usage_payload(&api_5h, 0).unwrap();
        assert_eq!(parsed_5h.groups[0].primary.as_ref().unwrap().label, "5h 窗口");
    }

    #[test]
    fn claude_payload_parses_utilization_correctly() {
        let payload: Value = serde_json::from_str(
            r#"{
                "five_hour": {"utilization": 25.0, "resets_at": "2026-12-15T21:00:00Z"},
                "seven_day": {"utilization": 10.0, "resets_at": "2026-12-21T00:00:00Z"}
            }"#,
        )
        .unwrap();
        let parsed = parse_claude_usage_payload(&payload, "max", 1_797_340_000).unwrap();
        assert_eq!(parsed.kind, AiPlatformKind::ClaudeCode);
        assert_eq!(parsed.plan_badge, "Max");
        assert_eq!(parsed.groups[0].primary.as_ref().unwrap().remaining_pct(1_797_340_000, false), 75);
        assert_eq!(parsed.groups[0].secondary.as_ref().unwrap().remaining_pct(1_797_340_000, false), 90);
    }

    #[test]
    fn format_compact_eta_covers_days_hours_and_minutes() {
        assert_eq!(format_compact_eta(90_000), "1天1时");
        assert_eq!(format_compact_eta(7_500), "2时05分");
        assert_eq!(format_compact_eta(180), "3分");
    }

    #[test]
    fn sidebar_order_pins_ai_quota_first_on_default_and_upgrade() {
        let mut cfg = crate::config::AppConfig::default();
        cfg.sanitize();
        assert_eq!(cfg.sidebar_order[0], crate::widgets::WidgetKind::AiQuota);

        // Upgrading from legacy config without AiQuota should also pin AiQuota first
        cfg.sidebar_order = vec![
            crate::widgets::WidgetKind::Clock,
            crate::widgets::WidgetKind::Weather,
            crate::widgets::WidgetKind::Resource,
        ];
        cfg.sanitize();
        assert_eq!(cfg.sidebar_order[0], crate::widgets::WidgetKind::AiQuota);
        assert_eq!(cfg.sidebar_order[1], crate::widgets::WidgetKind::Clock);
    }

    #[test]
    fn local_discovery_smoke_runs_without_panicking() {
        let cancel = AtomicBool::new(false);
        let (platforms, _, _) = discover_all_platforms(&cancel, None, None);
        // Should cleanly discover local platforms without panicking or fabricating invalid percentages
        for p in &platforms {
            for g in &p.groups {
                if let Some(ref b) = g.primary {
                    assert!((0.0..=1.0).contains(&b.remaining_fraction));
                }
                if let Some(ref b) = g.secondary {
                    assert!((0.0..=1.0).contains(&b.remaining_fraction));
                }
            }
        }
    }
}
