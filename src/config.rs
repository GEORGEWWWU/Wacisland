use serde::{Deserialize, Deserializer, Serialize};
use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::io::Write;
use std::path::PathBuf;

use crate::ai_monitor::{AiCompactStyle, AiExpandedStyle};
use crate::battery::{BatteryExpandedStyle, BatteryWidgetStyle};
use crate::calendar::LocalScheduleItem;
use crate::clipboard::{ClipboardExpandedStyle, ClipboardWidgetStyle};
use crate::alarm_audio::{ALARM_VOLUME_DEFAULT, ALARM_VOLUME_MAX, ALARM_VOLUME_MIN};
use crate::clock::{default_world_cities, AlarmItem, AlarmRingtone, ClockWidgetStyle};
use crate::file_relay::FileRelayCompactStyle;
use crate::logger;
use crate::weather::{
    WeatherExpandedStyle, WeatherExtraMetric, WeatherPrimaryLayout, WeatherProvider,
};
use crate::widgets::{
    NetworkExpandedStyle, NetworkWidgetStyle, ResourceExpandedStyle, ResourceWidgetStyle,
    WidgetKind,
};

pub const MAX_SPRING_BOUNCE: u32 = 40;
pub const ACRYLIC_BLUR_MIN: f32 = 4.0;
pub const ACRYLIC_BLUR_MAX: f32 = 36.0;
pub const ACRYLIC_TINT_OPACITY_MIN: f32 = 0.35;
pub const ACRYLIC_TINT_OPACITY_MAX: f32 = 0.96;
pub const ACRYLIC_BORDER_OPACITY_STEP: u32 = 10;
pub const LIQUID_GLASS_BG_OPACITY_MIN: f32 = 0.0;
pub const LIQUID_GLASS_BG_OPACITY_MAX: f32 = 0.80;
pub const LIQUID_GLASS_BG_OPACITY_DEFAULT: f32 = 0.15;
pub const LIQUID_GLASS_SPECULAR_MIN: f32 = 0.05;
pub const LIQUID_GLASS_SPECULAR_MAX: f32 = 1.0;
pub const LIQUID_GLASS_SPECULAR_DEFAULT: f32 = 0.70;
pub const LIQUID_GLASS_REFRACTION_MIN: f32 = 0.05;
pub const LIQUID_GLASS_REFRACTION_MAX: f32 = 1.0;
pub const LIQUID_GLASS_REFRACTION_DEFAULT: f32 = 0.80;
pub const LIQUID_GLASS_MAGNIFY_MIN: f32 = 1.00;
pub const LIQUID_GLASS_MAGNIFY_MAX: f32 = 1.50;
pub const LIQUID_GLASS_MAGNIFY_DEFAULT: f32 = 1.12;
pub const UI_FONT_SIZE_PX_MIN: u32 = 9;
pub const UI_FONT_SIZE_PX_MAX: u32 = 14;
pub const UI_FONT_SIZE_PX_DEFAULT: u32 = 12;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum GlassMaterial {
    #[serde(alias = "Obsidian")]
    Solid,
    Acrylic,
    LiquidGlass,
}

