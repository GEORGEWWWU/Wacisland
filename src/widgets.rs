use std::f32::consts::FRAC_PI_2;
use std::time::{Duration, Instant};
use serde::{Deserialize, Serialize};
use windows::core::Interface;
use windows::Win32::Foundation::{FILETIME, LUID};
use windows::Win32::Graphics::Direct2D::Common::{
    D2D1_COLOR_F, D2D1_FIGURE_BEGIN_FILLED, D2D1_FIGURE_BEGIN_HOLLOW, D2D1_FIGURE_END_CLOSED,
    D2D1_FIGURE_END_OPEN, D2D1_GRADIENT_STOP, D2D_POINT_2F, D2D_RECT_F, D2D_SIZE_F,
};
use windows::Win32::Graphics::Direct2D::{
    ID2D1Bitmap1, ID2D1DeviceContext5, ID2D1Factory, ID2D1LinearGradientBrush, ID2D1PathGeometry,
    ID2D1RenderTarget, ID2D1SolidColorBrush, ID2D1StrokeStyle, D2D1_ANTIALIAS_MODE_PER_PRIMITIVE,
    D2D1_ARC_SEGMENT,
    D2D1_ARC_SIZE_LARGE, D2D1_ARC_SIZE_SMALL, D2D1_BITMAP_INTERPOLATION_MODE_LINEAR,
    D2D1_CAP_STYLE_ROUND, D2D1_DRAW_TEXT_OPTIONS_CLIP, D2D1_ELLIPSE, D2D1_EXTEND_MODE_CLAMP,
    D2D1_GAMMA_2_2, D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES, D2D1_LINE_JOIN_ROUND,
    D2D1_ROUNDED_RECT, D2D1_STROKE_STYLE_PROPERTIES,
    D2D1_SWEEP_DIRECTION_CLOCKWISE, D2D1_TEXT_ANTIALIAS_MODE_DEFAULT,
};
use windows::Win32::Graphics::DirectWrite::{
    IDWriteTextFormat, IDWriteTextLayout, DWRITE_FONT_WEIGHT_BOLD, DWRITE_FONT_WEIGHT_SEMI_BOLD,
};
use windows::Win32::Graphics::Dxgi::{
    IDXGIAdapter1, IDXGIAdapter3, IDXGIFactory2, IDXGIFactory4, IDXGIFactory6,
    DXGI_ADAPTER_FLAG_SOFTWARE, DXGI_GPU_PREFERENCE_HIGH_PERFORMANCE,
    DXGI_MEMORY_SEGMENT_GROUP_LOCAL, DXGI_QUERY_VIDEO_MEMORY_INFO,
};
use windows::Win32::NetworkManagement::IpHelper::{FreeMibTable, GetIfTable2, MIB_IF_TABLE2};
use windows::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
use windows::Win32::System::Threading::GetSystemTimes;

use crate::ai_monitor::{
    current_unix_secs, AiCompactStyle, AiExpandedStyle, AiMonitorService, AiPlatformQuota,
    AiQuotaBucket, AiQuotaSnapshot, AiQuotaTone,
};
use crate::battery::{
    BatteryDeviceKind, BatteryExpandedStyle, BatteryService, BatterySnapshot, BatteryWidgetStyle,
};
use crate::calendar::{CalendarService, CalendarSnapshot, CalendarViewMode};
use crate::clipboard::{
    ClipboardContent, ClipboardExpandedStyle, ClipboardFilter, ClipboardSnapshot, ClipboardThumb,
    ClipboardWidgetStyle,
};
use crate::clock::{
    AlarmRingtone, ClockCompactAccent, ClockService, ClockSnapshot, ClockSoundCommand, ClockTab,
    ClockWidgetStyle, PomodoroPhase, TimerMode, WorldRegion, WORLD_CITY_CATALOG,
};
use crate::config::AppConfig;
use crate::file_relay::{FileRelayCompactStyle, FileRelaySnapshot};
use crate::gfx::{rgba, GpuContext};
use crate::island::renderer::Rect;
use crate::physics::{clamp01, Spring};
use crate::weather::{WeatherData, WeatherExpandedStyle, WeatherIcon, WeatherService};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ExpandedTarget {
    #[default]
    Base,
    Widget(WidgetKind),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum WidgetKind {
    Resource,
    Network,
    Weather,
    Clipboard,
    Battery,
    Calendar,
    Clock,
    AiQuota,
    FileRelay,
}

impl WidgetKind {
    pub const COUNT: usize = 9;
    pub const ALL: [Self; Self::COUNT] = [
        Self::Resource,
        Self::Network,
        Self::Weather,
        Self::Clipboard,
        Self::Battery,
        Self::Calendar,
        Self::Clock,
        Self::AiQuota,
        Self::FileRelay,
    ];
    pub const DEFAULT_SIDEBAR_ORDER: [Self; Self::COUNT] = [
        Self::AiQuota,
        Self::Clock,
        Self::Calendar,
        Self::Weather,
        Self::Resource,
        Self::Network,
        Self::Battery,
        Self::FileRelay,
        Self::Clipboard,
    ];

    #[inline]
    pub const fn is_relay_section(self) -> bool {
        matches!(self, Self::FileRelay | Self::Clipboard)
    }

    #[inline]
    pub const fn index(self) -> usize {
        match self {
            Self::Resource => 0,
            Self::Network => 1,
            Self::Weather => 2,
            Self::Clipboard => 3,
            Self::Battery => 4,
            Self::Calendar => 5,
            Self::Clock => 6,
            Self::AiQuota => 7,
            Self::FileRelay => 8,
        }
    }

    pub fn label_zh(self) -> &'static str {
        match self {
            Self::Resource => "资源监控",
            Self::Network => "网络监控",
            Self::Weather => "实时天气",
            Self::Clipboard => "剪贴板",
            Self::Battery => "设备电量",
            Self::Calendar => "日历日程",
            Self::Clock => "时钟计时",
            Self::AiQuota => "Agent 监控",
            Self::FileRelay => "文件中转站",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum FileRelayHit {
    #[default]
    None,
    Collapse,
    ClearAll,
    DragAll,
    DragItem(usize),
    RemoveItem(u64),
}

#[derive(Debug, Clone, Default)]
pub struct FileRelayCardLayout {
    pub zones: Vec<(FileRelayHit, Rect)>,
    pub max_scroll: usize,
}

impl FileRelayCardLayout {
    pub fn clear(&mut self) {
        self.zones.clear();
        self.max_scroll = 0;
    }

    pub fn push(&mut self, hit: FileRelayHit, rect: Rect) {
        self.zones.push((hit, rect));
    }

    pub fn hit_test(&self, x: f32, y: f32) -> FileRelayHit {
        for &(hit, r) in &self.zones {
            if !matches!(hit, FileRelayHit::DragItem(_)) && r.contains(x, y) {
                return hit;
            }
        }
        for &(hit, r) in &self.zones {
            if matches!(hit, FileRelayHit::DragItem(_)) && r.contains(x, y) {
                return hit;
            }
        }
        FileRelayHit::None
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AiQuotaHit {
    #[default]
    None,
    SelectPlatform(usize),
    SelectGroup(usize),
    ToggleLayout,
    Refresh,
}

#[derive(Debug, Clone, Default)]
pub struct AiQuotaCardLayout {
    pub zones: Vec<(AiQuotaHit, Rect)>,
    pub max_scroll: usize,
}

impl AiQuotaCardLayout {
    pub fn clear(&mut self) {
        self.zones.clear();
        self.max_scroll = 0;
    }

    pub fn push(&mut self, hit: AiQuotaHit, rect: Rect) {
        self.zones.push((hit, rect));
    }

    pub fn hit_test(&self, x: f32, y: f32) -> AiQuotaHit {
        for &(hit, r) in self.zones.iter().rev() {
            if r.contains(x, y) {
                return hit;
            }
        }
        AiQuotaHit::None
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ClockHit {
    #[default]
    None,
    SelectTab(ClockTab),
    StopRinging,
    SnoozeRinging,
    ToggleCityPicker,
    SelectCityRegion(WorldRegion),
    AddCity(&'static str),
    RemoveCity(usize),
    SetDefaultCity(&'static str),
    AlarmNew,
    AlarmToggle(u64),
    AlarmEdit(u64),
    AlarmEdHourUp,
    AlarmEdHourDown,
    AlarmEdMinUp,
    AlarmEdMinDown,
    AlarmEdWeekday(u8),
    AlarmEdNextLabel,
    AlarmEdNextRingtone,
    AlarmEdSave,
    AlarmEdCancel,
    AlarmEdDelete,
    StopwatchToggle,
    StopwatchLapReset,
    TimerSelectMode(TimerMode),
    TimerPresetSecs(u64),
    TimerAdjustSecs(i64),
    TimerToggle,
    TimerReset,
    PomoSelectPhase(PomodoroPhase),
    PomoSkipPhase,
}

#[derive(Debug, Clone, Default)]
pub struct ClockCardLayout {
    pub zones: Vec<(ClockHit, Rect)>,
    pub max_scroll: usize,
    pub editor_hour_rect: Rect,
    pub editor_min_rect: Rect,
    pub timer_ring_rect: Rect,
}

impl ClockCardLayout {
    pub fn clear(&mut self) {
        self.zones.clear();
        self.max_scroll = 0;
        self.editor_hour_rect = Rect::default();
        self.editor_min_rect = Rect::default();
        self.timer_ring_rect = Rect::default();
    }

    pub fn hit_test(&self, x: f32, y: f32) -> ClockHit {
        for &(hit, r) in self.zones.iter().rev() {
            if r.contains(x, y) {
                return hit;
            }
        }
        ClockHit::None
    }
}

#[derive(Debug, Clone)]
pub struct ClockAlarmEditor {
    pub editing_id: Option<u64>,
    pub hour: u8,
    pub minute: u8,
    pub repeat_mask: u8,
    pub label: String,
    pub ringtone: Option<AlarmRingtone>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CalendarHit {
    #[default]
    None,
    DrillUp,
    PrevPage,
    NextPage,
    Today,
    SelectYear(i32),
    SelectMonth(u8),
    SelectDay(u8),
    ToggleDone(u64),
}

#[derive(Debug, Clone, Default)]
pub struct CalendarCardLayout {
    pub zones: Vec<(CalendarHit, Rect)>,
    pub max_scroll: usize,
}

impl CalendarCardLayout {
    pub fn clear(&mut self) {
        self.zones.clear();
        self.max_scroll = 0;
    }

    pub fn hit_test(&self, x: f32, y: f32) -> CalendarHit {
        for &(hit, r) in &self.zones {
            if r.contains(x, y) {
                return hit;
            }
        }
        CalendarHit::None
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ClipboardHit {
    #[default]
    None,
    FilterAll,
    FilterPinned,
    FilterImage,
    FilterLink,
    FilterPassword,
    ClearUnpinned,
    CopyItem(u64),
    PinItem(u64),
    DeleteItem(u64),
}

#[derive(Debug, Clone, Default)]
pub struct ClipboardCardLayout {
    pub zones: Vec<(ClipboardHit, Rect)>,
    pub max_scroll: usize,
}

impl ClipboardCardLayout {
    pub fn clear(&mut self) {
        self.zones.clear();
        self.max_scroll = 0;
    }

    pub fn hit_test(&self, x: f32, y: f32) -> ClipboardHit {
        for &(hit, r) in &self.zones {
            if !matches!(hit, ClipboardHit::CopyItem(_)) && r.contains(x, y) {
                return hit;
            }
        }
        for &(hit, r) in &self.zones {
            if matches!(hit, ClipboardHit::CopyItem(_)) && r.contains(x, y) {
                return hit;
            }
        }
        ClipboardHit::None
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ResourceWidgetStyle {
    Rings,
    Stacked,
    Bars,
    Compact,
    CoreMatrix,
    CpuPulse,
}

impl ResourceWidgetStyle {
    pub const ALL: [Self; 6] = [
        Self::Rings,
        Self::Stacked,
        Self::Bars,
        Self::Compact,
        Self::CoreMatrix,
        Self::CpuPulse,
    ];

    pub fn label_zh(self) -> &'static str {
        match self {
            Self::Rings => "圆环仪表",
            Self::Stacked => "极简双行",
            Self::Bars => "微条胶囊",
            Self::Compact => "纯净数值",
            Self::CoreMatrix => "核心点阵",
            Self::CpuPulse => "CPU 脉冲",
        }
    }

    pub fn subtitle_zh(self) -> &'static str {
        match self {
            Self::Rings => "圆环进度搭配占用百分比",
            Self::Stacked => "上下双行展示标签与数值",
            Self::Bars => "横向进度条搭配清晰数值",
            Self::Compact => "窄徽标配单行数字，最省宽度",
            Self::CoreMatrix => "每个处理器核心显示一列柱状灯",
            Self::CpuPulse => "占用率搭配实时跳动曲线",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum NetworkWidgetStyle {
    Stacked,
    Inline,
    Meter,
    Minimal,
}

impl NetworkWidgetStyle {
    pub const ALL: [Self; 4] = [Self::Stacked, Self::Inline, Self::Meter, Self::Minimal];

    pub fn label_zh(self) -> &'static str {
        match self {
            Self::Stacked => "双行叠排",
            Self::Inline => "单行并排",
            Self::Meter => "微条律动",
            Self::Minimal => "极简主速",
        }
    }

    pub fn subtitle_zh(self) -> &'static str {
        match self {
            Self::Stacked => "经典上下双行实时速率",
            Self::Inline => "横向单行清晰大字排布",
            Self::Meter => "速率搭配动态流量微条",
            Self::Minimal => "单行精简显示活跃主速率",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ResourceExpandedStyle {
    TriRings,
    CoreWave,
    MetricBars,
}

impl ResourceExpandedStyle {
    pub const ALL: [Self; 3] = [Self::TriRings, Self::CoreWave, Self::MetricBars];

    pub fn label_zh(self) -> &'static str {
        match self {
            Self::TriRings => "三联卡片",
            Self::CoreWave => "核心矩阵 + 实时曲线",
            Self::MetricBars => "三环仪表",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum NetworkExpandedStyle {
    LiveGraph,
    DualCards,
    CompactStats,
}

impl NetworkExpandedStyle {
    pub const ALL: [Self; 3] = [Self::LiveGraph, Self::DualCards, Self::CompactStats];

    pub fn label_zh(self) -> &'static str {
        match self {
            Self::LiveGraph => "双卡波形",
            Self::DualCards => "全景波形",
            Self::CompactStats => "极简速率 + 进度条",
        }
    }
}

pub const CORE_MATRIX_MAX_BARS: usize = 10;
pub const CPU_PULSE_POINTS: usize = 16;

#[derive(Debug, Clone)]
pub struct WidgetSnapshot {
    pub cpu_percent: f32,
    pub gpu_percent: f32,
    pub ram_percent: f32,
    pub cpu_peak_percent: f32,
    pub gpu_peak_percent: f32,
    pub ram_peak_percent: f32,
    pub ram_used_gb: f32,
    pub ram_total_gb: f32,
    pub vram_used_gb: f32,
    pub vram_total_gb: f32,
    pub gpu_short_name: String,
    pub logical_cores: usize,
    pub core_loads: [f32; CORE_MATRIX_MAX_BARS],
    pub core_bar_count: usize,
    pub cpu_history: [f32; CPU_PULSE_POINTS],
    pub gpu_history: [f32; CPU_PULSE_POINTS],
    pub ram_history: [f32; CPU_PULSE_POINTS],
    pub cpu_history_len: usize,
    pub rx_bps: f64,
    pub tx_bps: f64,
    pub rx_history: [f32; CPU_PULSE_POINTS],
    pub tx_history: [f32; CPU_PULSE_POINTS],
    pub net_history_len: usize,
    pub session_rx_bytes: u64,
    pub session_tx_bytes: u64,
    pub peak_rx_bps: f64,
    pub peak_tx_bps: f64,
    pub net_link_label: &'static str,
    pub net_active_ifaces: u32,
    pub weather: WeatherData,
    pub clipboard: ClipboardSnapshot,
    pub battery: BatterySnapshot,
    pub calendar: CalendarSnapshot,
    pub clock: ClockSnapshot,
    pub ai_quota: AiQuotaSnapshot,
    pub file_relay: FileRelaySnapshot,
}

impl Default for WidgetSnapshot {
    fn default() -> Self {
        Self {
            cpu_percent: 0.0,
            gpu_percent: 0.0,
            ram_percent: 0.0,
            cpu_peak_percent: 0.0,
            gpu_peak_percent: 0.0,
            ram_peak_percent: 0.0,
            ram_used_gb: 0.0,
            ram_total_gb: 0.0,
            vram_used_gb: 0.0,
            vram_total_gb: 0.0,
            gpu_short_name: String::new(),
            logical_cores: 0,
            core_loads: [0.0; CORE_MATRIX_MAX_BARS],
            core_bar_count: 8,
            cpu_history: [0.0; CPU_PULSE_POINTS],
            gpu_history: [0.0; CPU_PULSE_POINTS],
            ram_history: [0.0; CPU_PULSE_POINTS],
            cpu_history_len: 0,
            rx_bps: 0.0,
            tx_bps: 0.0,
            rx_history: [0.0; CPU_PULSE_POINTS],
            tx_history: [0.0; CPU_PULSE_POINTS],
            net_history_len: 0,
            session_rx_bytes: 0,
            session_tx_bytes: 0,
            peak_rx_bps: 0.0,
            peak_tx_bps: 0.0,
            net_link_label: "在线",
            net_active_ifaces: 0,
            weather: WeatherData::default(),
            clipboard: ClipboardSnapshot::default(),
            battery: BatterySnapshot::default(),
            calendar: CalendarSnapshot::default(),
            clock: ClockSnapshot::default(),
            ai_quota: AiQuotaSnapshot::default(),
            file_relay: FileRelaySnapshot::default(),
        }
    }
}

pub struct WidgetMonitor {
    snapshot: WidgetSnapshot,
    last_sample_at: Option<Instant>,
    prev_cpu: Option<(u64, u64, u64)>,
    prev_cores: [(i64, i64, i64); 64],
    prev_cores_len: usize,
    dxgi_factory: IDXGIFactory2,
    active_gpu_id: String,
    gpu_probed: bool,
    gpu_retry_after: Option<Instant>,
    gpu_fail_streak: u8,
    gpu_luid: Option<(LUID, u32)>,
    gpu_adapter3: Option<IDXGIAdapter3>,
    prev_gpu_nodes: [i64; 64],
    prev_gpu_nodes_len: usize,
    prev_gpu_valid_mask: u64,
    prev_gpu_at: Option<Instant>,
    prev_net: Option<(u64, u64, Instant)>,
    weather_service: WeatherService,
    battery_service: BatteryService,
    calendar_service: CalendarService,
    clock_service: ClockService,
    clock_active_tab: ClockTab,
    ai_service: AiMonitorService,
    primed: bool,
}

impl WidgetMonitor {
    pub fn new(dxgi_factory: &IDXGIFactory2) -> Self {
        Self {
            snapshot: WidgetSnapshot::default(),
            last_sample_at: None,
            prev_cpu: None,
            prev_cores: [(0, 0, 0); 64],
            prev_cores_len: 0,
            dxgi_factory: dxgi_factory.clone(),
            active_gpu_id: String::new(),
            gpu_probed: false,
            gpu_retry_after: None,
            gpu_fail_streak: 0,
            gpu_luid: None,
            gpu_adapter3: None,
            prev_gpu_nodes: [0; 64],
            prev_gpu_nodes_len: 0,
            prev_gpu_valid_mask: 0,
            prev_gpu_at: None,
            prev_net: None,
            weather_service: WeatherService::new(),
            battery_service: BatteryService::new(),
            calendar_service: CalendarService::new(),
            clock_service: ClockService::new(),
            clock_active_tab: ClockTab::WorldClock,
            ai_service: AiMonitorService::new(),
            primed: false,
        }
    }

    pub fn clock_service_mut(&mut self) -> &mut ClockService {
        &mut self.clock_service
    }

    pub fn ai_service_mut(&mut self) -> &mut AiMonitorService {
        &mut self.ai_service
    }

    pub fn sync_ai_snapshot_now(&mut self) {
        self.snapshot.ai_quota = self.ai_service.current_snapshot();
    }

    pub fn trigger_ai_refresh(&mut self, interval_secs: u64) {
        self.ai_service.request_refresh(true, interval_secs);
        self.snapshot.ai_quota = self.ai_service.current_snapshot();
    }

    pub fn set_clock_active_tab(&mut self, tab: ClockTab) {
        self.clock_active_tab = tab;
    }

    pub fn is_clock_realtime_active(&self, expanded_on_clock: bool) -> bool {
        self.clock_service.is_realtime_active(expanded_on_clock, self.clock_active_tab)
    }

    pub fn take_clock_sound_cmd(&mut self) -> Option<ClockSoundCommand> {
        self.clock_service.take_pending_sound_cmd()
    }

    pub fn take_clock_toast(&mut self) -> Option<(String, String)> {
        self.clock_service.take_pending_toast()
    }

    pub fn take_clock_disable_alarm_ids(&mut self) -> Vec<u64> {
        self.clock_service.take_pending_disable_alarm_ids()
    }

    pub fn take_calendar_reminders(&mut self) -> Vec<(String, String)> {
        self.calendar_service.take_due_reminders()
    }

    pub fn snapshot(&self) -> &WidgetSnapshot {
        &self.snapshot
    }

    pub fn set_clipboard_snapshot(&mut self, clip: ClipboardSnapshot) {
        self.snapshot.clipboard = clip;
    }

    pub fn set_file_relay_snapshot(&mut self, relay: FileRelaySnapshot) {
        self.snapshot.file_relay = relay;
    }

    pub fn on_display_change(&mut self) {
        self.gpu_probed = false;
        self.gpu_retry_after = None;
        self.gpu_fail_streak = 0;
    }

    pub fn trigger_battery_refresh(&mut self) {
        self.battery_service.poll_if_due(true, false);
    }

    pub fn poll(&mut self, cfg: &AppConfig, expanded_widget: Option<WidgetKind>) -> bool {
        let res_expanded = expanded_widget == Some(WidgetKind::Resource);
        let net_expanded = expanded_widget == Some(WidgetKind::Network);
        let want_core_matrix = cfg.resource_widget_enabled
            && (cfg.resource_style == ResourceWidgetStyle::CoreMatrix || res_expanded);
        let want_cpu_pulse = cfg.resource_widget_enabled
            && (cfg.resource_style == ResourceWidgetStyle::CpuPulse || res_expanded);
        let want_cpu = cfg.resource_widget_enabled
            && (cfg.resource_show_cpu || want_core_matrix || want_cpu_pulse || res_expanded);
        let want_gpu = cfg.resource_widget_enabled
            && (res_expanded
                || (cfg.resource_show_gpu && !want_core_matrix && !want_cpu_pulse));
        let want_ram = cfg.resource_widget_enabled
            && (res_expanded
                || (cfg.resource_show_ram && !want_core_matrix && !want_cpu_pulse));
        let want_net = cfg.network_widget_enabled
            && (net_expanded || cfg.network_show_download || cfg.network_show_upload);

        let weather_changed = if cfg.weather_widget_enabled && self.weather_service.poll(cfg) {
            self.snapshot.weather = self.weather_service.snapshot();
            true
        } else {
            false
        };

        let battery_changed = if cfg.battery_widget_enabled {
            let is_batt_exp = expanded_widget == Some(WidgetKind::Battery);
            self.battery_service
                .poll_if_due(is_batt_exp && self.snapshot.battery.devices.is_empty(), is_batt_exp);
            if let Some(next_batt) = self
                .battery_service
                .snapshot_if_changed(self.snapshot.battery.revision)
            {
                self.snapshot.battery = next_batt;
                true
            } else {
                false
            }
        } else {
            false
        };

        let calendar_changed = if cfg.calendar_widget_enabled {
            if let Some(next_cal) = self.calendar_service.poll(cfg) {
                self.snapshot.calendar = next_cal;
                true
            } else {
                false
            }
        } else {
            false
        };

        let clock_changed = if cfg.clock_widget_enabled {
            let expanded_on_clock = expanded_widget == Some(WidgetKind::Clock);
            if self.clock_service.poll(
                &cfg.clock_world_cities,
                &cfg.clock_default_city,
                &cfg.clock_alarms,
                cfg.clock_style,
                cfg.clock_pomo_focus_min,
                cfg.clock_pomo_short_break_min,
                cfg.clock_pomo_long_break_min,
                cfg.clock_pomo_auto_next,
                cfg.clock_alarm_sound,
                expanded_on_clock,
                self.clock_active_tab,
            ) {
                self.snapshot.clock = self.clock_service.snapshot().clone();
                true
            } else {
                false
            }
        } else {
            false
        };

        let ai_changed = if cfg.ai_quota_widget_enabled || expanded_widget == Some(WidgetKind::AiQuota) {
            if let Some(next_ai) = self
                .ai_service
                .poll_snapshot(true, cfg.ai_quota_refresh_secs as u64)
            {
                self.snapshot.ai_quota = next_ai;
                true
            } else {
                false
            }
        } else {
            false
        };

        if !want_cpu && !want_gpu && !want_ram && !want_net {
            self.last_sample_at = None;
            self.prev_cpu = None;
            self.prev_cores_len = 0;
            self.clear_gpu_runtime(None);
            self.prev_net = None;
            self.primed = false;
            return weather_changed || battery_changed || calendar_changed || clock_changed || ai_changed;
        }

        let now = Instant::now();
        let gpu_id_changed = !self.active_gpu_id.eq_ignore_ascii_case(&cfg.resource_gpu_id);
        let gpu_reprobe_due =
            !self.gpu_probed && self.gpu_retry_after.is_none_or(|t| now >= t);
        if want_gpu && (gpu_id_changed || gpu_reprobe_due) {
            self.clear_gpu_runtime(None);
            if let Some(resolved) = probe_gpu_target(&mut self.dxgi_factory, &cfg.resource_gpu_id) {
                self.gpu_luid = Some((resolved.luid, resolved.node_count));
                self.gpu_adapter3 = resolved.adapter3;
                self.snapshot.gpu_short_name = resolved.short_name;
                self.gpu_probed = true;
            } else {
                self.snapshot.gpu_short_name.clear();
                self.gpu_retry_after = Some(now + GPU_REPROBE_BACKOFF);
            }
            self.active_gpu_id.clone_from(&cfg.resource_gpu_id);
            self.snapshot.gpu_percent = 0.0;
            self.snapshot.gpu_peak_percent = 0.0;
            self.snapshot.gpu_history = [0.0; CPU_PULSE_POINTS];
            self.snapshot.vram_used_gb = 0.0;
            self.snapshot.vram_total_gb = 0.0;
            self.last_sample_at = None;
            self.primed = false;
        }

        let interval_ms = if self.primed { 1000 } else { 250 };
        if let Some(last) = self.last_sample_at {
            if now.duration_since(last).as_millis() < interval_ms {
                return weather_changed || battery_changed || calendar_changed || clock_changed || ai_changed;
            }
        }

        let first_tick = self.last_sample_at.is_none();
        self.last_sample_at = Some(now);
        if !first_tick {
            self.primed = true;
        }

        let prev_cpu_i = self.snapshot.cpu_percent.round() as u8;
        let prev_gpu_i = self.snapshot.gpu_percent.round() as u8;
        let prev_ram_i = self.snapshot.ram_percent.round() as u8;
        let prev_dl_k = speed_cache_key(self.snapshot.rx_bps);
        let prev_ul_k = speed_cache_key(self.snapshot.tx_bps);
        let prev_hist_len = self.snapshot.cpu_history_len;

        let mut sampled_cpu = false;
        if want_cpu {
            if let Some((idle, kernel, user)) = read_system_times() {
                if let Some((pi, pk, pu)) = self.prev_cpu {
                    let di = idle.saturating_sub(pi);
                    let dk = kernel.saturating_sub(pk);
                    let du = user.saturating_sub(pu);
                    let total = dk.saturating_add(du);
                    if total > 0 {
                        let busy = total.saturating_sub(di);
                        let raw = ((busy as f64 / total as f64) * 100.0).clamp(0.0, 100.0) as f32;
                        self.snapshot.cpu_percent = raw;
                        if raw > self.snapshot.cpu_peak_percent {
                            self.snapshot.cpu_peak_percent = raw;
                        }
                        sampled_cpu = true;
                    }
                }
                self.prev_cpu = Some((idle, kernel, user));
            }
        } else {
            self.prev_cpu = None;
        }

        if want_core_matrix {
            self.sample_per_core_loads();
        } else {
            self.prev_cores_len = 0;
        }

        let sampled_gpu = if want_gpu {
            let updated = self.sample_gpu_utilization(now);
            if self.snapshot.gpu_percent > self.snapshot.gpu_peak_percent {
                self.snapshot.gpu_peak_percent = self.snapshot.gpu_percent;
            }
            if res_expanded {
                if let Some(ref adapter3) = self.gpu_adapter3 {
                    let mut info = DXGI_QUERY_VIDEO_MEMORY_INFO::default();
                    if unsafe {
                        adapter3
                            .QueryVideoMemoryInfo(0, DXGI_MEMORY_SEGMENT_GROUP_LOCAL, &mut info)
                            .is_ok()
                    } {
                        const GB: f64 = 1024.0 * 1024.0 * 1024.0;
                        self.snapshot.vram_used_gb = (info.CurrentUsage as f64 / GB) as f32;
                        self.snapshot.vram_total_gb = (info.Budget as f64 / GB) as f32;
                    } else {
                        self.snapshot.vram_used_gb = 0.0;
                        self.snapshot.vram_total_gb = 0.0;
                    }
                }
            }
            updated
        } else {
            self.clear_gpu_runtime(None);
            false
        };

        let mut sampled_ram = false;
        if want_ram {
            if let Some((pct, used_gb, total_gb)) = read_memory_details() {
                self.snapshot.ram_percent = pct;
                if pct > self.snapshot.ram_peak_percent {
                    self.snapshot.ram_peak_percent = pct;
                }
                self.snapshot.ram_used_gb = used_gb;
                self.snapshot.ram_total_gb = total_gb;
                sampled_ram = true;
            }
        }

        if sampled_cpu || sampled_gpu || (sampled_ram && ((!want_cpu && !want_gpu) || self.primed)) {
            self.push_resource_history(self.snapshot.cpu_percent / 100.0);
        }

        if want_net {
            if let Some((rx_total, tx_total, link_label, iface_count)) = read_network_counters() {
                self.snapshot.net_link_label = link_label;
                self.snapshot.net_active_ifaces = iface_count;
                if let Some((prx, ptx, prev_at)) = self.prev_net {
                    let dt = now.duration_since(prev_at).as_secs_f64();
                    if dt > 0.05 {
                        let drx = rx_total.saturating_sub(prx);
                        let dtx = tx_total.saturating_sub(ptx);
                        let rx_bps = drx as f64 / dt;
                        let tx_bps = dtx as f64 / dt;
                        self.snapshot.rx_bps = rx_bps;
                        self.snapshot.tx_bps = tx_bps;
                        self.snapshot.session_rx_bytes =
                            self.snapshot.session_rx_bytes.saturating_add(drx);
                        self.snapshot.session_tx_bytes =
                            self.snapshot.session_tx_bytes.saturating_add(dtx);
                        if rx_bps > self.snapshot.peak_rx_bps {
                            self.snapshot.peak_rx_bps = rx_bps;
                        }
                        if tx_bps > self.snapshot.peak_tx_bps {
                            self.snapshot.peak_tx_bps = tx_bps;
                        }
                        self.push_net_history(speed_log_norm(rx_bps), speed_log_norm(tx_bps));
                    }
                } else {
                    self.snapshot.rx_bps = 0.0;
                    self.snapshot.tx_bps = 0.0;
                }
                self.prev_net = Some((rx_total, tx_total, now));
            }
        } else {
            self.prev_net = None;
        }

        weather_changed
            || res_expanded
            || net_expanded
            || first_tick
            || want_core_matrix
            || want_cpu_pulse
            || prev_cpu_i != (self.snapshot.cpu_percent.round() as u8)
            || prev_gpu_i != (self.snapshot.gpu_percent.round() as u8)
            || prev_ram_i != (self.snapshot.ram_percent.round() as u8)
            || prev_dl_k != speed_cache_key(self.snapshot.rx_bps)
            || prev_ul_k != speed_cache_key(self.snapshot.tx_bps)
            || prev_hist_len != self.snapshot.cpu_history_len
    }

    fn push_resource_history(&mut self, frac: f32) {
        let v = frac.clamp(0.0, 1.0);
        let g = (self.snapshot.gpu_percent / 100.0).clamp(0.0, 1.0);
        let r = (self.snapshot.ram_percent / 100.0).clamp(0.0, 1.0);
        if self.snapshot.cpu_history_len < CPU_PULSE_POINTS {
            let idx = self.snapshot.cpu_history_len;
            self.snapshot.cpu_history[idx] = v;
            self.snapshot.gpu_history[idx] = g;
            self.snapshot.ram_history[idx] = r;
            self.snapshot.cpu_history_len += 1;
        } else {
            self.snapshot.cpu_history.copy_within(1..CPU_PULSE_POINTS, 0);
            self.snapshot.gpu_history.copy_within(1..CPU_PULSE_POINTS, 0);
            self.snapshot.ram_history.copy_within(1..CPU_PULSE_POINTS, 0);
            self.snapshot.cpu_history[CPU_PULSE_POINTS - 1] = v;
            self.snapshot.gpu_history[CPU_PULSE_POINTS - 1] = g;
            self.snapshot.ram_history[CPU_PULSE_POINTS - 1] = r;
        }
    }

    fn push_net_history(&mut self, rx_norm: f32, tx_norm: f32) {
        let r = rx_norm.clamp(0.0, 1.0);
        let t = tx_norm.clamp(0.0, 1.0);
        if self.snapshot.net_history_len < CPU_PULSE_POINTS {
            let idx = self.snapshot.net_history_len;
            self.snapshot.rx_history[idx] = r;
            self.snapshot.tx_history[idx] = t;
            self.snapshot.net_history_len += 1;
        } else {
            self.snapshot.rx_history.copy_within(1..CPU_PULSE_POINTS, 0);
            self.snapshot.tx_history.copy_within(1..CPU_PULSE_POINTS, 0);
            self.snapshot.rx_history[CPU_PULSE_POINTS - 1] = r;
            self.snapshot.tx_history[CPU_PULSE_POINTS - 1] = t;
        }
    }

    fn sample_per_core_loads(&mut self) {
        let mut cur = [(0i64, 0i64, 0i64); 64];
        let n = read_per_core_times(&mut cur);
        if n == 0 {
            return;
        }
        self.snapshot.logical_cores = n;
        if self.prev_cores_len == n {
            let bars = n.min(CORE_MATRIX_MAX_BARS).max(1);
            let mut sums = [0.0f32; CORE_MATRIX_MAX_BARS];
            let mut counts = [0u32; CORE_MATRIX_MAX_BARS];
            for i in 0..n {
                let (pi, pk, pu) = self.prev_cores[i];
                let (ci, ck, cu) = cur[i];
                let di = (ci - pi).max(0) as u64;
                let dk = (ck - pk).max(0) as u64;
                let du = (cu - pu).max(0) as u64;
                let total = dk.saturating_add(du);
                let load = if total > 0 {
                    (total.saturating_sub(di) as f64 / total as f64).clamp(0.0, 1.0) as f32
                } else {
                    0.0
                };
                let bucket = (i * bars) / n;
                sums[bucket] += load;
                counts[bucket] += 1;
            }
            for b in 0..bars {
                self.snapshot.core_loads[b] = if counts[b] > 0 {
                    (sums[b] / counts[b] as f32).clamp(0.0, 1.0)
                } else {
                    0.0
                };
            }
            self.snapshot.core_bar_count = bars;
        } else {
            self.snapshot.core_bar_count = n.min(CORE_MATRIX_MAX_BARS).max(1);
        }
        self.prev_cores[..n].copy_from_slice(&cur[..n]);
        self.prev_cores_len = n;
    }

    fn clear_gpu_runtime(&mut self, retry_after: Option<Instant>) {
        self.gpu_adapter3 = None;
        self.gpu_luid = None;
        self.gpu_probed = false;
        self.gpu_retry_after = retry_after;
        self.gpu_fail_streak = 0;
        self.prev_gpu_nodes_len = 0;
        self.prev_gpu_valid_mask = 0;
        self.prev_gpu_at = None;
        if retry_after.is_some() {
            // 退避重试期间清空过期读数，避免界面残留旧 GPU/VRAM 数值
            self.snapshot.gpu_percent = 0.0;
            self.snapshot.vram_used_gb = 0.0;
            self.snapshot.vram_total_gb = 0.0;
        }
    }

    fn sample_gpu_utilization(&mut self, now: Instant) -> bool {
        let Some((luid, node_count)) = self.gpu_luid else {
            return false;
        };
        let mut cur_nodes = [0i64; 64];
        let (count, valid_mask) = read_gpu_node_running_times(luid, node_count, &mut cur_nodes);
        if count == 0 || valid_mask == 0 {
            self.gpu_fail_streak = self.gpu_fail_streak.saturating_add(1);
            if self.gpu_fail_streak >= 3 {
                self.clear_gpu_runtime(Some(now + GPU_REPROBE_BACKOFF));
            }
            return false;
        }
        self.gpu_fail_streak = 0;
        let mut updated = false;
        if let Some(prev_at) = self.prev_gpu_at {
            let dt_100ns = now.duration_since(prev_at).as_secs_f64() * 10_000_000.0;
            if self.prev_gpu_nodes_len == count {
                if let Some(util) = compute_gpu_utilization(
                    &self.prev_gpu_nodes,
                    self.prev_gpu_valid_mask,
                    &cur_nodes,
                    valid_mask,
                    count,
                    dt_100ns,
                ) {
                    self.snapshot.gpu_percent = util;
                    updated = true;
                }
            }
        }
        self.prev_gpu_nodes[..count].copy_from_slice(&cur_nodes[..count]);
        self.prev_gpu_nodes_len = count;
        self.prev_gpu_valid_mask = valid_mask;
        self.prev_gpu_at = Some(now);
        updated
    }
}

#[inline]
fn filetime_to_u64(ft: FILETIME) -> u64 {
    ((ft.dwHighDateTime as u64) << 32) | (ft.dwLowDateTime as u64)
}

fn read_system_times() -> Option<(u64, u64, u64)> {
    let mut idle = FILETIME::default();
    let mut kernel = FILETIME::default();
    let mut user = FILETIME::default();
    unsafe {
        GetSystemTimes(Some(&mut idle), Some(&mut kernel), Some(&mut user)).ok()?;
    }
    Some((
        filetime_to_u64(idle),
        filetime_to_u64(kernel),
        filetime_to_u64(user),
    ))
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct SystemProcessorPerformanceInformation {
    idle_time: i64,
    kernel_time: i64,
    user_time: i64,
    dpc_time: i64,
    interrupt_time: i64,
    interrupt_count: u32,
    _pad: u32,
}

#[link(name = "ntdll")]
extern "system" {
    fn NtQuerySystemInformation(
        system_information_class: u32,
        system_information: *mut std::ffi::c_void,
        system_information_length: u32,
        return_length: *mut u32,
    ) -> i32;
}

fn read_per_core_times(out: &mut [(i64, i64, i64); 64]) -> usize {
    const SYSTEM_PROCESSOR_PERFORMANCE_INFORMATION: u32 = 8;
    let mut buf = [SystemProcessorPerformanceInformation::default(); 64];
    let mut ret_len = 0u32;
    let status = unsafe {
        NtQuerySystemInformation(
            SYSTEM_PROCESSOR_PERFORMANCE_INFORMATION,
            buf.as_mut_ptr().cast(),
            std::mem::size_of_val(&buf) as u32,
            &mut ret_len,
        )
    };
    if status < 0 || ret_len == 0 {
        return 0;
    }
    let count = (ret_len as usize / std::mem::size_of::<SystemProcessorPerformanceInformation>())
        .min(64);
    for i in 0..count {
        out[i] = (buf[i].idle_time, buf[i].kernel_time, buf[i].user_time);
    }
    count
}

#[repr(C)]
struct D3dkmtQueryStatistics {
    query_type: u32,
    adapter_luid: LUID,
    h_process: usize,
    query_result: [u8; 776],
    query_param: [u32; 8],
}

impl Default for D3dkmtQueryStatistics {
    fn default() -> Self {
        Self {
            query_type: 0,
            adapter_luid: LUID::default(),
            h_process: 0,
            query_result: [0u8; 776],
            query_param: [0u32; 8],
        }
    }
}

#[repr(C)]
struct D3dkmtOpenAdapterFromLuid {
    adapter_luid: LUID,
    h_adapter: u32,
}

#[repr(C)]
struct D3dkmtCloseAdapter {
    h_adapter: u32,
}

#[repr(C)]
struct D3dkmtQueryAdapterInfo {
    h_adapter: u32,
    query_type: u32,
    p_private_driver_data: *mut std::ffi::c_void,
    private_driver_data_size: u32,
}

#[link(name = "gdi32")]
extern "system" {
    fn D3DKMTQueryStatistics(stats: *mut D3dkmtQueryStatistics) -> i32;
    fn D3DKMTOpenAdapterFromLuid(data: *mut D3dkmtOpenAdapterFromLuid) -> i32;
    fn D3DKMTCloseAdapter(data: *const D3dkmtCloseAdapter) -> i32;
    fn D3DKMTQueryAdapterInfo(data: *mut D3dkmtQueryAdapterInfo) -> i32;
}

#[derive(Debug, Clone, Copy, Default)]
struct WddmAdapterType {
    render_supported: bool,
    software_device: bool,
    hybrid_discrete: bool,
    hybrid_integrated: bool,
    indirect_display: bool,
    paravirtualized: bool,
    compute_only: bool,
}

impl WddmAdapterType {
    fn from_bits(bits: u32) -> Self {
        Self {
            render_supported: (bits & (1 << 0)) != 0,
            software_device: (bits & (1 << 2)) != 0,
            hybrid_discrete: (bits & (1 << 4)) != 0,
            hybrid_integrated: (bits & (1 << 5)) != 0,
            indirect_display: (bits & (1 << 6)) != 0,
            paravirtualized: (bits & (1 << 7)) != 0,
            compute_only: (bits & (1 << 11)) != 0,
        }
    }

    fn is_excluded_virtual_or_non_render(self) -> bool {
        self.software_device
            || self.indirect_display
            || (!self.render_supported && !self.compute_only)
    }
}

fn query_wddm_adapter_type(luid: LUID) -> Option<WddmAdapterType> {
    const KMTQAITYPE_ADAPTERTYPE: u32 = 15;
    let mut open = D3dkmtOpenAdapterFromLuid {
        adapter_luid: luid,
        h_adapter: 0,
    };
    let st_open = unsafe { D3DKMTOpenAdapterFromLuid(&mut open) };
    if st_open != 0 || open.h_adapter == 0 {
        return None;
    }

    let mut bits = 0u32;
    let mut query = D3dkmtQueryAdapterInfo {
        h_adapter: open.h_adapter,
        query_type: KMTQAITYPE_ADAPTERTYPE,
        p_private_driver_data: (&mut bits as *mut u32).cast(),
        private_driver_data_size: std::mem::size_of::<u32>() as u32,
    };
    let st_query = unsafe { D3DKMTQueryAdapterInfo(&mut query) };

    let close = D3dkmtCloseAdapter {
        h_adapter: open.h_adapter,
    };
    unsafe {
        let _ = D3DKMTCloseAdapter(&close);
    }

    if st_query == 0 {
        Some(WddmAdapterType::from_bits(bits))
    } else {
        None
    }
}

pub const GPU_AUTO_LABEL: &str = "自动（最高性能显卡）";
const GPU_REPROBE_BACKOFF: Duration = Duration::from_secs(5);

fn compute_gpu_utilization(
    prev_nodes: &[i64; 64],
    prev_valid_mask: u64,
    cur_nodes: &[i64; 64],
    cur_valid_mask: u64,
    count: usize,
    dt_100ns: f64,
) -> Option<f32> {
    if dt_100ns <= 500_000.0 {
        return None;
    }
    let both_valid = prev_valid_mask & cur_valid_mask;
    if both_valid == 0 {
        return None;
    }
    let mut max_util = 0.0f64;
    for i in 0..count.min(64) {
        if (both_valid & (1u64 << i)) == 0 {
            continue;
        }
        let delta = cur_nodes[i].wrapping_sub(prev_nodes[i]).max(0) as f64;
        let util = (delta / dt_100ns) * 100.0;
        if util > max_util {
            max_util = util;
        }
    }
    Some(max_util.clamp(0.0, 100.0) as f32)
}

fn clamp_wddm_node_count(node_count: u32) -> Option<u32> {
    if node_count > 0 && node_count <= 512 {
        Some(node_count.min(64))
    } else {
        None
    }
}

#[derive(Debug, Clone)]
struct RawGpuAdapter {
    vendor_id: u32,
    device_id: u32,
    subsys_id: u32,
    revision: u32,
    description: String,
    luid: LUID,
    dedicated_video_memory: usize,
    node_count: u32,
    high_perf_rank: Option<u32>,
    hybrid_discrete: bool,
    hybrid_integrated: bool,
}

#[derive(Debug, Clone)]
struct GpuAdapterInfo {
    id: String,
    name: String,
    luid: LUID,
    dedicated_video_memory: usize,
    node_count: u32,
    high_perf_rank: Option<u32>,
    hybrid_discrete: bool,
    hybrid_integrated: bool,
}

struct ResolvedGpu {
    luid: LUID,
    node_count: u32,
    adapter3: Option<IDXGIAdapter3>,
    short_name: String,
}

fn gpu_perf_sort_key(gpu: &GpuAdapterInfo) -> (bool, bool, bool, u32, usize, u32) {
    const DISCRETE_VRAM_THRESHOLD: usize = 1024 * 1024 * 1024;
    let below_1gib = gpu.dedicated_video_memory < DISCRETE_VRAM_THRESHOLD;
    (
        !gpu.hybrid_discrete,
        gpu.hybrid_integrated,
        below_1gib,
        gpu.high_perf_rank.unwrap_or(u32::MAX),
        usize::MAX - gpu.dedicated_video_memory,
        u32::MAX - gpu.node_count,
    )
}

fn build_sorted_gpu_adapters(raw: impl IntoIterator<Item = RawGpuAdapter>) -> Vec<GpuAdapterInfo> {
    let iter = raw.into_iter();
    let mut sig_counts: Vec<((u32, u32, u32, u32), usize)> = Vec::new();
    let mut out: Vec<GpuAdapterInfo> = Vec::with_capacity(iter.size_hint().0);

    for item in iter {
        let sig = (item.vendor_id, item.device_id, item.subsys_id, item.revision);
        let ordinal = if let Some((_, count)) = sig_counts.iter_mut().find(|(k, _)| *k == sig) {
            let cur = *count;
            *count += 1;
            cur
        } else {
            sig_counts.push((sig, 1));
            0
        };
        let id = format!(
            "{:04x}:{:04x}:{:08x}:{:02x}#{}",
            item.vendor_id, item.device_id, item.subsys_id, item.revision, ordinal
        );
        let base_name = {
            let trimmed = item.description.trim();
            if trimmed.is_empty() {
                format!("GPU {:04X}:{:04X}", item.vendor_id, item.device_id)
            } else if trimmed.len() == item.description.len() {
                item.description
            } else {
                trimmed.to_string()
            }
        };
        out.push(GpuAdapterInfo {
            id,
            name: base_name,
            luid: item.luid,
            dedicated_video_memory: item.dedicated_video_memory,
            node_count: item.node_count,
            high_perf_rank: item.high_perf_rank,
            hybrid_discrete: item.hybrid_discrete,
            hybrid_integrated: item.hybrid_integrated,
        });
    }

    out.sort_by_key(gpu_perf_sort_key);

    // 对同名显卡做原地补发编号（仅在检测到重名时才分配），并避开与既有原始名称（如 "GPU (1)"）发生碰撞
    for i in 0..out.len() {
        if !out[(i + 1)..].iter().any(|g| g.name == out[i].name) {
            continue;
        }
        let base = out[i].name.clone();
        let mut next_seq = 1usize;
        for idx in i..out.len() {
            if out[idx].name != base {
                continue;
            }
            loop {
                let candidate = format!("{base} ({next_seq})");
                next_seq += 1;
                if !out.iter().enumerate().any(|(k, g)| k != idx && g.name == candidate) {
                    out[idx].name = candidate;
                    break;
                }
            }
        }
    }

    out
}

fn resolve_gpu_target<'a>(gpus: &'a [GpuAdapterInfo], selected_id: &str) -> Option<&'a GpuAdapterInfo> {
    if !selected_id.is_empty() {
        if let Some(hit) = gpus
            .iter()
            .find(|g| g.id.eq_ignore_ascii_case(selected_id))
        {
            return Some(hit);
        }
    }
    gpus.first()
}

fn format_gpu_dropdown_choices(gpus: &[GpuAdapterInfo]) -> Vec<(String, String)> {
    let mut choices = Vec::with_capacity(gpus.len() + 1);
    choices.push((String::new(), GPU_AUTO_LABEL.to_string()));
    for gpu in gpus {
        choices.push((gpu.id.clone(), gpu.name.clone()));
    }
    choices
}

fn query_wddm_adapter_node_count(luid: LUID) -> Option<u32> {
    const D3DKMT_QUERYSTATISTICS_ADAPTER: u32 = 0;
    let mut stats = D3dkmtQueryStatistics {
        query_type: D3DKMT_QUERYSTATISTICS_ADAPTER,
        adapter_luid: luid,
        ..Default::default()
    };
    let status = unsafe { D3DKMTQueryStatistics(&mut stats) };
    if status != 0 {
        return None;
    }
    let node_count = u32::from_ne_bytes(stats.query_result[4..8].try_into().unwrap());
    clamp_wddm_node_count(node_count)
}

fn is_software_or_basic_adapter(vendor_id: u32, device_id: u32, flags: u32) -> bool {
    (flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32) != 0
        || (vendor_id == 0x1414 && device_id == 0x008C)
}

fn shorten_gpu_name(raw: &str) -> String {
    let s = raw
        .trim()
        .trim_start_matches("NVIDIA ")
        .trim_start_matches("GeForce ")
        .trim_start_matches("AMD ")
        .trim_start_matches("Radeon ")
        .trim_start_matches("Intel(R) ")
        .trim_start_matches("Intel ")
        .trim();
    if s.chars().count() > 14 {
        s.chars().take(14).collect()
    } else {
        s.to_string()
    }
}

fn enumerate_hardware_gpus(factory: &mut IDXGIFactory2) -> Vec<GpuAdapterInfo> {
    if !unsafe { factory.IsCurrent() }.as_bool() {
        if let Ok(fresh) = unsafe { windows::Win32::Graphics::Dxgi::CreateDXGIFactory1::<IDXGIFactory2>() } {
            *factory = fresh;
        }
    }
    let mut high_perf_ranks: Vec<((i32, u32), u32)> = Vec::new();
    if let Ok(factory6) = factory.cast::<IDXGIFactory6>() {
        unsafe {
            let mut idx = 0u32;
            let mut rank = 0u32;
            while let Ok(adapter) = factory6
                .EnumAdapterByGpuPreference::<IDXGIAdapter1>(
                    idx,
                    DXGI_GPU_PREFERENCE_HIGH_PERFORMANCE,
                )
            {
                idx += 1;
                let Ok(desc) = adapter.GetDesc1() else {
                    continue;
                };
                if is_software_or_basic_adapter(desc.VendorId, desc.DeviceId, desc.Flags) {
                    continue;
                }
                let key = (desc.AdapterLuid.HighPart, desc.AdapterLuid.LowPart);
                if !high_perf_ranks.iter().any(|(k, _)| *k == key) {
                    high_perf_ranks.push((key, rank));
                    rank += 1;
                }
            }
        }
    }

    let mut raw: Vec<(RawGpuAdapter, bool)> = Vec::new();
    unsafe {
        let mut idx = 0u32;
        while let Ok(adapter) = factory.EnumAdapters1(idx) {
            idx += 1;
            let Ok(desc) = adapter.GetDesc1() else {
                continue;
            };
            if is_software_or_basic_adapter(desc.VendorId, desc.DeviceId, desc.Flags) {
                continue;
            }
            let key = (desc.AdapterLuid.HighPart, desc.AdapterLuid.LowPart);
            if raw
                .iter()
                .any(|(a, _)| (a.luid.HighPart, a.luid.LowPart) == key)
            {
                continue;
            }
            let adapter_type = query_wddm_adapter_type(desc.AdapterLuid);
            if adapter_type.is_some_and(WddmAdapterType::is_excluded_virtual_or_non_render) {
                continue;
            }
            let Some(node_count) = query_wddm_adapter_node_count(desc.AdapterLuid) else {
                continue;
            };
            let high_perf_rank = high_perf_ranks
                .iter()
                .find(|(k, _)| *k == key)
                .map(|(_, r)| *r);
            let is_paravirt = adapter_type.is_some_and(|t| t.paravirtualized);
            raw.push((
                RawGpuAdapter {
                    vendor_id: desc.VendorId,
                    device_id: desc.DeviceId,
                    subsys_id: desc.SubSysId,
                    revision: desc.Revision,
                    description: crate::gfx::utf16_z_to_string(&desc.Description),
                    luid: desc.AdapterLuid,
                    dedicated_video_memory: desc.DedicatedVideoMemory,
                    node_count,
                    high_perf_rank,
                    hybrid_discrete: adapter_type.is_some_and(|t| t.hybrid_discrete),
                    hybrid_integrated: adapter_type.is_some_and(|t| t.hybrid_integrated),
                },
                is_paravirt,
            ));
        }
    }

    if raw.iter().any(|(_, pv)| !*pv) {
        raw.retain(|(_, pv)| !*pv);
    }
    build_sorted_gpu_adapters(raw.into_iter().map(|(item, _)| item))
}

fn find_adapter3_by_luid(factory: &IDXGIFactory2, luid: LUID) -> Option<IDXGIAdapter3> {
    if let Ok(f4) = factory.cast::<IDXGIFactory4>() {
        if let Ok(a3) = unsafe { f4.EnumAdapterByLuid::<IDXGIAdapter3>(luid) } {
            return Some(a3);
        }
    }
    // IDXGIFactory4 不可用时退回 EnumAdapters1 按 LUID 匹配
    unsafe {
        let mut idx = 0u32;
        while let Ok(adapter) = factory.EnumAdapters1(idx) {
            idx += 1;
            if let Ok(desc) = adapter.GetDesc1() {
                if desc.AdapterLuid.HighPart == luid.HighPart
                    && desc.AdapterLuid.LowPart == luid.LowPart
                {
                    return adapter.cast::<IDXGIAdapter3>().ok();
                }
            }
        }
    }
    None
}

fn probe_gpu_target(factory: &mut IDXGIFactory2, selected_id: &str) -> Option<ResolvedGpu> {
    let gpus = enumerate_hardware_gpus(factory);
    let target = resolve_gpu_target(&gpus, selected_id)?;
    let adapter3 = find_adapter3_by_luid(factory, target.luid);
    Some(ResolvedGpu {
        luid: target.luid,
        node_count: target.node_count,
        adapter3,
        short_name: shorten_gpu_name(&target.name),
    })
}

pub fn gpu_dropdown_choices(factory: &mut IDXGIFactory2) -> Vec<(String, String)> {
    let gpus = enumerate_hardware_gpus(factory);
    format_gpu_dropdown_choices(&gpus)
}

fn read_gpu_node_running_times(luid: LUID, node_count: u32, out: &mut [i64; 64]) -> (usize, u64) {
    const D3DKMT_QUERYSTATISTICS_NODE: u32 = 5;
    let count = node_count.min(64) as usize;
    let mut valid_mask = 0u64;
    for node_id in 0..count {
        // 每节点独立零初始化，避免休眠或异常节点残留前一节点的 RunningTime
        let mut stats = D3dkmtQueryStatistics {
            query_type: D3DKMT_QUERYSTATISTICS_NODE,
            adapter_luid: luid,
            ..Default::default()
        };
        stats.query_param[0] = node_id as u32;
        let status = unsafe { D3DKMTQueryStatistics(&mut stats) };
        if status == 0 {
            valid_mask |= 1u64 << node_id;
            out[node_id] = i64::from_ne_bytes(stats.query_result[0..8].try_into().unwrap());
        } else {
            out[node_id] = 0;
        }
    }
    if valid_mask == 0 {
        (0, 0)
    } else {
        (count, valid_mask)
    }
}

fn read_memory_details() -> Option<(f32, f32, f32)> {
    let mut ms = MEMORYSTATUSEX {
        dwLength: std::mem::size_of::<MEMORYSTATUSEX>() as u32,
        ..Default::default()
    };
    unsafe {
        GlobalMemoryStatusEx(&mut ms).ok()?;
    }
    const GB: f64 = 1024.0 * 1024.0 * 1024.0;
    if ms.ullTotalPhys > 0 {
        let used = ms.ullTotalPhys.saturating_sub(ms.ullAvailPhys);
        let pct = ((used as f64 / ms.ullTotalPhys as f64) * 100.0).clamp(0.0, 100.0) as f32;
        Some((pct, (used as f64 / GB) as f32, (ms.ullTotalPhys as f64 / GB) as f32))
    } else {
        Some(((ms.dwMemoryLoad as f32).clamp(0.0, 100.0), 0.0, 0.0))
    }
}

fn read_network_counters() -> Option<(u64, u64, &'static str, u32)> {
    const IF_OPER_STATUS_UP: i32 = 1;
    const IF_TYPE_ETHERNET_CSMACD: u32 = 6;
    const IF_TYPE_SOFTWARE_LOOPBACK: u32 = 24;
    const IF_TYPE_IEEE80211: u32 = 71;
    const IF_TYPE_TUNNEL: u32 = 131;
    const NDIS_MEDIUM_NATIVE_802_11: i32 = 9;

    unsafe {
        let mut table_ptr: *mut MIB_IF_TABLE2 = std::ptr::null_mut();
        if GetIfTable2(&mut table_ptr).is_err() || table_ptr.is_null() {
            return None;
        }
        let num = (*table_ptr).NumEntries as usize;
        let rows = std::slice::from_raw_parts((*table_ptr).Table.as_ptr(), num);

        let mut hw_rx = 0u64;
        let mut hw_tx = 0u64;
        let mut hw_count = 0u32;

        let mut fb_rx = 0u64;
        let mut fb_tx = 0u64;
        let mut fb_count = 0u32;

        let mut has_wifi = false;
        let mut has_eth = false;

        for row in rows {
            if row.OperStatus.0 != IF_OPER_STATUS_UP {
                continue;
            }
            if row.Type == IF_TYPE_SOFTWARE_LOOPBACK || row.Type == IF_TYPE_TUNNEL {
                continue;
            }
            let flags = row.InterfaceAndOperStatusFlags._bitfield;
            let is_hardware = (flags & 0x01) != 0;
            let is_filter = (flags & 0x02) != 0;
            if is_filter {
                continue;
            }
            if row.Type == IF_TYPE_IEEE80211
                || row.PhysicalMediumType.0 == NDIS_MEDIUM_NATIVE_802_11
            {
                has_wifi = true;
            } else if row.Type == IF_TYPE_ETHERNET_CSMACD {
                has_eth = true;
            }
            if is_hardware {
                hw_rx = hw_rx.saturating_add(row.InOctets);
                hw_tx = hw_tx.saturating_add(row.OutOctets);
                hw_count += 1;
            } else {
                fb_rx = fb_rx.saturating_add(row.InOctets);
                fb_tx = fb_tx.saturating_add(row.OutOctets);
                fb_count += 1;
            }
        }

        FreeMibTable(table_ptr.cast());

        let link = if hw_count == 0 && fb_count == 0 {
            "离线"
        } else if has_wifi {
            "Wi-Fi"
        } else if has_eth {
            "有线网络"
        } else {
            "在线"
        };

        if hw_count > 0 {
            Some((hw_rx, hw_tx, link, hw_count))
        } else if fb_count > 0 {
            Some((fb_rx, fb_tx, link, fb_count))
        } else {
            Some((0, 0, link, 0))
        }
    }
}

fn split_speed_num_unit(bps: f64) -> (String, &'static str) {
    let v = bps.max(0.0);
    if v < 1024.0 {
        (format!("{:.0}", v.round()), "B/s")
    } else if v < 1024.0 * 1024.0 {
        let kb = v / 1024.0;
        let s = if kb < 10.0 {
            format!("{:.1}", kb)
        } else {
            format!("{:.0}", kb.round())
        };
        (s, "KB/s")
    } else if v < 1024.0 * 1024.0 * 1024.0 {
        let mb = v / (1024.0 * 1024.0);
        let s = if mb < 10.0 {
            format!("{:.2}", mb)
        } else if mb < 100.0 {
            format!("{:.1}", mb)
        } else {
            format!("{:.0}", mb.round())
        };
        (s, "MB/s")
    } else {
        (format!("{:.2}", v / (1024.0 * 1024.0 * 1024.0)), "GB/s")
    }
}

pub fn format_bytes_total(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = 1024.0 * 1024.0;
    const GB: f64 = 1024.0 * 1024.0 * 1024.0;
    let b = bytes as f64;
    if b < KB {
        format!("{} B", bytes)
    } else if b < MB {
        format!("{:.1} KB", b / KB)
    } else if b < GB {
        format!("{:.1} MB", b / MB)
    } else {
        format!("{:.2} GB", b / GB)
    }
}

pub fn compute_widget_hit_rects(
    anim: WidgetAnimFrame,
    pill: Rect,
    standalone_centered: bool,
) -> [(WidgetKind, Rect); WidgetKind::COUNT] {
    let origin_x = if standalone_centered {
        pill.x + ((pill.w - anim.content_width) * 0.5).max(WIDGET_STRIP_RIGHT_PAD)
    } else {
        pill.x + pill.w - WIDGET_STRIP_RIGHT_PAD - anim.content_width
    };
    let mut out = [
        (WidgetKind::Resource, Rect::default()),
        (WidgetKind::Network, Rect::default()),
        (WidgetKind::Weather, Rect::default()),
        (WidgetKind::Clipboard, Rect::default()),
        (WidgetKind::Battery, Rect::default()),
        (WidgetKind::Calendar, Rect::default()),
        (WidgetKind::Clock, Rect::default()),
        (WidgetKind::AiQuota, Rect::default()),
        (WidgetKind::FileRelay, Rect::default()),
    ];
    let half_gap = WIDGET_ITEM_GAP * 0.5;
    for kind in WidgetKind::ALL {
        let i = kind.index();
        if anim.opacity[i] > 0.35 && anim.slot_w[i] > 8.0 {
            out[i] = (
                kind,
                Rect {
                    x: (origin_x + anim.slot_x[i] - half_gap).max(pill.x),
                    y: pill.y,
                    w: anim.slot_w[i] + WIDGET_ITEM_GAP,
                    h: pill.h,
                },
            );
        }
    }
    out
}

pub fn format_speed_compact(bps: f64) -> String {
    let bps = if bps.is_finite() && bps > 0.0 { bps } else { 0.0 };
    const KB: f64 = 1024.0;
    const MB: f64 = 1024.0 * 1024.0;
    const GB: f64 = 1024.0 * 1024.0 * 1024.0;

    if bps < KB {
        format!("{:.0}B", bps)
    } else if bps < 10.0 * KB {
        format!("{:.1}K", bps / KB)
    } else if bps < MB {
        format!("{:.0}K", bps / KB)
    } else if bps < 10.0 * MB {
        format!("{:.1}M", bps / MB)
    } else if bps < GB {
        format!("{:.0}M", bps / MB)
    } else {
        format!("{:.1}G", bps / GB)
    }
}

pub fn visible_widgets(cfg: &AppConfig) -> [Option<WidgetKind>; WidgetKind::COUNT] {
    visible_widgets_for_media(cfg, false)
}

pub fn visible_widgets_for_media(
    cfg: &AppConfig,
    media_playing: bool,
) -> [Option<WidgetKind>; WidgetKind::COUNT] {
    let mut out = [None; WidgetKind::COUNT];
    let mut idx = 0usize;
    for &kind in &cfg.widget_order {
        if is_widget_visible(cfg, kind)
            && !cfg.is_widget_hidden_for_media(kind, media_playing)
            && idx < out.len()
        {
            out[idx] = Some(kind);
            idx += 1;
        }
    }
    out
}

pub fn has_any_visible_widget(cfg: &AppConfig) -> bool {
    visible_widgets(cfg)[0].is_some()
}

pub fn has_any_visible_widget_for_media(cfg: &AppConfig, media_playing: bool) -> bool {
    visible_widgets_for_media(cfg, media_playing)[0].is_some()
}

pub fn is_widget_visible(cfg: &AppConfig, kind: WidgetKind) -> bool {
    match kind {
        WidgetKind::Resource => {
            cfg.resource_widget_enabled
                && (matches!(
                    cfg.resource_style,
                    ResourceWidgetStyle::CoreMatrix | ResourceWidgetStyle::CpuPulse
                ) || cfg.resource_show_cpu
                    || cfg.resource_show_gpu
                    || cfg.resource_show_ram)
        }
        WidgetKind::Network => {
            cfg.network_widget_enabled && (cfg.network_show_download || cfg.network_show_upload)
        }
        WidgetKind::Weather => cfg.weather_widget_enabled,
        WidgetKind::Clipboard => cfg.clipboard_widget_enabled,
        WidgetKind::Battery => cfg.battery_widget_enabled,
        WidgetKind::Calendar => cfg.calendar_widget_enabled,
        WidgetKind::Clock => cfg.clock_widget_enabled,
        WidgetKind::AiQuota => cfg.ai_quota_widget_enabled,
        WidgetKind::FileRelay => cfg.file_relay_widget_enabled,
    }
}

const WIDGET_ITEM_GAP: f32 = 4.0;
pub const WIDGET_STRIP_LEADING_GAP: f32 = 4.0;
pub const WIDGET_STRIP_RIGHT_PAD: f32 = 9.0;
const SINGLE_LINE_H: f32 = 17.0;
const SINGLE_LINE_OPTICAL_Y: f32 = -0.35;

#[inline]
fn single_line_y(cy: f32) -> f32 {
    cy - SINGLE_LINE_H * 0.5 + SINGLE_LINE_OPTICAL_Y
}

fn estimate_weather_text_width(text: &str) -> f32 {
    let mut w = 0.0f32;
    for ch in text.chars() {
        if ch.is_ascii() {
            w += match ch {
                ' ' | '.' | ':' => 3.5,
                '%' => 9.5,
                _ => 6.6,
            };
        } else if ch == '°' || ch == '·' {
            w += 4.6;
        } else {
            w += 11.6;
        }
    }
    w.max(20.0)
}

fn estimate_calendar_text_width(text: &str) -> f32 {
    let mut w = 0.0f32;
    for ch in text.chars() {
        if ch.is_ascii() {
            w += match ch {
                ' ' | '.' | ':' => 3.5,
                'm' | 'w' | 'M' | 'W' => 9.8,
                _ => 6.6,
            };
        } else if ch == '…' {
            w += 9.5;
        } else {
            w += 11.5;
        }
    }
    w
}

pub fn measure_widget_width(
    cfg: &AppConfig,
    kind: WidgetKind,
    weather: &WeatherData,
    clipboard: &ClipboardSnapshot,
    calendar: &CalendarSnapshot,
) -> f32 {
    match kind {
        WidgetKind::Resource => {
            if !cfg.resource_widget_enabled {
                return 0.0;
            }
            match cfg.resource_style {
                ResourceWidgetStyle::CoreMatrix => 92.0,
                ResourceWidgetStyle::CpuPulse => 82.0,
                _ => {
                    let count = (cfg.resource_show_cpu as usize)
                        + (cfg.resource_show_gpu as usize)
                        + (cfg.resource_show_ram as usize);
                    if count == 0 {
                        return 0.0;
                    }
                    let per_item = match cfg.resource_style {
                        ResourceWidgetStyle::Rings => 47.0,
                        ResourceWidgetStyle::Stacked => 32.0,
                        ResourceWidgetStyle::Bars => 53.0,
                        ResourceWidgetStyle::Compact => 40.5,
                        ResourceWidgetStyle::CoreMatrix | ResourceWidgetStyle::CpuPulse => 0.0,
                    };
                    let gap = if count > 1 {
                        3.5 * ((count - 1) as f32)
                    } else {
                        0.0
                    };
                    per_item * (count as f32) + gap
                }
            }
        }
        WidgetKind::Network => {
            if !cfg.network_widget_enabled {
                return 0.0;
            }
            let has_dl = cfg.network_show_download;
            let has_ul = cfg.network_show_upload;
            if !has_dl && !has_ul {
                return 0.0;
            }
            let single_rate = has_dl ^ has_ul;
            match cfg.network_style {
                NetworkWidgetStyle::Stacked => {
                    if single_rate {
                        48.0
                    } else {
                        43.0
                    }
                }
                NetworkWidgetStyle::Inline => {
                    if single_rate {
                        48.0
                    } else {
                        102.0
                    }
                }
                NetworkWidgetStyle::Meter => {
                    if single_rate {
                        59.0
                    } else {
                        54.0
                    }
                }
                NetworkWidgetStyle::Minimal => 48.0,
            }
        }
        WidgetKind::Weather => {
            if !cfg.weather_widget_enabled {
                return 0.0;
            }
            let text = weather.format_island_text(
                cfg.weather_primary_layout,
                cfg.weather_extra_metric,
            );
            let icon_w = if cfg.weather_primary_layout.shows_icon() {
                18.5
            } else {
                0.0
            };
            (icon_w + estimate_weather_text_width(&text) + 3.0).max(28.0)
        }
        WidgetKind::Clipboard => {
            if !cfg.clipboard_widget_enabled {
                return 0.0;
            }
            match cfg.clipboard_style {
                ClipboardWidgetStyle::MinimalBadge => {
                    if clipboard.total_count() >= 100 {
                        30.0
                    } else if clipboard.total_count() >= 10 {
                        26.0
                    } else {
                        22.0
                    }
                }
                ClipboardWidgetStyle::IconCount => {
                    if clipboard.total_count() >= 100 {
                        35.0
                    } else if clipboard.total_count() >= 10 {
                        30.0
                    } else {
                        25.0
                    }
                }
                ClipboardWidgetStyle::IconPreview => {
                    let prev = clipboard.latest_compact_preview();
                    let label = if prev.is_empty() { "空" } else { prev };
                    (16.5 + estimate_weather_text_width(label) + 3.0).clamp(28.0, 180.0)
                }
            }
        }
        WidgetKind::Battery => {
            if !cfg.battery_widget_enabled {
                return 0.0;
            }
            match cfg.battery_style {
                BatteryWidgetStyle::RingPercent => 50.0,
                BatteryWidgetStyle::CapsulePercent => 51.0,
                BatteryWidgetStyle::DualRings => 102.0,
            }
        }
        WidgetKind::Calendar => {
            if !cfg.calendar_widget_enabled {
                return 0.0;
            }
            let lbl = if calendar.compact_label.is_empty() {
                "无日程"
            } else {
                calendar.compact_label.as_str()
            };
            let title_w = estimate_calendar_text_width(lbl);
            if calendar.compact_suffix.is_empty() {
                (title_w + 6.0).clamp(38.0, 220.0)
            } else {
                let suf_w = estimate_calendar_text_width(&calendar.compact_suffix);
                (title_w + 5.0 + suf_w + 6.0).clamp(52.0, 220.0)
            }
        }
        WidgetKind::Clock => {
            if !cfg.clock_widget_enabled {
                return 0.0;
            }
            match cfg.clock_style {
                ClockWidgetStyle::WorldDual => 118.0,
                ClockWidgetStyle::Smart | ClockWidgetStyle::Compact => 58.0,
            }
        }
        WidgetKind::AiQuota => {
            if !cfg.ai_quota_widget_enabled {
                return 0.0;
            }
            match cfg.ai_quota_style {
                AiCompactStyle::TagDualRing => 82.0,
                AiCompactStyle::CompactRing => 56.0,
                AiCompactStyle::NamePercent => 92.0,
                AiCompactStyle::MinimalDot => 46.0,
            }
        }
        WidgetKind::FileRelay => {
            if !cfg.file_relay_widget_enabled {
                return 0.0;
            }
            match cfg.file_relay_style {
                FileRelayCompactStyle::IconCount => 46.0,
                FileRelayCompactStyle::IconOnly => 24.0,
            }
        }
    }
}

pub fn measure_widgets_content_width_from(
    cfg: &AppConfig,
    widths: &[f32; WidgetKind::COUNT],
) -> f32 {
    measure_widgets_content_width_for_media(cfg, widths, false)
}

pub fn measure_widgets_content_width_for_media(
    cfg: &AppConfig,
    widths: &[f32; WidgetKind::COUNT],
    media_playing: bool,
) -> f32 {
    let mut total = 0.0f32;
    let mut count = 0usize;
    for kind in visible_widgets_for_media(cfg, media_playing)
        .into_iter()
        .flatten()
    {
        let w = widths[kind.index()];
        if w > 0.0 {
            if count > 0 {
                total += WIDGET_ITEM_GAP;
            }
            total += w;
            count += 1;
        }
    }
    total
}

pub fn measure_widgets_extension_width_for_media(
    cfg: &AppConfig,
    widths: &[f32; WidgetKind::COUNT],
    media_playing: bool,
) -> f32 {
    let content = measure_widgets_content_width_for_media(cfg, widths, media_playing);
    if content <= 0.0 {
        0.0
    } else {
        WIDGET_STRIP_LEADING_GAP + content + WIDGET_STRIP_RIGHT_PAD
    }
}

pub fn measure_widgets_standalone_width_from(
    cfg: &AppConfig,
    widths: &[f32; WidgetKind::COUNT],
) -> f32 {
    let content = measure_widgets_content_width_from(cfg, widths);
    if content <= 0.0 {
        0.0
    } else {
        (content + WIDGET_STRIP_RIGHT_PAD * 2.0).max(80.0)
    }
}

pub fn measure_widgets_content_width(
    cfg: &AppConfig,
    weather: &WeatherData,
    clipboard: &ClipboardSnapshot,
    calendar: &CalendarSnapshot,
) -> f32 {
    let mut total = 0.0f32;
    let mut count = 0usize;
    for kind in visible_widgets(cfg).into_iter().flatten() {
        let w = measure_widget_width(cfg, kind, weather, clipboard, calendar);
        if w > 0.0 {
            if count > 0 {
                total += WIDGET_ITEM_GAP;
            }
            total += w;
            count += 1;
        }
    }
    total
}

pub fn measure_widgets_extension_width(
    cfg: &AppConfig,
    weather: &WeatherData,
    clipboard: &ClipboardSnapshot,
    calendar: &CalendarSnapshot,
) -> f32 {
    let content = measure_widgets_content_width(cfg, weather, clipboard, calendar);
    if content <= 0.0 {
        0.0
    } else {
        WIDGET_STRIP_LEADING_GAP + content + WIDGET_STRIP_RIGHT_PAD
    }
}

#[derive(Debug, Clone, Copy)]
pub struct WidgetAnimFrame {
    pub ext_width: f32,
    pub content_width: f32,
    pub slot_x: [f32; WidgetKind::COUNT],
    pub slot_w: [f32; WidgetKind::COUNT],
    pub opacity: [f32; WidgetKind::COUNT],
}

impl Default for WidgetAnimFrame {
    fn default() -> Self {
        Self {
            ext_width: 0.0,
            content_width: 0.0,
            slot_x: [0.0; WidgetKind::COUNT],
            slot_w: [0.0; WidgetKind::COUNT],
            opacity: [0.0; WidgetKind::COUNT],
        }
    }
}

pub struct WidgetAnimator {
    ext_spring: Spring,
    content_w_spring: Spring,
    slot_x_springs: [Spring; WidgetKind::COUNT],
    slot_w_springs: [Spring; WidgetKind::COUNT],
    opacity_springs: [Spring; WidgetKind::COUNT],
}

impl WidgetAnimator {
    pub fn new(cfg: &AppConfig, stiffness: f32, bounce: f32) -> Self {
        let def_w = WeatherData::default();
        let def_c = ClipboardSnapshot::default();
        let def_cal = CalendarSnapshot::default();
        let init_content = measure_widgets_content_width(cfg, &def_w, &def_c, &def_cal);
        let init_ext = measure_widgets_extension_width(cfg, &def_w, &def_c, &def_cal);
        let mut slot_x = [0.0f32; WidgetKind::COUNT];
        let mut slot_w = [0.0f32; WidgetKind::COUNT];
        let mut opacity = [0.0f32; WidgetKind::COUNT];

        let mut cursor = 0.0f32;
        let mut count = 0usize;
        for kind in visible_widgets(cfg).into_iter().flatten() {
            let w = measure_widget_width(cfg, kind, &def_w, &def_c, &def_cal);
            if w > 0.0 {
                if count > 0 {
                    cursor += WIDGET_ITEM_GAP;
                }
                let i = kind.index();
                slot_x[i] = cursor;
                slot_w[i] = w;
                opacity[i] = 1.0;
                cursor += w;
                count += 1;
            }
        }

        Self {
            ext_spring: Spring::new(init_ext, stiffness, bounce),
            content_w_spring: Spring::new(init_content, stiffness, bounce),
            slot_x_springs: std::array::from_fn(|i| Spring::new(slot_x[i], stiffness, bounce)),
            slot_w_springs: std::array::from_fn(|i| Spring::new(slot_w[i], stiffness, bounce)),
            opacity_springs: std::array::from_fn(|i| {
                Spring::new(opacity[i], stiffness * 1.05, 0.0)
            }),
        }
    }

    pub fn set_tuning(&mut self, stiffness: f32, bounce: f32) {
        self.ext_spring.set_tuning(stiffness, bounce);
        self.content_w_spring.set_tuning(stiffness, bounce);
        for s in &mut self.slot_x_springs {
            s.set_tuning(stiffness, bounce);
        }
        for s in &mut self.slot_w_springs {
            s.set_tuning(stiffness, bounce);
        }
        for s in &mut self.opacity_springs {
            s.set_tuning(stiffness * 1.05, 0.0);
        }
    }

    pub fn is_active(&self) -> bool {
        self.ext_spring.is_active(0.05)
            || self.content_w_spring.is_active(0.05)
            || self.slot_x_springs.iter().any(|s| s.is_active(0.05))
            || self.slot_w_springs.iter().any(|s| s.is_active(0.05))
            || self.opacity_springs.iter().any(|s| s.is_active(0.005))
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub fn update(
        &mut self,
        cfg: &AppConfig,
        weather: &WeatherData,
        clipboard: &ClipboardSnapshot,
        calendar: &CalendarSnapshot,
        side_mode: bool,
        standalone_mode: bool,
        dt: f32,
        motion_enabled: bool,
    ) -> (WidgetAnimFrame, bool) {
        let widths = std::array::from_fn(|i| {
            measure_widget_width(cfg, WidgetKind::ALL[i], weather, clipboard, calendar)
        });
        self.update_with_widths(cfg, &widths, side_mode, standalone_mode, false, dt, motion_enabled)
    }

    pub fn update_with_widths(
        &mut self,
        cfg: &AppConfig,
        widths: &[f32; WidgetKind::COUNT],
        side_mode: bool,
        standalone_mode: bool,
        media_playing: bool,
        dt: f32,
        motion_enabled: bool,
    ) -> (WidgetAnimFrame, bool) {
        let mut target_visible = [false; WidgetKind::COUNT];
        let mut target_x = [0.0f32; WidgetKind::COUNT];
        let mut target_w = [0.0f32; WidgetKind::COUNT];

        let mut cursor = 0.0f32;
        let mut count = 0usize;
        if !side_mode {
            for kind in visible_widgets_for_media(cfg, media_playing)
                .into_iter()
                .flatten()
            {
                let i = kind.index();
                let w = widths[i];
                if w > 0.0 {
                    if count > 0 {
                        cursor += WIDGET_ITEM_GAP;
                    }
                    target_visible[i] = true;
                    target_x[i] = cursor;
                    target_w[i] = w;
                    cursor += w;
                    count += 1;
                }
            }
        }

        let target_content = cursor;
        let target_ext = if side_mode || target_content <= 0.0 || standalone_mode {
            0.0
        } else {
            WIDGET_STRIP_LEADING_GAP + target_content + WIDGET_STRIP_RIGHT_PAD
        };

        self.ext_spring.set_target(target_ext);
        self.content_w_spring.set_target(target_content);

        for i in 0..WidgetKind::COUNT {
            if target_visible[i] {
                let was_hidden =
                    self.opacity_springs[i].value < 0.02 && self.opacity_springs[i].target < 0.5;
                self.slot_x_springs[i].set_target(target_x[i]);
                self.slot_w_springs[i].set_target(target_w[i]);
                if was_hidden {
                    self.slot_x_springs[i].snap_to_target();
                    self.slot_w_springs[i].snap_to_target();
                }
                self.opacity_springs[i].set_target(1.0);
            } else {
                self.opacity_springs[i].set_target(0.0);
            }
        }

        let mut active = false;
        if !motion_enabled {
            self.ext_spring.snap_to_target();
            self.content_w_spring.snap_to_target();
            for i in 0..WidgetKind::COUNT {
                self.slot_x_springs[i].snap_to_target();
                self.slot_w_springs[i].snap_to_target();
                self.opacity_springs[i].snap_to_target();
            }
        } else {
            active |= self.ext_spring.update(dt, 0.05);
            active |= self.content_w_spring.update(dt, 0.05);
            for i in 0..WidgetKind::COUNT {
                active |= self.slot_x_springs[i].update(dt, 0.05);
                active |= self.slot_w_springs[i].update(dt, 0.05);
                active |= self.opacity_springs[i].update(dt, 0.005);
            }
        }

        let frame = WidgetAnimFrame {
            ext_width: self.ext_spring.value.max(0.0),
            content_width: self.content_w_spring.value.max(0.0),
            slot_x: std::array::from_fn(|i| self.slot_x_springs[i].value),
            slot_w: std::array::from_fn(|i| self.slot_w_springs[i].value.max(0.0)),
            opacity: std::array::from_fn(|i| clamp01(self.opacity_springs[i].value)),
        };
        (frame, active)
    }
}

#[derive(Default)]
struct CachedArc {
    key: (u8, u32),
    geo: Option<ID2D1PathGeometry>,
}

impl CachedArc {
    fn get_or_build(
        &mut self,
        factory: &ID2D1Factory,
        pct_int: u8,
        r: f32,
    ) -> Option<&ID2D1PathGeometry> {
        if pct_int == 0 {
            return None;
        }
        let r_q = (r * 10.0).round() as u32;
        let key = (pct_int.min(99), r_q);
        if self.key != key || self.geo.is_none() {
            self.key = key;
            self.geo = build_arc_geometry(factory, r, key.0 as f32 / 100.0);
        }
        self.geo.as_ref()
    }
}

fn build_arc_geometry(factory: &ID2D1Factory, r: f32, frac: f32) -> Option<ID2D1PathGeometry> {
    let sweep = (frac.clamp(0.01, 0.995)) * std::f32::consts::TAU;
    let start = -FRAC_PI_2;
    let end = start + sweep;
    let p0 = D2D_POINT_2F {
        x: r * start.cos(),
        y: r * start.sin(),
    };
    let p1 = D2D_POINT_2F {
        x: r * end.cos(),
        y: r * end.sin(),
    };
    unsafe {
        let geo = factory.CreatePathGeometry().ok()?;
        let sink = geo.Open().ok()?;
        sink.BeginFigure(p0, D2D1_FIGURE_BEGIN_HOLLOW);
        sink.AddArc(&D2D1_ARC_SEGMENT {
            point: p1,
            size: D2D_SIZE_F {
                width: r,
                height: r,
            },
            rotationAngle: 0.0,
            sweepDirection: D2D1_SWEEP_DIRECTION_CLOCKWISE,
            arcSize: if sweep > std::f32::consts::PI {
                D2D1_ARC_SIZE_LARGE
            } else {
                D2D1_ARC_SIZE_SMALL
            },
        });
        sink.EndFigure(D2D1_FIGURE_END_OPEN);
        sink.Close().ok()?;
        Some(geo)
    }
}

#[derive(Default)]
struct CachedText {
    key: (u64, u32, u32, u8),
    layout: Option<IDWriteTextLayout>,
}

impl CachedText {
    #[allow(clippy::too_many_arguments)]
    fn draw(
        &mut self,
        gpu: &GpuContext,
        dc: &ID2D1DeviceContext5,
        brush: &ID2D1SolidColorBrush,
        fmt: &IDWriteTextFormat,
        fmt_tag: u8,
        val_key: u64,
        text_fn: impl FnOnce() -> String,
        rect: Rect,
        color: D2D1_COLOR_F,
    ) {
        let w_q = (rect.w.max(8.0) * 4.0).round() as u32;
        let h_q = (rect.h.max(8.0) * 4.0).round() as u32;
        let key = (val_key, w_q, h_q, fmt_tag ^ (crate::i18n::lang_code() << 6));
        if self.key != key || self.layout.is_none() {
            let s = text_fn();
            let s = crate::i18n::tr(&s);
            self.layout = crate::gfx::with_utf16(&s, |wide| unsafe {
                gpu.dwrite_factory
                    .CreateTextLayout(wide, fmt, rect.w.max(8.0), rect.h.max(8.0))
                    .ok()
            });
            self.key = key;
        }
        if let Some(ref layout) = self.layout {
            unsafe {
                brush.SetColor(&color);
                windows::Win32::Graphics::Direct2D::ID2D1RenderTarget::DrawTextLayout(
                    dc,
                    D2D_POINT_2F {
                        x: rect.x,
                        y: rect.y,
                    },
                    layout,
                    brush,
                    D2D1_DRAW_TEXT_OPTIONS_CLIP,
                );
            }
        }
    }
}

type WeatherSkyBrushKey = ([u8; 4], [u8; 4]);

pub struct WidgetRenderer {
    weather_svg: std::cell::RefCell<crate::gfx::svg::SvgIconCache>,
    d2d_factory: Option<ID2D1Factory>,
    dwrite_factory: windows::Win32::Graphics::DirectWrite::IDWriteFactory,
    fmt_single_lead: IDWriteTextFormat,
    fmt_single_trail: IDWriteTextFormat,
    fmt_dual_center: IDWriteTextFormat,
    fmt_dual_trail: IDWriteTextFormat,
    fmt_micro_label: IDWriteTextFormat,
    fmt_ring_initial: IDWriteTextFormat,
    fmt_exp_weather_hero: IDWriteTextFormat,
    fmt_exp_card_num: IDWriteTextFormat,
    fmt_exp_unit: IDWriteTextFormat,
    fmt_exp_hdr_bold: IDWriteTextFormat,
    fmt_exp_right_sub: IDWriteTextFormat,
    fmt_exp_tiny_center: IDWriteTextFormat,
    fmt_exp_tiny_scroll: IDWriteTextFormat,
    fmt_exp_tiny_left: IDWriteTextFormat,
    fmt_exp_sub: IDWriteTextFormat,
    fmt_exp_center: IDWriteTextFormat,
    fmt_exp_btn: IDWriteTextFormat,
    fmt_single_center: IDWriteTextFormat,
    fmt_clip_row: IDWriteTextFormat,
    fmt_clip_wrap: IDWriteTextFormat,
    fmt_clock_hero_center: IDWriteTextFormat,
    fmt_clock_ring_center: IDWriteTextFormat,
    fmt_clock_time_right: IDWriteTextFormat,
    fmt_clock_btn: IDWriteTextFormat,
    fmt_clock_chip: IDWriteTextFormat,
    round_stroke: Option<ID2D1StrokeStyle>,
    clip_thumbs: std::cell::RefCell<std::collections::HashMap<u64, ID2D1Bitmap1>>,
    file_relay_icons: std::cell::RefCell<std::collections::HashMap<String, Option<ID2D1Bitmap1>>>,
    /// 天氣特效平滑過渡與物理地表狀態機（積水／積雪／融化／蒸散／風勢慣性）。
    weather_vfx_tr: std::cell::Cell<crate::weather_vfx::WeatherTransition>,
    /// 电量展开卡片滚动与跑马灯状态缓存（单次借用、单行内释放避免重入）。
    battery_card: std::cell::RefCell<BatteryCardState>,
    /// D2D 天氣天空漸層快取（僅在無 GPU 背景層／省電模式下啟用，穩態 0 COM 重建）。
    weather_sky_brush: std::cell::RefCell<Option<(WeatherSkyBrushKey, ID2D1LinearGradientBrush)>>,
    /// 省電模式天空漸層色溫快取：(min_bucket, sr_min, ss_min, tz_key, sun_warm)。
    weather_sun_warm: std::cell::Cell<(i32, Option<u16>, Option<u16>, i32, f32)>,

    ring_arcs: [CachedArc; 3],
    txt_res_val: [CachedText; 3],
    txt_res_lbl: [CachedText; 3],
    txt_net_dl: CachedText,
    txt_net_ul: CachedText,
    txt_weather: CachedText,

    cache_bmp: Option<ID2D1Bitmap1>,
    cache_px_size: (u32, u32),
    cache_dip_size: (f32, f32),
    cache_key: u64,
    compact_w_cache: [(u64, f32); WidgetKind::COUNT],
}

impl WidgetRenderer {
    pub fn new(gpu: &GpuContext, dc: &ID2D1DeviceContext5) -> windows::core::Result<Self> {
        use windows::Win32::Graphics::DirectWrite::{
            DWRITE_PARAGRAPH_ALIGNMENT_CENTER, DWRITE_TEXT_ALIGNMENT_CENTER,
            DWRITE_TEXT_ALIGNMENT_LEADING, DWRITE_TEXT_ALIGNMENT_TRAILING,
        };
        let font = "Microsoft YaHei UI";
        let fmt_single_lead = gpu.create_text_format(
            font,
            11.5,
            DWRITE_FONT_WEIGHT_SEMI_BOLD,
            DWRITE_TEXT_ALIGNMENT_LEADING,
            DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
            false,
        )?;
        let fmt_single_trail = gpu.create_text_format(
            font,
            11.5,
            DWRITE_FONT_WEIGHT_SEMI_BOLD,
            DWRITE_TEXT_ALIGNMENT_TRAILING,
            DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
            false,
        )?;
        let fmt_dual_center = gpu.create_text_format(
            font,
            9.8,
            DWRITE_FONT_WEIGHT_SEMI_BOLD,
            DWRITE_TEXT_ALIGNMENT_CENTER,
            DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
            false,
        )?;
        let fmt_dual_trail = gpu.create_text_format(
            font,
            9.6,
            DWRITE_FONT_WEIGHT_SEMI_BOLD,
            DWRITE_TEXT_ALIGNMENT_TRAILING,
            DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
            false,
        )?;
        let fmt_micro_label = gpu.create_text_format(
            font,
            7.8,
            DWRITE_FONT_WEIGHT_BOLD,
            DWRITE_TEXT_ALIGNMENT_CENTER,
            DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
            false,
        )?;
        let fmt_ring_initial = gpu.create_text_format(
            font,
            8.2,
            DWRITE_FONT_WEIGHT_BOLD,
            DWRITE_TEXT_ALIGNMENT_CENTER,
            DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
            false,
        )?;
        let fmt_exp_weather_hero = gpu.create_text_format(
            font,
            32.0,
            DWRITE_FONT_WEIGHT_BOLD,
            DWRITE_TEXT_ALIGNMENT_LEADING,
            DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
            false,
        )?;
        let fmt_exp_card_num = gpu.create_text_format(
            font,
            21.5,
            DWRITE_FONT_WEIGHT_BOLD,
            DWRITE_TEXT_ALIGNMENT_LEADING,
            DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
            false,
        )?;
        let fmt_exp_unit = gpu.create_text_format(
            font,
            10.0,
            DWRITE_FONT_WEIGHT_SEMI_BOLD,
            DWRITE_TEXT_ALIGNMENT_LEADING,
            DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
            false,
        )?;
        let fmt_exp_hdr_bold = gpu.create_text_format(
            font,
            13.0,
            DWRITE_FONT_WEIGHT_BOLD,
            DWRITE_TEXT_ALIGNMENT_LEADING,
            DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
            true,
        )?;
        let fmt_exp_right_sub = gpu.create_text_format(
            font,
            10.6,
            DWRITE_FONT_WEIGHT_SEMI_BOLD,
            DWRITE_TEXT_ALIGNMENT_TRAILING,
            DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
            true,
        )?;
        let fmt_exp_tiny_center = gpu.create_text_format(
            font,
            10.2,
            DWRITE_FONT_WEIGHT_SEMI_BOLD,
            DWRITE_TEXT_ALIGNMENT_CENTER,
            DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
            true,
        )?;
        let fmt_exp_tiny_scroll = gpu.create_text_format(
            font,
            10.2,
            DWRITE_FONT_WEIGHT_SEMI_BOLD,
            DWRITE_TEXT_ALIGNMENT_LEADING,
            DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
            false,
        )?;
        let fmt_exp_tiny_left = gpu.create_text_format(
            font,
            10.5,
            DWRITE_FONT_WEIGHT_SEMI_BOLD,
            DWRITE_TEXT_ALIGNMENT_LEADING,
            DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
            true,
        )?;
        let fmt_exp_sub = gpu.create_text_format(
            font,
            11.0,
            DWRITE_FONT_WEIGHT_SEMI_BOLD,
            DWRITE_TEXT_ALIGNMENT_LEADING,
            DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
            true,
        )?;
        let fmt_exp_center = gpu.create_text_format(
            font,
            11.0,
            DWRITE_FONT_WEIGHT_SEMI_BOLD,
            DWRITE_TEXT_ALIGNMENT_CENTER,
            DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
            true,
        )?;
        let fmt_exp_btn = gpu.create_text_format(
            font,
            11.2,
            DWRITE_FONT_WEIGHT_SEMI_BOLD,
            DWRITE_TEXT_ALIGNMENT_CENTER,
            DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
            true,
        )?;
        let fmt_single_center = gpu.create_text_format(
            font,
            11.5,
            DWRITE_FONT_WEIGHT_SEMI_BOLD,
            DWRITE_TEXT_ALIGNMENT_CENTER,
            DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
            false,
        )?;
        let fmt_clip_row = gpu.create_text_format(
            font,
            11.5,
            DWRITE_FONT_WEIGHT_SEMI_BOLD,
            DWRITE_TEXT_ALIGNMENT_LEADING,
            DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
            true,
        )?;
        let fmt_clip_wrap = gpu.create_text_format(
            font,
            10.5,
            DWRITE_FONT_WEIGHT_SEMI_BOLD,
            DWRITE_TEXT_ALIGNMENT_LEADING,
            windows::Win32::Graphics::DirectWrite::DWRITE_PARAGRAPH_ALIGNMENT_NEAR,
            true,
        )?;
        unsafe {
            let _ = fmt_clip_wrap.SetWordWrapping(
                windows::Win32::Graphics::DirectWrite::DWRITE_WORD_WRAPPING_CHARACTER,
            );
        }
        let d2d_factory = unsafe { dc.GetFactory().ok() };
        let round_stroke = d2d_factory.as_ref().and_then(|factory| unsafe {
            let props = D2D1_STROKE_STYLE_PROPERTIES {
                startCap: D2D1_CAP_STYLE_ROUND,
                endCap: D2D1_CAP_STYLE_ROUND,
                lineJoin: D2D1_LINE_JOIN_ROUND,
                ..Default::default()
            };
            factory.CreateStrokeStyle(&props, None).ok()
        });

        Ok(Self {
            weather_svg: std::cell::RefCell::new(crate::gfx::svg::SvgIconCache::new()),
            d2d_factory,
            dwrite_factory: gpu.dwrite_factory.clone(),
            fmt_single_lead,
            fmt_single_trail,
            fmt_dual_center,
            fmt_dual_trail,
            fmt_micro_label,
            fmt_ring_initial,
            fmt_exp_weather_hero,
            fmt_exp_card_num,
            fmt_exp_unit,
            fmt_exp_hdr_bold,
            fmt_exp_right_sub,
            fmt_exp_tiny_center,
            fmt_exp_tiny_scroll,
            fmt_exp_tiny_left,
            fmt_exp_sub,
            fmt_exp_center,
            fmt_exp_btn,
            fmt_single_center,
            fmt_clip_row,
            fmt_clip_wrap,
            fmt_clock_hero_center: gpu.create_text_format(
                font,
                24.0,
                DWRITE_FONT_WEIGHT_BOLD,
                DWRITE_TEXT_ALIGNMENT_CENTER,
                DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
                false,
            )?,
            fmt_clock_ring_center: gpu.create_text_format(
                font,
                16.5,
                DWRITE_FONT_WEIGHT_BOLD,
                DWRITE_TEXT_ALIGNMENT_CENTER,
                DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
                false,
            )?,
            fmt_clock_time_right: gpu.create_text_format(
                font,
                14.0,
                DWRITE_FONT_WEIGHT_BOLD,
                DWRITE_TEXT_ALIGNMENT_TRAILING,
                DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
                false,
            )?,
            fmt_clock_btn: gpu.create_text_format(
                font,
                12.5,
                DWRITE_FONT_WEIGHT_SEMI_BOLD,
                DWRITE_TEXT_ALIGNMENT_CENTER,
                DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
                true,
            )?,
            fmt_clock_chip: gpu.create_text_format(
                font,
                10.7,
                DWRITE_FONT_WEIGHT_SEMI_BOLD,
                DWRITE_TEXT_ALIGNMENT_CENTER,
                DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
                true,
            )?,
            round_stroke,
            clip_thumbs: std::cell::RefCell::new(std::collections::HashMap::new()),
            file_relay_icons: std::cell::RefCell::new(std::collections::HashMap::new()),
            weather_vfx_tr: std::cell::Cell::new(crate::weather_vfx::WeatherTransition::new()),
            battery_card: std::cell::RefCell::new(BatteryCardState::default()),
            weather_sky_brush: std::cell::RefCell::new(None),
            weather_sun_warm: std::cell::Cell::new((i32::MIN, None, None, i32::MIN, 0.0)),
            ring_arcs: Default::default(),
            txt_res_val: Default::default(),
            txt_res_lbl: Default::default(),
            txt_net_dl: CachedText::default(),
            txt_net_ul: CachedText::default(),
            txt_weather: CachedText::default(),
            cache_bmp: None,
            cache_px_size: (0, 0),
            cache_dip_size: (0.0, 0.0),
            cache_key: 0,
            compact_w_cache: [(0, 0.0); WidgetKind::COUNT],
        })
    }

    pub fn battery_marquee_needed(&self) -> bool {
        self.battery_card.borrow().marquee_needed
    }

    pub fn battery_max_scroll(&self) -> usize {
        self.battery_card.borrow().max_scroll
    }

    pub fn sync_battery_card_marquee(&self, on_card: bool, motion_enabled: bool) {
        let mut st = self.battery_card.borrow_mut();
        if !on_card {
            st.reset();
        }
        st.marquee_enabled = on_card && motion_enabled;
        if !st.marquee_enabled {
            st.marquee_needed = false;
            st.marquee_origin = None;
        }
    }

    /// 每幀單次推進天氣轉場與地表物理狀態，確保 GPU 背景、D2D 與 GPU 前景讀取同幀快照。
    pub fn step_weather_vfx(&self, w: &WeatherData, dt: f32) -> (
        crate::weather_vfx::WeatherScene, crate::weather_vfx::WeatherScene, f32,
        crate::weather_vfx::WeatherSurfaceState, crate::weather_vfx::WeatherEnv,
    ) {
        let target = crate::weather_vfx::WeatherScene::from_data(w);
        let mut tr = self.weather_vfx_tr.get();
        let (f, to, b, s) = tr.update_with_dt(target, dt, w.prev_hour_scene, w.temp_c);
        self.weather_vfx_tr.set(tr);
        (f, to, b, s, crate::weather_vfx::WeatherEnv::from_weather(w))
    }

    pub fn weather_vfx_needs_high_fps(&self, w: &WeatherData) -> bool {
        self.weather_vfx_tr.get().needs_high_fps(crate::weather_vfx::WeatherScene::from_data(w))
    }

    pub fn reset_weather_vfx_transition(&self) {
        let mut tr = self.weather_vfx_tr.get();
        tr.reset_for_expand();
        self.weather_vfx_tr.set(tr);
        *self.weather_sky_brush.borrow_mut() = None;
    }

    pub fn measure_compact_widths(
        &mut self,
        cfg: &AppConfig,
        snap: &WidgetSnapshot,
    ) -> [f32; WidgetKind::COUNT] {
        let font_gen = crate::gfx::ui_font_generation() as u64;
        let mut out = [0.0f32; WidgetKind::COUNT];

        if is_widget_visible(cfg, WidgetKind::Resource) {
            out[WidgetKind::Resource.index()] = measure_widget_width(
                cfg,
                WidgetKind::Resource,
                &snap.weather,
                &snap.clipboard,
                &snap.calendar,
            );
        }

        if is_widget_visible(cfg, WidgetKind::Network) {
            let has_dl = cfg.network_show_download;
            let has_ul = cfg.network_show_upload;
            let single_rate = has_dl ^ has_ul;
            let rx_key = speed_cache_key(snap.rx_bps);
            let tx_key = speed_cache_key(snap.tx_bps);
            let mut key = font_gen.wrapping_mul(0x9E37_79B9_7F4A_7C15);
            key ^= ((cfg.network_style as u64) << 4) | ((has_dl as u64) << 1) | (has_ul as u64);
            key = key.wrapping_mul(0x100000001B3) ^ rx_key;
            key = key.wrapping_mul(0x100000001B3) ^ tx_key;
            let idx = WidgetKind::Network.index();
            if self.compact_w_cache[idx].0 == key {
                out[idx] = self.compact_w_cache[idx].1;
            } else {
                let single_fmt = &self.fmt_single_trail;
                let dual_fmt = &self.fmt_dual_trail;
                let w = match cfg.network_style {
                    NetworkWidgetStyle::Stacked => {
                        if single_rate {
                            let s = format_speed_compact(if has_dl { snap.rx_bps } else { snap.tx_bps });
                            (9.5 + self.measure_text_width(&s, single_fmt, 200.0).ceil() + 2.0).max(48.0)
                        } else {
                            let s1 = format_speed_compact(snap.tx_bps);
                            let s2 = format_speed_compact(snap.rx_bps);
                            let tw = self.measure_text_width(&s1, dual_fmt, 200.0)
                                .max(self.measure_text_width(&s2, dual_fmt, 200.0))
                                .ceil();
                            (8.5 + tw + 2.0).max(43.0)
                        }
                    }
                    NetworkWidgetStyle::Inline => {
                        if single_rate {
                            let s = format_speed_compact(if has_dl { snap.rx_bps } else { snap.tx_bps });
                            (9.5 + self.measure_text_width(&s, single_fmt, 200.0).ceil() + 2.0).max(48.0)
                        } else {
                            let s1 = format_speed_compact(snap.rx_bps);
                            let s2 = format_speed_compact(snap.tx_bps);
                            let half = self.measure_text_width(&s1, single_fmt, 200.0)
                                .max(self.measure_text_width(&s2, single_fmt, 200.0))
                                .ceil();
                            let side_w = (9.5 + half + 2.0).max(48.0);
                            side_w * 2.0 + 6.0
                        }
                    }
                    NetworkWidgetStyle::Meter => {
                        let base = if single_rate {
                            let s = format_speed_compact(if has_dl { snap.rx_bps } else { snap.tx_bps });
                            (9.5 + self.measure_text_width(&s, single_fmt, 200.0).ceil() + 2.0).max(47.5)
                        } else {
                            let s1 = format_speed_compact(snap.tx_bps);
                            let s2 = format_speed_compact(snap.rx_bps);
                            let tw = self.measure_text_width(&s1, dual_fmt, 200.0)
                                .max(self.measure_text_width(&s2, dual_fmt, 200.0))
                                .ceil();
                            (8.5 + tw + 2.0).max(42.5)
                        };
                        base + 11.5
                    }
                    NetworkWidgetStyle::Minimal => {
                        let show_up = has_ul && (!has_dl || snap.tx_bps > snap.rx_bps * 1.15);
                        let s = format_speed_compact(if show_up { snap.tx_bps } else { snap.rx_bps });
                        (9.5 + self.measure_text_width(&s, single_fmt, 200.0).ceil() + 2.0).max(48.0)
                    }
                };
                self.compact_w_cache[idx] = (key, w);
                out[idx] = w;
            }
        }

        if is_widget_visible(cfg, WidgetKind::Weather) {
            let text = snap
                .weather
                .format_island_text(cfg.weather_primary_layout, cfg.weather_extra_metric);
            let shows_icon = cfg.weather_primary_layout.shows_icon();
            let mut key = font_gen.wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ (shows_icon as u64);
            key = key.wrapping_mul(0x100000001B3) ^ fnv_str(&text);
            let idx = WidgetKind::Weather.index();
            if self.compact_w_cache[idx].0 == key {
                out[idx] = self.compact_w_cache[idx].1;
            } else {
                let icon_w = if shows_icon { 18.5 } else { 0.0 };
                let tw = self.measure_text_width(&text, &self.fmt_single_lead, 800.0).ceil();
                let w = (icon_w + tw + 3.0).max(28.0);
                self.compact_w_cache[idx] = (key, w);
                out[idx] = w;
            }
        }

        if is_widget_visible(cfg, WidgetKind::Clipboard) {
            let count = snap.clipboard.total_count();
            let prev = snap.clipboard.latest_compact_preview();
            let mut key = font_gen.wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ (cfg.clipboard_style as u64);
            key = key.wrapping_mul(0x100000001B3) ^ (count as u64);
            key = key.wrapping_mul(0x100000001B3) ^ fnv_str(prev);
            let idx = WidgetKind::Clipboard.index();
            if self.compact_w_cache[idx].0 == key {
                out[idx] = self.compact_w_cache[idx].1;
            } else {
                let w = match cfg.clipboard_style {
                    ClipboardWidgetStyle::MinimalBadge => {
                        let txt = if count > 0 { format!("{count}") } else { "—".to_string() };
                        let tw = self.measure_text_width(&txt, &self.fmt_single_center, 120.0).ceil();
                        (tw + 12.0).max(22.0)
                    }
                    ClipboardWidgetStyle::IconCount => {
                        let txt = format!("{count}");
                        let tw = self.measure_text_width(&txt, &self.fmt_single_lead, 120.0).ceil();
                        (16.5 + tw + 2.5).max(25.0)
                    }
                    ClipboardWidgetStyle::IconPreview => {
                        let label = if prev.is_empty() { "空" } else { prev };
                        let tw = self.measure_text_width(label, &self.fmt_clip_row, 200.0).ceil();
                        (16.5 + tw + 3.0).clamp(28.0, 180.0)
                    }
                };
                self.compact_w_cache[idx] = (key, w);
                out[idx] = w;
            }
        }

        if is_widget_visible(cfg, WidgetKind::Battery) {
            let (first, second) = snap.battery.top_two();
            let dual_active = cfg.battery_style == BatteryWidgetStyle::DualRings && second.is_some();
            let p1 = first.map(|d| d.percent).unwrap_or(255);
            let p2 = second.map(|d| d.percent).unwrap_or(255);
            let mut key = font_gen.wrapping_mul(0x9E37_79B9_7F4A_7C15)
                ^ ((cfg.battery_style as u64) << 16)
                ^ ((dual_active as u64) << 15)
                ^ ((p1 as u64) << 8)
                ^ (p2 as u64);
            key = key.wrapping_mul(0x100000001B3);
            let idx = WidgetKind::Battery.index();
            if self.compact_w_cache[idx].0 == key {
                out[idx] = self.compact_w_cache[idx].1;
            } else {
                let pct_w = |p: u8| {
                    let s = if p <= 100 { format!("{p}%") } else { "--".to_string() };
                    self.measure_text_width(&s, &self.fmt_single_lead, 80.0).ceil()
                };
                let w = match cfg.battery_style {
                    BatteryWidgetStyle::RingPercent => (20.5 + pct_w(p1) + 2.0).max(50.0),
                    BatteryWidgetStyle::CapsulePercent => (20.0 + pct_w(p1) + 2.0).max(51.0),
                    BatteryWidgetStyle::DualRings => {
                        if dual_active {
                            let one = (20.5 + pct_w(p1).max(pct_w(p2)) + 2.5).max(51.0);
                            one * 2.0
                        } else {
                            (20.5 + pct_w(p1) + 2.0).max(50.0)
                        }
                    }
                };
                self.compact_w_cache[idx] = (key, w);
                out[idx] = w;
            }
        }

        if is_widget_visible(cfg, WidgetKind::Calendar) {
            let lbl = if snap.calendar.compact_label.is_empty() {
                "无日程"
            } else {
                snap.calendar.compact_label.as_str()
            };
            let suf = snap.calendar.compact_suffix.as_str();
            let mut key = font_gen.wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ fnv_str(lbl);
            key = key.wrapping_mul(0x100000001B3) ^ fnv_str(suf);
            let idx = WidgetKind::Calendar.index();
            if self.compact_w_cache[idx].0 == key {
                out[idx] = self.compact_w_cache[idx].1;
            } else {
                let w = if suf.is_empty() {
                    let tw = self.measure_text_width(lbl, &self.fmt_single_center, 300.0).ceil();
                    (tw + 6.0).clamp(38.0, 220.0)
                } else {
                    let tw = self.measure_text_width(lbl, &self.fmt_clip_row, 300.0).ceil();
                    let sw = self.measure_text_width(suf, &self.fmt_single_lead, 120.0).ceil();
                    (tw + 5.0 + sw + 6.0).clamp(52.0, 220.0)
                };
                self.compact_w_cache[idx] = (key, w);
                out[idx] = w;
            }
        }

        if is_widget_visible(cfg, WidgetKind::Clock) {
            let ck = &snap.clock;
            let primary = if ck.compact_text.is_empty() {
                "本地 00:00"
            } else {
                ck.compact_text.as_str()
            };
            let secondary = ck.compact_secondary.as_str();
            let dual_sw = ck.compact_dual_sw.as_str();
            let mut key = font_gen.wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ fnv_str(primary);
            key = key.wrapping_mul(0x100000001B3) ^ fnv_str(secondary);
            key = key.wrapping_mul(0x100000001B3) ^ fnv_str(dual_sw);
            key = key.wrapping_mul(0x100000001B3) ^ (ck.compact_accent as u64);
            let idx = WidgetKind::Clock.index();
            if self.compact_w_cache[idx].0 == key {
                out[idx] = self.compact_w_cache[idx].1;
            } else {
                let p_w = self.measure_text_width(primary, &self.fmt_single_lead, 180.0).ceil();
                let w = if !dual_sw.is_empty() {
                    let sw_w = self.measure_text_width(dual_sw, &self.fmt_single_lead, 120.0).ceil();
                    (17.5 + p_w + 8.0 + 11.0 + sw_w + 5.0).clamp(96.0, 240.0)
                } else if ck.compact_accent == ClockCompactAccent::Neutral {
                    if secondary.is_empty() {
                        (4.0 + p_w + 5.0).clamp(52.0, 180.0)
                    } else {
                        let s_w = self.measure_text_width(secondary, &self.fmt_single_lead, 160.0).ceil();
                        (4.0 + p_w + 8.0 + s_w + 5.0).clamp(96.0, 250.0)
                    }
                } else {
                    let icon_w = if ck.compact_progress.is_some() { 17.5 } else { 13.0 };
                    (icon_w + p_w + 5.0).clamp(48.0, 180.0)
                };
                self.compact_w_cache[idx] = (key, w);
                out[idx] = w;
            }
        }

        if is_widget_visible(cfg, WidgetKind::AiQuota) {
            let now_epoch = current_unix_secs();
            let summary = snap.ai_quota.compact_summary(now_epoch);
            let (tag, pct_txt, eta_txt) = match &summary {
                Some(s) => match s.primary_pct {
                    Some(pct) => (s.kind.short_tag(), format!("{pct}%"), s.eta.as_str()),
                    None => (s.kind.short_tag(), s.eta.clone(), ""),
                },
                None => ("AGI", "扫描".to_string(), ""),
            };
            let mut key = font_gen.wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ (cfg.ai_quota_style as u64);
            key = key.wrapping_mul(0x100000001B3) ^ fnv_str(tag);
            key = key.wrapping_mul(0x100000001B3) ^ fnv_str(&pct_txt);
            key = key.wrapping_mul(0x100000001B3) ^ fnv_str(eta_txt);
            let idx = WidgetKind::AiQuota.index();
            if self.compact_w_cache[idx].0 == key {
                out[idx] = self.compact_w_cache[idx].1;
            } else {
                let w = match cfg.ai_quota_style {
                    AiCompactStyle::TagDualRing => {
                        let tag_w = self.measure_text_width(tag, &self.fmt_single_lead, 58.0).ceil();
                        let tw = self.measure_text_width(&pct_txt, &self.fmt_single_lead, 90.0).ceil();
                        (4.0 + tag_w + 4.0 + 15.5 + 3.5 + tw + 4.0).clamp(66.0, 168.0)
                    }
                    AiCompactStyle::CompactRing => {
                        let tw = self.measure_text_width(&pct_txt, &self.fmt_single_lead, 90.0).ceil();
                        (20.0 + tw + 4.0).clamp(46.0, 120.0)
                    }
                    AiCompactStyle::NamePercent => {
                        let line = if eta_txt.is_empty() {
                            format!("{tag} {pct_txt}")
                        } else {
                            format!("{tag} {pct_txt} {eta_txt}")
                        };
                        let tw = self.measure_text_width(&line, &self.fmt_single_lead, 180.0).ceil();
                        (6.0 + tw + 5.0).clamp(52.0, 186.0)
                    }
                    AiCompactStyle::MinimalDot => {
                        let tw = self.measure_text_width(&pct_txt, &self.fmt_single_lead, 80.0).ceil();
                        (13.0 + tw + 4.0).clamp(38.0, 108.0)
                    }
                };
                self.compact_w_cache[idx] = (key, w);
                out[idx] = w;
            }
        }

        if is_widget_visible(cfg, WidgetKind::FileRelay) {
            let count = snap.file_relay.items.len();
            let key = (font_gen.wrapping_mul(0x9E37_79B9_7F4A_7C15)
                ^ ((cfg.file_relay_style as u64) << 16)
                ^ (count as u64)
                ^ 0x517C_C1B7_2722_0A95)
                .max(1);
            let idx = WidgetKind::FileRelay.index();
            if self.compact_w_cache[idx].0 == key {
                out[idx] = self.compact_w_cache[idx].1;
            } else {
                let w = match cfg.file_relay_style {
                    FileRelayCompactStyle::IconCount => {
                        let txt = if count > 0 {
                            count.to_string()
                        } else {
                            "中转".to_string()
                        };
                        let tw = self.measure_text_width(&txt, &self.fmt_single_lead, 48.0).ceil();
                        (20.0 + tw + 5.0).clamp(36.0, 72.0)
                    }
                    FileRelayCompactStyle::IconOnly => 24.0,
                };
                self.compact_w_cache[idx] = (key, w);
                out[idx] = w;
            }
        }

        out
    }

    pub fn release_cache(&mut self) {
        self.cache_bmp = None;
        self.cache_px_size = (0, 0);
        self.cache_dip_size = (0.0, 0.0);
        self.cache_key = 0;
        self.weather_svg.borrow_mut().clear();
        *self.weather_sky_brush.borrow_mut() = None;
        self.clip_thumbs.borrow_mut().clear();
        let bc = self.battery_card.get_mut();
        bc.slots = Default::default();
        bc.tick = 0;
        for arc in &mut self.ring_arcs {
            arc.geo = None;
            arc.key = (0, 0);
        }
        for t in &mut self.txt_res_val {
            t.layout = None;
            t.key = (0, 0, 0, 0);
        }
        for t in &mut self.txt_res_lbl {
            t.layout = None;
            t.key = (0, 0, 0, 0);
        }
        self.txt_net_dl.layout = None;
        self.txt_net_dl.key = (0, 0, 0, 0);
        self.txt_net_ul.layout = None;
        self.txt_net_ul.key = (0, 0, 0, 0);
        self.txt_weather.layout = None;
        self.txt_weather.key = (0, 0, 0, 0);
    }

    pub fn release_clipboard_thumbs(&self) {
        self.clip_thumbs.borrow_mut().clear();
    }

    pub fn release_file_relay_icons(&self) {
        self.file_relay_icons.borrow_mut().clear();
    }

    #[allow(clippy::too_many_arguments)]
    pub fn prepare_cache(
        &mut self,
        gpu: &GpuContext,
        dc: &ID2D1DeviceContext5,
        brush: &ID2D1SolidColorBrush,
        cfg: &AppConfig,
        snap: &WidgetSnapshot,
        anim: WidgetAnimFrame,
        pill_h: f32,
        dpi: f32,
        visible: bool,
    ) {
        if !visible || pill_h < 18.0 || anim.content_width < 4.0 {
            if self.cache_bmp.is_some() {
                self.release_cache();
            }
            return;
        }

        let is_dark = cfg.is_dark_effective();
        let dip_w = (anim.content_width.ceil() + 4.0).clamp(16.0, 1200.0);
        let dip_h = pill_h.clamp(18.0, 48.0);
        let key = compute_widget_cache_key(cfg, snap, anim, is_dark, dip_w, dip_h, dpi);
        if self.cache_key == key && self.cache_bmp.is_some() {
            return;
        }

        let scale = dpi / 96.0;
        let req_px_w = ((dip_w * scale).ceil() as u32).clamp(16, 3072);
        let req_px_h = ((dip_h * scale).ceil() as u32).clamp(16, 256);
        let need_realloc = self.cache_bmp.is_none()
            || req_px_w > self.cache_px_size.0
            || req_px_h > self.cache_px_size.1
            || self.cache_px_size.0 > req_px_w.saturating_add(128)
            || self.cache_px_size.1 > req_px_h.saturating_add(64);
        if need_realloc {
            let alloc_w = ((req_px_w + 31) & !31).clamp(32, 3072);
            let alloc_h = ((req_px_h + 15) & !15).clamp(32, 256);
            self.cache_bmp = gpu.create_offscreen_bitmap(dc, alloc_w, alloc_h, dpi).ok();
            if self.cache_bmp.is_some() {
                self.cache_px_size = (alloc_w, alloc_h);
            } else {
                self.cache_px_size = (0, 0);
                self.cache_key = 0;
                return;
            }
        }

        let Some(bmp) = self.cache_bmp.clone() else {
            return;
        };

        unsafe {
            dc.SetTarget(&bmp);
            dc.BeginDraw();
            dc.SetAntialiasMode(D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
            dc.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_DEFAULT);
            dc.Clear(Some(&rgba(0.0, 0.0, 0.0, 0.0)));
        }

        for kind in WidgetKind::ALL {
            let i = kind.index();
            let item_alpha = anim.opacity[i];
            let w = anim.slot_w[i];
            if item_alpha <= 0.01 || w < 4.0 {
                continue;
            }
            let slot = Rect {
                x: 2.0 + anim.slot_x[i],
                y: 0.0,
                w,
                h: dip_h,
            };
            match kind {
                WidgetKind::Resource => {
                    self.draw_resource_widget(gpu, dc, brush, cfg, snap, slot, is_dark, item_alpha);
                }
                WidgetKind::Network => {
                    self.draw_network_widget(gpu, dc, brush, cfg, snap, slot, is_dark, item_alpha);
                }
                WidgetKind::Weather => {
                    self.draw_weather_widget(gpu, dc, brush, cfg, &snap.weather, slot, is_dark, item_alpha);
                }
                WidgetKind::Clipboard => {
                    self.draw_clipboard_widget(dc, brush, cfg, &snap.clipboard, slot, is_dark, item_alpha);
                }
                WidgetKind::Battery => {
                    self.draw_battery_widget(dc, brush, cfg, &snap.battery, slot, is_dark, item_alpha);
                }
                WidgetKind::Calendar => {
                    self.draw_calendar_widget(dc, brush, &snap.calendar, slot, is_dark, item_alpha);
                }
                WidgetKind::Clock => {
                    self.draw_clock_widget(dc, brush, &snap.clock, slot, is_dark, item_alpha);
                }
                WidgetKind::AiQuota => {
                    self.draw_ai_quota_widget(dc, brush, cfg, &snap.ai_quota, slot, is_dark, item_alpha);
                }
                WidgetKind::FileRelay => {
                    self.draw_file_relay_widget(dc, brush, cfg, &snap.file_relay, slot, is_dark, item_alpha);
                }
            }
        }

        let ok = unsafe { dc.EndDraw(None, None).is_ok() };
        if ok {
            self.cache_dip_size = (dip_w, dip_h);
            self.cache_key = key;
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn draw_expanded_card(
        &mut self,
        gpu: &GpuContext,
        dc: &ID2D1DeviceContext5,
        brush: &ID2D1SolidColorBrush,
        cfg: &AppConfig,
        kind: WidgetKind,
        snap: &WidgetSnapshot,
        pill: Rect,
        corner_r: f32,
        alpha: f32,
        anim_time: f32,
        skip_weather_sky_backdrop: bool,
        motion_enabled: bool,
        clip_filter: ClipboardFilter,
        clip_cat_slider_pos: f32,
        clip_cat_slider_alpha: f32,
        clip_scroll: usize,
        battery_scroll: usize,
        cal_view_mode: CalendarViewMode,
        cal_view_ym: (i32, u8),
        cal_selected_ymd: (i32, u8, u8),
        cal_scroll: usize,
        clip_hover: ClipboardHit,
        cal_hover: CalendarHit,
        clock_tab: ClockTab,
        clock_scroll: usize,
        clock_city_picker: bool,
        clock_city_region: WorldRegion,
        clock_alarm_editor: Option<&ClockAlarmEditor>,
        clock_hover: ClockHit,
        ai_hover: AiQuotaHit,
        file_relay_scroll: usize,
        file_relay_hover: FileRelayHit,
        clip_layout: &mut ClipboardCardLayout,
        cal_layout: &mut CalendarCardLayout,
        clock_layout: &mut ClockCardLayout,
        ai_layout: &mut AiQuotaCardLayout,
        file_relay_layout: &mut FileRelayCardLayout,
    ) {
        if alpha <= 0.01 || pill.w < 160.0 || pill.h < 90.0 {
            return;
        }
        let is_dark = cfg.is_dark_effective();
        match kind {
            WidgetKind::Weather => self.draw_expanded_weather(
                dc, brush, cfg, &snap.weather, pill, corner_r, is_dark, alpha, anim_time,
                skip_weather_sky_backdrop, motion_enabled, cfg.performance_mode,
            ),
            WidgetKind::Resource => {
                self.draw_expanded_resource(gpu, dc, brush, cfg, snap, pill, is_dark, alpha);
            }
            WidgetKind::Network => {
                self.draw_expanded_network(dc, brush, cfg, snap, pill, is_dark, alpha);
            }
            WidgetKind::Clipboard => {
                self.draw_expanded_clipboard(
                    dc,
                    brush,
                    cfg,
                    &snap.clipboard,
                    pill,
                    is_dark,
                    alpha,
                    clip_filter,
                    clip_cat_slider_pos,
                    clip_cat_slider_alpha,
                    clip_scroll,
                    clip_hover,
                    clip_layout,
                );
            }
            WidgetKind::Battery => {
                self.draw_expanded_battery(
                    dc,
                    brush,
                    cfg,
                    &snap.battery,
                    pill,
                    is_dark,
                    alpha,
                    battery_scroll,
                    anim_time,
                );
            }
            WidgetKind::Calendar => {
                self.draw_expanded_calendar(
                    dc,
                    brush,
                    cfg,
                    &snap.calendar,
                    pill,
                    is_dark,
                    alpha,
                    cal_view_mode,
                    cal_view_ym,
                    cal_selected_ymd,
                    cal_scroll,
                    cal_hover,
                    cal_layout,
                );
            }
            WidgetKind::Clock => {
                self.draw_expanded_clock(
                    dc,
                    brush,
                    cfg,
                    &snap.clock,
                    pill,
                    is_dark,
                    alpha,
                    clock_tab,
                    clock_scroll,
                    clock_city_picker,
                    clock_city_region,
                    clock_alarm_editor,
                    clock_hover,
                    clock_layout,
                );
            }
            WidgetKind::AiQuota => {
                self.draw_expanded_ai_quota(
                    dc,
                    brush,
                    cfg,
                    &snap.ai_quota,
                    pill,
                    is_dark,
                    alpha,
                    ai_hover,
                    ai_layout,
                );
            }
            WidgetKind::FileRelay => {
                self.draw_expanded_file_relay(
                    dc,
                    brush,
                    &snap.file_relay,
                    pill,
                    is_dark,
                    alpha,
                    file_relay_scroll,
                    file_relay_hover,
                    file_relay_layout,
                );
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_file_relay_widget(
        &self,
        dc: &ID2D1DeviceContext5,
        brush: &ID2D1SolidColorBrush,
        cfg: &AppConfig,
        relay: &FileRelaySnapshot,
        slot: Rect,
        is_dark: bool,
        alpha: f32,
    ) {
        let cy = slot.y + slot.h * 0.5;
        let accent_rgb: u32 = if is_dark { 0x38BDF8 } else { 0x0284C7 };
        let icon_rgb: u32 = if !relay.items.is_empty() || relay.drag_hovering {
            accent_rgb
        } else if is_dark {
            0xD4D9E2
        } else {
            0x363B45
        };
        let fg = primary_text_color(is_dark, alpha);
        let muted = secondary_text_color(is_dark, alpha);

        match cfg.file_relay_style {
            FileRelayCompactStyle::IconOnly => {
                let cx = slot.x + slot.w * 0.5;
                self.weather_svg.borrow_mut().draw(
                    dc,
                    crate::gfx::svg::IconKind::Folder,
                    cx,
                    cy,
                    13.5,
                    icon_rgb,
                    0.94 * alpha,
                );
                if !relay.items.is_empty() {
                    let dot = if is_dark {
                        rgba(0.22, 0.74, 0.97, 0.95 * alpha)
                    } else {
                        rgba(0.01, 0.52, 0.78, 0.95 * alpha)
                    };
                    unsafe {
                        brush.SetColor(&dot);
                        dc.FillEllipse(
                            &D2D1_ELLIPSE {
                                point: D2D_POINT_2F {
                                    x: cx + 6.5,
                                    y: cy - 5.0,
                                },
                                radiusX: 2.3,
                                radiusY: 2.3,
                            },
                            brush,
                        );
                    }
                }
            }
            FileRelayCompactStyle::IconCount => {
                self.weather_svg.borrow_mut().draw(
                    dc,
                    crate::gfx::svg::IconKind::Folder,
                    slot.x + 10.5,
                    cy,
                    13.5,
                    icon_rgb,
                    0.94 * alpha,
                );
                let label = if relay.items.is_empty() {
                    "中转".to_string()
                } else {
                    relay.items.len().to_string()
                };
                self.draw_direct_text(
                    dc,
                    &label,
                    &self.fmt_single_lead,
                    Rect {
                        x: slot.x + 20.0,
                        y: single_line_y(cy),
                        w: (slot.w - 22.0).max(16.0),
                        h: SINGLE_LINE_H,
                    },
                    brush,
                    if relay.items.is_empty() { muted } else { fg },
                );
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_expanded_file_relay(
        &self,
        dc: &ID2D1DeviceContext5,
        brush: &ID2D1SolidColorBrush,
        relay: &FileRelaySnapshot,
        pill: Rect,
        is_dark: bool,
        alpha: f32,
        scroll: usize,
        hover: FileRelayHit,
        layout: &mut FileRelayCardLayout,
    ) {
        layout.clear();
        let fg = primary_text_color(is_dark, alpha);
        let fg_muted = if is_dark {
            rgba(0.60, 0.64, 0.72, 0.74 * alpha)
        } else {
            rgba(0.42, 0.45, 0.52, 0.78 * alpha)
        };
        let accent = if is_dark {
            rgba(0.22, 0.74, 0.97, 0.96 * alpha)
        } else {
            rgba(0.01, 0.52, 0.78, 0.96 * alpha)
        };
        let row_hover_bg = if is_dark {
            rgba(1.0, 1.0, 1.0, 0.068 * alpha)
        } else {
            rgba(0.0, 0.0, 0.0, 0.055 * alpha)
        };
        let icon_btn_bg = if is_dark {
            rgba(1.0, 1.0, 1.0, 0.095 * alpha)
        } else {
            rgba(0.0, 0.0, 0.0, 0.075 * alpha)
        };
        let svg_primary_rgb: u32 = if is_dark { 0xFAFAFC } else { 0x14171C };
        let svg_sub_rgb: u32 = if is_dark { 0xC7CFD9 } else { 0x4D5466 };
        let svg_accent_rgb: u32 = if is_dark { 0x38BDF8 } else { 0x0284C7 };

        let pad_x = 16.0f32;
        let left = pill.x + pad_x;
        let right = pill.x + pill.w - pad_x;
        let body_w = (right - left).max(160.0);

        let icon_sz = 24.0f32;
        let icon_y = pill.y + 12.0;
        let mut right_cursor = pill.x + pill.w - 42.0;

        let draw_hdr_btn = |x_right: f32,
                            hit: FileRelayHit,
                            icon: crate::gfx::svg::IconKind,
                            accent_tint: bool,
                            layout: &mut FileRelayCardLayout| {
            let r = Rect {
                x: x_right - icon_sz,
                y: icon_y,
                w: icon_sz,
                h: icon_sz,
            };
            let is_hov = hover == hit;
            if is_hov || accent_tint {
                let bg = if accent_tint && !is_hov {
                    if is_dark {
                        rgba(0.22, 0.74, 0.97, 0.14 * alpha)
                    } else {
                        rgba(0.01, 0.52, 0.78, 0.12 * alpha)
                    }
                } else {
                    icon_btn_bg
                };
                unsafe {
                    brush.SetColor(&bg);
                    dc.FillEllipse(
                        &D2D1_ELLIPSE {
                            point: D2D_POINT_2F {
                                x: r.x + icon_sz * 0.5,
                                y: r.y + icon_sz * 0.5,
                            },
                            radiusX: icon_sz * 0.5,
                            radiusY: icon_sz * 0.5,
                        },
                        brush,
                    );
                }
            }
            self.weather_svg.borrow_mut().draw(
                dc,
                icon,
                r.x + icon_sz * 0.5,
                r.y + icon_sz * 0.5,
                13.0,
                if accent_tint {
                    svg_accent_rgb
                } else if is_hov {
                    svg_primary_rgb
                } else {
                    svg_sub_rgb
                },
                0.92 * alpha,
            );
            layout.push(hit, r);
            r.x
        };

        right_cursor = draw_hdr_btn(
            right_cursor,
            FileRelayHit::Collapse,
            crate::gfx::svg::IconKind::Collapse,
            false,
            layout,
        ) - 4.0;

        if !relay.items.is_empty() {
            right_cursor = draw_hdr_btn(
                right_cursor,
                FileRelayHit::ClearAll,
                crate::gfx::svg::IconKind::Close,
                false,
                layout,
            ) - 4.0;

            if relay.items.len() >= 2 {
                right_cursor = draw_hdr_btn(
                    right_cursor,
                    FileRelayHit::DragAll,
                    crate::gfx::svg::IconKind::Upload,
                    true,
                    layout,
                ) - 4.0;
            }
        }

        let hdr_max_w = (right_cursor - left - 6.0).max(80.0);
        let title_w = self.measure_text_width("文件中转站", &self.fmt_exp_hdr_bold, 110.0).ceil();
        // 预留 4dp 绘制余量，避免动画浮点坐标舍入或粗体外伸触发省略号闪烁
        self.draw_direct_text(
            dc,
            "文件中转站",
            &self.fmt_exp_hdr_bold,
            Rect {
                x: left,
                y: pill.y + 14.0,
                w: (title_w + 4.0).min(hdr_max_w),
                h: 20.0,
            },
            brush,
            fg,
        );

        let sub_x = left + title_w + 8.0;
        let sub_w = (left + hdr_max_w - sub_x).max(0.0);
        if sub_w >= 28.0 {
            let (sub_txt, sub_col) = if relay.drag_hovering {
                ("松开放入".to_string(), accent)
            } else if relay.items.is_empty() {
                ("拖入暂存".to_string(), fg_muted)
            } else {
                (
                    if crate::i18n::is_english() {
                format!("{} items · {}", relay.items.len(), relay.total_size_label)
            } else {
                format!("{} 项 · {}", relay.items.len(), relay.total_size_label)
            },
                    fg_muted,
                )
            };
            self.draw_direct_text(
                dc,
                &sub_txt,
                &self.fmt_exp_tiny_left,
                Rect {
                    x: sub_x,
                    y: pill.y + 17.5,
                    w: sub_w,
                    h: 15.0,
                },
                brush,
                sub_col,
            );
        }

        let body_top = pill.y + 42.0;
        let body_bottom = pill.y + pill.h - 14.0;
        let body_h = (body_bottom - body_top).max(40.0);

        if relay.items.is_empty() {
            let cx = left + body_w * 0.5;
            let cy = body_top + body_h * 0.5;
            self.weather_svg.borrow_mut().draw(
                dc,
                crate::gfx::svg::IconKind::Folder,
                cx,
                cy - 22.0,
                24.0,
                if relay.drag_hovering {
                    svg_accent_rgb
                } else {
                    svg_sub_rgb
                },
                0.88 * alpha,
            );
            let main_hint = if relay.drag_hovering {
                "松开即可放入中转站"
            } else {
                "将文件拖入灵动岛即可暂存"
            };
            self.draw_direct_text(
                dc,
                main_hint,
                &self.fmt_exp_center,
                Rect {
                    x: left + 12.0,
                    y: cy - 2.0,
                    w: body_w - 24.0,
                    h: 18.0,
                },
                brush,
                if relay.drag_hovering { accent } else { fg },
            );
            self.draw_direct_text(
                dc,
                "仅记录源路径 · 拖出时移动至新位置",
                &self.fmt_exp_tiny_center,
                Rect {
                    x: left + 12.0,
                    y: cy + 18.0,
                    w: body_w - 24.0,
                    h: 16.0,
                },
                brush,
                fg_muted,
            );
            return;
        }

        // Pure-flat 8-grid (4 columns x 2 rows) Windows Desktop icon layout — zero nested containers.
        const COLS: usize = 4;
        const ROWS: usize = 2;
        const PER_PAGE: usize = COLS * ROWS;
        let total_rows = (relay.items.len() + COLS - 1) / COLS;
        let max_scroll = total_rows.saturating_sub(ROWS);
        layout.max_scroll = max_scroll;
        let start_row = scroll.min(max_scroll);
        let start_idx = start_row * COLS;

        let col_gap = 6.0f32;
        let row_gap = 4.0f32;
        let cell_w = ((body_w - col_gap * (COLS as f32 - 1.0)) / COLS as f32).max(52.0);
        let cell_h = ((body_h - row_gap * (ROWS as f32 - 1.0)) / ROWS as f32).max(48.0);

        {
            let mut cache = self.file_relay_icons.borrow_mut();
            if cache.len() > 16 {
                cache.retain(|k, _| relay.items.iter().any(|it| it.icon_key == *k));
            }
        }

        for (slot_i, item) in relay.items.iter().enumerate().skip(start_idx).take(PER_PAGE) {
            let local = slot_i - start_idx;
            let col = local % COLS;
            let row = local / COLS;
            let cell_r = Rect {
                x: left + col as f32 * (cell_w + col_gap),
                y: body_top + row as f32 * (cell_h + row_gap),
                w: cell_w,
                h: cell_h,
            };
            let rm_r = Rect {
                x: cell_r.x + cell_r.w - 18.0,
                y: cell_r.y + 2.0,
                w: 16.0,
                h: 16.0,
            };
            let is_cell_hov = hover == FileRelayHit::DragItem(slot_i)
                || hover == FileRelayHit::RemoveItem(item.id);
            let is_rm_hov = hover == FileRelayHit::RemoveItem(item.id);

            if is_cell_hov {
                unsafe {
                    brush.SetColor(&row_hover_bg);
                    dc.FillRoundedRectangle(
                        &D2D1_ROUNDED_RECT {
                            rect: cell_r.d2d(),
                            radiusX: 8.0,
                            radiusY: 8.0,
                        },
                        brush,
                    );
                }
            }

            let icon_sz = 30.0f32;
            let icon_x = cell_r.x + (cell_r.w - icon_sz) * 0.5;
            let icon_y = cell_r.y + 4.0;
            let icon_dst = D2D_RECT_F {
                left: icon_x,
                top: icon_y,
                right: icon_x + icon_sz,
                bottom: icon_y + icon_sz,
            };

            let mut drew_native = false;
            {
                let mut cache = self.file_relay_icons.borrow_mut();
                let entry = cache.entry(item.icon_key.clone()).or_insert_with(|| {
                    let art = crate::file_relay::extract_file_icon(&item.path, item.is_dir)?;
                    art.upload(dc).ok()
                });
                if let Some(bmp) = entry.as_ref() {
                    unsafe {
                        ID2D1RenderTarget::DrawBitmap(
                            dc,
                            bmp,
                            Some(&icon_dst),
                            alpha,
                            D2D1_BITMAP_INTERPOLATION_MODE_LINEAR,
                            None,
                        );
                    }
                    drew_native = true;
                }
            }
            if !drew_native {
                self.weather_svg.borrow_mut().draw(
                    dc,
                    crate::gfx::svg::IconKind::Folder,
                    icon_x + icon_sz * 0.5,
                    icon_y + icon_sz * 0.5,
                    24.0,
                    svg_sub_rgb,
                    0.88 * alpha,
                );
            }

            self.draw_direct_text(
                dc,
                &item.name,
                &self.fmt_exp_tiny_center,
                Rect {
                    x: cell_r.x + 3.0,
                    y: icon_y + icon_sz + 3.0,
                    w: (cell_r.w - 6.0).max(24.0),
                    h: 16.0,
                },
                brush,
                fg,
            );

            if is_cell_hov {
                if is_rm_hov {
                    unsafe {
                        brush.SetColor(&icon_btn_bg);
                        dc.FillEllipse(
                            &D2D1_ELLIPSE {
                                point: D2D_POINT_2F {
                                    x: rm_r.x + 8.0,
                                    y: rm_r.y + 8.0,
                                },
                                radiusX: 8.0,
                                radiusY: 8.0,
                            },
                            brush,
                        );
                    }
                }
                self.weather_svg.borrow_mut().draw(
                    dc,
                    crate::gfx::svg::IconKind::Close,
                    rm_r.x + 8.0,
                    rm_r.y + 8.0,
                    9.5,
                    if is_rm_hov { svg_primary_rgb } else { svg_sub_rgb },
                    (if is_rm_hov { 0.95 } else { 0.72 }) * alpha,
                );
                layout.push(FileRelayHit::RemoveItem(item.id), rm_r);
            }
            layout.push(FileRelayHit::DragItem(slot_i), cell_r);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_ai_quota_widget(
        &self,
        dc: &ID2D1DeviceContext5,
        brush: &ID2D1SolidColorBrush,
        cfg: &AppConfig,
        ai: &AiQuotaSnapshot,
        slot: Rect,
        is_dark: bool,
        alpha: f32,
    ) {
        let now_epoch = current_unix_secs();
        let fg = primary_text_color(is_dark, alpha);
        let muted = secondary_text_color(is_dark, alpha);
        let track = if is_dark {
            rgba(1.0, 1.0, 1.0, 0.16 * alpha)
        } else {
            rgba(0.0, 0.0, 0.0, 0.14 * alpha)
        };
        let cy = slot.y + slot.h * 0.5;
        let summary = ai.compact_summary(now_epoch);

        let (kind_opt, pct_opt, tone, sec_pct_opt, sec_tone, eta) = match summary {
            Some(s) => (
                Some(s.kind),
                s.primary_pct,
                s.primary_tone,
                s.secondary_pct,
                s.secondary_tone,
                s.eta,
            ),
            None => (
                None,
                None,
                AiQuotaTone::Muted,
                None,
                AiQuotaTone::Muted,
                String::new(),
            ),
        };
        let (ar, ag, ab) = match (pct_opt, kind_opt) {
            (Some(_), _) if tone != AiQuotaTone::Ok => tone.rgb(is_dark),
            (_, Some(k)) => k.accent_rgb(is_dark),
            _ => AiQuotaTone::Muted.rgb(is_dark),
        };
        let accent = rgba(ar, ag, ab, alpha);
        let (ir, ig, ib) = match sec_pct_opt {
            Some(_) if sec_tone != AiQuotaTone::Ok => sec_tone.rgb(is_dark),
            Some(_) => {
                // Distinct inner ring hue when healthy: emerald for non-green platforms, sky for Codex
                if kind_opt == Some(crate::ai_monitor::AiPlatformKind::Codex) {
                    if is_dark { (0.220, 0.741, 0.973) } else { (0.008, 0.518, 0.780) }
                } else {
                    AiQuotaTone::Ok.rgb(is_dark)
                }
            }
            None => AiQuotaTone::Muted.rgb(is_dark),
        };
        let inner_accent = rgba(ir, ig, ib, alpha);
        let main_txt = match pct_opt {
            Some(p) => format!("{p}%"),
            None => {
                if !eta.is_empty() {
                    eta.clone()
                } else {
                    "扫描".to_string()
                }
            }
        };
        let tag = kind_opt.map(|k| k.short_tag()).unwrap_or("AGI");

        let draw_dual_ring = |cx: f32| {
            let outer_col = if pct_opt.is_some() {
                accent
            } else {
                rgba(ar, ag, ab, 0.50 * alpha)
            };
            self.draw_battery_ring(dc, brush, cx, cy, 6.8, 1.75, pct_opt.unwrap_or(100), track, outer_col);
            let inner_track = if is_dark {
                rgba(1.0, 1.0, 1.0, 0.12 * alpha)
            } else {
                rgba(0.0, 0.0, 0.0, 0.11 * alpha)
            };
            if let Some(sp) = sec_pct_opt {
                self.draw_battery_ring(dc, brush, cx, cy, 3.9, 1.55, sp, inner_track, inner_accent);
            } else {
                self.draw_battery_ring(dc, brush, cx, cy, 3.9, 1.55, 0, inner_track, inner_track);
            }
        };

        match cfg.ai_quota_style {
            AiCompactStyle::TagDualRing => {
                let mut cur_x = slot.x + 4.0;
                let tag_w = self.measure_text_width(tag, &self.fmt_single_lead, 58.0).ceil();
                self.draw_direct_text(
                    dc,
                    tag,
                    &self.fmt_single_lead,
                    Rect {
                        x: cur_x,
                        y: single_line_y(cy),
                        w: tag_w + 2.0,
                        h: SINGLE_LINE_H,
                    },
                    brush,
                    accent,
                );
                cur_x += tag_w + 4.0;
                let ring_cx = cur_x + 7.75;
                draw_dual_ring(ring_cx);
                let tx = cur_x + 15.5 + 3.5;
                self.draw_direct_text(
                    dc,
                    &main_txt,
                    &self.fmt_single_lead,
                    Rect {
                        x: tx,
                        y: single_line_y(cy),
                        w: (slot.x + slot.w - tx - 2.0).max(20.0),
                        h: SINGLE_LINE_H,
                    },
                    brush,
                    if pct_opt.is_some() { fg } else { muted },
                );
            }
            AiCompactStyle::CompactRing => {
                let ring_cx = slot.x + 9.25;
                draw_dual_ring(ring_cx);
                let tx = slot.x + 20.0;
                self.draw_direct_text(
                    dc,
                    &main_txt,
                    &self.fmt_single_lead,
                    Rect {
                        x: tx,
                        y: single_line_y(cy),
                        w: (slot.x + slot.w - tx - 2.0).max(20.0),
                        h: SINGLE_LINE_H,
                    },
                    brush,
                    if pct_opt.is_some() { fg } else { muted },
                );
            }
            AiCompactStyle::NamePercent => {
                let mut cur_x = slot.x + 4.0;
                let tag_w = self.measure_text_width(tag, &self.fmt_single_lead, 58.0).ceil();
                self.draw_direct_text(
                    dc,
                    tag,
                    &self.fmt_single_lead,
                    Rect {
                        x: cur_x,
                        y: single_line_y(cy),
                        w: tag_w + 2.0,
                        h: SINGLE_LINE_H,
                    },
                    brush,
                    accent,
                );
                cur_x += tag_w + 4.0;
                let pct_w = self
                    .measure_text_width(&main_txt, &self.fmt_single_lead, 60.0)
                    .ceil();
                self.draw_direct_text(
                    dc,
                    &main_txt,
                    &self.fmt_single_lead,
                    Rect {
                        x: cur_x,
                        y: single_line_y(cy),
                        w: pct_w + 2.0,
                        h: SINGLE_LINE_H,
                    },
                    brush,
                    fg,
                );
                if pct_opt.is_some() && !eta.is_empty() {
                    cur_x += pct_w + 4.0;
                    let rem_w = (slot.x + slot.w - cur_x - 2.0).max(0.0);
                    if rem_w >= 14.0 {
                        self.draw_direct_text(
                            dc,
                            &eta,
                            &self.fmt_single_lead,
                            Rect {
                                x: cur_x,
                                y: single_line_y(cy),
                                w: rem_w,
                                h: SINGLE_LINE_H,
                            },
                            brush,
                            muted,
                        );
                    }
                }
            }
            AiCompactStyle::MinimalDot => {
                let dot_cx = slot.x + 6.0;
                unsafe {
                    brush.SetColor(&accent);
                    dc.FillEllipse(
                        &D2D1_ELLIPSE {
                            point: D2D_POINT_2F { x: dot_cx, y: cy },
                            radiusX: 3.0,
                            radiusY: 3.0,
                        },
                        brush,
                    );
                }
                let tx = slot.x + 13.0;
                self.draw_direct_text(
                    dc,
                    &main_txt,
                    &self.fmt_single_lead,
                    Rect {
                        x: tx,
                        y: single_line_y(cy),
                        w: (slot.x + slot.w - tx - 2.0).max(20.0),
                        h: SINGLE_LINE_H,
                    },
                    brush,
                    if pct_opt.is_some() { fg } else { muted },
                );
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_expanded_ai_quota(
        &self,
        dc: &ID2D1DeviceContext5,
        brush: &ID2D1SolidColorBrush,
        cfg: &AppConfig,
        ai: &AiQuotaSnapshot,
        pill: Rect,
        is_dark: bool,
        alpha: f32,
        hover: AiQuotaHit,
        layout: &mut AiQuotaCardLayout,
    ) {
        layout.clear();
        let now_epoch = current_unix_secs();
        let fg = primary_text_color(is_dark, alpha);
        let fg_sub = secondary_text_color(is_dark, alpha);
        let fg_muted = if is_dark {
            rgba(0.60, 0.64, 0.72, 0.72 * alpha)
        } else {
            rgba(0.42, 0.45, 0.52, 0.76 * alpha)
        };
        let row_hover_bg = if is_dark {
            rgba(1.0, 1.0, 1.0, 0.068 * alpha)
        } else {
            rgba(0.0, 0.0, 0.0, 0.055 * alpha)
        };
        let icon_btn_bg = if is_dark {
            rgba(1.0, 1.0, 1.0, 0.095 * alpha)
        } else {
            rgba(0.0, 0.0, 0.0, 0.075 * alpha)
        };
        let track_col = if is_dark {
            rgba(1.0, 1.0, 1.0, 0.105 * alpha)
        } else {
            rgba(0.0, 0.0, 0.0, 0.095 * alpha)
        };

        let pad_x = 16.0f32;
        let left = pill.x + pad_x;
        let right = pill.x + pill.w - pad_x;
        let body_w = (right - left).max(160.0);

        // ---- Header Zone: y = 12..36 (strictly stops before settings gear at pill.w - 44.0) ----
        // Right side uses 24x24 circular icon buttons matching the settings gear — zero text buttons.
        let icon_sz = 24.0f32;
        let icon_y = pill.y + 12.0;
        let hdr_right_limit = pill.x + pill.w - 42.0;

        let refresh_r = Rect {
            x: hdr_right_limit - icon_sz,
            y: icon_y,
            w: icon_sz,
            h: icon_sz,
        };
        let is_refresh_hov = hover == AiQuotaHit::Refresh;
        if is_refresh_hov || ai.refreshing {
            unsafe {
                brush.SetColor(&icon_btn_bg);
                dc.FillEllipse(
                    &D2D1_ELLIPSE {
                        point: D2D_POINT_2F {
                            x: refresh_r.x + icon_sz * 0.5,
                            y: refresh_r.y + icon_sz * 0.5,
                        },
                        radiusX: icon_sz * 0.5,
                        radiusY: icon_sz * 0.5,
                    },
                    brush,
                );
            }
        }
        let svg_primary_rgb: u32 = if is_dark { 0xFAFAFC } else { 0x14171C };
        let svg_sub_rgb: u32 = if is_dark { 0xC7CFD9 } else { 0x4D5466 };
        self.weather_svg.borrow_mut().draw(
            dc,
            crate::gfx::svg::IconKind::Update,
            refresh_r.x + icon_sz * 0.5,
            refresh_r.y + icon_sz * 0.5,
            13.0,
            if is_refresh_hov { svg_primary_rgb } else { svg_sub_rgb },
            (if ai.refreshing { 0.55 } else { 0.90 }) * alpha,
        );
        layout.push(AiQuotaHit::Refresh, refresh_r);

        let mut hdr_left_max = refresh_r.x - 8.0;
        if ai.platforms.len() >= 2 {
            let toggle_r = Rect {
                x: refresh_r.x - 4.0 - icon_sz,
                y: icon_y,
                w: icon_sz,
                h: icon_sz,
            };
            let is_tog_hov = hover == AiQuotaHit::ToggleLayout;
            let is_overview = cfg.ai_quota_expanded_style == AiExpandedStyle::OverviewList;
            if is_tog_hov || is_overview {
                unsafe {
                    brush.SetColor(&icon_btn_bg);
                    dc.FillEllipse(
                        &D2D1_ELLIPSE {
                            point: D2D_POINT_2F {
                                x: toggle_r.x + icon_sz * 0.5,
                                y: toggle_r.y + icon_sz * 0.5,
                            },
                            radiusX: icon_sz * 0.5,
                            radiusY: icon_sz * 0.5,
                        },
                        brush,
                    );
                }
            }
            self.weather_svg.borrow_mut().draw(
                dc,
                crate::gfx::svg::IconKind::Layout,
                toggle_r.x + icon_sz * 0.5,
                toggle_r.y + icon_sz * 0.5,
                13.0,
                if is_tog_hov || is_overview { svg_primary_rgb } else { svg_sub_rgb },
                0.90 * alpha,
            );
            layout.push(AiQuotaHit::ToggleLayout, toggle_r);
            hdr_left_max = toggle_r.x - 8.0;
        }

        // Left side of header:
        // - Overview / Empty: clean title
        // - Detail: active platform name + inline plan badge (non-button), followed by buttonless text switches for other platforms
        if ai.platforms.is_empty() || cfg.ai_quota_expanded_style == AiExpandedStyle::OverviewList {
            let title = if ai.platforms.is_empty() {
                "Agent 监控"
            } else {
                "Agent 总览"
            };
            self.draw_direct_text(
                dc,
                title,
                &self.fmt_exp_hdr_bold,
                Rect {
                    x: left,
                    y: icon_y,
                    w: (hdr_left_max - left).max(60.0),
                    h: icon_sz,
                },
                brush,
                fg,
            );
        } else if let Some(plat) = ai.active_platform() {
            let mut cur_x = left;
            let (ar, ag, ab) = plat.kind.accent_rgb(is_dark);
            let name = plat.kind.display_name();
            let name_w = self
                .measure_text_width(name, &self.fmt_exp_hdr_bold, 130.0)
                .ceil();
            self.draw_direct_text(
                dc,
                name,
                &self.fmt_exp_hdr_bold,
                Rect {
                    x: cur_x,
                    y: icon_y,
                    w: (name_w + 2.0).min((hdr_left_max - cur_x).max(40.0)),
                    h: icon_sz,
                },
                brush,
                fg,
            );
            cur_x += name_w + 6.0;

            // Inline membership tier tag right after platform name (non-button label)
            if !plat.plan_badge.is_empty() && cur_x + 30.0 < hdr_left_max {
                let bw = (self
                    .measure_text_width(&plat.plan_badge, &self.fmt_exp_tiny_center, 58.0)
                    .ceil()
                    + 10.0)
                    .clamp(28.0, 58.0);
                let br = Rect {
                    x: cur_x,
                    y: icon_y + 4.0,
                    w: bw,
                    h: 16.0,
                };
                unsafe {
                    brush.SetColor(&rgba(ar, ag, ab, if is_dark { 0.18 * alpha } else { 0.13 * alpha }));
                    dc.FillRoundedRectangle(
                        &D2D1_ROUNDED_RECT {
                            rect: D2D_RECT_F {
                                left: br.x,
                                top: br.y,
                                right: br.x + br.w,
                                bottom: br.y + br.h,
                            },
                            radiusX: 5.0,
                            radiusY: 5.0,
                        },
                        brush,
                    );
                }
                self.draw_direct_text(
                    dc,
                    &plat.plan_badge,
                    &self.fmt_exp_tiny_center,
                    br,
                    brush,
                    rgba(ar, ag, ab, alpha),
                );
                cur_x += bw + 10.0;
            } else {
                cur_x += 4.0;
            }

            // Buttonless text-only platform switcher for other detected platforms
            for (i, other) in ai.platforms.iter().enumerate() {
                if i == ai.selected_platform {
                    continue;
                }
                let tag = other.kind.short_tag();
                let tw = self
                    .measure_text_width(tag, &self.fmt_exp_tiny_left, 56.0)
                    .ceil();
                if cur_x + tw + 4.0 > hdr_left_max {
                    break;
                }
                let r = Rect {
                    x: cur_x,
                    y: icon_y + 2.0,
                    w: tw + 4.0,
                    h: 20.0,
                };
                let hovered = hover == AiQuotaHit::SelectPlatform(i);
                self.draw_direct_text(
                    dc,
                    tag,
                    &self.fmt_exp_tiny_left,
                    r,
                    brush,
                    if hovered { fg } else { fg_muted },
                );
                layout.push(AiQuotaHit::SelectPlatform(i), r);
                cur_x += tw + 10.0;
            }
        }

        // ---- Body Zone: y = 42..pill.h - 14 (Zero nested containers — open pure flat layout) ----
        let body_top = pill.y + 42.0;
        let body_bottom = pill.y + pill.h - 14.0;
        let body_h = (body_bottom - body_top).max(60.0);

        if ai.platforms.is_empty() {
            let title = if ai.refreshing {
                "正在自动扫描本机 Agent 平台…"
            } else {
                "未检测到运行中或已安装的 Agent 平台"
            };
            self.draw_direct_text(
                dc,
                title,
                &self.fmt_exp_sub,
                Rect {
                    x: left,
                    y: body_top + 28.0,
                    w: body_w,
                    h: 22.0,
                },
                brush,
                fg,
            );
            self.draw_direct_text(
                dc,
                "支持自动识别 Antigravity、Codex、Claude、WorkBuddy、Cursor，无需手动绑定",
                &self.fmt_exp_tiny_left,
                Rect {
                    x: left,
                    y: body_top + 56.0,
                    w: body_w,
                    h: 20.0,
                },
                brush,
                fg_muted,
            );
            return;
        }

        if cfg.ai_quota_expanded_style == AiExpandedStyle::OverviewList {
            let max_visible = 3usize;
            layout.max_scroll = ai.platforms.len().saturating_sub(max_visible);
            let start = ai.list_scroll.min(layout.max_scroll);
            let row_gap = 4.0f32;
            let row_h = ((body_h - row_gap * 2.0) / max_visible as f32).clamp(34.0, 38.0);
            for (vis_idx, (idx, plat)) in ai
                .platforms
                .iter()
                .enumerate()
                .skip(start)
                .take(max_visible)
                .enumerate()
            {
                let ry = body_top + vis_idx as f32 * (row_h + row_gap);
                let row_r = Rect {
                    x: left - 6.0,
                    y: ry,
                    w: body_w + 12.0,
                    h: row_h,
                };
                let hovered = hover == AiQuotaHit::SelectPlatform(idx);
                if hovered {
                    unsafe {
                        brush.SetColor(&row_hover_bg);
                        dc.FillRoundedRectangle(
                            &D2D1_ROUNDED_RECT {
                                rect: D2D_RECT_F {
                                    left: row_r.x,
                                    top: row_r.y,
                                    right: row_r.x + row_r.w,
                                    bottom: row_r.y + row_r.h,
                                },
                                radiusX: 9.0,
                                radiusY: 9.0,
                            },
                            brush,
                        );
                    }
                }
                let (ar, ag, ab) = plat.kind.accent_rgb(is_dark);
                let cy = ry + row_h * 0.5;
                unsafe {
                    brush.SetColor(&rgba(ar, ag, ab, alpha));
                    dc.FillEllipse(
                        &D2D1_ELLIPSE {
                            point: D2D_POINT_2F { x: left + 4.0, y: cy },
                            radiusX: 3.2,
                            radiusY: 3.2,
                        },
                        brush,
                    );
                }

                let name_x = left + 14.0;
                let name_lbl = if plat.plan_badge.is_empty() {
                    plat.kind.display_name().to_string()
                } else {
                    format!("{} · {}", plat.kind.display_name(), plat.plan_badge)
                };
                self.draw_direct_text(
                    dc,
                    &name_lbl,
                    &self.fmt_exp_sub,
                    Rect {
                        x: name_x,
                        y: ry + 4.0,
                        w: 122.0,
                        h: row_h - 8.0,
                    },
                    brush,
                    fg,
                );

                if let Some(bucket) = plat.headline_bucket(0) {
                    let pct = bucket.remaining_pct(now_epoch, plat.is_cached());
                    let frac = bucket.effective_fraction(now_epoch, plat.is_cached());
                    let tone = bucket.tone(now_epoch, plat.is_cached());
                    let (tr, tg, tb) = tone.rgb(is_dark);
                    let bar_x = left + 140.0;
                    let bar_w = (body_w - 244.0).max(52.0);
                    self.draw_quota_progress_bar(
                        dc,
                        brush,
                        Rect { x: bar_x, y: cy - 2.5, w: bar_w, h: 5.0 },
                        frac,
                        track_col,
                        rgba(tr, tg, tb, alpha),
                    );
                    let eta = bucket.eta_text(now_epoch, plat.is_cached());
                    let val_txt = if eta.is_empty() {
                        format!("{pct}%")
                    } else {
                        format!("{pct}%  {eta}")
                    };
                    self.draw_direct_text(
                        dc,
                        &val_txt,
                        &self.fmt_single_trail,
                        Rect {
                            x: bar_x + bar_w + 6.0,
                            y: ry + 4.0,
                            w: (right - (bar_x + bar_w + 6.0)).max(58.0),
                            h: row_h - 8.0,
                        },
                        brush,
                        rgba(tr, tg, tb, alpha),
                    );
                } else {
                    let note = if plat.detail_note.is_empty() {
                        plat.status.label_zh()
                    } else {
                        plat.detail_note.as_str()
                    };
                    self.draw_direct_text(
                        dc,
                        note,
                        &self.fmt_exp_right_sub,
                        Rect {
                            x: left + 140.0,
                            y: ry + 4.0,
                            w: (body_w - 140.0).max(80.0),
                            h: row_h - 8.0,
                        },
                        brush,
                        fg_muted,
                    );
                }
                layout.push(AiQuotaHit::SelectPlatform(idx), row_r);
            }
            return;
        }

        // ---- DetailCards Layout (Open Flat — Zero Nested Containers, High-Weight Hero %) ----
        let Some(plat) = ai.active_platform() else {
            return;
        };
        let g_idx = ai.selected_group;
        let (pace_lbl, pace_tone) = plat.pace_label(g_idx, now_epoch);
        let (pr, pg, pb) = pace_tone.rgb(is_dark);
        let (ar, ag, ab) = plat.kind.accent_rgb(is_dark);

        // Minimal context row (y = 42..60): buttonless text model-group tabs (left) + pace status (right)
        let sub_y = body_top;
        let sub_h = 18.0f32;
        if plat.groups.len() >= 2 {
            let mut gx = left;
            for (gi, grp) in plat.groups.iter().enumerate() {
                let gw = self
                    .measure_text_width(&grp.label, &self.fmt_exp_sub, 72.0)
                    .ceil();
                let gr = Rect {
                    x: gx,
                    y: sub_y,
                    w: gw + 4.0,
                    h: sub_h,
                };
                let sel = gi == g_idx;
                let hov = hover == AiQuotaHit::SelectGroup(gi);
                self.draw_direct_text(
                    dc,
                    &grp.label,
                    &self.fmt_exp_sub,
                    gr,
                    brush,
                    if sel {
                        rgba(ar, ag, ab, alpha)
                    } else if hov {
                        fg
                    } else {
                        fg_muted
                    },
                );
                if sel {
                    unsafe {
                        brush.SetColor(&rgba(ar, ag, ab, alpha));
                        dc.FillRoundedRectangle(
                            &D2D1_ROUNDED_RECT {
                                rect: D2D_RECT_F {
                                    left: gx,
                                    top: sub_y + sub_h - 1.5,
                                    right: gx + gw,
                                    bottom: sub_y + sub_h + 0.5,
                                },
                                radiusX: 1.0,
                                radiusY: 1.0,
                            },
                            brush,
                        );
                    }
                }
                layout.push(AiQuotaHit::SelectGroup(gi), gr);
                gx += gw + 14.0;
            }
        } else if !plat.account_label.is_empty() {
            self.draw_direct_text(
                dc,
                &plat.account_label,
                &self.fmt_exp_tiny_left,
                Rect {
                    x: left,
                    y: sub_y,
                    w: 160.0,
                    h: sub_h,
                },
                brush,
                fg_muted,
            );
        }

        let status_txt = if plat.is_cached() {
            if crate::i18n::is_english() {
                format!("{} · Cached", crate::i18n::tr(pace_lbl))
            } else {
                format!("{pace_lbl} · 缓存")
            }
        } else {
            pace_lbl.to_string()
        };
        self.draw_direct_text(
            dc,
            &status_txt,
            &self.fmt_exp_right_sub,
            Rect {
                x: right - 124.0,
                y: sub_y,
                w: 124.0,
                h: sub_h,
            },
            brush,
            rgba(pr, pg, pb, alpha),
        );

        // Open fused quota columns: y = 66..body_bottom (NO container boxes!)
        let cols_top = body_top + 24.0;
        let cols_h = (body_bottom - cols_top).max(70.0);
        let active_group = plat.active_group(g_idx);
        let mut buckets: Vec<&AiQuotaBucket> = Vec::with_capacity(2);
        if let Some(g) = active_group {
            if let Some(ref b) = g.primary {
                buckets.push(b);
            }
            if let Some(ref b) = g.secondary {
                buckets.push(b);
            }
        }

        if buckets.is_empty() {
            self.draw_ai_platform_status_block(
                dc,
                brush,
                plat,
                Rect {
                    x: left,
                    y: cols_top,
                    w: body_w,
                    h: cols_h,
                },
                fg,
                fg_muted,
                is_dark,
                alpha,
            );
            return;
        }

        let gap = 20.0f32;
        let cols = buckets.len();
        let col_w = (body_w - gap * (cols.saturating_sub(1)) as f32) / cols as f32;
        for (idx, bucket) in buckets.iter().enumerate() {
            let cx = left + idx as f32 * (col_w + gap);
            let pct = bucket.remaining_pct(now_epoch, plat.is_cached());
            let frac = bucket.effective_fraction(now_epoch, plat.is_cached());
            let tone = bucket.tone(now_epoch, plat.is_cached());
            let (tr, tg, tb) = tone.rgb(is_dark);
            let tone_col = rgba(tr, tg, tb, alpha);
            let eta = bucket.eta_text(now_epoch, plat.is_cached());
            let reset_clock = bucket.reset_clock_text(now_epoch);

            // Row 1: Bucket label (11.0dp SemiBold) + Right-aligned ETA countdown (11.5dp SemiBold)
            self.draw_direct_text(
                dc,
                &bucket.label,
                &self.fmt_exp_sub,
                Rect {
                    x: cx,
                    y: cols_top,
                    w: col_w * 0.56,
                    h: 18.0,
                },
                brush,
                fg_sub,
            );
            if !eta.is_empty() {
                self.draw_direct_text(
                    dc,
                    &eta,
                    &self.fmt_single_trail,
                    Rect {
                        x: cx + col_w * 0.42,
                        y: cols_top,
                        w: col_w * 0.58,
                        h: 18.0,
                    },
                    brush,
                    tone_col,
                );
            }

            // Row 2: Dominant Hero remaining percentage (32.0dp Bold + 13.0dp Bold "%")
            let num_str = format!("{pct}");
            let num_w = self
                .measure_text_width(&num_str, &self.fmt_exp_weather_hero, 92.0)
                .ceil();
            self.draw_direct_text(
                dc,
                &num_str,
                &self.fmt_exp_weather_hero,
                Rect {
                    x: cx,
                    y: cols_top + 18.0,
                    w: num_w + 4.0,
                    h: 38.0,
                },
                brush,
                fg,
            );
            self.draw_direct_text(
                dc,
                "%",
                &self.fmt_exp_hdr_bold,
                Rect {
                    x: cx + num_w + 2.0,
                    y: cols_top + 33.0,
                    w: 20.0,
                    h: 18.0,
                },
                brush,
                fg_sub,
            );

            // Row 3: Full-bleed slim rounded progress bar (6.0dp)
            let bar_y = cols_top + cols_h - 27.0;
            self.draw_quota_progress_bar(
                dc,
                brush,
                Rect {
                    x: cx,
                    y: bar_y,
                    w: col_w.max(24.0),
                    h: 6.0,
                },
                frac,
                track_col,
                tone_col,
            );

            // Row 4: Local reset timestamp (10.5dp)
            let foot = if !reset_clock.is_empty() {
                if crate::i18n::is_english() {
                format!("Resets {reset_clock}")
            } else {
                format!("{reset_clock} 刷新")
            }
            } else {
                "刷新时间待同步".to_string()
            };
            self.draw_direct_text(
                dc,
                &foot,
                &self.fmt_exp_tiny_left,
                Rect {
                    x: cx,
                    y: cols_top + cols_h - 16.0,
                    w: col_w.max(40.0),
                    h: 16.0,
                },
                brush,
                fg_muted,
            );
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_ai_platform_status_block(
        &self,
        dc: &ID2D1DeviceContext5,
        brush: &ID2D1SolidColorBrush,
        plat: &AiPlatformQuota,
        rect: Rect,
        fg: D2D1_COLOR_F,
        fg_muted: D2D1_COLOR_F,
        is_dark: bool,
        alpha: f32,
    ) {
        let (ar, ag, ab) = plat.kind.accent_rgb(is_dark);
        let headline = format!("{} · {}", plat.kind.display_name(), plat.status.label_zh());
        self.draw_direct_text(
            dc,
            &headline,
            &self.fmt_exp_hdr_bold,
            Rect {
                x: rect.x,
                y: rect.y + 8.0,
                w: rect.w,
                h: 22.0,
            },
            brush,
            rgba(ar, ag, ab, alpha),
        );
        let note = if plat.detail_note.is_empty() {
            "已自动识别本机环境"
        } else {
            plat.detail_note.as_str()
        };
        self.draw_direct_text(
            dc,
            note,
            &self.fmt_exp_sub,
            Rect {
                x: rect.x,
                y: rect.y + 34.0,
                w: rect.w,
                h: 20.0,
            },
            brush,
            fg,
        );
        self.draw_direct_text(
            dc,
            "真实数据零造假 · 检测到可用额度接口后自动展示余量与刷新时间",
            &self.fmt_exp_tiny_left,
            Rect {
                x: rect.x,
                y: rect.y + rect.h - 18.0,
                w: rect.w,
                h: 16.0,
            },
            brush,
            fg_muted,
        );
    }

    fn draw_quota_progress_bar(
        &self,
        dc: &ID2D1DeviceContext5,
        brush: &ID2D1SolidColorBrush,
        rect: Rect,
        fraction: f32,
        track_col: D2D1_COLOR_F,
        fill_col: D2D1_COLOR_F,
    ) {
        let radius = rect.h * 0.5;
        unsafe {
            brush.SetColor(&track_col);
            dc.FillRoundedRectangle(
                &D2D1_ROUNDED_RECT {
                    rect: D2D_RECT_F {
                        left: rect.x,
                        top: rect.y,
                        right: rect.x + rect.w,
                        bottom: rect.y + rect.h,
                    },
                    radiusX: radius,
                    radiusY: radius,
                },
                brush,
            );
            let f = fraction.clamp(0.0, 1.0);
            if f > 0.005 {
                let fw = (rect.w * f).max(rect.h);
                brush.SetColor(&fill_col);
                dc.FillRoundedRectangle(
                    &D2D1_ROUNDED_RECT {
                        rect: D2D_RECT_F {
                            left: rect.x,
                            top: rect.y,
                            right: rect.x + fw.min(rect.w),
                            bottom: rect.y + rect.h,
                        },
                        radiusX: radius,
                        radiusY: radius,
                    },
                    brush,
                );
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_clipboard_widget(
        &self,
        dc: &ID2D1DeviceContext5,
        brush: &ID2D1SolidColorBrush,
        cfg: &AppConfig,
        clip: &ClipboardSnapshot,
        slot: Rect,
        is_dark: bool,
        alpha: f32,
    ) {
        let fg = primary_text_color(is_dark, alpha);
        let muted = secondary_text_color(is_dark, alpha);
        let cy = slot.y + slot.h * 0.5;
        let count = clip.total_count();

        match cfg.clipboard_style {
            ClipboardWidgetStyle::IconCount => {
                self.draw_flat_clipboard_icon(dc, brush, slot.x + 7.5, cy, 11.5, fg);
                let txt = format!("{}", count);
                self.draw_direct_text(
                    dc,
                    &txt,
                    &self.fmt_single_lead,
                    Rect {
                        x: slot.x + 16.5,
                        y: single_line_y(cy),
                        w: (slot.w - 16.5).max(12.0),
                        h: SINGLE_LINE_H,
                    },
                    brush,
                    if count > 0 { fg } else { muted },
                );
            }
            ClipboardWidgetStyle::IconPreview => {
                self.draw_flat_clipboard_icon(dc, brush, slot.x + 7.5, cy, 11.5, fg);
                let prev = clip.latest_compact_preview();
                let label = if prev.is_empty() { "空" } else { prev };
                self.draw_direct_text(
                    dc,
                    label,
                    &self.fmt_clip_row,
                    Rect {
                        x: slot.x + 16.5,
                        y: single_line_y(cy),
                        w: (slot.w - 17.5).max(14.0),
                        h: SINGLE_LINE_H,
                    },
                    brush,
                    if prev.is_empty() { muted } else { fg },
                );
            }
            ClipboardWidgetStyle::MinimalBadge => {
                let bw = (slot.w - 2.0).max(20.0);
                let bh = 18.0;
                let br = Rect {
                    x: slot.x + (slot.w - bw) * 0.5,
                    y: cy - bh * 0.5,
                    w: bw,
                    h: bh,
                };
                let bg = if is_dark {
                    rgba(1.0, 1.0, 1.0, 0.10 * alpha)
                } else {
                    rgba(0.0, 0.0, 0.0, 0.075 * alpha)
                };
                let rim = if is_dark {
                    rgba(1.0, 1.0, 1.0, 0.16 * alpha)
                } else {
                    rgba(0.0, 0.0, 0.0, 0.14 * alpha)
                };
                unsafe {
                    let rr = D2D1_ROUNDED_RECT {
                        rect: br.d2d(),
                        radiusX: 5.5,
                        radiusY: 5.5,
                    };
                    brush.SetColor(&bg);
                    dc.FillRoundedRectangle(&rr, brush);
                    brush.SetColor(&rim);
                    dc.DrawRoundedRectangle(&rr, brush, 0.8, None);
                }
                let txt = if count > 0 {
                    format!("{}", count)
                } else {
                    "—".to_string()
                };
                self.draw_direct_text(
                    dc,
                    &txt,
                    &self.fmt_single_center,
                    Rect {
                        x: br.x,
                        y: single_line_y(cy),
                        w: br.w,
                        h: SINGLE_LINE_H,
                    },
                    brush,
                    if count > 0 { fg } else { muted },
                );
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_expanded_clipboard(
        &self,
        dc: &ID2D1DeviceContext5,
        brush: &ID2D1SolidColorBrush,
        cfg: &AppConfig,
        clip: &ClipboardSnapshot,
        pill: Rect,
        is_dark: bool,
        alpha: f32,
        filter: ClipboardFilter,
        cat_slider_pos: f32,
        cat_slider_alpha: f32,
        scroll_offset: usize,
        hover: ClipboardHit,
        layout: &mut ClipboardCardLayout,
    ) {
        layout.clear();
        let fg = primary_text_color(is_dark, alpha);
        let muted = secondary_text_color(is_dark, alpha);
        let inv_bg = if is_dark {
            rgba(0.96, 0.96, 0.97, 0.94 * alpha)
        } else {
            rgba(0.09, 0.09, 0.11, 0.92 * alpha)
        };
        let inv_fg = if is_dark {
            rgba(0.07, 0.07, 0.09, 0.98 * alpha)
        } else {
            rgba(0.98, 0.98, 0.99, 0.98 * alpha)
        };
        let surface_col = |hovered: bool, pinned: bool| -> (D2D1_COLOR_F, D2D1_COLOR_F) {
            let fill_a = if hovered {
                if is_dark { 0.12 } else { 0.09 }
            } else {
                if is_dark { 0.055 } else { 0.04 }
            };
            let rim_a = if pinned {
                if is_dark { 0.28 } else { 0.24 }
            } else if hovered {
                if is_dark { 0.22 } else { 0.18 }
            } else {
                if is_dark { 0.11 } else { 0.10 }
            };
            if is_dark {
                (rgba(1.0, 1.0, 1.0, fill_a * alpha), rgba(1.0, 1.0, 1.0, rim_a * alpha))
            } else {
                (rgba(0.0, 0.0, 0.0, fill_a * alpha), rgba(0.0, 0.0, 0.0, rim_a * alpha))
            }
        };

        let pad_x = 12.0;
        let inner_w = (pill.w - pad_x * 2.0).max(160.0);

        let hdr_y = pill.y + 14.0;
        self.draw_flat_clipboard_icon(dc, brush, pill.x + pad_x + 6.5, hdr_y + 10.0, 12.0, fg);
        self.draw_direct_text(
            dc,
            "剪贴板",
            &self.fmt_exp_hdr_bold,
            Rect { x: pill.x + pad_x + 15.0, y: hdr_y, w: 46.0, h: 20.0 },
            brush,
            fg,
        );

        let f_all = Rect { x: pill.x + pad_x + 62.0, y: hdr_y, w: 34.0, h: 20.0 };
        let f_pin = Rect { x: f_all.x + f_all.w + 4.0, y: hdr_y, w: 34.0, h: 20.0 };
        layout.zones.push((ClipboardHit::FilterAll, f_all));
        layout.zones.push((ClipboardHit::FilterPinned, f_pin));
        for (rect, label, active, hit_kind) in [
            (f_all, "全部", filter == ClipboardFilter::All, ClipboardHit::FilterAll),
            (f_pin, "固定", filter == ClipboardFilter::Pinned, ClipboardHit::FilterPinned),
        ] {
            let rr = D2D1_ROUNDED_RECT { rect: rect.d2d(), radiusX: 5.5, radiusY: 5.5 };
            let txt_r = Rect { y: rect.y - 0.5, ..rect };
            if active {
                unsafe {
                    brush.SetColor(&inv_bg);
                    dc.FillRoundedRectangle(&rr, brush);
                }
                self.draw_direct_text(dc, label, &self.fmt_exp_btn, txt_r, brush, inv_fg);
            } else {
                let (bg, rim) = surface_col(hover == hit_kind, false);
                unsafe {
                    brush.SetColor(&bg);
                    dc.FillRoundedRectangle(&rr, brush);
                    brush.SetColor(&rim);
                    dc.DrawRoundedRectangle(&rr, brush, 0.8, None);
                }
                self.draw_direct_text(dc, label, &self.fmt_exp_btn, txt_r, brush, muted);
            }
        }

        let seg_pad = 2.0;
        let seg_slot_w = 34.0;
        let seg_r = Rect {
            x: f_pin.x + f_pin.w + 6.0,
            y: hdr_y - 1.0,
            w: seg_slot_w * 3.0 + seg_pad * 2.0,
            h: 22.0,
        };
        let (seg_bg, seg_rim) = surface_col(false, false);
        unsafe {
            let rr = D2D1_ROUNDED_RECT { rect: seg_r.d2d(), radiusX: 6.0, radiusY: 6.0 };
            brush.SetColor(&seg_bg);
            dc.FillRoundedRectangle(&rr, brush);
            brush.SetColor(&seg_rim);
            dc.DrawRoundedRectangle(&rr, brush, 0.8, None);
        }
        let s_alpha = clamp01(cat_slider_alpha);
        let s_pos = cat_slider_pos.clamp(0.0, 2.0);
        if s_alpha > 0.01 {
            let thumb_r = Rect {
                x: seg_r.x + seg_pad + s_pos * seg_slot_w,
                y: seg_r.y + seg_pad,
                w: seg_slot_w,
                h: seg_r.h - seg_pad * 2.0,
            };
            let thumb_col = D2D1_COLOR_F {
                a: inv_bg.a * s_alpha,
                ..inv_bg
            };
            unsafe {
                brush.SetColor(&thumb_col);
                dc.FillRoundedRectangle(
                    &D2D1_ROUNDED_RECT {
                        rect: thumb_r.d2d(),
                        radiusX: 4.5,
                        radiusY: 4.5,
                    },
                    brush,
                );
            }
        }
        let lerp_col = |a: D2D1_COLOR_F, b: D2D1_COLOR_F, t: f32| D2D1_COLOR_F {
            r: a.r + (b.r - a.r) * t,
            g: a.g + (b.g - a.g) * t,
            b: a.b + (b.b - a.b) * t,
            a: a.a + (b.a - a.a) * t,
        };
        for (idx, (label, hit_kind)) in [
            ("图片", ClipboardHit::FilterImage),
            ("链接", ClipboardHit::FilterLink),
            ("密码", ClipboardHit::FilterPassword),
        ]
        .iter()
        .enumerate()
        {
            let slot_r = Rect {
                x: seg_r.x + seg_pad + (idx as f32) * seg_slot_w,
                y: seg_r.y,
                w: seg_slot_w,
                h: seg_r.h,
            };
            layout.zones.push((*hit_kind, slot_r));
            let active_t = (1.0 - (s_pos - idx as f32).abs()).clamp(0.0, 1.0) * s_alpha;
            let base_col = if hover == *hit_kind { fg } else { muted };
            let txt_col = lerp_col(base_col, inv_fg, active_t);
            self.draw_direct_text(
                dc,
                label,
                &self.fmt_exp_btn,
                Rect { y: slot_r.y - 0.5, ..slot_r },
                brush,
                txt_col,
            );
        }

        let right_end = pill.x + pill.w - 44.0;
        if clip.just_copied_active() {
            self.draw_direct_text(
                dc,
                "已复制",
                &self.fmt_exp_btn,
                Rect { x: right_end - 44.0, y: hdr_y - 0.5, w: 44.0, h: 20.0 },
                brush,
                fg,
            );
        } else if clip.total_count() > clip.pinned_count() {
            let clr_r = Rect { x: right_end - 36.0, y: hdr_y, w: 36.0, h: 20.0 };
            layout.zones.push((ClipboardHit::ClearUnpinned, clr_r));
            let (bg, rim) = surface_col(hover == ClipboardHit::ClearUnpinned, false);
            unsafe {
                let rr = D2D1_ROUNDED_RECT { rect: clr_r.d2d(), radiusX: 5.5, radiusY: 5.5 };
                brush.SetColor(&bg);
                dc.FillRoundedRectangle(&rr, brush);
                brush.SetColor(&rim);
                dc.DrawRoundedRectangle(&rr, brush, 0.8, None);
            }
            self.draw_direct_text(
                dc,
                "清空",
                &self.fmt_exp_btn,
                Rect { y: clr_r.y - 0.5, ..clr_r },
                brush,
                if hover == ClipboardHit::ClearUnpinned { fg } else { muted },
            );
        }

        {
            let mut thumbs = self.clip_thumbs.borrow_mut();
            if thumbs.len() > clip.entries.len() + 4 {
                thumbs.retain(|id, _| clip.entries.iter().any(|e| e.id == *id));
            }
        }

        let indices = clip.filtered_indices(filter);
        let content_top = pill.y + 42.0;
        let content_h = (pill.h - 54.0).max(90.0);

        if indices.is_empty() {
            let empty_msg = match filter {
                ClipboardFilter::Pinned => "暂无固定条目",
                ClipboardFilter::Image => "暂无图片记录",
                ClipboardFilter::Link => "暂无链接记录",
                ClipboardFilter::Password => "暂无密码 / 验证码记录",
                ClipboardFilter::All => {
                    if !clip.system_history_enabled {
                        "系统剪贴板为空（按 Win+V 可开启历史）"
                    } else {
                        "系统剪贴板暂无记录"
                    }
                }
            };
            self.draw_direct_text(
                dc,
                empty_msg,
                &self.fmt_exp_center,
                Rect { x: pill.x + pad_x, y: content_top + content_h * 0.5 - 10.0, w: inner_w, h: 20.0 },
                brush,
                muted,
            );
            return;
        }

        match cfg.clipboard_expanded_style {
            ClipboardExpandedStyle::FlatList => {
                let visible_slots = 4usize;
                layout.max_scroll = indices.len().saturating_sub(visible_slots);
                let start = scroll_offset.min(layout.max_scroll);
                let gap = 4.0;
                let row_h = ((content_h - gap * 3.0) / 4.0).clamp(22.0, 27.0);
                let has_scroll = layout.max_scroll > 0;
                let list_w = if has_scroll { inner_w - 6.0 } else { inner_w };

                for (slot_idx, &entry_idx) in indices.iter().skip(start).take(visible_slots).enumerate() {
                    let entry = &clip.entries[entry_idx];
                    let row = Rect {
                        x: pill.x + pad_x,
                        y: content_top + (slot_idx as f32) * (row_h + gap),
                        w: list_w,
                        h: row_h,
                    };
                    let copy_hit = ClipboardHit::CopyItem(entry.id);
                    let pin_hit = ClipboardHit::PinItem(entry.id);
                    let del_hit = ClipboardHit::DeleteItem(entry.id);
                    let row_hov = hover == copy_hit || hover == pin_hit || hover == del_hit;

                    let (bg, rim) = surface_col(row_hov, entry.pinned);
                    unsafe {
                        let rr = D2D1_ROUNDED_RECT { rect: row.d2d(), radiusX: 6.5, radiusY: 6.5 };
                        brush.SetColor(&bg);
                        dc.FillRoundedRectangle(&rr, brush);
                        brush.SetColor(&rim);
                        dc.DrawRoundedRectangle(&rr, brush, 0.8, None);
                        if entry.pinned {
                            brush.SetColor(&fg);
                            dc.FillRoundedRectangle(
                                &D2D1_ROUNDED_RECT {
                                    rect: D2D_RECT_F {
                                        left: row.x + 3.5,
                                        top: row.y + 5.0,
                                        right: row.x + 5.5,
                                        bottom: row.y + row.h - 5.0,
                                    },
                                    radiusX: 1.0,
                                    radiusY: 1.0,
                                },
                                brush,
                            );
                        }
                    }

                    let del_r = Rect {
                        x: row.x + row.w - 21.0,
                        y: row.y + (row.h - 18.0) * 0.5,
                        w: 18.0,
                        h: 18.0,
                    };
                    let pin_r = Rect {
                        x: del_r.x - 20.0,
                        y: del_r.y,
                        w: 18.0,
                        h: 18.0,
                    };
                    layout.zones.push((copy_hit, row));
                    layout.zones.push((pin_hit, pin_r));
                    layout.zones.push((del_hit, del_r));

                    let text_x = row.x + if entry.pinned { 10.0 } else { 8.0 };
                    let text_w = (pin_r.x - text_x - 4.0).max(40.0);
                    match &entry.content {
                        ClipboardContent::Text { preview, .. } => {
                            self.draw_direct_text(
                                dc,
                                preview,
                                &self.fmt_clip_row,
                                Rect { x: text_x, y: row.y - 0.5, w: text_w, h: row.h },
                                brush,
                                fg,
                            );
                        }
                        ClipboardContent::Image { thumb, label, .. } => {
                            let thumb_h = (row.h - 6.0).clamp(14.0, 20.0);
                            let thumb_w = (thumb_h * 1.65).min(36.0);
                            let thumb_r = Rect {
                                x: text_x,
                                y: row.y + (row.h - thumb_h) * 0.5,
                                w: thumb_w,
                                h: thumb_h,
                            };
                            self.draw_clipboard_thumb_box(
                                dc,
                                brush,
                                entry.id,
                                thumb.as_ref(),
                                thumb_r,
                                rim,
                                alpha,
                            );
                            let lbl_x = thumb_r.x + thumb_r.w + 6.0;
                            let lbl_w = (pin_r.x - lbl_x - 4.0).max(28.0);
                            self.draw_direct_text(
                                dc,
                                label,
                                &self.fmt_clip_row,
                                Rect { x: lbl_x, y: row.y - 0.5, w: lbl_w, h: row.h },
                                brush,
                                fg,
                            );
                        }
                    }

                    self.draw_flat_pin_icon(
                        dc,
                        brush,
                        pin_r.x + pin_r.w * 0.5,
                        pin_r.y + pin_r.h * 0.5,
                        entry.pinned,
                        if entry.pinned || hover == pin_hit { fg } else { muted },
                    );
                    self.draw_flat_close_icon(
                        dc,
                        brush,
                        del_r.x + del_r.w * 0.5,
                        del_r.y + del_r.h * 0.5,
                        if hover == del_hit { fg } else { muted },
                    );
                }

                if has_scroll {
                    let track_x = pill.x + pill.w - pad_x - 2.0;
                    let thumb_h = (content_h * (visible_slots as f32 / indices.len() as f32)).clamp(16.0, content_h - 6.0);
                    let frac = start as f32 / layout.max_scroll.max(1) as f32;
                    let thumb_y = content_top + (content_h - thumb_h) * frac;
                    let thumb_col = if is_dark {
                        rgba(1.0, 1.0, 1.0, 0.28 * alpha)
                    } else {
                        rgba(0.0, 0.0, 0.0, 0.25 * alpha)
                    };
                    unsafe {
                        brush.SetColor(&thumb_col);
                        dc.FillRoundedRectangle(
                            &D2D1_ROUNDED_RECT {
                                rect: D2D_RECT_F {
                                    left: track_x,
                                    top: thumb_y,
                                    right: track_x + 2.2,
                                    bottom: thumb_y + thumb_h,
                                },
                                radiusX: 1.1,
                                radiusY: 1.1,
                            },
                            brush,
                        );
                    }
                }
            }
            ClipboardExpandedStyle::FlatGrid => {
                let visible_slots = 3usize;
                layout.max_scroll = indices.len().saturating_sub(visible_slots);
                let start = scroll_offset.min(layout.max_scroll);
                let gap = 6.0;
                let cw = (inner_w - gap * 2.0) / 3.0;
                for (slot_idx, &entry_idx) in indices.iter().skip(start).take(visible_slots).enumerate() {
                    let entry = &clip.entries[entry_idx];
                    let cr = Rect {
                        x: pill.x + pad_x + (slot_idx as f32) * (cw + gap),
                        y: content_top,
                        w: cw,
                        h: content_h,
                    };
                    let copy_hit = ClipboardHit::CopyItem(entry.id);
                    let pin_hit = ClipboardHit::PinItem(entry.id);
                    let del_hit = ClipboardHit::DeleteItem(entry.id);
                    let card_hov = hover == copy_hit || hover == pin_hit || hover == del_hit;

                    let (bg, rim) = surface_col(card_hov, entry.pinned);
                    unsafe {
                        let rr = D2D1_ROUNDED_RECT { rect: cr.d2d(), radiusX: 10.0, radiusY: 10.0 };
                        brush.SetColor(&bg);
                        dc.FillRoundedRectangle(&rr, brush);
                        brush.SetColor(&rim);
                        dc.DrawRoundedRectangle(&rr, brush, if entry.pinned { 1.1 } else { 0.8 }, None);
                    }

                    let del_r = Rect { x: cr.x + cr.w - 19.0, y: cr.y + 4.0, w: 16.0, h: 16.0 };
                    let pin_r = Rect { x: del_r.x - 17.0, y: cr.y + 4.0, w: 16.0, h: 16.0 };
                    layout.zones.push((copy_hit, cr));
                    layout.zones.push((pin_hit, pin_r));
                    layout.zones.push((del_hit, del_r));

                    if entry.pinned {
                        self.draw_direct_text(
                            dc,
                            "固定",
                            &self.fmt_exp_tiny_left,
                            Rect { x: cr.x + 8.0, y: cr.y + 5.0, w: 32.0, h: 13.0 },
                            brush,
                            fg,
                        );
                    }
                    self.draw_flat_pin_icon(
                        dc,
                        brush,
                        pin_r.x + pin_r.w * 0.5,
                        pin_r.y + pin_r.h * 0.5,
                        entry.pinned,
                        if entry.pinned || hover == pin_hit { fg } else { muted },
                    );
                    self.draw_flat_close_icon(
                        dc,
                        brush,
                        del_r.x + del_r.w * 0.5,
                        del_r.y + del_r.h * 0.5,
                        if hover == del_hit { fg } else { muted },
                    );

                    let body_r = Rect {
                        x: cr.x + 8.0,
                        y: cr.y + 23.0,
                        w: (cr.w - 16.0).max(24.0),
                        h: (cr.h - 41.0).max(32.0),
                    };
                    match &entry.content {
                        ClipboardContent::Text { preview, .. } => {
                            self.draw_direct_text(
                                dc,
                                preview,
                                &self.fmt_clip_wrap,
                                body_r,
                                brush,
                                fg,
                            );
                        }
                        ClipboardContent::Image { thumb, .. } => {
                            self.draw_clipboard_thumb_box(
                                dc,
                                brush,
                                entry.id,
                                thumb.as_ref(),
                                body_r,
                                rim,
                                alpha,
                            );
                        }
                    }
                    let meta = entry.meta_label();
                    self.draw_direct_text(
                        dc,
                        &meta,
                        &self.fmt_exp_tiny_left,
                        Rect { x: cr.x + 8.0, y: cr.y + cr.h - 16.0, w: cr.w - 16.0, h: 12.0 },
                        brush,
                        muted,
                    );
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_battery_widget(
        &self,
        dc: &ID2D1DeviceContext5,
        brush: &ID2D1SolidColorBrush,
        cfg: &AppConfig,
        batt: &BatterySnapshot,
        slot: Rect,
        is_dark: bool,
        alpha: f32,
    ) {
        let fg = primary_text_color(is_dark, alpha);
        let muted = secondary_text_color(is_dark, alpha);
        let track = if is_dark {
            rgba(1.0, 1.0, 1.0, 0.14 * alpha)
        } else {
            rgba(0.0, 0.0, 0.0, 0.12 * alpha)
        };
        let cy = slot.y + slot.h * 0.5;

        match cfg.battery_style {
            BatteryWidgetStyle::RingPercent => {
                let dev = batt.primary_device();
                let (pct, chg, txt) = match dev {
                    Some(d) => (d.percent, d.charging, format!("{}%", d.percent)),
                    None => (0, false, "--".to_string()),
                };
                let accent = battery_semantic_color(pct, chg, is_dark, alpha);
                let stroke_w = 1.75;
                let r = (slot.h * 0.275).clamp(7.0, 7.8);
                let cx = slot.x + r + stroke_w * 0.5;
                self.draw_battery_ring(dc, brush, cx, cy, r, stroke_w, pct, track, accent);
                if chg {
                    self.draw_mini_bolt(dc, brush, cx, cy, 3.6, accent);
                } else if let Some(d) = dev {
                    self.draw_battery_device_glyph(dc, brush, d.kind, cx, cy, 3.8, fg);
                }
                let text_x = cx + r + stroke_w * 0.5 + 3.0;
                self.draw_direct_text(
                    dc,
                    &txt,
                    &self.fmt_single_lead,
                    Rect {
                        x: text_x,
                        y: single_line_y(cy),
                        w: (slot.x + slot.w - text_x).max(24.0),
                        h: SINGLE_LINE_H,
                    },
                    brush,
                    if dev.is_some() { fg } else { muted },
                );
            }
            BatteryWidgetStyle::CapsulePercent => {
                let dev = batt.primary_device();
                let (pct, chg, txt) = match dev {
                    Some(d) => (d.percent, d.charging, format!("{}%", d.percent)),
                    None => (0, false, "--".to_string()),
                };
                let accent = battery_semantic_color(pct, chg, is_dark, alpha);
                let bx = slot.x;
                let bw = 14.8;
                let bh = 9.4;
                let by = cy - bh * 0.5;
                unsafe {
                    let body = D2D1_ROUNDED_RECT {
                        rect: D2D_RECT_F {
                            left: bx,
                            top: by,
                            right: bx + bw,
                            bottom: by + bh,
                        },
                        radiusX: 2.4,
                        radiusY: 2.4,
                    };
                    brush.SetColor(&if is_dark {
                        rgba(1.0, 1.0, 1.0, 0.45 * alpha)
                    } else {
                        rgba(0.0, 0.0, 0.0, 0.38 * alpha)
                    });
                    dc.DrawRoundedRectangle(&body, brush, 1.0, None);
                    dc.FillRoundedRectangle(
                        &D2D1_ROUNDED_RECT {
                            rect: D2D_RECT_F {
                                left: bx + bw + 0.6,
                                top: cy - 2.1,
                                right: bx + bw + 2.2,
                                bottom: cy + 2.1,
                            },
                            radiusX: 0.7,
                            radiusY: 0.7,
                        },
                        brush,
                    );
                    if pct > 0 {
                        let fw = ((bw - 3.2) * (pct as f32 / 100.0)).max(2.0);
                        brush.SetColor(&accent);
                        dc.FillRoundedRectangle(
                            &D2D1_ROUNDED_RECT {
                                rect: D2D_RECT_F {
                                    left: bx + 1.6,
                                    top: by + 1.6,
                                    right: bx + 1.6 + fw,
                                    bottom: by + bh - 1.6,
                                },
                                radiusX: 1.2,
                                radiusY: 1.2,
                            },
                            brush,
                        );
                    }
                }
                let text_x = bx + 20.0;
                self.draw_direct_text(
                    dc,
                    &txt,
                    &self.fmt_single_lead,
                    Rect {
                        x: text_x,
                        y: single_line_y(cy),
                        w: (slot.x + slot.w - text_x).max(24.0),
                        h: SINGLE_LINE_H,
                    },
                    brush,
                    if dev.is_some() { fg } else { muted },
                );
            }
            BatteryWidgetStyle::DualRings => {
                let (first, second) = batt.top_two();
                let count = if second.is_some() { 2 } else { 1 };
                let part_w = slot.w / (count as f32);
                let stroke_w = 1.75;
                let r = (slot.h * 0.275).clamp(7.0, 7.8);
                for (idx, dev_opt) in [first, second].iter().take(count).enumerate() {
                    let sx = slot.x + (idx as f32) * part_w;
                    let (pct, chg, txt) = match dev_opt {
                        Some(d) => (d.percent, d.charging, format!("{}%", d.percent)),
                        None => (0, false, "--".to_string()),
                    };
                    let accent = battery_semantic_color(pct, chg, is_dark, alpha);
                    let cx = sx + r + stroke_w * 0.5;
                    self.draw_battery_ring(dc, brush, cx, cy, r, stroke_w, pct, track, accent);
                    if chg {
                        self.draw_mini_bolt(dc, brush, cx, cy, 3.6, accent);
                    } else if let Some(d) = dev_opt {
                        self.draw_battery_device_glyph(dc, brush, d.kind, cx, cy, 3.8, fg);
                    }
                    let text_x = cx + r + stroke_w * 0.5 + 3.0;
                    self.draw_direct_text(
                        dc,
                        &txt,
                        &self.fmt_single_lead,
                        Rect {
                            x: text_x,
                            y: single_line_y(cy),
                            w: (sx + part_w - text_x).max(24.0),
                            h: SINGLE_LINE_H,
                        },
                        brush,
                        if dev_opt.is_some() { fg } else { muted },
                    );
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_expanded_battery(
        &self,
        dc: &ID2D1DeviceContext5,
        brush: &ID2D1SolidColorBrush,
        cfg: &AppConfig,
        batt: &BatterySnapshot,
        pill: Rect,
        is_dark: bool,
        alpha: f32,
        scroll_offset: usize,
        anim_time: f32,
    ) {
        let motion_on = self.battery_card.borrow().marquee_enabled;
        let mut any_marquee = false;

        let fg = primary_text_color(is_dark, alpha);
        let muted = secondary_text_color(is_dark, alpha);
        let pad_x = 14.0;
        let inner_w = (pill.w - pad_x * 2.0).max(160.0);
        let emerald = battery_semantic_color(90, false, is_dark, alpha);

        let hdr_y = pill.y + 14.0;
        let gap = if crate::i18n::is_english() { 4.0 } else { 0.0 };
        let w1 = self.measure_text_width("设备", &self.fmt_exp_hdr_bold, 110.0).ceil() + 2.0;
        let w2 = self.measure_text_width("电量", &self.fmt_exp_hdr_bold, 110.0).ceil() + 2.0;
        self.draw_direct_text(
            dc,
            "设备",
            &self.fmt_exp_hdr_bold,
            Rect { x: pill.x + pad_x, y: hdr_y, w: w1, h: 20.0 },
            brush,
            fg,
        );
        self.draw_direct_text(
            dc,
            "电量",
            &self.fmt_exp_hdr_bold,
            Rect { x: pill.x + pad_x + w1 + gap, y: hdr_y, w: w2, h: 20.0 },
            brush,
            emerald,
        );
        let count_lbl = if batt.devices.is_empty() {
            if batt.probing { "扫描中…".to_string() } else { "未检测到设备".to_string() }
        } else {
            if crate::i18n::is_english() {
                format!("{} online", batt.devices.len())
            } else {
                format!("{} 台在线", batt.devices.len())
            }
        };
        self.draw_direct_text(
            dc,
            &count_lbl,
            &self.fmt_exp_right_sub,
            Rect {
                x: pill.x + pad_x + 70.0,
                y: hdr_y + 1.0,
                w: (pill.w - 44.0 - pad_x - 70.0).max(56.0),
                h: 18.0,
            },
            brush,
            muted,
        );

        let body_top = pill.y + 42.0;
        let body_h = (pill.h - 54.0).max(74.0);
        let track = if is_dark {
            rgba(1.0, 1.0, 1.0, 0.10 * alpha)
        } else {
            rgba(0.0, 0.0, 0.0, 0.09 * alpha)
        };

        if batt.devices.is_empty() {
            {
                let mut st = self.battery_card.borrow_mut();
                st.marquee_needed = false;
                st.marquee_origin = None;
                st.max_scroll = 0;
            }
            self.draw_direct_text(
                dc,
                "未检测到本机、蓝牙或 2.4G HID 电量设备",
                &self.fmt_exp_center,
                Rect {
                    x: pill.x + pad_x,
                    y: body_top + body_h * 0.5 - 10.0,
                    w: inner_w,
                    h: 20.0,
                },
                brush,
                muted,
            );
            return;
        }

        let hero = matches!(cfg.battery_expanded_style, BatteryExpandedStyle::HeroSplit)
            .then(|| batt.primary_device())
            .flatten();
        let (visible, max_s, others_total) = match cfg.battery_expanded_style {
            BatteryExpandedStyle::QuadRings => (
                4usize,
                battery_expanded_max_scroll(BatteryExpandedStyle::QuadRings, batt.devices.len()),
                batt.devices.len(),
            ),
            BatteryExpandedStyle::DetailList => (
                3usize,
                battery_expanded_max_scroll(BatteryExpandedStyle::DetailList, batt.devices.len()),
                batt.devices.len(),
            ),
            BatteryExpandedStyle::HeroSplit => {
                let total = hero
                    .map(|h| batt.devices.iter().filter(|d| d.id != h.id).count())
                    .unwrap_or(0);
                (3usize, total.saturating_sub(3), total)
            }
        };
        self.battery_card.borrow_mut().max_scroll = max_s;
        let start = scroll_offset.min(max_s);
        let vert_track = |rh: f32| Rect {
            x: pill.x + pill.w - pad_x - 2.2,
            y: body_top + 2.0,
            w: 2.2,
            h: (rh * 3.0 - 4.0).max(24.0),
        };

        match cfg.battery_expanded_style {
            BatteryExpandedStyle::QuadRings => {
                let shown = &batt.devices[start..(start + visible).min(batt.devices.len())];
                let marquee_elapsed = self.resolve_marquee_elapsed(
                    motion_on,
                    anim_time,
                    0,
                    start,
                    shown.iter().map(|d| d.name.as_str()),
                );
                let cols = shown.len().clamp(1, 4);
                let cw = inner_w / (cols as f32);

                for (i, dev) in shown.iter().enumerate() {
                    let cr = Rect {
                        x: pill.x + pad_x + (i as f32) * cw,
                        y: body_top,
                        w: cw,
                        h: body_h,
                    };
                    let accent = battery_semantic_color(dev.percent, dev.charging, is_dark, alpha);
                    let cx = cr.x + cr.w * 0.5;
                    let ring_cy = cr.y + 27.0;
                    self.draw_battery_ring(dc, brush, cx, ring_cy, 17.0, 3.0, dev.percent, track, accent);
                    self.draw_battery_device_glyph(dc, brush, dev.kind, cx, ring_cy, 6.8, fg);
                    if dev.charging {
                        self.draw_mini_bolt(dc, brush, cx + 14.5, ring_cy - 13.5, 3.8, accent);
                    }
                    let pct_s = format!("{}%", dev.percent);
                    self.draw_direct_text(
                        dc,
                        &pct_s,
                        &self.fmt_single_center,
                        Rect { x: cr.x + 2.0, y: cr.y + 50.0, w: cr.w - 4.0, h: 16.0 },
                        brush,
                        fg,
                    );
                    any_marquee |= self.draw_marquee_text(
                        dc,
                        &dev.name,
                        &self.fmt_exp_tiny_center,
                        &self.fmt_exp_tiny_scroll,
                        0,
                        Rect { x: cr.x + 4.0, y: cr.y + 67.0, w: cr.w - 8.0, h: 14.0 },
                        brush,
                        muted,
                        marquee_elapsed,
                    );
                }
                draw_battery_scroll_indicator(
                    dc,
                    brush,
                    Rect { x: pill.x + pad_x, y: body_top + body_h + 3.5, w: inner_w, h: 2.2 },
                    start,
                    visible,
                    batt.devices.len(),
                    is_dark,
                    alpha,
                );
            }
            BatteryExpandedStyle::DetailList => {
                let shown = &batt.devices[start..(start + visible).min(batt.devices.len())];
                let marquee_elapsed = self.resolve_marquee_elapsed(
                    motion_on,
                    anim_time,
                    1,
                    start,
                    shown.iter().map(|d| d.name.as_str()),
                );
                let row_w = if max_s > 0 { (inner_w - 6.0).max(120.0) } else { inner_w };
                let row_h = (body_h / 3.0).clamp(24.0, 30.0);
                for (i, dev) in shown.iter().enumerate() {
                    let rr = Rect {
                        x: pill.x + pad_x,
                        y: body_top + (i as f32) * row_h,
                        w: row_w,
                        h: row_h,
                    };
                    let accent = battery_semantic_color(dev.percent, dev.charging, is_dark, alpha);
                    let cy = rr.y + rr.h * 0.5;
                    self.draw_battery_device_glyph(dc, brush, dev.kind, rr.x + 9.0, cy, 5.4, fg);
                    let badge_w = 28.0;
                    let pct_w = 36.0;
                    let bar_w = (rr.w * 0.26).clamp(50.0, 86.0);
                    let pct_x = rr.x + rr.w - pct_w;
                    let bar_x = pct_x - bar_w - 8.0;
                    let badge_x = bar_x - badge_w - 6.0;
                    let name_w = (badge_x - (rr.x + 22.0) - 4.0).max(40.0);

                    any_marquee |= self.draw_marquee_text(
                        dc,
                        &dev.name,
                        &self.fmt_clip_row,
                        &self.fmt_single_lead,
                        1,
                        Rect { x: rr.x + 22.0, y: rr.y - 0.5, w: name_w, h: rr.h },
                        brush,
                        fg,
                        marquee_elapsed,
                    );
                    self.draw_direct_text(
                        dc,
                        dev.transport.badge(),
                        &self.fmt_exp_tiny_center,
                        Rect { x: badge_x, y: rr.y, w: badge_w, h: rr.h },
                        brush,
                        muted,
                    );
                    let bar_h = 4.5;
                    let bar_y = cy - bar_h * 0.5;
                    fill_rounded_pill(dc, brush, Rect { x: bar_x, y: bar_y, w: bar_w, h: bar_h }, 2.25, track);
                    if dev.percent > 0 {
                        let fw = (bar_w * (dev.percent as f32 / 100.0)).max(4.5);
                        fill_rounded_pill(dc, brush, Rect { x: bar_x, y: bar_y, w: fw, h: bar_h }, 2.25, accent);
                    }
                    let pct_s = if dev.charging { format!("⚡{}%", dev.percent) } else { format!("{}%", dev.percent) };
                    self.draw_direct_text(dc, &pct_s, &self.fmt_single_trail, Rect { x: pct_x, y: rr.y - 0.5, w: pct_w, h: rr.h }, brush, fg);
                }
                draw_battery_scroll_indicator(dc, brush, vert_track(row_h), start, visible, batt.devices.len(), is_dark, alpha);
            }
            BatteryExpandedStyle::HeroSplit => {
                let Some(hero) = hero else { return; };
                let (mut others_buf, mut others_len) = ([hero; 3], 0usize);
                for d in batt.devices.iter().filter(|d| d.id != hero.id).skip(start).take(visible) {
                    others_buf[others_len] = d;
                    others_len += 1;
                }
                let others = &others_buf[..others_len];
                let marquee_elapsed = self.resolve_marquee_elapsed(
                    motion_on,
                    anim_time,
                    2,
                    start,
                    std::iter::once(hero.name.as_str()).chain(others.iter().map(|d| d.name.as_str())),
                );
                let left_w = inner_w * 0.46;
                let right_x = pill.x + pad_x + left_w + 10.0;
                let right_w =
                    (pill.x + pill.w - pad_x - right_x - if max_s > 0 { 5.0 } else { 0.0 }).max(80.0);
                let lr = Rect { x: pill.x + pad_x, y: body_top, w: left_w - 6.0, h: body_h };
                let hero_accent = battery_semantic_color(hero.percent, hero.charging, is_dark, alpha);

                let num_s = format!("{}", hero.percent);
                self.draw_direct_text(
                    dc,
                    &num_s,
                    &self.fmt_exp_card_num,
                    Rect { x: lr.x, y: lr.y + 8.0, w: 62.0, h: 28.0 },
                    brush,
                    fg,
                );
                self.draw_direct_text(
                    dc,
                    if hero.charging { crate::i18n::pick("% 充电中", "% Charging") } else { "%" },
                    &self.fmt_exp_unit,
                    Rect { x: lr.x + (num_s.len() as f32) * 13.0, y: lr.y + 17.0, w: 56.0, h: 16.0 },
                    brush,
                    hero_accent,
                );
                self.draw_battery_ring(
                    dc,
                    brush,
                    lr.x + lr.w - 15.0,
                    lr.y + 24.0,
                    13.0,
                    2.6,
                    hero.percent,
                    track,
                    hero_accent,
                );
                self.draw_battery_device_glyph(dc, brush, hero.kind, lr.x + lr.w - 15.0, lr.y + 24.0, 5.4, fg);
                any_marquee |= self.draw_marquee_text(
                    dc,
                    &hero.name,
                    &self.fmt_clip_row,
                    &self.fmt_single_lead,
                    1,
                    Rect { x: lr.x, y: lr.y + lr.h - 32.0, w: lr.w, h: 16.0 },
                    brush,
                    fg,
                    marquee_elapsed,
                );
                self.draw_direct_text(
                    dc,
                    &format!("{} · {}", hero.transport.badge(), hero.kind.short_label()),
                    &self.fmt_exp_tiny_left,
                    Rect { x: lr.x, y: lr.y + lr.h - 15.0, w: lr.w, h: 12.0 },
                    brush,
                    muted,
                );

                if others.is_empty() {
                    self.draw_direct_text(
                        dc,
                        "仅当前 1 台设备在线",
                        &self.fmt_exp_tiny_center,
                        Rect { x: right_x, y: body_top + body_h * 0.5 - 8.0, w: right_w, h: 16.0 },
                        brush,
                        muted,
                    );
                } else {
                    let rh = (body_h / 3.0).clamp(24.0, 30.0);
                    for (i, dev) in others.iter().enumerate() {
                        let rr = Rect {
                            x: right_x,
                            y: body_top + (i as f32) * rh,
                            w: right_w,
                            h: rh,
                        };
                        let acc = battery_semantic_color(dev.percent, dev.charging, is_dark, alpha);
                        let cy = rr.y + rr.h * 0.5;
                        self.draw_battery_device_glyph(dc, brush, dev.kind, rr.x + 8.0, cy, 4.8, fg);
                        any_marquee |= self.draw_marquee_text(
                            dc,
                            &dev.name,
                            &self.fmt_clip_row,
                            &self.fmt_single_lead,
                            1,
                            Rect { x: rr.x + 19.0, y: rr.y - 0.5, w: (rr.w - 60.0).max(32.0), h: rr.h },
                            brush,
                            fg,
                            marquee_elapsed,
                        );
                        self.draw_direct_text(
                            dc,
                            &format!("{}%", dev.percent),
                            &self.fmt_single_trail,
                            Rect { x: rr.x + rr.w - 36.0, y: rr.y - 0.5, w: 36.0, h: rr.h },
                            brush,
                            acc,
                        );
                    }
                    draw_battery_scroll_indicator(
                        dc,
                        brush,
                        vert_track(rh),
                        start,
                        visible,
                        others_total,
                        is_dark,
                        alpha,
                    );
                }
            }
        }
        self.battery_card.borrow_mut().marquee_needed = any_marquee;
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_battery_ring(
        &self,
        dc: &ID2D1DeviceContext5,
        brush: &ID2D1SolidColorBrush,
        cx: f32,
        cy: f32,
        r: f32,
        stroke_w: f32,
        percent: u8,
        track: D2D1_COLOR_F,
        accent: D2D1_COLOR_F,
    ) {
        unsafe {
            brush.SetColor(&track);
            dc.DrawEllipse(
                &D2D1_ELLIPSE {
                    point: D2D_POINT_2F { x: cx, y: cy },
                    radiusX: r,
                    radiusY: r,
                },
                brush,
                stroke_w,
                None,
            );
            if percent == 0 {
                return;
            }
            if percent >= 100 {
                brush.SetColor(&accent);
                dc.DrawEllipse(
                    &D2D1_ELLIPSE {
                        point: D2D_POINT_2F { x: cx, y: cy },
                        radiusX: r,
                        radiusY: r,
                    },
                    brush,
                    stroke_w,
                    None,
                );
                return;
            }
            let Some(factory) = &self.d2d_factory else {
                return;
            };
            let Ok(geo) = factory.CreatePathGeometry() else {
                return;
            };
            let Ok(sink) = geo.Open() else {
                return;
            };
            let frac = (percent as f32 / 100.0).clamp(0.01, 0.995);
            let start_ang = -FRAC_PI_2;
            let end_ang = start_ang + frac * std::f32::consts::TAU;
            let sx = cx + r * start_ang.cos();
            let sy = cy + r * start_ang.sin();
            let ex = cx + r * end_ang.cos();
            let ey = cy + r * end_ang.sin();
            sink.BeginFigure(D2D_POINT_2F { x: sx, y: sy }, D2D1_FIGURE_BEGIN_HOLLOW);
            sink.AddArc(&D2D1_ARC_SEGMENT {
                point: D2D_POINT_2F { x: ex, y: ey },
                size: D2D_SIZE_F { width: r, height: r },
                rotationAngle: 0.0,
                sweepDirection: D2D1_SWEEP_DIRECTION_CLOCKWISE,
                arcSize: if frac > 0.5 {
                    D2D1_ARC_SIZE_LARGE
                } else {
                    D2D1_ARC_SIZE_SMALL
                },
            });
            sink.EndFigure(D2D1_FIGURE_END_OPEN);
            if sink.Close().is_ok() {
                brush.SetColor(&accent);
                dc.DrawGeometry(&geo, brush, stroke_w, self.round_stroke.as_ref());
            }
        }
    }

    fn draw_mini_bolt(
        &self,
        dc: &ID2D1DeviceContext5,
        brush: &ID2D1SolidColorBrush,
        cx: f32,
        cy: f32,
        s: f32,
        col: D2D1_COLOR_F,
    ) {
        unsafe {
            brush.SetColor(&col);
            let p0 = D2D_POINT_2F { x: cx + s * 0.2, y: cy - s };
            let p1 = D2D_POINT_2F { x: cx - s * 0.55, y: cy + s * 0.08 };
            let p2 = D2D_POINT_2F { x: cx + s * 0.45, y: cy - s * 0.08 };
            let p3 = D2D_POINT_2F { x: cx - s * 0.2, y: cy + s };
            dc.DrawLine(p0, p1, brush, 1.15, self.round_stroke.as_ref());
            dc.DrawLine(p1, p2, brush, 1.15, self.round_stroke.as_ref());
            dc.DrawLine(p2, p3, brush, 1.15, self.round_stroke.as_ref());
        }
    }

    fn draw_battery_device_glyph(
        &self,
        dc: &ID2D1DeviceContext5,
        brush: &ID2D1SolidColorBrush,
        kind: BatteryDeviceKind,
        cx: f32,
        cy: f32,
        r: f32,
        col: D2D1_COLOR_F,
    ) {
        unsafe {
            brush.SetColor(&col);
            let sw = (r * 0.22).clamp(0.95, 1.35);
            match kind {
                BatteryDeviceKind::Laptop => {
                    let w = r * 1.45;
                    let h = r * 0.95;
                    dc.DrawRoundedRectangle(
                        &D2D1_ROUNDED_RECT {
                            rect: D2D_RECT_F {
                                left: cx - w * 0.5,
                                top: cy - h * 0.58,
                                right: cx + w * 0.5,
                                bottom: cy + h * 0.32,
                            },
                            radiusX: 1.0,
                            radiusY: 1.0,
                        },
                        brush,
                        sw,
                        None,
                    );
                    dc.DrawLine(
                        D2D_POINT_2F { x: cx - w * 0.68, y: cy + h * 0.58 },
                        D2D_POINT_2F { x: cx + w * 0.68, y: cy + h * 0.58 },
                        brush,
                        sw,
                        self.round_stroke.as_ref(),
                    );
                }
                BatteryDeviceKind::Mouse => {
                    let w = r * 1.05;
                    let h = r * 1.5;
                    dc.DrawRoundedRectangle(
                        &D2D1_ROUNDED_RECT {
                            rect: D2D_RECT_F {
                                left: cx - w * 0.5,
                                top: cy - h * 0.5,
                                right: cx + w * 0.5,
                                bottom: cy + h * 0.5,
                            },
                            radiusX: w * 0.48,
                            radiusY: w * 0.48,
                        },
                        brush,
                        sw,
                        None,
                    );
                    dc.DrawLine(
                        D2D_POINT_2F { x: cx, y: cy - h * 0.25 },
                        D2D_POINT_2F { x: cx, y: cy - h * 0.02 },
                        brush,
                        sw,
                        self.round_stroke.as_ref(),
                    );
                }
                BatteryDeviceKind::Keyboard => {
                    let w = r * 1.6;
                    let h = r * 1.0;
                    dc.DrawRoundedRectangle(
                        &D2D1_ROUNDED_RECT {
                            rect: D2D_RECT_F {
                                left: cx - w * 0.5,
                                top: cy - h * 0.5,
                                right: cx + w * 0.5,
                                bottom: cy + h * 0.5,
                            },
                            radiusX: 1.4,
                            radiusY: 1.4,
                        },
                        brush,
                        sw,
                        None,
                    );
                    dc.DrawLine(
                        D2D_POINT_2F { x: cx - w * 0.26, y: cy + h * 0.18 },
                        D2D_POINT_2F { x: cx + w * 0.26, y: cy + h * 0.18 },
                        brush,
                        sw,
                        self.round_stroke.as_ref(),
                    );
                }
                BatteryDeviceKind::Headset => {
                    let arc_r = r * 0.72;
                    dc.DrawEllipse(
                        &D2D1_ELLIPSE {
                            point: D2D_POINT_2F { x: cx - arc_r * 0.75, y: cy + r * 0.25 },
                            radiusX: r * 0.26,
                            radiusY: r * 0.42,
                        },
                        brush,
                        sw,
                        None,
                    );
                    dc.DrawEllipse(
                        &D2D1_ELLIPSE {
                            point: D2D_POINT_2F { x: cx + arc_r * 0.75, y: cy + r * 0.25 },
                            radiusX: r * 0.26,
                            radiusY: r * 0.42,
                        },
                        brush,
                        sw,
                        None,
                    );
                    dc.DrawLine(
                        D2D_POINT_2F { x: cx - arc_r * 0.75, y: cy - r * 0.32 },
                        D2D_POINT_2F { x: cx + arc_r * 0.75, y: cy - r * 0.32 },
                        brush,
                        sw,
                        self.round_stroke.as_ref(),
                    );
                }
                BatteryDeviceKind::Gamepad => {
                    let w = r * 1.65;
                    let h = r * 1.05;
                    dc.DrawRoundedRectangle(
                        &D2D1_ROUNDED_RECT {
                            rect: D2D_RECT_F {
                                left: cx - w * 0.5,
                                top: cy - h * 0.5,
                                right: cx + w * 0.5,
                                bottom: cy + h * 0.5,
                            },
                            radiusX: h * 0.48,
                            radiusY: h * 0.48,
                        },
                        brush,
                        sw,
                        None,
                    );
                    if r >= 4.0 {
                        let dpad_x = cx - w * 0.22;
                        let dpad_r = r * 0.20;
                        let inner_sw = (sw * 0.85).max(0.85);
                        dc.DrawLine(
                            D2D_POINT_2F { x: dpad_x - dpad_r, y: cy },
                            D2D_POINT_2F { x: dpad_x + dpad_r, y: cy },
                            brush,
                            inner_sw,
                            self.round_stroke.as_ref(),
                        );
                        dc.DrawLine(
                            D2D_POINT_2F { x: dpad_x, y: cy - dpad_r },
                            D2D_POINT_2F { x: dpad_x, y: cy + dpad_r },
                            brush,
                            inner_sw,
                            self.round_stroke.as_ref(),
                        );
                        let dot = (r * 0.115).clamp(0.55, 0.9);
                        dc.FillEllipse(
                            &D2D1_ELLIPSE {
                                point: D2D_POINT_2F { x: cx + w * 0.17, y: cy - h * 0.13 },
                                radiusX: dot,
                                radiusY: dot,
                            },
                            brush,
                        );
                        dc.FillEllipse(
                            &D2D1_ELLIPSE {
                                point: D2D_POINT_2F { x: cx + w * 0.29, y: cy + h * 0.12 },
                                radiusX: dot,
                                radiusY: dot,
                            },
                            brush,
                        );
                    } else {
                        let dot = (r * 0.18).clamp(0.55, 0.75);
                        dc.FillEllipse(
                            &D2D1_ELLIPSE {
                                point: D2D_POINT_2F { x: cx - w * 0.20, y: cy },
                                radiusX: dot,
                                radiusY: dot,
                            },
                            brush,
                        );
                        dc.FillEllipse(
                            &D2D1_ELLIPSE {
                                point: D2D_POINT_2F { x: cx + w * 0.20, y: cy },
                                radiusX: dot,
                                radiusY: dot,
                            },
                            brush,
                        );
                    }
                }
                BatteryDeviceKind::Generic => {
                    dc.DrawRoundedRectangle(
                        &D2D1_ROUNDED_RECT {
                            rect: D2D_RECT_F {
                                left: cx - r * 0.78,
                                top: cy - r * 0.48,
                                right: cx + r * 0.78,
                                bottom: cy + r * 0.48,
                            },
                            radiusX: r * 0.45,
                            radiusY: r * 0.45,
                        },
                        brush,
                        sw,
                        None,
                    );
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_calendar_widget(
        &self,
        dc: &ID2D1DeviceContext5,
        brush: &ID2D1SolidColorBrush,
        cal: &CalendarSnapshot,
        slot: Rect,
        is_dark: bool,
        alpha: f32,
    ) {
        let fg = primary_text_color(is_dark, alpha);
        let muted = secondary_text_color(is_dark, alpha);
        let cy = slot.y + slot.h * 0.5;
        let lbl = if cal.compact_label.is_empty() {
            "无日程"
        } else {
            cal.compact_label.as_str()
        };
        if cal.compact_suffix.is_empty() {
            self.draw_direct_text(
                dc,
                lbl,
                &self.fmt_single_center,
                Rect {
                    x: slot.x + 2.0,
                    y: single_line_y(cy),
                    w: (slot.w - 4.0).max(28.0),
                    h: SINGLE_LINE_H,
                },
                brush,
                if cal.has_upcoming { fg } else { muted },
            );
        } else {
            let gap = 5.0;
            let suf_w = self
                .measure_text_width(&cal.compact_suffix, &self.fmt_single_lead, 120.0)
                .clamp(22.0, (slot.w - 22.0).max(22.0));
            let max_title_w = (slot.w - suf_w - gap - 4.0).max(16.0);
            let actual_title_w = self
                .measure_text_width(lbl, &self.fmt_clip_row, max_title_w)
                .min(max_title_w);
            let total_w = actual_title_w + gap + suf_w;
            let start_x = slot.x + ((slot.w - total_w) * 0.5).max(2.0);
            self.draw_direct_text(
                dc,
                lbl,
                &self.fmt_clip_row,
                Rect {
                    x: start_x,
                    y: single_line_y(cy),
                    w: actual_title_w + 1.5,
                    h: SINGLE_LINE_H,
                },
                brush,
                fg,
            );
            self.draw_direct_text(
                dc,
                &cal.compact_suffix,
                &self.fmt_single_lead,
                Rect {
                    x: start_x + actual_title_w + gap,
                    y: single_line_y(cy),
                    w: suf_w + 2.0,
                    h: SINGLE_LINE_H,
                },
                brush,
                muted,
            );
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_expanded_calendar(
        &self,
        dc: &ID2D1DeviceContext5,
        brush: &ID2D1SolidColorBrush,
        cfg: &AppConfig,
        cal: &CalendarSnapshot,
        pill: Rect,
        is_dark: bool,
        alpha: f32,
        view_mode: CalendarViewMode,
        view_ym: (i32, u8),
        selected_ymd: (i32, u8, u8),
        scroll_offset: usize,
        hover: CalendarHit,
        layout: &mut CalendarCardLayout,
    ) {
        layout.clear();
        let fg = primary_text_color(is_dark, alpha);
        let muted = secondary_text_color(is_dark, alpha);
        let inv_bg = if is_dark {
            rgba(0.96, 0.96, 0.97, 0.94 * alpha)
        } else {
            rgba(0.09, 0.09, 0.11, 0.92 * alpha)
        };
        let inv_fg = if is_dark {
            rgba(0.07, 0.07, 0.09, 0.98 * alpha)
        } else {
            rgba(0.98, 0.98, 0.99, 0.98 * alpha)
        };
        let flat_surface = |hovered: bool| -> D2D1_COLOR_F {
            let a = if hovered {
                if is_dark { 0.12 } else { 0.09 }
            } else if is_dark {
                0.055
            } else {
                0.045
            };
            if is_dark {
                rgba(1.0, 1.0, 1.0, a * alpha)
            } else {
                rgba(0.0, 0.0, 0.0, a * alpha)
            }
        };

        let pad_x = 16.0;
        let inner_w = (pill.w - pad_x * 2.0).max(240.0);
        let (vy, vm) = view_ym;
        let (sy, sm, sd) = selected_ymd;
        let decade_start = (vy / 12) * 12;

        let hdr_y = pill.y + 13.0;
        let hdr_title = match view_mode {
            CalendarViewMode::Day => if crate::i18n::is_english() {
                const MON: [&str; 12] = ["Jan","Feb","Mar","Apr","May","Jun","Jul","Aug","Sep","Oct","Nov","Dec"];
                format!("{} {}", MON[(vm.saturating_sub(1) as usize).min(11)], vy)
            } else {
                format!("{}年{}月", vy, vm)
            },
            CalendarViewMode::Month => if crate::i18n::is_english() {
                format!("{}", vy)
            } else {
                format!("{}年", vy)
            },
            CalendarViewMode::Year => format!("{} - {}", decade_start, decade_start + 11),
        };
        let text_w = self.measure_text_width(&hdr_title, &self.fmt_exp_hdr_bold, 110.0);
        let has_drill = view_mode != CalendarViewMode::Year;
        let drill_w = (text_w + if has_drill { 20.0 } else { 8.0 }).clamp(58.0, 116.0);
        let drill_r = Rect { x: pill.x + pad_x - 4.0, y: hdr_y, w: drill_w, h: 22.0 };
        if has_drill {
            layout.zones.push((CalendarHit::DrillUp, drill_r));
            if hover == CalendarHit::DrillUp {
                let bg = flat_surface(true);
                unsafe {
                    brush.SetColor(&bg);
                    dc.FillRoundedRectangle(
                        &D2D1_ROUNDED_RECT { rect: drill_r.d2d(), radiusX: 5.5, radiusY: 5.5 },
                        brush,
                    );
                }
            }
        }
        self.draw_direct_text(
            dc,
            &hdr_title,
            &self.fmt_exp_hdr_bold,
            Rect { x: pill.x + pad_x, y: hdr_y + 0.5, w: text_w + 4.0, h: 20.0 },
            brush,
            fg,
        );
        if has_drill {
            let ax = pill.x + pad_x + text_w + 5.0;
            let ay = hdr_y + 11.0;
            let chev_col = if hover == CalendarHit::DrillUp { fg } else { muted };
            unsafe {
                brush.SetColor(&chev_col);
                dc.DrawLine(
                    D2D_POINT_2F { x: ax, y: ay - 1.8 },
                    D2D_POINT_2F { x: ax + 3.6, y: ay + 2.0 },
                    brush,
                    1.45,
                    self.round_stroke.as_ref(),
                );
                dc.DrawLine(
                    D2D_POINT_2F { x: ax + 3.6, y: ay + 2.0 },
                    D2D_POINT_2F { x: ax + 7.2, y: ay - 1.8 },
                    brush,
                    1.45,
                    self.round_stroke.as_ref(),
                );
            }
        }

        let nav_x = drill_r.x + drill_r.w + 6.0;
        let btn_prev = Rect { x: nav_x, y: hdr_y + 1.0, w: 24.0, h: 20.0 };
        let btn_today = Rect { x: btn_prev.x + btn_prev.w + 4.0, y: hdr_y + 1.0, w: 38.0, h: 20.0 };
        let btn_next = Rect { x: btn_today.x + btn_today.w + 4.0, y: hdr_y + 1.0, w: 24.0, h: 20.0 };
        layout.zones.push((CalendarHit::PrevPage, btn_prev));
        layout.zones.push((CalendarHit::Today, btn_today));
        layout.zones.push((CalendarHit::NextPage, btn_next));

        for (rect, label, hit_kind) in [
            (btn_prev, "‹", CalendarHit::PrevPage),
            (btn_today, "今天", CalendarHit::Today),
            (btn_next, "›", CalendarHit::NextPage),
        ] {
            let bg = flat_surface(hover == hit_kind);
            unsafe {
                brush.SetColor(&bg);
                dc.FillRoundedRectangle(
                    &D2D1_ROUNDED_RECT { rect: rect.d2d(), radiusX: 5.5, radiusY: 5.5 },
                    brush,
                );
            }
            self.draw_direct_text(
                dc,
                label,
                &self.fmt_exp_btn,
                Rect { y: rect.y - 0.5, ..rect },
                brush,
                if hover == hit_kind { fg } else { muted },
            );
        }

        let events = cal.events_for_date(cfg, sy, sm, sd);
        let hero_idx = events.iter().position(|e| !e.done);
        let rem_len = if hero_idx.is_some() {
            events.len().saturating_sub(1)
        } else {
            events.len()
        };
        let visible_slots_hdr = if hero_idx.is_some() { 4usize } else { 6usize };
        let max_scroll_hdr = rem_len.saturating_sub(visible_slots_hdr);
        let scroll_start_hdr = scroll_offset.min(max_scroll_hdr);
        let wd_names = ["周一", "周二", "周三", "周四", "周五", "周六", "周日"];
        let wd_str = wd_names[crate::calendar::weekday_mon0(sy, sm, sd) as usize];
        let is_sel_today = selected_ymd == cal.today;
        let count_part = if max_scroll_hdr > 0 {
            let shown_from = scroll_start_hdr + 1 + usize::from(hero_idx.is_some());
            let shown_to = (shown_from + visible_slots_hdr - 1).min(events.len());
            if crate::i18n::is_english() {
                format!("{}-{} / {}", shown_from, shown_to, events.len())
            } else {
                format!("{}-{} / {} 项", shown_from, shown_to, events.len())
            }
        } else if crate::i18n::is_english() {
            format!("{} events", events.len())
        } else {
            format!("{} 项", events.len())
        };
        let right_hdr = if is_sel_today {
            if crate::i18n::is_english() {
                format!("Today · {sm:02}/{sd:02} {} · {count_part}", crate::i18n::tr(wd_str))
            } else {
                format!("今天 · {}月{}日 {} · {}", sm, sd, wd_str, count_part)
            }
        } else if crate::i18n::is_english() {
            format!("{sm:02}/{sd:02} {} · {count_part}", crate::i18n::tr(wd_str))
        } else {
            format!("{}月{}日 {} · {}", sm, sd, wd_str, count_part)
        };
        let right_end = pill.x + pill.w - 44.0;
        let hdr_right_x = btn_next.x + btn_next.w + 10.0;
        if right_end > hdr_right_x + 60.0 {
            self.draw_direct_text(
                dc,
                &right_hdr,
                &self.fmt_exp_right_sub,
                Rect { x: hdr_right_x, y: hdr_y + 2.0, w: right_end - hdr_right_x, h: 18.0 },
                brush,
                muted,
            );
        }

        let body_top = pill.y + 44.0;
        let body_h = (pill.h - 58.0).max(120.0);
        let col_gap = 18.0;
        let left_w = ((inner_w - col_gap) * 0.49).clamp(180.0, 290.0);
        let right_x = pill.x + pad_x + left_w + col_gap;
        let right_w = (pill.x + pill.w - pad_x - right_x).max(160.0);

        match view_mode {
            CalendarViewMode::Day => {
                let week_hdr_h = 18.0;
                let cell_w = left_w / 7.0;
                let cell_h = ((body_h - week_hdr_h) / 6.0).clamp(24.0, 34.0);
                for (i, wlbl) in ["一", "二", "三", "四", "五", "六", "日"].iter().enumerate() {
                    self.draw_direct_text(
                        dc,
                        wlbl,
                        &self.fmt_exp_tiny_center,
                        Rect {
                            x: pill.x + pad_x + (i as f32) * cell_w,
                            y: body_top,
                            w: cell_w,
                            h: week_hdr_h,
                        },
                        brush,
                        muted,
                    );
                }

                let first_wd = crate::calendar::weekday_mon0(vy, vm, 1) as usize;
                let dim = crate::calendar::days_in_month(vy, vm);
                let event_mask = cal.month_event_mask(cfg, vy, vm);
                let grid_top = body_top + week_hdr_h + 2.0;

                for day in 1..=dim {
                    let slot_idx = first_wd + (day as usize - 1);
                    let row = slot_idx / 7;
                    let col = slot_idx % 7;
                    if row >= 6 {
                        break;
                    }
                    let cell = Rect {
                        x: pill.x + pad_x + (col as f32) * cell_w,
                        y: grid_top + (row as f32) * cell_h,
                        w: cell_w,
                        h: cell_h,
                    };
                    let hit = CalendarHit::SelectDay(day);
                    layout.zones.push((hit, cell));

                    let is_today = (vy, vm, day) == cal.today;
                    let is_sel = (vy, vm, day) == selected_ymd;
                    let is_hov = hover == hit;
                    let has_evt = (event_mask & (1u32 << day)) != 0;

                    let cx = cell.x + cell.w * 0.5;
                    let pill_r = (cell_h * 0.30).clamp(8.5, 9.5);
                    let cy = cell.y + pill_r + 2.0;
                    let dot_y = (cy + pill_r + 3.6).min(cell.y + cell.h - 2.6);

                    unsafe {
                        if is_sel {
                            brush.SetColor(&inv_bg);
                            dc.FillEllipse(
                                &D2D1_ELLIPSE {
                                    point: D2D_POINT_2F { x: cx, y: cy },
                                    radiusX: pill_r,
                                    radiusY: pill_r,
                                },
                                brush,
                            );
                        } else if is_hov {
                            let hbg = flat_surface(true);
                            brush.SetColor(&hbg);
                            dc.FillEllipse(
                                &D2D1_ELLIPSE {
                                    point: D2D_POINT_2F { x: cx, y: cy },
                                    radiusX: pill_r,
                                    radiusY: pill_r,
                                },
                                brush,
                            );
                        }
                        if is_today && !is_sel {
                            brush.SetColor(&fg);
                            dc.DrawEllipse(
                                &D2D1_ELLIPSE {
                                    point: D2D_POINT_2F { x: cx, y: cy },
                                    radiusX: pill_r,
                                    radiusY: pill_r,
                                },
                                brush,
                                1.0,
                                None,
                            );
                        }
                    }

                    let dtxt = format!("{}", day);
                    self.draw_direct_text(
                        dc,
                        &dtxt,
                        &self.fmt_single_center,
                        Rect { x: cell.x, y: cy - 8.5, w: cell.w, h: 17.0 },
                        brush,
                        if is_sel {
                            inv_fg
                        } else if is_today {
                            fg
                        } else if col >= 5 {
                            muted
                        } else {
                            fg
                        },
                    );

                    if has_evt {
                        unsafe {
                            brush.SetColor(&fg);
                            dc.FillEllipse(
                                &D2D1_ELLIPSE {
                                    point: D2D_POINT_2F { x: cx, y: dot_y },
                                    radiusX: 1.7,
                                    radiusY: 1.7,
                                },
                                brush,
                            );
                        }
                    }
                }
            }
            CalendarViewMode::Month => {
                let cols = 4usize;
                let rows = 3usize;
                let gap = 8.0;
                let mw = (left_w - gap * (cols as f32 - 1.0)) / cols as f32;
                let mh = ((body_h - gap * (rows as f32 - 1.0)) / rows as f32).clamp(38.0, 58.0);
                let month_mask = cal.year_event_months_mask(cfg, vy);

                for m in 1..=12u8 {
                    let idx = (m - 1) as usize;
                    let r = idx / cols;
                    let c = idx % cols;
                    let mr = Rect {
                        x: pill.x + pad_x + (c as f32) * (mw + gap),
                        y: body_top + (r as f32) * (mh + gap),
                        w: mw,
                        h: mh,
                    };
                    let hit = CalendarHit::SelectMonth(m);
                    layout.zones.push((hit, mr));
                    let is_cur = (vy, m) == (cal.today.0, cal.today.1);
                    let is_sel = m == vm;
                    let is_hov = hover == hit;
                    let has_evt = (month_mask & (1u16 << m)) != 0;

                    unsafe {
                        let rr = D2D1_ROUNDED_RECT { rect: mr.d2d(), radiusX: 8.0, radiusY: 8.0 };
                        if is_sel {
                            brush.SetColor(&inv_bg);
                            dc.FillRoundedRectangle(&rr, brush);
                        } else if is_hov {
                            let bg = flat_surface(true);
                            brush.SetColor(&bg);
                            dc.FillRoundedRectangle(&rr, brush);
                        }
                        if is_cur && !is_sel {
                            brush.SetColor(&fg);
                            dc.DrawRoundedRectangle(&rr, brush, 1.0, None);
                        }
                    }
                    let lbl = if crate::i18n::is_english() {
            const MON: [&str; 12] = ["Jan","Feb","Mar","Apr","May","Jun","Jul","Aug","Sep","Oct","Nov","Dec"];
            MON[(m.saturating_sub(1) as usize).min(11)].to_string()
        } else {
            format!("{}月", m)
        };
                    self.draw_direct_text(
                        dc,
                        &lbl,
                        &self.fmt_single_center,
                        Rect { x: mr.x, y: mr.y + mr.h * 0.5 - 9.0, w: mr.w, h: 17.0 },
                        brush,
                        if is_sel { inv_fg } else { fg },
                    );
                    if has_evt {
                        unsafe {
                            brush.SetColor(if is_sel { &inv_fg } else { &fg });
                            dc.FillEllipse(
                                &D2D1_ELLIPSE {
                                    point: D2D_POINT_2F { x: mr.x + mr.w * 0.5, y: mr.y + mr.h - 6.0 },
                                    radiusX: 1.7,
                                    radiusY: 1.7,
                                },
                                brush,
                            );
                        }
                    }
                }
            }
            CalendarViewMode::Year => {
                let cols = 4usize;
                let rows = 3usize;
                let gap = 8.0;
                let yw = (left_w - gap * (cols as f32 - 1.0)) / cols as f32;
                let yh = ((body_h - gap * (rows as f32 - 1.0)) / rows as f32).clamp(38.0, 58.0);

                for idx in 0..12usize {
                    let yr = decade_start + idx as i32;
                    let r = idx / cols;
                    let c = idx % cols;
                    let yr_r = Rect {
                        x: pill.x + pad_x + (c as f32) * (yw + gap),
                        y: body_top + (r as f32) * (yh + gap),
                        w: yw,
                        h: yh,
                    };
                    let hit = CalendarHit::SelectYear(yr);
                    layout.zones.push((hit, yr_r));
                    let is_cur = yr == cal.today.0;
                    let is_sel = yr == vy;
                    let is_hov = hover == hit;

                    unsafe {
                        let rr = D2D1_ROUNDED_RECT { rect: yr_r.d2d(), radiusX: 8.0, radiusY: 8.0 };
                        if is_sel {
                            brush.SetColor(&inv_bg);
                            dc.FillRoundedRectangle(&rr, brush);
                        } else if is_hov {
                            let bg = flat_surface(true);
                            brush.SetColor(&bg);
                            dc.FillRoundedRectangle(&rr, brush);
                        }
                        if is_cur && !is_sel {
                            brush.SetColor(&fg);
                            dc.DrawRoundedRectangle(&rr, brush, 1.0, None);
                        }
                    }
                    let lbl = format!("{}", yr);
                    self.draw_direct_text(
                        dc,
                        &lbl,
                        &self.fmt_single_center,
                        Rect { x: yr_r.x, y: yr_r.y + yr_r.h * 0.5 - 8.5, w: yr_r.w, h: 17.0 },
                        brush,
                        if is_sel { inv_fg } else { fg },
                    );
                }
            }
        }

        if events.is_empty() {
            self.draw_direct_text(
                dc,
                if is_sel_today { "今天暂无日程" } else { "当天暂无日程" },
                &self.fmt_exp_center,
                Rect {
                    x: right_x,
                    y: body_top + body_h * 0.40 - 10.0,
                    w: right_w,
                    h: 20.0,
                },
                brush,
                muted,
            );
            let sub = cal
                .next_upcoming_summary(cfg, sy, sm, sd)
                .unwrap_or_else(|| "在设置 → 日历日程中添加或订阅 ICS".to_string());
            self.draw_direct_text(
                dc,
                &sub,
                &self.fmt_exp_tiny_center,
                Rect {
                    x: right_x,
                    y: body_top + body_h * 0.40 + 13.0,
                    w: right_w,
                    h: 16.0,
                },
                brush,
                muted,
            );
            return;
        }

        let (_, _, _, now_min) = crate::calendar::local_now();
        let hero_idx = if is_sel_today {
            events
                .iter()
                .position(|e| !e.done && !e.is_ended_at(now_min))
                .or_else(|| events.iter().position(|e| !e.done))
        } else {
            events.iter().position(|e| !e.done)
        };
        let mut list_top = body_top;
        let mut remaining_indices: Vec<usize> = (0..events.len()).collect();

        if let Some(hi) = hero_idx {
            let hero = &events[hi];
            remaining_indices.retain(|&idx| idx != hi);
            let hero_h = 54.0;
            let hr = Rect { x: right_x, y: body_top, w: right_w, h: hero_h };
            let hit = hero
                .local_id
                .map(CalendarHit::ToggleDone)
                .unwrap_or(CalendarHit::None);
            if hit != CalendarHit::None {
                layout.zones.push((hit, hr));
            }
            let hovered = hit != CalendarHit::None && hover == hit;
            let bg = flat_surface(hovered);
            unsafe {
                brush.SetColor(&bg);
                dc.FillRoundedRectangle(
                    &D2D1_ROUNDED_RECT { rect: hr.d2d(), radiusX: 9.0, radiusY: 9.0 },
                    brush,
                );
                brush.SetColor(&fg);
                dc.FillRoundedRectangle(
                    &D2D1_ROUNDED_RECT {
                        rect: D2D_RECT_F {
                            left: hr.x + 5.0,
                            top: hr.y + 9.0,
                            right: hr.x + 8.0,
                            bottom: hr.y + hr.h - 9.0,
                        },
                        radiusX: 1.5,
                        radiusY: 1.5,
                    },
                    brush,
                );
            }

            let status_txt = if is_sel_today {
                match hero.start_min {
                    Some(st) => {
                        let diff = st as i32 - now_min as i32;
                        if hero.is_ongoing_at(now_min) {
                            "进行中".to_string()
                        } else if diff > 0 {
                            if crate::i18n::is_english() {
                    format!("In {}", crate::calendar::format_countdown(diff))
                } else {
                    format!("{} 后开始", crate::calendar::format_countdown(diff))
                }
                        } else if hero.is_ended_at(now_min) {
                            "已结束".to_string()
                        } else {
                            "今日日程".to_string()
                        }
                    }
                    None => "今日全天".to_string(),
                }
            } else {
                "接下来".to_string()
            };
            let time_s = hero.time_label();
            let time_box_w = if hero.end_min.is_some() { 86.0 } else { 54.0 };
            self.draw_direct_text(
                dc,
                &status_txt,
                &self.fmt_single_lead,
                Rect {
                    x: hr.x + 15.0,
                    y: hr.y + 6.0,
                    w: (hr.w - time_box_w - 28.0).max(50.0),
                    h: 17.0,
                },
                brush,
                muted,
            );
            self.draw_direct_text(
                dc,
                &time_s,
                &self.fmt_single_trail,
                Rect { x: hr.x + hr.w - time_box_w - 12.0, y: hr.y + 6.0, w: time_box_w, h: 17.0 },
                brush,
                fg,
            );
            self.draw_direct_text(
                dc,
                &hero.title,
                &self.fmt_exp_hdr_bold,
                Rect { x: hr.x + 15.0, y: hr.y + 26.0, w: (hr.w - 28.0).max(60.0), h: 21.0 },
                brush,
                fg,
            );
            list_top = body_top + hero_h + 8.0;
        }

        if remaining_indices.is_empty() {
            return;
        }

        let avail_h = (body_top + body_h - list_top).max(40.0);
        let visible_slots = if hero_idx.is_some() { 4usize } else { 6usize };
        layout.max_scroll = remaining_indices.len().saturating_sub(visible_slots);
        let start = scroll_offset.min(layout.max_scroll);
        let gap = 5.0;
        let row_h = ((avail_h - gap * (visible_slots.saturating_sub(1) as f32)) / visible_slots as f32)
            .clamp(24.0, 32.0);
        let has_scroll = layout.max_scroll > 0;
        let list_w = if has_scroll { right_w - 6.0 } else { right_w };

        for (slot_idx, &ev_idx) in remaining_indices.iter().skip(start).take(visible_slots).enumerate() {
            let ev = &events[ev_idx];
            let rr = Rect {
                x: right_x,
                y: list_top + (slot_idx as f32) * (row_h + gap),
                w: list_w,
                h: row_h,
            };
            let hit = ev
                .local_id
                .map(CalendarHit::ToggleDone)
                .unwrap_or(CalendarHit::None);
            if hit != CalendarHit::None {
                layout.zones.push((hit, rr));
            }
            let hovered = hit != CalendarHit::None && hover == hit;
            let bg = flat_surface(hovered);
            unsafe {
                brush.SetColor(&bg);
                dc.FillRoundedRectangle(
                    &D2D1_ROUNDED_RECT { rect: rr.d2d(), radiusX: 7.0, radiusY: 7.0 },
                    brush,
                );
            }

            let cy = rr.y + rr.h * 0.5;
            let chk_cx = rr.x + 12.0;
            unsafe {
                if ev.done {
                    brush.SetColor(&fg);
                    dc.FillEllipse(
                        &D2D1_ELLIPSE {
                            point: D2D_POINT_2F { x: chk_cx, y: cy },
                            radiusX: 4.6,
                            radiusY: 4.6,
                        },
                        brush,
                    );
                } else {
                    brush.SetColor(&muted);
                    dc.DrawEllipse(
                        &D2D1_ELLIPSE {
                            point: D2D_POINT_2F { x: chk_cx, y: cy },
                            radiusX: 4.6,
                            radiusY: 4.6,
                        },
                        brush,
                        1.0,
                        None,
                    );
                }
            }

            let time_s = ev.time_label();
            let time_x = rr.x + 22.0;
            let time_w = 46.0;
            self.draw_direct_text(
                dc,
                &time_s,
                &self.fmt_single_lead,
                Rect { x: time_x, y: rr.y - 0.5, w: time_w, h: rr.h },
                brush,
                if ev.done { muted } else { fg },
            );

            let tag_w = if ev.from_ics { 26.0 } else { 0.0 };
            let title_x = time_x + time_w + 4.0;
            let title_w = (rr.x + rr.w - title_x - tag_w - 8.0).max(40.0);
            self.draw_direct_text(
                dc,
                &ev.title,
                &self.fmt_clip_row,
                Rect { x: title_x, y: rr.y - 0.5, w: title_w, h: rr.h },
                brush,
                if ev.done { muted } else { fg },
            );

            if ev.from_ics {
                self.draw_direct_text(
                    dc,
                    "订阅",
                    &self.fmt_exp_tiny_center,
                    Rect { x: rr.x + rr.w - 30.0, y: rr.y, w: 26.0, h: rr.h },
                    brush,
                    muted,
                );
            }
        }

        if has_scroll {
            let track_x = right_x + right_w - 2.2;
            let thumb_h = (avail_h * (visible_slots as f32 / remaining_indices.len() as f32))
                .clamp(16.0, avail_h - 6.0);
            let frac = start as f32 / layout.max_scroll.max(1) as f32;
            let thumb_y = list_top + (avail_h - thumb_h) * frac;
            let thumb_col = if is_dark {
                rgba(1.0, 1.0, 1.0, 0.26 * alpha)
            } else {
                rgba(0.0, 0.0, 0.0, 0.24 * alpha)
            };
            unsafe {
                brush.SetColor(&thumb_col);
                dc.FillRoundedRectangle(
                    &D2D1_ROUNDED_RECT {
                        rect: D2D_RECT_F {
                            left: track_x,
                            top: thumb_y,
                            right: track_x + 2.2,
                            bottom: thumb_y + thumb_h,
                        },
                        radiusX: 1.1,
                        radiusY: 1.1,
                    },
                    brush,
                );
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_clipboard_thumb_box(
        &self,
        dc: &ID2D1DeviceContext5,
        brush: &ID2D1SolidColorBrush,
        entry_id: u64,
        thumb: Option<&ClipboardThumb>,
        box_r: Rect,
        rim: D2D1_COLOR_F,
        alpha: f32,
    ) {
        if let Some(t) = thumb {
            let mut cache = self.clip_thumbs.borrow_mut();
            let bmp = cache.entry(entry_id).or_insert_with(|| {
                let props = windows::Win32::Graphics::Direct2D::D2D1_BITMAP_PROPERTIES1 {
                    pixelFormat: windows::Win32::Graphics::Direct2D::Common::D2D1_PIXEL_FORMAT {
                        format: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM,
                        alphaMode: windows::Win32::Graphics::Direct2D::Common::D2D1_ALPHA_MODE_PREMULTIPLIED,
                    },
                    dpiX: 96.0,
                    dpiY: 96.0,
                    ..Default::default()
                };
                let size = windows::Win32::Graphics::Direct2D::Common::D2D_SIZE_U {
                    width: t.width,
                    height: t.height,
                };
                unsafe {
                    dc.CreateBitmap(size, Some(t.pixels.as_ptr().cast()), t.width * 4, &props)
                }
                .expect("clipboard thumb bitmap")
            });
            let scale = (box_r.w / t.width.max(1) as f32).min(box_r.h / t.height.max(1) as f32);
            let dw = (t.width as f32 * scale).max(4.0);
            let dh = (t.height as f32 * scale).max(4.0);
            let dst = D2D_RECT_F {
                left: box_r.x + (box_r.w - dw) * 0.5,
                top: box_r.y + (box_r.h - dh) * 0.5,
                right: box_r.x + (box_r.w + dw) * 0.5,
                bottom: box_r.y + (box_r.h + dh) * 0.5,
            };
            unsafe {
                ID2D1RenderTarget::DrawBitmap(
                    dc,
                    &*bmp,
                    Some(&dst),
                    alpha,
                    D2D1_BITMAP_INTERPOLATION_MODE_LINEAR,
                    None,
                );
                brush.SetColor(&rim);
                dc.DrawRoundedRectangle(
                    &D2D1_ROUNDED_RECT {
                        rect: dst,
                        radiusX: 3.0,
                        radiusY: 3.0,
                    },
                    brush,
                    0.8,
                    None,
                );
            }
        } else {
            unsafe {
                brush.SetColor(&rim);
                dc.DrawRoundedRectangle(
                    &D2D1_ROUNDED_RECT {
                        rect: box_r.d2d(),
                        radiusX: 3.0,
                        radiusY: 3.0,
                    },
                    brush,
                    0.8,
                    None,
                );
            }
        }
    }

    fn draw_flat_clipboard_icon(
        &self,
        dc: &ID2D1DeviceContext5,
        brush: &ID2D1SolidColorBrush,
        cx: f32,
        cy: f32,
        size: f32,
        color: D2D1_COLOR_F,
    ) {
        let w = size * 0.78;
        let h = size * 0.94;
        let left = cx - w * 0.5;
        let top = cy - h * 0.5 + 1.0;
        let clip_w = w * 0.50;
        unsafe {
            brush.SetColor(&color);
            dc.DrawRoundedRectangle(
                &D2D1_ROUNDED_RECT {
                    rect: D2D_RECT_F {
                        left,
                        top,
                        right: left + w,
                        bottom: top + h - 1.0,
                    },
                    radiusX: 2.0,
                    radiusY: 2.0,
                },
                brush,
                1.15,
                None,
            );
            dc.FillRoundedRectangle(
                &D2D1_ROUNDED_RECT {
                    rect: D2D_RECT_F {
                        left: cx - clip_w * 0.5,
                        top: top - 1.4,
                        right: cx + clip_w * 0.5,
                        bottom: top + 1.2,
                    },
                    radiusX: 1.0,
                    radiusY: 1.0,
                },
                brush,
            );
        }
    }

    fn draw_flat_pin_icon(
        &self,
        dc: &ID2D1DeviceContext5,
        brush: &ID2D1SolidColorBrush,
        cx: f32,
        cy: f32,
        filled: bool,
        color: D2D1_COLOR_F,
    ) {
        let stroke = self.round_stroke.as_ref();
        let w_cap = if filled { 1.8 } else { 1.25 };
        unsafe {
            brush.SetColor(&color);
            dc.DrawLine(
                D2D_POINT_2F { x: cx + 0.8, y: cy - 4.2 },
                D2D_POINT_2F { x: cx + 4.2, y: cy - 0.8 },
                brush,
                w_cap,
                stroke,
            );
            dc.DrawLine(
                D2D_POINT_2F { x: cx - 2.6, y: cy - 1.4 },
                D2D_POINT_2F { x: cx + 1.4, y: cy + 2.6 },
                brush,
                w_cap,
                stroke,
            );
            dc.DrawLine(
                D2D_POINT_2F { x: cx + 1.3, y: cy - 3.6 },
                D2D_POINT_2F { x: cx - 1.5, y: cy - 0.5 },
                brush,
                1.15,
                stroke,
            );
            dc.DrawLine(
                D2D_POINT_2F { x: cx + 3.6, y: cy - 1.3 },
                D2D_POINT_2F { x: cx + 0.5, y: cy + 1.5 },
                brush,
                1.15,
                stroke,
            );
            if filled {
                dc.DrawLine(
                    D2D_POINT_2F { x: cx + 2.4, y: cy - 2.4 },
                    D2D_POINT_2F { x: cx - 0.5, y: cy + 0.5 },
                    brush,
                    2.4,
                    stroke,
                );
            }
            dc.DrawLine(
                D2D_POINT_2F { x: cx - 0.8, y: cy + 0.8 },
                D2D_POINT_2F { x: cx - 4.0, y: cy + 4.0 },
                brush,
                1.2,
                stroke,
            );
        }
    }

    fn draw_flat_close_icon(
        &self,
        dc: &ID2D1DeviceContext5,
        brush: &ID2D1SolidColorBrush,
        cx: f32,
        cy: f32,
        color: D2D1_COLOR_F,
    ) {
        let stroke = self.round_stroke.as_ref();
        let d = 2.7;
        unsafe {
            brush.SetColor(&color);
            dc.DrawLine(
                D2D_POINT_2F { x: cx - d, y: cy - d },
                D2D_POINT_2F { x: cx + d, y: cy + d },
                brush,
                1.15,
                stroke,
            );
            dc.DrawLine(
                D2D_POINT_2F { x: cx + d, y: cy - d },
                D2D_POINT_2F { x: cx - d, y: cy + d },
                brush,
                1.15,
                stroke,
            );
        }
    }

    fn clock_accent_color(accent: ClockCompactAccent, is_dark: bool, alpha: f32) -> D2D1_COLOR_F {
        match accent {
            ClockCompactAccent::Focus | ClockCompactAccent::Ringing => {
                if is_dark { rgba(0.984, 0.443, 0.522, alpha) } else { rgba(0.882, 0.114, 0.282, alpha) }
            }
            ClockCompactAccent::Break => {
                if is_dark { rgba(0.204, 0.827, 0.600, alpha) } else { rgba(0.020, 0.588, 0.412, alpha) }
            }
            ClockCompactAccent::Countdown => {
                if is_dark { rgba(0.984, 0.749, 0.141, alpha) } else { rgba(0.851, 0.467, 0.024, alpha) }
            }
            ClockCompactAccent::Stopwatch => {
                if is_dark { rgba(0.220, 0.741, 0.973, alpha) } else { rgba(0.008, 0.518, 0.780, alpha) }
            }
            ClockCompactAccent::Neutral => primary_text_color(is_dark, alpha),
        }
    }

    fn draw_clock_widget(
        &self,
        dc: &ID2D1DeviceContext5,
        brush: &ID2D1SolidColorBrush,
        ck: &ClockSnapshot,
        slot: Rect,
        is_dark: bool,
        alpha: f32,
    ) {
        let fg = primary_text_color(is_dark, alpha);
        let muted = secondary_text_color(is_dark, alpha);
        let track = if is_dark { rgba(1.0, 1.0, 1.0, 0.16 * alpha) } else { rgba(0.0, 0.0, 0.0, 0.14 * alpha) };
        let accent = Self::clock_accent_color(ck.compact_accent, is_dark, alpha);
        let sky = Self::clock_accent_color(ClockCompactAccent::Stopwatch, is_dark, alpha);
        let cy = slot.y + slot.h * 0.5;
        let primary = if ck.compact_text.is_empty() { "本地 00:00" } else { ck.compact_text.as_str() };

        // Idle default / WorldDual: pure text without clock icon ("北京 14:22" or "北京 14:22  东京 15:22")
        if ck.compact_accent == ClockCompactAccent::Neutral {
            let text_x = slot.x + 4.0;
            if ck.compact_secondary.is_empty() {
                self.draw_direct_text(
                    dc,
                    primary,
                    &self.fmt_single_lead,
                    Rect { x: text_x, y: single_line_y(cy), w: (slot.w - 6.0).max(28.0), h: SINGLE_LINE_H },
                    brush,
                    fg,
                );
            } else {
                let p_w = self.measure_text_width(primary, &self.fmt_single_lead, 140.0).ceil();
                self.draw_direct_text(
                    dc,
                    primary,
                    &self.fmt_single_lead,
                    Rect { x: text_x, y: single_line_y(cy), w: p_w + 2.0, h: SINGLE_LINE_H },
                    brush,
                    fg,
                );
                let sec_x = text_x + p_w + 8.0;
                let sec_w = (slot.x + slot.w - sec_x - 2.0).max(16.0);
                self.draw_direct_text(
                    dc,
                    &ck.compact_secondary,
                    &self.fmt_single_lead,
                    Rect { x: sec_x, y: single_line_y(cy), w: sec_w, h: SINGLE_LINE_H },
                    brush,
                    muted,
                );
            }
            return;
        }

        // Active states: Ringing / Timer (+ optional simultaneous Stopwatch) / Stopwatch
        let text_x = if let Some(prog) = ck.compact_progress {
            let icon_cx = slot.x + 8.5;
            self.draw_battery_ring(dc, brush, icon_cx, cy, 5.8, 1.9, (prog * 100.0).round().clamp(0.0, 100.0) as u8, track, accent);
            slot.x + 17.5
        } else if ck.compact_accent == ClockCompactAccent::Ringing {
            let icon_cx = slot.x + 6.5;
            let pulse_r = 4.0 + ck.ringing_pulse * 1.8;
            unsafe {
                brush.SetColor(&Self::clock_accent_color(ClockCompactAccent::Ringing, is_dark, (0.28 + 0.35 * ck.ringing_pulse) * alpha));
                dc.FillEllipse(&D2D1_ELLIPSE { point: D2D_POINT_2F { x: icon_cx, y: cy }, radiusX: pulse_r, radiusY: pulse_r }, brush);
                brush.SetColor(&accent);
                dc.FillEllipse(&D2D1_ELLIPSE { point: D2D_POINT_2F { x: icon_cx, y: cy }, radiusX: 2.8, radiusY: 2.8 }, brush);
            }
            slot.x + 13.0
        } else {
            // Stopwatch running alone
            let icon_cx = slot.x + 6.5;
            unsafe {
                brush.SetColor(&sky);
                dc.FillEllipse(&D2D1_ELLIPSE { point: D2D_POINT_2F { x: icon_cx, y: cy }, radiusX: 3.0, radiusY: 3.0 }, brush);
            }
            slot.x + 13.0
        };

        if !ck.compact_dual_sw.is_empty() {
            // Simultaneous Timer + Stopwatch display!
            let p_w = self.measure_text_width(primary, &self.fmt_single_lead, 120.0).ceil();
            self.draw_direct_text(
                dc,
                primary,
                &self.fmt_single_lead,
                Rect { x: text_x, y: single_line_y(cy), w: p_w + 2.0, h: SINGLE_LINE_H },
                brush,
                accent,
            );
            let sw_dot_x = text_x + p_w + 11.0;
            unsafe {
                brush.SetColor(&sky);
                dc.FillEllipse(&D2D1_ELLIPSE { point: D2D_POINT_2F { x: sw_dot_x, y: cy }, radiusX: 2.8, radiusY: 2.8 }, brush);
            }
            let sw_text_x = sw_dot_x + 6.5;
            let sw_w = (slot.x + slot.w - sw_text_x - 2.0).max(20.0);
            self.draw_direct_text(
                dc,
                &ck.compact_dual_sw,
                &self.fmt_single_lead,
                Rect { x: sw_text_x, y: single_line_y(cy), w: sw_w, h: SINGLE_LINE_H },
                brush,
                sky,
            );
        } else {
            self.draw_direct_text(
                dc,
                primary,
                &self.fmt_single_lead,
                Rect { x: text_x, y: single_line_y(cy), w: (slot.x + slot.w - text_x - 2.0).max(24.0), h: SINGLE_LINE_H },
                brush,
                accent,
            );
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_expanded_clock(
        &self,
        dc: &ID2D1DeviceContext5,
        brush: &ID2D1SolidColorBrush,
        cfg: &AppConfig,
        ck: &ClockSnapshot,
        pill: Rect,
        is_dark: bool,
        alpha: f32,
        active_tab: ClockTab,
        scroll: usize,
        city_picker_open: bool,
        city_region: WorldRegion,
        alarm_editor: Option<&ClockAlarmEditor>,
        hover: ClockHit,
        layout: &mut ClockCardLayout,
    ) {
        layout.clear();
        let pad = 14.0;
        let body_x = pill.x + pad;
        let body_w = (pill.w - pad * 2.0).max(260.0);
        let body_y = pill.y + 42.0;
        let body_h = (pill.h - 42.0 - pad).max(96.0);

        let fg = primary_text_color(is_dark, alpha);
        let sec = secondary_text_color(is_dark, alpha);
        let muted = if is_dark { rgba(0.60, 0.64, 0.72, 0.68 * alpha) } else { rgba(0.42, 0.45, 0.52, 0.72 * alpha) };
        let row_bg = if is_dark { rgba(1.0, 1.0, 1.0, 0.055 * alpha) } else { rgba(0.0, 0.0, 0.0, 0.045 * alpha) };
        let row_hover = if is_dark { rgba(1.0, 1.0, 1.0, 0.11 * alpha) } else { rgba(0.0, 0.0, 0.0, 0.085 * alpha) };
        let tab_active_bg = if is_dark { rgba(1.0, 1.0, 1.0, 0.13 * alpha) } else { rgba(0.0, 0.0, 0.0, 0.095 * alpha) };
        let coral = Self::clock_accent_color(ClockCompactAccent::Focus, is_dark, alpha);
        let mint = Self::clock_accent_color(ClockCompactAccent::Break, is_dark, alpha);
        let amber = Self::clock_accent_color(ClockCompactAccent::Countdown, is_dark, alpha);
        let sky = Self::clock_accent_color(ClockCompactAccent::Stopwatch, is_dark, alpha);
        let track = if is_dark { rgba(1.0, 1.0, 1.0, 0.09 * alpha) } else { rgba(0.0, 0.0, 0.0, 0.085 * alpha) };

        let fill_pill = |r: Rect, rad: f32, col: D2D1_COLOR_F| unsafe {
            brush.SetColor(&col);
            dc.FillRoundedRectangle(
                &D2D1_ROUNDED_RECT { rect: r.d2d(), radiusX: rad, radiusY: rad },
                brush,
            );
        };

        // 1. Header segmented tabs (strictly stops before Settings Gear at pill.w - 44)
        let hdr_w = (pill.w - pad - 46.0).max(220.0);
        let tab_gap = 4.0;
        let tab_w = ((hdr_w - tab_gap * 3.0) / 4.0).clamp(52.0, 78.0);
        for (idx, tab) in ClockTab::ALL.iter().copied().enumerate() {
            let r = Rect {
                x: body_x + idx as f32 * (tab_w + tab_gap),
                y: pill.y + 12.0,
                w: tab_w,
                h: 24.0,
            };
            let is_sel = tab == active_tab;
            let hit = ClockHit::SelectTab(tab);
            if is_sel {
                fill_pill(r, 8.0, tab_active_bg);
            } else if hover == hit {
                fill_pill(r, 8.0, row_bg);
            }
            self.draw_direct_text(dc, tab.label_zh(), &self.fmt_clock_btn, r, brush, if is_sel { fg } else { sec });
            let dot_col = match tab {
                ClockTab::Stopwatch if ck.stopwatch_running => Some(sky),
                ClockTab::Timer if ck.timer_running => Some(match ck.timer_mode {
                    TimerMode::Countdown => amber,
                    TimerMode::Pomodoro => match ck.pomo_phase {
                        PomodoroPhase::Focus => coral,
                        PomodoroPhase::ShortBreak | PomodoroPhase::LongBreak => mint,
                    },
                }),
                _ => None,
            };
            if let Some(dc_col) = dot_col {
                unsafe {
                    brush.SetColor(&dc_col);
                    dc.FillEllipse(
                        &D2D1_ELLIPSE { point: D2D_POINT_2F { x: r.x + r.w - 7.0, y: r.y + 6.5 }, radiusX: 2.3, radiusY: 2.3 },
                        brush,
                    );
                }
            }
            layout.zones.push((hit, r));
        }

        // 2. Ringing alert override
        if let Some(title) = &ck.ringing_title {
            let cx = body_x + body_w * 0.5;
            let pulse = ck.ringing_pulse;
            unsafe {
                brush.SetColor(&Self::clock_accent_color(ClockCompactAccent::Ringing, is_dark, (0.16 + 0.22 * pulse) * alpha));
                dc.FillEllipse(&D2D1_ELLIPSE { point: D2D_POINT_2F { x: cx, y: body_y + 20.0 }, radiusX: 14.0 + pulse * 4.0, radiusY: 14.0 + pulse * 4.0 }, brush);
                brush.SetColor(&coral);
                dc.FillEllipse(&D2D1_ELLIPSE { point: D2D_POINT_2F { x: cx, y: body_y + 20.0 }, radiusX: 7.0, radiusY: 7.0 }, brush);
            }
            self.draw_direct_text(
                dc,
                title,
                &self.fmt_clock_ring_center,
                Rect { x: body_x, y: body_y + 39.0, w: body_w, h: 22.0 },
                brush,
                fg,
            );
            if let Some(detail) = &ck.ringing_detail {
                self.draw_direct_text(
                    dc,
                    detail,
                    &self.fmt_exp_center,
                    Rect { x: body_x, y: body_y + 61.0, w: body_w, h: 18.0 },
                    brush,
                    sec,
                );
            }
            let btn_y = body_y + body_h - 34.0;
            let btn_h = 30.0;
            if ck.ringing_can_snooze {
                let bw = 128.0;
                let gap = 12.0;
                let bx = cx - bw - gap * 0.5;
                let r_snz = Rect { x: bx, y: btn_y, w: bw, h: btn_h };
                let r_stp = Rect { x: bx + bw + gap, y: btn_y, w: bw, h: btn_h };
                fill_pill(r_snz, 10.0, if hover == ClockHit::SnoozeRinging { row_hover } else { row_bg });
                self.draw_direct_text(dc, "稍后提醒 5分", &self.fmt_clock_btn, r_snz, brush, amber);
                let stop_bg = Self::clock_accent_color(ClockCompactAccent::Ringing, is_dark, if hover == ClockHit::StopRinging { 0.30 * alpha } else { 0.22 * alpha });
                fill_pill(r_stp, 10.0, stop_bg);
                self.draw_direct_text(dc, "停止闹钟", &self.fmt_clock_btn, r_stp, brush, coral);
                layout.zones.push((ClockHit::SnoozeRinging, r_snz));
                layout.zones.push((ClockHit::StopRinging, r_stp));
            } else {
                let r_stp = Rect { x: cx - 72.0, y: btn_y, w: 144.0, h: btn_h };
                let stop_bg = Self::clock_accent_color(ClockCompactAccent::Ringing, is_dark, if hover == ClockHit::StopRinging { 0.30 * alpha } else { 0.22 * alpha });
                fill_pill(r_stp, 10.0, stop_bg);
                self.draw_direct_text(dc, "知道了", &self.fmt_clock_btn, r_stp, brush, coral);
                layout.zones.push((ClockHit::StopRinging, r_stp));
            }
            return;
        }

        // 3. Per-tab content
        match active_tab {
            ClockTab::WorldClock => {
                let default_city_name = if !cfg.clock_default_city.is_empty() {
                    crate::clock::find_world_city(&cfg.clock_default_city).map(|c| c.display_name())
                } else {
                    None
                };
                if city_picker_open {
                    let avail_w = (body_w - 62.0).max(180.0) - 15.0;
                    let weights: [f32; 6] = if crate::i18n::is_english() { [3.2, 4.0, 5.4, 6.8, 6.0, 5.0] } else { [2.0, 2.0, 2.0, 2.0, 2.8, 2.0] };
                    let w_sum: f32 = weights.iter().sum();
                    let mut rx = body_x;
                    for (ri, reg) in WorldRegion::ALL.iter().copied().enumerate() {
                        let rw = (avail_w * (weights[ri] / w_sum)).floor().max(24.0);
                        let rr = Rect { x: rx, y: body_y, w: rw, h: 18.0 };
                        rx += rw + 3.0;
                        let (rhit, sel) = (ClockHit::SelectCityRegion(reg), reg == city_region);
                        fill_pill(rr, 6.0, if sel { Self::clock_accent_color(ClockCompactAccent::Countdown, is_dark, 0.22 * alpha) } else if hover == rhit { row_hover } else { row_bg });
                        self.draw_direct_text(dc, reg.label_zh(), &self.fmt_clock_chip, rr, brush, if sel { amber } else { sec });
                        layout.zones.push((rhit, rr));
                    }
                } else {
                    let local_str = if let Some(dname) = default_city_name {
                        let scroll_suf = if ck.world_clocks.len() > 3 { crate::i18n::pick("  ·  滚轮翻页", " · Scroll") } else { "" };
                        if crate::i18n::is_english() {
                            format!("Default: {dname} · Local {:02}:{:02}{scroll_suf}", ck.local_hour, ck.local_minute)
                        } else {
                            format!("默认显示：{dname}  ·  本地 {:02}:{:02}{scroll_suf}", ck.local_hour, ck.local_minute)
                        }
                    } else if crate::i18n::is_english() {
                        format!("Local {:02}:{:02}:{:02} · Tap ★ to pin", ck.local_hour, ck.local_minute, ck.local_second)
                    } else {
                        format!("本地时间  {:02}:{:02}:{:02}  ·  点★设默认", ck.local_hour, ck.local_minute, ck.local_second)
                    };
                    self.draw_direct_text(dc, &local_str, &self.fmt_exp_tiny_left, Rect { x: body_x + 2.0, y: body_y, w: body_w - 68.0, h: 18.0 }, brush, muted);
                }
                let add_r = Rect { x: body_x + body_w - 58.0, y: body_y, w: 58.0, h: 18.0 };
                fill_pill(add_r, 6.0, if hover == ClockHit::ToggleCityPicker { row_hover } else { row_bg });
                self.draw_direct_text(
                    dc,
                    if city_picker_open { "返回" } else { "+ 城市" },
                    &self.fmt_clock_chip,
                    add_r,
                    brush,
                    if city_picker_open { amber } else { sec },
                );
                layout.zones.push((ClockHit::ToggleCityPicker, add_r));

                let list_y = body_y + 22.0;
                if city_picker_open {
                    let (cols, visible_rows, col_gap, row_gap, cell_h) = (3usize, 3usize, 6.0f32, 3.5f32, 26.5f32);
                    let total_matching = WORLD_CITY_CATALOG.iter().filter(|c| city_region.matches(c.region)).count();
                    let total_rows = total_matching.div_ceil(cols);
                    layout.max_scroll = total_rows.saturating_sub(visible_rows);
                    let start_row = scroll.min(layout.max_scroll);
                    let cell_w = (body_w - col_gap * 2.0) / 3.0;
                    let mut iter = WORLD_CITY_CATALOG.iter().filter(|c| city_region.matches(c.region)).skip(start_row * cols);
                    for vr in 0..visible_rows {
                        for c_idx in 0..cols {
                            let Some(city) = iter.next() else { break };
                            let cr = Rect { x: body_x + c_idx as f32 * (cell_w + col_gap), y: list_y + vr as f32 * (cell_h + row_gap), w: cell_w, h: cell_h };
                            let (added, hit) = (cfg.clock_world_cities.iter().any(|id| id == city.id), ClockHit::AddCity(city.id));
                            fill_pill(cr, 8.0, if added { Self::clock_accent_color(ClockCompactAccent::Countdown, is_dark, 0.16 * alpha) } else if hover == hit { row_hover } else { row_bg });
                            let label = if added { format!("✓ {}", city.display_name()) } else { city.display_name().to_string() };
                            self.draw_direct_text(dc, &label, &self.fmt_clock_btn, cr, brush, if added { amber } else { fg });
                            layout.zones.push((hit, cr));
                        }
                    }
                    let total_pages = total_rows.div_ceil(visible_rows).max(1);
                    let cur_page = if start_row >= layout.max_scroll && layout.max_scroll > 0 {
                        total_pages
                    } else {
                        (start_row / visible_rows + 1).min(total_pages)
                    };
                    let foot = if crate::i18n::is_english() {
                        format!("{} · {total_matching} cities · {cur_page}/{total_pages} · Scroll (search in Settings)", crate::i18n::tr(city_region.label_zh()))
                    } else {
                        format!("{} · 共{total_matching}城 · 第{cur_page}/{total_pages}页 · 滚轮翻页（设置页可搜索）", city_region.label_zh())
                    };
                    self.draw_direct_text(dc, &foot, &self.fmt_exp_tiny_center, Rect { x: body_x, y: list_y + visible_rows as f32 * (cell_h + row_gap), w: body_w, h: 13.0 }, brush, muted);
                } else if ck.world_clocks.is_empty() {
                    self.draw_direct_text(
                        dc,
                        "暂无世界时钟，点击右上角 + 城市 添加",
                        &self.fmt_exp_center,
                        Rect { x: body_x, y: list_y + 28.0, w: body_w, h: 24.0 },
                        brush,
                        muted,
                    );
                } else {
                    let visible = 3usize;
                    layout.max_scroll = ck.world_clocks.len().saturating_sub(visible);
                    let start = scroll.min(layout.max_scroll);
                    let row_h = 30.0;
                    let row_gap = 3.0;
                    for (vi, entry) in ck.world_clocks.iter().enumerate().skip(start).take(visible) {
                        let rr = Rect { x: body_x, y: list_y + (vi - start) as f32 * (row_h + row_gap), w: body_w, h: row_h };
                        fill_pill(rr, 9.0, row_bg);
                        let cy = rr.y + rr.h * 0.5;
                        // Day/Night dot
                        unsafe {
                            brush.SetColor(if entry.is_daytime { &amber } else { &sky });
                            dc.FillEllipse(&D2D1_ELLIPSE { point: D2D_POINT_2F { x: rr.x + 13.0, y: cy }, radiusX: 3.6, radiusY: 3.6 }, brush);
                        }
                        self.draw_direct_text(
                            dc,
                            entry.display_name(),
                            &self.fmt_clip_row,
                            Rect { x: rr.x + 23.0, y: rr.y, w: 78.0, h: rr.h },
                            brush,
                            fg,
                        );
                        self.draw_direct_text(
                            dc,
                            &entry.relative_text,
                            &self.fmt_exp_tiny_left,
                            Rect { x: rr.x + 102.0, y: rr.y, w: (rr.w - 210.0).max(48.0), h: rr.h },
                            brush,
                            muted,
                        );
                        let time_str = format!("{:02}:{:02}", entry.hour, entry.minute);
                        self.draw_direct_text(
                            dc,
                            &time_str,
                            &self.fmt_clock_time_right,
                            Rect { x: rr.x + rr.w - 108.0, y: rr.y, w: 58.0, h: rr.h },
                            brush,
                            fg,
                        );
                        let is_def = cfg.clock_default_city == entry.id;
                        let star_r = Rect { x: rr.x + rr.w - 46.0, y: rr.y + 5.0, w: 20.0, h: 20.0 };
                        let star_hit = ClockHit::SetDefaultCity(entry.id);
                        if is_def {
                            fill_pill(star_r, 6.0, Self::clock_accent_color(ClockCompactAccent::Countdown, is_dark, 0.16 * alpha));
                        } else if hover == star_hit {
                            fill_pill(star_r, 6.0, row_hover);
                        }
                        self.draw_direct_text(
                            dc,
                            if is_def { "★" } else { "☆" },
                            &self.fmt_clock_chip,
                            star_r,
                            brush,
                            if is_def || hover == star_hit { amber } else { muted },
                        );
                        layout.zones.push((star_hit, star_r));
                        let del_r = Rect { x: rr.x + rr.w - 24.0, y: rr.y + 5.0, w: 20.0, h: 20.0 };
                        let del_hit = ClockHit::RemoveCity(vi);
                        if hover == del_hit {
                            fill_pill(del_r, 6.0, row_hover);
                        }
                        self.draw_direct_text(
                            dc,
                            "×",
                            &self.fmt_exp_tiny_center,
                            del_r,
                            brush,
                            if hover == del_hit { coral } else { muted },
                        );
                        layout.zones.push((del_hit, del_r));
                    }
                }
            }

            ClockTab::Alarm => {
                if let Some(ed) = alarm_editor {
                    // Inline Alarm Editor
                    let col_w = 50.0;
                    let hx = body_x + 4.0;
                    let mx = hx + col_w + 14.0;
                    let h_up = Rect { x: hx, y: body_y + 10.0, w: col_w, h: 22.0 };
                    let h_val = Rect { x: hx, y: body_y + 34.0, w: col_w, h: 42.0 };
                    let h_dn = Rect { x: hx, y: body_y + 78.0, w: col_w, h: 22.0 };
                    let m_up = Rect { x: mx, y: body_y + 10.0, w: col_w, h: 22.0 };
                    let m_val = Rect { x: mx, y: body_y + 34.0, w: col_w, h: 42.0 };
                    let m_dn = Rect { x: mx, y: body_y + 78.0, w: col_w, h: 22.0 };
                    layout.editor_hour_rect = Rect { x: hx, y: body_y + 10.0, w: col_w, h: 90.0 };
                    layout.editor_min_rect = Rect { x: mx, y: body_y + 10.0, w: col_w, h: 90.0 };

                    for (r, hit, sym) in [
                        (h_up, ClockHit::AlarmEdHourUp, "▲"),
                        (h_dn, ClockHit::AlarmEdHourDown, "▼"),
                        (m_up, ClockHit::AlarmEdMinUp, "▲"),
                        (m_dn, ClockHit::AlarmEdMinDown, "▼"),
                    ] {
                        fill_pill(r, 7.0, if hover == hit { row_hover } else { row_bg });
                        self.draw_direct_text(dc, sym, &self.fmt_exp_tiny_center, r, brush, sec);
                        layout.zones.push((hit, r));
                    }
                    let h_s = format!("{:02}", ed.hour);
                    let m_s = format!("{:02}", ed.minute);
                    self.draw_direct_text(dc, &h_s, &self.fmt_clock_hero_center, h_val, brush, fg);
                    self.draw_direct_text(dc, ":", &self.fmt_clock_hero_center, Rect { x: hx + col_w, y: body_y + 32.0, w: 14.0, h: 42.0 }, brush, muted);
                    self.draw_direct_text(dc, &m_s, &self.fmt_clock_hero_center, m_val, brush, fg);

                    // Right side: weekdays + label + Save/Cancel/Delete
                    let rx = body_x + 128.0;
                    let rw = (body_w - 128.0).max(160.0);
                    const WD: [&str; 7] = ["一", "二", "三", "四", "五", "六", "日"];
                    let wd_gap = 4.0;
                    let wd_w = ((rw - wd_gap * 6.0) / 7.0).floor().max(20.0);
                    for (i, name) in WD.iter().enumerate() {
                        let r = Rect { x: rx + i as f32 * (wd_w + wd_gap), y: body_y + 4.0, w: wd_w, h: 24.0 };
                        let active = (ed.repeat_mask & (1u8 << i)) != 0;
                        let hit = ClockHit::AlarmEdWeekday(i as u8);
                        let bg = if active {
                            Self::clock_accent_color(ClockCompactAccent::Countdown, is_dark, 0.22 * alpha)
                        } else if hover == hit {
                            row_hover
                        } else {
                            row_bg
                        };
                        fill_pill(r, 7.0, bg);
                        self.draw_direct_text(dc, name, &self.fmt_clock_chip, r, brush, if active { amber } else { sec });
                        layout.zones.push((hit, r));
                    }

                    let half_w = (rw - 5.0) * 0.5;
                    let (lbl_r, tone_r) = (Rect { x: rx, y: body_y + 38.0, w: half_w, h: 26.0 }, Rect { x: rx + half_w + 5.0, y: body_y + 38.0, w: half_w, h: 26.0 });
                    let tag_val = if ed.label.is_empty() { "闹钟" } else { ed.label.as_str() };
                    let lbl_txt = format!("{}{}", crate::i18n::pick("标签：", "Tag: "), crate::i18n::tr(tag_val));
                    let tone_val = ed.ringtone.map_or("默认", |rt| rt.label_zh());
                    let tone_txt = format!("{}{}", crate::i18n::pick("铃声：", "Tone: "), crate::i18n::tr(tone_val));
                    for (r, hit, txt, col) in [
                        (lbl_r, ClockHit::AlarmEdNextLabel, lbl_txt, fg),
                        (tone_r, ClockHit::AlarmEdNextRingtone, tone_txt, if ed.ringtone.is_some() { amber } else { fg }),
                    ] {
                        fill_pill(r, 8.0, if hover == hit { row_hover } else { row_bg });
                        self.draw_direct_text(dc, &txt, &self.fmt_clock_btn, r, brush, col);
                        layout.zones.push((hit, r));
                    }

                    let act_y = body_y + body_h - 32.0;
                    let act_h = 28.0;
                    let save_w = 68.0;
                    let cancel_w = 56.0;
                    let r_save = Rect { x: rx + rw - save_w, y: act_y, w: save_w, h: act_h };
                    let r_cancel = Rect { x: r_save.x - 6.0 - cancel_w, y: act_y, w: cancel_w, h: act_h };
                    let save_bg = Self::clock_accent_color(ClockCompactAccent::Countdown, is_dark, if hover == ClockHit::AlarmEdSave { 0.30 * alpha } else { 0.22 * alpha });
                    fill_pill(r_save, 8.0, save_bg);
                    self.draw_direct_text(dc, "保存", &self.fmt_clock_btn, r_save, brush, amber);
                    fill_pill(r_cancel, 8.0, if hover == ClockHit::AlarmEdCancel { row_hover } else { row_bg });
                    self.draw_direct_text(dc, "取消", &self.fmt_clock_btn, r_cancel, brush, sec);
                    layout.zones.push((ClockHit::AlarmEdSave, r_save));
                    layout.zones.push((ClockHit::AlarmEdCancel, r_cancel));
                    if ed.editing_id.is_some() {
                        let del_w = 52.0;
                        let r_del = Rect { x: rx, y: act_y, w: del_w, h: act_h };
                        let del_bg = Self::clock_accent_color(ClockCompactAccent::Focus, is_dark, if hover == ClockHit::AlarmEdDelete { 0.26 * alpha } else { 0.16 * alpha });
                        fill_pill(r_del, 8.0, del_bg);
                        self.draw_direct_text(dc, "删除", &self.fmt_clock_btn, r_del, brush, coral);
                        layout.zones.push((ClockHit::AlarmEdDelete, r_del));
                    }
                } else {
                    // Alarm List
                    let hint = if ck.next_alarm_hint.is_empty() {
                        "暂未开启闹钟"
                    } else {
                        ck.next_alarm_hint.as_str()
                    };
                    self.draw_direct_text(
                        dc,
                        hint,
                        &self.fmt_exp_tiny_left,
                        Rect { x: body_x + 2.0, y: body_y, w: body_w - 66.0, h: 18.0 },
                        brush,
                        if ck.next_alarm_hint.is_empty() { muted } else { amber },
                    );
                    let new_r = Rect { x: body_x + body_w - 58.0, y: body_y, w: 58.0, h: 18.0 };
                    fill_pill(new_r, 6.0, if hover == ClockHit::AlarmNew { row_hover } else { row_bg });
                    self.draw_direct_text(dc, "+ 新建", &self.fmt_clock_chip, new_r, brush, fg);
                    layout.zones.push((ClockHit::AlarmNew, new_r));

                    let list_y = body_y + 22.0;
                    if cfg.clock_alarms.is_empty() {
                        self.draw_direct_text(
                            dc,
                            "暂无闹钟",
                            &self.fmt_exp_center,
                            Rect { x: body_x, y: list_y + 14.0, w: body_w, h: 20.0 },
                            brush,
                            muted,
                        );
                        let cta_r = Rect { x: body_x + (body_w - 110.0) * 0.5, y: list_y + 42.0, w: 110.0, h: 30.0 };
                        let cta_bg = Self::clock_accent_color(ClockCompactAccent::Countdown, is_dark, if hover == ClockHit::AlarmNew { 0.28 * alpha } else { 0.18 * alpha });
                        fill_pill(cta_r, 10.0, cta_bg);
                        self.draw_direct_text(dc, "+ 新建闹钟", &self.fmt_clock_btn, cta_r, brush, amber);
                        layout.zones.push((ClockHit::AlarmNew, cta_r));
                    } else {
                        let visible = 3usize;
                        layout.max_scroll = cfg.clock_alarms.len().saturating_sub(visible);
                        let start = scroll.min(layout.max_scroll);
                        let row_h = 30.0;
                        let row_gap = 3.0;
                        for (vi, alarm) in cfg.clock_alarms.iter().enumerate().skip(start).take(visible) {
                            let rr = Rect { x: body_x, y: list_y + (vi - start) as f32 * (row_h + row_gap), w: body_w, h: row_h };
                            let edit_hit = ClockHit::AlarmEdit(alarm.id);
                            fill_pill(rr, 9.0, if hover == edit_hit { row_hover } else { row_bg });
                            let t_col = if alarm.enabled { fg } else { muted };
                            let s_col = if alarm.enabled { sec } else { muted };
                            let t_str = alarm.time_text();
                            self.draw_direct_text(dc, &t_str, &self.fmt_exp_hdr_bold, Rect { x: rr.x + 10.0, y: rr.y, w: 54.0, h: rr.h }, brush, t_col);
                            let base_lbl = crate::i18n::tr(if alarm.label.trim().is_empty() { "闹钟" } else { alarm.label.as_str() });
                            let meta = match alarm.ringtone {
                                Some(rt) => format!("{} · {} · {}", base_lbl, alarm.repeat_summary(), crate::i18n::tr(rt.label_zh())),
                                None => format!("{} · {}", base_lbl, alarm.repeat_summary()),
                            };
                            self.draw_direct_text(
                                dc,
                                &meta,
                                &self.fmt_exp_tiny_left,
                                Rect { x: rr.x + 66.0, y: rr.y, w: (rr.w - 118.0).max(60.0), h: rr.h },
                                brush,
                                s_col,
                            );
                            let edit_r = Rect { x: rr.x, y: rr.y, w: rr.w - 48.0, h: rr.h };
                            layout.zones.push((edit_hit, edit_r));

                            // Tactile pill toggle switch
                            let sw_r = Rect { x: rr.x + rr.w - 42.0, y: rr.y + 6.0, w: 34.0, h: 18.0 };
                            let sw_hit = ClockHit::AlarmToggle(alarm.id);
                            let sw_bg = if alarm.enabled {
                                amber
                            } else if is_dark {
                                rgba(1.0, 1.0, 1.0, 0.16 * alpha)
                            } else {
                                rgba(0.0, 0.0, 0.0, 0.16 * alpha)
                            };
                            fill_pill(sw_r, 9.0, sw_bg);
                            let knob_x = if alarm.enabled { sw_r.x + sw_r.w - 9.0 } else { sw_r.x + 9.0 };
                            unsafe {
                                brush.SetColor(&rgba(1.0, 1.0, 1.0, 0.96 * alpha));
                                dc.FillEllipse(
                                    &D2D1_ELLIPSE { point: D2D_POINT_2F { x: knob_x, y: sw_r.y + 9.0 }, radiusX: 6.5, radiusY: 6.5 },
                                    brush,
                                );
                            }
                            layout.zones.push((sw_hit, sw_r));
                        }
                    }
                }
            }

            ClockTab::Stopwatch => {
                let left_w = (body_w * 0.51).clamp(168.0, 192.0);
                let hero_str = crate::clock::format_stopwatch_hero(ck.stopwatch_elapsed_ms);
                self.draw_direct_text(
                    dc,
                    &hero_str,
                    &self.fmt_clock_hero_center,
                    Rect { x: body_x, y: body_y + 12.0, w: left_w, h: 46.0 },
                    brush,
                    if ck.stopwatch_running { fg } else if ck.stopwatch_elapsed_ms > 0 { sec } else { fg },
                );
                let status_txt = if ck.stopwatch_running {
                    "计时中"
                } else if ck.stopwatch_elapsed_ms > 0 {
                    "已暂停"
                } else {
                    "准备就绪"
                };
                self.draw_direct_text(
                    dc,
                    status_txt,
                    &self.fmt_exp_tiny_center,
                    Rect { x: body_x, y: body_y + 56.0, w: left_w, h: 16.0 },
                    brush,
                    if ck.stopwatch_running { sky } else { muted },
                );

                let btn_y = body_y + body_h - 34.0;
                let btn_h = 30.0;
                let btn_gap = 8.0;
                let btn_w = (left_w - btn_gap) * 0.5;
                let r_lap = Rect { x: body_x, y: btn_y, w: btn_w, h: btn_h };
                let r_tog = Rect { x: body_x + btn_w + btn_gap, y: btn_y, w: btn_w, h: btn_h };
                let lap_enabled = ck.stopwatch_running || ck.stopwatch_elapsed_ms > 0;
                fill_pill(r_lap, 10.0, if lap_enabled && hover == ClockHit::StopwatchLapReset { row_hover } else { row_bg });
                let lap_lbl = if ck.stopwatch_running { "计次" } else if ck.stopwatch_elapsed_ms > 0 { "复位" } else { "计次" };
                self.draw_direct_text(dc, lap_lbl, &self.fmt_clock_btn, r_lap, brush, if lap_enabled { fg } else { muted });
                if lap_enabled {
                    layout.zones.push((ClockHit::StopwatchLapReset, r_lap));
                }

                let tog_accent = if ck.stopwatch_running { ClockCompactAccent::Focus } else { ClockCompactAccent::Break };
                let tog_bg = Self::clock_accent_color(tog_accent, is_dark, if hover == ClockHit::StopwatchToggle { 0.30 * alpha } else { 0.20 * alpha });
                fill_pill(r_tog, 10.0, tog_bg);
                let tog_lbl = if ck.stopwatch_running { "暂停" } else if ck.stopwatch_elapsed_ms > 0 { "继续" } else { "开始" };
                self.draw_direct_text(dc, tog_lbl, &self.fmt_clock_btn, r_tog, brush, if ck.stopwatch_running { coral } else { mint });
                layout.zones.push((ClockHit::StopwatchToggle, r_tog));

                // Right column: Lap list
                let rx = body_x + left_w + 10.0;
                let rw = (body_w - left_w - 10.0).max(120.0);
                if ck.stopwatch_laps.is_empty() {
                    self.draw_direct_text(
                        dc,
                        "暂无分段记录",
                        &self.fmt_exp_center,
                        Rect { x: rx, y: body_y + 34.0, w: rw, h: 20.0 },
                        brush,
                        muted,
                    );
                    self.draw_direct_text(
                        dc,
                        "运行中点击计次记录分段",
                        &self.fmt_exp_tiny_center,
                        Rect { x: rx, y: body_y + 56.0, w: rw, h: 16.0 },
                        brush,
                        muted,
                    );
                } else {
                    let visible = 4usize;
                    layout.max_scroll = ck.stopwatch_laps.len().saturating_sub(visible);
                    let start = scroll.min(layout.max_scroll);
                    let row_h = 26.0;
                    let row_gap = 3.0;
                    for (vi, lap) in ck.stopwatch_laps.iter().enumerate().skip(start).take(visible) {
                        let rr = Rect { x: rx, y: body_y + (vi - start) as f32 * (row_h + row_gap), w: rw, h: row_h };
                        fill_pill(rr, 7.0, row_bg);
                        let is_fast = ck.stopwatch_fastest_idx == Some(lap.index);
                        let is_slow = ck.stopwatch_slowest_idx == Some(lap.index);
                        let split_col = if is_fast { mint } else if is_slow { coral } else { fg };
                        let idx_s = format!("#{:02}", lap.index);
                        let split_s = format!("+{}", crate::clock::format_stopwatch_hero(lap.split_ms));
                        let tot_s = crate::clock::format_stopwatch_hero(lap.total_ms);
                        self.draw_direct_text(dc, &idx_s, &self.fmt_exp_tiny_left, Rect { x: rr.x + 6.0, y: rr.y, w: 28.0, h: rr.h }, brush, muted);
                        self.draw_direct_text(dc, &split_s, &self.fmt_exp_tiny_center, Rect { x: rr.x + 32.0, y: rr.y, w: (rw - 94.0).max(52.0), h: rr.h }, brush, split_col);
                        self.draw_direct_text(dc, &tot_s, &self.fmt_exp_tiny_center, Rect { x: rr.x + rw - 60.0, y: rr.y, w: 56.0, h: rr.h }, brush, sec);
                    }
                }
            }

            ClockTab::Timer => {
                let is_pomo = ck.timer_mode == TimerMode::Pomodoro;
                let ring_accent_kind = if !is_pomo {
                    ClockCompactAccent::Countdown
                } else {
                    match ck.pomo_phase {
                        PomodoroPhase::Focus => ClockCompactAccent::Focus,
                        PomodoroPhase::ShortBreak | PomodoroPhase::LongBreak => ClockCompactAccent::Break,
                    }
                };
                let ring_col = Self::clock_accent_color(ring_accent_kind, is_dark, alpha);
                let ring_cx = body_x + 54.0;
                let ring_cy = body_y + body_h * 0.5;
                let ring_r = 44.0;
                let prog_pct = if ck.timer_total_ms > 0 {
                    (ck.timer_remaining_ms as f32 / ck.timer_total_ms as f32 * 100.0).clamp(0.0, 100.0)
                } else {
                    0.0
                };
                self.draw_battery_ring(dc, brush, ring_cx, ring_cy, ring_r, 4.5, prog_pct.round() as u8, track, ring_col);
                layout.timer_ring_rect = Rect { x: ring_cx - 48.0, y: ring_cy - 48.0, w: 96.0, h: 96.0 };

                let rem_s = crate::clock::format_timer_mmss(ck.timer_remaining_ms);
                let rem_fmt = if rem_s.len() > 5 {
                    &self.fmt_single_center
                } else {
                    &self.fmt_clock_ring_center
                };
                self.draw_direct_text(
                    dc,
                    &rem_s,
                    rem_fmt,
                    Rect { x: ring_cx - 40.0, y: ring_cy - 17.0, w: 80.0, h: 24.0 },
                    brush,
                    fg,
                );
                let sub_lbl = if is_pomo {
                    if ck.timer_running {
                        match ck.pomo_phase {
                            PomodoroPhase::Focus => "专注中",
                            PomodoroPhase::ShortBreak => "短休息",
                            PomodoroPhase::LongBreak => "长休息",
                        }
                    } else {
                        ck.pomo_phase.label_zh()
                    }
                } else if ck.timer_running {
                    "计时中"
                } else {
                    "倒计时"
                };
                self.draw_direct_text(
                    dc,
                    sub_lbl,
                    &self.fmt_exp_tiny_center,
                    Rect { x: ring_cx - 36.0, y: ring_cy + 8.0, w: 72.0, h: 15.0 },
                    brush,
                    ring_col,
                );

                // Right column: Mode switch + Presets/Phases + Actions
                let rx = body_x + 116.0;
                let rw = (body_w - 116.0).max(180.0);

                // Row 1: Mode switcher + cycle dots / quick +/-
                let r_cd = Rect { x: rx, y: body_y + 2.0, w: 54.0, h: 22.0 };
                let r_pm = Rect { x: rx + 58.0, y: body_y + 2.0, w: 54.0, h: 22.0 };
                fill_pill(r_cd, 7.0, if !is_pomo { tab_active_bg } else if hover == ClockHit::TimerSelectMode(TimerMode::Countdown) { row_bg } else { rgba(0.0, 0.0, 0.0, 0.0) });
                fill_pill(r_pm, 7.0, if is_pomo { tab_active_bg } else if hover == ClockHit::TimerSelectMode(TimerMode::Pomodoro) { row_bg } else { rgba(0.0, 0.0, 0.0, 0.0) });
                self.draw_direct_text(dc, "倒计时", &self.fmt_clock_chip, r_cd, brush, if !is_pomo { amber } else { sec });
                self.draw_direct_text(dc, "番茄钟", &self.fmt_clock_chip, r_pm, brush, if is_pomo { coral } else { sec });
                layout.zones.push((ClockHit::TimerSelectMode(TimerMode::Countdown), r_cd));
                layout.zones.push((ClockHit::TimerSelectMode(TimerMode::Pomodoro), r_pm));

                if is_pomo {
                    // 4 cycle dots + today count
                    let dots_x = rx + rw - 92.0;
                    let dots_y = body_y + 13.0;
                    for d in 0..4u8 {
                        let filled = d < ck.pomo_cycle_pos;
                        unsafe {
                            brush.SetColor(if filled { &coral } else { &track });
                            dc.FillEllipse(&D2D1_ELLIPSE { point: D2D_POINT_2F { x: dots_x + d as f32 * 10.0, y: dots_y }, radiusX: 3.0, radiusY: 3.0 }, brush);
                        }
                    }
                    let today_s = if crate::i18n::is_english() {
            format!("Today {}", ck.pomo_completed_today)
        } else {
            format!("今日 {}", ck.pomo_completed_today)
        };
                    self.draw_direct_text(dc, &today_s, &self.fmt_clock_chip, Rect { x: rx + rw - 48.0, y: body_y + 2.0, w: 48.0, h: 22.0 }, brush, muted);
                } else {
                    let r_m1 = Rect { x: rx + rw - 78.0, y: body_y + 2.0, w: 36.0, h: 22.0 };
                    let r_p1 = Rect { x: rx + rw - 38.0, y: body_y + 2.0, w: 38.0, h: 22.0 };
                    fill_pill(r_m1, 7.0, if hover == ClockHit::TimerAdjustSecs(-60) { row_hover } else { row_bg });
                    fill_pill(r_p1, 7.0, if hover == ClockHit::TimerAdjustSecs(60) { row_hover } else { row_bg });
                    self.draw_direct_text(dc, "-1分", &self.fmt_clock_chip, r_m1, brush, sec);
                    self.draw_direct_text(dc, "+1分", &self.fmt_clock_chip, r_p1, brush, sec);
                    layout.zones.push((ClockHit::TimerAdjustSecs(-60), r_m1));
                    layout.zones.push((ClockHit::TimerAdjustSecs(60), r_p1));
                }

                // Row 2: Presets (Countdown) or Phases (Pomodoro)
                let mid_y = body_y + 34.0;
                if is_pomo {
                    let phases = [
                        (PomodoroPhase::Focus, if crate::i18n::is_english() { format!("Focus {}m", cfg.clock_pomo_focus_min) } else { format!("专注 {}分", cfg.clock_pomo_focus_min) }, coral, ClockCompactAccent::Focus),
                        (PomodoroPhase::ShortBreak, if crate::i18n::is_english() { format!("Short {}m", cfg.clock_pomo_short_break_min) } else { format!("短休 {}分", cfg.clock_pomo_short_break_min) }, mint, ClockCompactAccent::Break),
                        (PomodoroPhase::LongBreak, if crate::i18n::is_english() { format!("Long {}m", cfg.clock_pomo_long_break_min) } else { format!("长休 {}分", cfg.clock_pomo_long_break_min) }, mint, ClockCompactAccent::Break),
                    ];
                    let gap = 5.0;
                    let pw = (rw - gap * 2.0) / 3.0;
                    for (i, (ph, lbl, col, acc)) in phases.into_iter().enumerate() {
                        let pr = Rect { x: rx + i as f32 * (pw + gap), y: mid_y, w: pw, h: 26.0 };
                        let sel = ck.pomo_phase == ph;
                        let hit = ClockHit::PomoSelectPhase(ph);
                        let bg = if sel {
                            Self::clock_accent_color(acc, is_dark, 0.18 * alpha)
                        } else if hover == hit {
                            row_hover
                        } else {
                            row_bg
                        };
                        fill_pill(pr, 8.0, bg);
                        self.draw_direct_text(dc, &lbl, &self.fmt_clock_chip, pr, brush, if sel { col } else { sec });
                        layout.zones.push((hit, pr));
                    }
                } else {
                    const PRESETS: [(u64, &str); 5] = [(60, "1分"), (300, "5分"), (600, "10分"), (900, "15分"), (1800, "30分")];
                    let gap = 4.0;
                    let pw = (rw - gap * 4.0) / 5.0;
                    for (i, (secs, lbl)) in PRESETS.iter().copied().enumerate() {
                        let pr = Rect { x: rx + i as f32 * (pw + gap), y: mid_y, w: pw, h: 26.0 };
                        let sel = !ck.timer_running && ck.timer_total_ms == secs * 1000;
                        let hit = ClockHit::TimerPresetSecs(secs);
                        let bg = if sel {
                            Self::clock_accent_color(ClockCompactAccent::Countdown, is_dark, 0.18 * alpha)
                        } else if hover == hit {
                            row_hover
                        } else {
                            row_bg
                        };
                        fill_pill(pr, 8.0, bg);
                        self.draw_direct_text(dc, lbl, &self.fmt_clock_chip, pr, brush, if sel { amber } else { sec });
                        layout.zones.push((hit, pr));
                    }
                }

                // Row 3: Primary Start/Pause + Reset + Skip/+1m
                let act_y = body_y + body_h - 34.0;
                let act_h = 30.0;
                let gap = 6.0;
                let side_w = 54.0;
                let main_w = (rw - side_w * 2.0 - gap * 2.0).max(74.0);
                let r_main = Rect { x: rx, y: act_y, w: main_w, h: act_h };
                let r_rst = Rect { x: rx + main_w + gap, y: act_y, w: side_w, h: act_h };
                let r_ext = Rect { x: r_rst.x + side_w + gap, y: act_y, w: side_w, h: act_h };

                let main_bg = Self::clock_accent_color(ring_accent_kind, is_dark, if hover == ClockHit::TimerToggle { 0.30 * alpha } else { 0.20 * alpha });
                fill_pill(r_main, 10.0, main_bg);
                let main_lbl = if ck.timer_running {
                    "暂停"
                } else if ck.timer_remaining_ms < ck.timer_total_ms && ck.timer_remaining_ms > 0 {
                    "继续"
                } else if is_pomo && ck.pomo_phase == PomodoroPhase::Focus {
                    "开始专注"
                } else {
                    "开始"
                };
                self.draw_direct_text(dc, main_lbl, &self.fmt_clock_btn, r_main, brush, ring_col);
                layout.zones.push((ClockHit::TimerToggle, r_main));

                fill_pill(r_rst, 10.0, if hover == ClockHit::TimerReset { row_hover } else { row_bg });
                self.draw_direct_text(dc, "复位", &self.fmt_clock_btn, r_rst, brush, sec);
                layout.zones.push((ClockHit::TimerReset, r_rst));

                if is_pomo {
                    fill_pill(r_ext, 10.0, if hover == ClockHit::PomoSkipPhase { row_hover } else { row_bg });
                    self.draw_direct_text(dc, "跳过", &self.fmt_clock_btn, r_ext, brush, sec);
                    layout.zones.push((ClockHit::PomoSkipPhase, r_ext));
                } else {
                    let ext_hit = if ck.timer_running { ClockHit::TimerAdjustSecs(60) } else { ClockHit::TimerAdjustSecs(30) };
                    let ext_lbl = if ck.timer_running { "+1分" } else { "+30秒" };
                    fill_pill(r_ext, 10.0, if hover == ext_hit { row_hover } else { row_bg });
                    self.draw_direct_text(dc, ext_lbl, &self.fmt_clock_chip, r_ext, brush, sec);
                    layout.zones.push((ext_hit, r_ext));
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_expanded_weather(
        &self, dc: &ID2D1DeviceContext5, brush: &ID2D1SolidColorBrush, cfg: &AppConfig,
        w: &WeatherData, pill: Rect, corner_r: f32, is_dark: bool, alpha: f32,
        anim_time: f32, skip_sky_backdrop: bool, motion_enabled: bool, perf_mode: bool,
    ) {
        let text_pri = primary_text_color(is_dark, alpha);
        let text_sec = secondary_text_color(is_dark, alpha);
        let pad_x = 14.0;
        let inner_w = (pill.w - pad_x * 2.0).max(160.0);
        let hdr_right = pill.x + pill.w - 44.0; // >= 8dp clearance left of 24x24 settings gear
        let div_col = if is_dark {
            rgba(1.0, 1.0, 1.0, 0.10 * alpha)
        } else {
            rgba(0.08, 0.10, 0.15, 0.09 * alpha)
        };

        if w.needs_key || !w.valid {
            if self.weather_sky_brush.borrow().is_some() {
                *self.weather_sky_brush.borrow_mut() = None;
            }
            self.draw_direct_text(
                dc,
                if w.needs_key { "天气源需要 API Key" } else { "正在获取实时气象…" },
                &self.fmt_exp_hdr_bold,
                Rect { x: pill.x + pad_x, y: pill.y + 48.0, w: inner_w, h: 18.0 },
                brush,
                text_pri,
            );
            self.draw_direct_text(
                dc,
                &w.status_note,
                &self.fmt_exp_sub,
                Rect { x: pill.x + pad_x, y: pill.y + 70.0, w: inner_w, h: 16.0 },
                brush,
                text_sec,
            );
            return;
        }

        // 禁用动效时跳过过渡状态，直接绘制最新静态天空渐变避免冻结在旧时段
        let (vfx_from, vfx_to, vfx_blend, vfx_surface, vfx_env) = if !motion_enabled {
            let target = crate::weather_vfx::WeatherScene::from_weather_data(w.icon, &w.condition, w.is_day, w.wind_kmh);
            (target, target, 1.0, crate::weather_vfx::WeatherSurfaceState::ZERO, crate::weather_vfx::WeatherEnv::from_weather(w))
        } else if let Some((f, to, b, s)) = self.weather_vfx_tr.get().active_state() {
            (f, to, b, s, crate::weather_vfx::WeatherEnv::from_weather(w))
        } else {
            self.step_weather_vfx(w, 0.0)
        };
        if !skip_sky_backdrop {
            let sr = w.sunrise_mins.unwrap_or(360.0);
            let ss = w.sunset_mins.unwrap_or(1080.0);
            let key_bucket = if anim_time.is_finite() && anim_time >= 0.0 {
                (anim_time / 60.0) as i32
            } else {
                0
            };
            let sr_k = w.sunrise_mins.map(|v| v.round().clamp(0.0, 1440.0) as u16);
            let ss_k = w.sunset_mins.map(|v| v.round().clamp(0.0, 1440.0) as u16);
            let tz_k = w.utc_offset_secs.unwrap_or(i32::MIN);
            let cached = self.weather_sun_warm.get();
            let sun_warm = if cached.0 == key_bucket && cached.1 == sr_k && cached.2 == ss_k && cached.3 == tz_k {
                cached.4
            } else {
                let v = crate::weather_vfx::CelestialState::compute(
                    crate::weather_vfx::current_local_mins(w.utc_offset_secs),
                    sr, ss, 0.5,
                ).sun_warm;
                self.weather_sun_warm.set((key_bucket, sr_k, ss_k, tz_k, v));
                v
            };
            self.draw_weather_sky_backdrop(dc, vfx_from, vfx_to, vfx_blend, vfx_env.is_day, sun_warm, pill, corner_r, is_dark, alpha);
        } else if self.weather_sky_brush.borrow().is_some() {
            *self.weather_sky_brush.borrow_mut() = None;
        }
        if motion_enabled {
            crate::weather_vfx::d2d::draw_weather_background_vfx(
                dc, brush, self.round_stroke.as_ref(), vfx_from, vfx_to, vfx_blend, vfx_surface,
                vfx_env, pill, corner_r, is_dark, alpha, anim_time, perf_mode,
            );
        }

        let city = if w.city.is_empty() { "当前位置" } else { w.city.as_str() };
        let temp_str = format!("{:.0}°", w.temp_c.round());
        let hl_compact = match (w.temp_max_c, w.temp_min_c) {
            (Some(hi), Some(lo)) => format!("{:.0}° / {:.0}°", hi.round(), lo.round()),
            _ => if crate::i18n::is_english() { format!("Feels {:.0}°", w.feels_like_c.round()) } else { format!("体感 {:.0}°", w.feels_like_c.round()) },
        };
        let wind_str = if w.wind_dir.is_empty() {
            format!("{:.0} km/h", w.wind_kmh.round())
        } else {
            format!("{} {:.0}km/h", w.wind_dir, w.wind_kmh.round())
        };
        let extra_lbl = if w.pressure_hpa.is_some() {
            "气压"
        } else if w.visibility_km.is_some() {
            "能见度"
        } else {
            "体感"
        };
        let extra_val = if let Some(p) = w.pressure_hpa {
            format!("{:.0} hPa", p.round())
        } else if let Some(vis) = w.visibility_km {
            format!("{:.0} km", vis.round())
        } else {
            format!("{:.0}°", w.feels_like_c.round())
        };

        let (_, div_y, detail_mid_y) =
            crate::weather_vfx::d2d::weather_card_ledge_ys(cfg.weather_expanded_style, pill);
        match cfg.weather_expanded_style {
            WeatherExpandedStyle::Atmosphere => {
                self.draw_location_pin(dc, brush, pill.x + pad_x + 4.0, pill.y + 20.0, text_pri);
                let city_w = (hdr_right - (pill.x + pad_x + 12.0)).max(80.0);
                self.draw_direct_text(
                    dc,
                    city,
                    &self.fmt_exp_hdr_bold,
                    Rect { x: pill.x + pad_x + 12.0, y: pill.y + 12.0, w: city_w, h: 16.0 },
                    brush,
                    text_pri,
                );
                self.draw_direct_text(
                    dc,
                    &temp_str,
                    &self.fmt_exp_weather_hero,
                    Rect { x: pill.x + pad_x - 1.0, y: pill.y + 30.0, w: 108.0, h: 36.0 },
                    brush,
                    text_pri,
                );

                let right_x = pill.x + pad_x + 104.0;
                let right_w = (pill.x + pill.w - pad_x - right_x).max(80.0);
                let cond_line = if crate::i18n::is_english() {
            format!("{} · Feels {:.0}°", crate::i18n::tr(&w.condition), w.feels_like_c.round())
        } else {
            format!("{} · 体感 {:.0}°", w.condition, w.feels_like_c.round())
        };
                self.draw_direct_text(
                    dc,
                    &cond_line,
                    &self.fmt_exp_right_sub,
                    Rect { x: right_x, y: pill.y + 39.0, w: right_w, h: 14.0 },
                    brush,
                    text_pri,
                );
                let sub_right = if crate::i18n::is_english() {
            format!("{} · Hum {}%", hl_compact, w.humidity)
        } else {
            format!("{} · 湿度 {}%", hl_compact, w.humidity)
        };
                self.draw_direct_text(
                    dc,
                    &sub_right,
                    &self.fmt_exp_right_sub,
                    Rect { x: right_x, y: pill.y + 54.0, w: right_w, h: 13.0 },
                    brush,
                    text_sec,
                );

                unsafe {
                    brush.SetColor(&div_col);
                    dc.DrawLine(
                        D2D_POINT_2F { x: pill.x + pad_x, y: div_y },
                        D2D_POINT_2F { x: pill.x + pill.w - pad_x, y: div_y },
                        brush,
                        0.75,
                        None,
                    );
                }

                if !w.hourly.is_empty() {
                    let count = w.hourly.len().min(5);
                    let col_w = inner_w / (count as f32);
                    for (i, h) in w.hourly.iter().take(5).enumerate() {
                        let cx_left = pill.x + pad_x + (i as f32) * col_w;
                        let cx_mid = cx_left + col_w * 0.5;
                        self.draw_direct_text(
                            dc,
                            &h.hour_label,
                            &self.fmt_exp_tiny_center,
                            Rect { x: cx_left, y: pill.y + 76.5, w: col_w, h: 13.0 },
                            brush,
                            text_sec,
                        );
                        self.draw_weather_icon(dc, brush, h.icon, cx_mid, pill.y + 100.0, is_dark, alpha);
                        let ht = format!("{:.0}°", h.temp_c.round());
                        self.draw_direct_text(
                            dc,
                            &ht,
                            &self.fmt_exp_center,
                            Rect { x: cx_left, y: pill.y + 113.0, w: col_w, h: 15.0 },
                            brush,
                            text_pri,
                        );
                    }
                } else {
                    let col_w = inner_w / 3.0;
                    let cols = [
                        ("湿度", format!("{}%", w.humidity), [0.22, 0.74, 0.97]),
                        ("风力", wind_str, [0.22, 0.89, 0.78]),
                        (extra_lbl, extra_val, [0.98, 0.75, 0.14]),
                    ];
                    for (i, (lbl, val, acc)) in cols.iter().enumerate() {
                        let cx_left = pill.x + pad_x + (i as f32) * col_w;
                        if i > 0 {
                            unsafe {
                                brush.SetColor(&div_col);
                                dc.DrawLine(
                                    D2D_POINT_2F { x: cx_left, y: pill.y + 82.0 },
                                    D2D_POINT_2F { x: cx_left, y: pill.y + 122.0 },
                                    brush,
                                    0.75,
                                    None,
                                );
                            }
                        }
                        self.draw_direct_text(
                            dc,
                            lbl,
                            &self.fmt_exp_tiny_center,
                            Rect { x: cx_left + 4.0, y: pill.y + 84.0, w: col_w - 8.0, h: 13.0 },
                            brush,
                            rgba(acc[0], acc[1], acc[2], 0.92 * alpha),
                        );
                        self.draw_direct_text(
                            dc,
                            val,
                            &self.fmt_exp_center,
                            Rect { x: cx_left + 4.0, y: pill.y + 101.0, w: col_w - 8.0, h: 17.0 },
                            brush,
                            text_pri,
                        );
                    }
                }
            }
            WeatherExpandedStyle::Hourly => {
                let hdr_w_row1 = (hdr_right - (pill.x + pad_x + 12.0)).max(90.0);
                let hdr_w_row2 = (hdr_right - (pill.x + pad_x)).max(110.0);
                self.draw_location_pin(dc, brush, pill.x + pad_x + 4.0, pill.y + 18.5, text_pri);
                let hdr = format!("{}  {}  {}", city, temp_str, w.condition);
                self.draw_direct_text(
                    dc,
                    &hdr,
                    &self.fmt_exp_hdr_bold,
                    Rect { x: pill.x + pad_x + 12.0, y: pill.y + 10.5, w: hdr_w_row1, h: 16.0 },
                    brush,
                    text_pri,
                );
                let sub = if crate::i18n::is_english() {
            format!("{} · Hum {}% · {}", hl_compact, w.humidity, crate::i18n::tr(&wind_str))
        } else {
            format!("{} · 湿度 {}% · {}", hl_compact, w.humidity, wind_str)
        };
                self.draw_direct_text(
                    dc,
                    &sub,
                    &self.fmt_exp_tiny_left,
                    Rect { x: pill.x + pad_x, y: pill.y + 27.5, w: hdr_w_row2, h: 13.0 },
                    brush,
                    text_sec,
                );

                unsafe {
                    brush.SetColor(&div_col);
                    dc.DrawLine(
                        D2D_POINT_2F { x: pill.x + pad_x, y: div_y },
                        D2D_POINT_2F { x: pill.x + pill.w - pad_x, y: div_y },
                        brush,
                        0.75,
                        None,
                    );
                }

                if w.daily.len() >= 2 {
                    let count = w.daily.len().min(5);
                    let col_w = inner_w / (count as f32);
                    let x0 = pill.x + pad_x;

                    let mut t_max = f32::NEG_INFINITY;
                    let mut t_min = f32::INFINITY;
                    for d in w.daily.iter().take(count) {
                        t_max = t_max.max(d.temp_max_c);
                        t_min = t_min.min(d.temp_min_c);
                    }
                    let span = (t_max - t_min).max(4.0);
                    let curve_top = pill.y + 95.5;
                    let curve_h = 17.0;

                    let mut hi_pts = [D2D_POINT_2F::default(); 5];
                    let mut lo_pts = [D2D_POINT_2F::default(); 5];
                    for (i, d) in w.daily.iter().take(count).enumerate() {
                        let cx_left = x0 + (i as f32) * col_w;
                        let cx_mid = cx_left + col_w * 0.5;
                        self.draw_direct_text(
                            dc,
                            &d.day_label,
                            &self.fmt_exp_tiny_center,
                            Rect { x: cx_left, y: pill.y + 48.5, w: col_w, h: 13.0 },
                            brush,
                            if i == 0 { text_pri } else { text_sec },
                        );
                        self.draw_weather_icon(dc, brush, d.icon, cx_mid, pill.y + 69.0, is_dark, alpha);
                        let hi_s = format!("{:.0}°", d.temp_max_c.round());
                        self.draw_direct_text(
                            dc,
                            &hi_s,
                            &self.fmt_exp_tiny_center,
                            Rect { x: cx_left, y: pill.y + 79.5, w: col_w, h: 13.0 },
                            brush,
                            text_pri,
                        );
                        let lo_s = format!("{:.0}°", d.temp_min_c.round());
                        self.draw_direct_text(
                            dc,
                            &lo_s,
                            &self.fmt_exp_tiny_center,
                            Rect { x: cx_left, y: pill.y + 115.5, w: col_w, h: 13.0 },
                            brush,
                            text_sec,
                        );
                        let hi_norm = ((d.temp_max_c - t_min) / span).clamp(0.0, 1.0);
                        let lo_norm = ((d.temp_min_c - t_min) / span).clamp(0.0, 1.0);
                        hi_pts[i] = D2D_POINT_2F { x: cx_mid, y: curve_top + (1.0 - hi_norm) * curve_h };
                        lo_pts[i] = D2D_POINT_2F { x: cx_mid, y: curve_top + (1.0 - lo_norm) * curve_h };
                    }

                    let hi_col = rgba(0.98, 0.75, 0.24, 0.90 * alpha);
                    let lo_col = rgba(0.28, 0.78, 0.98, 0.88 * alpha);
                    let node_core = if is_dark {
                        rgba(1.0, 1.0, 1.0, 0.96 * alpha)
                    } else {
                        rgba(0.10, 0.12, 0.16, 0.94 * alpha)
                    };
                    let stroke = self.round_stroke.as_ref();
                    unsafe {
                        for k in 1..count {
                            brush.SetColor(&hi_col);
                            dc.DrawLine(hi_pts[k - 1], hi_pts[k], brush, 1.6, stroke);
                            brush.SetColor(&lo_col);
                            dc.DrawLine(lo_pts[k - 1], lo_pts[k], brush, 1.5, stroke);
                        }
                        for k in 0..count {
                            brush.SetColor(&hi_col);
                            dc.FillEllipse(&D2D1_ELLIPSE { point: hi_pts[k], radiusX: 3.1, radiusY: 3.1 }, brush);
                            brush.SetColor(&node_core);
                            dc.FillEllipse(&D2D1_ELLIPSE { point: hi_pts[k], radiusX: 1.5, radiusY: 1.5 }, brush);

                            brush.SetColor(&lo_col);
                            dc.FillEllipse(&D2D1_ELLIPSE { point: lo_pts[k], radiusX: 2.9, radiusY: 2.9 }, brush);
                            brush.SetColor(&node_core);
                            dc.FillEllipse(&D2D1_ELLIPSE { point: lo_pts[k], radiusX: 1.4, radiusY: 1.4 }, brush);
                        }
                    }
                } else {
                    let col_w = inner_w / 3.0;
                    let cols = [
                        ("体感温度", format!("{:.0}°", w.feels_like_c.round()), [0.98, 0.75, 0.14]),
                        ("相对湿度", format!("{}%", w.humidity), [0.22, 0.74, 0.97]),
                        (extra_lbl, extra_val, [0.22, 0.89, 0.78]),
                    ];
                    for (i, (lbl, val, acc)) in cols.iter().enumerate() {
                        let cx_left = pill.x + pad_x + (i as f32) * col_w;
                        if i > 0 {
                            unsafe {
                                brush.SetColor(&div_col);
                                dc.DrawLine(
                                    D2D_POINT_2F { x: cx_left, y: pill.y + 62.0 },
                                    D2D_POINT_2F { x: cx_left, y: pill.y + 114.0 },
                                    brush,
                                    0.75,
                                    None,
                                );
                            }
                        }
                        self.draw_direct_text(
                            dc,
                            lbl,
                            &self.fmt_exp_tiny_center,
                            Rect { x: cx_left + 4.0, y: pill.y + 68.0, w: col_w - 8.0, h: 13.0 },
                            brush,
                            rgba(acc[0], acc[1], acc[2], 0.92 * alpha),
                        );
                        self.draw_direct_text(
                            dc,
                            val,
                            &self.fmt_exp_center,
                            Rect { x: cx_left + 4.0, y: pill.y + 87.0, w: col_w - 8.0, h: 18.0 },
                            brush,
                            text_pri,
                        );
                    }
                }
            }
            WeatherExpandedStyle::Detailed => {
                self.draw_location_pin(dc, brush, pill.x + pad_x + 4.0, pill.y + 24.0, text_pri);
                let city_w = (hdr_right - (pill.x + pad_x + 12.0)).max(80.0);
                self.draw_direct_text(
                    dc,
                    city,
                    &self.fmt_exp_hdr_bold,
                    Rect { x: pill.x + pad_x + 12.0, y: pill.y + 16.0, w: city_w, h: 16.0 },
                    brush,
                    text_pri,
                );

                unsafe {
                    brush.SetColor(&div_col);
                    dc.DrawLine(
                        D2D_POINT_2F { x: pill.x + pad_x, y: div_y },
                        D2D_POINT_2F { x: pill.x + pill.w - pad_x, y: div_y },
                        brush,
                        0.75,
                        None,
                    );
                }

                let left_w = (inner_w * 0.36).clamp(92.0, 128.0);
                self.draw_direct_text(
                    dc,
                    &temp_str,
                    &self.fmt_exp_weather_hero,
                    Rect { x: pill.x + pad_x - 1.0, y: pill.y + 46.0, w: left_w, h: 38.0 },
                    brush,
                    text_pri,
                );
                self.draw_weather_icon(dc, brush, w.icon, pill.x + pad_x + 7.5, pill.y + 96.0, is_dark, alpha);
                self.draw_direct_text(
                    dc,
                    &w.condition,
                    &self.fmt_exp_sub,
                    Rect { x: pill.x + pad_x + 19.0, y: pill.y + 88.5, w: left_w - 19.0, h: 15.0 },
                    brush,
                    text_pri,
                );
                self.draw_direct_text(
                    dc,
                    &hl_compact,
                    &self.fmt_exp_tiny_left,
                    Rect { x: pill.x + pad_x, y: pill.y + 109.5, w: left_w, h: 14.0 },
                    brush,
                    text_sec,
                );

                let vdiv_x = pill.x + pad_x + left_w + 6.0;
                let grid_x = vdiv_x + 12.0;
                let grid_w = (pill.x + pill.w - pad_x - grid_x).max(116.0);
                let grid_y = pill.y + 47.0;
                let grid_h = 80.0;
                let col_gap = 10.0;
                let cw = (grid_w - col_gap) * 0.5;
                let ch = grid_h * 0.5;
                unsafe {
                    brush.SetColor(&div_col);
                    dc.DrawLine(
                        D2D_POINT_2F { x: vdiv_x, y: pill.y + 50.0 },
                        D2D_POINT_2F { x: vdiv_x, y: pill.y + 124.0 },
                        brush,
                        0.75,
                        None,
                    );
                    dc.DrawLine(
                        D2D_POINT_2F { x: grid_x, y: detail_mid_y },
                        D2D_POINT_2F { x: grid_x + grid_w, y: detail_mid_y },
                        brush,
                        0.75,
                        None,
                    );
                }

                let cells = [
                    ("体感温度", format!("{:.0}°", w.feels_like_c.round()), [0.98, 0.75, 0.14]),
                    ("相对湿度", format!("{}%", w.humidity), [0.22, 0.74, 0.97]),
                    ("风速风向", wind_str, [0.22, 0.89, 0.78]),
                    (extra_lbl, extra_val, [0.65, 0.55, 0.98]),
                ];
                for (idx, (lbl, val, acc)) in cells.iter().enumerate() {
                    let col = (idx % 2) as f32;
                    let row = (idx / 2) as f32;
                    let cx = grid_x + col * (cw + col_gap);
                    let cy = grid_y + row * ch + if row > 0.0 { 4.0 } else { 0.0 };
                    self.draw_direct_text(
                        dc,
                        lbl,
                        &self.fmt_exp_tiny_left,
                        Rect { x: cx, y: cy + 2.0, w: cw, h: 12.0 },
                        brush,
                        rgba(acc[0], acc[1], acc[2], 0.92 * alpha),
                    );
                    self.draw_direct_text(
                        dc,
                        val,
                        &self.fmt_exp_sub,
                        Rect { x: cx, y: cy + 16.5, w: cw, h: 16.0 },
                        brush,
                        text_pri,
                    );
                }
            }
        }

        if motion_enabled {
            crate::weather_vfx::d2d::draw_weather_foreground_vfx(
                dc, brush, self.round_stroke.as_ref(), vfx_from, vfx_to, vfx_blend, vfx_surface,
                vfx_env, cfg.weather_expanded_style, pill, corner_r, is_dark, alpha, anim_time, perf_mode,
            );
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_weather_sky_backdrop(
        &self, dc: &ID2D1DeviceContext5, from: crate::weather_vfx::WeatherScene,
        to: crate::weather_vfx::WeatherScene, blend: f32, is_day: bool, sun_warm: f32,
        pill: Rect, corner_r: f32, is_dark: bool, alpha: f32,
    ) {
        let sky = crate::weather_vfx::blended_sky_backdrop(from, to, blend, is_dark, is_day, sun_warm);
        let (q, top_a, bot_a) = (|v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u8, sky.top_a * alpha, sky.bot_a * alpha);
        let key: WeatherSkyBrushKey = (
            [q(sky.top[0]), q(sky.top[1]), q(sky.top[2]), q(top_a)],
            [q(sky.bot[0]), q(sky.bot[1]), q(sky.bot[2]), q(bot_a)],
        );
        let (start_pt, end_pt) = (D2D_POINT_2F { x: pill.x, y: pill.y }, D2D_POINT_2F { x: pill.x + pill.w * 0.6, y: pill.y + pill.h });
        let mut cache = self.weather_sky_brush.borrow_mut();
        if cache.as_ref().is_none_or(|(k, _)| *k != key) {
            let stops = [
                D2D1_GRADIENT_STOP { position: 0.0, color: rgba(sky.top[0], sky.top[1], sky.top[2], top_a) },
                D2D1_GRADIENT_STOP { position: 1.0, color: rgba(sky.bot[0], sky.bot[1], sky.bot[2], bot_a) },
            ];
            *cache = unsafe {
                ID2D1RenderTarget::CreateGradientStopCollection(dc, &stops, D2D1_GAMMA_2_2, D2D1_EXTEND_MODE_CLAMP)
                    .ok()
                    .and_then(|sc| dc.CreateLinearGradientBrush(&D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES { startPoint: start_pt, endPoint: end_pt }, None, &sc).ok())
                    .map(|lg| (key, lg))
            };
        }
        if let Some((_, lg)) = cache.as_ref() {
            let r = corner_r.max(0.0).min(pill.w * 0.5).min(pill.h * 0.5);
            unsafe {
                lg.SetStartPoint(start_pt);
                lg.SetEndPoint(end_pt);
                dc.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: pill.d2d(), radiusX: r, radiusY: r }, lg);
            }
        }
    }

    fn draw_location_pin(
        &self,
        dc: &ID2D1DeviceContext5,
        brush: &ID2D1SolidColorBrush,
        cx: f32,
        cy: f32,
        color: D2D1_COLOR_F,
    ) {
        unsafe {
            brush.SetColor(&color);
            dc.FillEllipse(
                &D2D1_ELLIPSE { point: D2D_POINT_2F { x: cx, y: cy - 1.2 }, radiusX: 3.1, radiusY: 3.1 },
                brush,
            );
            dc.DrawLine(
                D2D_POINT_2F { x: cx - 1.8, y: cy + 0.6 },
                D2D_POINT_2F { x: cx, y: cy + 4.0 },
                brush,
                1.4,
                self.round_stroke.as_ref(),
            );
            dc.DrawLine(
                D2D_POINT_2F { x: cx + 1.8, y: cy + 0.6 },
                D2D_POINT_2F { x: cx, y: cy + 4.0 },
                brush,
                1.4,
                self.round_stroke.as_ref(),
            );
            let hole = rgba(0.08, 0.10, 0.14, 0.85 * color.a);
            brush.SetColor(&hole);
            dc.FillEllipse(
                &D2D1_ELLIPSE { point: D2D_POINT_2F { x: cx, y: cy - 1.2 }, radiusX: 1.2, radiusY: 1.2 },
                brush,
            );
        }
    }



    #[allow(clippy::too_many_arguments)]
    fn draw_expanded_resource(
        &mut self,
        gpu: &GpuContext,
        dc: &ID2D1DeviceContext5,
        brush: &ID2D1SolidColorBrush,
        cfg: &AppConfig,
        snap: &WidgetSnapshot,
        pill: Rect,
        is_dark: bool,
        alpha: f32,
    ) {
        let text_pri = primary_text_color(is_dark, alpha);
        let text_sec = secondary_text_color(is_dark, alpha);
        let track_col = track_bg_color(is_dark, alpha);
        let pad_x = 14.0;
        let pad_bottom = 14.0;
        let inner_w = (pill.w - pad_x * 2.0).max(160.0);

        let cpu_rgb = if is_dark { [0.22, 0.89, 0.78] } else { [0.05, 0.58, 0.53] };
        let gpu_rgb = if is_dark { [0.65, 0.55, 0.98] } else { [0.49, 0.23, 0.93] };
        let ram_rgb = if is_dark { [0.98, 0.75, 0.14] } else { [0.85, 0.47, 0.02] };
        let cpu_col = rgba(cpu_rgb[0], cpu_rgb[1], cpu_rgb[2], 0.96 * alpha);
        let gpu_col = rgba(gpu_rgb[0], gpu_rgb[1], gpu_rgb[2], 0.96 * alpha);
        let ram_col = rgba(ram_rgb[0], ram_rgb[1], ram_rgb[2], 0.96 * alpha);

        let gpu_lbl = if !snap.gpu_short_name.is_empty() {
            snap.gpu_short_name.as_str()
        } else {
            gpu.gpu_name.as_str()
        };
        let header_meta = if snap.logical_cores > 0 {
            if crate::i18n::is_english() {
                format!("{}C · {}", snap.logical_cores, gpu_lbl)
            } else {
                format!("{} 核 · {}", snap.logical_cores, gpu_lbl)
            }
        } else {
            gpu_lbl.to_string()
        };
        self.draw_card_header(dc, brush, pill, "系统", "性能", cpu_rgb, &header_meta, is_dark, alpha);

        let card_y = pill.y + 42.0;
        let card_h = (pill.h - 42.0 - pad_bottom).max(80.0);

        match cfg.resource_expanded_style {
            ResourceExpandedStyle::TriRings => {
                let gap = 8.0;
                let card_w = (inner_w - gap * 2.0) / 3.0;

                let cpu_sub = if snap.logical_cores > 0 {
                    if crate::i18n::is_english() {
                format!("{} Threads", snap.logical_cores)
            } else {
                format!("{} 逻辑核", snap.logical_cores)
            }
                } else {
                    "处理器".to_string()
                };
                let gpu_sub = if snap.vram_total_gb > 0.2 {
                    format!("{:.1}/{:.0}G", snap.vram_used_gb, snap.vram_total_gb.round())
                } else {
                    "WDDM".to_string()
                };
                let ram_sub = if snap.ram_total_gb > 0.2 {
                    format!("{:.1}/{:.0}G", snap.ram_used_gb, snap.ram_total_gb.round())
                } else {
                    "物理内存".to_string()
                };

                let items: [(&str, f32, f32, &str, [f32; 3], &[f32; CPU_PULSE_POINTS]); 3] = [
                    ("CPU", snap.cpu_percent, snap.cpu_peak_percent, &cpu_sub, cpu_rgb, &snap.cpu_history),
                    ("显卡", snap.gpu_percent, snap.gpu_peak_percent, &gpu_sub, gpu_rgb, &snap.gpu_history),
                    ("内存", snap.ram_percent, snap.ram_peak_percent, &ram_sub, ram_rgb, &snap.ram_history),
                ];

                for (idx, (title, pct, peak, sub, rgb, hist)) in items.iter().enumerate() {
                    let cr = Rect {
                        x: pill.x + pad_x + (idx as f32) * (card_w + gap),
                        y: card_y,
                        w: card_w,
                        h: card_h,
                    };
                    self.draw_luminous_bento_card(dc, brush, cr, 14.0, *rgb, is_dark, alpha);
                    let acc = rgba(rgb[0], rgb[1], rgb[2], 0.96 * alpha);

                    unsafe {
                        brush.SetColor(&acc);
                        dc.FillEllipse(
                            &D2D1_ELLIPSE {
                                point: D2D_POINT_2F { x: cr.x + 10.5, y: cr.y + 13.5 },
                                radiusX: 2.5,
                                radiusY: 2.5,
                            },
                            brush,
                        );
                    }
                    self.draw_direct_text(
                        dc,
                        title,
                        &self.fmt_exp_sub,
                        Rect { x: cr.x + 16.0, y: cr.y + 7.0, w: 34.0, h: 13.0 },
                        brush,
                        text_pri,
                    );
                    let pk_s = if crate::i18n::is_english() {
                format!("Pk {:.0}%", peak.max(*pct).round())
            } else {
                format!("峰{:.0}%", peak.max(*pct).round())
            };
                    self.draw_direct_text(
                        dc,
                        &pk_s,
                        &self.fmt_exp_right_sub,
                        Rect { x: cr.x + 48.0, y: cr.y + 7.0, w: (cr.w - 56.0).max(24.0), h: 13.0 },
                        brush,
                        text_sec,
                    );

                    let bar_w = 10.0;
                    let vbar = Rect {
                        x: cr.x + cr.w - 8.0 - bar_w,
                        y: cr.y + 23.0,
                        w: bar_w,
                        h: cr.h - 31.0,
                    };
                    self.draw_luminous_vbar(dc, brush, vbar, (*pct / 100.0).clamp(0.0, 1.0), *rgb, is_dark, alpha);

                    let left_w = (vbar.x - cr.x - 14.0).max(38.0);
                    let num_s = format!("{:.0}", pct.round());
                    self.draw_direct_text(
                        dc,
                        &num_s,
                        &self.fmt_exp_card_num,
                        Rect { x: cr.x + 8.0, y: cr.y + 21.0, w: left_w, h: 24.0 },
                        brush,
                        text_pri,
                    );
                    let num_w = if pct.round() >= 100.0 {
                        36.5
                    } else if pct.round() >= 10.0 {
                        25.0
                    } else {
                        13.5
                    };
                    self.draw_direct_text(
                        dc,
                        "%",
                        &self.fmt_exp_unit,
                        Rect { x: cr.x + 8.0 + num_w, y: cr.y + 30.5, w: 13.0, h: 12.0 },
                        brush,
                        text_sec,
                    );
                    self.draw_direct_text(
                        dc,
                        sub,
                        &self.fmt_exp_tiny_left,
                        Rect { x: cr.x + 8.0, y: cr.y + 46.0, w: left_w + 2.0, h: 12.0 },
                        brush,
                        text_sec,
                    );

                    let spark = Rect {
                        x: cr.x + 8.0,
                        y: cr.y + cr.h - 25.0,
                        w: left_w.max(24.0),
                        h: 17.0,
                    };
                    self.draw_luminous_sparkline(dc, brush, spark, hist, snap.cpu_history_len, *rgb, alpha);
                }
            }
            ResourceExpandedStyle::CoreWave => {
                let gap = 8.0;
                let half_w = (inner_w - gap) * 0.5;

                let left_r = Rect { x: pill.x + pad_x, y: card_y, w: half_w, h: card_h };
                self.draw_luminous_bento_card(dc, brush, left_r, 14.0, cpu_rgb, is_dark, alpha);
                let cpu_hdr = format!("CPU {:.0}%", snap.cpu_percent.round());
                self.draw_direct_text(
                    dc,
                    &cpu_hdr,
                    &self.fmt_exp_sub,
                    Rect { x: left_r.x + 10.0, y: left_r.y + 7.0, w: 62.0, h: 13.0 },
                    brush,
                    cpu_col,
                );
                let cores_lbl = format!(
                    "{} 核 · 峰 {:.0}%",
                    snap.logical_cores.max(snap.core_bar_count),
                    snap.cpu_peak_percent.max(snap.cpu_percent).round()
                );
                self.draw_direct_text(
                    dc,
                    &cores_lbl,
                    &self.fmt_exp_right_sub,
                    Rect { x: left_r.x + 68.0, y: left_r.y + 7.0, w: (left_r.w - 78.0).max(32.0), h: 13.0 },
                    brush,
                    text_sec,
                );
                let bars = snap.core_bar_count.clamp(4, CORE_MATRIX_MAX_BARS);
                let bgap = 4.0;
                let bw = ((left_r.w - 20.0 - bgap * ((bars - 1) as f32)) / (bars as f32)).clamp(4.0, 11.0);
                let total_bw = bw * (bars as f32) + bgap * ((bars - 1) as f32);
                let bx0 = left_r.x + (left_r.w - total_bw) * 0.5;
                let btop = left_r.y + 25.0;
                let bh = left_r.h - 33.0;
                for b in 0..bars {
                    let bx = bx0 + (b as f32) * (bw + bgap);
                    let load = snap.core_loads[b].clamp(0.0, 1.0);
                    self.draw_luminous_vbar(
                        dc,
                        brush,
                        Rect { x: bx, y: btop, w: bw, h: bh },
                        load,
                        cpu_rgb,
                        is_dark,
                        alpha,
                    );
                }

                let right_r = Rect { x: left_r.x + half_w + gap, y: card_y, w: half_w, h: card_h };
                self.draw_luminous_bento_card(dc, brush, right_r, 14.0, gpu_rgb, is_dark, alpha);
                let g_lbl = format!("GPU {:.0}%", snap.gpu_percent.round());
                let r_lbl = if crate::i18n::is_english() {
                format!("RAM {:.0}%", snap.ram_percent.round())
            } else {
                format!("内存 {:.0}%", snap.ram_percent.round())
            };
                self.draw_direct_text(
                    dc,
                    &g_lbl,
                    &self.fmt_exp_sub,
                    Rect { x: right_r.x + 10.0, y: right_r.y + 7.0, w: 62.0, h: 13.0 },
                    brush,
                    gpu_col,
                );
                self.draw_direct_text(
                    dc,
                    &r_lbl,
                    &self.fmt_exp_right_sub,
                    Rect { x: right_r.x + 68.0, y: right_r.y + 7.0, w: (right_r.w - 78.0).max(32.0), h: 13.0 },
                    brush,
                    ram_col,
                );
                let gr = Rect {
                    x: right_r.x + 10.0,
                    y: right_r.y + 25.0,
                    w: right_r.w - 20.0,
                    h: right_r.h - 46.0,
                };
                self.draw_luminous_sparkline(dc, brush, gr, &snap.gpu_history, snap.cpu_history_len, gpu_rgb, alpha);
                self.draw_luminous_sparkline(dc, brush, gr, &snap.cpu_history, snap.cpu_history_len, cpu_rgb, alpha);
                let mem_line = if snap.ram_total_gb > 0.2 {
                    let free_gb = (snap.ram_total_gb - snap.ram_used_gb).max(0.0);
                    let total_gb = snap.ram_total_gb.round();
                    if crate::i18n::is_english() {
                        format!("{free_gb:.1} / {total_gb:.0} GB free")
                    } else {
                        format!("可用 {free_gb:.1} GB / 共 {total_gb:.0} GB")
                    }
                } else {
                    "实时硬件负载曲线".to_string()
                };
                self.draw_direct_text(
                    dc,
                    &mem_line,
                    &self.fmt_exp_tiny_center,
                    Rect { x: right_r.x + 8.0, y: right_r.y + right_r.h - 17.0, w: right_r.w - 16.0, h: 12.0 },
                    brush,
                    text_sec,
                );
            }
            ResourceExpandedStyle::MetricBars => {
                let gap = 8.0;
                let card_w = (inner_w - gap * 2.0) / 3.0;
                let ram_detail = if snap.ram_total_gb > 0.2 {
                    format!("{:.1}/{:.0}G", snap.ram_used_gb, snap.ram_total_gb.round())
                } else {
                    "内存".to_string()
                };
                let gpu_detail = if snap.vram_total_gb > 0.2 {
                    if crate::i18n::is_english() {
                    format!("VRAM {:.1}G", snap.vram_used_gb)
                } else {
                    format!("显存 {:.1}G", snap.vram_used_gb)
                }
                } else {
                    "显卡".to_string()
                };
                let cpu_detail = if snap.logical_cores > 0 {
                    if crate::i18n::is_english() {
                    format!("{} Cores", snap.logical_cores)
                } else {
                    format!("{} 核", snap.logical_cores)
                }
                } else {
                    "处理器".to_string()
                };
                let cards = [
                    ("CPU", &cpu_detail, snap.cpu_percent, cpu_rgb, cpu_col),
                    ("GPU", &gpu_detail, snap.gpu_percent, gpu_rgb, gpu_col),
                    ("RAM", &ram_detail, snap.ram_percent, ram_rgb, ram_col),
                ];
                for (idx, (lbl, sub, pct, rgb, col)) in cards.iter().enumerate() {
                    let cr = Rect {
                        x: pill.x + pad_x + (idx as f32) * (card_w + gap),
                        y: card_y,
                        w: card_w,
                        h: card_h,
                    };
                    self.draw_luminous_bento_card(dc, brush, cr, 14.0, *rgb, is_dark, alpha);
                    let r = 19.5;
                    let rcx = cr.x + cr.w * 0.5;
                    let rcy = cr.y + 29.0;
                    self.draw_expanded_ring(dc, brush, rcx, rcy, r, 3.2, *pct / 100.0, track_col, *col);
                    let val_s = format!("{:.0}%", pct.round());
                    self.draw_direct_text(
                        dc,
                        &val_s,
                        &self.fmt_exp_center,
                        Rect { x: rcx - r, y: rcy - 8.5, w: r * 2.0, h: 17.0 },
                        brush,
                        text_pri,
                    );
                    self.draw_direct_text(
                        dc,
                        lbl,
                        &self.fmt_exp_tiny_center,
                        Rect { x: cr.x + 6.0, y: cr.y + 53.5, w: cr.w - 12.0, h: 12.5 },
                        brush,
                        *col,
                    );
                    self.draw_direct_text(
                        dc,
                        sub,
                        &self.fmt_exp_tiny_center,
                        Rect { x: cr.x + 6.0, y: cr.y + 67.5, w: cr.w - 12.0, h: 12.0 },
                        brush,
                        text_sec,
                    );
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_expanded_network(
        &self,
        dc: &ID2D1DeviceContext5,
        brush: &ID2D1SolidColorBrush,
        cfg: &AppConfig,
        snap: &WidgetSnapshot,
        pill: Rect,
        is_dark: bool,
        alpha: f32,
    ) {
        let text_pri = primary_text_color(is_dark, alpha);
        let text_sec = secondary_text_color(is_dark, alpha);
        let dl_rgb = if is_dark { [0.22, 0.74, 0.97] } else { [0.01, 0.52, 0.78] };
        let ul_rgb = if is_dark { [0.20, 0.83, 0.60] } else { [0.02, 0.59, 0.41] };
        let dl_col = rgba(dl_rgb[0], dl_rgb[1], dl_rgb[2], 0.96 * alpha);
        let ul_col = rgba(ul_rgb[0], ul_rgb[1], ul_rgb[2], 0.96 * alpha);
        let pad_x = 14.0;
        let pad_bottom = 14.0;
        let inner_w = (pill.w - pad_x * 2.0).max(160.0);

        let (dl_num, dl_unit) = split_speed_num_unit(snap.rx_bps);
        let (ul_num, ul_unit) = split_speed_num_unit(snap.tx_bps);
        let dl_s = format!("{} {}", dl_num, dl_unit);
        let ul_s = format!("{} {}", ul_num, ul_unit);
        let tot_dl = format_bytes_total(snap.session_rx_bytes);
        let tot_ul = format_bytes_total(snap.session_tx_bytes);
        let peak_dl = format!("{}/s", format_speed_compact(snap.peak_rx_bps));
        let peak_ul = format!("{}/s", format_speed_compact(snap.peak_tx_bps));

        let header_meta = if crate::i18n::is_english() {
            format!("{} · {} active", crate::i18n::tr(&snap.net_link_label), snap.net_active_ifaces)
        } else {
            format!("{} · {} 活跃接口", snap.net_link_label, snap.net_active_ifaces)
        };
        self.draw_card_header(dc, brush, pill, "网络", "监控", dl_rgb, &header_meta, is_dark, alpha);

        let card_y = pill.y + 42.0;
        let card_h = (pill.h - 42.0 - pad_bottom).max(80.0);

        match cfg.network_expanded_style {
            NetworkExpandedStyle::LiveGraph => {
                let gap = 8.0;
                let cw = (inner_w - gap) * 0.5;
                let items: [(&str, &str, &str, &str, &str, [f32; 3], &[f32; CPU_PULSE_POINTS]); 2] = [
                    ("↓ 下行", &dl_num, dl_unit, &peak_dl, &tot_dl, dl_rgb, &snap.rx_history),
                    ("↑ 上行", &ul_num, ul_unit, &peak_ul, &tot_ul, ul_rgb, &snap.tx_history),
                ];
                for (i, (title, num, unit, pk, tot, rgb, hist)) in items.iter().enumerate() {
                    let cr = Rect {
                        x: pill.x + pad_x + (i as f32) * (cw + gap),
                        y: card_y,
                        w: cw,
                        h: card_h,
                    };
                    self.draw_luminous_bento_card(dc, brush, cr, 14.0, *rgb, is_dark, alpha);
                    let acc = rgba(rgb[0], rgb[1], rgb[2], 0.96 * alpha);

                    self.draw_direct_text(
                        dc,
                        title,
                        &self.fmt_exp_sub,
                        Rect { x: cr.x + 10.0, y: cr.y + 6.5, w: 50.0, h: 13.0 },
                        brush,
                        acc,
                    );
                    let pk_lbl = if crate::i18n::is_english() { format!("Pk {pk}") } else { format!("峰 {}", pk) };
                    self.draw_direct_text(
                        dc,
                        &pk_lbl,
                        &self.fmt_exp_right_sub,
                        Rect { x: cr.x + 56.0, y: cr.y + 6.5, w: (cr.w - 66.0).max(28.0), h: 13.0 },
                        brush,
                        text_sec,
                    );

                    self.draw_direct_text(
                        dc,
                        num,
                        &self.fmt_exp_card_num,
                        Rect { x: cr.x + 10.0, y: cr.y + 19.5, w: cr.w - 50.0, h: 24.0 },
                        brush,
                        text_pri,
                    );
                    self.draw_direct_text(
                        dc,
                        unit,
                        &self.fmt_exp_right_sub,
                        Rect { x: cr.x + cr.w - 48.0, y: cr.y + 28.0, w: 38.0, h: 13.0 },
                        brush,
                        text_sec,
                    );

                    let spark = Rect {
                        x: cr.x + 10.0,
                        y: cr.y + 45.0,
                        w: cr.w - 20.0,
                        h: (cr.h - 64.0).max(16.0),
                    };
                    self.draw_luminous_sparkline(dc, brush, spark, hist, snap.net_history_len, *rgb, alpha);

                    let tot_lbl = if crate::i18n::is_english() { format!("Tot {tot}") } else { format!("累计 {}", tot) };
                    self.draw_direct_text(
                        dc,
                        &tot_lbl,
                        &self.fmt_exp_tiny_left,
                        Rect { x: cr.x + 10.0, y: cr.y + cr.h - 16.5, w: cr.w - 20.0, h: 12.0 },
                        brush,
                        text_sec,
                    );
                }
            }
            NetworkExpandedStyle::DualCards => {
                let top_h = 18.0;
                self.draw_direct_text(
                    dc,
                    &format!("↓ {}", dl_s),
                    &self.fmt_exp_hdr_bold,
                    Rect { x: pill.x + pad_x, y: card_y - 1.0, w: inner_w * 0.34, h: top_h },
                    brush,
                    dl_col,
                );
                self.draw_direct_text(
                    dc,
                    &format!("↑ {}", ul_s),
                    &self.fmt_exp_hdr_bold,
                    Rect { x: pill.x + pad_x + inner_w * 0.34, y: card_y - 1.0, w: inner_w * 0.33, h: top_h },
                    brush,
                    ul_col,
                );
                self.draw_direct_text(
                    dc,
                    &if crate::i18n::is_english() { format!("Tot ↓{tot_dl}") } else { format!("累计 ↓{}", tot_dl) },
                    &self.fmt_exp_right_sub,
                    Rect { x: pill.x + pad_x + inner_w * 0.67, y: card_y + 1.0, w: inner_w * 0.33, h: 15.0 },
                    brush,
                    text_sec,
                );

                let graph_card = Rect {
                    x: pill.x + pad_x,
                    y: card_y + 20.0,
                    w: inner_w,
                    h: (card_h - 20.0).max(56.0),
                };
                self.draw_luminous_bento_card(dc, brush, graph_card, 14.0, dl_rgb, is_dark, alpha);

                let grid_col = if is_dark {
                    rgba(1.0, 1.0, 1.0, 0.055 * alpha)
                } else {
                    rgba(0.0, 0.0, 0.0, 0.055 * alpha)
                };
                unsafe {
                    brush.SetColor(&grid_col);
                    for g in 1..=2 {
                        let gy = graph_card.y + graph_card.h * (g as f32 / 3.0);
                        dc.DrawLine(
                            D2D_POINT_2F { x: graph_card.x + 10.0, y: gy },
                            D2D_POINT_2F { x: graph_card.x + graph_card.w - 10.0, y: gy },
                            brush,
                            0.75,
                            None,
                        );
                    }
                }

                let gr = Rect {
                    x: graph_card.x + 10.0,
                    y: graph_card.y + 7.0,
                    w: graph_card.w - 20.0,
                    h: graph_card.h - 23.0,
                };
                self.draw_luminous_sparkline(dc, brush, gr, &snap.tx_history, snap.net_history_len, ul_rgb, alpha);
                self.draw_luminous_sparkline(dc, brush, gr, &snap.rx_history, snap.net_history_len, dl_rgb, alpha);

                let foot = if crate::i18n::is_english() {
            format!("Peak ↓ {peak_dl} · ↑ {peak_ul}  |  Tot ↑ {tot_ul}")
        } else {
            format!("峰值 ↓ {} · ↑ {}   |   累计 ↑ {}", peak_dl, peak_ul, tot_ul)
        };
                self.draw_direct_text(
                    dc,
                    &foot,
                    &self.fmt_exp_tiny_center,
                    Rect { x: graph_card.x + 8.0, y: graph_card.y + graph_card.h - 15.0, w: graph_card.w - 16.0, h: 12.0 },
                    brush,
                    text_sec,
                );
            }
            NetworkExpandedStyle::CompactStats => {
                let gap = 8.0;
                let row_h = (card_h - gap) * 0.5;
                let rows = [
                    ("↓ 下载", &dl_s, speed_log_norm(snap.rx_bps), if crate::i18n::is_english() { format!("Pk {peak_dl} · Tot {tot_dl}") } else { format!("峰 {} · 累计 {}", peak_dl, tot_dl) }, dl_rgb, dl_col),
                    ("↑ 上传", &ul_s, speed_log_norm(snap.tx_bps), if crate::i18n::is_english() { format!("Pk {peak_ul} · Tot {tot_ul}") } else { format!("峰 {} · 累计 {}", peak_ul, tot_ul) }, ul_rgb, ul_col),
                ];
                for (i, (lbl, rate, norm, sub, rgb, col)) in rows.iter().enumerate() {
                    let rr = Rect {
                        x: pill.x + pad_x,
                        y: card_y + (i as f32) * (row_h + gap),
                        w: inner_w,
                        h: row_h,
                    };
                    self.draw_luminous_bento_card(dc, brush, rr, 13.0, *rgb, is_dark, alpha);
                    self.draw_direct_text(
                        dc,
                        lbl,
                        &self.fmt_exp_sub,
                        Rect { x: rr.x + 11.0, y: rr.y + 6.5, w: 48.0, h: 13.0 },
                        brush,
                        *col,
                    );
                    self.draw_direct_text(
                        dc,
                        rate,
                        &self.fmt_exp_hdr_bold,
                        Rect { x: rr.x + 60.0, y: rr.y + 5.0, w: 92.0, h: 16.0 },
                        brush,
                        text_pri,
                    );
                    self.draw_direct_text(
                        dc,
                        sub,
                        &self.fmt_exp_right_sub,
                        Rect { x: rr.x + 148.0, y: rr.y + 6.5, w: (rr.w - 159.0).max(40.0), h: 13.0 },
                        brush,
                        text_sec,
                    );
                    self.draw_luminous_hbar(
                        dc,
                        brush,
                        Rect { x: rr.x + 11.0, y: rr.y + rr.h - 13.0, w: rr.w - 22.0, h: 6.0 },
                        *norm,
                        *rgb,
                        is_dark,
                        alpha,
                    );
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_card_header(
        &self,
        dc: &ID2D1DeviceContext5,
        brush: &ID2D1SolidColorBrush,
        pill: Rect,
        lead_plain: &str,
        lead_accent: &str,
        accent_rgb: [f32; 3],
        right_meta: &str,
        is_dark: bool,
        alpha: f32,
    ) {
        let text_pri = primary_text_color(is_dark, alpha);
        let text_sec = secondary_text_color(is_dark, alpha);
        let acc = rgba(accent_rgb[0], accent_rgb[1], accent_rgb[2], 0.96 * alpha);
        let pad_x = 14.0;
        let hdr_right = pill.x + pill.w - 44.0;
        let y = pill.y + 15.5;
        let gap = if crate::i18n::is_english() { 4.0 } else { 0.0 };
        let w1 = self.measure_text_width(lead_plain, &self.fmt_exp_hdr_bold, 110.0).ceil() + 2.0;
        let w2 = self.measure_text_width(lead_accent, &self.fmt_exp_hdr_bold, 110.0).ceil() + 2.0;
        self.draw_direct_text(
            dc,
            lead_plain,
            &self.fmt_exp_hdr_bold,
            Rect { x: pill.x + pad_x, y, w: w1, h: 17.0 },
            brush,
            text_pri,
        );
        self.draw_direct_text(
            dc,
            lead_accent,
            &self.fmt_exp_hdr_bold,
            Rect { x: pill.x + pad_x + w1 + gap, y, w: w2, h: 17.0 },
            brush,
            acc,
        );
        let meta_x = pill.x + pad_x + w1 + gap + w2 + 4.0;
        let meta_w = (hdr_right - meta_x).max(40.0);
        self.draw_direct_text(
            dc,
            right_meta,
            &self.fmt_exp_right_sub,
            Rect { x: meta_x, y: pill.y + 16.5, w: meta_w, h: 15.0 },
            brush,
            text_sec,
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_luminous_bento_card(
        &self,
        dc: &ID2D1DeviceContext5,
        brush: &ID2D1SolidColorBrush,
        rect: Rect,
        radius: f32,
        accent_rgb: [f32; 3],
        is_dark: bool,
        alpha: f32,
    ) {
        let rr = D2D1_ROUNDED_RECT {
            rect: rect.d2d(),
            radiusX: radius,
            radiusY: radius,
        };
        let top_col = if is_dark {
            rgba(
                accent_rgb[0] * 0.45 + 0.08,
                accent_rgb[1] * 0.45 + 0.08,
                accent_rgb[2] * 0.45 + 0.10,
                0.15 * alpha,
            )
        } else {
            rgba(accent_rgb[0], accent_rgb[1], accent_rgb[2], 0.085 * alpha)
        };
        let bot_col = if is_dark {
            rgba(0.06, 0.07, 0.10, 0.24 * alpha)
        } else {
            rgba(0.06, 0.08, 0.12, 0.035 * alpha)
        };
        let rim_col = if is_dark {
            rgba(
                accent_rgb[0] * 0.65 + 0.35,
                accent_rgb[1] * 0.65 + 0.35,
                accent_rgb[2] * 0.65 + 0.35,
                0.24 * alpha,
            )
        } else {
            rgba(accent_rgb[0], accent_rgb[1], accent_rgb[2], 0.22 * alpha)
        };
        let stops = [
            D2D1_GRADIENT_STOP { position: 0.0, color: top_col },
            D2D1_GRADIENT_STOP { position: 1.0, color: bot_col },
        ];
        unsafe {
            if let Ok(sc) = ID2D1RenderTarget::CreateGradientStopCollection(dc, &stops, D2D1_GAMMA_2_2, D2D1_EXTEND_MODE_CLAMP) {
                let props = D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES {
                    startPoint: D2D_POINT_2F { x: rect.x, y: rect.y },
                    endPoint: D2D_POINT_2F { x: rect.x, y: rect.y + rect.h },
                };
                if let Ok(lg) = dc.CreateLinearGradientBrush(&props, None, &sc) {
                    dc.FillRoundedRectangle(&rr, &lg);
                }
            } else {
                brush.SetColor(&top_col);
                dc.FillRoundedRectangle(&rr, brush);
            }
            brush.SetColor(&rim_col);
            dc.DrawRoundedRectangle(&rr, brush, 0.9, None);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_luminous_vbar(
        &self,
        dc: &ID2D1DeviceContext5,
        brush: &ID2D1SolidColorBrush,
        rect: Rect,
        frac: f32,
        accent_rgb: [f32; 3],
        is_dark: bool,
        alpha: f32,
    ) {
        let r = (rect.w * 0.38).min(5.0);
        let track_fill = if is_dark {
            rgba(1.0, 1.0, 1.0, 0.055 * alpha)
        } else {
            rgba(0.0, 0.0, 0.0, 0.065 * alpha)
        };
        let track_rim = rgba(accent_rgb[0], accent_rgb[1], accent_rgb[2], 0.24 * alpha);
        let rr = D2D1_ROUNDED_RECT { rect: rect.d2d(), radiusX: r, radiusY: r };
        unsafe {
            brush.SetColor(&track_fill);
            dc.FillRoundedRectangle(&rr, brush);
            brush.SetColor(&track_rim);
            dc.DrawRoundedRectangle(&rr, brush, 0.75, None);

            let clamped = frac.clamp(0.0, 1.0);
            let fill_h = (rect.h * clamped).max(if clamped > 0.01 { 5.0 } else { 2.5 }).min(rect.h);
            let fill_top = rect.y + rect.h - fill_h;
            let fill_rr = D2D1_ROUNDED_RECT {
                rect: D2D_RECT_F {
                    left: rect.x + 0.6,
                    top: fill_top,
                    right: rect.x + rect.w - 0.6,
                    bottom: rect.y + rect.h - 0.6,
                },
                radiusX: (r - 0.5).max(1.5),
                radiusY: (r - 0.5).max(1.5),
            };
            let stops = [
                D2D1_GRADIENT_STOP {
                    position: 0.0,
                    color: rgba(accent_rgb[0], accent_rgb[1], accent_rgb[2], 0.62 * alpha),
                },
                D2D1_GRADIENT_STOP {
                    position: 1.0,
                    color: rgba(accent_rgb[0], accent_rgb[1], accent_rgb[2], 0.16 * alpha),
                },
            ];
            if let Ok(sc) = ID2D1RenderTarget::CreateGradientStopCollection(dc, &stops, D2D1_GAMMA_2_2, D2D1_EXTEND_MODE_CLAMP) {
                let props = D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES {
                    startPoint: D2D_POINT_2F { x: rect.x, y: fill_top },
                    endPoint: D2D_POINT_2F { x: rect.x, y: rect.y + rect.h },
                };
                if let Ok(lg) = dc.CreateLinearGradientBrush(&props, None, &sc) {
                    dc.FillRoundedRectangle(&fill_rr, &lg);
                }
            }
            let halo = rgba(accent_rgb[0], accent_rgb[1], accent_rgb[2], 0.24 * alpha);
            brush.SetColor(&halo);
            dc.FillEllipse(
                &D2D1_ELLIPSE {
                    point: D2D_POINT_2F { x: rect.x + rect.w * 0.5, y: fill_top + 1.0 },
                    radiusX: rect.w * 0.65,
                    radiusY: 4.5,
                },
                brush,
            );
            let cap = rgba(
                (accent_rgb[0] + 0.45).min(1.0),
                (accent_rgb[1] + 0.45).min(1.0),
                (accent_rgb[2] + 0.45).min(1.0),
                0.96 * alpha,
            );
            brush.SetColor(&cap);
            dc.DrawLine(
                D2D_POINT_2F { x: rect.x + 1.5, y: fill_top + 0.8 },
                D2D_POINT_2F { x: rect.x + rect.w - 1.5, y: fill_top + 0.8 },
                brush,
                1.6,
                self.round_stroke.as_ref(),
            );
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_luminous_hbar(
        &self,
        dc: &ID2D1DeviceContext5,
        brush: &ID2D1SolidColorBrush,
        rect: Rect,
        frac: f32,
        accent_rgb: [f32; 3],
        is_dark: bool,
        alpha: f32,
    ) {
        let r = rect.h * 0.5;
        let track_fill = if is_dark {
            rgba(1.0, 1.0, 1.0, 0.08 * alpha)
        } else {
            rgba(0.0, 0.0, 0.0, 0.08 * alpha)
        };
        unsafe {
            brush.SetColor(&track_fill);
            dc.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: rect.d2d(), radiusX: r, radiusY: r }, brush);
            let clamped = frac.clamp(0.0, 1.0);
            if clamped <= 0.005 {
                return;
            }
            let fw = (rect.w * clamped).max(rect.h).min(rect.w);
            let fr = D2D1_ROUNDED_RECT {
                rect: D2D_RECT_F { left: rect.x, top: rect.y, right: rect.x + fw, bottom: rect.y + rect.h },
                radiusX: r,
                radiusY: r,
            };
            let stops = [
                D2D1_GRADIENT_STOP {
                    position: 0.0,
                    color: rgba(accent_rgb[0], accent_rgb[1], accent_rgb[2], 0.35 * alpha),
                },
                D2D1_GRADIENT_STOP {
                    position: 1.0,
                    color: rgba(
                        (accent_rgb[0] + 0.25).min(1.0),
                        (accent_rgb[1] + 0.25).min(1.0),
                        (accent_rgb[2] + 0.25).min(1.0),
                        0.95 * alpha,
                    ),
                },
            ];
            if let Ok(sc) = ID2D1RenderTarget::CreateGradientStopCollection(dc, &stops, D2D1_GAMMA_2_2, D2D1_EXTEND_MODE_CLAMP) {
                let props = D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES {
                    startPoint: D2D_POINT_2F { x: rect.x, y: rect.y },
                    endPoint: D2D_POINT_2F { x: rect.x + fw, y: rect.y },
                };
                if let Ok(lg) = dc.CreateLinearGradientBrush(&props, None, &sc) {
                    dc.FillRoundedRectangle(&fr, &lg);
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_expanded_ring(
        &self,
        dc: &ID2D1DeviceContext5,
        brush: &ID2D1SolidColorBrush,
        cx: f32,
        cy: f32,
        r: f32,
        stroke_w: f32,
        frac: f32,
        track_col: D2D1_COLOR_F,
        accent_col: D2D1_COLOR_F,
    ) {
        unsafe {
            brush.SetColor(&track_col);
            dc.DrawEllipse(
                &D2D1_ELLIPSE { point: D2D_POINT_2F { x: cx, y: cy }, radiusX: r, radiusY: r },
                brush,
                stroke_w,
                None,
            );
            let clamped = frac.clamp(0.0, 1.0);
            if clamped <= 0.005 {
                return;
            }
            let glow_col = rgba(accent_col.r, accent_col.g, accent_col.b, accent_col.a * 0.22);
            if clamped >= 0.995 {
                brush.SetColor(&glow_col);
                dc.DrawEllipse(
                    &D2D1_ELLIPSE { point: D2D_POINT_2F { x: cx, y: cy }, radiusX: r, radiusY: r },
                    brush,
                    stroke_w + 3.2,
                    None,
                );
                brush.SetColor(&accent_col);
                dc.DrawEllipse(
                    &D2D1_ELLIPSE { point: D2D_POINT_2F { x: cx, y: cy }, radiusX: r, radiusY: r },
                    brush,
                    stroke_w,
                    None,
                );
                return;
            }
            let Some(factory) = &self.d2d_factory else { return };
            if let Some(geo) = build_arc_geometry(factory, r, clamped) {
                let mut prev = windows::Foundation::Numerics::Matrix3x2::default();
                dc.GetTransform(&mut prev);
                let tr = windows::Foundation::Numerics::Matrix3x2 {
                    M11: 1.0, M12: 0.0, M21: 0.0, M22: 1.0, M31: cx, M32: cy,
                };
                dc.SetTransform(&(tr * prev));
                brush.SetColor(&glow_col);
                dc.DrawGeometry(&geo, brush, stroke_w + 3.2, self.round_stroke.as_ref());
                brush.SetColor(&accent_col);
                dc.DrawGeometry(&geo, brush, stroke_w, self.round_stroke.as_ref());
                dc.SetTransform(&prev);
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_luminous_sparkline(
        &self,
        dc: &ID2D1DeviceContext5,
        brush: &ID2D1SolidColorBrush,
        rect: Rect,
        values: &[f32; CPU_PULSE_POINTS],
        len: usize,
        accent_rgb: [f32; 3],
        alpha: f32,
    ) {
        let len = len.min(CPU_PULSE_POINTS);
        let stroke = self.round_stroke.as_ref();
        let bot = rect.y + rect.h;
        let line_col = rgba(accent_rgb[0], accent_rgb[1], accent_rgb[2], 0.94 * alpha);
        unsafe {
            if len >= 2 {
                let step = rect.w / ((CPU_PULSE_POINTS - 1) as f32);
                let start_idx = CPU_PULSE_POINTS - len;
                let mut pts = [D2D_POINT_2F::default(); CPU_PULSE_POINTS];
                for k in 0..len {
                    pts[k] = D2D_POINT_2F {
                        x: rect.x + (start_idx + k) as f32 * step,
                        y: bot - values[k].clamp(0.0, 1.0) * rect.h,
                    };
                }

                if let Some(factory) = &self.d2d_factory {
                    if let Ok(geo) = factory.CreatePathGeometry() {
                        if let Ok(sink) = geo.Open() {
                            sink.BeginFigure(D2D_POINT_2F { x: pts[0].x, y: bot }, D2D1_FIGURE_BEGIN_FILLED);
                            for pt in pts.iter().take(len) {
                                sink.AddLine(*pt);
                            }
                            sink.AddLine(D2D_POINT_2F { x: pts[len - 1].x, y: bot });
                            sink.EndFigure(D2D1_FIGURE_END_CLOSED);
                            if sink.Close().is_ok() {
                                let stops = [
                                    D2D1_GRADIENT_STOP {
                                        position: 0.0,
                                        color: rgba(accent_rgb[0], accent_rgb[1], accent_rgb[2], 0.24 * alpha),
                                    },
                                    D2D1_GRADIENT_STOP {
                                        position: 1.0,
                                        color: rgba(accent_rgb[0], accent_rgb[1], accent_rgb[2], 0.01 * alpha),
                                    },
                                ];
                                if let Ok(sc) = ID2D1RenderTarget::CreateGradientStopCollection(dc, &stops, D2D1_GAMMA_2_2, D2D1_EXTEND_MODE_CLAMP) {
                                    let props = D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES {
                                        startPoint: D2D_POINT_2F { x: rect.x, y: rect.y },
                                        endPoint: D2D_POINT_2F { x: rect.x, y: bot },
                                    };
                                    if let Ok(lg) = dc.CreateLinearGradientBrush(&props, None, &sc) {
                                        dc.FillGeometry(&geo, &lg, None);
                                    }
                                }
                            }
                        }
                    }
                }

                brush.SetColor(&line_col);
                for k in 1..len {
                    dc.DrawLine(pts[k - 1], pts[k], brush, 1.55, stroke);
                }
                let last = pts[len - 1];
                let halo = rgba(accent_rgb[0], accent_rgb[1], accent_rgb[2], 0.28 * alpha);
                brush.SetColor(&halo);
                dc.FillEllipse(&D2D1_ELLIPSE { point: last, radiusX: 3.8, radiusY: 3.8 }, brush);
                brush.SetColor(&line_col);
                dc.FillEllipse(&D2D1_ELLIPSE { point: last, radiusX: 1.9, radiusY: 1.9 }, brush);
            } else {
                let y = bot - 1.5;
                brush.SetColor(&rgba(accent_rgb[0], accent_rgb[1], accent_rgb[2], 0.45 * alpha));
                dc.DrawLine(
                    D2D_POINT_2F { x: rect.x, y },
                    D2D_POINT_2F { x: rect.x + rect.w, y },
                    brush,
                    1.2,
                    None,
                );
            }
        }
    }

    fn measure_text_width(&self, text: &str, fmt: &IDWriteTextFormat, max_w: f32) -> f32 {
        let text = crate::i18n::tr(text);
        if text.is_empty() {
            return 0.0;
        }
        crate::gfx::with_utf16(&text, |wide| unsafe {
            let Ok(layout) = self
                .dwrite_factory
                .CreateTextLayout(wide, fmt, max_w.max(8.0), 24.0)
            else {
                return estimate_calendar_text_width(&text).min(max_w);
            };
            let mut metrics =
                windows::Win32::Graphics::DirectWrite::DWRITE_TEXT_METRICS::default();
            if layout.GetMetrics(&mut metrics).is_ok() {
                metrics.widthIncludingTrailingWhitespace.min(max_w)
            } else {
                estimate_calendar_text_width(&text).min(max_w)
            }
        })
    }

    fn resolve_marquee_elapsed<'a>(
        &self,
        motion_enabled: bool,
        anim_time: f32,
        style_tag: u8,
        scroll_offset: usize,
        names: impl Iterator<Item = &'a str>,
    ) -> Option<f32> {
        if !motion_enabled {
            self.battery_card.borrow_mut().marquee_origin = None;
            return None;
        }
        let key_hash = hash_marquee_visible_state(style_tag, scroll_offset, names);
        let mut st = self.battery_card.borrow_mut();
        let origin = match st.marquee_origin {
            Some((t0, h0)) if h0 == key_hash && anim_time >= t0 => t0,
            _ => {
                st.marquee_origin = Some((anim_time, key_hash));
                anim_time
            }
        };
        Some((anim_time - origin).max(0.0))
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_marquee_text(
        &self,
        dc: &ID2D1DeviceContext5,
        text: &str,
        static_fmt: &IDWriteTextFormat,
        scroll_fmt: &IDWriteTextFormat,
        fmt_tag: u8,
        rect: Rect,
        brush: &ID2D1SolidColorBrush,
        color: D2D1_COLOR_F,
        elapsed_secs: Option<f32>,
    ) -> bool {
        let Some(((offset, cycle), layout)) = elapsed_secs.and_then(|elapsed| {
            let (full_w, cached_layout) = self.get_or_create_marquee_layout(text, scroll_fmt, fmt_tag);
            let motion = compute_marquee_offset(elapsed, full_w, rect.w)?;
            Some((motion, cached_layout?))
        }) else {
            self.draw_direct_text(dc, text, static_fmt, rect, brush, color);
            return false;
        };
        // 左右精准裁切，上下外扩 2dip 避免裁切 g/p/q/y 下缘。
        let clip_rect = D2D_RECT_F {
            left: rect.x,
            top: rect.y - 2.0,
            right: rect.x + rect.w,
            bottom: rect.y + rect.h + 2.0,
        };
        let x1 = rect.x - offset;
        let x2 = x1 + cycle;
        let draw_y = rect.y + (rect.h - MARQUEE_LAYOUT_MAX_H) * 0.5;
        unsafe {
            brush.SetColor(&color);
            dc.PushAxisAlignedClip(&clip_rect, D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
            for x in [Some(x1), (x2 < rect.x + rect.w).then_some(x2)]
                .into_iter()
                .flatten()
            {
                windows::Win32::Graphics::Direct2D::ID2D1RenderTarget::DrawTextLayout(
                    dc,
                    D2D_POINT_2F { x, y: draw_y },
                    &layout,
                    brush,
                    windows::Win32::Graphics::Direct2D::D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT,
                );
            }
            dc.PopAxisAlignedClip();
        }
        true
    }

    fn get_or_create_marquee_layout(
        &self,
        text: &str,
        fmt: &IDWriteTextFormat,
        fmt_tag: u8,
    ) -> (f32, Option<IDWriteTextLayout>) {
        let lang = crate::i18n::lang_code();
        let mut st = self.battery_card.borrow_mut();
        st.tick = st.tick.wrapping_add(1);
        let now_tick = st.tick;
        for slot in st.slots.iter_mut().flatten() {
            if slot.fmt_tag == fmt_tag && slot.lang_code == lang && slot.name == text {
                slot.last_used = now_tick;
                return (slot.full_w, slot.layout.clone());
            }
        }
        let translated = crate::i18n::tr(text);
        if translated.is_empty() {
            return (0.0, None);
        }
        let (full_w, layout) = crate::gfx::with_utf16(&translated, |wide| unsafe {
            let Ok(lo) = self
                .dwrite_factory
                .CreateTextLayout(wide, fmt, 2048.0, MARQUEE_LAYOUT_MAX_H)
            else {
                return (estimate_calendar_text_width(&translated), None);
            };
            let mut metrics =
                windows::Win32::Graphics::DirectWrite::DWRITE_TEXT_METRICS::default();
            let w = if lo.GetMetrics(&mut metrics).is_ok() {
                metrics.widthIncludingTrailingWhitespace.max(metrics.width)
            } else {
                estimate_calendar_text_width(&translated)
            };
            (w, Some(lo))
        });
        let replace_idx = st
            .slots
            .iter()
            .enumerate()
            .min_by_key(|(_, s)| s.as_ref().map_or((0u8, 0), |e| (1u8, e.last_used)))
            .map(|(i, _)| i)
            .unwrap_or(0);
        st.slots[replace_idx] = Some(MarqueeLayoutEntry {
            name: text.to_string(),
            fmt_tag,
            lang_code: lang,
            full_w,
            layout: layout.clone(),
            last_used: now_tick,
        });
        (full_w, layout)
    }

    fn draw_direct_text(
        &self,
        dc: &ID2D1DeviceContext5,
        text: &str,
        fmt: &IDWriteTextFormat,
        rect: Rect,
        brush: &ID2D1SolidColorBrush,
        color: D2D1_COLOR_F,
    ) {
        let text = crate::i18n::tr(text);
        crate::gfx::with_utf16(&text, |wide| {
        unsafe {
            brush.SetColor(&color);
            windows::Win32::Graphics::Direct2D::ID2D1RenderTarget::DrawText(
                dc,
                wide,
                fmt,
                &rect.d2d(),
                brush,
                D2D1_DRAW_TEXT_OPTIONS_CLIP,
                windows::Win32::Graphics::DirectWrite::DWRITE_MEASURING_MODE_NATURAL,
            );
        }
            });
    }

    pub fn draw_cached_strip(
        &self,
        dc: &ID2D1DeviceContext5,
        anim: WidgetAnimFrame,
        pill: Rect,
        standalone_centered: bool,
        alpha: f32,
    ) {
        if alpha <= 0.01 || pill.w < 24.0 || pill.h < 18.0 {
            return;
        }
        let Some(ref bmp) = self.cache_bmp else {
            return;
        };
        let (dip_w, dip_h) = self.cache_dip_size;
        if dip_w <= 1.0 || dip_h <= 1.0 {
            return;
        }
        let origin_x = if standalone_centered {
            pill.x + ((pill.w - anim.content_width) * 0.5).max(WIDGET_STRIP_RIGHT_PAD) - 2.0
        } else {
            pill.x + pill.w - WIDGET_STRIP_RIGHT_PAD - anim.content_width - 2.0
        };
        let top_y = pill.y + (pill.h - dip_h) * 0.5;
        let dst = D2D_RECT_F {
            left: origin_x,
            top: top_y,
            right: origin_x + dip_w,
            bottom: top_y + dip_h,
        };
        let src = D2D_RECT_F {
            left: 0.0,
            top: 0.0,
            right: dip_w,
            bottom: dip_h,
        };
        unsafe {
            windows::Win32::Graphics::Direct2D::ID2D1RenderTarget::DrawBitmap(
                dc,
                bmp,
                Some(&dst),
                alpha.clamp(0.0, 1.0),
                D2D1_BITMAP_INTERPOLATION_MODE_LINEAR,
                Some(&src),
            );
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_resource_widget(
        &mut self,
        gpu: &GpuContext,
        dc: &ID2D1DeviceContext5,
        brush: &ID2D1SolidColorBrush,
        cfg: &AppConfig,
        snap: &WidgetSnapshot,
        slot: Rect,
        is_dark: bool,
        alpha: f32,
    ) {
        let text_col = primary_text_color(is_dark, alpha);
        let track_col = track_bg_color(is_dark, alpha);
        let cpu_col = cpu_accent_color(snap.cpu_percent, is_dark, alpha);

        match cfg.resource_style {
            ResourceWidgetStyle::CoreMatrix => {
                let left_w = 32.0;
                let pad_y = (slot.h * 0.08).clamp(1.5, 2.6);
                let top_h = (slot.h - pad_y * 2.0) * 0.42;
                let bot_h = (slot.h - pad_y * 2.0) * 0.58;
                let pct_i = snap.cpu_percent.round().clamp(0.0, 100.0) as u64;
                self.txt_res_lbl[0].draw(
                    gpu,
                    dc,
                    brush,
                    &self.fmt_micro_label,
                    1,
                    1,
                    || "CPU".to_string(),
                    Rect {
                        x: slot.x,
                        y: slot.y + pad_y,
                        w: left_w,
                        h: top_h,
                    },
                    cpu_col,
                );
                self.txt_res_val[0].draw(
                    gpu,
                    dc,
                    brush,
                    &self.fmt_dual_center,
                    2,
                    pct_i,
                    || format!("{}%", pct_i),
                    Rect {
                        x: slot.x,
                        y: slot.y + pad_y + top_h - 1.0,
                        w: left_w,
                        h: bot_h + 1.0,
                    },
                    text_col,
                );

                let bars_x = slot.x + left_w + 5.0;
                let bars_w = (slot.w - left_w - 6.0).max(24.0);
                let bar_count = snap.core_bar_count.clamp(4, CORE_MATRIX_MAX_BARS);
                let bar_gap = 2.6;
                let bar_w = ((bars_w - bar_gap * ((bar_count - 1) as f32)) / (bar_count as f32))
                    .clamp(2.2, 4.0);
                let bar_h = (slot.h * 0.56).clamp(13.0, 16.5);
                let bar_top = slot.y + (slot.h - bar_h) * 0.5;
                let bar_bot = bar_top + bar_h;
                let r = bar_w * 0.5;

                unsafe {
                    for b in 0..bar_count {
                        let bx = bars_x + (b as f32) * (bar_w + bar_gap);
                        brush.SetColor(&track_col);
                        dc.FillRoundedRectangle(
                            &D2D1_ROUNDED_RECT {
                                rect: D2D_RECT_F {
                                    left: bx,
                                    top: bar_top,
                                    right: bx + bar_w,
                                    bottom: bar_bot,
                                },
                                radiusX: r,
                                radiusY: r,
                            },
                            brush,
                        );
                        let load = snap.core_loads[b].clamp(0.0, 1.0);
                        let lit_h = (bar_h * load).max(bar_w);
                        let col = cpu_accent_color(load * 100.0, is_dark, alpha);
                        brush.SetColor(&col);
                        dc.FillRoundedRectangle(
                            &D2D1_ROUNDED_RECT {
                                rect: D2D_RECT_F {
                                    left: bx,
                                    top: (bar_bot - lit_h).max(bar_top),
                                    right: bx + bar_w,
                                    bottom: bar_bot,
                                },
                                radiusX: r,
                                radiusY: r,
                            },
                            brush,
                        );
                    }
                }
                return;
            }
            ResourceWidgetStyle::CpuPulse => {
                let left_w = 32.0;
                let pad_y = (slot.h * 0.08).clamp(1.5, 2.6);
                let top_h = (slot.h - pad_y * 2.0) * 0.42;
                let bot_h = (slot.h - pad_y * 2.0) * 0.58;
                let pct_i = snap.cpu_percent.round().clamp(0.0, 100.0) as u64;
                self.txt_res_lbl[0].draw(
                    gpu,
                    dc,
                    brush,
                    &self.fmt_micro_label,
                    1,
                    1,
                    || "CPU".to_string(),
                    Rect {
                        x: slot.x,
                        y: slot.y + pad_y,
                        w: left_w,
                        h: top_h,
                    },
                    cpu_col,
                );
                self.txt_res_val[0].draw(
                    gpu,
                    dc,
                    brush,
                    &self.fmt_dual_center,
                    2,
                    pct_i,
                    || format!("{}%", pct_i),
                    Rect {
                        x: slot.x,
                        y: slot.y + pad_y + top_h - 1.0,
                        w: left_w,
                        h: bot_h + 1.0,
                    },
                    text_col,
                );

                let graph_x = slot.x + left_w + 5.0;
                let graph_w = (slot.w - left_w - 8.0).max(24.0);
                let graph_h = (slot.h * 0.50).clamp(11.0, 14.5);
                let graph_top = slot.y + (slot.h - graph_h) * 0.5;
                let graph_bot = graph_top + graph_h;

                unsafe {
                    brush.SetColor(&track_col);
                    dc.DrawLine(
                        D2D_POINT_2F {
                            x: graph_x,
                            y: graph_bot,
                        },
                        D2D_POINT_2F {
                            x: graph_x + graph_w,
                            y: graph_bot,
                        },
                        brush,
                        1.0,
                        None,
                    );
                }

                let len = snap.cpu_history_len.min(CPU_PULSE_POINTS);
                let stroke = self.round_stroke.as_ref();
                unsafe {
                    brush.SetColor(&cpu_col);
                    if len >= 2 {
                        let step_x = graph_w / ((CPU_PULSE_POINTS - 1) as f32);
                        let start_idx = CPU_PULSE_POINTS - len;
                        let mut prev = D2D_POINT_2F {
                            x: graph_x + (start_idx as f32) * step_x,
                            y: graph_bot - snap.cpu_history[0].clamp(0.0, 1.0) * graph_h,
                        };
                        for k in 1..len {
                            let pt = D2D_POINT_2F {
                                x: graph_x + ((start_idx + k) as f32) * step_x,
                                y: graph_bot - snap.cpu_history[k].clamp(0.0, 1.0) * graph_h,
                            };
                            dc.DrawLine(prev, pt, brush, 1.5, stroke);
                            prev = pt;
                        }
                        dc.FillEllipse(
                            &D2D1_ELLIPSE {
                                point: prev,
                                radiusX: 2.0,
                                radiusY: 2.0,
                            },
                            brush,
                        );
                    } else {
                        let y = graph_bot - (snap.cpu_percent / 100.0).clamp(0.0, 1.0) * graph_h;
                        dc.DrawLine(
                            D2D_POINT_2F { x: graph_x, y },
                            D2D_POINT_2F {
                                x: graph_x + graph_w,
                                y,
                            },
                            brush,
                            1.5,
                            None,
                        );
                        dc.FillEllipse(
                            &D2D1_ELLIPSE {
                                point: D2D_POINT_2F {
                                    x: graph_x + graph_w,
                                    y,
                                },
                                radiusX: 2.0,
                                radiusY: 2.0,
                            },
                            brush,
                        );
                    }
                }
                return;
            }
            _ => {}
        }

        let items: [(usize, bool, &str, &str, f32, D2D1_COLOR_F); 3] = [
            (
                0,
                cfg.resource_show_cpu,
                "CPU",
                "C",
                snap.cpu_percent.clamp(0.0, 100.0),
                cpu_accent_color(snap.cpu_percent, is_dark, alpha),
            ),
            (
                1,
                cfg.resource_show_gpu,
                "GPU",
                "G",
                snap.gpu_percent.clamp(0.0, 100.0),
                gpu_accent_color(snap.gpu_percent, is_dark, alpha),
            ),
            (
                2,
                cfg.resource_show_ram,
                "RAM",
                "R",
                snap.ram_percent.clamp(0.0, 100.0),
                ram_accent_color(snap.ram_percent, is_dark, alpha),
            ),
        ];
        let active_count = items.iter().filter(|it| it.1).count();
        if active_count == 0 {
            return;
        }
        let gap = if active_count > 1 { 3.5 } else { 0.0 };
        let total_gap = gap * ((active_count - 1) as f32);
        let item_w = ((slot.w - total_gap) / (active_count as f32)).max(24.0);
        let cy = slot.y + slot.h * 0.5;

        let mut x = slot.x;
        for (idx, enabled, label, initial, pct, accent) in items {
            if !enabled {
                continue;
            }
            let pct_i = pct.round().clamp(0.0, 100.0) as u8;
            let frac = (pct / 100.0).clamp(0.0, 1.0);
            match cfg.resource_style {
                ResourceWidgetStyle::Rings => {
                    let stroke_w = 1.75;
                    let r = (slot.h * 0.275).clamp(7.0, 7.8);
                    let ring_cx = x + r + stroke_w * 0.5;
                    self.draw_cached_ring(
                        idx, dc, brush, ring_cx, cy, r, stroke_w, pct_i, track_col, accent,
                    );
                    self.txt_res_lbl[idx].draw(
                        gpu,
                        dc,
                        brush,
                        &self.fmt_ring_initial,
                        3,
                        (idx as u64) + 10,
                        || initial.to_string(),
                        Rect {
                            x: ring_cx - r,
                            y: cy - r - 1.0,
                            w: r * 2.0,
                            h: r * 2.0,
                        },
                        accent,
                    );
                    let text_x = ring_cx + r + stroke_w * 0.5 + 3.0;
                    self.txt_res_val[idx].draw(
                        gpu,
                        dc,
                        brush,
                        &self.fmt_single_lead,
                        4,
                        pct_i as u64,
                        || format!("{}%", pct_i),
                        Rect {
                            x: text_x,
                            y: single_line_y(cy),
                            w: (x + item_w - text_x).max(24.0),
                            h: SINGLE_LINE_H,
                        },
                        text_col,
                    );
                }
                ResourceWidgetStyle::Stacked => {
                    let pad_y = (slot.h * 0.075).clamp(1.5, 2.6);
                    let top_h = (slot.h - pad_y * 2.0) * 0.42;
                    let bot_h = (slot.h - pad_y * 2.0) * 0.58;
                    self.txt_res_lbl[idx].draw(
                        gpu,
                        dc,
                        brush,
                        &self.fmt_micro_label,
                        1,
                        (idx as u64) + 1,
                        || label.to_string(),
                        Rect {
                            x,
                            y: slot.y + pad_y,
                            w: item_w,
                            h: top_h,
                        },
                        accent,
                    );
                    self.txt_res_val[idx].draw(
                        gpu,
                        dc,
                        brush,
                        &self.fmt_dual_center,
                        2,
                        pct_i as u64,
                        || format!("{}%", pct_i),
                        Rect {
                            x,
                            y: slot.y + pad_y + top_h - 1.0,
                            w: item_w,
                            h: bot_h + 1.0,
                        },
                        text_col,
                    );
                }
                ResourceWidgetStyle::Bars => {
                    let pct_w = 30.0;
                    let bar_w = (item_w - pct_w - 3.5).max(15.0);
                    let bar_h = 3.8;
                    let bar_x = x;
                    let pad_y = (slot.h * 0.14).clamp(3.0, 4.5);
                    self.txt_res_lbl[idx].draw(
                        gpu,
                        dc,
                        brush,
                        &self.fmt_micro_label,
                        1,
                        (idx as u64) + 1,
                        || label.to_string(),
                        Rect {
                            x: bar_x - 1.0,
                            y: slot.y + pad_y - 1.0,
                            w: bar_w + 2.0,
                            h: 9.0,
                        },
                        accent,
                    );
                    let bar_y = slot.y + slot.h - pad_y - bar_h - 1.0;
                    unsafe {
                        brush.SetColor(&track_col);
                        dc.FillRoundedRectangle(
                            &D2D1_ROUNDED_RECT {
                                rect: D2D_RECT_F {
                                    left: bar_x,
                                    top: bar_y,
                                    right: bar_x + bar_w,
                                    bottom: bar_y + bar_h,
                                },
                                radiusX: bar_h * 0.5,
                                radiusY: bar_h * 0.5,
                            },
                            brush,
                        );
                        let fill_w = (bar_w * frac).max(if frac > 0.005 { bar_h } else { 0.0 });
                        if fill_w > 0.0 {
                            brush.SetColor(&accent);
                            dc.FillRoundedRectangle(
                                &D2D1_ROUNDED_RECT {
                                    rect: D2D_RECT_F {
                                        left: bar_x,
                                        top: bar_y,
                                        right: bar_x + fill_w.min(bar_w),
                                        bottom: bar_y + bar_h,
                                    },
                                    radiusX: bar_h * 0.5,
                                    radiusY: bar_h * 0.5,
                                },
                                brush,
                            );
                        }
                    }
                    self.txt_res_val[idx].draw(
                        gpu,
                        dc,
                        brush,
                        &self.fmt_single_trail,
                        5,
                        pct_i as u64,
                        || format!("{}%", pct_i),
                        Rect {
                            x: bar_x + bar_w + 2.5,
                            y: single_line_y(cy),
                            w: pct_w,
                            h: SINGLE_LINE_H,
                        },
                        text_col,
                    );
                }
                ResourceWidgetStyle::Compact => {
                    let badge_w = 10.5;
                    self.txt_res_lbl[idx].draw(
                        gpu,
                        dc,
                        brush,
                        &self.fmt_dual_center,
                        6,
                        (idx as u64) + 20,
                        || initial.to_string(),
                        Rect {
                            x,
                            y: single_line_y(cy),
                            w: badge_w,
                            h: SINGLE_LINE_H,
                        },
                        accent,
                    );
                    self.txt_res_val[idx].draw(
                        gpu,
                        dc,
                        brush,
                        &self.fmt_single_lead,
                        4,
                        pct_i as u64,
                        || format!("{}%", pct_i),
                        Rect {
                            x: x + badge_w + 2.2,
                            y: single_line_y(cy),
                            w: (item_w - badge_w - 2.2).max(24.0),
                            h: SINGLE_LINE_H,
                        },
                        text_col,
                    );
                }
                ResourceWidgetStyle::CoreMatrix | ResourceWidgetStyle::CpuPulse => {}
            }
            x += item_w + gap;
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_network_widget(
        &mut self,
        gpu: &GpuContext,
        dc: &ID2D1DeviceContext5,
        brush: &ID2D1SolidColorBrush,
        cfg: &AppConfig,
        snap: &WidgetSnapshot,
        slot: Rect,
        is_dark: bool,
        alpha: f32,
    ) {
        let has_dl = cfg.network_show_download;
        let has_ul = cfg.network_show_upload;
        if !has_dl && !has_ul {
            return;
        }
        let cy = slot.y + slot.h * 0.5;
        let x = slot.x;
        let rem_w = slot.w.max(24.0);

        let dl_col = if is_dark {
            rgba(0.13, 0.83, 0.93, 0.96 * alpha)
        } else {
            rgba(0.03, 0.57, 0.70, 0.96 * alpha)
        };
        let ul_col = if is_dark {
            rgba(0.20, 0.83, 0.60, 0.96 * alpha)
        } else {
            rgba(0.02, 0.59, 0.41, 0.96 * alpha)
        };
        let text_col = primary_text_color(is_dark, alpha);
        let dual_dy = (slot.h * 0.215).clamp(5.2, 6.4);

        match cfg.network_style {
            NetworkWidgetStyle::Stacked => {
                if has_ul && has_dl {
                    self.draw_speed_line(
                        gpu, dc, brush, x, cy - dual_dy, rem_w, true, snap.tx_bps, ul_col,
                        text_col, false,
                    );
                    self.draw_speed_line(
                        gpu, dc, brush, x, cy + dual_dy, rem_w, false, snap.rx_bps, dl_col,
                        text_col, false,
                    );
                } else if has_dl {
                    self.draw_speed_line(
                        gpu, dc, brush, x, cy, rem_w, false, snap.rx_bps, dl_col, text_col, true,
                    );
                } else {
                    self.draw_speed_line(
                        gpu, dc, brush, x, cy, rem_w, true, snap.tx_bps, ul_col, text_col, true,
                    );
                }
            }
            NetworkWidgetStyle::Inline => {
                if has_dl && has_ul {
                    let gap = 6.0;
                    let half = (rem_w - gap) * 0.5;
                    self.draw_speed_line(
                        gpu, dc, brush, x, cy, half, false, snap.rx_bps, dl_col, text_col, true,
                    );
                    self.draw_speed_line(
                        gpu,
                        dc,
                        brush,
                        x + half + gap,
                        cy,
                        half,
                        true,
                        snap.tx_bps,
                        ul_col,
                        text_col,
                        true,
                    );
                } else if has_dl {
                    self.draw_speed_line(
                        gpu, dc, brush, x, cy, rem_w, false, snap.rx_bps, dl_col, text_col, true,
                    );
                } else {
                    self.draw_speed_line(
                        gpu, dc, brush, x, cy, rem_w, true, snap.tx_bps, ul_col, text_col, true,
                    );
                }
            }
            NetworkWidgetStyle::Meter => {
                let meter_w = 8.0;
                let text_w = (rem_w - meter_w - 3.5).max(32.0);
                let meter_x = x + text_w + 3.5;
                let track_col = track_bg_color(is_dark, alpha);
                if has_ul && has_dl {
                    self.draw_speed_line(
                        gpu, dc, brush, x, cy - dual_dy, text_w, true, snap.tx_bps, ul_col,
                        text_col, false,
                    );
                    self.draw_speed_line(
                        gpu, dc, brush, x, cy + dual_dy, text_w, false, snap.rx_bps, dl_col,
                        text_col, false,
                    );
                    self.draw_micro_meter_bar(
                        dc,
                        brush,
                        meter_x,
                        cy - dual_dy,
                        meter_w,
                        speed_log_norm(snap.tx_bps),
                        track_col,
                        ul_col,
                    );
                    self.draw_micro_meter_bar(
                        dc,
                        brush,
                        meter_x,
                        cy + dual_dy,
                        meter_w,
                        speed_log_norm(snap.rx_bps),
                        track_col,
                        dl_col,
                    );
                } else if has_dl {
                    self.draw_speed_line(
                        gpu, dc, brush, x, cy, text_w, false, snap.rx_bps, dl_col, text_col, true,
                    );
                    self.draw_micro_meter_bar(
                        dc,
                        brush,
                        meter_x,
                        cy,
                        meter_w,
                        speed_log_norm(snap.rx_bps),
                        track_col,
                        dl_col,
                    );
                } else {
                    self.draw_speed_line(
                        gpu, dc, brush, x, cy, text_w, true, snap.tx_bps, ul_col, text_col, true,
                    );
                    self.draw_micro_meter_bar(
                        dc,
                        brush,
                        meter_x,
                        cy,
                        meter_w,
                        speed_log_norm(snap.tx_bps),
                        track_col,
                        ul_col,
                    );
                }
            }
            NetworkWidgetStyle::Minimal => {
                let show_up = has_ul && (!has_dl || snap.tx_bps > snap.rx_bps * 1.15);
                if show_up {
                    self.draw_speed_line(
                        gpu, dc, brush, x, cy, rem_w, true, snap.tx_bps, ul_col, text_col, true,
                    );
                } else {
                    self.draw_speed_line(
                        gpu, dc, brush, x, cy, rem_w, false, snap.rx_bps, dl_col, text_col, true,
                    );
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_weather_widget(
        &mut self,
        gpu: &GpuContext,
        dc: &ID2D1DeviceContext5,
        brush: &ID2D1SolidColorBrush,
        cfg: &AppConfig,
        weather: &WeatherData,
        slot: Rect,
        is_dark: bool,
        alpha: f32,
    ) {
        let mut x = slot.x;
        let cy = slot.y + slot.h * 0.5;
        if cfg.weather_primary_layout.shows_icon() {
            self.draw_weather_icon(dc, brush, weather.icon, x + 7.5, cy, is_dark, alpha);
            x += 18.5;
        }
        let text = weather.format_island_text(cfg.weather_primary_layout, cfg.weather_extra_metric);
        let text_key = fnv_str(&text);
        let text_col = primary_text_color(is_dark, alpha);
        self.txt_weather.draw(
            gpu,
            dc,
            brush,
            &self.fmt_single_lead,
            9,
            text_key,
            || text,
            Rect {
                x,
                y: single_line_y(cy),
                w: (slot.x + slot.w - x).max(20.0),
                h: SINGLE_LINE_H,
            },
            text_col,
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_weather_icon(&self, dc: &ID2D1DeviceContext5, _brush: &ID2D1SolidColorBrush, icon: WeatherIcon, cx:f32, cy:f32, _is_dark:bool, alpha:f32) {
        use crate::gfx::svg::IconKind;
        let kind=match icon {
            WeatherIcon::ClearDay=>IconKind::Sunny, WeatherIcon::ClearNight=>IconKind::Moon,
            WeatherIcon::PartlyCloudy=>IconKind::PartlyCloudy, WeatherIcon::Cloudy=>IconKind::Cloudy,
            WeatherIcon::Rain=>IconKind::Rain, WeatherIcon::Storm=>IconKind::Storm,
            WeatherIcon::Snow=>IconKind::Snow, WeatherIcon::Fog=>IconKind::Fog,
        };
        self.weather_svg.borrow_mut().draw(dc,kind,cx,cy,17.0,0xffffff,alpha);
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_speed_line(
        &mut self,
        gpu: &GpuContext,
        dc: &ID2D1DeviceContext5,
        brush: &ID2D1SolidColorBrush,
        x: f32,
        cy: f32,
        w: f32,
        is_up: bool,
        bps: f64,
        arrow_col: D2D1_COLOR_F,
        text_col: D2D1_COLOR_F,
        single_line: bool,
    ) {
        let half_len = if single_line { 3.8 } else { 3.1 };
        let wing_x = if single_line { 2.5 } else { 2.1 };
        let wing_back = if single_line { 2.4 } else { 2.0 };
        let stroke_w = if single_line { 1.45 } else { 1.25 };
        let ax = x + wing_x + 0.8;
        let tip_y = if is_up { cy - half_len } else { cy + half_len };
        let tail_y = if is_up { cy + half_len } else { cy - half_len };
        let wing_y = if is_up {
            tip_y + wing_back
        } else {
            tip_y - wing_back
        };
        unsafe {
            brush.SetColor(&arrow_col);
            dc.DrawLine(
                D2D_POINT_2F { x: ax, y: tail_y },
                D2D_POINT_2F { x: ax, y: tip_y },
                brush,
                stroke_w,
                None,
            );
            dc.DrawLine(
                D2D_POINT_2F {
                    x: ax - wing_x,
                    y: wing_y,
                },
                D2D_POINT_2F { x: ax, y: tip_y },
                brush,
                stroke_w,
                None,
            );
            dc.DrawLine(
                D2D_POINT_2F {
                    x: ax + wing_x,
                    y: wing_y,
                },
                D2D_POINT_2F { x: ax, y: tip_y },
                brush,
                stroke_w,
                None,
            );
        }
        let text_x = ax + wing_x + 2.2;
        let (line_y, line_h) = if single_line {
            (single_line_y(cy), SINGLE_LINE_H)
        } else {
            (cy - 11.4 * 0.5 - 0.2, 11.4)
        };
        let val_key = speed_cache_key(bps);
        let rect = Rect {
            x: text_x,
            y: line_y,
            w: (x + w - text_x).max(16.0),
            h: line_h,
        };
        let (cache, fmt, tag) = if is_up {
            (
                &mut self.txt_net_ul,
                if single_line {
                    &self.fmt_single_trail
                } else {
                    &self.fmt_dual_trail
                },
                if single_line { 7 } else { 8 },
            )
        } else {
            (
                &mut self.txt_net_dl,
                if single_line {
                    &self.fmt_single_trail
                } else {
                    &self.fmt_dual_trail
                },
                if single_line { 7 } else { 8 },
            )
        };
        cache.draw(
            gpu,
            dc,
            brush,
            fmt,
            tag,
            val_key,
            || format_speed_compact(bps),
            rect,
            text_col,
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_micro_meter_bar(
        &self,
        dc: &ID2D1DeviceContext5,
        brush: &ID2D1SolidColorBrush,
        x: f32,
        cy: f32,
        w: f32,
        norm: f32,
        track_col: D2D1_COLOR_F,
        fill_col: D2D1_COLOR_F,
    ) {
        let h = 2.8;
        let top = cy - h * 0.5;
        unsafe {
            brush.SetColor(&track_col);
            dc.FillRoundedRectangle(
                &D2D1_ROUNDED_RECT {
                    rect: D2D_RECT_F {
                        left: x,
                        top,
                        right: x + w,
                        bottom: top + h,
                    },
                    radiusX: 1.4,
                    radiusY: 1.4,
                },
                brush,
            );
            let fw = (w * norm.clamp(0.0, 1.0)).max(if norm > 0.01 { 2.4 } else { 0.0 });
            if fw > 0.0 {
                brush.SetColor(&fill_col);
                dc.FillRoundedRectangle(
                    &D2D1_ROUNDED_RECT {
                        rect: D2D_RECT_F {
                            left: x,
                            top,
                            right: x + fw.min(w),
                            bottom: top + h,
                        },
                        radiusX: 1.4,
                        radiusY: 1.4,
                    },
                    brush,
                );
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_cached_ring(
        &mut self,
        idx: usize,
        dc: &ID2D1DeviceContext5,
        brush: &ID2D1SolidColorBrush,
        cx: f32,
        cy: f32,
        r: f32,
        stroke_w: f32,
        pct_int: u8,
        track_col: D2D1_COLOR_F,
        accent_col: D2D1_COLOR_F,
    ) {
        unsafe {
            brush.SetColor(&track_col);
            dc.DrawEllipse(
                &D2D1_ELLIPSE {
                    point: D2D_POINT_2F { x: cx, y: cy },
                    radiusX: r,
                    radiusY: r,
                },
                brush,
                stroke_w,
                None,
            );
            if pct_int == 0 {
                return;
            }
            if pct_int >= 100 {
                brush.SetColor(&accent_col);
                dc.DrawEllipse(
                    &D2D1_ELLIPSE {
                        point: D2D_POINT_2F { x: cx, y: cy },
                        radiusX: r,
                        radiusY: r,
                    },
                    brush,
                    stroke_w,
                    None,
                );
                return;
            }
            let Some(factory) = &self.d2d_factory else {
                return;
            };
            if let Some(geo) = self.ring_arcs[idx].get_or_build(factory, pct_int, r) {
                let mut prev = windows::Foundation::Numerics::Matrix3x2::default();
                dc.GetTransform(&mut prev);
                let translate = windows::Foundation::Numerics::Matrix3x2 {
                    M11: 1.0,
                    M12: 0.0,
                    M21: 0.0,
                    M22: 1.0,
                    M31: cx,
                    M32: cy,
                };
                dc.SetTransform(&(translate * prev));
                brush.SetColor(&accent_col);
                dc.DrawGeometry(geo, brush, stroke_w, self.round_stroke.as_ref());
                dc.SetTransform(&prev);
            }
        }
    }
}

fn battery_semantic_color(percent: u8, charging: bool, is_dark: bool, alpha: f32) -> D2D1_COLOR_F {
    if charging || percent > 50 {
        if is_dark {
            rgba(0.20, 0.83, 0.60, 0.96 * alpha)
        } else {
            rgba(0.02, 0.59, 0.41, 0.96 * alpha)
        }
    } else if percent >= 20 {
        if is_dark {
            rgba(0.98, 0.75, 0.14, 0.96 * alpha)
        } else {
            rgba(0.85, 0.47, 0.02, 0.96 * alpha)
        }
    } else if is_dark {
        rgba(0.97, 0.44, 0.44, 0.96 * alpha)
    } else {
        rgba(0.86, 0.15, 0.15, 0.96 * alpha)
    }
}

fn speed_cache_key(bps: f64) -> u64 {
    let bps = if bps.is_finite() && bps > 0.0 { bps } else { 0.0 };
    const KB: f64 = 1024.0;
    const MB: f64 = 1024.0 * 1024.0;
    const GB: f64 = 1024.0 * 1024.0 * 1024.0;
    if bps < KB {
        (bps.round() as u64) | (1 << 56)
    } else if bps < 10.0 * KB {
        ((bps / KB * 10.0).round() as u64) | (2 << 56)
    } else if bps < MB {
        ((bps / KB).round() as u64) | (3 << 56)
    } else if bps < 10.0 * MB {
        ((bps / MB * 10.0).round() as u64) | (4 << 56)
    } else if bps < GB {
        ((bps / MB).round() as u64) | (5 << 56)
    } else {
        ((bps / GB * 10.0).round() as u64) | (6 << 56)
    }
}

fn compute_widget_cache_key(
    cfg: &AppConfig,
    snap: &WidgetSnapshot,
    anim: WidgetAnimFrame,
    is_dark: bool,
    dip_w: f32,
    dip_h: f32,
    dpi: f32,
) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325;
    let mix = |h: &mut u64, v: u64| {
        *h ^= v;
        *h = h.wrapping_mul(0x100000001b3);
    };
    mix(&mut h, is_dark as u64);
    mix(&mut h, crate::i18n::lang_code() as u64);
    mix(&mut h, (dpi * 10.0).round() as u64);
    mix(&mut h, (dip_w * 4.0).round() as u64);
    mix(&mut h, (dip_h * 4.0).round() as u64);
    mix(&mut h, cfg.resource_widget_enabled as u64);
    mix(&mut h, cfg.resource_show_cpu as u64);
    mix(&mut h, cfg.resource_show_gpu as u64);
    mix(&mut h, cfg.resource_show_ram as u64);
    mix(&mut h, cfg.resource_style as u64);
    mix(&mut h, cfg.network_widget_enabled as u64);
    mix(&mut h, cfg.network_show_download as u64);
    mix(&mut h, cfg.network_show_upload as u64);
    mix(&mut h, cfg.network_style as u64);

    if cfg.resource_widget_enabled {
        mix(&mut h, snap.cpu_percent.round().clamp(0.0, 100.0) as u64);
        mix(&mut h, snap.gpu_percent.round().clamp(0.0, 100.0) as u64);
        mix(&mut h, snap.ram_percent.round().clamp(0.0, 100.0) as u64);
        if cfg.resource_style == ResourceWidgetStyle::CoreMatrix {
            mix(&mut h, snap.core_bar_count as u64);
            for b in 0..snap.core_bar_count.min(CORE_MATRIX_MAX_BARS) {
                mix(&mut h, (snap.core_loads[b] * 100.0).round() as u64);
            }
        } else if cfg.resource_style == ResourceWidgetStyle::CpuPulse {
            mix(&mut h, snap.cpu_history_len as u64);
            for k in 0..snap.cpu_history_len.min(CPU_PULSE_POINTS) {
                mix(&mut h, (snap.cpu_history[k] * 100.0).round() as u64);
            }
        }
    }
    if cfg.network_widget_enabled {
        mix(&mut h, speed_cache_key(snap.rx_bps));
        mix(&mut h, speed_cache_key(snap.tx_bps));
    }
    if cfg.weather_widget_enabled {
        mix(&mut h, cfg.weather_primary_layout as u64);
        mix(&mut h, cfg.weather_extra_metric as u64);
        mix(&mut h, snap.weather.valid as u64);
        mix(&mut h, snap.weather.needs_key as u64);
        mix(&mut h, snap.weather.icon as u64);
        mix(&mut h, snap.weather.temp_c.round() as i64 as u64);
        mix(&mut h, snap.weather.feels_like_c.round() as i64 as u64);
        mix(&mut h, snap.weather.humidity as u64);
        mix(&mut h, snap.weather.wind_kmh.round() as i64 as u64);
        mix(&mut h, fnv_str(&snap.weather.city));
        mix(&mut h, fnv_str(&snap.weather.condition));
    }
    if cfg.clipboard_widget_enabled {
        mix(&mut h, cfg.clipboard_style as u64);
        mix(&mut h, snap.clipboard.revision);
        mix(&mut h, snap.clipboard.total_count() as u64);
    }
    if cfg.battery_widget_enabled {
        mix(&mut h, cfg.battery_style as u64);
        mix(&mut h, snap.battery.revision);
        mix(&mut h, snap.battery.devices.len() as u64);
    }
    if cfg.calendar_widget_enabled {
        mix(&mut h, snap.calendar.revision);
        mix(&mut h, fnv_str(&snap.calendar.compact_label));
        mix(&mut h, fnv_str(&snap.calendar.compact_suffix));
    }
    if cfg.clock_widget_enabled {
        let ck = &snap.clock;
        mix(&mut h, cfg.clock_style as u64);
        mix(&mut h, ck.compact_accent as u64);
        mix(&mut h, fnv_str(&ck.compact_text));
        mix(&mut h, fnv_str(&ck.compact_secondary));
        mix(&mut h, fnv_str(&ck.compact_dual_sw));
        mix(&mut h, ck.compact_progress.map_or(0, |p| (p * 100.0).round() as u64 + 1));
        mix(&mut h, (ck.ringing_pulse * 20.0).round() as u64);
    }
    if cfg.ai_quota_widget_enabled {
        let now_min = current_unix_secs() / 60;
        mix(&mut h, cfg.ai_quota_style as u64);
        mix(&mut h, snap.ai_quota.generation);
        mix(&mut h, snap.ai_quota.selected_platform as u64);
        mix(&mut h, snap.ai_quota.selected_group as u64);
        mix(&mut h, now_min as u64);
    }
    if cfg.file_relay_widget_enabled {
        mix(&mut h, cfg.file_relay_style as u64);
        mix(&mut h, snap.file_relay.revision);
        mix(&mut h, snap.file_relay.items.len() as u64);
    }
    for i in 0..WidgetKind::COUNT {
        mix(&mut h, (anim.slot_x[i] * 4.0).round() as i64 as u64);
        mix(&mut h, (anim.slot_w[i] * 4.0).round() as i64 as u64);
        mix(&mut h, (anim.opacity[i] * 100.0).round() as u64);
    }
    h
}

fn fnv_str(s: &str) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325;
    for b in s.as_bytes() {
        h ^= *b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    h
}

fn speed_log_norm(bps: f64) -> f32 {
    if bps <= 64.0 || !bps.is_finite() {
        return 0.0;
    }
    let log_v = (bps / 1024.0).max(1.0).log10();
    ((log_v / 4.7) as f32).clamp(0.12, 1.0)
}

fn primary_text_color(is_dark: bool, alpha: f32) -> D2D1_COLOR_F {
    if is_dark {
        rgba(0.96, 0.97, 0.99, 0.95 * alpha)
    } else {
        rgba(0.08, 0.09, 0.12, 0.93 * alpha)
    }
}

fn secondary_text_color(is_dark: bool, alpha: f32) -> D2D1_COLOR_F {
    if is_dark {
        rgba(0.84, 0.87, 0.93, 0.68 * alpha)
    } else {
        rgba(0.16, 0.18, 0.22, 0.66 * alpha)
    }
}

fn track_bg_color(is_dark: bool, alpha: f32) -> D2D1_COLOR_F {
    if is_dark {
        rgba(1.0, 1.0, 1.0, 0.17 * alpha)
    } else {
        rgba(0.08, 0.09, 0.12, 0.15 * alpha)
    }
}

fn cpu_accent_color(pct: f32, is_dark: bool, alpha: f32) -> D2D1_COLOR_F {
    if pct >= 85.0 {
        if is_dark {
            rgba(0.98, 0.44, 0.52, 0.96 * alpha)
        } else {
            rgba(0.88, 0.11, 0.28, 0.96 * alpha)
        }
    } else if pct >= 65.0 {
        if is_dark {
            rgba(0.98, 0.75, 0.14, 0.96 * alpha)
        } else {
            rgba(0.85, 0.47, 0.02, 0.96 * alpha)
        }
    } else if is_dark {
        rgba(0.24, 0.85, 0.77, 0.96 * alpha)
    } else {
        rgba(0.05, 0.58, 0.53, 0.96 * alpha)
    }
}

fn gpu_accent_color(pct: f32, is_dark: bool, alpha: f32) -> D2D1_COLOR_F {
    if pct >= 88.0 {
        if is_dark {
            rgba(0.98, 0.44, 0.52, 0.96 * alpha)
        } else {
            rgba(0.88, 0.11, 0.28, 0.96 * alpha)
        }
    } else if is_dark {
        rgba(0.67, 0.56, 0.98, 0.96 * alpha)
    } else {
        rgba(0.49, 0.23, 0.93, 0.96 * alpha)
    }
}

fn ram_accent_color(pct: f32, is_dark: bool, alpha: f32) -> D2D1_COLOR_F {
    if pct >= 88.0 {
        if is_dark {
            rgba(0.97, 0.44, 0.44, 0.96 * alpha)
        } else {
            rgba(0.86, 0.15, 0.15, 0.96 * alpha)
        }
    } else if is_dark {
        rgba(0.96, 0.76, 0.34, 0.96 * alpha)
    } else {
        rgba(0.85, 0.47, 0.02, 0.96 * alpha)
    }
}

const MARQUEE_LAYOUT_MAX_H: f32 = 64.0;

struct MarqueeLayoutEntry {
    name: String,
    fmt_tag: u8,
    lang_code: u8,
    full_w: f32,
    layout: Option<IDWriteTextLayout>,
    last_used: u64,
}

struct BatteryCardState {
    marquee_enabled: bool,
    marquee_needed: bool,
    marquee_origin: Option<(f32, u64)>,
    max_scroll: usize,
    tick: u64,
    slots: [Option<MarqueeLayoutEntry>; 4],
}

impl Default for BatteryCardState {
    fn default() -> Self {
        Self { marquee_enabled: true, marquee_needed: false, marquee_origin: None, max_scroll: 0, tick: 0, slots: Default::default() }
    }
}

impl BatteryCardState {
    fn reset(&mut self) {
        self.marquee_needed = false;
        self.marquee_origin = None;
        self.max_scroll = 0;
        self.slots = Default::default();
        self.tick = 0;
    }
}

fn fill_rounded_pill(dc: &ID2D1DeviceContext5, brush: &ID2D1SolidColorBrush, r: Rect, radius: f32, color: D2D1_COLOR_F) {
    let rr = D2D1_ROUNDED_RECT {
        rect: D2D_RECT_F { left: r.x, top: r.y, right: r.x + r.w, bottom: r.y + r.h },
        radiusX: radius,
        radiusY: radius,
    };
    unsafe {
        brush.SetColor(&color);
        dc.FillRoundedRectangle(&rr, brush);
    }
}

fn hash_marquee_visible_state<'a>(
    style_tag: u8,
    scroll_offset: usize,
    names: impl Iterator<Item = &'a str>,
) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    style_tag.hash(&mut hasher);
    scroll_offset.hash(&mut hasher);
    for name in names {
        name.hash(&mut hasher);
    }
    hasher.finish()
}

fn battery_expanded_max_scroll(style: BatteryExpandedStyle, total_devices: usize) -> usize {
    match style {
        // QuadRings 每页 4 台；HeroSplit 左侧固定 1 台主设备 + 右侧最多 3 台其余设备。
        BatteryExpandedStyle::QuadRings | BatteryExpandedStyle::HeroSplit => total_devices.saturating_sub(4),
        BatteryExpandedStyle::DetailList => total_devices.saturating_sub(3),
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_battery_scroll_indicator(
    dc: &ID2D1DeviceContext5,
    brush: &ID2D1SolidColorBrush,
    track: Rect,
    start: usize,
    visible: usize,
    total: usize,
    is_dark: bool,
    alpha: f32,
) {
    let max_s = total.saturating_sub(visible);
    if max_s == 0 { return; }
    let ratio = (visible as f32 / total as f32).clamp(0.18, 1.0);
    let frac = (start.min(max_s) as f32) / (max_s as f32);
    let col = if is_dark { rgba(1.0, 1.0, 1.0, 0.28 * alpha) } else { rgba(0.0, 0.0, 0.0, 0.25 * alpha) };
    let (pill, r) = if track.w > track.h {
        let tw = (track.w * ratio).max(24.0).min(track.w);
        (Rect { x: track.x + (track.w - tw) * frac, y: track.y, w: tw, h: track.h }, track.h * 0.5)
    } else {
        let th = (track.h * ratio).max(16.0).min(track.h);
        (Rect { x: track.x, y: track.y + (track.h - th) * frac, w: track.w, h: th }, track.w * 0.5)
    };
    fill_rounded_pill(dc, brush, pill, r, col);
}

fn compute_marquee_offset(elapsed_secs: f32, full_w: f32, box_w: f32) -> Option<(f32, f32)> {
    if !full_w.is_finite() || !box_w.is_finite() || box_w <= 1.0 || full_w <= box_w + 0.5 {
        return None;
    }
    const PAUSE_SECS: f32 = 1.2;
    const SPEED_DIP_PER_SEC: f32 = 28.0;
    const LOOP_GAP_DIP: f32 = 28.0;

    let cycle = full_w + LOOP_GAP_DIP;
    let scroll_dur = cycle / SPEED_DIP_PER_SEC;
    let period = PAUSE_SECS + scroll_dur;
    let t = if elapsed_secs.is_finite() && elapsed_secs > 0.0 {
        elapsed_secs.rem_euclid(period)
    } else {
        0.0
    };
    let offset = if t <= PAUSE_SECS {
        0.0
    } else {
        (t - PAUSE_SECS) * SPEED_DIP_PER_SEC
    };
    Some((offset, cycle))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_network_speeds_compactly() {
        assert_eq!(format_speed_compact(0.0), "0B");
        assert_eq!(format_speed_compact(512.0), "512B");
        assert_eq!(format_speed_compact(1536.0), "1.5K");
        assert_eq!(format_speed_compact(128.0 * 1024.0), "128K");
        assert_eq!(format_speed_compact(4.2 * 1024.0 * 1024.0), "4.2M");
        assert_eq!(format_speed_compact(42.0 * 1024.0 * 1024.0), "42M");
        assert_eq!(format_speed_compact(1.25 * 1024.0 * 1024.0 * 1024.0), "1.2G");
    }

    #[test]
    fn widget_width_tracks_enabled_items_and_never_zero_when_active() {
        let mut cfg = AppConfig::default();
        let w = WeatherData::default();
        let c = ClipboardSnapshot::default();
        let cal = CalendarSnapshot::default();
        assert_eq!(measure_widgets_extension_width(&cfg, &w, &c, &cal), 0.0);

        cfg.set_widget_enabled(WidgetKind::Resource, true);
        let res_w = measure_widgets_extension_width(&cfg, &w, &c, &cal);
        assert!(res_w > 120.0);

        cfg.set_widget_enabled(WidgetKind::Network, true);
        let both_w = measure_widgets_extension_width(&cfg, &w, &c, &cal);
        assert!(both_w > res_w + 40.0);

        cfg.set_widget_enabled(WidgetKind::Weather, true);
        let three_w = measure_widgets_extension_width(&cfg, &w, &c, &cal);
        assert!(three_w > both_w + 30.0);

        cfg.set_widget_enabled(WidgetKind::Clipboard, true);
        cfg.set_widget_enabled(WidgetKind::Battery, true);
        cfg.set_widget_enabled(WidgetKind::Calendar, true);
        let four_w = measure_widgets_extension_width(&cfg, &w, &c, &cal);
        assert!(four_w > three_w + 15.0);
    }

    #[test]
    fn compact_weather_expands_for_extra_metrics_and_dual_battery_avoids_ghost_slot() {
        let gpu = GpuContext::new().expect("gpu");
        let dc = gpu.create_device_context(96.0).expect("dc");
        let mut wr = WidgetRenderer::new(&gpu, &dc).expect("wr");

        let mut cfg = AppConfig::default();
        cfg.set_widget_enabled(WidgetKind::Weather, true);
        cfg.weather_primary_layout = crate::weather::WeatherPrimaryLayout::CityCondTemp;
        cfg.weather_extra_metric = crate::weather::WeatherExtraMetric::None;

        let mut snap = WidgetSnapshot::default();
        snap.weather.valid = true;
        snap.weather.city = "上海市浦东新区".to_string();
        snap.weather.condition = "多云转阵雨".to_string();
        snap.weather.temp_c = 26.0;
        snap.weather.humidity = 78;
        snap.weather.wind_kmh = 24.0;
        snap.weather.feels_like_c = 28.0;

        let w_base = wr.measure_compact_widths(&cfg, &snap)[WidgetKind::Weather.index()];
        cfg.weather_extra_metric = crate::weather::WeatherExtraMetric::HumidityAndWind;
        let w_extra = wr.measure_compact_widths(&cfg, &snap)[WidgetKind::Weather.index()];
        let full_text = snap
            .weather
            .format_island_text(cfg.weather_primary_layout, cfg.weather_extra_metric);
        let measured_text = wr.measure_text_width(&full_text, &wr.fmt_single_lead, 800.0);
        assert!(w_extra > w_base + 40.0, "extra metric must widen weather slot: {w_base} -> {w_extra}");
        assert!(w_extra >= measured_text + 2.0, "weather slot must fit full text without truncation: {w_extra} < {measured_text}");

        cfg.set_widget_enabled(WidgetKind::Battery, true);
        cfg.battery_style = BatteryWidgetStyle::DualRings;
        snap.battery.devices = vec![crate::battery::BatteryDevice {
            id: "dev1".to_string(),
            name: "Laptop".to_string(),
            kind: crate::battery::BatteryDeviceKind::Laptop,
            percent: 88,
            charging: false,
            transport: crate::battery::BatteryTransport::System,
        }];
        let one_dev_w = wr.measure_compact_widths(&cfg, &snap)[WidgetKind::Battery.index()];
        snap.battery.devices.push(crate::battery::BatteryDevice {
            id: "dev2".to_string(),
            name: "Mouse".to_string(),
            kind: crate::battery::BatteryDeviceKind::Mouse,
            percent: 64,
            charging: false,
            transport: crate::battery::BatteryTransport::Bluetooth,
        });
        let two_dev_w = wr.measure_compact_widths(&cfg, &snap)[WidgetKind::Battery.index()];
        assert!(one_dev_w < 65.0, "single device in DualRings must not reserve ghost second ring: {one_dev_w}");
        assert!(two_dev_w >= one_dev_w * 1.8, "two devices in DualRings should expand to dual rings: {one_dev_w} -> {two_dev_w}");
    }

    #[test]
    fn battery_marquee_offset_pauses_then_loops_smoothly() {
        assert_eq!(compute_marquee_offset(0.0, 60.0, 80.0), None);
        assert_eq!(compute_marquee_offset(2.0, 80.4, 80.0), None);
        let (off0, cycle) = compute_marquee_offset(0.0, 140.0, 80.0).unwrap();
        assert_eq!(off0, 0.0);
        assert!((cycle - 168.0).abs() < 0.01);
        let (off_pause, _) = compute_marquee_offset(1.1, 140.0, 80.0).unwrap();
        assert_eq!(off_pause, 0.0);
        let (off_mid, _) = compute_marquee_offset(2.2, 140.0, 80.0).unwrap();
        assert!((off_mid - 28.0).abs() < 0.01);
        // 完整跑完一圈后应回到起点停顿段
        let period = 1.2 + cycle / 28.0;
        let (off_loop, _) = compute_marquee_offset(period + 0.3, 140.0, 80.0).unwrap();
        assert_eq!(off_loop, 0.0);
        // 相同样式/滚动偏移/可见名称集合应得到稳定哈希，不随电量百分比变化闪烁重置
        let h1 = hash_marquee_visible_state(0, 0, ["AirPods Pro", "GPW 2"].into_iter());
        let h2 = hash_marquee_visible_state(0, 0, ["AirPods Pro", "GPW 2"].into_iter());
        let h3 = hash_marquee_visible_state(1, 0, ["AirPods Pro", "GPW 2"].into_iter());
        let h4 = hash_marquee_visible_state(0, 1, ["AirPods Pro", "GPW 2"].into_iter());
        let h5 = hash_marquee_visible_state(0, 0, ["AirPods Pro", "Keychron"].into_iter());
        assert_eq!(h1, h2);
        assert_ne!(h1, h3);
        assert_ne!(h1, h4);
        assert_ne!(h1, h5);
    }

    #[test]
    fn battery_expanded_scroll_bounds_match_styles() {
        assert_eq!(battery_expanded_max_scroll(BatteryExpandedStyle::QuadRings, 4), 0);
        assert_eq!(battery_expanded_max_scroll(BatteryExpandedStyle::QuadRings, 6), 2);
        assert_eq!(battery_expanded_max_scroll(BatteryExpandedStyle::DetailList, 3), 0);
        assert_eq!(battery_expanded_max_scroll(BatteryExpandedStyle::DetailList, 4), 1);
        assert_eq!(battery_expanded_max_scroll(BatteryExpandedStyle::DetailList, 6), 3);
        assert_eq!(battery_expanded_max_scroll(BatteryExpandedStyle::HeroSplit, 4), 0);
        assert_eq!(battery_expanded_max_scroll(BatteryExpandedStyle::HeroSplit, 6), 2);
    }

    #[test]
    fn widget_animator_smoothly_slides_on_reorder_with_island_physics() {
        let mut cfg = AppConfig::default();
        let w = WeatherData::default();
        let c = ClipboardSnapshot::default();
        let cal = CalendarSnapshot::default();
        cfg.set_widget_enabled(WidgetKind::Resource, true);
        cfg.set_widget_enabled(WidgetKind::Network, true);

        let mut anim = WidgetAnimator::new(&cfg, 290.0, 0.34);
        let (f0, _) = anim.update(&cfg, &w, &c, &cal, false, false, 0.016, true);
        assert_eq!(f0.slot_x[WidgetKind::Resource.index()], 0.0);
        assert!(f0.slot_x[WidgetKind::Network.index()] > 120.0);

        assert!(cfg.move_widget_order(WidgetKind::Network, -1));
        let (f1, active) = anim.update(&cfg, &w, &c, &cal, false, false, 0.016, true);
        assert!(active);
        assert!(f1.slot_x[WidgetKind::Resource.index()] > 0.0);
        assert!(f1.slot_x[WidgetKind::Resource.index()] < f0.slot_x[WidgetKind::Network.index()]);
        assert!(f1.slot_x[WidgetKind::Network.index()] < f0.slot_x[WidgetKind::Network.index()]);

        let mut final_frame = f1;
        for _ in 0..180 {
            let (f, _) = anim.update(&cfg, &w, &c, &cal, false, false, 0.016, true);
            final_frame = f;
        }
        assert!(final_frame.slot_x[WidgetKind::Network.index()].abs() < 0.2);
        assert!(final_frame.slot_x[WidgetKind::Resource.index()] > 40.0);
    }

    #[test]
    fn probes_real_per_core_cpu_and_wddm_gpu_without_error() {
        let mut cores = [(0i64, 0i64, 0i64); 64];
        let n = read_per_core_times(&mut cores);
        assert!(n > 0);

        let stats = D3dkmtQueryStatistics::default();
        let base = (&stats as *const D3dkmtQueryStatistics) as usize;
        let param_off = (&stats.query_param as *const [u32; 8]) as usize - base;
        assert_eq!(param_off, 800);
        assert_eq!(std::mem::size_of::<D3dkmtQueryAdapterInfo>(), 24);

        if let Ok(mut factory) = unsafe {
            windows::Win32::Graphics::Dxgi::CreateDXGIFactory1::<IDXGIFactory2>()
        } {
            let choices = gpu_dropdown_choices(&mut factory);
            assert!(!choices.is_empty());
            assert_eq!(choices[0], (String::new(), GPU_AUTO_LABEL.to_string()));

            if let Some(resolved) = probe_gpu_target(&mut factory, "") {
                let mut nodes = [0i64; 64];
                let (ok_count, valid_mask) =
                    read_gpu_node_running_times(resolved.luid, resolved.node_count, &mut nodes);
                assert!(
                    ok_count > 0 && valid_mask != 0,
                    "D3DKMTQueryStatistics NODE query failed for all {} nodes",
                    resolved.node_count
                );
            }
        }
    }

    #[test]
    fn gpu_selection_prefers_high_performance_and_honors_manual_choice() {
        let real_dgpu = WddmAdapterType::from_bits(0x0000_231B);
        assert!(real_dgpu.render_supported);
        assert!(real_dgpu.hybrid_discrete);
        assert!(!real_dgpu.is_excluded_virtual_or_non_render());

        let indirect_virtual = WddmAdapterType::from_bits(0x0000_0342);
        assert!(!indirect_virtual.render_supported);
        assert!(indirect_virtual.indirect_display);
        assert!(indirect_virtual.is_excluded_virtual_or_non_render());

        let mk = |vendor_id,
                  device_id,
                  desc: &str,
                  low_luid,
                  vram_mb: usize,
                  nodes,
                  rank,
                  hybrid_discrete,
                  hybrid_integrated| {
            RawGpuAdapter {
                vendor_id,
                device_id,
                subsys_id: 0x1000_0001,
                revision: 0x01,
                description: desc.to_string(),
                luid: LUID {
                    LowPart: low_luid,
                    HighPart: 0,
                },
                dedicated_video_memory: vram_mb * 1024 * 1024,
                node_count: nodes,
                high_perf_rank: rank,
                hybrid_discrete,
                hybrid_integrated,
            }
        };

        let hybrid = build_sorted_gpu_adapters(vec![
            mk(0x8086, 0x46A6, "Intel(R) Iris(R) Xe Graphics", 10, 128, 6, Some(1), false, true),
            mk(0x10DE, 0x28E0, "NVIDIA GeForce RTX 4060 Laptop GPU", 20, 8192, 10, Some(0), true, false),
        ]);
        let auto_hit = resolve_gpu_target(&hybrid, "").expect("auto gpu");
        assert_eq!(auto_hit.luid.LowPart, 20);
        assert_eq!(auto_hit.name, "NVIDIA GeForce RTX 4060 Laptop GPU");

        let power_save_pref = build_sorted_gpu_adapters(vec![
            mk(0x8086, 0x46A6, "Intel(R) UHD Graphics", 11, 128, 6, Some(0), false, false),
            mk(0x10DE, 0x2782, "NVIDIA GeForce RTX 4070 Ti", 21, 12288, 12, Some(1), false, false),
        ]);
        assert_eq!(resolve_gpu_target(&power_save_pref, "").unwrap().luid.LowPart, 21);

        let uma_and_dgpu = build_sorted_gpu_adapters(vec![
            mk(0x1002, 0x15BF, "AMD Radeon 780M Graphics", 12, 8192, 8, Some(0), false, true),
            mk(0x10DE, 0x28E0, "NVIDIA GeForce RTX 4060 Laptop GPU", 22, 8192, 10, Some(1), true, false),
        ]);
        assert_eq!(resolve_gpu_target(&uma_and_dgpu, "").unwrap().luid.LowPart, 22);

        let igpu_only = build_sorted_gpu_adapters(vec![
            mk(0x8086, 0x9A49, "Intel(R) Iris(R) Xe Graphics", 30, 128, 6, Some(0), false, true),
        ]);
        assert_eq!(resolve_gpu_target(&igpu_only, "").unwrap().luid.LowPart, 30);

        let dual_same = build_sorted_gpu_adapters([
            mk(0x10DE, 0x2684, "NVIDIA GeForce RTX 4090", 40, 24576, 12, Some(0), true, false),
            mk(0x10DE, 0x2684, "NVIDIA GeForce RTX 4090", 41, 24576, 12, Some(1), true, false),
        ]);
        assert_eq!(dual_same[0].name, "NVIDIA GeForce RTX 4090 (1)");
        assert_eq!(dual_same[1].name, "NVIDIA GeForce RTX 4090 (2)");
        assert_ne!(dual_same[0].id, dual_same[1].id);

        let pre_numbered = build_sorted_gpu_adapters([
            mk(0x10DE, 0x2684, "GPU", 50, 8192, 8, Some(0), true, false),
            mk(0x10DE, 0x2684, "GPU (1)", 51, 8192, 8, Some(1), true, false),
            mk(0x10DE, 0x2684, "GPU", 52, 8192, 8, Some(2), true, false),
        ]);
        let pre_numbered_names: Vec<&str> = pre_numbered.iter().map(|g| g.name.as_str()).collect();
        assert_eq!(pre_numbered_names, vec!["GPU (2)", "GPU (1)", "GPU (3)"]);

        let igpu_id = hybrid[1].id.clone();
        assert_eq!(resolve_gpu_target(&hybrid, &igpu_id).unwrap().luid.LowPart, 10);
        assert_eq!(
            resolve_gpu_target(&hybrid, "dead:beef:00000000:00#0")
                .unwrap()
                .luid
                .LowPart,
            20
        );

        let choices = format_gpu_dropdown_choices(&hybrid);
        assert_eq!(choices.len(), 3);
        assert_eq!(choices[0], (String::new(), GPU_AUTO_LABEL.to_string()));
        assert_eq!(choices[1].1, "NVIDIA GeForce RTX 4060 Laptop GPU");
        assert_eq!(choices[2].1, "Intel(R) Iris(R) Xe Graphics");
    }

    #[test]
    fn gpu_valid_mask_prevents_false_100_percent_spike_and_clamps_node_count() {
        let mut prev = [0i64; 64];
        let mut cur = [0i64; 64];
        // 模擬節點 0 上拍查詢失敗寫 0（valid_mask 未置位），節點 1 兩拍皆有效且負載為 25%
        prev[0] = 0;
        prev[1] = 1_000_000_000;
        cur[0] = 9_999_999_999; // 若未靠 valid_mask 過濾會造成假 100% 尖峰
        cur[1] = 1_002_500_000; // delta = 2_500_000 / 10_000_000 = 25%
        let util = compute_gpu_utilization(&prev, 0b10, &cur, 0b11, 2, 10_000_000.0)
            .expect("node 1 is valid in both ticks");
        assert!((util - 25.0).abs() < 0.01, "expected 25%, got {util}");

        // 兩拍無任何共同有效節點時應回 None，不可誤寫 0% 或 100%
        assert!(compute_gpu_utilization(&prev, 0b01, &cur, 0b10, 2, 10_000_000.0).is_none());

        // WDDM 節點數上限放寬至 512 並安全夾限於 64
        assert_eq!(clamp_wddm_node_count(0), None);
        assert_eq!(clamp_wddm_node_count(16), Some(16));
        assert_eq!(clamp_wddm_node_count(128), Some(64));
        assert_eq!(clamp_wddm_node_count(512), Some(64));
        assert_eq!(clamp_wddm_node_count(513), None);
    }

    #[test]
    fn compute_widget_hit_rects_produces_disjoint_zones_for_active_widgets() {
        let mut cfg = AppConfig::default();
        let w = WeatherData::default();
        let c = ClipboardSnapshot::default();
        let cal = CalendarSnapshot::default();
        cfg.set_widget_enabled(WidgetKind::Resource, true);
        cfg.set_widget_enabled(WidgetKind::Network, true);
        cfg.set_widget_enabled(WidgetKind::Weather, true);
        cfg.set_widget_enabled(WidgetKind::Clipboard, true);
        cfg.set_widget_enabled(WidgetKind::Battery, true);
        cfg.set_widget_enabled(WidgetKind::Calendar, true);
        cfg.set_widget_enabled(WidgetKind::Clock, true);
        cfg.set_widget_enabled(WidgetKind::AiQuota, true);
        cfg.set_widget_enabled(WidgetKind::FileRelay, true);

        let mut anim = WidgetAnimator::new(&cfg, 290.0, 0.34);
        let (frame, _) = anim.update(&cfg, &w, &c, &cal, false, false, 0.016, false);
        let pill = Rect { x: 100.0, y: 10.0, w: 800.0, h: 28.0 };
        let hits = compute_widget_hit_rects(frame, pill, false);

        for (_, r) in hits {
            assert!(r.w > 20.0);
            assert_eq!(r.y, pill.y);
            assert_eq!(r.h, pill.h);
            assert!(r.x >= pill.x);
            assert!(r.x + r.w <= pill.x + pill.w + 1.0);
        }
        let r0 = hits[0].1;
        let r1 = hits[1].1;
        let r2 = hits[2].1;
        assert!(r0.x + r0.w <= r1.x + 0.1);
        assert!(r1.x + r1.w <= r2.x + 0.1);
    }

    #[test]
    fn formats_cumulative_bytes_and_expanded_style_defaults_round_trip() {
        assert_eq!(format_bytes_total(512), "512 B");
        assert_eq!(format_bytes_total(12 * 1024), "12.0 KB");
        assert_eq!(format_bytes_total(15 * 1024 * 1024), "15.0 MB");
        assert_eq!(format_bytes_total(2_500_000_000), "2.33 GB");

        let mut cfg = AppConfig::default();
        cfg.resource_expanded_style = ResourceExpandedStyle::CoreWave;
        cfg.network_expanded_style = NetworkExpandedStyle::DualCards;
        cfg.weather_expanded_style = crate::weather::WeatherExpandedStyle::Detailed;
        let json = serde_json::to_string(&cfg).expect("serialize config");
        let parsed: AppConfig = serde_json::from_str(&json).expect("deserialize config");
        assert_eq!(parsed.resource_expanded_style, ResourceExpandedStyle::CoreWave);
        assert_eq!(parsed.network_expanded_style, NetworkExpandedStyle::DualCards);
        assert_eq!(
            parsed.weather_expanded_style,
            crate::weather::WeatherExpandedStyle::Detailed
        );
    }

    #[test]
    fn clock_uiux_interactive_and_visual_audit() {
        use crate::clock::{AlarmItem, ClockCompactAccent, ClockTab, PomodoroPhase, StopwatchLap, TimerMode};
        use windows::Win32::Graphics::Direct2D::{
            D2D1_BITMAP_OPTIONS_CANNOT_DRAW, D2D1_BITMAP_OPTIONS_CPU_READ, D2D1_BITMAP_PROPERTIES1,
            D2D1_MAP_OPTIONS_READ,
        };
        use windows::Win32::Graphics::Direct2D::Common::{D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_PIXEL_FORMAT};
        use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;

        let gpu = GpuContext::new().expect("gpu");
        let dpi = 144.0f32;
        let scale = dpi / 96.0;
        let dc = gpu.create_device_context(dpi).expect("dc");
        let brush = unsafe { dc.CreateSolidColorBrush(&rgba(1.0, 1.0, 1.0, 1.0), None) }.expect("brush");
        let wr = WidgetRenderer::new(&gpu, &dc).expect("wr");

        let mut cfg = AppConfig::default();
        cfg.set_widget_enabled(WidgetKind::Clock, true);
        cfg.clock_world_cities = vec![
            "tokyo".into(),
            "london".into(),
            "new_york".into(),
            "sydney".into(),
        ];
        cfg.clock_alarms = vec![
            AlarmItem { id: 1, hour: 7, minute: 30, enabled: true, repeat_mask: 0x1F, label: "起床".into(), ringtone: Some(AlarmRingtone::Radar) },
            AlarmItem { id: 2, hour: 14, minute: 0, enabled: false, repeat_mask: 0, label: "会议".into(), ringtone: None },
            AlarmItem { id: 3, hour: 22, minute: 30, enabled: true, repeat_mask: 0x7F, label: "休息".into(), ringtone: Some(AlarmRingtone::Harp) },
        ];

        let mut svc = crate::clock::ClockService::new();
        svc.poll(&cfg.clock_world_cities, &cfg.clock_default_city, &cfg.clock_alarms, cfg.clock_style, 25, 5, 15, true, false, true, ClockTab::WorldClock);
        let mut snap = WidgetSnapshot::default();
        snap.clock = svc.snapshot().clone();
        snap.clock.stopwatch_running = true;
        snap.clock.stopwatch_elapsed_ms = 83_450;
        snap.clock.stopwatch_laps = vec![
            StopwatchLap { index: 4, split_ms: 19_210, total_ms: 83_450 },
            StopwatchLap { index: 3, split_ms: 14_080, total_ms: 64_240 },
            StopwatchLap { index: 2, split_ms: 28_640, total_ms: 50_160 },
            StopwatchLap { index: 1, split_ms: 21_520, total_ms: 21_520 },
        ];
        snap.clock.stopwatch_fastest_idx = Some(3);
        snap.clock.stopwatch_slowest_idx = Some(2);

        let pill = Rect { x: 10.0, y: 10.0, w: 385.0, h: 174.0 };
        let gear_safe = Rect { x: pill.x + pill.w - 40.0, y: pill.y + 8.0, w: 32.0, h: 32.0 };
        let canvas_w = 405.0f32;
        let canvas_h = 194.0f32;
        let px_w = (canvas_w * scale).round() as u32;
        let px_h = (canvas_h * scale).round() as u32;
        let target_bmp = gpu.create_offscreen_bitmap(&dc, px_w, px_h, dpi).expect("target bmp");
        let cpu_props = D2D1_BITMAP_PROPERTIES1 {
            pixelFormat: D2D1_PIXEL_FORMAT {
                format: DXGI_FORMAT_B8G8R8A8_UNORM,
                alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
            },
            dpiX: dpi,
            dpiY: dpi,
            bitmapOptions: D2D1_BITMAP_OPTIONS_CPU_READ | D2D1_BITMAP_OPTIONS_CANNOT_DRAW,
            colorContext: std::mem::ManuallyDrop::new(None),
        };
        let cpu_bmp = unsafe {
            dc.CreateBitmap(
                windows::Win32::Graphics::Direct2D::Common::D2D_SIZE_U { width: px_w, height: px_h },
                None,
                0,
                &cpu_props,
            )
        }
        .expect("cpu bmp");

        let dump_dir = std::env::var("WACISLAND_UIUX_DUMP").ok();
        if let Some(ref dir) = dump_dir {
            let _ = std::fs::create_dir_all(dir);
        }

        let editor = ClockAlarmEditor {
            editing_id: Some(1),
            hour: 7,
            minute: 30,
            repeat_mask: 0x1F,
            label: "起床".into(),
            ringtone: Some(AlarmRingtone::Radar),
        };

        struct Case<'a> {
            name: &'a str,
            dark: bool,
            tab: ClockTab,
            city_picker: bool,
            editor: Option<&'a ClockAlarmEditor>,
            timer_mode: TimerMode,
            pomo_phase: PomodoroPhase,
            ringing: bool,
        }

        let cases = [
            Case { name: "01_world_dark", dark: true, tab: ClockTab::WorldClock, city_picker: false, editor: None, timer_mode: TimerMode::Countdown, pomo_phase: PomodoroPhase::Focus, ringing: false },
            Case { name: "02_world_picker_dark", dark: true, tab: ClockTab::WorldClock, city_picker: true, editor: None, timer_mode: TimerMode::Countdown, pomo_phase: PomodoroPhase::Focus, ringing: false },
            Case { name: "03_alarm_list_dark", dark: true, tab: ClockTab::Alarm, city_picker: false, editor: None, timer_mode: TimerMode::Countdown, pomo_phase: PomodoroPhase::Focus, ringing: false },
            Case { name: "04_alarm_editor_dark", dark: true, tab: ClockTab::Alarm, city_picker: false, editor: Some(&editor), timer_mode: TimerMode::Countdown, pomo_phase: PomodoroPhase::Focus, ringing: false },
            Case { name: "05_stopwatch_dark", dark: true, tab: ClockTab::Stopwatch, city_picker: false, editor: None, timer_mode: TimerMode::Countdown, pomo_phase: PomodoroPhase::Focus, ringing: false },
            Case { name: "06_timer_countdown_dark", dark: true, tab: ClockTab::Timer, city_picker: false, editor: None, timer_mode: TimerMode::Countdown, pomo_phase: PomodoroPhase::Focus, ringing: false },
            Case { name: "07_timer_pomodoro_dark", dark: true, tab: ClockTab::Timer, city_picker: false, editor: None, timer_mode: TimerMode::Pomodoro, pomo_phase: PomodoroPhase::Focus, ringing: false },
            Case { name: "08_ringing_light", dark: false, tab: ClockTab::Alarm, city_picker: false, editor: None, timer_mode: TimerMode::Countdown, pomo_phase: PomodoroPhase::Focus, ringing: true },
        ];

        for narrow_pill in [pill, Rect { x: 10.0, y: 10.0, w: 360.0, h: 174.0 }] {
            let narrow_gear = Rect { x: narrow_pill.x + narrow_pill.w - 40.0, y: narrow_pill.y + 8.0, w: 32.0, h: 32.0 };
            for (tab, picker, ed_opt) in [
                (ClockTab::WorldClock, false, None),
                (ClockTab::WorldClock, true, None),
                (ClockTab::Alarm, false, None),
                (ClockTab::Alarm, false, Some(&editor)),
                (ClockTab::Stopwatch, false, None),
                (ClockTab::Timer, false, None),
            ] {
                let mut lay = ClockCardLayout::default();
                let mut s_hr = snap.clone();
                s_hr.clock.timer_total_ms = 5400 * 1000;
                s_hr.clock.timer_remaining_ms = 5399 * 1000;
                unsafe {
                    dc.SetTarget(&target_bmp);
                    dc.BeginDraw();
                    dc.Clear(Some(&rgba(0.92, 0.94, 0.96, 1.0)));
                }
                wr.draw_expanded_clock(&dc, &brush, &cfg, &s_hr.clock, narrow_pill, false, 1.0, tab, 0, picker, WorldRegion::All, ed_opt, ClockHit::None, &mut lay);
                unsafe { dc.EndDraw(None, None).expect("EndDraw narrow"); }
                for &(hit, r) in &lay.zones {
                    assert!(r.x >= narrow_pill.x + 12.0 - 0.5 && r.x + r.w <= narrow_pill.x + narrow_pill.w - 12.0 + 0.5, "narrow {:?} out of X bounds: {:?}", hit, r);
                    assert!(r.y >= narrow_pill.y + 10.0 && r.y + r.h <= narrow_pill.y + narrow_pill.h - 10.0, "narrow {:?} out of Y bounds: {:?}", hit, r);
                    let og = !(r.x + r.w <= narrow_gear.x || r.x >= narrow_gear.x + narrow_gear.w || r.y + r.h <= narrow_gear.y || r.y >= narrow_gear.y + narrow_gear.h);
                    assert!(!og, "narrow {:?} collides with gear!", hit);
                }
            }
        }

        let mut wr_mut = WidgetRenderer::new(&gpu, &dc).expect("wr_mut");
        for (accent, text, sec_txt, dual_sw, prog) in [
            (ClockCompactAccent::Neutral, "北京 14:35", "", "", None),
            (ClockCompactAccent::Neutral, "东京 15:35", "纽约 01:35", "", None),
            (ClockCompactAccent::Focus, "24:59", "", "", Some(0.96)),
            (ClockCompactAccent::Focus, "24:59", "", "01:23.4", Some(0.96)),
            (ClockCompactAccent::Stopwatch, "01:23.4", "", "", None),
            (ClockCompactAccent::Ringing, "起床", "", "", None),
        ] {
            let mut s_c = snap.clone();
            s_c.clock.compact_accent = accent;
            s_c.clock.compact_text = text.into();
            s_c.clock.compact_secondary = sec_txt.into();
            s_c.clock.compact_dual_sw = dual_sw.into();
            s_c.clock.compact_progress = prog;
            let cw = wr_mut.measure_compact_widths(&cfg, &s_c)[WidgetKind::Clock.index()];
            let expected_min = wr_mut.measure_text_width(text, &wr_mut.fmt_single_lead, 180.0) + 4.0;
            assert!(cw >= expected_min, "compact clock width {cw} too small for '{text}' ({expected_min})");
        }

        for c in &cases {
            cfg.theme_mode = if c.dark { crate::config::ThemeMode::Dark } else { crate::config::ThemeMode::Light };
            let mut s = snap.clone();
            s.clock.timer_mode = c.timer_mode;
            s.clock.pomo_phase = c.pomo_phase;
            s.clock.pomo_cycle_pos = 2;
            s.clock.pomo_completed_today = 3;
            s.clock.timer_total_ms = if c.timer_mode == TimerMode::Pomodoro { 25 * 60 * 1000 } else { 5 * 60 * 1000 };
            s.clock.timer_remaining_ms = if c.timer_mode == TimerMode::Pomodoro { 17 * 60 * 1000 + 42 * 1000 } else { 3 * 60 * 1000 + 18 * 1000 };
            s.clock.timer_running = c.timer_mode == TimerMode::Pomodoro;
            if c.ringing {
                s.clock.ringing_title = Some("起床".into());
                s.clock.ringing_detail = Some("07:30 响铃中".into());
                s.clock.ringing_can_snooze = true;
                s.clock.ringing_pulse = 0.7;
                s.clock.compact_accent = ClockCompactAccent::Ringing;
            }

            let mut layout = ClockCardLayout::default();
            unsafe {
                dc.SetTarget(&target_bmp);
                dc.BeginDraw();
                let bg_outer = if c.dark { rgba(0.06, 0.06, 0.08, 1.0) } else { rgba(0.88, 0.90, 0.93, 1.0) };
                dc.Clear(Some(&bg_outer));
                let pill_bg = if c.dark { rgba(0.11, 0.12, 0.14, 0.98) } else { rgba(0.97, 0.98, 0.99, 0.98) };
                brush.SetColor(&pill_bg);
                dc.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: pill.d2d(), radiusX: 28.0, radiusY: 28.0 }, &brush);
            }
            wr.draw_expanded_clock(
                &dc,
                &brush,
                &cfg,
                &s.clock,
                pill,
                c.dark,
                1.0,
                c.tab,
                0,
                c.city_picker,
                WorldRegion::All,
                c.editor,
                ClockHit::None,
                &mut layout,
            );
            unsafe {
                let g_bg = if c.dark { rgba(1.0, 1.0, 1.0, 0.12) } else { rgba(0.0, 0.0, 0.0, 0.09) };
                brush.SetColor(&g_bg);
                dc.FillEllipse(
                    &D2D1_ELLIPSE {
                        point: D2D_POINT_2F { x: pill.x + pill.w - 24.0, y: pill.y + 24.0 },
                        radiusX: 12.0,
                        radiusY: 12.0,
                    },
                    &brush,
                );
                dc.EndDraw(None, None).expect("EndDraw");
            }

            assert!(!layout.zones.is_empty(), "{}: must have interactive hit zones", c.name);
            for &(hit, r) in &layout.zones {
                assert!(r.x >= pill.x + 12.0 - 0.5, "{}: {:?} violates left margin ({:.1})", c.name, hit, r.x);
                assert!(r.x + r.w <= pill.x + pill.w - 12.0 + 0.5, "{}: {:?} violates right margin ({:.1})", c.name, hit, r.x + r.w);
                assert!(r.y >= pill.y + 10.0, "{}: {:?} violates top margin ({:.1})", c.name, hit, r.y);
                assert!(r.y + r.h <= pill.y + pill.h - 10.0, "{}: {:?} violates bottom margin ({:.1})", c.name, hit, r.y + r.h);
                assert!(r.w >= 18.0 && r.h >= 18.0, "{}: {:?} too small ({:.1}x{:.1})", c.name, hit, r.w, r.h);
                let overlaps_gear = !(r.x + r.w <= gear_safe.x || r.x >= gear_safe.x + gear_safe.w || r.y + r.h <= gear_safe.y || r.y >= gear_safe.y + gear_safe.h);
                assert!(!overlaps_gear, "{}: {:?} collides with Settings Gear safe area! rect={:?}", c.name, hit, r);
                let center_hit = layout.hit_test(r.x + r.w * 0.5, r.y + r.h * 0.5);
                assert_eq!(center_hit, hit, "{}: center click mismatch for {:?}", c.name, hit);
            }

            if let Some(ref dir) = dump_dir {
                unsafe {
                    cpu_bmp.CopyFromBitmap(None, &target_bmp, None).expect("CopyFromBitmap");
                    let mapped = cpu_bmp.Map(D2D1_MAP_OPTIONS_READ).expect("Map");
                    let mut raw = Vec::with_capacity((px_w * px_h * 4) as usize);
                    for row in 0..px_h {
                        let ptr = mapped.bits.add((row * mapped.pitch) as usize);
                        raw.extend_from_slice(std::slice::from_raw_parts(ptr, (px_w * 4) as usize));
                    }
                    let _ = cpu_bmp.Unmap();
                    let path = format!("{}/{}_{}x{}.bgra", dir, c.name, px_w, px_h);
                    std::fs::write(path, raw).expect("write bgra");
                }
            }
        }
    }

    #[test]
    fn hide_widgets_during_media_respects_kept_widgets() {
        let mut cfg = AppConfig::default();
        cfg.set_widget_enabled(WidgetKind::Resource, true);
        cfg.set_widget_enabled(WidgetKind::Weather, true);
        cfg.set_widget_enabled(WidgetKind::Clock, true);
        cfg.hide_widgets_during_media = true;

        // Idle (not playing): all 3 remain visible.
        let idle: Vec<WidgetKind> = visible_widgets_for_media(&cfg, false)
            .into_iter()
            .flatten()
            .collect();
        assert_eq!(idle.len(), 3);

        // Playing with empty kept list: all hidden.
        assert!(!has_any_visible_widget_for_media(&cfg, true));

        // Keep Clock during media playback.
        cfg.media_kept_widgets.push(WidgetKind::Clock);
        let playing: Vec<WidgetKind> = visible_widgets_for_media(&cfg, true)
            .into_iter()
            .flatten()
            .collect();
        assert_eq!(playing, vec![WidgetKind::Clock]);
    }
}
