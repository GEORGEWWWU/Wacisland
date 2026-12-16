use serde::{Deserialize, Serialize};
use std::time::{Duration, Instant};
use windows::Win32::Foundation::SYSTEMTIME;
use windows::Win32::System::SystemInformation::{GetLocalTime, GetSystemTime};
use windows::Win32::System::Time::{GetTimeZoneInformation, TIME_ZONE_INFORMATION};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum ClockWidgetStyle {
    #[default]
    Smart,
    Compact,
    WorldDual,
}

impl ClockWidgetStyle {
    pub const ALL: [Self; 3] = [Self::Smart, Self::Compact, Self::WorldDual];

    pub fn label_zh(self) -> &'static str {
        match self {
            Self::Smart => "智能动态",
            Self::Compact => "极简时间",
            Self::WorldDual => "双时区",
        }
    }

    pub fn from_index(idx: usize) -> Self {
        Self::ALL.get(idx).copied().unwrap_or(Self::Smart)
    }

    pub fn to_index(self) -> usize {
        match self {
            Self::Smart => 0,
            Self::Compact => 1,
            Self::WorldDual => 2,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ClockTab {
    #[default]
    WorldClock,
    Alarm,
    Stopwatch,
    Timer,
}

impl ClockTab {
    pub const ALL: [Self; 4] = [Self::WorldClock, Self::Alarm, Self::Stopwatch, Self::Timer];

    pub fn label_zh(self) -> &'static str {
        match self {
            Self::WorldClock => "世界时钟",
            Self::Alarm => "闹钟",
            Self::Stopwatch => "秒表",
            Self::Timer => "计时器",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TimerMode {
    #[default]
    Countdown,
    Pomodoro,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PomodoroPhase {
    #[default]
    Focus,
    ShortBreak,
    LongBreak,
}

impl PomodoroPhase {
    pub fn label_zh(self) -> &'static str {
        match self {
            Self::Focus => "专注",
            Self::ShortBreak => "短休",
            Self::LongBreak => "长休",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DstRule {
    None,
    Us,
    Eu,
    Au,
    Nz,
}

#[derive(Debug, Clone, Copy)]
pub struct WorldCityDef {
    pub id: &'static str,
    pub name_zh: &'static str,
    pub std_offset_min: i32,
    pub dst: DstRule,
}

pub const WORLD_CITY_CATALOG: &[WorldCityDef] = &[
    WorldCityDef { id: "beijing", name_zh: "北京", std_offset_min: 480, dst: DstRule::None },
    WorldCityDef { id: "tokyo", name_zh: "东京", std_offset_min: 540, dst: DstRule::None },
    WorldCityDef { id: "seoul", name_zh: "首尔", std_offset_min: 540, dst: DstRule::None },
    WorldCityDef { id: "singapore", name_zh: "新加坡", std_offset_min: 480, dst: DstRule::None },
    WorldCityDef { id: "bangkok", name_zh: "曼谷", std_offset_min: 420, dst: DstRule::None },
    WorldCityDef { id: "dubai", name_zh: "迪拜", std_offset_min: 240, dst: DstRule::None },
    WorldCityDef { id: "mumbai", name_zh: "孟买", std_offset_min: 330, dst: DstRule::None },
    WorldCityDef { id: "sydney", name_zh: "悉尼", std_offset_min: 600, dst: DstRule::Au },
    WorldCityDef { id: "auckland", name_zh: "奥克兰", std_offset_min: 720, dst: DstRule::Nz },
    WorldCityDef { id: "london", name_zh: "伦敦", std_offset_min: 0, dst: DstRule::Eu },
    WorldCityDef { id: "paris", name_zh: "巴黎", std_offset_min: 60, dst: DstRule::Eu },
    WorldCityDef { id: "berlin", name_zh: "柏林", std_offset_min: 60, dst: DstRule::Eu },
    WorldCityDef { id: "zurich", name_zh: "苏黎世", std_offset_min: 60, dst: DstRule::Eu },
    WorldCityDef { id: "moscow", name_zh: "莫斯科", std_offset_min: 180, dst: DstRule::None },
    WorldCityDef { id: "new_york", name_zh: "纽约", std_offset_min: -300, dst: DstRule::Us },
    WorldCityDef { id: "los_angeles", name_zh: "洛杉矶", std_offset_min: -480, dst: DstRule::Us },
    WorldCityDef { id: "chicago", name_zh: "芝加哥", std_offset_min: -360, dst: DstRule::Us },
    WorldCityDef { id: "toronto", name_zh: "多伦多", std_offset_min: -300, dst: DstRule::Us },
    WorldCityDef { id: "vancouver", name_zh: "温哥华", std_offset_min: -480, dst: DstRule::Us },
    WorldCityDef { id: "sao_paulo", name_zh: "圣保罗", std_offset_min: -180, dst: DstRule::None },
    WorldCityDef { id: "cairo", name_zh: "开罗", std_offset_min: 120, dst: DstRule::None },
    WorldCityDef { id: "honolulu", name_zh: "檀香山", std_offset_min: -600, dst: DstRule::None },
];

pub fn find_world_city(id: &str) -> Option<&'static WorldCityDef> {
    WORLD_CITY_CATALOG.iter().find(|c| c.id == id)
}

pub fn local_city_name_from_offset(offset_min: i32) -> &'static str {
    match offset_min {
        480 => "北京",
        540 => "东京",
        420 => "曼谷",
        330 => "孟买",
        240 => "迪拜",
        180 => "莫斯科",
        120 => "开罗",
        60 => "巴黎",
        0 => "伦敦",
        -180 => "圣保罗",
        -240 | -300 => "纽约",
        -360 => "芝加哥",
        -420 | -480 => "洛杉矶",
        -600 => "檀香山",
        600 | 660 => "悉尼",
        720 | 780 => "奥克兰",
        _ => "本地",
    }
}

pub fn default_world_cities() -> Vec<String> {
    vec![
        "tokyo".to_string(),
        "london".to_string(),
        "new_york".to_string(),
    ]
}

pub const ALARM_LABEL_PRESETS: &[&str] = &["闹钟", "起床", "会议", "喝水", "下班", "休息"];

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AlarmItem {
    pub id: u64,
    pub hour: u8,
    pub minute: u8,
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// Bitmask: bit0=Mon, bit1=Tue, ..., bit6=Sun; 0 = 仅一次
    #[serde(default)]
    pub repeat_mask: u8,
    #[serde(default)]
    pub label: String,
}

fn default_true() -> bool {
    true
}

impl AlarmItem {
    pub fn time_text(&self) -> String {
        format!("{:02}:{:02}", self.hour.min(23), self.minute.min(59))
    }

    pub fn repeat_summary(&self) -> String {
        let mask = self.repeat_mask & 0x7F;
        if crate::i18n::is_english() {
            return match mask {
                0 => "Once".to_string(),
                0x7F => "Daily".to_string(),
                0x1F => "Weekdays".to_string(),
                0x60 => "Weekends".to_string(),
                _ => {
                    const NAMES: [&str; 7] = ["Mo", "Tu", "We", "Th", "Fr", "Sa", "Su"];
                    NAMES
                        .iter()
                        .enumerate()
                        .filter(|(i, _)| (mask & (1 << i)) != 0)
                        .map(|(_, &n)| n)
                        .collect::<Vec<_>>()
                        .join(" ")
                }
            };
        }
        match mask {
            0 => "仅一次".to_string(),
            0x7F => "每天".to_string(),
            0x1F => "工作日".to_string(),
            0x60 => "周末".to_string(),
            _ => {
                const NAMES: [&str; 7] = ["一", "二", "三", "四", "五", "六", "日"];
                let mut out = String::from("周");
                for (i, n) in NAMES.iter().enumerate() {
                    if (mask & (1 << i)) != 0 {
                        out.push_str(n);
                    }
                }
                out
            }
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct WorldClockEntry {
    pub id: &'static str,
    pub name_zh: &'static str,
    pub hour: u8,
    pub minute: u8,
    pub is_daytime: bool,
    pub relative_text: String,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct StopwatchLap {
    pub index: u32,
    pub split_ms: u64,
    pub total_ms: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RingingKind {
    Alarm,
    Timer,
    PomodoroFocusDone,
    PomodoroBreakDone,
}

#[derive(Debug, Clone)]
pub struct ClockRingingAlert {
    pub kind: RingingKind,
    pub alarm_id: Option<u64>,
    pub title: String,
    pub detail: String,
    pub started_at: Instant,
    pub last_chime_at: Instant,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ClockCompactAccent {
    #[default]
    Neutral,
    Focus,
    Break,
    Countdown,
    Stopwatch,
    Ringing,
}

#[derive(Debug, Clone, Default)]
pub struct ClockSnapshot {
    pub local_hour: u8,
    pub local_minute: u8,
    pub local_second: u8,
    pub world_clocks: Vec<WorldClockEntry>,
    pub next_alarm_hint: String,
    pub stopwatch_running: bool,
    pub stopwatch_elapsed_ms: u64,
    pub stopwatch_laps: Vec<StopwatchLap>,
    pub stopwatch_fastest_idx: Option<u32>,
    pub stopwatch_slowest_idx: Option<u32>,
    pub timer_mode: TimerMode,
    pub timer_running: bool,
    pub timer_remaining_ms: u64,
    pub timer_total_ms: u64,
    pub pomo_phase: PomodoroPhase,
    pub pomo_cycle_pos: u8,
    pub pomo_completed_today: u32,
    pub ringing_title: Option<String>,
    pub ringing_detail: Option<String>,
    pub ringing_can_snooze: bool,
    pub ringing_pulse: f32,
    pub compact_text: String,
    pub compact_secondary: String,
    pub compact_dual_sw: String,
    pub compact_progress: Option<f32>,
    pub compact_accent: ClockCompactAccent,
}

#[derive(Debug, Clone)]
struct SnoozedAlarm {
    alarm_id: u64,
    label: String,
    fire_at: Instant,
}

pub struct ClockService {
    // Stopwatch
    sw_accum_ms: u64,
    sw_started_at: Option<Instant>,
    sw_laps: Vec<StopwatchLap>,
    // Timer & Pomodoro
    timer_mode: TimerMode,
    countdown_total_ms: u64,
    countdown_rem_ms: u64,
    pomo_phase: PomodoroPhase,
    pomo_total_ms: u64,
    pomo_rem_ms: u64,
    pomo_cycle_pos: u8,
    pomo_completed_today: u32,
    pomo_day_key: u32,
    timer_started_at: Option<Instant>,
    // Alarm firing & snooze
    last_alarm_fired: Vec<(u64, u32, u16)>,
    snoozed: Vec<SnoozedAlarm>,
    ringing: Option<ClockRingingAlert>,
    // Pending side-effects for IslandWindow/main
    pending_chime: bool,
    pending_toast: Option<(String, String)>,
    pending_disable_alarm_ids: Vec<u64>,
    // Sync throttle
    last_sec_stamp: u32,
    last_cfg_hash: u64,
    snapshot: ClockSnapshot,
}

impl Default for ClockService {
    fn default() -> Self {
        Self::new()
    }
}

impl ClockService {
    pub fn new() -> Self {
        let mut svc = Self {
            sw_accum_ms: 0,
            sw_started_at: None,
            sw_laps: Vec::new(),
            timer_mode: TimerMode::Countdown,
            countdown_total_ms: 5 * 60 * 1000,
            countdown_rem_ms: 5 * 60 * 1000,
            pomo_phase: PomodoroPhase::Focus,
            pomo_total_ms: 25 * 60 * 1000,
            pomo_rem_ms: 25 * 60 * 1000,
            pomo_cycle_pos: 0,
            pomo_completed_today: 0,
            pomo_day_key: 0,
            timer_started_at: None,
            last_alarm_fired: Vec::new(),
            snoozed: Vec::new(),
            ringing: None,
            pending_chime: false,
            pending_toast: None,
            pending_disable_alarm_ids: Vec::new(),
            last_sec_stamp: u32::MAX,
            last_cfg_hash: 0,
            snapshot: ClockSnapshot::default(),
        };
        svc.rebuild_snapshot_now(&default_world_cities(), "", &[], ClockWidgetStyle::Smart, 25, 5, 15);
        svc
    }

    pub fn snapshot(&self) -> &ClockSnapshot {
        &self.snapshot
    }

    pub fn is_realtime_active(&self, expanded_on_clock: bool, active_tab: ClockTab) -> bool {
        if self.ringing.is_some() {
            return true;
        }
        if self.sw_started_at.is_some() {
            return expanded_on_clock && active_tab == ClockTab::Stopwatch || !expanded_on_clock;
        }
        if self.timer_started_at.is_some() && expanded_on_clock && active_tab == ClockTab::Timer {
            return true;
        }
        false
    }

    pub fn take_pending_chime(&mut self) -> bool {
        std::mem::take(&mut self.pending_chime)
    }

    pub fn take_pending_toast(&mut self) -> Option<(String, String)> {
        self.pending_toast.take()
    }

    pub fn take_pending_disable_alarm_ids(&mut self) -> Vec<u64> {
        std::mem::take(&mut self.pending_disable_alarm_ids)
    }

    // --- Stopwatch controls ---

    pub fn stopwatch_toggle(&mut self) {
        let now = Instant::now();
        if let Some(started) = self.sw_started_at.take() {
            self.sw_accum_ms = self.sw_accum_ms.saturating_add(now.saturating_duration_since(started).as_millis() as u64);
        } else {
            self.sw_started_at = Some(now);
        }
        self.last_sec_stamp = u32::MAX;
    }

    pub fn stopwatch_lap_or_reset(&mut self) {
        if let Some(started) = self.sw_started_at {
            let total = self.sw_accum_ms.saturating_add(Instant::now().saturating_duration_since(started).as_millis() as u64);
            let prev_total = self.sw_laps.first().map_or(0, |l| l.total_ms);
            let split = total.saturating_sub(prev_total);
            let next_idx = self.sw_laps.len() as u32 + 1;
            self.sw_laps.insert(0, StopwatchLap { index: next_idx, split_ms: split, total_ms: total });
            if self.sw_laps.len() > 99 {
                self.sw_laps.truncate(99);
            }
        } else {
            self.sw_accum_ms = 0;
            self.sw_laps.clear();
        }
        self.last_sec_stamp = u32::MAX;
    }

    pub fn stopwatch_elapsed_ms_now(&self, now: Instant) -> u64 {
        match self.sw_started_at {
            Some(started) => self.sw_accum_ms.saturating_add(now.saturating_duration_since(started).as_millis() as u64),
            None => self.sw_accum_ms,
        }
    }

    // --- Timer & Pomodoro controls ---

    pub fn set_timer_mode(&mut self, mode: TimerMode, focus_min: u32, short_min: u32, long_min: u32) {
        if self.timer_mode == mode {
            return;
        }
        self.pause_timer_internal();
        self.timer_mode = mode;
        if mode == TimerMode::Pomodoro {
            let dur = self.pomo_phase_duration_ms(self.pomo_phase, focus_min, short_min, long_min);
            if self.pomo_total_ms != dur && self.pomo_rem_ms == self.pomo_total_ms {
                self.pomo_total_ms = dur;
                self.pomo_rem_ms = dur;
            }
        }
        self.last_sec_stamp = u32::MAX;
    }

    pub fn set_countdown_seconds(&mut self, secs: u64) {
        let clamped = secs.clamp(10, 23 * 3600 + 59 * 60 + 59);
        self.timer_started_at = None;
        self.timer_mode = TimerMode::Countdown;
        self.countdown_total_ms = clamped * 1000;
        self.countdown_rem_ms = clamped * 1000;
        self.last_sec_stamp = u32::MAX;
    }

    pub fn adjust_countdown_seconds(&mut self, delta_secs: i64) {
        self.timer_mode = TimerMode::Countdown;
        if self.timer_started_at.is_some() {
            let cur = self.current_timer_remaining_ms(Instant::now()) as i64;
            let next = (cur + delta_secs * 1000).clamp(1000, (23 * 3600 + 59 * 60 + 59) * 1000) as u64;
            self.countdown_rem_ms = next;
            if next > self.countdown_total_ms {
                self.countdown_total_ms = next;
            }
            self.timer_started_at = Some(Instant::now());
        } else {
            let cur_s = (self.countdown_rem_ms / 1000) as i64;
            let next_s = (cur_s + delta_secs).clamp(10, 23 * 3600 + 59 * 60 + 59) as u64;
            self.countdown_total_ms = next_s * 1000;
            self.countdown_rem_ms = next_s * 1000;
        }
        self.last_sec_stamp = u32::MAX;
    }

    pub fn timer_toggle(&mut self, focus_min: u32, short_min: u32, long_min: u32) {
        let now = Instant::now();
        if self.timer_started_at.is_some() {
            self.pause_timer_internal();
        } else {
            match self.timer_mode {
                TimerMode::Countdown => {
                    if self.countdown_rem_ms == 0 {
                        self.countdown_rem_ms = self.countdown_total_ms.max(60_000);
                    }
                }
                TimerMode::Pomodoro => {
                    let dur = self.pomo_phase_duration_ms(self.pomo_phase, focus_min, short_min, long_min);
                    if self.pomo_rem_ms == 0 {
                        self.pomo_total_ms = dur;
                        self.pomo_rem_ms = dur;
                    }
                }
            }
            self.timer_started_at = Some(now);
        }
        self.last_sec_stamp = u32::MAX;
    }

    pub fn timer_reset(&mut self, focus_min: u32, short_min: u32, long_min: u32) {
        self.timer_started_at = None;
        match self.timer_mode {
            TimerMode::Countdown => {
                self.countdown_rem_ms = self.countdown_total_ms;
            }
            TimerMode::Pomodoro => {
                let dur = self.pomo_phase_duration_ms(self.pomo_phase, focus_min, short_min, long_min);
                self.pomo_total_ms = dur;
                self.pomo_rem_ms = dur;
            }
        }
        self.last_sec_stamp = u32::MAX;
    }

    pub fn set_pomo_phase(&mut self, phase: PomodoroPhase, focus_min: u32, short_min: u32, long_min: u32) {
        self.timer_mode = TimerMode::Pomodoro;
        self.timer_started_at = None;
        self.pomo_phase = phase;
        let dur = self.pomo_phase_duration_ms(phase, focus_min, short_min, long_min);
        self.pomo_total_ms = dur;
        self.pomo_rem_ms = dur;
        self.last_sec_stamp = u32::MAX;
    }

    pub fn skip_pomo_phase(&mut self, focus_min: u32, short_min: u32, long_min: u32) {
        self.timer_mode = TimerMode::Pomodoro;
        self.timer_started_at = None;
        let next = match self.pomo_phase {
            PomodoroPhase::Focus => {
                self.pomo_cycle_pos = (self.pomo_cycle_pos + 1) % 4;
                if self.pomo_cycle_pos == 0 {
                    PomodoroPhase::LongBreak
                } else {
                    PomodoroPhase::ShortBreak
                }
            }
            PomodoroPhase::ShortBreak | PomodoroPhase::LongBreak => PomodoroPhase::Focus,
        };
        self.pomo_phase = next;
        let dur = self.pomo_phase_duration_ms(next, focus_min, short_min, long_min);
        self.pomo_total_ms = dur;
        self.pomo_rem_ms = dur;
        self.last_sec_stamp = u32::MAX;
    }

    pub fn stop_ringing(&mut self) {
        if let Some(alert) = self.ringing.take() {
            if alert.kind == RingingKind::Timer && self.countdown_rem_ms == 0 {
                self.countdown_rem_ms = self.countdown_total_ms;
            }
        }
        self.last_sec_stamp = u32::MAX;
    }

    pub fn snooze_ringing(&mut self) {
        if let Some(alert) = self.ringing.take() {
            if let Some(aid) = alert.alarm_id {
                self.snoozed.push(SnoozedAlarm {
                    alarm_id: aid,
                    label: alert.title,
                    fire_at: Instant::now() + Duration::from_secs(5 * 60),
                });
            }
        }
        self.last_sec_stamp = u32::MAX;
    }

    fn pause_timer_internal(&mut self) {
        if let Some(started) = self.timer_started_at.take() {
            let elapsed = Instant::now().saturating_duration_since(started).as_millis() as u64;
            match self.timer_mode {
                TimerMode::Countdown => {
                    self.countdown_rem_ms = self.countdown_rem_ms.saturating_sub(elapsed);
                }
                TimerMode::Pomodoro => {
                    self.pomo_rem_ms = self.pomo_rem_ms.saturating_sub(elapsed);
                }
            }
        }
    }

    fn pomo_phase_duration_ms(&self, phase: PomodoroPhase, focus_min: u32, short_min: u32, long_min: u32) -> u64 {
        let mins = match phase {
            PomodoroPhase::Focus => focus_min.clamp(1, 180),
            PomodoroPhase::ShortBreak => short_min.clamp(1, 60),
            PomodoroPhase::LongBreak => long_min.clamp(1, 90),
        };
        u64::from(mins) * 60 * 1000
    }

    fn current_timer_remaining_ms(&self, now: Instant) -> u64 {
        let base = match self.timer_mode {
            TimerMode::Countdown => self.countdown_rem_ms,
            TimerMode::Pomodoro => self.pomo_rem_ms,
        };
        match self.timer_started_at {
            Some(started) => base.saturating_sub(now.saturating_duration_since(started).as_millis() as u64),
            None => base,
        }
    }

    /// Polls clock state, alarms, timer/pomodoro completion, and stopwatch.
    /// Returns `true` when `snapshot` changed and the UI should repaint.
    #[allow(clippy::too_many_arguments)]
    pub fn poll(
        &mut self,
        world_cities: &[String],
        default_city_id: &str,
        alarms: &[AlarmItem],
        style: ClockWidgetStyle,
        pomo_focus_min: u32,
        pomo_short_min: u32,
        pomo_long_min: u32,
        pomo_auto_next: bool,
        alarm_sound: bool,
        expanded_on_clock: bool,
        active_tab: ClockTab,
    ) -> bool {
        let now = Instant::now();
        let (utc_st, local_st) = read_system_and_local_time();
        let day_key = u32::from(local_st.wYear) * 10000 + u32::from(local_st.wMonth) * 100 + u32::from(local_st.wDay);
        if self.pomo_day_key != day_key {
            self.pomo_day_key = day_key;
            self.pomo_completed_today = 0;
        }

        // Sync idle Pomodoro duration if user edited settings
        if self.timer_started_at.is_none() {
            let expected = self.pomo_phase_duration_ms(self.pomo_phase, pomo_focus_min, pomo_short_min, pomo_long_min);
            if self.pomo_total_ms != expected && self.pomo_rem_ms == self.pomo_total_ms {
                self.pomo_total_ms = expected;
                self.pomo_rem_ms = expected;
            }
        }

        let mut changed = false;

        // 1. Check timer / pomodoro completion
        if self.timer_started_at.is_some() && self.current_timer_remaining_ms(now) == 0 {
            self.timer_started_at = None;
            changed = true;
            match self.timer_mode {
                TimerMode::Countdown => {
                    self.countdown_rem_ms = 0;
                    self.trigger_ringing(
                        RingingKind::Timer,
                        None,
                        "计时结束".to_string(),
                        if crate::i18n::is_english() {
                            format!("{} timer done", format_duration_brief(self.countdown_total_ms))
                        } else {
                            format!("{} 倒计时已完成", format_duration_brief(self.countdown_total_ms))
                        },
                        alarm_sound,
                    );
                }
                TimerMode::Pomodoro => {
                    self.pomo_rem_ms = 0;
                    match self.pomo_phase {
                        PomodoroPhase::Focus => {
                            self.pomo_completed_today = self.pomo_completed_today.saturating_add(1);
                            self.pomo_cycle_pos = (self.pomo_cycle_pos + 1) % 4;
                            let next_phase = if self.pomo_cycle_pos == 0 {
                                PomodoroPhase::LongBreak
                            } else {
                                PomodoroPhase::ShortBreak
                            };
                            self.pomo_phase = next_phase;
                            let dur = self.pomo_phase_duration_ms(next_phase, pomo_focus_min, pomo_short_min, pomo_long_min);
                            self.pomo_total_ms = dur;
                            self.pomo_rem_ms = dur;
                            if pomo_auto_next {
                                self.timer_started_at = Some(now);
                            }
                            self.trigger_ringing(
                                RingingKind::PomodoroFocusDone,
                                None,
                                "专注完成".to_string(),
                                if crate::i18n::is_english() {
                                    format!("Focus #{} done · {}", self.pomo_completed_today, crate::i18n::tr(next_phase.label_zh()))
                                } else {
                                    format!("今日第 {} 个番茄，进入{}", self.pomo_completed_today, next_phase.label_zh())
                                },
                                alarm_sound,
                            );
                        }
                        PomodoroPhase::ShortBreak | PomodoroPhase::LongBreak => {
                            self.pomo_phase = PomodoroPhase::Focus;
                            let dur = self.pomo_phase_duration_ms(PomodoroPhase::Focus, pomo_focus_min, pomo_short_min, pomo_long_min);
                            self.pomo_total_ms = dur;
                            self.pomo_rem_ms = dur;
                            if pomo_auto_next {
                                self.timer_started_at = Some(now);
                            }
                            self.trigger_ringing(
                                RingingKind::PomodoroBreakDone,
                                None,
                                "休息结束".to_string(),
                                "准备开始下一轮专注".to_string(),
                                alarm_sound,
                            );
                        }
                    }
                }
            }
        }

        // 2. Check snoozed alarms
        let mut due_snooze: Option<SnoozedAlarm> = None;
        if let Some(pos) = self.snoozed.iter().position(|s| now >= s.fire_at) {
            due_snooze = Some(self.snoozed.remove(pos));
        }
        if let Some(sn) = due_snooze {
            changed = true;
            self.trigger_ringing(
                RingingKind::Alarm,
                Some(sn.alarm_id),
                sn.label,
                if crate::i18n::is_english() {
                    format!("{:02}:{:02} Snoozed", local_st.wHour, local_st.wMinute)
                } else {
                    format!("{:02}:{:02} 稍后提醒", local_st.wHour, local_st.wMinute)
                },
                alarm_sound,
            );
        }

        // 3. Check scheduled alarms
        let hm = local_st.wHour * 60 + local_st.wMinute;
        let wd_bit = weekday_bit_from_systemtime(local_st.wDayOfWeek);
        for alarm in alarms {
            if !alarm.enabled {
                continue;
            }
            if alarm.hour as u16 != local_st.wHour || alarm.minute as u16 != local_st.wMinute {
                continue;
            }
            let mask = alarm.repeat_mask & 0x7F;
            if mask != 0 && (mask & wd_bit) == 0 {
                continue;
            }
            let key = (alarm.id, day_key, hm);
            if self.last_alarm_fired.contains(&key) {
                continue;
            }
            self.last_alarm_fired.push(key);
            if self.last_alarm_fired.len() > 32 {
                self.last_alarm_fired.drain(..16);
            }
            if mask == 0 {
                self.pending_disable_alarm_ids.push(alarm.id);
            }
            let title = if alarm.label.trim().is_empty() {
                "闹钟".to_string()
            } else {
                alarm.label.clone()
            };
            changed = true;
            self.trigger_ringing(
                RingingKind::Alarm,
                Some(alarm.id),
                title,
                if crate::i18n::is_english() {
                    format!("{} Ringing", alarm.time_text())
                } else {
                    format!("{} 响铃中", alarm.time_text())
                },
                alarm_sound,
            );
            break;
        }

        // 4. Periodic chime & auto-silence after 60s while ringing
        if let Some(alert) = &mut self.ringing {
            if now.saturating_duration_since(alert.started_at) >= Duration::from_secs(60) {
                self.ringing = None;
                changed = true;
            } else if alarm_sound && now.saturating_duration_since(alert.last_chime_at) >= Duration::from_millis(3200) {
                alert.last_chime_at = now;
                self.pending_chime = true;
            }
        }

        // 5. Decide if snapshot needs rebuild
        let sec_stamp = u32::from(local_st.wHour) * 3600 + u32::from(local_st.wMinute) * 60 + u32::from(local_st.wSecond);
        let cfg_hash = hash_clock_cfg(world_cities, default_city_id, alarms, style, pomo_focus_min, pomo_short_min, pomo_long_min);
        let realtime = self.is_realtime_active(expanded_on_clock, active_tab);
        if !changed && !realtime && sec_stamp == self.last_sec_stamp && cfg_hash == self.last_cfg_hash {
            return false;
        }

        self.last_sec_stamp = sec_stamp;
        self.last_cfg_hash = cfg_hash;
        self.rebuild_snapshot(utc_st, local_st, now, world_cities, default_city_id, alarms, style);
        true
    }

    fn trigger_ringing(
        &mut self,
        kind: RingingKind,
        alarm_id: Option<u64>,
        title: String,
        detail: String,
        alarm_sound: bool,
    ) {
        let now = Instant::now();
        if alarm_sound {
            self.pending_chime = true;
        }
        self.pending_toast = Some((title.clone(), detail.clone()));
        self.ringing = Some(ClockRingingAlert {
            kind,
            alarm_id,
            title,
            detail,
            started_at: now,
            last_chime_at: now,
        });
    }

    fn rebuild_snapshot_now(
        &mut self,
        world_cities: &[String],
        default_city_id: &str,
        alarms: &[AlarmItem],
        style: ClockWidgetStyle,
        _focus_min: u32,
        _short_min: u32,
        _long_min: u32,
    ) {
        let (utc_st, local_st) = read_system_and_local_time();
        self.rebuild_snapshot(utc_st, local_st, Instant::now(), world_cities, default_city_id, alarms, style);
    }

    #[allow(clippy::too_many_arguments)]
    fn rebuild_snapshot(
        &mut self,
        utc_st: SYSTEMTIME,
        local_st: SYSTEMTIME,
        now: Instant,
        world_cities: &[String],
        default_city_id: &str,
        alarms: &[AlarmItem],
        style: ClockWidgetStyle,
    ) {
        let local_offset_min = local_utc_offset_minutes();
        let mut world_entries = Vec::with_capacity(world_cities.len());
        for cid in world_cities {
            if let Some(def) = find_world_city(cid) {
                world_entries.push(compute_world_clock(def, utc_st, local_st, local_offset_min));
            }
        }

        let sw_elapsed = self.stopwatch_elapsed_ms_now(now);
        let (fastest_idx, slowest_idx) = if self.sw_laps.len() >= 2 {
            let mut min_l = (self.sw_laps[0].split_ms, self.sw_laps[0].index);
            let mut max_l = (self.sw_laps[0].split_ms, self.sw_laps[0].index);
            for lap in &self.sw_laps[1..] {
                if lap.split_ms < min_l.0 {
                    min_l = (lap.split_ms, lap.index);
                }
                if lap.split_ms > max_l.0 {
                    max_l = (lap.split_ms, lap.index);
                }
            }
            (Some(min_l.1), Some(max_l.1))
        } else {
            (None, None)
        };

        let timer_rem = self.current_timer_remaining_ms(now);
        let timer_tot = match self.timer_mode {
            TimerMode::Countdown => self.countdown_total_ms.max(1000),
            TimerMode::Pomodoro => self.pomo_total_ms.max(1000),
        };

        let next_alarm_hint = compute_next_alarm_hint(alarms, local_st);

        let (ringing_title, ringing_detail, ringing_can_snooze, ringing_pulse) = if let Some(alert) = &self.ringing {
            let secs = now.saturating_duration_since(alert.started_at).as_secs_f32();
            let pulse = 0.5 + 0.5 * (secs * 5.2).sin();
            (
                Some(alert.title.clone()),
                Some(alert.detail.clone()),
                alert.kind == RingingKind::Alarm,
                pulse,
            )
        } else {
            (None, None, false, 0.0)
        };

        // Compact pill smart priority:
        // Ringing > Both Timer & Stopwatch > Timer > Stopwatch > Default City (or Local City) Time
        let (compact_text, compact_secondary, compact_dual_sw, compact_progress, compact_accent) =
            if let Some(alert) = &self.ringing {
                (
                    alert.title.clone(),
                    String::new(),
                    String::new(),
                    None,
                    ClockCompactAccent::Ringing,
                )
            } else if self.timer_started_at.is_some() {
                let prog = (timer_rem as f32 / timer_tot as f32).clamp(0.0, 1.0);
                let accent = match self.timer_mode {
                    TimerMode::Countdown => ClockCompactAccent::Countdown,
                    TimerMode::Pomodoro => match self.pomo_phase {
                        PomodoroPhase::Focus => ClockCompactAccent::Focus,
                        PomodoroPhase::ShortBreak | PomodoroPhase::LongBreak => ClockCompactAccent::Break,
                    },
                };
                let dual_sw = if self.sw_started_at.is_some() {
                    format_stopwatch_compact(sw_elapsed)
                } else {
                    String::new()
                };
                (
                    format_timer_mmss(timer_rem),
                    String::new(),
                    dual_sw,
                    Some(prog),
                    accent,
                )
            } else if self.sw_started_at.is_some() {
                (
                    format_stopwatch_compact(sw_elapsed),
                    String::new(),
                    String::new(),
                    None,
                    ClockCompactAccent::Stopwatch,
                )
            } else {
                let default_entry = if !default_city_id.is_empty() {
                    world_entries.iter().find(|e| e.id == default_city_id)
                } else {
                    None
                };
                let primary_label = if let Some(entry) = default_entry {
                    format!("{} {:02}:{:02}", crate::i18n::tr(entry.name_zh), entry.hour, entry.minute)
                } else {
                    let local_city = crate::i18n::tr(local_city_name_from_offset(local_offset_min));
                    format!("{} {:02}:{:02}", local_city, local_st.wHour, local_st.wMinute)
                };
                match style {
                    ClockWidgetStyle::WorldDual => {
                        let second_entry = world_entries
                            .iter()
                            .find(|e| default_entry.is_none_or(|d| d.id != e.id));
                        if let Some(sec_e) = second_entry {
                            (
                                primary_label,
                                format!("{} {:02}:{:02}", sec_e.name_zh, sec_e.hour, sec_e.minute),
                                String::new(),
                                None,
                                ClockCompactAccent::Neutral,
                            )
                        } else {
                            (primary_label, String::new(), String::new(), None, ClockCompactAccent::Neutral)
                        }
                    }
                    ClockWidgetStyle::Smart | ClockWidgetStyle::Compact => {
                        (primary_label, String::new(), String::new(), None, ClockCompactAccent::Neutral)
                    }
                }
            };

        self.snapshot = ClockSnapshot {
            local_hour: local_st.wHour as u8,
            local_minute: local_st.wMinute as u8,
            local_second: local_st.wSecond as u8,
            world_clocks: world_entries,
            next_alarm_hint,
            stopwatch_running: self.sw_started_at.is_some(),
            stopwatch_elapsed_ms: sw_elapsed,
            stopwatch_laps: self.sw_laps.clone(),
            stopwatch_fastest_idx: fastest_idx,
            stopwatch_slowest_idx: slowest_idx,
            timer_mode: self.timer_mode,
            timer_running: self.timer_started_at.is_some(),
            timer_remaining_ms: timer_rem,
            timer_total_ms: timer_tot,
            pomo_phase: self.pomo_phase,
            pomo_cycle_pos: self.pomo_cycle_pos,
            pomo_completed_today: self.pomo_completed_today,
            ringing_title,
            ringing_detail,
            ringing_can_snooze,
            ringing_pulse,
            compact_text,
            compact_secondary,
            compact_dual_sw,
            compact_progress,
            compact_accent,
        };
    }
}

// --- Formatting helpers ---

pub fn format_stopwatch_hero(ms: u64) -> String {
    let total_cs = ms / 10;
    let cs = total_cs % 100;
    let total_s = total_cs / 100;
    let s = total_s % 60;
    let total_m = total_s / 60;
    let m = total_m % 60;
    let h = total_m / 60;
    if h > 0 {
        format!("{:02}:{:02}:{:02}.{:02}", h, m, s, cs)
    } else {
        format!("{:02}:{:02}.{:02}", m, s, cs)
    }
}

pub fn format_stopwatch_compact(ms: u64) -> String {
    let total_ds = ms / 100;
    let ds = total_ds % 10;
    let total_s = total_ds / 10;
    let s = total_s % 60;
    let total_m = total_s / 60;
    let m = total_m % 60;
    let h = total_m / 60;
    if h > 0 {
        format!("{:02}:{:02}:{:02}", h, m, s)
    } else {
        format!("{:02}:{:02}.{}", m, s, ds)
    }
}

pub fn format_timer_mmss(ms: u64) -> String {
    let total_s = ms.div_ceil(1000);
    let s = total_s % 60;
    let total_m = total_s / 60;
    let m = total_m % 60;
    let h = total_m / 60;
    if h > 0 {
        format!("{:02}:{:02}:{:02}", h, m, s)
    } else {
        format!("{:02}:{:02}", m, s)
    }
}

fn format_duration_brief(ms: u64) -> String {
    let secs = ms / 1000;
    let h = secs / 3600;
    let m = (secs % 3600) / 60;
    let s = secs % 60;
    if crate::i18n::is_english() {
        return if h > 0 && m > 0 {
            format!("{h}h {m}m")
        } else if h > 0 {
            format!("{h}h")
        } else if m > 0 && s > 0 {
            format!("{m}m {s}s")
        } else if m > 0 {
            format!("{m}m")
        } else {
            format!("{s}s")
        };
    }
    if h > 0 && m > 0 {
        format!("{}小时{}分", h, m)
    } else if h > 0 {
        format!("{}小时", h)
    } else if m > 0 && s > 0 {
        format!("{}分{}秒", m, s)
    } else if m > 0 {
        format!("{}分钟", m)
    } else {
        format!("{}秒", s)
    }
}

// --- Real UTC / Timezone / DST calculation ---

fn read_system_and_local_time() -> (SYSTEMTIME, SYSTEMTIME) {
    unsafe { (GetSystemTime(), GetLocalTime()) }
}

fn local_utc_offset_minutes() -> i32 {
    let mut tzi = TIME_ZONE_INFORMATION::default();
    let mode = unsafe { GetTimeZoneInformation(&mut tzi) };
    let bias = match mode {
        2 => tzi.Bias + tzi.DaylightBias,
        1 => tzi.Bias + tzi.StandardBias,
        _ => tzi.Bias,
    };
    -bias
}

fn weekday_bit_from_systemtime(dow: u16) -> u8 {
    // SYSTEMTIME: 0=Sun, 1=Mon, ..., 6=Sat -> bit0=Mon .. bit6=Sun
    let idx = if dow == 0 { 6 } else { (dow - 1).min(6) };
    1u8 << idx
}

fn days_from_civil(y: i32, m: u32, d: u32) -> i64 {
    let y = i64::from(y) - if m <= 2 { 1 } else { 0 };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let m = i64::from(m);
    let doy = (153 * (m + if m > 2 { -3 } else { 9 }) + 2) / 5 + i64::from(d) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
}

fn weekday_of_civil(y: i32, m: u32, d: u32) -> u32 {
    // 0 = Sun, 1 = Mon, ..., 6 = Sat (1970-01-01 was Thursday = 4)
    (days_from_civil(y, m, d) + 4).rem_euclid(7) as u32
}

fn nth_sunday_of_month(y: i32, m: u32, nth: u32) -> u32 {
    let first_wd = weekday_of_civil(y, m, 1);
    let first_sun = 1 + (7 - first_wd) % 7;
    first_sun + (nth - 1) * 7
}

fn last_sunday_of_month(y: i32, m: u32) -> u32 {
    let dim = match m {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            if (y % 4 == 0 && y % 100 != 0) || (y % 400 == 0) {
                29
            } else {
                28
            }
        }
        _ => 30,
    };
    let last_wd = weekday_of_civil(y, m, dim);
    dim - last_wd
}

fn is_dst_active_utc(rule: DstRule, std_offset_min: i32, utc_st: SYSTEMTIME) -> bool {
    if rule == DstRule::None {
        return false;
    }
    let y = i32::from(utc_st.wYear);
    let utc_min_of_year = (days_from_civil(y, u32::from(utc_st.wMonth), u32::from(utc_st.wDay))
        - days_from_civil(y, 1, 1))
        * 1440
        + i64::from(utc_st.wHour) * 60
        + i64::from(utc_st.wMinute);
    let to_year_min = |m: u32, d: u32, h: i64| -> i64 {
        (days_from_civil(y, m, d) - days_from_civil(y, 1, 1)) * 1440 + h * 60
    };
    match rule {
        DstRule::None => false,
        DstRule::Us => {
            // 2nd Sun Mar 02:00 local std -> 1st Sun Nov 02:00 local dst
            let start = to_year_min(3, nth_sunday_of_month(y, 3, 2), 2) - i64::from(std_offset_min);
            let end = to_year_min(11, nth_sunday_of_month(y, 11, 1), 2) - i64::from(std_offset_min + 60);
            utc_min_of_year >= start && utc_min_of_year < end
        }
        DstRule::Eu => {
            // Last Sun Mar 01:00 UTC -> Last Sun Oct 01:00 UTC
            let start = to_year_min(3, last_sunday_of_month(y, 3), 1);
            let end = to_year_min(10, last_sunday_of_month(y, 10), 1);
            utc_min_of_year >= start && utc_min_of_year < end
        }
        DstRule::Au => {
            // Southern hemisphere: 1st Sun Oct 02:00 std -> 1st Sun Apr 03:00 dst
            let end = to_year_min(4, nth_sunday_of_month(y, 4, 1), 3) - i64::from(std_offset_min + 60);
            let start = to_year_min(10, nth_sunday_of_month(y, 10, 1), 2) - i64::from(std_offset_min);
            utc_min_of_year < end || utc_min_of_year >= start
        }
        DstRule::Nz => {
            // Southern hemisphere: last Sun Sep 02:00 std -> 1st Sun Apr 03:00 dst
            let end = to_year_min(4, nth_sunday_of_month(y, 4, 1), 3) - i64::from(std_offset_min + 60);
            let start = to_year_min(9, last_sunday_of_month(y, 9), 2) - i64::from(std_offset_min);
            utc_min_of_year < end || utc_min_of_year >= start
        }
    }
}

fn compute_world_clock(
    def: &'static WorldCityDef,
    utc_st: SYSTEMTIME,
    local_st: SYSTEMTIME,
    local_offset_min: i32,
) -> WorldClockEntry {
    let dst_bonus = if is_dst_active_utc(def.dst, def.std_offset_min, utc_st) { 60 } else { 0 };
    let city_offset_min = def.std_offset_min + dst_bonus;
    let utc_total_min = days_from_civil(i32::from(utc_st.wYear), u32::from(utc_st.wMonth), u32::from(utc_st.wDay)) * 1440
        + i64::from(utc_st.wHour) * 60
        + i64::from(utc_st.wMinute);
    let city_total_min = utc_total_min + i64::from(city_offset_min);
    let city_day = city_total_min.div_euclid(1440);
    let min_of_day = city_total_min.rem_euclid(1440) as u32;
    let hour = (min_of_day / 60) as u8;
    let minute = (min_of_day % 60) as u8;

    let local_day = days_from_civil(i32::from(local_st.wYear), u32::from(local_st.wMonth), u32::from(local_st.wDay));
    let day_diff = city_day - local_day;
    let day_word = match day_diff {
        d if d < 0 => "昨天",
        d if d > 0 => "明天",
        _ => "今天",
    };

    let diff_min = city_offset_min - local_offset_min;
    let relative_text = if crate::i18n::is_english() {
        let day_en = crate::i18n::tr(day_word);
        if diff_min == 0 {
            format!("{day_en}, same TZ")
        } else {
            let sign = if diff_min > 0 { "+" } else { "-" };
            let abs = diff_min.abs();
            if abs % 60 == 0 {
                format!("{day_en} {sign}{}h", abs / 60)
            } else {
                format!("{day_en} {sign}{}.{}h", abs / 60, (abs % 60) * 10 / 60)
            }
        }
    } else if diff_min == 0 {
        format!("{} 同区", day_word)
    } else {
        let sign = if diff_min > 0 { "+" } else { "-" };
        let abs = diff_min.abs();
        if abs % 60 == 0 {
            format!("{} {}{}小时", day_word, sign, abs / 60)
        } else {
            format!("{} {}{}.{}小时", day_word, sign, abs / 60, (abs % 60) * 10 / 60)
        }
    };

    WorldClockEntry {
        id: def.id,
        name_zh: def.name_zh,
        hour,
        minute,
        is_daytime: (6..18).contains(&hour),
        relative_text,
    }
}

fn compute_next_alarm_hint(alarms: &[AlarmItem], local_st: SYSTEMTIME) -> String {
    let now_min = i32::from(local_st.wHour) * 60 + i32::from(local_st.wMinute);
    let today_wd = if local_st.wDayOfWeek == 0 { 6 } else { (local_st.wDayOfWeek - 1) as i32 };
    let mut best_delta: Option<i32> = None;

    for a in alarms {
        if !a.enabled {
            continue;
        }
        let target_min = i32::from(a.hour.min(23)) * 60 + i32::from(a.minute.min(59));
        let mask = a.repeat_mask & 0x7F;
        let delta = if mask == 0 {
            let d = target_min - now_min;
            if d > 0 { d } else { d + 1440 }
        } else {
            let mut found = None;
            for day_off in 0..8 {
                let wd = (today_wd + day_off) % 7;
                if (mask & (1u8 << wd)) != 0 {
                    let d = day_off * 1440 + (target_min - now_min);
                    if d > 0 {
                        found = Some(d);
                        break;
                    }
                }
            }
            match found {
                Some(v) => v,
                None => continue,
            }
        };
        best_delta = Some(match best_delta {
            Some(prev) => prev.min(delta),
            None => delta,
        });
    }

    match best_delta {
        None => String::new(),
        Some(mins) => {
            let d = mins / 1440;
            let h = (mins % 1440) / 60;
            let m = mins % 60;
            if crate::i18n::is_english() {
                if d > 0 {
                    format!("In {d}d {h}h")
                } else if h > 0 && m > 0 {
                    format!("In {h}h {m}m")
                } else if h > 0 {
                    format!("In {h}h")
                } else {
                    format!("In {}m", m.max(1))
                }
            } else if d > 0 {
                format!("{}天{}小时后响铃", d, h)
            } else if h > 0 && m > 0 {
                format!("{}小时{}分后响铃", h, m)
            } else if h > 0 {
                format!("{}小时后响铃", h)
            } else {
                format!("{}分钟后响铃", m.max(1))
            }
        }
    }
}

fn hash_clock_cfg(
    world_cities: &[String],
    default_city_id: &str,
    alarms: &[AlarmItem],
    style: ClockWidgetStyle,
    focus_min: u32,
    short_min: u32,
    long_min: u32,
) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325;
    let mix = |h: &mut u64, v: u64| {
        *h ^= v;
        *h = h.wrapping_mul(0x100000001b3);
    };
    mix(&mut h, style.to_index() as u64);
    mix(&mut h, u64::from(focus_min));
    mix(&mut h, u64::from(short_min));
    mix(&mut h, u64::from(long_min));
    for &b in default_city_id.as_bytes() {
        mix(&mut h, u64::from(b));
    }
    mix(&mut h, 0xFE);
    for c in world_cities {
        for &b in c.as_bytes() {
            mix(&mut h, u64::from(b));
        }
        mix(&mut h, 0xFF);
    }
    for a in alarms {
        mix(&mut h, a.id);
        mix(&mut h, (u64::from(a.hour) << 16) | (u64::from(a.minute) << 8) | u64::from(a.repeat_mask) | if a.enabled { 1 << 24 } else { 0 });
        for &b in a.label.as_bytes() {
            mix(&mut h, u64::from(b));
        }
    }
    h
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn world_clock_dst_and_relative_offset_are_accurate() {
        let utc_summer = SYSTEMTIME {
            wYear: 2026,
            wMonth: 7,
            wDay: 15,
            wHour: 12,
            wMinute: 0,
            wSecond: 0,
            ..Default::default()
        };
        let local_bj = SYSTEMTIME {
            wYear: 2026,
            wMonth: 7,
            wDay: 15,
            wHour: 20,
            wMinute: 0,
            wSecond: 0,
            ..Default::default()
        };
        let ny = find_world_city("new_york").unwrap();
        let entry = compute_world_clock(ny, utc_summer, local_bj, 480);
        // July: NY is EDT (UTC-4), so 12:00 UTC = 08:00 NY, diff = -12h from Beijing
        assert_eq!((entry.hour, entry.minute), (8, 0));
        assert!(entry.is_daytime);
        assert_eq!(entry.relative_text, "今天 -12小时");

        let tokyo = find_world_city("tokyo").unwrap();
        let tk = compute_world_clock(tokyo, utc_summer, local_bj, 480);
        assert_eq!((tk.hour, tk.minute), (21, 0));
        assert!(!tk.is_daytime);
        assert_eq!(tk.relative_text, "今天 +1小时");
    }

    #[test]
    fn stopwatch_lap_fastest_slowest_and_reset() {
        let mut svc = ClockService::new();
        svc.sw_accum_ms = 12_340;
        svc.sw_started_at = Some(Instant::now());
        svc.stopwatch_lap_or_reset();
        svc.sw_accum_ms = 20_000;
        svc.stopwatch_lap_or_reset();
        svc.sw_accum_ms = 45_000;
        svc.stopwatch_lap_or_reset();
        svc.stopwatch_toggle(); // pause
        let changed = svc.poll(&[], "", &[], ClockWidgetStyle::Smart, 25, 5, 15, true, false, true, ClockTab::Stopwatch);
        assert!(changed);
        let snap = svc.snapshot();
        assert_eq!(snap.stopwatch_laps.len(), 3);
        assert_eq!(snap.stopwatch_fastest_idx, Some(2)); // ~7.66s
        assert_eq!(snap.stopwatch_slowest_idx, Some(3)); // ~25.0s
        svc.stopwatch_lap_or_reset(); // reset while paused
        assert_eq!(svc.sw_accum_ms, 0);
        assert!(svc.sw_laps.is_empty());
    }

    #[test]
    fn compact_shows_default_city_and_both_timer_and_stopwatch_simultaneously() {
        let mut svc = ClockService::new();
        let cities = vec!["tokyo".to_string(), "new_york".to_string()];
        // 1. Default city = tokyo -> idle shows "东京 HH:MM"
        svc.poll(&cities, "tokyo", &[], ClockWidgetStyle::Smart, 25, 5, 15, true, false, false, ClockTab::WorldClock);
        assert!(svc.snapshot().compact_text.starts_with("东京 "), "got: {}", svc.snapshot().compact_text);
        assert!(svc.snapshot().compact_dual_sw.is_empty());

        // 2. Both Timer AND Stopwatch running -> both displayed simultaneously!
        svc.timer_toggle(25, 5, 15);
        svc.stopwatch_toggle();
        svc.poll(&cities, "tokyo", &[], ClockWidgetStyle::Smart, 25, 5, 15, true, false, false, ClockTab::WorldClock);
        let snap = svc.snapshot();
        assert!(snap.compact_progress.is_some(), "timer ring must be active");
        assert!(!snap.compact_text.is_empty(), "timer text must be present");
        assert!(!snap.compact_dual_sw.is_empty(), "stopwatch text must also be displayed simultaneously");
    }

    #[test]
    fn pomodoro_cycle_advances_to_long_break_on_fourth_focus() {
        let mut svc = ClockService::new();
        svc.set_timer_mode(TimerMode::Pomodoro, 25, 5, 15);
        assert_eq!(svc.pomo_phase, PomodoroPhase::Focus);
        for expected_break in [
            PomodoroPhase::ShortBreak,
            PomodoroPhase::ShortBreak,
            PomodoroPhase::ShortBreak,
            PomodoroPhase::LongBreak,
        ] {
            svc.skip_pomo_phase(25, 5, 15);
            assert_eq!(svc.pomo_phase, expected_break);
            svc.skip_pomo_phase(25, 5, 15);
            assert_eq!(svc.pomo_phase, PomodoroPhase::Focus);
        }
    }

    #[test]
    fn alarm_repeat_summary_and_next_hint() {
        let a = AlarmItem {
            id: 1,
            hour: 7,
            minute: 30,
            enabled: true,
            repeat_mask: 0x1F,
            label: "起床".to_string(),
        };
        assert_eq!(a.repeat_summary(), "工作日");
        let local = SYSTEMTIME {
            wYear: 2026,
            wMonth: 12,
            wDay: 15,
            wDayOfWeek: 2, // Tue
            wHour: 6,
            wMinute: 0,
            ..Default::default()
        };
        assert_eq!(compute_next_alarm_hint(&[a], local), "1小时30分后响铃");
    }
}
