mod cdp;
mod clock;
mod providers;
mod takeover;
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex, RwLock};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, SW_SHOWNORMAL};
use windows::core::HSTRING;
use crate::config::AppConfig;
use crate::dead_session::{self, Engine, Facts, Rules, RulesInfo};
use crate::logger;
pub use providers::{
    ProviderKind, Snapshot, BILIBILI_PORT, KUGOU_PORT, NETEASE_PORT,
};
pub const WM_APP_MEDIA_ENHANCE: u32 = 0x8000 + 104;
const POLL_INTERVAL: Duration = Duration::from_millis(500);
const DISABLED_POLL_INTERVAL: Duration = Duration::from_millis(1500);
const MIN_STARTUP_GRACE: Duration = Duration::from_secs(3);
const TAKEOVER_RETRY_BACKOFF: Duration = Duration::from_secs(4);
const TAKEOVER_OWNED_WINDOW: Duration = Duration::from_secs(300);
const TAKEOVER_PORT_GRACE: [Duration; 3] = [
    Duration::from_secs(20),
    Duration::from_secs(20),
    Duration::from_secs(30),
];
const TAKEOVER_MAX_ATTEMPTS: [u8; 3] = [3, 1, 2];
const TAKEOVER_CHECK_INTERVAL: Duration = Duration::from_secs(1);
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct EnhanceConfig {
    pub enabled: bool,
    pub netease: bool,
    pub kugou: bool,
    pub bilibili: bool,
    pub dead_session: bool,
}
impl EnhanceConfig {
    pub fn from_app(cfg: &AppConfig) -> Self {
        Self {
            enabled: cfg.media_enhance_enabled,
            netease: cfg.media_enhance_netease,
            kugou: cfg.media_enhance_kugou,
            bilibili: cfg.media_enhance_bilibili,
            dead_session: cfg.media_enhance_dead_session,
        }
    }
    pub fn provider_enabled(&self, kind: ProviderKind) -> bool {
        self.enabled
            && match kind {
                ProviderKind::Netease => self.netease,
                ProviderKind::Kugou => self.kugou,
                ProviderKind::Bilibili => self.bilibili,
            }
    }
    pub fn needs_fast_merge(&self) -> bool {
        self.enabled && (self.netease || self.kugou || self.bilibili || self.dead_session)
    }
}
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ProviderUi {
    pub kind: u8,
    pub port: u16,
    pub enabled: bool,
    pub connected: bool,
    pub playing: bool,
    pub taking_over: bool,
}
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct EnhanceUi {
    pub enabled: bool,
    pub providers: [ProviderUi; 3],
    pub dead_enabled: bool,
    pub dead_verdict: &'static str,
    pub rules_version: String,
    pub rules_source: &'static str,
    pub rule_count: usize,
    pub update_busy: bool,
    pub update_message: String,
    pub kugou_busy: bool,
    pub kugou_message: String,
}
impl EnhanceUi {
    pub fn provider(&self, kind: ProviderKind) -> &ProviderUi {
        &self.providers[kind.index()]
    }
}
#[derive(Clone)]
struct LiveEntry {
    snapshot: Snapshot,
    sampled_at: Instant,
}
#[derive(Clone, Default)]
struct SmtcBase {
    app_id: String,
    has_session: bool,
    playing: bool,
}
struct StateInner {
    config: EnhanceConfig,
    providers: [ProviderUi; 3],
    live: [Option<LiveEntry>; 3],
    rules_info: RulesInfo,
    dead_verdict: &'static str,
    update_busy: bool,
    update_message: String,
    kugou_busy: bool,
    kugou_message: String,
    smtc: SmtcBase,
}
pub struct EnhanceState(StateInner);
impl EnhanceState {
    fn new(config: EnhanceConfig, rules_info: RulesInfo) -> Self {
        Self(StateInner {
            config,
            providers: std::array::from_fn(|index| ProviderUi {
                kind: index as u8,
                port: ProviderKind::ALL[index].port(),
                enabled: false,
                connected: false,
                playing: false,
                taking_over: false,
            }),
            live: std::array::from_fn(|_| None),
            rules_info,
            dead_verdict: "",
            update_busy: false,
            update_message: String::new(),
            kugou_busy: false,
            kugou_message: String::new(),
            smtc: SmtcBase::default(),
        })
    }
    pub fn ui(&self) -> EnhanceUi {
        let inner = &self.0;
        let mut providers = inner.providers.clone();
        for (index, provider) in providers.iter_mut().enumerate() {
            provider.enabled = inner.config.provider_enabled(ProviderKind::ALL[index]);
        }
        EnhanceUi {
            enabled: inner.config.enabled,
            providers,
            dead_enabled: inner.config.enabled && inner.config.dead_session,
            dead_verdict: inner.dead_verdict,
            rules_version: inner.rules_info.version.clone(),
            rules_source: inner.rules_info.source.label_zh(),
            rule_count: inner.rules_info.app_count,
            update_busy: inner.update_busy,
            update_message: inner.update_message.clone(),
            kugou_busy: inner.kugou_busy,
            kugou_message: inner.kugou_message.clone(),
        }
    }
}
#[derive(Debug, Default)]
pub struct MergeState;
pub fn merge_into(
    base: &mut crate::smtc::MediaSnapshot,
    shared: &Arc<Mutex<EnhanceState>>,
    _merge: &mut MergeState,
) {
    let Ok(mut guard) = shared.lock() else {
        return;
    };
    let now = Instant::now();
    guard.0.smtc = SmtcBase {
        app_id: base.app_id.clone(),
        has_session: base.has_session,
        playing: base.is_playing,
    };
    base.enhance = guard.ui();
    let state = &mut guard.0;
    if !state.config.enabled {
        return;
    }
    let app = base.app_id.to_ascii_lowercase();
    let kind = ProviderKind::ALL
        .into_iter()
        .find(|kind| app.contains(kind.app_keyword()));
    if let Some(kind) = kind {
        if state.config.provider_enabled(kind) {
            if let Some(live) = state.live[kind.index()].clone() {
                let elapsed = now.saturating_duration_since(live.sampled_at).as_secs_f64();
                let mut position = live.snapshot.position
                    + if live.snapshot.playing {
                        elapsed
                    } else {
                        0.0
                    };
                if live.snapshot.duration > 0.0 {
                    position = position.clamp(0.0, live.snapshot.duration);
                    base.duration_secs = live.snapshot.duration;
                }
                base.position_secs = position;
                base.captured_at = now;
            }
        }
    }
    if state.config.dead_session && state.dead_verdict == "stale" && base.has_session {
        let app = base.app_id.to_ascii_lowercase();
        if app.contains("bilibili") {
            base.has_session = false;
            base.is_playing = false;
            base.title.clear();
            base.artist.clear();
            base.album.clear();
            base.source_app.clear();
            base.app_id.clear();
            base.position_secs = 0.0;
            base.duration_secs = 0.0;
            base.can_seek = false;
            base.art = None;
        }
    }
}
enum Command {
    Config(EnhanceConfig),
}
pub struct MediaEnhanceController {
    shared: Arc<Mutex<EnhanceState>>,
    rules: Arc<RwLock<Rules>>,
    rules_info: Arc<Mutex<RulesInfo>>,
    active: Arc<AtomicBool>,
    notify: Arc<AtomicIsize>,
    stop: Arc<AtomicBool>,
    cmd_tx: Sender<Command>,
    worker: Option<JoinHandle<()>>,
}
impl MediaEnhanceController {
    pub fn start(cfg: &AppConfig) -> Self {
        let rules = dead_session::load_initial();
        let rules_info = rules.info.clone();
        let shared = Arc::new(Mutex::new(EnhanceState::new(
            EnhanceConfig::from_app(cfg),
            rules_info.clone(),
        )));
        let rules = Arc::new(RwLock::new(rules));
        let rules_info = Arc::new(Mutex::new(rules_info));
        let active = Arc::new(AtomicBool::new(
            EnhanceConfig::from_app(cfg).needs_fast_merge(),
        ));
        let notify = Arc::new(AtomicIsize::new(0));
        let stop = Arc::new(AtomicBool::new(false));
        let (cmd_tx, cmd_rx) = mpsc::channel();
        let worker = {
            let shared = Arc::clone(&shared);
            let rules = Arc::clone(&rules);
            let stop = Arc::clone(&stop);
            let notify = Arc::clone(&notify);
            thread::Builder::new()
                .name("wacisland-media-enhance".into())
                .stack_size(256 * 1024)
                .spawn(move || worker_loop(shared, rules, cmd_rx, stop, notify))
                .ok()
        };
        let controller = Self {
            shared,
            rules,
            rules_info,
            active,
            notify,
            stop,
            cmd_tx,
            worker,
        };
        if cfg.media_enhance_enabled && cfg.media_enhance_dead_session {
            controller.request_rules_update(true);
        }
        controller
    }
    pub fn shared(&self) -> Arc<Mutex<EnhanceState>> {
        Arc::clone(&self.shared)
    }
    pub fn active_flag(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.active)
    }
    pub fn set_notify_hwnd(&self, hwnd: HWND) {
        self.notify.store(hwnd.0 as isize, Ordering::Relaxed);
    }
    pub fn set_config(&self, cfg: &AppConfig) {
        let config = EnhanceConfig::from_app(cfg);
        self.active.store(config.needs_fast_merge(), Ordering::Relaxed);
        let previous = self
            .shared
            .lock()
            .map(|mut guard| {
                let previous = guard.0.config;
                guard.0.config = config;
                previous
            })
            .unwrap_or_default();
        if config.enabled
            && config.dead_session
            && (!previous.enabled || !previous.dead_session)
        {
            self.request_rules_update(false);
        }
        let _ = self.cmd_tx.send(Command::Config(config));
    }
    pub fn request_kugou_repair(&self) {
        spawn_kugou_repair(Arc::clone(&self.shared), Arc::clone(&self.notify));
    }
    pub fn request_rules_update(&self, silent: bool) {
        let shared = Arc::clone(&self.shared);
        let rules = Arc::clone(&self.rules);
        let rules_info = Arc::clone(&self.rules_info);
        let notify = Arc::clone(&self.notify);
        let _ = thread::Builder::new()
            .name("wacisland-dsous-update".into())
            .stack_size(256 * 1024)
            .spawn(move || {
                {
                    let Ok(mut guard) = shared.lock() else { return };
                    if guard.0.update_busy {
                        return;
                    }
                    guard.0.update_busy = true;
                    guard.0.update_message = "正在更新数据源…".to_string();
                }
                post_notify(&notify);
                match dead_session::update_rules() {
                    Ok(next) => {
                        if let Ok(mut info) = rules_info.lock() {
                            *info = next.info.clone();
                        }
                        if let Ok(mut guard) = rules.write() {
                            *guard = next;
                        }
                        if let Ok(mut guard) = shared.lock() {
                            guard.0.update_busy = false;
                            guard.0.rules_info =
                                rules_info.lock().map(|info| info.clone()).unwrap_or_default();
                            guard.0.update_message = format!("已更新到 v{}", guard.0.rules_info.version);
                        }
                        logger::info("MEDIA", "Dead-session rules updated from the online source");
                    }
                    Err(error) => {
                        logger::warn("MEDIA", &format!("Dead-session rules update failed: {error}"));
                        if let Ok(mut guard) = shared.lock() {
                            guard.0.update_busy = false;
                            if !silent {
                                guard.0.update_message = format!("更新失败：{error}");
                            }
                        }
                    }
                }
                post_notify(&notify);
            });
    }
}
impl Drop for MediaEnhanceController {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        let _ = self.cmd_tx.send(Command::Config(
            self.shared.lock().map(|guard| guard.0.config).unwrap_or_default(),
        ));
        self.worker.take();
    }
}
fn post_notify(notify: &Arc<AtomicIsize>) {
    let raw = notify.load(Ordering::Relaxed);
    if raw != 0 {
        unsafe {
            let _ = PostMessageW(
                HWND(raw as *mut _),
                WM_APP_MEDIA_ENHANCE,
                windows::Win32::Foundation::WPARAM(0),
                windows::Win32::Foundation::LPARAM(0),
            );
        }
    }
}
fn worker_loop(
    shared: Arc<Mutex<EnhanceState>>,
    rules: Arc<RwLock<Rules>>,
    cmd_rx: Receiver<Command>,
    stop: Arc<AtomicBool>,
    notify: Arc<AtomicIsize>,
) {
    let mut runtimes: [providers::ProviderRuntime; 3] =
        std::array::from_fn(|index| providers::ProviderRuntime::new(ProviderKind::ALL[index]));
    let mut engine = Engine::new();
    let mut last_ui: Option<EnhanceUi> = None;
    let mut last_rules_version = String::new();
    let mut takeover_tracks: [TakeoverTrack; 3] = Default::default();
    let mut next_provider_poll: [Instant; 3] = [Instant::now(); 3];
    let mut next_takeover_check: [Instant; 3] = [Instant::now(); 3];
    while !stop.load(Ordering::Relaxed) {
        let config = shared
            .lock()
            .map(|guard| guard.0.config)
            .unwrap_or_default();
        let started = Instant::now();
        let rules_version = rules.read().map(|rules| rules.info.version.clone()).ok();
        if let Some(version) = rules_version {
            if last_rules_version != version {
                last_rules_version = version;
                engine.reset();
            }
        }
        let displayed_app = shared
            .lock()
            .map(|guard| guard.0.smtc.app_id.to_ascii_lowercase())
            .unwrap_or_default();
        for kind in ProviderKind::ALL {
            let enabled = config.provider_enabled(kind);
            let runtime = &mut runtimes[kind.index()];
            if !enabled {
                runtime.disconnect();
                if let Ok(mut guard) = shared.lock() {
                    guard.0.providers[kind.index()].enabled = false;
                    guard.0.providers[kind.index()].connected = false;
                    guard.0.providers[kind.index()].playing = false;
                    guard.0.live[kind.index()] = None;
                }
                continue;
            }
            let is_displayed = displayed_app.contains(kind.app_keyword())
                || shared
                    .lock()
                    .is_ok_and(|guard| guard.0.providers[kind.index()].playing);
            let interval = if is_displayed {
                POLL_INTERVAL
            } else {
                Duration::from_millis(1500)
            };
            if started < next_provider_poll[kind.index()] {
                continue;
            }
            next_provider_poll[kind.index()] = started + interval;
            let snapshot = runtime.poll(started);
            let playing = snapshot.as_ref().is_some_and(|snapshot| snapshot.playing && !snapshot.stale);
            if let Ok(mut guard) = shared.lock() {
                let state = &mut guard.0;
                state.providers[kind.index()].enabled = true;
                state.providers[kind.index()].connected = runtime.connected;
                state.providers[kind.index()].playing = playing;
                match snapshot.as_ref() {
                    Some(snapshot) => {
                        state.live[kind.index()] = Some(LiveEntry {
                            snapshot: snapshot.clone(),
                            sampled_at: started,
                        });
                    }
                    None => state.live[kind.index()] = None,
                }
            }
        }
        let verdict = {
            let Ok(guard) = shared.lock() else {
                continue;
            };
            let state = &guard.0;
            let base = &state.smtc;
            let is_bilibili = base.app_id.to_ascii_lowercase().contains("bilibili");
            if config.dead_session && is_bilibili && base.has_session {
                let bili_live = state.live[ProviderKind::Bilibili.index()]
                    .as_ref()
                    .map(|live| live.snapshot.clone());
                let process_names = ProviderKind::Bilibili.process_names();
                let client_keywords = ProviderKind::Bilibili.client_keywords();
                let facts = Facts {
                    app_id: base.app_id.clone(),
                    smtc_present: base.has_session,
                    smtc_playing: base.playing,
                    view_known: bili_live
                        .as_ref()
                        .is_some_and(|snapshot| snapshot.view_known)
                        && !dead_session::has_player_window(process_names, client_keywords),
                    view_visible: bili_live
                        .as_ref()
                        .is_some_and(|snapshot| snapshot.view_visible),
                    ext_active: bili_live.as_ref().is_some_and(|snapshot| !snapshot.stale),
                    ext_playing: bili_live
                        .as_ref()
                        .is_some_and(|snapshot| snapshot.playing && !snapshot.stale),
                    windows: dead_session::client_windows(process_names),
                };
                drop(guard);
                match rules.read() {
                    Ok(rules) => engine.evaluate(&rules, &facts),
                    Err(_) => None,
                }
                .map(|verdict| match verdict.as_str() {
                    "stale" => "stale",
                    "alive" => "alive",
                    "pending" => "pending",
                    _ => "",
                })
                .unwrap_or("")
            } else {
                ""
            }
        };
        if let Ok(mut guard) = shared.lock() {
            guard.0.dead_verdict = verdict;
        }
        let mut takeover_jobs: Vec<ProviderKind> = Vec::new();
        let mut kugou_job = false;
        if config.enabled {
            let any_disconnected = shared
                .lock()
                .map(|guard| {
                    ProviderKind::ALL.iter().any(|kind| {
                        config.provider_enabled(*kind)
                            && !guard.0.providers[kind.index()].connected
                    })
                })
                .unwrap_or(true);
            let running = if any_disconnected {
                takeover::running_instances()
            } else {
                [None, None, None]
            };
            if let Ok(mut guard) = shared.lock() {
                for kind in ProviderKind::ALL {
                    let index = kind.index();
                    if !config.provider_enabled(kind) || guard.0.providers[index].connected {
                        takeover_tracks[index] = TakeoverTrack::default();
                        continue;
                    }
                    if guard.0.providers[index].taking_over {
                        continue;
                    }
                    if started < next_takeover_check[index] {
                        continue;
                    }
                    next_takeover_check[index] = started + TAKEOVER_CHECK_INTERVAL;
                    let Some(running) = running[index] else {
                        takeover_tracks[index] = TakeoverTrack::default();
                        continue;
                    };
                    let now = Instant::now();
                    let track = &mut takeover_tracks[index];
                    if track.instance != Some(running.id) {
                        let owned = track
                            .owned_until
                            .is_some_and(|until| now < until);
                        if owned {
                            track.instance = Some(running.id);
                        } else {
                            *track = TakeoverTrack {
                                instance: Some(running.id),
                                ..TakeoverTrack::default()
                            };
                        }
                    }
                    if track.gave_up {
                        continue;
                    }
                    if running.age < MIN_STARTUP_GRACE {
                        continue;
                    }
                    if track.waiting_until.is_some_and(|until| now < until) {
                        continue;
                    }
                    if track.next_at.is_some_and(|next| now < next) {
                        continue;
                    }
                    let limit = TAKEOVER_MAX_ATTEMPTS[index];
                    if track.attempts >= limit {
                        track.gave_up = true;
                        logger::warn(
                            "MEDIA",
                            &format!(
                                "自动接管{}失败：已尝试 {} 次（与 NPS 插件同策略），请手动处理或重开客户端",
                                kind.label_zh(),
                                track.attempts
                            ),
                        );
                        continue;
                    }
                    track.attempts += 1;
                    track.next_at = Some(now + TAKEOVER_RETRY_BACKOFF);
                    track.waiting_until = Some(now + TAKEOVER_PORT_GRACE[index]);
                    track.owned_until = Some(now + TAKEOVER_OWNED_WINDOW);
                    logger::info(
                        "MEDIA",
                        &format!(
                            "自动接管{}：第 {}/{} 次尝试",
                            kind.label_zh(),
                            track.attempts,
                            limit
                        ),
                    );
                    if kind == ProviderKind::Kugou {
                        if !guard.0.kugou_busy {
                            kugou_job = true;
                        }
                    } else {
                        guard.0.providers[index].taking_over = true;
                        takeover_jobs.push(kind);
                    }
                }
            }
        }
        for kind in takeover_jobs {
            spawn_takeover(Arc::clone(&shared), Arc::clone(&notify), kind);
        }
        if kugou_job {
            spawn_kugou_repair(Arc::clone(&shared), Arc::clone(&notify));
        }
        let ui = shared.lock().map(|guard| guard.ui()).unwrap_or_default();
        if last_ui.as_ref() != Some(&ui) {
            last_ui = Some(ui);
            post_notify(&notify);
        }
        let wait = if config.enabled {
            POLL_INTERVAL
        } else {
            DISABLED_POLL_INTERVAL
        };
        match cmd_rx.recv_timeout(wait) {
            Ok(Command::Config(config)) => {
                if let Ok(mut guard) = shared.lock() {
                    guard.0.config = config;
                }
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }
    for runtime in &mut runtimes {
        runtime.disconnect();
    }
}
pub fn bilibili_exe_path() -> Option<std::path::PathBuf> {
    takeover::running_exe(ProviderKind::Bilibili)
}
#[derive(Debug, Clone, Default)]
struct TakeoverTrack {
    instance: Option<u64>,
    attempts: u8,
    next_at: Option<Instant>,
    waiting_until: Option<Instant>,
    owned_until: Option<Instant>,
    gave_up: bool,
}
fn spawn_takeover(shared: Arc<Mutex<EnhanceState>>, notify: Arc<AtomicIsize>, kind: ProviderKind) {
    let _ = thread::Builder::new()
        .name(format!("wacisland-takeover-{}", kind.index()))
        .stack_size(256 * 1024)
        .spawn(move || {
            match takeover::takeover(kind) {
                Ok(path) => logger::info(
                    "MEDIA",
                    &format!("已带调试端口重启{}（{}）", kind.label_zh(), path.display()),
                ),
                Err(error) => logger::warn(
                    "MEDIA",
                    &format!("自动接管{}失败：{}", kind.label_zh(), error),
                ),
            }
            if let Ok(mut guard) = shared.lock() {
                guard.0.providers[kind.index()].taking_over = false;
            }
            post_notify(&notify);
        });
}
fn set_kugou_stage(shared: &Arc<Mutex<EnhanceState>>, notify: &Arc<AtomicIsize>, message: &str) {
    if let Ok(mut guard) = shared.lock() {
        guard.0.kugou_message = message.to_string();
    }
    post_notify(notify);
}
fn spawn_kugou_repair(shared: Arc<Mutex<EnhanceState>>, notify: Arc<AtomicIsize>) {
    {
        let Ok(mut guard) = shared.lock() else { return };
        if guard.0.kugou_busy {
            return;
        }
        guard.0.kugou_busy = true;
        guard.0.kugou_message = "正在检查酷狗安装…".to_string();
    }
    post_notify(&notify);
    let _ = thread::Builder::new()
        .name("wacisland-kugou-repair".into())
        .stack_size(256 * 1024)
        .spawn(move || {
            let result: Result<String, String> = (|| {
                let install = crate::kugou_repair::find_install()?;
                let inspection = crate::kugou_repair::inspect(&install);
                match inspection.state {
                    crate::kugou_repair::PatchState::Patched => {
                        if takeover::is_running(ProviderKind::Kugou) {
                            takeover::restart(ProviderKind::Kugou)?;
                            Ok("调试端口已是补丁态，已重启酷狗音乐".to_string())
                        } else {
                            Ok("调试端口已是补丁态，启动酷狗音乐后即可连接".to_string())
                        }
                    }
                    crate::kugou_repair::PatchState::Original => {
                        set_kugou_stage(&shared, &notify, "正在关闭酷狗音乐…");
                        let stopped = crate::kugou_repair::stop_processes(
                            &install,
                            Duration::from_secs(8),
                        );
                        if let Err(error) = stopped {
                            logger::warn("MEDIA", &format!("停止酷狗失败：{error}"));
                        }
                        set_kugou_stage(
                            &shared,
                            &notify,
                            "正在请求管理员权限，请在 UAC 弹窗中允许…",
                        );
                        let message = run_elevated_kugou_patch()?;
                        let _ = crate::kugou_repair::start_process(&install);
                        Ok(message)
                    }
                    crate::kugou_repair::PatchState::Unreadable
                    | crate::kugou_repair::PatchState::UnknownVersion => {
                        if inspection.detail.is_empty() {
                            Err("酷狗版本无法识别，已拒绝盲打补丁".to_string())
                        } else {
                            Err(inspection.detail)
                        }
                    }
                }
            })();
            if let Ok(mut guard) = shared.lock() {
                guard.0.kugou_busy = false;
                guard.0.kugou_message = match result {
                    Ok(message) => {
                        logger::info("MEDIA", &format!("酷狗调试端口修复完成：{message}"));
                        message
                    }
                    Err(error) => {
                        logger::warn("MEDIA", &format!("酷狗调试端口修复失败：{error}"));
                        error
                    }
                };
            }
            post_notify(&notify);
        });
}
fn run_elevated_kugou_patch() -> Result<String, String> {
    let exe = std::env::current_exe().map_err(|err| format!("无法定位程序路径：{err}"))?;
    let result_path = std::env::temp_dir().join(format!(
        "wacisland-kugou-repair-{}.json",
        std::process::id()
    ));
    let _ = std::fs::remove_file(&result_path);
    let parameters = format!("--kugou-repair-helper \"{}\"", result_path.display());
    let verb = HSTRING::from("runas");
    let file = HSTRING::from(exe.as_os_str());
    let params = HSTRING::from(parameters);
    let outcome = unsafe { ShellExecuteW(None, &verb, &file, &params, None, SW_SHOWNORMAL) };
    if (outcome.0 as isize) <= 32 {
        return Err("已取消管理员授权，酷狗调试端口未修复".to_string());
    }
    let deadline = Instant::now() + Duration::from_secs(180);
    loop {
        if let Ok(text) = std::fs::read_to_string(&result_path) {
            let _ = std::fs::remove_file(&result_path);
            let Ok(value) = serde_json::from_str::<serde_json::Value>(&text) else {
                return Err("提权修复返回了无效结果".to_string());
            };
            let ok = value.get("ok").and_then(serde_json::Value::as_bool).unwrap_or(false);
            let message = value
                .get("message")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("")
                .to_string();
            return if ok {
                Ok(if message.is_empty() {
                    "酷狗调试端口已修复".to_string()
                } else {
                    message
                })
            } else {
                Err(if message.is_empty() {
                    "提权修复失败".to_string()
                } else {
                    message
                })
            };
        }
        if Instant::now() >= deadline {
            return Err("提权修复超时，请重试".to_string());
        }
        thread::sleep(Duration::from_millis(250));
    }
}