impl GlassMaterial {
    pub fn label_zh(self) -> &'static str {
        match self {
            Self::Solid => "实体纯色",
            Self::Acrylic => "亚克力磨砂",
            Self::LiquidGlass => "液态玻璃",
        }
    }

    pub fn subtitle_zh(self) -> &'static str {
        match self {
            Self::Solid => "简洁纯色，极致省电",
            Self::Acrylic => "细腻磨砂，透出桌面背景",
            Self::LiquidGlass => "玻璃折射，灵动高光",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ExpandTrigger {
    Hover,
    Click,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum WidgetExpandMode {
    #[default]
    Expandable,
    PageOnly,
    Disabled,
}

impl WidgetExpandMode {
    pub const ALL: [Self; 3] = [Self::Expandable, Self::PageOnly, Self::Disabled];

    pub fn label_zh(self) -> &'static str {
        match self {
            Self::Expandable => "可展开",
            Self::PageOnly => "仅翻页",
            Self::Disabled => "不交互",
        }
    }
}

fn deserialize_widget_expand_mode<'de, D>(deserializer: D) -> Result<WidgetExpandMode, D::Error>
where
    D: serde::Deserializer<'de>,
{
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Raw {
        Mode(WidgetExpandMode),
        LegacyBool(bool),
    }
    match Raw::deserialize(deserializer)? {
        Raw::Mode(m) => Ok(m),
        Raw::LegacyBool(true) => Ok(WidgetExpandMode::Expandable),
        Raw::LegacyBool(false) => Ok(WidgetExpandMode::Disabled),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum CollapseTrigger {
    Leave,
    ClickOutside,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum IdleContent {
    Time,
    Blank,
    Xiaoyu,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum AutoHideAction {
    SwitchToIdle,
    HideWhenPaused,
    HideWithoutMedia,
}

impl AutoHideAction {
    pub fn keeps_idle(self) -> bool {
        self == Self::SwitchToIdle
    }

    pub fn allows_media_visibility(self, has_session: bool, is_playing: bool) -> bool {
        match self {
            Self::SwitchToIdle => true,
            Self::HideWhenPaused => has_session && is_playing,
            Self::HideWithoutMedia => has_session,
        }
    }
}

fn deserialize_auto_hide_action<'de, D>(deserializer: D) -> Result<AutoHideAction, D::Error>
where
    D: Deserializer<'de>,
{
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Value {
        Action(AutoHideAction),
        Legacy(bool),
    }
    Ok(match Value::deserialize(deserializer)? {
        Value::Action(action) => action,
        Value::Legacy(true) => AutoHideAction::SwitchToIdle,
        Value::Legacy(false) => AutoHideAction::HideWithoutMedia,
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum FullscreenBehavior { Off, GameMode, HideAll }

fn deserialize_fullscreen_behavior<'de, D: Deserializer<'de>>(d: D) -> Result<FullscreenBehavior, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Value { Behavior(FullscreenBehavior), Legacy(bool) }
    Ok(match Value::deserialize(d)? { Value::Behavior(b) => b, Value::Legacy(true) => FullscreenBehavior::HideAll, Value::Legacy(false) => FullscreenBehavior::Off })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ThemeMode {
    Auto,
    Dark,
    Light,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ToastSound {
    Telegram,
    Crisp,
    Gentle,
    Mute,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum UpdateChannel {
    #[default]
    Stable,
    Beta,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum IslandPosition {
    Top,
    Bottom,
    Left,
    Right,
}

impl IslandPosition {
    pub const OPTIONS: [Self; 4] = [Self::Top, Self::Bottom, Self::Left, Self::Right];

    pub fn is_side(self) -> bool {
        matches!(self, Self::Left | Self::Right)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum SideIdleContent {
    Xiaoyu,
    Blank,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum IdleTimeStyle {
    MonthDayCn,
    MonthDayCnSeconds,
    YearMonthDaySlash,
    MonthDaySlash,
    YearMonthDayDash,
    MonthDayWeek,
    TimeOnly,
    TimeSecondsOnly,
}

impl IdleTimeStyle {
    pub fn shows_seconds(self) -> bool {
        matches!(self, Self::MonthDayCnSeconds | Self::TimeSecondsOnly)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum LyricSourceMode {
    Auto,
    Manual,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum LyricSource {
    QqMusic,
    Netease,
    LrcLib,
    Kugou,
    Kuwo,
    Bridge,
}

impl LyricSource {
    pub fn label_zh(self) -> &'static str {
        match self {
            Self::QqMusic => "QQ 音乐",
            Self::Netease => "网易云音乐",
            Self::LrcLib => "LRCLIB",
            Self::Kugou => "酷狗音乐",
            Self::Kuwo => "酷我音乐",
            Self::Bridge => "网页歌词",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum LyricTransition {
    SlideBlur,
    Slide,
    Blur,
    SlideWave,
    SlideWaveBlur,
    SlideWaveScale,
    LineCarousel,
}

fn deserialize_smtc_manual_source_ids<'de, D>(deserializer: D) -> Result<Vec<String>, D::Error>
where
    D: Deserializer<'de>,
{
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Sources {
        List(Vec<String>),
        Single(String),
    }

    let ids = match Sources::deserialize(deserializer)? {
        Sources::List(list) => list,
        Sources::Single(single) if single.trim().is_empty() => Vec::new(),
        Sources::Single(single) => vec![single],
    };
    Ok(ids
        .into_iter()
        .map(|id| id.trim().to_string())
        .filter(|id| !id.is_empty())
        .collect())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum AppLanguage {
    #[default]
    Auto,
    ZhCn,
    ZhTw,
    EnUs,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct AppConfig {
    pub language: AppLanguage,
    pub material: GlassMaterial,
    pub ui_font_family: String,
    pub ui_font_size_px: u32,
    pub seasonal_decor: bool,
    pub performance_mode: bool,
    pub blur_strength: f32,
    pub glass_opacity: f32,
    pub acrylic_border: bool,
    pub acrylic_border_opacity_percent: u32,
    pub solid_border: bool,
    pub solid_border_opacity_percent: u32,
    pub liquid_glass_bg_enabled: bool,
    pub liquid_glass_bg_opacity: f32,
    pub liquid_glass_specular_enabled: bool,
    pub liquid_glass_specular_strength: f32,
    pub liquid_glass_refraction_enabled: bool,
    pub liquid_glass_refraction_strength: f32,
    pub liquid_glass_magnify_enabled: bool,
    pub liquid_glass_magnify_scale: f32,
    pub solid_opacity: f32,
    pub accent_from_cover: bool,
    pub transition_blur: bool,
    pub island_position: IslandPosition,
    pub target_monitor_id: String,
    pub top_offset: f32,
    pub bottom_offset: f32,
    pub expanded_width: f32,
    pub auto_scale: bool,
    pub manual_scale_percent: u32,
    pub expand_trigger: ExpandTrigger,
    pub collapse_trigger: CollapseTrigger,
    pub expand_delay_ms: u32,
    pub collapse_delay_ms: u32,
    pub mouse_passthrough: bool,
    pub hotkey_toggle_visible: String,
    pub hotkey_toggle_expand: String,
    pub widget_expand_enabled: bool,
    pub idle_content: IdleContent,
    pub side_idle_content: SideIdleContent,
    pub use_24h_time: bool,
    pub idle_time_style: IdleTimeStyle,
    pub show_compact_title: bool,
    #[serde(alias = "show_when_idle", deserialize_with = "deserialize_auto_hide_action")]
    pub auto_hide_action: AutoHideAction,
    pub show_visualizer: bool,
    pub hide_widgets_during_media: bool,
    pub media_kept_widgets: Vec<WidgetKind>,
    pub smtc_auto_select: bool,
    #[serde(
        alias = "smtc_manual_source_id",
        deserialize_with = "deserialize_smtc_manual_source_ids"
    )]
    pub smtc_manual_source_ids: Vec<String>,
    pub spring_stiffness: f32,
    pub spring_bounce: u32,
    pub theme_mode: ThemeMode,
    pub hidden: bool,
    #[serde(alias = "hide_in_fullscreen", deserialize_with = "deserialize_fullscreen_behavior")]
    pub fullscreen_behavior: FullscreenBehavior,
    pub game_mode_processes: String,
    pub hide_from_capture: bool,
    pub auto_check_updates: bool,
    pub update_channel: UpdateChannel,
    pub toast_enabled: bool,
    pub toast_comet_border: bool,
    pub toast_sound: ToastSound,
    pub toast_volume_percent: u32,
    pub lyrics_enabled: bool,
    pub word_by_word_lyrics: bool,
    pub dual_line_lyrics: bool,
    pub lyrics_offset_secs: f32,
    pub lyrics_source_mode: LyricSourceMode,
    pub lyrics_manual_source: LyricSource,
    pub lyric_transition: LyricTransition,
    pub lyric_transition_fallback: LyricTransition,
    pub browser_lyrics_auto_align: bool,
    pub browser_uia_url_probe: bool,
    pub browser_bridge_enabled: bool,
    pub browser_bridge_port: u16,
    pub browser_bridge_token: String,
    pub widget_order: Vec<WidgetKind>,
    pub sidebar_order: Vec<WidgetKind>,
    pub resource_widget_enabled: bool,
    #[serde(
        alias = "resource_expand_enabled",
        deserialize_with = "deserialize_widget_expand_mode"
    )]
    pub resource_expand_mode: WidgetExpandMode,
    pub resource_show_cpu: bool,
    pub resource_show_gpu: bool,
    pub resource_gpu_id: String,
    pub resource_show_ram: bool,
    pub resource_style: ResourceWidgetStyle,
    pub resource_expanded_style: ResourceExpandedStyle,
    pub network_widget_enabled: bool,
    #[serde(
        alias = "network_expand_enabled",
        deserialize_with = "deserialize_widget_expand_mode"
    )]
    pub network_expand_mode: WidgetExpandMode,
    pub network_show_download: bool,
    pub network_show_upload: bool,
    pub network_style: NetworkWidgetStyle,
    pub network_expanded_style: NetworkExpandedStyle,
    pub weather_widget_enabled: bool,
    #[serde(
        alias = "weather_expand_enabled",
        deserialize_with = "deserialize_widget_expand_mode"
    )]
    pub weather_expand_mode: WidgetExpandMode,
    pub weather_provider: WeatherProvider,
    pub weather_auto_location: bool,
    pub weather_city_name: String,
    pub weather_city_lat: f64,
    pub weather_city_lon: f64,
    pub weather_city_id: String,
    pub weather_qweather_host: String,
    pub weather_qweather_key: String,
    pub weather_owm_key: String,
    pub weather_primary_layout: WeatherPrimaryLayout,
    pub weather_extra_metric: WeatherExtraMetric,
    pub weather_expanded_style: WeatherExpandedStyle,
    pub clipboard_widget_enabled: bool,
    #[serde(deserialize_with = "deserialize_widget_expand_mode")]
    pub clipboard_expand_mode: WidgetExpandMode,
    pub clipboard_style: ClipboardWidgetStyle,
    pub clipboard_expanded_style: ClipboardExpandedStyle,
    pub clipboard_max_items: u32,
    pub clipboard_pinned: Vec<String>,
    pub clipboard_auto_paste: bool,
    pub battery_widget_enabled: bool,
    #[serde(deserialize_with = "deserialize_widget_expand_mode")]
    pub battery_expand_mode: WidgetExpandMode,
    pub battery_style: BatteryWidgetStyle,
    pub battery_expanded_style: BatteryExpandedStyle,
    pub calendar_widget_enabled: bool,
    #[serde(deserialize_with = "deserialize_widget_expand_mode")]
    pub calendar_expand_mode: WidgetExpandMode,
    #[serde(default)]
    pub calendar_ics_url: String,
    #[serde(default)]
    pub calendar_schedules: Vec<LocalScheduleItem>,
    pub clock_widget_enabled: bool,
    #[serde(deserialize_with = "deserialize_widget_expand_mode")]
    pub clock_expand_mode: WidgetExpandMode,
    pub clock_style: ClockWidgetStyle,
    #[serde(default = "default_world_cities")]
    pub clock_world_cities: Vec<String>,
    #[serde(default)]
    pub clock_default_city: String,
    #[serde(default)]
    pub clock_alarms: Vec<AlarmItem>,
    pub clock_alarm_sound: bool,
    #[serde(default)]
    pub clock_alarm_ringtone: AlarmRingtone,
    #[serde(default)]
    pub clock_alarm_custom_path: String,
    #[serde(default = "default_clock_alarm_volume")]
    pub clock_alarm_volume_percent: u32,
    pub clock_pomo_focus_min: u32,
    pub clock_pomo_short_break_min: u32,
    pub clock_pomo_long_break_min: u32,
    pub clock_pomo_auto_next: bool,
    pub ai_quota_widget_enabled: bool,
    #[serde(deserialize_with = "deserialize_widget_expand_mode")]
    pub ai_quota_expand_mode: WidgetExpandMode,
    pub ai_quota_style: AiCompactStyle,
    pub ai_quota_expanded_style: AiExpandedStyle,
    pub ai_quota_refresh_secs: u32,
    pub file_relay_widget_enabled: bool,
    #[serde(deserialize_with = "deserialize_widget_expand_mode")]
    pub file_relay_expand_mode: WidgetExpandMode,
    pub file_relay_style: FileRelayCompactStyle,
    pub file_relay_move_on_drag: bool,
    #[serde(flatten)]
    extra: BTreeMap<String, serde_json::Value>,
}

fn default_clock_alarm_volume() -> u32 {
    ALARM_VOLUME_DEFAULT
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            language: AppLanguage::Auto,
            material: GlassMaterial::Acrylic,
            ui_font_family: String::new(),
            ui_font_size_px: UI_FONT_SIZE_PX_DEFAULT,
            seasonal_decor: true,
            performance_mode: false,
            blur_strength: ACRYLIC_BLUR_MIN,
            glass_opacity: ACRYLIC_TINT_OPACITY_MIN,
            acrylic_border: true,
            acrylic_border_opacity_percent: 30,
            solid_border: false,
            solid_border_opacity_percent: 10,
            liquid_glass_bg_enabled: true,
            liquid_glass_bg_opacity: LIQUID_GLASS_BG_OPACITY_DEFAULT,
            liquid_glass_specular_enabled: true,
            liquid_glass_specular_strength: LIQUID_GLASS_SPECULAR_DEFAULT,
            liquid_glass_refraction_enabled: true,
            liquid_glass_refraction_strength: LIQUID_GLASS_REFRACTION_DEFAULT,
            liquid_glass_magnify_enabled: true,
            liquid_glass_magnify_scale: LIQUID_GLASS_MAGNIFY_DEFAULT,
            solid_opacity: 1.0,
            accent_from_cover: true,
            transition_blur: true,
            island_position: IslandPosition::Top,
            target_monitor_id: String::new(),
            top_offset: 10.0,
            bottom_offset: 10.0,
            expanded_width: 295.0,
            auto_scale: true,
            manual_scale_percent: 100,
            expand_trigger: ExpandTrigger::Hover,
            collapse_trigger: CollapseTrigger::Leave,
            expand_delay_ms: 100,
            collapse_delay_ms: 300,
            mouse_passthrough: false,
            hotkey_toggle_visible: String::new(),
            hotkey_toggle_expand: String::new(),
            widget_expand_enabled: true,
            idle_content: IdleContent::Xiaoyu,
            side_idle_content: SideIdleContent::Xiaoyu,
            use_24h_time: true,
            idle_time_style: IdleTimeStyle::MonthDayCn,
            show_compact_title: true,
            auto_hide_action: AutoHideAction::SwitchToIdle,
            show_visualizer: true,
            hide_widgets_during_media: false,
            media_kept_widgets: Vec::new(),
            smtc_auto_select: true,
            smtc_manual_source_ids: Vec::new(),
            spring_stiffness: 290.0,
            spring_bounce: 34,
            theme_mode: ThemeMode::Auto,
            hidden: false,
            fullscreen_behavior: FullscreenBehavior::Off,
            game_mode_processes: String::new(),
            hide_from_capture: false,
            auto_check_updates: true,
            update_channel: UpdateChannel::Stable,
            toast_enabled: true,
            toast_comet_border: true,
            toast_sound: ToastSound::Telegram,
            toast_volume_percent: 50,
            lyrics_enabled: true,
            word_by_word_lyrics: true,
            dual_line_lyrics: false,
            lyrics_offset_secs: 0.0,
            lyrics_source_mode: LyricSourceMode::Auto,
            lyrics_manual_source: LyricSource::QqMusic,
            lyric_transition: LyricTransition::SlideBlur,
            lyric_transition_fallback: LyricTransition::SlideBlur,
            browser_lyrics_auto_align: true,
            browser_uia_url_probe: false,
            browser_bridge_enabled: false,
            browser_bridge_port: crate::lyrics::browser_bridge::DEFAULT_BRIDGE_PORT,
            browser_bridge_token: String::new(),
            widget_order: Vec::new(),
            sidebar_order: WidgetKind::DEFAULT_SIDEBAR_ORDER.to_vec(),
            resource_widget_enabled: false,
            resource_expand_mode: WidgetExpandMode::Expandable,
            resource_show_cpu: true,
            resource_show_gpu: true,
            resource_gpu_id: String::new(),
            resource_show_ram: true,
            resource_style: ResourceWidgetStyle::Rings,
            resource_expanded_style: ResourceExpandedStyle::TriRings,
            network_widget_enabled: false,
            network_expand_mode: WidgetExpandMode::Expandable,
            network_show_download: true,
            network_show_upload: true,
            network_style: NetworkWidgetStyle::Stacked,
            network_expanded_style: NetworkExpandedStyle::LiveGraph,
            weather_widget_enabled: false,
            weather_expand_mode: WidgetExpandMode::Expandable,
            weather_provider: WeatherProvider::OpenMeteo,
            weather_auto_location: true,
            weather_city_name: String::new(),
            weather_city_lat: 0.0,
            weather_city_lon: 0.0,
            weather_city_id: String::new(),
            weather_qweather_host: "devapi.qweather.com".to_string(),
            weather_qweather_key: String::new(),
            weather_owm_key: String::new(),
            weather_primary_layout: WeatherPrimaryLayout::IconTemp,
            weather_extra_metric: WeatherExtraMetric::None,
            weather_expanded_style: WeatherExpandedStyle::Hourly,
            clipboard_widget_enabled: false,
            clipboard_expand_mode: WidgetExpandMode::Expandable,
            clipboard_style: ClipboardWidgetStyle::MinimalBadge,
            clipboard_expanded_style: ClipboardExpandedStyle::FlatList,
            clipboard_max_items: 20,
            clipboard_pinned: Vec::new(),
            clipboard_auto_paste: false,
            battery_widget_enabled: false,
            battery_expand_mode: WidgetExpandMode::Expandable,
            battery_style: BatteryWidgetStyle::RingPercent,
            battery_expanded_style: BatteryExpandedStyle::QuadRings,
            calendar_widget_enabled: false,
            calendar_expand_mode: WidgetExpandMode::Expandable,
            calendar_ics_url: String::new(),
            calendar_schedules: Vec::new(),
            clock_widget_enabled: false,
            clock_expand_mode: WidgetExpandMode::Expandable,
            clock_style: ClockWidgetStyle::Smart,
            clock_world_cities: default_world_cities(),
            clock_default_city: String::new(),
            clock_alarms: Vec::new(),
            clock_alarm_sound: true,
            clock_alarm_ringtone: AlarmRingtone::Morning,
            clock_alarm_custom_path: String::new(),
            clock_alarm_volume_percent: ALARM_VOLUME_DEFAULT,
            clock_pomo_focus_min: 25,
            clock_pomo_short_break_min: 5,
            clock_pomo_long_break_min: 15,
            clock_pomo_auto_next: true,
            ai_quota_widget_enabled: false,
            ai_quota_expand_mode: WidgetExpandMode::Expandable,
            ai_quota_style: AiCompactStyle::TagDualRing,
            ai_quota_expanded_style: AiExpandedStyle::DetailCards,
            ai_quota_refresh_secs: 60,
            file_relay_widget_enabled: false,
            file_relay_expand_mode: WidgetExpandMode::Expandable,
            file_relay_style: FileRelayCompactStyle::IconCount,
            file_relay_move_on_drag: true,
            extra: BTreeMap::new(),
        }
    }
}

impl AppConfig {
    pub fn widget_expand_mode_for(&self, kind: WidgetKind) -> WidgetExpandMode {
        match kind {
            WidgetKind::Resource => self.resource_expand_mode,
            WidgetKind::Network => self.network_expand_mode,
            WidgetKind::Weather => self.weather_expand_mode,
            WidgetKind::Clipboard => self.clipboard_expand_mode,
            WidgetKind::Battery => self.battery_expand_mode,
            WidgetKind::Calendar => self.calendar_expand_mode,
            WidgetKind::Clock => self.clock_expand_mode,
            WidgetKind::AiQuota => self.ai_quota_expand_mode,
            WidgetKind::FileRelay => self.file_relay_expand_mode,
        }
    }

    pub fn can_direct_expand_widget(&self, kind: WidgetKind) -> bool {
        self.widget_expand_enabled && self.widget_expand_mode_for(kind) == WidgetExpandMode::Expandable
    }

    pub fn can_page_widget(&self, kind: WidgetKind) -> bool {
        self.widget_expand_enabled
            && matches!(
                self.widget_expand_mode_for(kind),
                WidgetExpandMode::Expandable | WidgetExpandMode::PageOnly
            )
    }

    pub fn shows_xiaoyu(&self) -> bool {
        if self.island_position.is_side() {
            self.side_idle_content == SideIdleContent::Xiaoyu
        } else {
            self.idle_content == IdleContent::Xiaoyu
        }
    }

    pub fn seasonal_decor_effective(&self) -> bool {
        self.seasonal_decor && !self.performance_mode
    }

    pub fn effective_lyric_transition(&self) -> LyricTransition {
        if self.performance_mode {
            LyricTransition::Slide
        } else if self.dual_line_lyrics {
            LyricTransition::LineCarousel
        } else if self.lyric_transition == LyricTransition::LineCarousel {
            if self.lyric_transition_fallback == LyricTransition::LineCarousel {
                LyricTransition::SlideBlur
            } else {
                self.lyric_transition_fallback
            }
        } else {
            self.lyric_transition
        }
    }

    pub fn is_dark_effective(&self) -> bool {
        match self.theme_mode {
            ThemeMode::Dark => true,
            ThemeMode::Light => false,
            ThemeMode::Auto => crate::gfx::system_uses_dark_theme(),
        }
    }
    pub fn config_path() -> PathBuf {
        static PATH: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();
        PATH.get_or_init(|| {
            if let Ok(mut exe) = std::env::current_exe() {
                exe.set_file_name("wacisland.json");
                exe
            } else {
                PathBuf::from("wacisland.json")
            }
        }).clone()
    }

    pub fn load() -> Self {
        let path = Self::config_path();
        if let Ok(text) = fs::read_to_string(&path) {
            let clean = text.trim_start_matches('\u{FEFF}');
            match serde_json::from_str::<Self>(clean) {
                Ok(mut cfg) => {
                    cfg.sanitize();
                    logger::info(
                        "CONFIG",
                        &format!(
                            "Loaded config from {:?} (material={:?}, perf_mode={})",
                            path, cfg.material, cfg.performance_mode
                        ),
                    );
                    return cfg;
                }
                Err(err) => {
                    logger::warn("CONFIG", &format!("Config parse failed, using defaults: {}", err));
                }
            }
        }
        let def = Self::default();
        logger::info("CONFIG", "Using default configuration");
        def
    }

    pub fn save(&self) {
        let path = Self::config_path();
        if let Err(err) = self.save_to(&path) {
            logger::error("CONFIG", &format!("Failed to save {:?}: {}", path, err));
        }
    }

    pub fn export_to_path(&self, path: &std::path::Path) -> Result<(), String> {
        self.save_to(path).map_err(|e| e.to_string())
    }

    pub fn import_from_path(path: &std::path::Path) -> Result<Self, String> {
        const MAX_CONFIG_BYTES: u64 = 4 * 1024 * 1024;
        let meta = fs::metadata(path).map_err(|e| format!("无法读取配置文件: {e}"))?;
        if !meta.is_file() {
            return Err("所选路径不是有效文件".to_string());
        }
        if meta.len() > MAX_CONFIG_BYTES {
            return Err("配置文件体积过大（上限 4 MB）".to_string());
        }
        let text = fs::read_to_string(path).map_err(|e| format!("读取配置文件失败: {e}"))?;
        let clean = text.trim_start_matches('\u{FEFF}').trim();
        let val: serde_json::Value =
            serde_json::from_str(clean).map_err(|_| "配置文件不是合法的 JSON 格式".to_string())?;
        if !val.is_object() {
            return Err("配置文件格式无效".to_string());
        }
        let mut cfg: Self =
            serde_json::from_value(val).map_err(|_| "配置文件内容无效或已损坏".to_string())?;
        cfg.sanitize();
        Ok(cfg)
    }

    fn save_to(&self, path: &std::path::Path) -> std::io::Result<()> {
        let text = serde_json::to_string_pretty(self)?;
        let staged = path.with_extension(format!("json-{}.tmp", std::process::id()));
        let result = (|| {
            let mut file = fs::File::create(&staged)?;
            file.write_all(text.as_bytes())?;
            file.sync_all()?;
            drop(file);
            fs::rename(&staged, path)
        })();
        if result.is_err() { let _ = fs::remove_file(&staged); }
        result
    }

    pub fn sanitize(&mut self) {
        self.ui_font_family = self.ui_font_family.trim().to_string();
        self.ui_font_size_px = self
            .ui_font_size_px
            .clamp(UI_FONT_SIZE_PX_MIN, UI_FONT_SIZE_PX_MAX);

        let mut seen_ids = HashSet::new();
        self.smtc_manual_source_ids.retain(|id| {
            let trimmed = id.trim();
            !trimmed.is_empty() && seen_ids.insert(trimmed.to_ascii_lowercase())
        });
        for id in &mut self.smtc_manual_source_ids {
            *id = id.trim().to_string();
        }

        self.blur_strength = self.blur_strength.clamp(ACRYLIC_BLUR_MIN, ACRYLIC_BLUR_MAX);
        self.glass_opacity = self
            .glass_opacity
            .clamp(ACRYLIC_TINT_OPACITY_MIN, ACRYLIC_TINT_OPACITY_MAX);
        let step = ACRYLIC_BORDER_OPACITY_STEP;
        self.acrylic_border_opacity_percent =
            (self.acrylic_border_opacity_percent.min(100) + step / 2) / step * step;
        self.solid_border_opacity_percent =
            (self.solid_border_opacity_percent.min(100) + step / 2) / step * step;
        self.liquid_glass_bg_opacity = if self.liquid_glass_bg_opacity.is_finite() {
            (self
                .liquid_glass_bg_opacity
                .clamp(LIQUID_GLASS_BG_OPACITY_MIN, LIQUID_GLASS_BG_OPACITY_MAX)
                * 100.0)
                .round()
                / 100.0
        } else {
            LIQUID_GLASS_BG_OPACITY_DEFAULT
        };
        self.liquid_glass_specular_strength = if self.liquid_glass_specular_strength.is_finite() {
            (self
                .liquid_glass_specular_strength
                .clamp(LIQUID_GLASS_SPECULAR_MIN, LIQUID_GLASS_SPECULAR_MAX)
                * 100.0)
                .round()
                / 100.0
        } else {
            LIQUID_GLASS_SPECULAR_DEFAULT
        };
        self.liquid_glass_refraction_strength = if self.liquid_glass_refraction_strength.is_finite()
        {
            (self
                .liquid_glass_refraction_strength
                .clamp(LIQUID_GLASS_REFRACTION_MIN, LIQUID_GLASS_REFRACTION_MAX)
                * 100.0)
                .round()
                / 100.0
        } else {
            LIQUID_GLASS_REFRACTION_DEFAULT
        };
        self.liquid_glass_magnify_scale = if self.liquid_glass_magnify_scale.is_finite() {
            (self
                .liquid_glass_magnify_scale
                .clamp(LIQUID_GLASS_MAGNIFY_MIN, LIQUID_GLASS_MAGNIFY_MAX)
                * 100.0)
                .round()
                / 100.0
        } else {
            LIQUID_GLASS_MAGNIFY_DEFAULT
        };
        self.solid_opacity = self.solid_opacity.clamp(0.05, 1.0);
        self.top_offset = self.top_offset.clamp(0.0, 48.0);
        self.bottom_offset = self.bottom_offset.clamp(0.0, 48.0);
        self.expanded_width = self.expanded_width.clamp(280.0, 360.0);
        self.manual_scale_percent = match self.manual_scale_percent {
            100 | 125 | 150 | 175 | 200 | 225 | 250 => self.manual_scale_percent,
            v => {
                let steps = [100u32, 125, 150, 175, 200, 225, 250];
                *steps
                    .iter()
                    .min_by_key(|&&s| s.abs_diff(v))
                    .unwrap_or(&100)
            }
        };
        self.expand_delay_ms = self.expand_delay_ms.min(800);
        self.collapse_delay_ms = self.collapse_delay_ms.min(1500);
        self.spring_stiffness = self.spring_stiffness.clamp(160.0, 460.0);
        self.spring_bounce = self.spring_bounce.min(MAX_SPRING_BOUNCE);
        let offset = if self.lyrics_offset_secs.is_finite() {
            (self.lyrics_offset_secs.clamp(-10.0, 10.0) * 10.0).round() / 10.0
        } else {
            0.0
        };
        self.lyrics_offset_secs = if offset.abs() < 0.05 { 0.0 } else { offset };
        if self.lyrics_manual_source == LyricSource::Bridge {
            self.lyrics_manual_source = LyricSource::QqMusic;
        }
        if self.browser_bridge_port < 1024 {
            self.browser_bridge_port = crate::lyrics::browser_bridge::DEFAULT_BRIDGE_PORT;
        }
        self.browser_bridge_token = self
            .browser_bridge_token
            .trim()
            .bytes()
            .filter(|&b| crate::lyrics::browser_bridge::is_valid_bridge_token_char(b))
            .take(128)
            .map(char::from)
            .collect();
        if self.browser_bridge_enabled && self.browser_bridge_token.is_empty() {
            self.browser_bridge_token = crate::lyrics::browser_bridge::ensure_bridge_token("");
        }
        if self.game_mode_processes.chars().count() > 512 { self.game_mode_processes = self.game_mode_processes.chars().take(512).collect(); }
        self.clock_alarm_custom_path = self.clock_alarm_custom_path.trim().chars().take(1024).collect();
        self.clock_alarm_volume_percent = self
            .clock_alarm_volume_percent
            .clamp(ALARM_VOLUME_MIN, ALARM_VOLUME_MAX);
        self.clock_pomo_focus_min = self.clock_pomo_focus_min.clamp(5, 90);
        self.clock_pomo_short_break_min = self.clock_pomo_short_break_min.clamp(1, 30);
        self.clock_pomo_long_break_min = self.clock_pomo_long_break_min.clamp(5, 60);
        self.ai_quota_refresh_secs = self.ai_quota_refresh_secs.clamp(30, 300);
        let mut seen_cities = std::collections::HashSet::new();
        self.clock_world_cities
            .retain(|id| crate::clock::find_world_city(id).is_some() && seen_cities.insert(id.clone()));
        if !self.clock_default_city.is_empty()
            && !self.clock_world_cities.iter().any(|c| c == &self.clock_default_city)
        {
            self.clock_default_city.clear();
        }
        for a in &mut self.clock_alarms {
            a.hour = a.hour.min(23);
            a.minute = a.minute.min(59);
            a.repeat_mask &= 0x7F;
        }
        self.hotkey_toggle_visible = crate::hotkey::normalize_hotkey_string(&self.hotkey_toggle_visible);
        self.hotkey_toggle_expand = crate::hotkey::normalize_hotkey_string(&self.hotkey_toggle_expand);
        if !self.hotkey_toggle_visible.is_empty()
            && self.hotkey_toggle_visible == self.hotkey_toggle_expand
        {
            self.hotkey_toggle_expand.clear();
        }
        self.sync_widget_order();
        let mut order = Vec::with_capacity(WidgetKind::COUNT);
        // If upgrading from a config that predates AiQuota, pin AiQuota to slot 0 by default
        if !self.sidebar_order.is_empty() && !self.sidebar_order.contains(&WidgetKind::AiQuota) {
            order.push(WidgetKind::AiQuota);
        }
        // If upgrading from a config that predates Clock, pin Clock right behind AiQuota
        if !self.sidebar_order.is_empty() && !self.sidebar_order.contains(&WidgetKind::Clock) {
            order.push(WidgetKind::Clock);
        }
        let insert_file_relay_before_clipboard =
            !self.sidebar_order.is_empty() && !self.sidebar_order.contains(&WidgetKind::FileRelay);
        for kind in self
            .sidebar_order
            .iter()
            .copied()
            .chain(WidgetKind::DEFAULT_SIDEBAR_ORDER)
        {
            if insert_file_relay_before_clipboard
                && kind == WidgetKind::Clipboard
                && !order.contains(&WidgetKind::FileRelay)
            {
                order.push(WidgetKind::FileRelay);
            }
            if !order.contains(&kind) { order.push(kind); }
        }
        self.sidebar_order = order;
    }

    pub fn is_widget_enabled(&self, kind: WidgetKind) -> bool {
        match kind {
            WidgetKind::Resource => self.resource_widget_enabled,
            WidgetKind::Network => self.network_widget_enabled,
            WidgetKind::Weather => self.weather_widget_enabled,
            WidgetKind::Clipboard => self.clipboard_widget_enabled,
            WidgetKind::Battery => self.battery_widget_enabled,
            WidgetKind::Calendar => self.calendar_widget_enabled,
            WidgetKind::Clock => self.clock_widget_enabled,
            WidgetKind::AiQuota => self.ai_quota_widget_enabled,
            WidgetKind::FileRelay => self.file_relay_widget_enabled,
        }
    }

    pub fn set_widget_enabled(&mut self, kind: WidgetKind, enabled: bool) {
        match kind {
            WidgetKind::Resource => self.resource_widget_enabled = enabled,
            WidgetKind::Network => self.network_widget_enabled = enabled,
            WidgetKind::Weather => self.weather_widget_enabled = enabled,
            WidgetKind::Clipboard => self.clipboard_widget_enabled = enabled,
            WidgetKind::Battery => self.battery_widget_enabled = enabled,
            WidgetKind::Calendar => self.calendar_widget_enabled = enabled,
            WidgetKind::Clock => self.clock_widget_enabled = enabled,
            WidgetKind::AiQuota => self.ai_quota_widget_enabled = enabled,
            WidgetKind::FileRelay => self.file_relay_widget_enabled = enabled,
        }
        if enabled {
            if !self.widget_order.contains(&kind) {
                self.widget_order.push(kind);
            }
        } else {
            self.widget_order.retain(|&w| w != kind);
        }
        self.sync_widget_order();
    }

    pub fn sync_widget_order(&mut self) {
        let mut deduped = Vec::with_capacity(self.widget_order.len());
        for &w in &self.widget_order {
            if self.is_widget_enabled(w) && !deduped.contains(&w) {
                deduped.push(w);
            }
        }
        for w in WidgetKind::ALL {
            if self.is_widget_enabled(w) && !deduped.contains(&w) {
                deduped.push(w);
            }
        }
        self.widget_order = deduped;
        let mut kept = Vec::with_capacity(self.media_kept_widgets.len());
        for &w in &self.media_kept_widgets {
            if !kept.contains(&w) {
                kept.push(w);
            }
        }
        self.media_kept_widgets = kept;
    }

    #[inline]
    pub fn is_widget_hidden_for_media(&self, kind: WidgetKind, media_playing: bool) -> bool {
        self.hide_widgets_during_media
            && media_playing
            && !self.media_kept_widgets.contains(&kind)
    }

    pub fn widget_order_position(&self, kind: WidgetKind) -> Option<(usize, usize)> {
        let total = self.widget_order.len();
        self.widget_order
            .iter()
            .position(|&w| w == kind)
            .map(|idx| (idx + 1, total))
    }

    pub fn move_widget_order(&mut self, kind: WidgetKind, delta: i32) -> bool {
        self.sync_widget_order();
        let Some(idx) = self.widget_order.iter().position(|&w| w == kind) else {
            return false;
        };
        let target = if delta < 0 {
            idx.checked_sub(1)
        } else if delta > 0 && idx + 1 < self.widget_order.len() {
            Some(idx + 1)
        } else {
            None
        };
        if let Some(next_idx) = target {
            self.widget_order.swap(idx, next_idx);
            true
        } else {
            false
        }
    }
}

const GAME_LIST_SEPS: [char; 6] = [',', '，', ';', '；', '\n', '\r'];

fn exe_stem(raw: &str) -> &str {
    let b = raw.trim().trim_matches('"').rsplit(['\\', '/']).next().unwrap_or("").trim();
    if b.len() >= 4 && b.as_bytes()[b.len() - 4..].eq_ignore_ascii_case(b".exe") { &b[..b.len() - 4] } else { b }
}
pub fn matches_game_process_list(list: &str, exe_name: &str) -> bool {
    let t = exe_stem(exe_name);
    !t.is_empty() && list.split(GAME_LIST_SEPS).any(|e| { let s = exe_stem(e); !s.is_empty() && s.eq_ignore_ascii_case(t) })
}
pub fn toggle_game_process_in_list(list: &mut String, exe_name: &str) -> Option<bool> {
    let (target, stem) = (exe_name.trim().trim_matches('"'), exe_stem(exe_name));
    if stem.is_empty() { return None; }
    let (mut kept, mut removed) = (Vec::new(), false);
    for e in list.split(GAME_LIST_SEPS).map(|s| s.trim().trim_matches('"')).filter(|s| !s.is_empty()) {
        if exe_stem(e).eq_ignore_ascii_case(stem) { removed = true; } else { kept.push(e); }
    }
    if !removed {
        let next_chars = kept.iter().map(|s| s.chars().count()).sum::<usize>() + target.chars().count() + kept.len() * 2;
        if next_chars > 512 { return None; }
        kept.push(target);
    }
    let next = kept.join(", ");
    *list = next;
    Some(!removed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ui_font_settings_default_to_system_and_sanitize_to_safe_sizes() {
        let mut cfg = AppConfig::default();
        assert_eq!(cfg.ui_font_family, "");
        assert_eq!(cfg.ui_font_size_px, UI_FONT_SIZE_PX_DEFAULT);

        cfg.ui_font_family = "  Segoe UI  ".to_string();
        cfg.ui_font_size_px = 24;
        cfg.sanitize();
        assert_eq!(cfg.ui_font_family, "Segoe UI");
        assert_eq!(cfg.ui_font_size_px, UI_FONT_SIZE_PX_MAX);

        cfg.ui_font_size_px = 0;
        cfg.sanitize();
        assert_eq!(cfg.ui_font_size_px, UI_FONT_SIZE_PX_MIN);
    }

    #[test]
    fn media_selection_and_related_switches_survive_atomic_replacement_and_restart() {
        let dir = std::env::temp_dir().join(format!("wacisland-config-test-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("wacisland.json");
        let mut cfg = AppConfig::default();
        cfg.smtc_manual_source_ids = vec!["Player.A".into(), "Player.B".into()];
        for enabled in [false, true, false, true] {
            cfg.smtc_auto_select = enabled;
            cfg.toast_enabled = enabled;
            cfg.dual_line_lyrics = enabled;
            cfg.save_to(&path).unwrap();
            let mut loaded: AppConfig = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
            loaded.sanitize();
            assert_eq!(loaded.smtc_auto_select, enabled);
            assert_eq!(loaded.toast_enabled, enabled);
            assert_eq!(loaded.dual_line_lyrics, enabled);
            assert_eq!(loaded.smtc_manual_source_ids, cfg.smtc_manual_source_ids);
            assert!(!path.with_extension(format!("json-{}.tmp", std::process::id())).exists());
            cfg = loaded;
        }
        fs::remove_file(path).unwrap();
        fs::remove_dir(dir).unwrap();
    }

    #[test]
    fn sidebar_order_persists_independently_of_enabled_widgets() {
        let mut cfg: AppConfig = serde_json::from_str(r#"{"sidebar_order":["Weather","Weather"]}"#).unwrap();
        cfg.sanitize();
        assert_eq!(
            cfg.sidebar_order,
            [
                WidgetKind::AiQuota,
                WidgetKind::Clock,
                WidgetKind::Weather,
                WidgetKind::Calendar,
                WidgetKind::Resource,
                WidgetKind::Network,
                WidgetKind::Battery,
                WidgetKind::FileRelay,
                WidgetKind::Clipboard
            ]
        );
        cfg.set_widget_enabled(WidgetKind::Resource, true);
        cfg.set_widget_enabled(WidgetKind::Resource, false);
        let json = serde_json::to_string(&cfg).unwrap();
        let mut restored: AppConfig = serde_json::from_str(&json).unwrap();
        restored.sanitize();
        assert_eq!(restored.sidebar_order, cfg.sidebar_order);
        let legacy: AppConfig = serde_json::from_str("{}").unwrap();
        assert_eq!(legacy.sidebar_order, WidgetKind::DEFAULT_SIDEBAR_ORDER);
    }

    #[test]
    fn auto_hide_action_migrates_legacy_switch_and_round_trips() {
        let default: AppConfig = serde_json::from_str("{}").unwrap();
        assert_eq!(default.auto_hide_action, AutoHideAction::SwitchToIdle);
        for (legacy, expected) in [
            (true, AutoHideAction::SwitchToIdle),
            (false, AutoHideAction::HideWithoutMedia),
        ] {
            let cfg: AppConfig = serde_json::from_value(serde_json::json!({
                "show_when_idle": legacy, "idle_content": "Time"
            })).unwrap();
            assert_eq!(cfg.auto_hide_action, expected);
            assert_eq!(cfg.idle_content, IdleContent::Time);
        }
        for action in [AutoHideAction::SwitchToIdle, AutoHideAction::HideWhenPaused, AutoHideAction::HideWithoutMedia] {
            let cfg = AppConfig { auto_hide_action: action, ..AppConfig::default() };
            let json = serde_json::to_value(&cfg).unwrap();
            assert!(json.get("show_when_idle").is_none());
            let saved: AppConfig = serde_json::from_value(json).unwrap();
            assert_eq!(saved.auto_hide_action, action);
        }
    }

    #[test]
    fn auto_hide_action_handles_play_pause_stop_and_absent_sessions() {
        let states = [(false, false), (true, false), (true, true), (false, true)];
        for (action, expected) in [
            (AutoHideAction::SwitchToIdle, [true, true, true, true]),
            (AutoHideAction::HideWhenPaused, [false, false, true, false]),
            (AutoHideAction::HideWithoutMedia, [false, true, true, false]),
        ] {
            for ((has_session, is_playing), visible) in states.into_iter().zip(expected) {
                assert_eq!(action.allows_media_visibility(has_session, is_playing), visible);
            }
        }
    }

    #[test]
    fn manual_smtc_sessions_migrate_from_legacy_string_and_dedupe() {
        let legacy: AppConfig =
            serde_json::from_str(r#"{"smtc_manual_source_id":"Netease.CloudMusic"}"#).unwrap();
        assert_eq!(legacy.smtc_manual_source_ids, vec!["Netease.CloudMusic"]);

        let multi: AppConfig = serde_json::from_str(
            r#"{"smtc_manual_source_ids":["QQMusic.exe","Netease.CloudMusic","QQMUSIC.EXE",""]}"#,
        )
        .unwrap();
        let mut multi = multi;
        multi.sanitize();
        assert_eq!(
            multi.smtc_manual_source_ids,
            vec!["QQMusic.exe", "Netease.CloudMusic"]
        );

        let json = serde_json::to_string(&multi).unwrap();
        let roundtrip: AppConfig = serde_json::from_str(&json).unwrap();
        assert_eq!(roundtrip.smtc_manual_source_ids, multi.smtc_manual_source_ids);
    }

    #[test]
    fn lyrics_defaults_and_performance_mode_override() {
        let mut cfg = AppConfig::default();
        assert!(cfg.lyrics_enabled);
        assert!(!cfg.dual_line_lyrics);
        assert_eq!(cfg.lyrics_offset_secs, 0.0);
        assert_eq!(cfg.lyrics_source_mode, LyricSourceMode::Auto);
        assert_eq!(cfg.lyrics_manual_source, LyricSource::QqMusic);
        assert_eq!(cfg.lyric_transition, LyricTransition::SlideBlur);
        cfg.dual_line_lyrics = true;
        assert_eq!(cfg.effective_lyric_transition(), LyricTransition::LineCarousel);

        cfg.dual_line_lyrics = false;
        assert_eq!(cfg.effective_lyric_transition(), LyricTransition::SlideBlur);

        cfg.lyric_transition = LyricTransition::SlideWave;
        assert_eq!(cfg.effective_lyric_transition(), LyricTransition::SlideWave);

        cfg.lyric_transition = LyricTransition::SlideWaveBlur;
        assert_eq!(cfg.effective_lyric_transition(), LyricTransition::SlideWaveBlur);

        cfg.lyric_transition = LyricTransition::SlideWaveScale;
        assert_eq!(cfg.effective_lyric_transition(), LyricTransition::SlideWaveScale);

        cfg.lyric_transition = LyricTransition::Blur;
        assert_eq!(cfg.effective_lyric_transition(), LyricTransition::Blur);

        cfg.performance_mode = true;
        assert_eq!(cfg.effective_lyric_transition(), LyricTransition::Slide);
    }

    #[test]
    fn config_export_and_import_roundtrip_and_reject_invalid() {
        let dir = std::env::temp_dir().join(format!(
            "wacisland_cfg_io_test_{}",
            std::process::id()
        ));
        let _ = std::fs::create_dir_all(&dir);
        let export_path = dir.join("shared_wacisland.json");
        let bad_path = dir.join("broken.json");

        let mut src = AppConfig::default();
        src.expanded_width = 352.0;
        src.lyric_transition = LyricTransition::SlideWaveScale;
        src.hide_widgets_during_media = true;
        src.media_kept_widgets = vec![WidgetKind::Clock, WidgetKind::Weather];
        src.hotkey_toggle_visible = "Ctrl+Alt+H".to_string();
        src.export_to_path(&export_path).expect("export config");

        let imported = AppConfig::import_from_path(&export_path).expect("import config");
        assert!((imported.expanded_width - 352.0).abs() < 0.01);
        assert_eq!(imported.lyric_transition, LyricTransition::SlideWaveScale);
        assert!(imported.hide_widgets_during_media);
        assert_eq!(imported.media_kept_widgets, vec![WidgetKind::Clock, WidgetKind::Weather]);
        assert_eq!(imported.hotkey_toggle_visible, "Ctrl+Alt+H");

        std::fs::write(&bad_path, "{ not valid json").unwrap();
        assert!(AppConfig::import_from_path(&bad_path).is_err());
        std::fs::write(&bad_path, "[1, 2, 3]").unwrap();
        assert!(AppConfig::import_from_path(&bad_path).is_err());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn lyrics_offset_sanitizes_and_deserializes_legacy_json() {
        let mut cfg: AppConfig = serde_json::from_str("{}").expect("legacy empty json");
        assert!(cfg.lyrics_enabled);
        assert_eq!(cfg.lyrics_source_mode, LyricSourceMode::Auto);
        assert_eq!(cfg.lyrics_manual_source, LyricSource::QqMusic);
        assert_eq!(cfg.lyric_transition, LyricTransition::SlideBlur);

        cfg.lyrics_offset_secs = 14.27;
        cfg.sanitize();
        assert_eq!(cfg.lyrics_offset_secs, 10.0);

        cfg.lyrics_offset_secs = -0.02;
        cfg.sanitize();
        assert_eq!(cfg.lyrics_offset_secs, 0.0);
        assert!(cfg.lyrics_offset_secs.is_sign_positive());

        cfg.lyrics_offset_secs = f32::NAN;
        cfg.sanitize();
        assert_eq!(cfg.lyrics_offset_secs, 0.0);
    }

    #[test]
    fn idle_content_xiaoyu_roundtrips_json() {
        let mut cfg = AppConfig::default();
        assert_eq!(cfg.idle_content, IdleContent::Xiaoyu);
        let json = serde_json::to_string(&cfg).expect("serialize default xiaoyu config");
        let parsed: AppConfig = serde_json::from_str(&json).expect("deserialize xiaoyu config");
        assert_eq!(parsed.idle_content, IdleContent::Xiaoyu);

        cfg.idle_content = IdleContent::Time;
        let json_time = serde_json::to_string(&cfg).expect("serialize time config");
        let parsed_time: AppConfig =
            serde_json::from_str(&json_time).expect("deserialize time config");
        assert_eq!(parsed_time.idle_content, IdleContent::Time);
    }

    #[test]
    fn acrylic_border_uses_defaults_for_legacy_config_and_preserves_saved_settings() {
        let mut cfg: AppConfig = serde_json::from_str(r#"{"material":"Acrylic"}"#).unwrap();
        assert!(cfg.acrylic_border);
        assert_eq!(cfg.acrylic_border_opacity_percent, 30);

        cfg.acrylic_border = false;
        cfg.acrylic_border_opacity_percent = 70;
        cfg.material = GlassMaterial::Solid;
        let json = serde_json::to_string(&cfg).unwrap();
        let mut saved: AppConfig = serde_json::from_str(&json).unwrap();
        saved.sanitize();
        assert!(!saved.acrylic_border);
        assert_eq!(saved.acrylic_border_opacity_percent, 70);

        saved.acrylic_border_opacity_percent = u32::MAX;
        saved.sanitize();
        assert_eq!(saved.acrylic_border_opacity_percent, 100);
    }

    #[test]
    fn liquid_glass_material_roundtrips_json_and_labels() {
        let mut cfg = AppConfig::default();
        assert!(cfg.liquid_glass_bg_enabled);
        assert_eq!(cfg.liquid_glass_bg_opacity, 0.15);
        assert!(cfg.liquid_glass_specular_enabled);
        assert_eq!(cfg.liquid_glass_specular_strength, 0.70);
        assert!(cfg.liquid_glass_refraction_enabled);
        assert_eq!(cfg.liquid_glass_refraction_strength, 0.80);
        assert!(cfg.liquid_glass_magnify_enabled);
        assert_eq!(cfg.liquid_glass_magnify_scale, 1.12);

        cfg.material = GlassMaterial::LiquidGlass;
        cfg.liquid_glass_bg_enabled = false;
        cfg.liquid_glass_bg_opacity = 0.25;
        cfg.liquid_glass_specular_strength = 0.55;
        cfg.liquid_glass_refraction_strength = 0.95;
        cfg.liquid_glass_magnify_enabled = false;
        cfg.liquid_glass_magnify_scale = 1.24;
        assert_eq!(cfg.material.label_zh(), "液态玻璃");
        let json = serde_json::to_string(&cfg).expect("serialize liquid glass");
        assert!(json.contains("\"LiquidGlass\""));
        let mut parsed: AppConfig = serde_json::from_str(&json).expect("deserialize liquid glass");
        parsed.sanitize();
        assert_eq!(parsed.material, GlassMaterial::LiquidGlass);
        assert!(!parsed.liquid_glass_bg_enabled);
        assert_eq!(parsed.liquid_glass_bg_opacity, 0.25);
        assert_eq!(parsed.liquid_glass_specular_strength, 0.55);
        assert_eq!(parsed.liquid_glass_refraction_strength, 0.95);
        assert!(!parsed.liquid_glass_magnify_enabled);
        assert_eq!(parsed.liquid_glass_magnify_scale, 1.24);
    }

    #[test]
    fn mouse_passthrough_defaults_off_and_round_trips() {
        let mut cfg = AppConfig::default();
        assert!(!cfg.mouse_passthrough);
        cfg.mouse_passthrough = true;
        let json = serde_json::to_string(&cfg).expect("serialize mouse_passthrough");
        let parsed: AppConfig = serde_json::from_str(&json).expect("deserialize mouse_passthrough");
        assert!(parsed.mouse_passthrough);
    }

    #[test]
    fn game_mode_defaults_off_and_matches_process_list() {
        assert_eq!(serde_json::from_str::<AppConfig>("{}").unwrap().fullscreen_behavior, FullscreenBehavior::Off);
        assert_eq!(serde_json::from_str::<AppConfig>(r#"{"hide_in_fullscreen":true}"#).unwrap().fullscreen_behavior, FullscreenBehavior::HideAll);
        assert_eq!(serde_json::from_str::<AppConfig>(r#"{"hide_in_fullscreen":false}"#).unwrap().fullscreen_behavior, FullscreenBehavior::Off);
        let mut cfg = AppConfig { fullscreen_behavior: FullscreenBehavior::GameMode, game_mode_processes: "GenshinImpact.exe, League of Legends; C:\\Games\\HD-Player.exe，valorant".into(), ..Default::default() };
        let parsed: AppConfig = serde_json::from_str(&serde_json::to_string(&cfg).unwrap()).unwrap();
        assert!(parsed.fullscreen_behavior == FullscreenBehavior::GameMode && ["genshinimpact.exe", "League of Legends.exe", "hd-player.exe", "VALORANT.EXE"].iter().all(|e| matches_game_process_list(&parsed.game_mode_processes, e)) && !matches_game_process_list(&parsed.game_mode_processes, "chrome.exe"));
        let mut list = String::new();
        assert_eq!(toggle_game_process_in_list(&mut list, "StarRail.exe"), Some(true));
        assert_eq!(toggle_game_process_in_list(&mut list, "HD-Player.exe"), Some(true));
        assert_eq!(list, "StarRail.exe, HD-Player.exe");
        assert_eq!(toggle_game_process_in_list(&mut list, "starrail.exe"), Some(false));
        assert_eq!(list, "HD-Player.exe");
        let mut long_list = "x".repeat(505);
        assert_eq!(toggle_game_process_in_list(&mut long_list, "Valorant.exe"), None);
        assert_eq!(long_list.chars().count(), 505);
        cfg.game_mode_processes = "a".repeat(600); cfg.sanitize(); assert_eq!(cfg.game_mode_processes.len(), 512);
        // 验证中文进程名在按字节判断 .exe 后缀时不触发 UTF-8 边界 panic
        let cn_list = "原神, 英雄联盟.exe";
        assert!(matches_game_process_list(cn_list, "原神"));
        assert!(matches_game_process_list(cn_list, "原神.exe"));
        assert!(matches_game_process_list(cn_list, "英雄联盟"));
        assert!(!matches_game_process_list(cn_list, "崩坏"));
    }

    #[test]
    fn widget_expand_enabled_defaults_on_and_round_trips() {
        let mut cfg = AppConfig::default();
        assert!(cfg.widget_expand_enabled);
        assert!(cfg.can_direct_expand_widget(WidgetKind::Resource));
        assert!(cfg.can_page_widget(WidgetKind::Resource));
        assert!(cfg.can_direct_expand_widget(WidgetKind::Network));
        assert!(cfg.can_direct_expand_widget(WidgetKind::Weather));

        cfg.network_expand_mode = WidgetExpandMode::PageOnly;
        assert!(!cfg.can_direct_expand_widget(WidgetKind::Network));
        assert!(cfg.can_page_widget(WidgetKind::Network));

        cfg.weather_expand_mode = WidgetExpandMode::Disabled;
        assert!(!cfg.can_direct_expand_widget(WidgetKind::Weather));
        assert!(!cfg.can_page_widget(WidgetKind::Weather));

        cfg.widget_expand_enabled = false;
        assert!(!cfg.can_direct_expand_widget(WidgetKind::Resource));
        assert!(!cfg.can_page_widget(WidgetKind::Resource));
        assert!(!cfg.can_page_widget(WidgetKind::Network));

        let json = serde_json::to_string(&cfg).expect("serialize widget_expand_enabled");
        let parsed: AppConfig =
            serde_json::from_str(&json).expect("deserialize widget_expand_enabled");
        assert!(!parsed.widget_expand_enabled);
        assert_eq!(parsed.resource_expand_mode, WidgetExpandMode::Expandable);
        assert_eq!(parsed.network_expand_mode, WidgetExpandMode::PageOnly);
        assert_eq!(parsed.weather_expand_mode, WidgetExpandMode::Disabled);

        let legacy: AppConfig = serde_json::from_str(
            r#"{"resource_expand_enabled":false,"weather_expand_enabled":true}"#,
        )
        .expect("deserialize legacy bool");
        assert_eq!(legacy.resource_expand_mode, WidgetExpandMode::Disabled);
        assert_eq!(legacy.weather_expand_mode, WidgetExpandMode::Expandable);
    }

    #[test]
    fn widget_order_follows_fifo_enable_and_supports_manual_swap() {
        let mut cfg = AppConfig::default();
        assert!(cfg.widget_order.is_empty());

        cfg.set_widget_enabled(WidgetKind::Network, true);
        cfg.set_widget_enabled(WidgetKind::Resource, true);
        assert_eq!(cfg.widget_order, vec![WidgetKind::Network, WidgetKind::Resource]);
        assert_eq!(cfg.widget_order_position(WidgetKind::Network), Some((1, 2)));
        assert_eq!(cfg.widget_order_position(WidgetKind::Resource), Some((2, 2)));

        assert!(cfg.move_widget_order(WidgetKind::Resource, -1));
        assert_eq!(cfg.widget_order, vec![WidgetKind::Resource, WidgetKind::Network]);
        assert!(!cfg.move_widget_order(WidgetKind::Resource, -1));

        cfg.resource_style = ResourceWidgetStyle::Bars;
        cfg.network_style = NetworkWidgetStyle::Meter;
        let json = serde_json::to_string(&cfg).expect("serialize widgets");
        let mut parsed: AppConfig = serde_json::from_str(&json).expect("deserialize widgets");
        parsed.sanitize();
        assert_eq!(parsed.widget_order, vec![WidgetKind::Resource, WidgetKind::Network]);
        assert_eq!(parsed.resource_style, ResourceWidgetStyle::Bars);
        assert_eq!(parsed.network_style, NetworkWidgetStyle::Meter);

        parsed.set_widget_enabled(WidgetKind::Resource, false);
        assert_eq!(parsed.widget_order, vec![WidgetKind::Network]);
        parsed.set_widget_enabled(WidgetKind::Resource, true);
        assert_eq!(parsed.widget_order, vec![WidgetKind::Network, WidgetKind::Resource]);
    }

    #[test]
    fn resource_gpu_id_defaults_empty_and_round_trips() {
        let legacy: AppConfig = serde_json::from_str("{}").expect("deserialize legacy config");
        assert!(legacy.resource_gpu_id.is_empty());

        let mut cfg = AppConfig::default();
        assert!(cfg.resource_gpu_id.is_empty());
        cfg.resource_gpu_id = "10de:2782:12345678:a1#0".to_string();
        let json = serde_json::to_string(&cfg).expect("serialize resource_gpu_id");
        let parsed: AppConfig = serde_json::from_str(&json).expect("deserialize resource_gpu_id");
        assert_eq!(parsed.resource_gpu_id, "10de:2782:12345678:a1#0");
    }

    #[test]
    fn legacy_clock_config_defaults_loud_volume_and_preserves_alarms_without_ringtone() {
        let raw = r#"{
            "clock_alarms": [
                { "id": 1, "hour": 7, "minute": 30, "enabled": true, "repeat_mask": 31, "label": "起床" }
            ],
            "clock_world_cities": ["tokyo", "san_francisco", "unknown_city_xyz"]
        }"#;
        let mut cfg: AppConfig = serde_json::from_str(raw).expect("parse legacy clock config");
        cfg.sanitize();
        assert_eq!(cfg.clock_alarm_ringtone, AlarmRingtone::Morning);
        assert_eq!(cfg.clock_alarm_volume_percent, ALARM_VOLUME_DEFAULT);
        assert!(cfg.clock_alarm_custom_path.is_empty());
        assert_eq!(cfg.clock_alarms.len(), 1);
        assert_eq!(cfg.clock_alarms[0].ringtone, None);
        assert_eq!(cfg.clock_world_cities, vec!["tokyo".to_string(), "san_francisco".to_string()]);
    }

    #[test]
    fn seasonal_decor_defaults_on_and_respects_performance_mode() {
        let mut cfg = AppConfig::default();
        assert!(cfg.seasonal_decor);
        assert!(cfg.seasonal_decor_effective());

        cfg.performance_mode = true;
        assert!(!cfg.seasonal_decor_effective());

        cfg.performance_mode = false;
        cfg.seasonal_decor = false;
        assert!(!cfg.seasonal_decor_effective());

        let legacy: AppConfig = serde_json::from_str("{}").expect("deserialize legacy config");
        assert!(legacy.seasonal_decor);
        assert!(legacy.seasonal_decor_effective());
    }

    #[test]
    fn browser_lyrics_alignment_defaults_and_sanitize() {
        let legacy: AppConfig = serde_json::from_str("{}").expect("deserialize legacy config");
        assert!(legacy.browser_lyrics_auto_align);
        assert!(!legacy.browser_uia_url_probe);
        assert!(!legacy.browser_bridge_enabled);
        assert_eq!(legacy.browser_bridge_port, crate::lyrics::browser_bridge::DEFAULT_BRIDGE_PORT);
        assert!(legacy.browser_bridge_token.is_empty());

        let mut cfg = AppConfig::default();
        cfg.browser_lyrics_auto_align = false;
        cfg.browser_uia_url_probe = true;
        cfg.browser_bridge_enabled = true;
        cfg.browser_bridge_port = 80;
        cfg.browser_bridge_token = "  abcdef123456  ".to_string();
        cfg.sanitize();
        assert_eq!(cfg.browser_bridge_port, crate::lyrics::browser_bridge::DEFAULT_BRIDGE_PORT);
        assert_eq!(cfg.browser_bridge_token, "abcdef123456");

        let json = serde_json::to_string(&cfg).expect("serialize browser align config");
        let parsed: AppConfig = serde_json::from_str(&json).expect("deserialize browser align config");
        assert!(!parsed.browser_lyrics_auto_align);
        assert!(parsed.browser_uia_url_probe);
        assert!(parsed.browser_bridge_enabled);
        assert_eq!(parsed.browser_bridge_token, "abcdef123456");

        let mut empty_tok = AppConfig::default();
        empty_tok.browser_bridge_enabled = true;
        empty_tok.browser_bridge_token = "\"bad token!\"".to_string();
        empty_tok.sanitize();
        assert_eq!(empty_tok.browser_bridge_token, "badtoken");

        empty_tok.browser_bridge_token = "!!!".to_string();
        empty_tok.sanitize();
        assert_eq!(empty_tok.browser_bridge_token.len(), 32);
    }
}
