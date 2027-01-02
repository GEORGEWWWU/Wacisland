pub mod components;
mod input;
mod sidebar;
mod search;
mod splash;

use input::{
    is_disallowed_single_line_char, mask_secret_display, read_clipboard_unicode,
    sanitize_paste_text, text_backspace, text_delete_forward, text_insert_str, text_move_caret,
    text_selected_slice, text_selection_range, write_clipboard_unicode,
};

use std::borrow::Cow;
use std::time::{Duration, Instant};

use windows::core::{w, Result, HSTRING};
use windows::Win32::Foundation::{BOOL, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Direct2D::Common::{D2D1_COLOR_F, D2D_RECT_F};
use windows::Win32::Graphics::Direct2D::{
    ID2D1Bitmap1, ID2D1DeviceContext5, D2D1_ANTIALIAS_MODE_PER_PRIMITIVE,
    D2D1_LAYER_OPTIONS1_NONE, D2D1_LAYER_PARAMETERS1, D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE,
};
use windows::Win32::Graphics::DirectWrite::{
    IDWriteTextFormat, DWRITE_FONT_WEIGHT_MEDIUM,
    DWRITE_FONT_WEIGHT_NORMAL, DWRITE_FONT_WEIGHT_SEMI_BOLD,
    DWRITE_PARAGRAPH_ALIGNMENT_CENTER, DWRITE_TEXT_ALIGNMENT_CENTER,
    DWRITE_TEXT_ALIGNMENT_LEADING,
};
use windows::Win32::Graphics::Dwm::{
    DwmExtendFrameIntoClientArea, DwmSetWindowAttribute, DWMSBT_TRANSIENTWINDOW,
    DWMWA_SYSTEMBACKDROP_TYPE, DWMWA_USE_IMMERSIVE_DARK_MODE, DWMWA_WINDOW_CORNER_PREFERENCE,
    DWMWCP_ROUND, DWMWINDOWATTRIBUTE,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_UNKNOWN;
use windows::Win32::Graphics::Dxgi::{
    IDXGIFactory2, IDXGISwapChain1, DXGI_PRESENT, DXGI_SWAP_CHAIN_FLAG,
};
use windows::Win32::UI::Controls::MARGINS;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::{ReleaseCapture, SetCapture};
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DestroyWindow, GetCursorPos, GetSystemMetrics, GetWindowRect, IsIconic,
    KillTimer, LoadCursorW, LoadIconW, RegisterClassExW, SetCursor, SetForegroundWindow, SetTimer,
    SetWindowPos, SetWindowTextW, ShowWindow, HCURSOR, IDC_ARROW, IDC_HAND, IDC_IBEAM, IDC_SIZENS, SM_CXSCREEN,
    SM_CYSCREEN, SWP_NOACTIVATE, SWP_NOSIZE, SWP_NOZORDER, SW_MINIMIZE, SW_RESTORE, SW_SHOW,
    WNDCLASSEXW, WS_EX_NOREDIRECTIONBITMAP, WS_POPUP, WS_VISIBLE,
};

use crate::battery::{BatteryExpandedStyle, BatteryWidgetStyle};
use crate::calendar::{LocalScheduleItem, ScheduleRepeat};
use crate::clipboard::{ClipboardExpandedStyle, ClipboardWidgetStyle};
use crate::config::{
    AppConfig, AppLanguage, AutoHideAction, CollapseTrigger, ExpandTrigger, FullscreenBehavior, GlassMaterial, IdleContent, IdleTimeStyle,
    IslandPosition, LyricSource, LyricSourceMode, LyricTransition, SideIdleContent, ThemeMode,
    ToastSound, UpdateChannel, WidgetExpandMode, ACRYLIC_BLUR_MAX, ACRYLIC_BLUR_MIN, ACRYLIC_BORDER_OPACITY_STEP,
    ACRYLIC_TINT_OPACITY_MAX, ACRYLIC_TINT_OPACITY_MIN, LIQUID_GLASS_BG_OPACITY_MAX,
    LIQUID_GLASS_BG_OPACITY_MIN, LIQUID_GLASS_MAGNIFY_MAX, LIQUID_GLASS_MAGNIFY_MIN,
    LIQUID_GLASS_REFRACTION_MAX, LIQUID_GLASS_REFRACTION_MIN, LIQUID_GLASS_SPECULAR_MAX,
    LIQUID_GLASS_SPECULAR_MIN, MAX_SPRING_BOUNCE,
};
use crate::gfx::backdrop::{
    set_win10_swca_acrylic, CompositionHost, WindowSwapChainComposition,
};
use crate::gfx::svg::{IconKind, SvgIconCache};
use crate::gfx::{get_process_memory_mb, rgba, windows_version, GpuContext};
use crate::island::renderer::Rect;
use crate::logger;
use crate::physics::clamp01;
use crate::settings::components::{
    draw_action_button, draw_card, draw_danger_button, draw_dropdown, draw_dropdown_disabled,
    draw_dropdown_popup, draw_feature_tag, draw_material_card, draw_reset_icon_btn,
    draw_setting_row_header, draw_slider, draw_stepper_button, draw_text_layout_s,
    draw_text_raw_s, draw_text_s, draw_toggle, draw_toggle_disabled, fill_rr, stroke_rr, Theme,
    DROPDOWN_ITEM_GAP,
};
use crate::smtc::MediaSnapshot;
use crate::weather::{
    CitySearchResult, WeatherCityCandidate, WeatherExpandedStyle, WeatherExtraMetric,
    WeatherPrimaryLayout, WeatherProvider,
};
use crate::widgets::{
    NetworkExpandedStyle, NetworkWidgetStyle, ResourceExpandedStyle, ResourceWidgetStyle,
    WidgetKind,
};

pub const SETTINGS_W_DIP: f32 = 960.0;
pub const SETTINGS_H_DIP: f32 = 704.0;
const RAIL_INSET: f32 = 12.0;
const RAIL_W: f32 = 168.0;
const RAIL_ITEM_X: f32 = RAIL_INSET + 8.0;
const RAIL_ITEM_W: f32 = RAIL_W - 16.0;
const BRAND_ICON_CX_OFF: f32 = 18.0;
const BRAND_ICON_CY_OFF: f32 = 30.0;
const BRAND_ICON_SIZE: f32 = 20.0;
const BRAND_TEXT_X_OFF: f32 = 32.0;
const BRAND_RIGHT_PAD: f32 = 6.0;
const BRAND_VER_GAP: f32 = 4.0;
const BRAND_VER_PILL_H: f32 = 15.0;
pub const SETTINGS_TELEMETRY_TIMER_ID: usize = 10;
pub const SETTINGS_SIDEBAR_TIMER_ID: usize = 11;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettingsTab {
    General = 4,
    Appearance = 0,
    Media = 1,
    Layout = 2,
    About = 3,
    WidgetResource = 5,
    WidgetNetwork = 6,
    WidgetWeather = 7,
    WidgetClipboard = 8,
    WidgetBattery = 9,
    WidgetCalendar = 10,
    WidgetClock = 11,
    WidgetAiQuota = 12,
    WidgetFileRelay = 13,
}

const EXPAND_DELAY_PRESETS_MS: [u32; 8] = [0, 50, 100, 150, 200, 300, 500, 800];
const COLLAPSE_DELAY_PRESETS_MS: [u32; 7] = [0, 150, 300, 500, 800, 1000, 1500];

fn nearest_preset_index(presets: &[u32], value: u32) -> usize {
    presets
        .iter()
        .enumerate()
        .min_by_key(|(_, &p)| p.abs_diff(value))
        .map(|(i, _)| i)
        .unwrap_or(0)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DropdownKind {
    ThemeMode,
    AcrylicBorderOpacity,
    ManualScale,
    ExpandTrigger,
    ExpandDelay,
    CollapseTrigger,
    CollapseDelay,
    IdleContent,
    AutoHideAction,
    SideIdleContent,
    TimeFormat,
    IdleTimeStyle,
    ToastSound,
    ToastVolume,
    UpdateChannel,
    IslandPosition,
    TargetMonitor,
    SmtcSession,
    LyricSourceMode,
    LyricManualSource,
    LyricTransition,
    WeatherProvider,
    WeatherLocationMode,
    WeatherPrimaryLayout,
    WeatherExtraMetric,
    ResourceExpandedStyle,
    NetworkExpandedStyle,
    WeatherExpandedStyle,
    ClipboardExpandedStyle,
    ClipboardMaxItems,
    ResourceExpandMode,
    NetworkExpandMode,
    WeatherExpandMode,
    ClipboardExpandMode,
    BatteryExpandedStyle,
    BatteryExpandMode,
    CalendarExpandMode,
    ClockExpandMode,
    ClockStyle,
    ClockAlarmRingtone,
    ClockPomoFocus,
    ClockPomoShortBreak,
    ClockPomoLongBreak,
    AiQuotaExpandMode,
    AiQuotaStyle,
    AiQuotaExpandedStyle,
    AiQuotaRefreshInterval,
    FileRelayExpandMode,
    FileRelayStyle,
    CalendarRepeat,
    CalendarDuration,
    ResourceGpu,
    FullscreenBehavior,
    GameProcessPicker,
    MediaKeptWidgets,
    Language,
    UiFont,
}

impl DropdownKind {
    fn options(self) -> &'static [&'static str] {
        match self {
            Self::ThemeMode => &["自动跟随系统", "深色", "浅色"],
            Self::AcrylicBorderOpacity => &[
                "0%", "10%", "20%", "30%", "40%", "50%", "60%", "70%", "80%", "90%", "100%",
            ],
            Self::ManualScale => &["100%", "125%", "150%", "175%", "200%", "225%", "250%"],
            Self::ExpandTrigger => &["悬停展开", "点击展开"],
            Self::ExpandDelay => &["0 ms", "50 ms", "100 ms", "150 ms", "200 ms", "300 ms", "500 ms", "800 ms"],
            Self::CollapseTrigger => &["离开后收缩", "点击岛外收缩"],
            Self::CollapseDelay => &["0 ms", "150 ms", "300 ms", "500 ms", "800 ms", "1000 ms", "1500 ms"],
            Self::AutoHideAction => &["切换至待机", "暂停媒体后隐藏", "无媒体时隐藏"],
            Self::IdleContent => &["日期与时间", "纯空白胶囊", "小雨助手"],
            Self::SideIdleContent => &["小雨助手", "空白"],
            Self::TimeFormat => &["24 小时制", "12 小时制"],
            Self::IdleTimeStyle => &[
                "XX月XX日 XX:XX",
                "XX月XX日 XX:XX:XX",
                "20XX/XX/XX XX:XX",
                "XX/XX XX:XX",
                "20XX-XX-XX XX:XX",
                "XX月XX日 周X XX:XX",
                "仅时间 XX:XX",
                "仅时间 XX:XX:XX",
            ],
            Self::ToastSound => &["Telegram", "清脆", "柔和", "静音"],
            Self::ToastVolume => &["10%", "25%", "50%", "75%", "100%"],
            Self::UpdateChannel => &["仅正式版", "正式版与 Beta 版"],
            Self::IslandPosition => &["顶部", "底部", "屏幕左边", "屏幕右边"],
            Self::TargetMonitor => &["跟随主显示器"],
            Self::SmtcSession => &["暂无活跃会话"],
            Self::FullscreenBehavior => &["不隐藏", "游戏模式", "全部隐藏"],
            Self::GameProcessPicker => &["暂无可用窗口"],
            Self::MediaKeptWidgets => &[
                "资源监控",
                "网络监控",
                "实时天气",
                "剪贴板",
                "设备电量",
                "日历日程",
                "时钟计时",
                "Agent 监控",
                "文件中转站",
            ],
            Self::LyricSourceMode => &["自动选择", "手动选择"],
            Self::LyricManualSource => &["QQ 音乐", "网易云音乐", "LRCLIB", "酷狗音乐", "酷我音乐"],
            Self::LyricTransition => &[
                "向上滑入滑出 + 模糊",
                "向上位移滑入滑出",
                "模糊过渡",
                "上滑位移 + 逐字滑入滑出",
                "上滑位移 + 逐字 + 模糊",
                "上滑位移 + 逐字放大",
                "逐句轮播",
            ],
            Self::WeatherProvider => &[
                "Open-Meteo 免费",
                "和风天气",
                "OpenWeatherMap",
            ],
            Self::WeatherLocationMode => &["按网络自动定位", "手动指定城市"],
            Self::WeatherPrimaryLayout => &[
                "图标 + 温度",
                "城市 + 温度",
                "图标 + 城市 + 温度",
                "天气 + 温度",
                "图标 + 天气 + 温度",
                "城市 + 天气",
                "城市 + 天气 + 温度",
            ],
            Self::WeatherExtraMetric => &[
                "无附加数据",
                "附加湿度",
                "附加风速",
                "附加体感温度",
                "湿度 + 风速",
            ],
            Self::ResourceExpandedStyle => &[
                "三联卡片",
                "核心矩阵 + 实时曲线",
                "三环仪表",
            ],
            Self::NetworkExpandedStyle => &[
                "双卡波形",
                "全景波形",
                "极简速率 + 进度条",
            ],
            Self::WeatherExpandedStyle => &[
                "逐时天气卡",
                "多日趋势卡",
                "实况宫格卡",
            ],
            Self::ClipboardExpandedStyle => &["极简列表", "三列卡片"],
            Self::BatteryExpandedStyle => &["四联电量环", "设备详情列表", "主从聚焦卡"],
            Self::ClipboardMaxItems => &["10 条", "20 条", "30 条", "50 条"],
            Self::ResourceExpandMode
            | Self::NetworkExpandMode
            | Self::WeatherExpandMode
            | Self::ClipboardExpandMode
            | Self::BatteryExpandMode
            | Self::CalendarExpandMode
            | Self::ClockExpandMode
            | Self::AiQuotaExpandMode
            | Self::FileRelayExpandMode => &["可展开", "仅翻页", "不交互"],
            Self::FileRelayStyle => &["图标与数量", "极简图标"],
            Self::AiQuotaStyle => &["简称双环与余量", "双环与余量", "简称与倒计时", "极简百分比"],
            Self::AiQuotaExpandedStyle => &["双窗详情", "多平台总览"],
            Self::AiQuotaRefreshInterval => &["每 30 秒", "每 1 分钟", "每 2 分钟", "每 5 分钟"],
            Self::ClockStyle => &["智能动态", "极简时间", "双时区"],
            Self::ClockAlarmRingtone => &crate::clock::AlarmRingtone::LABELS_ZH,
            Self::ClockPomoFocus => &["15 分钟", "20 分钟", "25 分钟", "30 分钟", "45 分钟", "60 分钟"],
            Self::ClockPomoShortBreak => &["3 分钟", "5 分钟", "10 分钟", "15 分钟"],
            Self::ClockPomoLongBreak => &["10 分钟", "15 分钟", "20 分钟", "30 分钟"],
            Self::CalendarRepeat => &["仅一次", "每天", "每周", "每月"],
            Self::CalendarDuration => &["单点提醒", "15 分钟", "30 分钟", "1 小时", "2 小时", "全天"],
            Self::ResourceGpu => &[crate::widgets::GPU_AUTO_LABEL],
            Self::Language => &["跟随系统", "简体中文", "繁體中文", "English"],
            Self::UiFont => &["系统默认"],
        }
    }

    fn selected_index(self, cfg: &AppConfig) -> usize {
        match self {
            Self::ThemeMode => match cfg.theme_mode {
                ThemeMode::Auto => 0,
                ThemeMode::Dark => 1,
                ThemeMode::Light => 2,
            },
            Self::AcrylicBorderOpacity => {
                let pct = if cfg.material == GlassMaterial::Solid {
                    cfg.solid_border_opacity_percent
                } else {
                    cfg.acrylic_border_opacity_percent
                };
                (pct / ACRYLIC_BORDER_OPACITY_STEP) as usize
            }
            Self::ManualScale => match cfg.manual_scale_percent {
                125 => 1,
                150 => 2,
                175 => 3,
                200 => 4,
                225 => 5,
                250 => 6,
                _ => 0,
            },
            Self::ExpandTrigger => {
                if cfg.expand_trigger == ExpandTrigger::Hover { 0 } else { 1 }
            }
            Self::ExpandDelay => nearest_preset_index(&EXPAND_DELAY_PRESETS_MS, cfg.expand_delay_ms),
            Self::CollapseTrigger => {
                if cfg.collapse_trigger == CollapseTrigger::Leave { 0 } else { 1 }
            }
            Self::CollapseDelay => nearest_preset_index(&COLLAPSE_DELAY_PRESETS_MS, cfg.collapse_delay_ms),
            Self::AutoHideAction => match cfg.auto_hide_action {
                AutoHideAction::SwitchToIdle => 0,
                AutoHideAction::HideWhenPaused => 1,
                AutoHideAction::HideWithoutMedia => 2,
            },
            Self::IdleContent => match cfg.idle_content {
                IdleContent::Time => 0,
                IdleContent::Blank => 1,
                IdleContent::Xiaoyu => 2,
            },
            Self::SideIdleContent => usize::from(cfg.side_idle_content == SideIdleContent::Blank),
            Self::TimeFormat => {
                if cfg.use_24h_time { 0 } else { 1 }
            }
            Self::IdleTimeStyle => match cfg.idle_time_style {
                IdleTimeStyle::MonthDayCn => 0,
                IdleTimeStyle::MonthDayCnSeconds => 1,
                IdleTimeStyle::YearMonthDaySlash => 2,
                IdleTimeStyle::MonthDaySlash => 3,
                IdleTimeStyle::YearMonthDayDash => 4,
                IdleTimeStyle::MonthDayWeek => 5,
                IdleTimeStyle::TimeOnly => 6,
                IdleTimeStyle::TimeSecondsOnly => 7,
            },
            Self::ToastSound => match cfg.toast_sound {
                ToastSound::Telegram => 0,
                ToastSound::Crisp => 1,
                ToastSound::Gentle => 2,
                ToastSound::Mute => 3,
            },
            Self::ToastVolume => match cfg.toast_volume_percent {
                10 => 0,
                25 => 1,
                75 => 3,
                100 => 4,
                _ => 2,
            },
            Self::UpdateChannel => match cfg.update_channel {
                UpdateChannel::Stable => 0,
                UpdateChannel::Beta => 1,
            },
            Self::IslandPosition => IslandPosition::OPTIONS
                .iter()
                .position(|&position| position == cfg.island_position)
                .unwrap_or(0),
            Self::TargetMonitor => 0,
            Self::SmtcSession => 0,
            Self::FullscreenBehavior => match cfg.fullscreen_behavior { FullscreenBehavior::Off => 0, FullscreenBehavior::GameMode => 1, FullscreenBehavior::HideAll => 2 },
            Self::GameProcessPicker | Self::MediaKeptWidgets => 0,
            Self::Language => match cfg.language {
                AppLanguage::Auto => 0,
                AppLanguage::ZhCn => 1,
                AppLanguage::ZhTw => 2,
                AppLanguage::EnUs => 3,
            },
            Self::UiFont => 0,
            Self::LyricSourceMode => {
                if cfg.lyrics_source_mode == LyricSourceMode::Auto { 0 } else { 1 }
            }
            Self::LyricManualSource => match cfg.lyrics_manual_source {
                LyricSource::QqMusic | LyricSource::Bridge => 0,
                LyricSource::Netease => 1,
                LyricSource::LrcLib => 2,
                LyricSource::Kugou => 3,
                LyricSource::Kuwo => 4,
            },
            Self::LyricTransition => match cfg.effective_lyric_transition() {
                LyricTransition::SlideBlur => 0,
                LyricTransition::Slide => 1,
                LyricTransition::Blur => 2,
                LyricTransition::SlideWave => 3,
                LyricTransition::SlideWaveBlur => 4,
                LyricTransition::SlideWaveScale => 5,
                LyricTransition::LineCarousel => 6,
            },
            Self::WeatherProvider => WeatherProvider::ALL
                .iter()
                .position(|&p| p == cfg.weather_provider)
                .unwrap_or(0),
            Self::WeatherLocationMode => usize::from(!cfg.weather_auto_location),
            Self::WeatherPrimaryLayout => WeatherPrimaryLayout::ALL
                .iter()
                .position(|&p| p == cfg.weather_primary_layout)
                .unwrap_or(0),
            Self::WeatherExtraMetric => WeatherExtraMetric::ALL
                .iter()
                .position(|&m| m == cfg.weather_extra_metric)
                .unwrap_or(0),
            Self::ResourceExpandedStyle => ResourceExpandedStyle::ALL
                .iter()
                .position(|&s| s == cfg.resource_expanded_style)
                .unwrap_or(0),
            Self::NetworkExpandedStyle => NetworkExpandedStyle::ALL
                .iter()
                .position(|&s| s == cfg.network_expanded_style)
                .unwrap_or(0),
            Self::WeatherExpandedStyle => WeatherExpandedStyle::ALL
                .iter()
                .position(|&s| s == cfg.weather_expanded_style)
                .unwrap_or(0),
            Self::ClipboardExpandedStyle => ClipboardExpandedStyle::ALL
                .iter()
                .position(|&s| s == cfg.clipboard_expanded_style)
                .unwrap_or(0),
            Self::BatteryExpandedStyle => BatteryExpandedStyle::ALL
                .iter()
                .position(|&s| s == cfg.battery_expanded_style)
                .unwrap_or(0),
            Self::ClipboardMaxItems => nearest_preset_index(&[10, 20, 30, 50], cfg.clipboard_max_items),
            Self::ResourceExpandMode => WidgetExpandMode::ALL
                .iter()
                .position(|&m| m == cfg.resource_expand_mode)
                .unwrap_or(0),
            Self::NetworkExpandMode => WidgetExpandMode::ALL
                .iter()
                .position(|&m| m == cfg.network_expand_mode)
                .unwrap_or(0),
            Self::WeatherExpandMode => WidgetExpandMode::ALL
                .iter()
                .position(|&m| m == cfg.weather_expand_mode)
                .unwrap_or(0),
            Self::ClipboardExpandMode => WidgetExpandMode::ALL
                .iter()
                .position(|&m| m == cfg.clipboard_expand_mode)
                .unwrap_or(0),
            Self::BatteryExpandMode => WidgetExpandMode::ALL
                .iter()
                .position(|&m| m == cfg.battery_expand_mode)
                .unwrap_or(0),
            Self::CalendarExpandMode => WidgetExpandMode::ALL
                .iter()
                .position(|&m| m == cfg.calendar_expand_mode)
                .unwrap_or(0),
            Self::ClockExpandMode => WidgetExpandMode::ALL
                .iter()
                .position(|&m| m == cfg.clock_expand_mode)
                .unwrap_or(0),
            Self::ClockStyle => cfg.clock_style.to_index(),
            Self::ClockAlarmRingtone => cfg.clock_alarm_ringtone.to_index(),
            Self::ClockPomoFocus => nearest_preset_index(&[15, 20, 25, 30, 45, 60], cfg.clock_pomo_focus_min),
            Self::ClockPomoShortBreak => nearest_preset_index(&[3, 5, 10, 15], cfg.clock_pomo_short_break_min),
            Self::ClockPomoLongBreak => nearest_preset_index(&[10, 15, 20, 30], cfg.clock_pomo_long_break_min),
            Self::AiQuotaExpandMode => WidgetExpandMode::ALL
                .iter()
                .position(|&m| m == cfg.ai_quota_expand_mode)
                .unwrap_or(0),
            Self::AiQuotaStyle => crate::ai_monitor::AiCompactStyle::ALL
                .iter()
                .position(|&s| s == cfg.ai_quota_style)
                .unwrap_or(0),
            Self::AiQuotaExpandedStyle => crate::ai_monitor::AiExpandedStyle::ALL
                .iter()
                .position(|&s| s == cfg.ai_quota_expanded_style)
                .unwrap_or(0),
            Self::AiQuotaRefreshInterval => nearest_preset_index(&[30, 60, 120, 300], cfg.ai_quota_refresh_secs),
            Self::FileRelayExpandMode => WidgetExpandMode::ALL
                .iter()
                .position(|&m| m == cfg.file_relay_expand_mode)
                .unwrap_or(0),
            Self::FileRelayStyle => match cfg.file_relay_style {
                crate::file_relay::FileRelayCompactStyle::IconCount => 0,
                crate::file_relay::FileRelayCompactStyle::IconOnly => 1,
            },
            Self::CalendarRepeat | Self::CalendarDuration | Self::ResourceGpu => 0,
        }
    }

    fn apply_index(self, idx: usize, cfg: &mut AppConfig) -> bool {
        match self {
            Self::ThemeMode => {
                let v = match idx {
                    1 => ThemeMode::Dark,
                    2 => ThemeMode::Light,
                    _ => ThemeMode::Auto,
                };
                if cfg.theme_mode != v {
                    cfg.theme_mode = v;
                    return true;
                }
            }
            Self::AcrylicBorderOpacity => {
                if !matches!(cfg.material, GlassMaterial::Acrylic | GlassMaterial::Solid)
                    || idx >= self.options().len()
                {
                    return false;
                }
                let percent = idx as u32 * ACRYLIC_BORDER_OPACITY_STEP;
                let target = if cfg.material == GlassMaterial::Solid {
                    &mut cfg.solid_border_opacity_percent
                } else {
                    &mut cfg.acrylic_border_opacity_percent
                };
                if *target != percent {
                    *target = percent;
                    return true;
                }
            }
            Self::ManualScale => {
                let pcts = [100u32, 125, 150, 175, 200, 225, 250];
                let v = pcts.get(idx).copied().unwrap_or(100);
                if cfg.manual_scale_percent != v {
                    cfg.manual_scale_percent = v;
                    return true;
                }
            }
            Self::ExpandTrigger => {
                let v = if idx == 0 { ExpandTrigger::Hover } else { ExpandTrigger::Click };
                if cfg.expand_trigger != v {
                    cfg.expand_trigger = v;
                    return true;
                }
            }
            Self::ExpandDelay => {
                let v = EXPAND_DELAY_PRESETS_MS.get(idx).copied().unwrap_or(100);
                if cfg.expand_delay_ms != v {
                    cfg.expand_delay_ms = v;
                    return true;
                }
            }
            Self::CollapseTrigger => {
                let v = if idx == 0 { CollapseTrigger::Leave } else { CollapseTrigger::ClickOutside };
                if cfg.collapse_trigger != v {
                    cfg.collapse_trigger = v;
                    return true;
                }
            }
            Self::CollapseDelay => {
                let v = COLLAPSE_DELAY_PRESETS_MS.get(idx).copied().unwrap_or(300);
                if cfg.collapse_delay_ms != v {
                    cfg.collapse_delay_ms = v;
                    return true;
                }
            }
            Self::AutoHideAction => {
                let action = match idx {
                    0 => AutoHideAction::SwitchToIdle,
                    1 => AutoHideAction::HideWhenPaused,
                    2 => AutoHideAction::HideWithoutMedia,
                    _ => return false,
                };
                if cfg.auto_hide_action != action {
                    cfg.auto_hide_action = action;
                    return true;
                }
            }
            Self::IdleContent => {
                let v = match idx {
                    0 => IdleContent::Time,
                    1 => IdleContent::Blank,
                    _ => IdleContent::Xiaoyu,
                };
                if cfg.idle_content != v {
                    cfg.idle_content = v;
                    return true;
                }
            }
            Self::TimeFormat => {
                let v = idx == 0;
                if cfg.use_24h_time != v {
                    cfg.use_24h_time = v;
                    return true;
                }
            }
            Self::IdleTimeStyle => {
                let v = match idx {
                    0 => IdleTimeStyle::MonthDayCn,
                    1 => IdleTimeStyle::MonthDayCnSeconds,
                    2 => IdleTimeStyle::YearMonthDaySlash,
                    3 => IdleTimeStyle::MonthDaySlash,
                    4 => IdleTimeStyle::YearMonthDayDash,
                    5 => IdleTimeStyle::MonthDayWeek,
                    6 => IdleTimeStyle::TimeOnly,
                    7 => IdleTimeStyle::TimeSecondsOnly,
                    _ => return false,
                };
                if cfg.idle_time_style != v {
                    cfg.idle_time_style = v;
                    return true;
                }
            }
            Self::SideIdleContent => {
                let v = match idx {
                    0 => SideIdleContent::Xiaoyu,
                    1 => SideIdleContent::Blank,
                    _ => return false,
                };
                if cfg.side_idle_content != v {
                    cfg.side_idle_content = v;
                    return true;
                }
            }
            Self::ToastSound => {
                let v = match idx {
                    1 => ToastSound::Crisp,
                    2 => ToastSound::Gentle,
                    3 => ToastSound::Mute,
                    _ => ToastSound::Telegram,
                };
                if cfg.toast_sound != v {
                    cfg.toast_sound = v;
                    crate::toast::play_toast_sound(cfg.toast_sound, cfg.toast_volume_percent);
                    return true;
                }
            }
            Self::ToastVolume => {
                let vols = [10u32, 25, 50, 75, 100];
                let v = vols.get(idx).copied().unwrap_or(50);
                if cfg.toast_volume_percent != v {
                    cfg.toast_volume_percent = v;
                    crate::toast::play_toast_sound(cfg.toast_sound, cfg.toast_volume_percent);
                    return true;
                }
            }
            Self::UpdateChannel => {
                let v = if idx == 1 {
                    UpdateChannel::Beta
                } else {
                    UpdateChannel::Stable
                };
                if cfg.update_channel != v {
                    cfg.update_channel = v;
                    return true;
                }
            }
            Self::IslandPosition => {
                let Some(&v) = IslandPosition::OPTIONS.get(idx) else {
                    return false;
                };
                if cfg.island_position != v {
                    cfg.island_position = v;
                    return true;
                }
            }
            Self::TargetMonitor | Self::SmtcSession | Self::ResourceGpu | Self::GameProcessPicker | Self::MediaKeptWidgets => {}
            Self::FullscreenBehavior => {
                let v = match idx { 1 => FullscreenBehavior::GameMode, 2 => FullscreenBehavior::HideAll, _ => FullscreenBehavior::Off };
                if cfg.fullscreen_behavior != v { cfg.fullscreen_behavior = v; return true; }
            }
            Self::LyricSourceMode => {
                let v = if idx == 0 {
                    LyricSourceMode::Auto
                } else {
                    LyricSourceMode::Manual
                };
                if cfg.lyrics_source_mode != v {
                    cfg.lyrics_source_mode = v;
                    return true;
                }
            }
            Self::LyricManualSource => {
                let v = match idx {
                    1 => LyricSource::Netease,
                    2 => LyricSource::LrcLib,
                    3 => LyricSource::Kugou,
                    4 => LyricSource::Kuwo,
                    _ => LyricSource::QqMusic,
                };
                if cfg.lyrics_manual_source != v {
                    cfg.lyrics_manual_source = v;
                    return true;
                }
            }
            Self::LyricTransition => {
                if cfg.performance_mode {
                    return false;
                }
                if cfg.dual_line_lyrics {
                    if cfg.lyric_transition != LyricTransition::LineCarousel {
                        cfg.lyric_transition = LyricTransition::LineCarousel;
                        return true;
                    }
                    return false;
                }
                let v = match idx {
                    1 => LyricTransition::Slide,
                    2 => LyricTransition::Blur,
                    3 => LyricTransition::SlideWave,
                    4 => LyricTransition::SlideWaveBlur,
                    5 => LyricTransition::SlideWaveScale,
                    _ => LyricTransition::SlideBlur,
                };
                if cfg.lyric_transition != v {
                    cfg.lyric_transition = v;
                    cfg.lyric_transition_fallback = v;
                    return true;
                }
            }
            Self::WeatherProvider => {
                if let Some(&v) = WeatherProvider::ALL.get(idx) {
                    if cfg.weather_provider != v {
                        cfg.weather_provider = v;
                        return true;
                    }
                }
            }
            Self::WeatherLocationMode => {
                let auto = idx == 0;
                if cfg.weather_auto_location != auto {
                    cfg.weather_auto_location = auto;
                    return true;
                }
            }
            Self::WeatherPrimaryLayout => {
                if let Some(&v) = WeatherPrimaryLayout::ALL.get(idx) {
                    if cfg.weather_primary_layout != v {
                        cfg.weather_primary_layout = v;
                        return true;
                    }
                }
            }
            Self::WeatherExtraMetric => {
                if let Some(&v) = WeatherExtraMetric::ALL.get(idx) {
                    if cfg.weather_extra_metric != v {
                        cfg.weather_extra_metric = v;
                        return true;
                    }
                }
            }
            Self::ResourceExpandedStyle => {
                if let Some(&v) = ResourceExpandedStyle::ALL.get(idx) {
                    if cfg.resource_expanded_style != v {
                        cfg.resource_expanded_style = v;
                        return true;
                    }
                }
            }
            Self::NetworkExpandedStyle => {
                if let Some(&v) = NetworkExpandedStyle::ALL.get(idx) {
                    if cfg.network_expanded_style != v {
                        cfg.network_expanded_style = v;
                        return true;
                    }
                }
            }
            Self::WeatherExpandedStyle => {
                if let Some(&v) = WeatherExpandedStyle::ALL.get(idx) {
                    if cfg.weather_expanded_style != v {
                        cfg.weather_expanded_style = v;
                        return true;
                    }
                }
            }
            Self::ClipboardExpandedStyle => {
                if let Some(&v) = ClipboardExpandedStyle::ALL.get(idx) {
                    if cfg.clipboard_expanded_style != v {
                        cfg.clipboard_expanded_style = v;
                        return true;
                    }
                }
            }
            Self::BatteryExpandedStyle => {
                if let Some(&v) = BatteryExpandedStyle::ALL.get(idx) {
                    if cfg.battery_expanded_style != v {
                        cfg.battery_expanded_style = v;
                        return true;
                    }
                }
            }
            Self::ClipboardMaxItems => {
                if let Some(&v) = [10u32, 20, 30, 50].get(idx) {
                    if cfg.clipboard_max_items != v {
                        cfg.clipboard_max_items = v;
                        return true;
                    }
                }
            }
            Self::ResourceExpandMode => {
                if let Some(&v) = WidgetExpandMode::ALL.get(idx) {
                    if cfg.resource_expand_mode != v {
                        cfg.resource_expand_mode = v;
                        return true;
                    }
                }
            }
            Self::NetworkExpandMode => {
                if let Some(&v) = WidgetExpandMode::ALL.get(idx) {
                    if cfg.network_expand_mode != v {
                        cfg.network_expand_mode = v;
                        return true;
                    }
                }
            }
            Self::WeatherExpandMode => {
                if let Some(&v) = WidgetExpandMode::ALL.get(idx) {
                    if cfg.weather_expand_mode != v {
                        cfg.weather_expand_mode = v;
                        return true;
                    }
                }
            }
            Self::ClipboardExpandMode => {
                if let Some(&v) = WidgetExpandMode::ALL.get(idx) {
                    if cfg.clipboard_expand_mode != v {
                        cfg.clipboard_expand_mode = v;
                        return true;
                    }
                }
            }
            Self::BatteryExpandMode => {
                if let Some(&v) = WidgetExpandMode::ALL.get(idx) {
                    if cfg.battery_expand_mode != v {
                        cfg.battery_expand_mode = v;
                        return true;
                    }
                }
            }
            Self::CalendarExpandMode => {
                if let Some(&v) = WidgetExpandMode::ALL.get(idx) {
                    if cfg.calendar_expand_mode != v {
                        cfg.calendar_expand_mode = v;
                        return true;
                    }
                }
            }
            Self::ClockExpandMode => {
                if let Some(&v) = WidgetExpandMode::ALL.get(idx) {
                    if cfg.clock_expand_mode != v {
                        cfg.clock_expand_mode = v;
                        return true;
                    }
                }
            }
            Self::ClockStyle => {
                let v = crate::clock::ClockWidgetStyle::from_index(idx);
                if cfg.clock_style != v {
                    cfg.clock_style = v;
                    return true;
                }
            }
            Self::ClockAlarmRingtone => {
                let v = crate::clock::AlarmRingtone::from_index(idx);
                if cfg.clock_alarm_ringtone != v {
                    cfg.clock_alarm_ringtone = v;
                    return true;
                }
            }
            Self::ClockPomoFocus => {
                const P: [u32; 6] = [15, 20, 25, 30, 45, 60];
                if let Some(&v) = P.get(idx) {
                    if cfg.clock_pomo_focus_min != v {
                        cfg.clock_pomo_focus_min = v;
                        return true;
                    }
                }
            }
            Self::ClockPomoShortBreak => {
                const P: [u32; 4] = [3, 5, 10, 15];
                if let Some(&v) = P.get(idx) {
                    if cfg.clock_pomo_short_break_min != v {
                        cfg.clock_pomo_short_break_min = v;
                        return true;
                    }
                }
            }
            Self::ClockPomoLongBreak => {
                const P: [u32; 4] = [10, 15, 20, 30];
                if let Some(&v) = P.get(idx) {
                    if cfg.clock_pomo_long_break_min != v {
                        cfg.clock_pomo_long_break_min = v;
                        return true;
                    }
                }
            }
            Self::AiQuotaExpandMode => {
                if let Some(&v) = WidgetExpandMode::ALL.get(idx) {
                    if cfg.ai_quota_expand_mode != v {
                        cfg.ai_quota_expand_mode = v;
                        return true;
                    }
                }
            }
            Self::AiQuotaStyle => {
                if let Some(&v) = crate::ai_monitor::AiCompactStyle::ALL.get(idx) {
                    if cfg.ai_quota_style != v {
                        cfg.ai_quota_style = v;
                        return true;
                    }
                }
            }
            Self::AiQuotaExpandedStyle => {
                if let Some(&v) = crate::ai_monitor::AiExpandedStyle::ALL.get(idx) {
                    if cfg.ai_quota_expanded_style != v {
                        cfg.ai_quota_expanded_style = v;
                        return true;
                    }
                }
            }
            Self::AiQuotaRefreshInterval => {
                const P: [u32; 4] = [30, 60, 120, 300];
                if let Some(&v) = P.get(idx) {
                    if cfg.ai_quota_refresh_secs != v {
                        cfg.ai_quota_refresh_secs = v;
                        return true;
                    }
                }
            }
            Self::FileRelayExpandMode => {
                if let Some(&v) = WidgetExpandMode::ALL.get(idx) {
                    if cfg.file_relay_expand_mode != v {
                        cfg.file_relay_expand_mode = v;
                        return true;
                    }
                }
            }
            Self::FileRelayStyle => {
                let v = if idx == 1 {
                    crate::file_relay::FileRelayCompactStyle::IconOnly
                } else {
                    crate::file_relay::FileRelayCompactStyle::IconCount
                };
                if cfg.file_relay_style != v {
                    cfg.file_relay_style = v;
                    return true;
                }
            }
            Self::Language => {
                let v = match idx {
                    1 => AppLanguage::ZhCn,
                    2 => AppLanguage::ZhTw,
                    3 => AppLanguage::EnUs,
                    _ => AppLanguage::Auto,
                };
                if cfg.language != v {
                    cfg.language = v;
                    crate::i18n::set_language(v);
                    return true;
                }
            }
            Self::UiFont | Self::CalendarRepeat | Self::CalendarDuration => {}
        }
        false
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HotkeySlot {
    ToggleVisible,
    ToggleExpand,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResetField {
    StartAtSignIn,
    HideInFullscreen,
    HideFromCapture,
    ClipboardAutoPaste,
    AutoCheckUpdates,
    UpdateChannel,
    Language,
    UiFont,
    ToastEnabled,
    ToastCometBorder,
    ToastSound,
    ToastVolume,
    SeasonalDecor,
    PerformanceMode,
    BlurStrength,
    GlassOpacity,
    AcrylicBorder,
    LiquidGlassBg,
    LiquidGlassSpecular,
    LiquidGlassRefraction,
    LiquidGlassMagnify,
    SolidOpacity,
    TransitionBlur,
    CoverAccent,
    ThemeMode,
    AutoScale,
    ManualScale,
    CompactTitle,
    SmtcAutoSelect,
    SmtcManualSession,
    Visualizer,
    HideWidgetsDuringMedia,
    AutoHideAction,
    IdleContent,
    IdleDateTime,
    LyricsEnabled,
    WordByWordLyrics,
    DualLineLyrics,
    LyricsOffset,
    LyricSourceMode,
    LyricManualSource,
    LyricTransition,
    BrowserLyricsAutoAlign,
    BrowserUiaUrlProbe,
    BrowserBridgeEnabled,
    ExpandTrigger,
    CollapseTrigger,
    MousePassthrough,
    HotkeyToggleVisible,
    HotkeyToggleExpand,
    GameModeProcesses,
    WidgetExpandEnabled,
    TargetMonitor,
    IslandPosition,
    TopOffset,
    BottomOffset,
    ExpandedWidth,
    SpringStiffness,
    SpringBounce,
    ResourceWidgetEnabled,
    ResourceShowCpu,
    ResourceShowGpu,
    ResourceGpu,
    ResourceShowRam,
    ResourceStyle,
    ResourceExpandedStyle,
    NetworkWidgetEnabled,
    NetworkShowDownload,
    NetworkShowUpload,
    NetworkStyle,
    NetworkExpandedStyle,
    WeatherWidgetEnabled,
    WeatherProvider,
    WeatherLocation,
    WeatherPrimaryLayout,
    WeatherExtraMetric,
    WeatherExpandedStyle,
    ClipboardWidgetEnabled,
    ClipboardStyle,
    ClipboardExpandedStyle,
    ClipboardMaxItems,
    BatteryWidgetEnabled,
    BatteryStyle,
    BatteryExpandedStyle,
    CalendarWidgetEnabled,
    ClockWidgetEnabled,
    ClockStyle,
    ClockAlarmSound,
    ClockAlarmRingtone,
    ClockAlarmCustomAudio,
    ClockAlarmVolume,
    ClockWorldCities,
    ClockPomoFocus,
    ClockPomoShortBreak,
    ClockPomoLongBreak,
    ClockPomoAutoNext,
    AiQuotaWidgetEnabled,
    AiQuotaStyle,
    AiQuotaExpandedStyle,
    AiQuotaRefreshInterval,
    FileRelayWidgetEnabled,
    FileRelayStyle,
    FileRelayMoveOnDrag,
}

impl ResetField {
    fn is_modified(self, cfg: &AppConfig) -> bool {
        let def = AppConfig::default();
        match self {
            Self::StartAtSignIn => crate::desktop::starts_at_sign_in(),
            Self::HideInFullscreen => cfg.fullscreen_behavior != def.fullscreen_behavior,
            Self::HideFromCapture => cfg.hide_from_capture,
            Self::ClipboardAutoPaste => cfg.clipboard_auto_paste,
            Self::AutoCheckUpdates => cfg.auto_check_updates != def.auto_check_updates,
            Self::UpdateChannel => cfg.update_channel != def.update_channel,
            Self::Language => cfg.language != def.language,
            Self::UiFont => {
                cfg.ui_font_family != def.ui_font_family
                    || cfg.ui_font_size_px != def.ui_font_size_px
            }
            Self::ToastEnabled => cfg.toast_enabled != def.toast_enabled,
            Self::ToastCometBorder => {
                !cfg.performance_mode && cfg.toast_comet_border != def.toast_comet_border
            }
            Self::ToastSound => cfg.toast_sound != def.toast_sound,
            Self::ToastVolume => cfg.toast_volume_percent != def.toast_volume_percent,
            Self::SeasonalDecor => {
                !cfg.performance_mode && cfg.seasonal_decor != def.seasonal_decor
            }
            Self::PerformanceMode => cfg.performance_mode != def.performance_mode,
            Self::BlurStrength => cfg.blur_strength != def.blur_strength,
            Self::GlassOpacity => cfg.glass_opacity != def.glass_opacity,
            Self::AcrylicBorder => {
                if cfg.material == GlassMaterial::Solid {
                    cfg.solid_border != def.solid_border
                        || cfg.solid_border_opacity_percent != def.solid_border_opacity_percent
                } else {
                    cfg.acrylic_border != def.acrylic_border
                        || cfg.acrylic_border_opacity_percent != def.acrylic_border_opacity_percent
                }
            }
            Self::LiquidGlassBg => {
                cfg.liquid_glass_bg_enabled != def.liquid_glass_bg_enabled
                    || (cfg.liquid_glass_bg_opacity - def.liquid_glass_bg_opacity).abs() > 0.005
            }
            Self::LiquidGlassSpecular => {
                cfg.liquid_glass_specular_enabled != def.liquid_glass_specular_enabled
                    || (cfg.liquid_glass_specular_strength - def.liquid_glass_specular_strength)
                        .abs()
                        > 0.005
            }
            Self::LiquidGlassRefraction => {
                cfg.liquid_glass_refraction_enabled != def.liquid_glass_refraction_enabled
                    || (cfg.liquid_glass_refraction_strength
                        - def.liquid_glass_refraction_strength)
                        .abs()
                        > 0.005
            }
            Self::LiquidGlassMagnify => {
                cfg.liquid_glass_magnify_enabled != def.liquid_glass_magnify_enabled
                    || (cfg.liquid_glass_magnify_scale - def.liquid_glass_magnify_scale).abs()
                        > 0.005
            }
            Self::SolidOpacity => (cfg.solid_opacity - def.solid_opacity).abs() > 0.005,
            Self::TransitionBlur => cfg.transition_blur != def.transition_blur,
            Self::CoverAccent => cfg.accent_from_cover != def.accent_from_cover,
            Self::ThemeMode => cfg.theme_mode != def.theme_mode,
            Self::AutoScale => cfg.auto_scale != def.auto_scale,
            Self::ManualScale => cfg.manual_scale_percent != def.manual_scale_percent,
            Self::CompactTitle => cfg.show_compact_title != def.show_compact_title,
            Self::SmtcAutoSelect => cfg.smtc_auto_select != def.smtc_auto_select,
            Self::SmtcManualSession => cfg.smtc_manual_source_ids != def.smtc_manual_source_ids,
            Self::Visualizer => cfg.show_visualizer != def.show_visualizer,
            Self::HideWidgetsDuringMedia => {
                cfg.hide_widgets_during_media != def.hide_widgets_during_media
                    || cfg.media_kept_widgets != def.media_kept_widgets
            }
            Self::AutoHideAction => cfg.auto_hide_action != def.auto_hide_action,
            Self::IdleContent => {
                if cfg.island_position.is_side() {
                    cfg.side_idle_content != def.side_idle_content
                } else {
                    cfg.idle_content != def.idle_content
                }
            }
            Self::IdleDateTime => {
                cfg.use_24h_time != def.use_24h_time
                    || cfg.idle_time_style != def.idle_time_style
            }
            Self::LyricsEnabled => cfg.lyrics_enabled != def.lyrics_enabled,
            Self::WordByWordLyrics => cfg.word_by_word_lyrics != def.word_by_word_lyrics,
            Self::DualLineLyrics => cfg.dual_line_lyrics != def.dual_line_lyrics,
            Self::LyricsOffset => (cfg.lyrics_offset_secs - def.lyrics_offset_secs).abs() > 0.01,
            Self::LyricSourceMode => cfg.lyrics_source_mode != def.lyrics_source_mode,
            Self::LyricManualSource => cfg.lyrics_manual_source != def.lyrics_manual_source,
            Self::LyricTransition => {
                !cfg.performance_mode
                    && !cfg.dual_line_lyrics
                    && cfg.lyric_transition != def.lyric_transition
            }
            Self::BrowserLyricsAutoAlign => {
                cfg.browser_lyrics_auto_align != def.browser_lyrics_auto_align
            }
            Self::BrowserUiaUrlProbe => cfg.browser_uia_url_probe != def.browser_uia_url_probe,
            Self::BrowserBridgeEnabled => cfg.browser_bridge_enabled != def.browser_bridge_enabled,
            Self::ExpandTrigger => {
                cfg.expand_trigger != def.expand_trigger || cfg.expand_delay_ms != def.expand_delay_ms
            }
            Self::CollapseTrigger => {
                cfg.collapse_trigger != def.collapse_trigger
                    || cfg.collapse_delay_ms != def.collapse_delay_ms
            }
            Self::MousePassthrough => cfg.mouse_passthrough != def.mouse_passthrough,
            Self::HotkeyToggleVisible => cfg.hotkey_toggle_visible != def.hotkey_toggle_visible,
            Self::HotkeyToggleExpand => cfg.hotkey_toggle_expand != def.hotkey_toggle_expand,
            Self::GameModeProcesses => cfg.game_mode_processes != def.game_mode_processes,
            Self::WidgetExpandEnabled => cfg.widget_expand_enabled != def.widget_expand_enabled,
            Self::TargetMonitor => !cfg.target_monitor_id.is_empty(),
            Self::IslandPosition => cfg.island_position != def.island_position,
            Self::TopOffset => (cfg.top_offset - def.top_offset).abs() > 0.1,
            Self::BottomOffset => (cfg.bottom_offset - def.bottom_offset).abs() > 0.1,
            Self::ExpandedWidth => (cfg.expanded_width - def.expanded_width).abs() > 0.1,
            Self::SpringStiffness => (cfg.spring_stiffness - def.spring_stiffness).abs() > 0.1,
            Self::SpringBounce => cfg.spring_bounce != def.spring_bounce,
            Self::ResourceWidgetEnabled => {
                cfg.resource_widget_enabled != def.resource_widget_enabled
                    || (cfg.widget_expand_enabled
                        && cfg.resource_expand_mode != def.resource_expand_mode)
            }
            Self::ResourceShowCpu => cfg.resource_show_cpu != def.resource_show_cpu,
            Self::ResourceShowGpu => cfg.resource_show_gpu != def.resource_show_gpu,
            Self::ResourceGpu => !cfg.resource_gpu_id.is_empty(),
            Self::ResourceShowRam => cfg.resource_show_ram != def.resource_show_ram,
            Self::ResourceStyle => cfg.resource_style != def.resource_style,
            Self::ResourceExpandedStyle => {
                cfg.resource_expanded_style != def.resource_expanded_style
            }
            Self::NetworkWidgetEnabled => {
                cfg.network_widget_enabled != def.network_widget_enabled
                    || (cfg.widget_expand_enabled
                        && cfg.network_expand_mode != def.network_expand_mode)
            }
            Self::NetworkShowDownload => cfg.network_show_download != def.network_show_download,
            Self::NetworkShowUpload => cfg.network_show_upload != def.network_show_upload,
            Self::NetworkStyle => cfg.network_style != def.network_style,
            Self::NetworkExpandedStyle => cfg.network_expanded_style != def.network_expanded_style,
            Self::WeatherWidgetEnabled => {
                cfg.weather_widget_enabled != def.weather_widget_enabled
                    || (cfg.widget_expand_enabled
                        && cfg.weather_expand_mode != def.weather_expand_mode)
            }
            Self::WeatherProvider => cfg.weather_provider != def.weather_provider,
            Self::WeatherLocation => {
                cfg.weather_auto_location != def.weather_auto_location
                    || !cfg.weather_city_name.is_empty()
            }
            Self::WeatherPrimaryLayout => {
                cfg.weather_primary_layout != def.weather_primary_layout
            }
            Self::WeatherExtraMetric => cfg.weather_extra_metric != def.weather_extra_metric,
            Self::WeatherExpandedStyle => cfg.weather_expanded_style != def.weather_expanded_style,
            Self::ClipboardWidgetEnabled => {
                cfg.clipboard_widget_enabled != def.clipboard_widget_enabled
                    || (cfg.widget_expand_enabled
                        && cfg.clipboard_expand_mode != def.clipboard_expand_mode)
            }
            Self::ClipboardStyle => cfg.clipboard_style != def.clipboard_style,
            Self::ClipboardExpandedStyle => {
                cfg.clipboard_expanded_style != def.clipboard_expanded_style
            }
            Self::ClipboardMaxItems => cfg.clipboard_max_items != def.clipboard_max_items,
            Self::BatteryWidgetEnabled => {
                cfg.battery_widget_enabled != def.battery_widget_enabled
                    || (cfg.widget_expand_enabled
                        && cfg.battery_expand_mode != def.battery_expand_mode)
            }
            Self::BatteryStyle => cfg.battery_style != def.battery_style,
            Self::BatteryExpandedStyle => {
                cfg.battery_expanded_style != def.battery_expanded_style
            }
            Self::CalendarWidgetEnabled => {
                cfg.calendar_widget_enabled != def.calendar_widget_enabled
                    || (cfg.widget_expand_enabled
                        && cfg.calendar_expand_mode != def.calendar_expand_mode)
            }
            Self::ClockWidgetEnabled => {
                cfg.clock_widget_enabled != def.clock_widget_enabled
                    || (cfg.widget_expand_enabled
                        && cfg.clock_expand_mode != def.clock_expand_mode)
            }
            Self::ClockStyle => cfg.clock_style != def.clock_style,
            Self::ClockAlarmSound => cfg.clock_alarm_sound != def.clock_alarm_sound,
            Self::ClockAlarmRingtone => cfg.clock_alarm_ringtone != def.clock_alarm_ringtone,
            Self::ClockAlarmCustomAudio => !cfg.clock_alarm_custom_path.is_empty(),
            Self::ClockAlarmVolume => cfg.clock_alarm_volume_percent != def.clock_alarm_volume_percent,
            Self::ClockWorldCities => {
                cfg.clock_world_cities != def.clock_world_cities
                    || cfg.clock_default_city != def.clock_default_city
            }
            Self::ClockPomoFocus => cfg.clock_pomo_focus_min != def.clock_pomo_focus_min,
            Self::ClockPomoShortBreak => cfg.clock_pomo_short_break_min != def.clock_pomo_short_break_min,
            Self::ClockPomoLongBreak => cfg.clock_pomo_long_break_min != def.clock_pomo_long_break_min,
            Self::ClockPomoAutoNext => cfg.clock_pomo_auto_next != def.clock_pomo_auto_next,
            Self::AiQuotaWidgetEnabled => {
                cfg.ai_quota_widget_enabled != def.ai_quota_widget_enabled
                    || (cfg.widget_expand_enabled
                        && cfg.ai_quota_expand_mode != def.ai_quota_expand_mode)
            }
            Self::AiQuotaStyle => cfg.ai_quota_style != def.ai_quota_style,
            Self::AiQuotaExpandedStyle => cfg.ai_quota_expanded_style != def.ai_quota_expanded_style,
            Self::AiQuotaRefreshInterval => cfg.ai_quota_refresh_secs != def.ai_quota_refresh_secs,
            Self::FileRelayWidgetEnabled => {
                cfg.file_relay_widget_enabled != def.file_relay_widget_enabled
                    || (cfg.widget_expand_enabled
                        && cfg.file_relay_expand_mode != def.file_relay_expand_mode)
            }
            Self::FileRelayStyle => cfg.file_relay_style != def.file_relay_style,
            Self::FileRelayMoveOnDrag => cfg.file_relay_move_on_drag != def.file_relay_move_on_drag,
        }
    }

    fn reset(self, cfg: &mut AppConfig) -> bool {
        if !self.is_modified(cfg) {
            return false;
        }
        let def = AppConfig::default();
        match self {
            Self::StartAtSignIn | Self::HideFromCapture => return false,
            Self::HideInFullscreen => cfg.fullscreen_behavior = def.fullscreen_behavior,
            Self::ClipboardAutoPaste => cfg.clipboard_auto_paste = false,
            Self::AutoCheckUpdates => cfg.auto_check_updates = def.auto_check_updates,
            Self::UpdateChannel => cfg.update_channel = def.update_channel,
            Self::Language => {
                cfg.language = def.language;
                crate::i18n::set_language(cfg.language);
            }
            Self::UiFont => {
                cfg.ui_font_family = def.ui_font_family;
                cfg.ui_font_size_px = def.ui_font_size_px;
            }
            Self::ToastEnabled => cfg.toast_enabled = def.toast_enabled,
            Self::ToastCometBorder => {
                if !cfg.performance_mode {
                    cfg.toast_comet_border = def.toast_comet_border;
                }
            }
            Self::ToastSound => cfg.toast_sound = def.toast_sound,
            Self::ToastVolume => cfg.toast_volume_percent = def.toast_volume_percent,
            Self::SeasonalDecor => {
                if !cfg.performance_mode {
                    cfg.seasonal_decor = def.seasonal_decor;
                }
            }
            Self::PerformanceMode => cfg.performance_mode = def.performance_mode,
            Self::BlurStrength => cfg.blur_strength = def.blur_strength,
            Self::GlassOpacity => cfg.glass_opacity = def.glass_opacity,
            Self::AcrylicBorder => {
                if cfg.material == GlassMaterial::Solid {
                    cfg.solid_border = def.solid_border;
                    cfg.solid_border_opacity_percent = def.solid_border_opacity_percent;
                } else {
                    cfg.acrylic_border = def.acrylic_border;
                    cfg.acrylic_border_opacity_percent = def.acrylic_border_opacity_percent;
                }
            }
            Self::LiquidGlassBg => {
                cfg.liquid_glass_bg_enabled = def.liquid_glass_bg_enabled;
                cfg.liquid_glass_bg_opacity = def.liquid_glass_bg_opacity;
            }
            Self::LiquidGlassSpecular => {
                cfg.liquid_glass_specular_enabled = def.liquid_glass_specular_enabled;
                cfg.liquid_glass_specular_strength = def.liquid_glass_specular_strength;
            }
            Self::LiquidGlassRefraction => {
                cfg.liquid_glass_refraction_enabled = def.liquid_glass_refraction_enabled;
                cfg.liquid_glass_refraction_strength = def.liquid_glass_refraction_strength;
            }
            Self::LiquidGlassMagnify => {
                cfg.liquid_glass_magnify_enabled = def.liquid_glass_magnify_enabled;
                cfg.liquid_glass_magnify_scale = def.liquid_glass_magnify_scale;
            }
            Self::SolidOpacity => cfg.solid_opacity = def.solid_opacity,
            Self::TransitionBlur => cfg.transition_blur = def.transition_blur,
            Self::CoverAccent => cfg.accent_from_cover = def.accent_from_cover,
            Self::ThemeMode => cfg.theme_mode = def.theme_mode,
            Self::AutoScale => cfg.auto_scale = def.auto_scale,
            Self::ManualScale => cfg.manual_scale_percent = def.manual_scale_percent,
            Self::CompactTitle => cfg.show_compact_title = def.show_compact_title,
            Self::SmtcAutoSelect => cfg.smtc_auto_select = def.smtc_auto_select,
            Self::SmtcManualSession => cfg.smtc_manual_source_ids.clone_from(&def.smtc_manual_source_ids),
            Self::Visualizer => cfg.show_visualizer = def.show_visualizer,
            Self::HideWidgetsDuringMedia => {
                cfg.hide_widgets_during_media = def.hide_widgets_during_media;
                cfg.media_kept_widgets.clone_from(&def.media_kept_widgets);
            }
            Self::AutoHideAction => cfg.auto_hide_action = def.auto_hide_action,
            Self::IdleContent => {
                if cfg.island_position.is_side() {
                    cfg.side_idle_content = def.side_idle_content;
                } else {
                    cfg.idle_content = def.idle_content;
                }
            }
            Self::IdleDateTime => {
                cfg.use_24h_time = def.use_24h_time;
                cfg.idle_time_style = def.idle_time_style;
            }
            Self::LyricsEnabled => cfg.lyrics_enabled = def.lyrics_enabled,
            Self::WordByWordLyrics => cfg.word_by_word_lyrics = def.word_by_word_lyrics,
            Self::DualLineLyrics => cfg.dual_line_lyrics = def.dual_line_lyrics,
            Self::LyricsOffset => cfg.lyrics_offset_secs = def.lyrics_offset_secs,
            Self::LyricSourceMode => cfg.lyrics_source_mode = def.lyrics_source_mode,
            Self::LyricManualSource => cfg.lyrics_manual_source = def.lyrics_manual_source,
            Self::LyricTransition => {
                if cfg.performance_mode || cfg.dual_line_lyrics {
                    return false;
                }
                cfg.lyric_transition = def.lyric_transition;
            }
            Self::BrowserLyricsAutoAlign => {
                cfg.browser_lyrics_auto_align = def.browser_lyrics_auto_align;
            }
            Self::BrowserUiaUrlProbe => {
                cfg.browser_uia_url_probe = def.browser_uia_url_probe;
            }
            Self::BrowserBridgeEnabled => {
                cfg.browser_bridge_enabled = def.browser_bridge_enabled;
            }
            Self::ExpandTrigger => {
                cfg.expand_trigger = def.expand_trigger;
                cfg.expand_delay_ms = def.expand_delay_ms;
            }
            Self::CollapseTrigger => {
                cfg.collapse_trigger = def.collapse_trigger;
                cfg.collapse_delay_ms = def.collapse_delay_ms;
            }
            Self::MousePassthrough => cfg.mouse_passthrough = def.mouse_passthrough,
            Self::HotkeyToggleVisible => cfg.hotkey_toggle_visible.clear(),
            Self::HotkeyToggleExpand => cfg.hotkey_toggle_expand.clear(),
            Self::GameModeProcesses => cfg.game_mode_processes = def.game_mode_processes,
            Self::WidgetExpandEnabled => cfg.widget_expand_enabled = def.widget_expand_enabled,
            Self::TargetMonitor => cfg.target_monitor_id = def.target_monitor_id,
            Self::IslandPosition => cfg.island_position = def.island_position,
            Self::TopOffset => cfg.top_offset = def.top_offset,
            Self::BottomOffset => cfg.bottom_offset = def.bottom_offset,
            Self::ExpandedWidth => cfg.expanded_width = def.expanded_width,
            Self::SpringStiffness => cfg.spring_stiffness = def.spring_stiffness,
            Self::SpringBounce => cfg.spring_bounce = def.spring_bounce,
            Self::ResourceWidgetEnabled => {
                cfg.set_widget_enabled(WidgetKind::Resource, def.resource_widget_enabled);
                cfg.resource_expand_mode = def.resource_expand_mode;
            }
            Self::ResourceShowCpu => cfg.resource_show_cpu = def.resource_show_cpu,
            Self::ResourceShowGpu => cfg.resource_show_gpu = def.resource_show_gpu,
            Self::ResourceGpu => cfg.resource_gpu_id = def.resource_gpu_id,
            Self::ResourceShowRam => cfg.resource_show_ram = def.resource_show_ram,
            Self::ResourceStyle => cfg.resource_style = def.resource_style,
            Self::ResourceExpandedStyle => {
                cfg.resource_expanded_style = def.resource_expanded_style
            }
            Self::NetworkWidgetEnabled => {
                cfg.set_widget_enabled(WidgetKind::Network, def.network_widget_enabled);
                cfg.network_expand_mode = def.network_expand_mode;
            }
            Self::NetworkShowDownload => cfg.network_show_download = def.network_show_download,
            Self::NetworkShowUpload => cfg.network_show_upload = def.network_show_upload,
            Self::NetworkStyle => cfg.network_style = def.network_style,
            Self::NetworkExpandedStyle => cfg.network_expanded_style = def.network_expanded_style,
            Self::WeatherWidgetEnabled => {
                cfg.set_widget_enabled(WidgetKind::Weather, def.weather_widget_enabled);
                cfg.weather_expand_mode = def.weather_expand_mode;
            }
            Self::WeatherProvider => cfg.weather_provider = def.weather_provider,
            Self::WeatherLocation => {
                cfg.weather_auto_location = def.weather_auto_location;
                cfg.weather_city_name.clear();
                cfg.weather_city_lat = 0.0;
                cfg.weather_city_lon = 0.0;
                cfg.weather_city_id.clear();
            }
            Self::WeatherPrimaryLayout => cfg.weather_primary_layout = def.weather_primary_layout,
            Self::WeatherExtraMetric => cfg.weather_extra_metric = def.weather_extra_metric,
            Self::WeatherExpandedStyle => cfg.weather_expanded_style = def.weather_expanded_style,
            Self::ClipboardWidgetEnabled => {
                cfg.set_widget_enabled(WidgetKind::Clipboard, def.clipboard_widget_enabled);
                cfg.clipboard_expand_mode = def.clipboard_expand_mode;
            }
            Self::ClipboardStyle => cfg.clipboard_style = def.clipboard_style,
            Self::ClipboardExpandedStyle => {
                cfg.clipboard_expanded_style = def.clipboard_expanded_style
            }
            Self::ClipboardMaxItems => cfg.clipboard_max_items = def.clipboard_max_items,
            Self::BatteryWidgetEnabled => {
                cfg.set_widget_enabled(WidgetKind::Battery, def.battery_widget_enabled);
                cfg.battery_expand_mode = def.battery_expand_mode;
            }
            Self::BatteryStyle => cfg.battery_style = def.battery_style,
            Self::BatteryExpandedStyle => {
                cfg.battery_expanded_style = def.battery_expanded_style
            }
            Self::CalendarWidgetEnabled => {
                cfg.set_widget_enabled(WidgetKind::Calendar, def.calendar_widget_enabled);
                cfg.calendar_expand_mode = def.calendar_expand_mode;
            }
            Self::ClockWidgetEnabled => {
                cfg.set_widget_enabled(WidgetKind::Clock, def.clock_widget_enabled);
                cfg.clock_expand_mode = def.clock_expand_mode;
                if !cfg.clock_widget_enabled {
                    crate::alarm_audio::stop_alarm_sound();
                }
            }
            Self::ClockStyle => cfg.clock_style = def.clock_style,
            Self::ClockAlarmSound => {
                cfg.clock_alarm_sound = def.clock_alarm_sound;
                if !cfg.clock_alarm_sound {
                    crate::alarm_audio::stop_alarm_sound();
                }
            }
            Self::ClockAlarmRingtone => cfg.clock_alarm_ringtone = def.clock_alarm_ringtone,
            Self::ClockAlarmCustomAudio => {
                cfg.clock_alarm_custom_path.clear();
                if cfg.clock_alarm_ringtone == crate::clock::AlarmRingtone::Custom {
                    cfg.clock_alarm_ringtone = def.clock_alarm_ringtone;
                }
                crate::alarm_audio::stop_preview_sound();
            }
            Self::ClockAlarmVolume => cfg.clock_alarm_volume_percent = def.clock_alarm_volume_percent,
            Self::ClockWorldCities => {
                cfg.clock_world_cities = def.clock_world_cities;
                cfg.clock_default_city = def.clock_default_city;
            }
            Self::ClockPomoFocus => cfg.clock_pomo_focus_min = def.clock_pomo_focus_min,
            Self::ClockPomoShortBreak => cfg.clock_pomo_short_break_min = def.clock_pomo_short_break_min,
            Self::ClockPomoLongBreak => cfg.clock_pomo_long_break_min = def.clock_pomo_long_break_min,
            Self::ClockPomoAutoNext => cfg.clock_pomo_auto_next = def.clock_pomo_auto_next,
            Self::AiQuotaWidgetEnabled => {
                cfg.set_widget_enabled(WidgetKind::AiQuota, def.ai_quota_widget_enabled);
                cfg.ai_quota_expand_mode = def.ai_quota_expand_mode;
            }
            Self::AiQuotaStyle => cfg.ai_quota_style = def.ai_quota_style,
            Self::AiQuotaExpandedStyle => cfg.ai_quota_expanded_style = def.ai_quota_expanded_style,
            Self::AiQuotaRefreshInterval => cfg.ai_quota_refresh_secs = def.ai_quota_refresh_secs,
            Self::FileRelayWidgetEnabled => {
                cfg.set_widget_enabled(WidgetKind::FileRelay, def.file_relay_widget_enabled);
                cfg.file_relay_expand_mode = def.file_relay_expand_mode;
            }
            Self::FileRelayStyle => cfg.file_relay_style = def.file_relay_style,
            Self::FileRelayMoveOnDrag => cfg.file_relay_move_on_drag = def.file_relay_move_on_drag,
        }
        true
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WeatherInputField {
    CityQuery,
    QWeatherHost,
    QWeatherKey,
    OwmKey,
    CalendarIcsUrl,
    CalendarTitle,
    CalendarDate,
    CalendarTime,
    CalendarEndTime,
    GameModeProcesses,
    ClockCityQuery,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ControlId {
    TitleBar,
    BtnMinimize,
    BtnClose,
    Nav(SettingsTab),
    SidebarGrip(WidgetKind),
    SearchInput,
    SearchClear,
    SearchResult(usize),
    MaterialCard(GlassMaterial),
    ToggleStartAtSignIn,
    ToggleHideFromCapture,
    ToggleClipboardAutoPaste,
    ToggleAutoCheckUpdates,
    BtnCheckUpdates,
    ToggleToastEnabled,
    ToggleToastCometBorder,
    ToggleSeasonalDecor,
    TogglePerformanceMode,
    SliderBlur,
    SliderOpacity,
    SliderSolidOpacity,
    SliderLiquidGlassBgOpacity,
    SliderLiquidGlassSpecular,
    SliderLiquidGlassRefraction,
    SliderLiquidGlassMagnify,
    ToggleAcrylicBorder,
    ToggleLiquidGlassBg,
    ToggleLiquidGlassSpecular,
    ToggleLiquidGlassRefraction,
    ToggleLiquidGlassMagnify,
    ToggleTransitionBlur,
    ToggleCoverAccent,
    ToggleAutoScale,
    ToggleCompactTitle,
    ToggleSmtcAutoSelect,
    ToggleVisualizer,
    ToggleHideWidgetsDuringMedia,
    ToggleLyricsEnabled,
    ToggleWordByWordLyrics,
    ToggleDualLineLyrics,
    ToggleBrowserLyricsAutoAlign,
    ToggleBrowserUiaUrlProbe,
    ToggleBrowserBridgeEnabled,
    BtnInstallBrowserExtension,
    ToggleMousePassthrough,
    BtnHotkeyToggleVisible,
    BtnHotkeyToggleExpand,
    ToggleWidgetExpand,
    ToggleResourceWidget,
    ToggleResourceCpu,
    ToggleResourceGpu,
    ToggleResourceRam,
    SelectResourceStyle(ResourceWidgetStyle),
    ToggleNetworkWidget,
    ToggleNetworkDownload,
    ToggleNetworkUpload,
    SelectNetworkStyle(NetworkWidgetStyle),
    ToggleWeatherWidget,
    ToggleClipboardWidget,
    SelectClipboardStyle(ClipboardWidgetStyle),
    ToggleBatteryWidget,
    SelectBatteryStyle(BatteryWidgetStyle),
    ToggleCalendarWidget,
    ToggleClockWidget,
    ToggleClockAlarmSound,
    BtnClockAlarmPreview,
    BtnClockAlarmPickFile,
    BtnClockAlarmClearFile,
    SliderClockAlarmVolume,
    BtnClockCityRegion(crate::clock::WorldRegion),
    BtnClockCityToggle(&'static str),
    BtnClockCityDefault(&'static str),
    ToggleClockPomoAutoNext,
    ToggleAiQuotaWidget,
    ToggleFileRelayWidget,
    ToggleFileRelayMoveOnDrag,
    BtnCalendarToggleComposer,
    BtnCalendarCancelComposer,
    BtnCalendarFilter(u8),
    BtnCalendarAddSchedule,
    BtnCalendarEditSchedule(u64),
    BtnCalendarDeleteSchedule(u64),
    InputWeather(WeatherInputField),
    BtnWeatherSearchCity,
    SelectWeatherCity(usize),
    BtnWidgetOrderPrev(WidgetKind),
    BtnWidgetOrderNext(WidgetKind),
    BtnLyricOffsetMinus,
    BtnLyricOffsetPlus,
    BtnUiFontSizeMinus,
    BtnUiFontSizePlus,
    Dropdown(DropdownKind),
    DropdownOption(DropdownKind, usize),
    SmtcSessionMove(usize, i32),
    ResetParam(ResetField),
    SliderTopOffset,
    SliderExpandedWidth,
    SliderStiffness,
    SliderBounce,
    BtnOpenRepo,
    BtnOpenHomepage,
    BtnOpenBlog,
    BtnOpenConfigDir,
    BtnOpenLogFile,
    BtnResetDefaults,
    BtnExportConfig,
    BtnImportConfig,
}

#[derive(Debug, Clone, Copy)]
struct HitZone {
    id: ControlId,
    rect: Rect,
}

#[derive(Debug, Clone, Copy)]
pub enum SettingsAction {
    None,
    ConfigChanged,
    CloseRequested,
    CheckUpdates,
}

fn persist_click_change(action: SettingsAction, dragging_slider: bool, save: impl FnOnce()) {
    if matches!(action, SettingsAction::ConfigChanged) && !dragging_slider { save(); }
}

#[cfg(test)]
mod persistence_tests {
    use super::*;
    #[test]
    fn click_changes_save_once_while_navigation_and_slider_motion_do_not() {
        let writes = std::cell::Cell::new(0);
        for action in [SettingsAction::None, SettingsAction::CheckUpdates, SettingsAction::CloseRequested] {
            persist_click_change(action, false, || writes.set(writes.get()+1));
        }
        persist_click_change(SettingsAction::ConfigChanged, true, || writes.set(writes.get()+1));
        assert_eq!(writes.get(), 0);
        persist_click_change(SettingsAction::ConfigChanged, false, || writes.set(writes.get()+1));
        assert_eq!(writes.get(), 1);
    }
}

fn brand_version_text() -> &'static str {
    static VER_TEXT: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    VER_TEXT.get_or_init(|| match env!("CARGO_PKG_VERSION").split_once('-') {
        Some((core, pre)) => pre
            .strip_prefix("beta.")
            .map(|n| format!("{core}b{n}"))
            .or_else(|| pre.strip_prefix("alpha.").map(|n| format!("{core}a{n}")))
            .or_else(|| pre.strip_prefix("rc.").map(|n| format!("{core}rc{n}")))
            .unwrap_or_else(|| format!("{core}-{pre}")),
        None => env!("CARGO_PKG_VERSION").to_owned(),
    })
}

fn measure_single_line_width(
    factory: &windows::Win32::Graphics::DirectWrite::IDWriteFactory,
    text: &str,
    fmt: &IDWriteTextFormat,
) -> f32 {
    let mut width = 0.0f32;
    crate::gfx::with_utf16(text, |wide| {
        if let Ok(layout) = unsafe { factory.CreateTextLayout(wide, fmt, 4096.0, 48.0) } {
            let mut metrics = windows::Win32::Graphics::DirectWrite::DWRITE_TEXT_METRICS::default();
            if unsafe { layout.GetMetrics(&mut metrics) }.is_ok() {
                width = metrics.widthIncludingTrailingWhitespace.max(metrics.width);
            }
        }
    });
    width
}

fn create_fitted_brand_format(
    gpu: &GpuContext,
    display: &str,
    max_w: f32,
) -> Result<(IDWriteTextFormat, f32)> {
    let mut design_size = 15.0f32;
    let mut fmt = gpu.create_text_format(
        display,
        design_size,
        DWRITE_FONT_WEIGHT_SEMI_BOLD,
        DWRITE_TEXT_ALIGNMENT_LEADING,
        DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
        false,
    )?;
    let mut measured_w = measure_single_line_width(&gpu.dwrite_factory, "Wacisland", &fmt);
    for _ in 0..3 {
        if measured_w <= max_w - 0.5 || design_size <= 8.5 {
            break;
        }
        let next_size = (design_size * (max_w - 1.5) / measured_w).clamp(8.5, 15.0);
        if (design_size - next_size).abs() < 0.05 {
            break;
        }
        design_size = next_size;
        fmt = gpu.create_text_format(
            display,
            design_size,
            DWRITE_FONT_WEIGHT_SEMI_BOLD,
            DWRITE_TEXT_ALIGNMENT_LEADING,
            DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
            false,
        )?;
        measured_w = measure_single_line_width(&gpu.dwrite_factory, "Wacisland", &fmt);
    }
    Ok((fmt, measured_w))
}

#[derive(Debug, Clone, Copy)]
struct BrandHeaderMetrics {
    text_w: f32,
    ver_x_off: f32,
    ver_pill_w: f32,
}

fn create_settings_text_formats(
    gpu: &GpuContext,
) -> Result<([IDWriteTextFormat; 11], BrandHeaderMetrics)> {
    let display = windows_version().ui_display_font();
    let text = windows_version().ui_text_font();
    let make = |family, size, weight, align, ellipsis| gpu.create_text_format(
        family, size, weight, align, DWRITE_PARAGRAPH_ALIGNMENT_CENTER, ellipsis);
    let fmt_brand_ver = make(
        "Microsoft YaHei UI",
        8.8,
        DWRITE_FONT_WEIGHT_MEDIUM,
        DWRITE_TEXT_ALIGNMENT_CENTER,
        false,
    )?;
    let ver_w = measure_single_line_width(&gpu.dwrite_factory, brand_version_text(), &fmt_brand_ver);
    let ver_pill_w = (ver_w + 8.0).clamp(28.0, 56.0);
    let brand_max_w = RAIL_W - BRAND_TEXT_X_OFF - BRAND_RIGHT_PAD - BRAND_VER_GAP - ver_pill_w;
    let (fmt_brand, measured_brand_w) = create_fitted_brand_format(gpu, display, brand_max_w)?;
    let brand_w = measured_brand_w.ceil().min(brand_max_w);
    let ver_x_off = (BRAND_TEXT_X_OFF + brand_w + BRAND_VER_GAP)
        .min(RAIL_W - BRAND_RIGHT_PAD - ver_pill_w);
    let metrics = BrandHeaderMetrics {
        text_w: brand_max_w,
        ver_x_off,
        ver_pill_w,
    };
    Ok(([
        fmt_brand,
        make("Microsoft YaHei UI", 18.5, DWRITE_FONT_WEIGHT_SEMI_BOLD, DWRITE_TEXT_ALIGNMENT_LEADING, false)?,
        make("Microsoft YaHei UI", 13.3, DWRITE_FONT_WEIGHT_MEDIUM, DWRITE_TEXT_ALIGNMENT_LEADING, true)?,
        make("Microsoft YaHei UI", 11.7, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_TEXT_ALIGNMENT_LEADING, true)?,
        make("Microsoft YaHei UI", 13.5, DWRITE_FONT_WEIGHT_MEDIUM, DWRITE_TEXT_ALIGNMENT_LEADING, false)?,
        make(text, 11.3, DWRITE_FONT_WEIGHT_MEDIUM, DWRITE_TEXT_ALIGNMENT_CENTER, false)?,
        make("Microsoft YaHei UI", 10.7, DWRITE_FONT_WEIGHT_MEDIUM, DWRITE_TEXT_ALIGNMENT_CENTER, false)?,
        make(display, 18.5, DWRITE_FONT_WEIGHT_SEMI_BOLD, DWRITE_TEXT_ALIGNMENT_LEADING, true)?,
        make("Microsoft YaHei UI", 12.5, DWRITE_FONT_WEIGHT_MEDIUM, DWRITE_TEXT_ALIGNMENT_CENTER, false)?,
        make("Microsoft YaHei UI", 12.5, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_TEXT_ALIGNMENT_LEADING, false)?,
        fmt_brand_ver,
    ], metrics))
}

pub struct SettingsWindow {
    pub hwnd: HWND,
    dpi: f32,
    font_gen: u32,
    cursor_arrow: HCURSOR,
    cursor_hand: HCURSOR,
    cursor_drag: HCURSOR,
    cursor_ibeam: HCURSOR,
    swap_chain: IDXGISwapChain1,
    dc: ID2D1DeviceContext5,
    dwrite_factory: windows::Win32::Graphics::DirectWrite::IDWriteFactory,
    target_bitmap: Option<ID2D1Bitmap1>,
    general_error: Option<&'static str>,
    _comp: WindowSwapChainComposition,
    svg: SvgIconCache,

    fmt_brand: IDWriteTextFormat,
    fmt_brand_ver: IDWriteTextFormat,
    brand_metrics: BrandHeaderMetrics,
    fmt_page_title: IDWriteTextFormat,
    fmt_row_title: IDWriteTextFormat,
    fmt_row_sub: IDWriteTextFormat,
    fmt_nav: IDWriteTextFormat,
    fmt_badge: IDWriteTextFormat,
    fmt_tag: IDWriteTextFormat,
    fmt_stat_val: IDWriteTextFormat,
    fmt_btn: IDWriteTextFormat,
    fmt_input: IDWriteTextFormat,
    dev_avatar: Option<ID2D1Bitmap1>,

    active_tab: SettingsTab,
    scroll_y: f32,
    max_scroll_y: f32,
    zones: Vec<HitZone>,
    hovered: Option<ControlId>,
    dragging_slider: Option<ControlId>,
    dragging_window: Option<(i32, i32, i32, i32, Instant)>,
    sidebar: sidebar::Sidebar,
    sidebar_tick: Instant,
    sidebar_animating: bool,
    mouse_leave_tracked: bool,
    search_text: String,
    search_focused: bool,
    search_highlight: Option<(usize, Instant, Option<Instant>)>,
    open_dropdown: Option<(DropdownKind, Rect)>,
    smtc_session_choices: Vec<(String, String)>,
    monitor_choices: Vec<(String, String)>,
    dxgi_factory: IDXGIFactory2,
    gpu_choices: Vec<(String, String)>,
    running_window_choices: Vec<(String, String)>,
    font_choices: Vec<String>,
    dropdown_scroll: usize,
    reset_confirm_pending: bool,
    last_dark_applied: bool,
    last_lang_code: u8,
    acrylic_active: bool,
    last_activity_at: Instant,
    last_tele_ws_tenth: u32,
    last_tele_priv_tenth: u32,
    last_tele_fps: u32,
    focused_input: Option<WeatherInputField>,
    recording_hotkey: Option<HotkeySlot>,
    hotkey_conflict_visible: bool,
    hotkey_conflict_expand: bool,
    input_caret: usize,
    input_anchor: usize,
    dragging_input: Option<(WeatherInputField, Rect)>,
    last_input_click: Option<(WeatherInputField, Instant)>,
    ime_anchor_dip: Option<(f32, f32)>,
    city_query_buf: String,
    city_candidates: Vec<WeatherCityCandidate>,
    city_search_pending: bool,
    city_search_status: String,
    city_search_slot: std::sync::Arc<std::sync::Mutex<Option<CitySearchResult>>>,
    alarm_audio_pick_pending: bool,
    alarm_audio_pick_status: String,
    alarm_audio_pick_slot: std::sync::Arc<std::sync::Mutex<Option<std::result::Result<Option<String>, String>>>>,
    config_io_pending: bool,
    config_io_status: String,
    config_io_slot: std::sync::Arc<std::sync::Mutex<Option<(bool, std::result::Result<Option<String>, String>)>>>,
    browser_ext_pending: bool,
    browser_ext_status: String,
    browser_ext_slot: std::sync::Arc<std::sync::Mutex<Option<std::result::Result<crate::lyrics::browser_bridge::ExtensionInstallOutcome, String>>>>,
    last_bridge_connected: bool,
    clock_city_query_buf: String,
    clock_city_region: crate::clock::WorldRegion,
    clock_city_scroll: usize,
    clock_city_max_scroll: usize,
    clock_city_list_rect: Rect,
    cal_title_buf: String,
    cal_date_buf: String,
    cal_time_buf: String,
    cal_end_time_buf: String,
    cal_repeat_draft: ScheduleRepeat,
    cal_form_hint: String,
    cal_composer_open: bool,
    cal_editing_id: Option<u64>,
    cal_list_filter: u8,
    cal_delete_confirm: Option<(u64, std::time::Instant)>,
    splash: Option<splash::SettingsSplash>,
}

#[inline]
fn scroll_x_for_caret(cx: f32, inner_w: f32) -> f32 { (cx - (inner_w - 6.0)).max(0.0) }

impl SettingsWindow {
    pub fn create(
        gpu: &GpuContext,
        comp_host: &CompositionHost,
        cfg: &AppConfig,
        wndproc: unsafe extern "system" fn(HWND, u32, WPARAM, LPARAM) -> LRESULT,
        play_splash: bool,
    ) -> Result<Self> {
        unsafe {
            let hinst = windows::Win32::System::LibraryLoader::GetModuleHandleW(None)?;
            let class_name = w!("Wacisland_Settings_Class");
            let hicon = LoadIconW(hinst, windows::core::PCWSTR(1 as *const u16)).unwrap_or_default();
            let cursor_arrow = LoadCursorW(None, IDC_ARROW)?;
            let cursor_hand = LoadCursorW(None, IDC_HAND)?;
            let cursor_drag = LoadCursorW(None, IDC_SIZENS)?;
            let cursor_ibeam = LoadCursorW(None, IDC_IBEAM)?;
            let wc = WNDCLASSEXW {
                cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
                lpfnWndProc: Some(wndproc),
                hInstance: hinst.into(),
                hIcon: hicon,
                hIconSm: hicon,
                hCursor: cursor_arrow,
                lpszClassName: class_name,
                ..Default::default()
            };
            RegisterClassExW(&wc);

            let scr_w = GetSystemMetrics(SM_CXSCREEN);
            let scr_h = GetSystemMetrics(SM_CYSCREEN);

            let win_title = HSTRING::from(crate::i18n::tr("Wacisland 设置").as_ref());
            let hwnd = CreateWindowExW(
                WS_EX_NOREDIRECTIONBITMAP,
                class_name,
                &win_title,
                WS_POPUP | WS_VISIBLE,
                (scr_w - SETTINGS_W_DIP as i32) / 2,
                (scr_h - SETTINGS_H_DIP as i32) / 2,
                SETTINGS_W_DIP as i32,
                SETTINGS_H_DIP as i32,
                None,
                None,
                hinst,
                None,
            )?;

            let dpi = (GetDpiForWindow(hwnd) as f32).max(96.0);
            let scale = dpi / 96.0;
            let w_px = (SETTINGS_W_DIP * scale).round() as i32;
            let h_px = (SETTINGS_H_DIP * scale).round() as i32;
            let x = (scr_w - w_px) / 2;
            let y = (scr_h - h_px) / 2;

            windows::Win32::UI::WindowsAndMessaging::SetWindowPos(
                hwnd,
                None,
                x,
                y,
                w_px,
                h_px,
                windows::Win32::UI::WindowsAndMessaging::SWP_NOZORDER,
            )?;

            let swap_chain = gpu.create_composition_swap_chain(w_px as u32, h_px as u32)?;
            let dc = gpu.create_device_context(dpi)?;
            let target_bitmap = gpu.bind_swap_chain_target(&dc, &swap_chain, dpi)?;
            let comp = WindowSwapChainComposition::new(
                comp_host,
                hwnd,
                &swap_chain,
                w_px as f32,
                h_px as f32,
                dpi,
            )?;
            let is_dark = cfg.is_dark_effective();
            let acrylic_active = apply_window_glass_frame(hwnd, is_dark, comp.has_host_backdrop);

            let ([
                fmt_brand,
                fmt_page_title,
                fmt_row_title,
                fmt_row_sub,
                fmt_nav,
                fmt_badge,
                fmt_tag,
                fmt_stat_val,
                fmt_btn,
                fmt_input,
                fmt_brand_ver,
            ], brand_metrics) = create_settings_text_formats(gpu)?;

            let _ = ShowWindow(hwnd, SW_SHOW);
            let _ = SetForegroundWindow(hwnd);

            Ok(Self {
                hwnd,
                dpi,
                cursor_arrow,
                cursor_hand,
                cursor_drag,
                cursor_ibeam,
                swap_chain,
                dc,
                dwrite_factory: gpu.dwrite_factory.clone(),
                target_bitmap: Some(target_bitmap),
                general_error: None,
                _comp: comp,
                svg: SvgIconCache::new(),
                fmt_brand,
                fmt_brand_ver,
                brand_metrics,
                fmt_page_title,
                fmt_row_title,
                fmt_row_sub,
                fmt_nav,
                fmt_badge,
                fmt_tag,
                fmt_stat_val,
                fmt_btn,
                fmt_input,
                dev_avatar: None,
                active_tab: SettingsTab::Appearance,
                scroll_y: 0.0,
                max_scroll_y: 0.0,
                zones: Vec::with_capacity(64),
                hovered: None,
                dragging_slider: None,
                dragging_window: None,
                sidebar: sidebar::Sidebar::new(&cfg.sidebar_order),
                sidebar_tick: Instant::now(),
                sidebar_animating: false,
                mouse_leave_tracked: false,
                search_text: String::new(),
                search_focused: false,
                search_highlight: None,
                open_dropdown: None,
                smtc_session_choices: Vec::new(),
                monitor_choices: crate::display::monitor_dropdown_choices(),
                dxgi_factory: gpu.dxgi_factory.clone(),
                gpu_choices: Vec::new(),
                running_window_choices: Vec::new(),
                font_choices: Vec::new(),
                font_gen: crate::gfx::ui_font_generation(),
                dropdown_scroll: 0,
                reset_confirm_pending: false,
                last_dark_applied: is_dark,
                last_lang_code: crate::i18n::lang_code(),
                acrylic_active,
                last_activity_at: Instant::now(),
                last_tele_ws_tenth: 0,
                last_tele_priv_tenth: 0,
                last_tele_fps: 0,
                focused_input: None,
                recording_hotkey: None,
                hotkey_conflict_visible: false,
                hotkey_conflict_expand: false,
                input_caret: 0,
                input_anchor: 0,
                dragging_input: None,
                last_input_click: None,
                ime_anchor_dip: None,
                city_query_buf: cfg.weather_city_name.clone(),
                city_candidates: Vec::new(),
                city_search_pending: false,
                city_search_status: String::new(),
                city_search_slot: std::sync::Arc::new(std::sync::Mutex::new(None)),
                alarm_audio_pick_pending: false,
                alarm_audio_pick_status: String::new(),
                alarm_audio_pick_slot: std::sync::Arc::new(std::sync::Mutex::new(None)),
                config_io_pending: false,
                config_io_status: String::new(),
                config_io_slot: std::sync::Arc::new(std::sync::Mutex::new(None)),
                browser_ext_pending: false,
                browser_ext_status: String::new(),
                browser_ext_slot: std::sync::Arc::new(std::sync::Mutex::new(None)),
                last_bridge_connected: false,
                clock_city_query_buf: String::new(),
                clock_city_region: crate::clock::WorldRegion::All,
                clock_city_scroll: 0,
                clock_city_max_scroll: 0,
                clock_city_list_rect: Rect { x: 0.0, y: 0.0, w: 0.0, h: 0.0 },
                cal_title_buf: String::new(),
                cal_date_buf: {
                    let (y, m, d, _) = crate::calendar::local_now();
                    crate::calendar::format_ymd(y, m, d)
                },
                cal_time_buf: String::new(),
                cal_end_time_buf: String::new(),
                cal_repeat_draft: ScheduleRepeat::Once,
                cal_form_hint: String::new(),
                cal_composer_open: false,
                cal_editing_id: None,
                cal_list_filter: 0,
                cal_delete_confirm: None,
                splash: if play_splash { splash::SettingsSplash::new(gpu).ok() } else { None },
            })
        }
    }

    pub fn resize_for_dpi(&mut self, gpu: &GpuContext, dpi: u32, suggested: Option<RECT>) {
        let dpi = dpi as f32;
        if dpi <= 0.0 || (self.dpi == dpi && self.target_bitmap.is_some()) {
            return;
        }
        unsafe {
            if IsIconic(self.hwnd).as_bool() {
                return;
            }
            let w = (SETTINGS_W_DIP * dpi / 96.0).round() as i32;
            let h = (SETTINGS_H_DIP * dpi / 96.0).round() as i32;
            let mut rect = suggested.unwrap_or_default();
            if suggested.is_none() && GetWindowRect(self.hwnd, &mut rect).is_err() {
                return;
            }

            self.dc.SetTarget(None);
            self.target_bitmap = None;
            let resized = self.swap_chain.ResizeBuffers(
                0, w as u32, h as u32, DXGI_FORMAT_UNKNOWN, DXGI_SWAP_CHAIN_FLAG(0),
            ).is_ok();
            if resized {
                self.dpi = dpi;
                self.dc.SetDpi(dpi, dpi);
                self._comp.resize(w as f32, h as f32, dpi);
                let _ = SetWindowPos(self.hwnd, None, rect.left, rect.top, w, h, SWP_NOACTIVATE | SWP_NOZORDER);
                self.hovered = None;
            }
            self.target_bitmap = gpu.bind_swap_chain_target(&self.dc, &self.swap_chain, self.dpi).ok();
        }
    }

    pub fn update_ime_position(&self) {
        let Some((dip_x, dip_y)) = self.ime_anchor_dip else { return; };
        let scale = self.dpi / 96.0;
        let pt = POINT {
            x: (dip_x * scale).round() as i32,
            y: (dip_y * scale).round() as i32,
        };
        unsafe {
            use windows::Win32::UI::Input::Ime::{
                ImmGetContext, ImmReleaseContext, ImmSetCandidateWindow, ImmSetCompositionWindow,
                CANDIDATEFORM, CFS_CANDIDATEPOS, CFS_POINT, COMPOSITIONFORM,
            };
            let himc = ImmGetContext(self.hwnd);
            if !himc.0.is_null() {
                let comp = COMPOSITIONFORM { dwStyle: CFS_POINT, ptCurrentPos: pt, ..Default::default() };
                let _ = ImmSetCompositionWindow(himc, &comp);
                let cand = CANDIDATEFORM { dwIndex: 0, dwStyle: CFS_CANDIDATEPOS, ptCurrentPos: pt, ..Default::default() };
                let _ = ImmSetCandidateWindow(himc, &cand);
                let _ = ImmReleaseContext(self.hwnd, himc);
            }
        }
    }

    pub fn refresh_monitors(&mut self) {
        self.monitor_choices = crate::display::monitor_dropdown_choices();
    }

    pub fn invalidate_gpus(&mut self) {
        self.gpu_choices.clear();
    }

    fn refresh_gpus(&mut self) {
        self.gpu_choices = crate::widgets::gpu_dropdown_choices(&mut self.dxgi_factory);
    }

    fn refresh_fonts(&mut self, cfg: &AppConfig) {
        let mut choices = vec!["系统默认".to_string()];
        choices.extend(crate::gfx::installed_font_families());
        let configured = cfg.ui_font_family.trim();
        if !configured.is_empty()
            && !choices.iter().any(|name| name.eq_ignore_ascii_case(configured))
        {
            choices.push(configured.to_string());
        }
        self.font_choices = choices;
    }

    pub fn focus(&mut self) {
        self.last_activity_at = Instant::now();
        unsafe {
            if IsIconic(self.hwnd).as_bool() {
                let _ = ShowWindow(self.hwnd, SW_RESTORE);
            } else {
                let _ = ShowWindow(self.hwnd, SW_SHOW);
            }
            let _ = SetForegroundWindow(self.hwnd);
        }
    }

    pub fn needs_continuous_render(&self) -> bool {
        self.splash.is_some()
    }

    fn close_dropdown(&mut self) {
        self.open_dropdown = None;
        if !self.running_window_choices.is_empty() {
            self.running_window_choices = Vec::new();
        }
    }

    fn clear_game_mode_ui_if_inactive(&mut self, cfg: &AppConfig) {
        if cfg.fullscreen_behavior != FullscreenBehavior::GameMode {
            if self.focused_input == Some(WeatherInputField::GameModeProcesses) { self.focused_input = None; }
            if matches!(self.open_dropdown, Some((DropdownKind::GameProcessPicker, _))) { self.close_dropdown(); }
        }
    }

    pub fn is_idle_for_trim(&self) -> bool {
        if unsafe { IsIconic(self.hwnd).as_bool() } {
            return true;
        }
        self.splash.is_none()
            && !self.sidebar.dragging && self.sidebar.floating.is_none()
            && self.dragging_slider.is_none()
            && self.open_dropdown.is_none()
            && self.last_activity_at.elapsed() >= Duration::from_secs(3)
    }

    pub fn on_mouse_wheel(&mut self, delta: i16) -> bool {
        if self.splash.is_some() {
            return false;
        }
        if matches!(self.open_dropdown, Some((DropdownKind::UiFont, _))) {
            let max_scroll = self.font_choices.len().saturating_sub(12);
            if max_scroll > 0 {
                let step = if delta > 0 { -1isize } else { 1isize };
                let next = (self.dropdown_scroll as isize + step).clamp(0, max_scroll as isize) as usize;
                if next != self.dropdown_scroll {
                    self.dropdown_scroll = next;
                    self.last_activity_at = Instant::now();
                    return true;
                }
            }
        }
        // 时钟设置页世界城市列表：光标位于城市列表内时优先滚轮浏览全部 191 城，到顶/底后自动穿透滚整页
        if self.active_tab == SettingsTab::WidgetClock
            && self.open_dropdown.is_none()
            && self.clock_city_max_scroll > 0
        {
            let mut pt = POINT::default();
            let mut rc = RECT::default();
            if unsafe { GetCursorPos(&mut pt).is_ok() && GetWindowRect(self.hwnd, &mut rc).is_ok() } {
                let scale = self.dpi / 96.0;
                let (lx, ly) = ((pt.x - rc.left) as f32 / scale, (pt.y - rc.top) as f32 / scale);
                if self.clock_city_list_rect.contains(lx, ly) {
                    let ticks = (delta.unsigned_abs() as isize / 120).max(1) * 2;
                    let step = if delta > 0 { -ticks } else { ticks };
                    let next = (self.clock_city_scroll as isize + step)
                        .clamp(0, self.clock_city_max_scroll as isize) as usize;
                    if next != self.clock_city_scroll {
                        self.clock_city_scroll = next;
                        self.last_activity_at = Instant::now();
                        return true;
                    }
                }
            }
        }
        if self.max_scroll_y <= 0.5 {
            return false;
        }
        let step = -(delta as f32 / 120.0) * 44.0;
        let next = (self.scroll_y + step).clamp(0.0, self.max_scroll_y);
        if (next - self.scroll_y).abs() > 0.1 {
            self.scroll_y = next;
            self.close_dropdown();
            self.last_activity_at = Instant::now();
            true
        } else {
            false
        }
    }

    pub fn needs_media_refresh(&self) -> bool {
        self.active_tab == SettingsTab::Media
    }

    pub fn should_render_telemetry(&self, current_fps: f32) -> bool {
        if self.active_tab != SettingsTab::About || unsafe { IsIconic(self.hwnd).as_bool() } {
            return false;
        }
        let (ws_mb, priv_mb) = get_process_memory_mb();
        let ws_tenth = (ws_mb * 10.0).round().max(0.0) as u32;
        let priv_tenth = (priv_mb * 10.0).round().max(0.0) as u32;
        let fps_i = current_fps.round().max(0.0) as u32;
        if fps_i != self.last_tele_fps || priv_tenth.abs_diff(self.last_tele_priv_tenth) >= 3 {
            return true;
        }
        ws_tenth > self.last_tele_ws_tenth + 10
    }

    fn sync_telemetry_timer(&self) {
        unsafe {
            if self.city_search_pending
                || self.alarm_audio_pick_pending
                || self.config_io_pending
                || self.browser_ext_pending
            {
                SetTimer(self.hwnd, SETTINGS_TELEMETRY_TIMER_ID, 150, None);
            } else if self.active_tab == SettingsTab::About || self.active_tab == SettingsTab::Media {
                SetTimer(self.hwnd, SETTINGS_TELEMETRY_TIMER_ID, 2000, None);
            } else {
                let _ = KillTimer(self.hwnd, SETTINGS_TELEMETRY_TIMER_ID);
            }
        }
    }

    fn cursor_for_control(id: Option<ControlId>, dragging_sidebar: bool, dragging_input: bool) -> u8 {
        // 0 = arrow, 1 = hand, 2 = drag, 3 = ibeam
        if dragging_sidebar {
            return 2;
        }
        if dragging_input {
            return 3;
        }
        match id {
            None | Some(ControlId::TitleBar) => 0,
            Some(ControlId::SidebarGrip(_)) => 2,
            Some(ControlId::SearchInput | ControlId::InputWeather(_)) => 3,
            Some(_) => 1,
        }
    }

    pub fn apply_cursor(&self) {
        let cursor = match Self::cursor_for_control(
            self.hovered,
            self.sidebar.dragging,
            self.dragging_input.is_some(),
        ) {
            1 => self.cursor_hand,
            2 => self.cursor_drag,
            3 => self.cursor_ibeam,
            _ => self.cursor_arrow,
        };
        unsafe {
            SetCursor(cursor);
        }
    }

    fn hit_test(&self, lx: f32, ly: f32) -> Option<ControlId> {
        for z in self.zones.iter().rev() {
            if z.rect.contains(lx, ly) {
                return Some(z.id);
            }
        }
        None
    }

    fn slider_rect(&self, id: ControlId) -> Option<Rect> {
        self.zones
            .iter()
            .find(|z| z.id == id)
            .map(|z| z.rect)
    }

    pub fn on_mouse_move(
        &mut self,
        x_px: i32,
        y_px: i32,
        cfg: &mut AppConfig,
    ) -> (SettingsAction, bool) {
        if self.splash.is_some() {
            return (SettingsAction::None, false);
        }
        let scale = self.dpi / 96.0;
        let lx = x_px as f32 / scale;
        let ly = y_px as f32 / scale;

        if let Some((cx0, cy0, wx0, wy0, _)) = self.dragging_window {
            let mut pt = POINT::default();
            if unsafe { GetCursorPos(&mut pt).is_ok() } {
                let nx = wx0 + (pt.x - cx0);
                let ny = wy0 + (pt.y - cy0);
                unsafe {
                    let _ = SetWindowPos(
                        self.hwnd,
                        None,
                        nx,
                        ny,
                        0,
                        0,
                        SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
                    );
                }
            }
            self.last_activity_at = Instant::now();
            return (SettingsAction::None, false);
        }

        if self.sidebar.dragging {
            self.last_activity_at = Instant::now();
            self.sidebar.move_to(ly);
            return (SettingsAction::None, true);
        }

        if let Some((field, box_r)) = self.dragging_input {
            self.last_activity_at = Instant::now();
            let text = self.input_text_clone(field, cfg);
            let inner_w = (box_r.w - 16.0).max(16.0);
            let scroll_x = self.compute_input_scroll_x(&text, self.input_caret, inner_w);
            let next_caret = self.hit_test_input_x(&text, (lx - (box_r.x + 8.0)) + scroll_x);
            if next_caret != self.input_caret {
                self.input_caret = next_caret;
                return (SettingsAction::None, true);
            }
            return (SettingsAction::None, false);
        }

        if let Some(sid) = self.dragging_slider {
            self.last_activity_at = Instant::now();
            if let Some(r) = self.slider_rect(sid) {
                let ratio = clamp01((lx - r.x) / r.w.max(1.0));
                if apply_slider_ratio(sid, ratio, cfg) {
                    return (SettingsAction::ConfigChanged, true);
                }
            }
            return (SettingsAction::None, false);
        }

        let new_h = self.hit_test(lx, ly);
        if new_h != self.hovered {
            self.hovered = new_h;
            if !self.sidebar_animating {
                self.sidebar_tick = Instant::now();
            }
            self.last_activity_at = Instant::now();
            return (SettingsAction::None, true);
        }
        (SettingsAction::None, false)
    }

    pub fn track_mouse_leave(&mut self) {
        if !self.mouse_leave_tracked {
            use windows::Win32::UI::Input::KeyboardAndMouse::{
                TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT,
            };
            let mut tme = TRACKMOUSEEVENT {
                cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                dwFlags: TME_LEAVE,
                hwndTrack: self.hwnd,
                dwHoverTime: 0,
            };
            if unsafe { TrackMouseEvent(&mut tme).is_ok() } {
                self.mouse_leave_tracked = true;
            }
        }
    }

    pub fn on_mouse_leave(&mut self) -> bool {
        self.mouse_leave_tracked = false;
        if self.hovered.is_some() {
            self.hovered = None;
            if !self.sidebar_animating {
                self.sidebar_tick = Instant::now();
            }
            return true;
        }
        false
    }

    fn sidebar_hovered_widget(&self) -> Option<WidgetKind> {
        match self.hovered {
            Some(ControlId::SidebarGrip(kind)) => Some(kind),
            Some(ControlId::Nav(SettingsTab::WidgetResource)) => Some(WidgetKind::Resource),
            Some(ControlId::Nav(SettingsTab::WidgetNetwork)) => Some(WidgetKind::Network),
            Some(ControlId::Nav(SettingsTab::WidgetWeather)) => Some(WidgetKind::Weather),
            Some(ControlId::Nav(SettingsTab::WidgetClipboard)) => Some(WidgetKind::Clipboard),
            Some(ControlId::Nav(SettingsTab::WidgetBattery)) => Some(WidgetKind::Battery),
            Some(ControlId::Nav(SettingsTab::WidgetCalendar)) => Some(WidgetKind::Calendar),
            Some(ControlId::Nav(SettingsTab::WidgetClock)) => Some(WidgetKind::Clock),
            Some(ControlId::Nav(SettingsTab::WidgetAiQuota)) => Some(WidgetKind::AiQuota),
            Some(ControlId::Nav(SettingsTab::WidgetFileRelay)) => Some(WidgetKind::FileRelay),
            _ => None,
        }
    }

    pub fn on_lbutton_down(
        &mut self, x_px: i32, y_px: i32, cfg: &mut AppConfig, island: HWND,
    ) -> SettingsAction {
        if self.splash.is_some() {
            return SettingsAction::None;
        }
        let action = self.apply_lbutton_down(x_px, y_px, cfg, island);
        persist_click_change(action, self.dragging_slider.is_some(), || cfg.save());
        action
    }

    fn apply_lbutton_down(
        &mut self, x_px: i32, y_px: i32, cfg: &mut AppConfig, island: HWND,
    ) -> SettingsAction {
        self.last_activity_at = Instant::now();
        let scale = self.dpi / 96.0;
        let lx = x_px as f32 / scale;
        let ly = y_px as f32 / scale;
        let Some(hit) = self.hit_test(lx, ly) else {
            self.close_dropdown();
            self.reset_confirm_pending = false;
            self.focused_input = None;
            self.recording_hotkey = None;
            self.cal_delete_confirm = None;
            return SettingsAction::None;
        };

        if !matches!(hit, ControlId::BtnHotkeyToggleVisible | ControlId::BtnHotkeyToggleExpand) {
            self.recording_hotkey = None;
        }

        if !matches!(hit, ControlId::SearchInput | ControlId::SearchClear) {
            self.search_focused = false;
        }
        if hit != ControlId::BtnResetDefaults {
            self.reset_confirm_pending = false;
        }
        if !matches!(
            hit,
            ControlId::Dropdown(_)
                | ControlId::DropdownOption(_, _)
                | ControlId::SmtcSessionMove(_, _)
        ) {
            self.close_dropdown();
        }

        if let ControlId::SmtcSessionMove(idx, delta) = hit {
            if let Some((source_id, _)) = self.smtc_session_choices.get(idx) {
                if let Some(pos) = cfg
                    .smtc_manual_source_ids
                    .iter()
                    .position(|id| id.eq_ignore_ascii_case(source_id))
                {
                    let target = if delta < 0 {
                        pos.saturating_sub(1)
                    } else {
                        (pos + 1).min(cfg.smtc_manual_source_ids.len() - 1)
                    };
                    if target != pos {
                        cfg.smtc_manual_source_ids.swap(pos, target);

                        logger::info(
                            "SETTINGS",
                            &format!("SMTC target priority -> {} moved to #{}", source_id, target + 1),
                        );
                        return SettingsAction::ConfigChanged;
                    }
                }
            }
            return SettingsAction::None;
        }

        if let ControlId::DropdownOption(kind, idx) = hit {
            if kind == DropdownKind::SmtcSession {
                if let Some((source_id, label)) = self.smtc_session_choices.get(idx) {
                    if let Some(pos) = cfg
                        .smtc_manual_source_ids
                        .iter()
                        .position(|id| id.eq_ignore_ascii_case(source_id))
                    {
                        cfg.smtc_manual_source_ids.remove(pos);
                        logger::info(
                            "SETTINGS",
                            &format!("Manual SMTC session removed -> {} ({})", label, source_id),
                        );
                    } else {
                        cfg.smtc_manual_source_ids.push(source_id.clone());
                        logger::info(
                            "SETTINGS",
                            &format!("Manual SMTC session added -> {} ({})", label, source_id),
                        );
                    }

                    return SettingsAction::ConfigChanged;
                }
                self.close_dropdown();
                return SettingsAction::None;
            }
            if kind == DropdownKind::GameProcessPicker {
                if let Some((exe, _)) = self.running_window_choices.get(idx) {
                    if let Some(added) = crate::config::toggle_game_process_in_list(&mut cfg.game_mode_processes, exe) {
                        logger::info("SETTINGS", &format!("Game mode process {} -> {exe}", if added { "added" } else { "removed" }));
                        return SettingsAction::ConfigChanged;
                    }
                    return SettingsAction::None;
                }
                self.close_dropdown(); return SettingsAction::None;
            }
            if kind == DropdownKind::MediaKeptWidgets {
                if let Some(&wk) = crate::widgets::WidgetKind::ALL.get(idx) {
                    if let Some(pos) = cfg.media_kept_widgets.iter().position(|&w| w == wk) {
                        cfg.media_kept_widgets.remove(pos);
                    } else {
                        cfg.media_kept_widgets.push(wk);
                    }
                    logger::info("SETTINGS", &format!("Media kept widgets -> {:?}", cfg.media_kept_widgets));
                    return SettingsAction::ConfigChanged;
                }
                self.close_dropdown();
                return SettingsAction::None;
            }
            self.close_dropdown();
            if kind == DropdownKind::CalendarRepeat {
                if let Some(&rep) = ScheduleRepeat::ALL.get(idx) {
                    self.cal_repeat_draft = rep;
                }
                return SettingsAction::None;
            }
            if kind == DropdownKind::CalendarDuration {
                self.apply_calendar_duration_preset(idx);
                return SettingsAction::None;
            }
            if matches!(kind, DropdownKind::TargetMonitor | DropdownKind::ResourceGpu) {
                let (choices, target_id, log_prefix, empty_tag) =
                    if kind == DropdownKind::TargetMonitor {
                        (&self.monitor_choices, &mut cfg.target_monitor_id, "Target monitor", "primary")
                    } else {
                        (&self.gpu_choices, &mut cfg.resource_gpu_id, "Resource GPU", "auto")
                    };
                if let Some((choice_id, label)) = choices.get(idx) {
                    if !target_id.eq_ignore_ascii_case(choice_id) {
                        *target_id = choice_id.clone();

                        logger::info(
                            "SETTINGS",
                            &format!(
                                "{} -> {} ({})",
                                log_prefix,
                                label,
                                if choice_id.is_empty() { empty_tag } else { choice_id }
                            ),
                        );
                        return SettingsAction::ConfigChanged;
                    }
                }
                return SettingsAction::None;
            }
            if kind == DropdownKind::UiFont {
                if let Some(name) = self.font_choices.get(idx) {
                    let next = if idx == 0 { "" } else { name.as_str() };
                    if !cfg.ui_font_family.eq_ignore_ascii_case(next) {
                        cfg.ui_font_family = next.to_string();
                        logger::info("SETTINGS", &format!("UI font -> {}", next));
                        return SettingsAction::ConfigChanged;
                    }
                }
                return SettingsAction::None;
            }
            let changed = kind.apply_index(idx, cfg);
            if kind == DropdownKind::ClockAlarmRingtone {
                self.try_preview_alarm_sound(cfg);
            }
            if changed {
                if kind == DropdownKind::FullscreenBehavior {
                    self.clear_game_mode_ui_if_inactive(cfg);
                }

                logger::info(
                    "SETTINGS",
                    &format!("Dropdown {:?} -> {}", kind, kind.options()[idx]),
                );
                return SettingsAction::ConfigChanged;
            }
            return SettingsAction::None;
        }
        if let ControlId::Dropdown(kind) = hit {
            if matches!(self.open_dropdown, Some((k, _)) if k == kind) {
                self.close_dropdown();
            } else if let Some(anchor) = self.slider_rect(hit) {
                self.close_dropdown();
                if kind == DropdownKind::TargetMonitor {
                    self.refresh_monitors();
                } else if kind == DropdownKind::ResourceGpu {
                    self.refresh_gpus();
                } else if kind == DropdownKind::GameProcessPicker {
                    self.running_window_choices = crate::desktop::enumerate_running_window_processes(&cfg.game_mode_processes);
                } else if kind == DropdownKind::UiFont {
                    if self.font_choices.is_empty() { self.refresh_fonts(cfg); }
                    let selected = if cfg.ui_font_family.is_empty() {
                        0
                    } else {
                        self.font_choices
                            .iter()
                            .position(|name| name.eq_ignore_ascii_case(cfg.ui_font_family.trim()))
                            .unwrap_or(0)
                    };
                    self.dropdown_scroll = selected.saturating_sub(11).min(
                        self.font_choices.len().saturating_sub(12),
                    );
                }
                self.open_dropdown = Some((kind, anchor));
            }
            return SettingsAction::None;
        }
        if self.open_dropdown.is_some() {
            self.close_dropdown();
            return SettingsAction::None;
        }

        if !matches!(hit, ControlId::BtnCalendarDeleteSchedule(_)) {
            self.cal_delete_confirm = None;
        }

        match hit {
            ControlId::SearchInput => {
                self.search_highlight = None;
                self.search_focused = true;
                self.focused_input = None;
                SettingsAction::None
            }
            ControlId::SearchClear => {
                self.search_text.clear();
                self.search_focused = true;
                self.scroll_y = 0.0;
                SettingsAction::None
            }
            ControlId::SearchResult(index) => {
                let (tab, title, _) = search::ITEMS[index];
                if !search::visible(cfg, tab, title) { return SettingsAction::None; }
                self.active_tab = search::ITEMS[index].0;
                self.search_highlight = Some((index, Instant::now(), None));
                self.search_text.clear();
                self.search_focused = false;
                self.focused_input = None;
                self.dragging_input = None;
                self.clock_city_scroll = 0;
                self.scroll_y = 0.0;
                crate::alarm_audio::stop_preview_sound();
                self.sync_telemetry_timer();
                SettingsAction::None
            }
            ControlId::SidebarGrip(kind) => {
                self.sidebar.begin(kind, ly);
                self.sidebar_tick = Instant::now();
                unsafe { SetCapture(self.hwnd); }
                SettingsAction::None
            }
            ControlId::TitleBar => {
                let mut pt = POINT::default();
                let mut rc = RECT::default();
                unsafe {
                    if GetCursorPos(&mut pt).is_ok() && GetWindowRect(self.hwnd, &mut rc).is_ok() {
                        self.dragging_window = Some((pt.x, pt.y, rc.left, rc.top, Instant::now()));
                        SetCapture(self.hwnd);
                    }
                }
                SettingsAction::None
            }
            ControlId::BtnMinimize => {
                unsafe {
                    let _ = ShowWindow(self.hwnd, SW_MINIMIZE);
                }
                SettingsAction::None
            }
            ControlId::BtnClose => SettingsAction::CloseRequested,
            ControlId::BtnCheckUpdates => SettingsAction::CheckUpdates,
            ControlId::ToggleAutoCheckUpdates => {
                cfg.auto_check_updates = !cfg.auto_check_updates;

                SettingsAction::ConfigChanged
            }
            ControlId::ToggleClipboardAutoPaste => {
                cfg.clipboard_auto_paste = !cfg.clipboard_auto_paste;
                SettingsAction::ConfigChanged
            }
            ControlId::Nav(tab) => {
                self.search_highlight = None;
                self.search_text.clear();
                self.search_focused = false;
                self.focused_input = None;
                self.dragging_input = None;
                self.clock_city_scroll = 0;
                self.close_dropdown();
                crate::alarm_audio::stop_preview_sound();
                self.active_tab = tab;
                self.scroll_y = 0.0;
                self.max_scroll_y = 0.0;
                self.sync_telemetry_timer();
                SettingsAction::None
            }
            ControlId::MaterialCard(mat) => {
                if cfg.material != mat {
                    cfg.material = mat;

                    logger::info("SETTINGS", &format!("Material changed -> {:?}", mat));
                    return SettingsAction::ConfigChanged;
                }
                SettingsAction::None
            }
            ControlId::ToggleStartAtSignIn | ControlId::ResetParam(ResetField::StartAtSignIn) => {
                if hit == ControlId::ResetParam(ResetField::StartAtSignIn)
                    && !crate::desktop::starts_at_sign_in()
                {
                    return SettingsAction::None;
                }
                let enabled = hit == ControlId::ToggleStartAtSignIn
                    && !crate::desktop::starts_at_sign_in();
                if let Err(err) = crate::desktop::set_start_at_sign_in(enabled) {
                    logger::warn("SETTINGS", &format!("Could not update sign-in startup: {err}"));
                    self.general_error = Some("无法更新开机自启，请检查启动项权限和程序路径长度。");
                } else {
                    self.general_error = None;
                }
                SettingsAction::None
            }
            ControlId::ToggleHideFromCapture | ControlId::ResetParam(ResetField::HideFromCapture) => {
                let enabled = hit == ControlId::ToggleHideFromCapture && !cfg.hide_from_capture;
                let effective = enabled || cfg.material == GlassMaterial::LiquidGlass;
                if let Err(err) = crate::desktop::exclude_from_capture(island, effective) {
                    logger::warn("SETTINGS", &format!("Could not update capture exclusion: {err}"));
                    self.general_error = Some(if crate::desktop::supports_capture_exclusion() {
                        "无法更新截图隐藏，Windows 未能更改此窗口的捕获设置。"
                    } else {
                        "截图隐藏需要 Windows 10 2004 或更高版本。"
                    });
                    return SettingsAction::None;
                }
                self.general_error = None;
                cfg.hide_from_capture = enabled;

                SettingsAction::ConfigChanged
            }
            ControlId::ToggleToastEnabled => {
                cfg.toast_enabled = !cfg.toast_enabled;
                logger::info(
                    "SETTINGS",
                    &format!("Toast notifications -> {}", cfg.toast_enabled),
                );
                SettingsAction::ConfigChanged
            }
            ControlId::ToggleToastCometBorder => {
                if cfg.performance_mode {
                    return SettingsAction::None;
                }
                cfg.toast_comet_border = !cfg.toast_comet_border;
                logger::info(
                    "SETTINGS",
                    &format!("Toast comet border -> {}", cfg.toast_comet_border),
                );
                SettingsAction::ConfigChanged
            }
            ControlId::ToggleSeasonalDecor => {
                if cfg.performance_mode {
                    return SettingsAction::None;
                }
                cfg.seasonal_decor = !cfg.seasonal_decor;
                logger::info(
                    "SETTINGS",
                    &format!("Seasonal decor -> {}", cfg.seasonal_decor),
                );
                SettingsAction::ConfigChanged
            }
            ControlId::TogglePerformanceMode => {
                cfg.performance_mode = !cfg.performance_mode;

                logger::info(
                    "SETTINGS",
                    &format!("Performance mode -> {}", cfg.performance_mode),
                );
                SettingsAction::ConfigChanged
            }
            ControlId::SliderBlur
            | ControlId::SliderOpacity
            | ControlId::SliderSolidOpacity
            | ControlId::SliderLiquidGlassBgOpacity
            | ControlId::SliderLiquidGlassSpecular
            | ControlId::SliderLiquidGlassRefraction
            | ControlId::SliderLiquidGlassMagnify
            | ControlId::SliderTopOffset
            | ControlId::SliderExpandedWidth
            | ControlId::SliderStiffness
            | ControlId::SliderBounce
            | ControlId::SliderClockAlarmVolume => {
                self.dragging_slider = Some(hit);
                unsafe {
                    SetCapture(self.hwnd);
                }
                if let Some(r) = self.slider_rect(hit) {
                    let ratio = clamp01((lx - r.x) / r.w.max(1.0));
                    if apply_slider_ratio(hit, ratio, cfg) {
                        return SettingsAction::ConfigChanged;
                    }
                }
                SettingsAction::None
            }
            ControlId::ToggleAcrylicBorder => {
                if cfg.material == GlassMaterial::Solid {
                    cfg.solid_border = !cfg.solid_border;
                } else {
                    cfg.acrylic_border = !cfg.acrylic_border;
                }
                SettingsAction::ConfigChanged
            }
            ControlId::ToggleLiquidGlassBg => {
                cfg.liquid_glass_bg_enabled = !cfg.liquid_glass_bg_enabled;

                SettingsAction::ConfigChanged
            }
            ControlId::ToggleLiquidGlassSpecular => {
                cfg.liquid_glass_specular_enabled = !cfg.liquid_glass_specular_enabled;

                SettingsAction::ConfigChanged
            }
            ControlId::ToggleLiquidGlassRefraction => {
                cfg.liquid_glass_refraction_enabled = !cfg.liquid_glass_refraction_enabled;

                SettingsAction::ConfigChanged
            }
            ControlId::ToggleLiquidGlassMagnify => {
                cfg.liquid_glass_magnify_enabled = !cfg.liquid_glass_magnify_enabled;

                SettingsAction::ConfigChanged
            }
            ControlId::ToggleTransitionBlur => {
                cfg.transition_blur = !cfg.transition_blur;

                SettingsAction::ConfigChanged
            }
            ControlId::ToggleCoverAccent => {
                cfg.accent_from_cover = !cfg.accent_from_cover;

                SettingsAction::ConfigChanged
            }
            ControlId::ToggleAutoScale => {
                cfg.auto_scale = !cfg.auto_scale;

                logger::info(
                    "SETTINGS",
                    &format!("Auto scale -> {} (manual={}%)", cfg.auto_scale, cfg.manual_scale_percent),
                );
                SettingsAction::ConfigChanged
            }
            ControlId::ResetParam(field) => {
                if field.reset(cfg) {
                    if field == ResetField::HideInFullscreen {
                        self.clear_game_mode_ui_if_inactive(cfg);
                    } else if field == ResetField::ClockAlarmCustomAudio {
                        self.alarm_audio_pick_status.clear();
                    } else if field == ResetField::ClockWidgetEnabled && !cfg.clock_widget_enabled {
                        self.focused_input = None;
                        self.dragging_input = None;
                        self.clock_city_scroll = 0;
                    }
                    logger::info("SETTINGS", &format!("Reset parameter {:?}", field));
                    return SettingsAction::ConfigChanged;
                }
                SettingsAction::None
            }
            ControlId::ToggleSmtcAutoSelect => {
                cfg.smtc_auto_select = !cfg.smtc_auto_select;
                if !cfg.smtc_auto_select && cfg.smtc_manual_source_ids.is_empty() {
                    if let Some((first_id, _)) = self.smtc_session_choices.first() {
                        cfg.smtc_manual_source_ids.push(first_id.clone());
                    }
                }
                logger::info("SETTINGS", &format!("SMTC auto select -> {}", cfg.smtc_auto_select));
                SettingsAction::ConfigChanged
            }
            ControlId::ToggleCompactTitle => {
                cfg.show_compact_title = !cfg.show_compact_title;

                SettingsAction::ConfigChanged
            }
            ControlId::ToggleVisualizer => {
                cfg.show_visualizer = !cfg.show_visualizer;

                SettingsAction::ConfigChanged
            }
            ControlId::ToggleHideWidgetsDuringMedia => {
                cfg.hide_widgets_during_media = !cfg.hide_widgets_during_media;
                if !cfg.hide_widgets_during_media
                    && matches!(self.open_dropdown, Some((DropdownKind::MediaKeptWidgets, _)))
                {
                    self.close_dropdown();
                }
                logger::info(
                    "SETTINGS",
                    &format!("Hide widgets during media -> {}", cfg.hide_widgets_during_media),
                );
                SettingsAction::ConfigChanged
            }
            ControlId::ToggleLyricsEnabled => {
                cfg.lyrics_enabled = !cfg.lyrics_enabled;

                logger::info("SETTINGS", &format!("Lyrics enabled -> {}", cfg.lyrics_enabled));
                SettingsAction::ConfigChanged
            }
            ControlId::ToggleWordByWordLyrics => {
                cfg.word_by_word_lyrics = !cfg.word_by_word_lyrics;

                logger::info(
                    "SETTINGS",
                    &format!("Word-by-word lyrics -> {}", cfg.word_by_word_lyrics),
                );
                SettingsAction::ConfigChanged
            }
            ControlId::ToggleDualLineLyrics => {
                cfg.dual_line_lyrics = !cfg.dual_line_lyrics;
                if cfg.dual_line_lyrics {
                    if cfg.lyric_transition != LyricTransition::LineCarousel {
                        cfg.lyric_transition_fallback = cfg.lyric_transition;
                    }
                    cfg.lyric_transition = LyricTransition::LineCarousel;
                } else if cfg.lyric_transition == LyricTransition::LineCarousel {
                    cfg.lyric_transition = if cfg.lyric_transition_fallback == LyricTransition::LineCarousel {
                        LyricTransition::SlideBlur
                    } else {
                        cfg.lyric_transition_fallback
                    };
                }

                logger::info(
                    "SETTINGS",
                    &format!("Dual-line lyrics -> {}", cfg.dual_line_lyrics),
                );
                SettingsAction::ConfigChanged
            }
            ControlId::ToggleBrowserLyricsAutoAlign => {
                cfg.browser_lyrics_auto_align = !cfg.browser_lyrics_auto_align;
                logger::info(
                    "SETTINGS",
                    &format!("Browser lyrics auto-align -> {}", cfg.browser_lyrics_auto_align),
                );
                SettingsAction::ConfigChanged
            }
            ControlId::ToggleBrowserUiaUrlProbe => {
                cfg.browser_uia_url_probe = !cfg.browser_uia_url_probe;
                logger::info(
                    "SETTINGS",
                    &format!("Browser UIA URL probe -> {}", cfg.browser_uia_url_probe),
                );
                SettingsAction::ConfigChanged
            }
            ControlId::ToggleBrowserBridgeEnabled => {
                cfg.browser_bridge_enabled = !cfg.browser_bridge_enabled;
                if cfg.browser_bridge_enabled && cfg.browser_bridge_token.trim().is_empty() {
                    cfg.browser_bridge_token =
                        crate::lyrics::browser_bridge::ensure_bridge_token(&cfg.browser_bridge_token);
                }
                logger::info(
                    "SETTINGS",
                    &format!("Browser bridge enabled -> {}", cfg.browser_bridge_enabled),
                );
                SettingsAction::ConfigChanged
            }
            ControlId::BtnInstallBrowserExtension => {
                if self.browser_ext_pending {
                    return SettingsAction::None;
                }
                cfg.browser_bridge_enabled = true;
                cfg.browser_bridge_token =
                    crate::lyrics::browser_bridge::ensure_bridge_token(&cfg.browser_bridge_token);
                crate::lyrics::sync_browser_bridge_config(
                    true,
                    cfg.browser_bridge_port,
                    &cfg.browser_bridge_token,
                );
                let port = cfg.browser_bridge_port;
                let token = cfg.browser_bridge_token.clone();
                let slot = std::sync::Arc::clone(&self.browser_ext_slot);
                self.browser_ext_pending = true;
                self.browser_ext_status = "正在准备扩展…".to_string();
                self.sync_telemetry_timer();
                if std::thread::Builder::new()
                    .name("wacisland-ext-install".into())
                    .stack_size(256 * 1024)
                    .spawn(move || {
                        let res = crate::lyrics::browser_bridge::install_browser_extension_guided(port, &token);
                        if let Ok(mut g) = slot.lock() {
                            *g = Some(res);
                        }
                    })
                    .is_err()
                {
                    self.browser_ext_pending = false;
                    self.browser_ext_status = format!("{}spawn failed", crate::i18n::tr("扩展安装失败："));
                    self.sync_telemetry_timer();
                }
                SettingsAction::ConfigChanged
            }
            ControlId::ToggleMousePassthrough => {
                cfg.mouse_passthrough = !cfg.mouse_passthrough;

                logger::info(
                    "SETTINGS",
                    &format!("Mouse passthrough -> {}", cfg.mouse_passthrough),
                );
                SettingsAction::ConfigChanged
            }
            ControlId::BtnHotkeyToggleVisible => {
                self.focused_input = None;
                self.search_focused = false;
                self.recording_hotkey = if self.recording_hotkey == Some(HotkeySlot::ToggleVisible) {
                    None
                } else {
                    Some(HotkeySlot::ToggleVisible)
                };
                SettingsAction::None
            }
            ControlId::BtnHotkeyToggleExpand => {
                self.focused_input = None;
                self.search_focused = false;
                self.recording_hotkey = if self.recording_hotkey == Some(HotkeySlot::ToggleExpand) {
                    None
                } else {
                    Some(HotkeySlot::ToggleExpand)
                };
                SettingsAction::None
            }
            ControlId::ToggleWidgetExpand => {
                cfg.widget_expand_enabled = !cfg.widget_expand_enabled;

                logger::info(
                    "SETTINGS",
                    &format!("Widget expand enabled -> {}", cfg.widget_expand_enabled),
                );
                SettingsAction::ConfigChanged
            }
            ControlId::ToggleResourceWidget => {
                let next = !cfg.resource_widget_enabled;
                cfg.set_widget_enabled(WidgetKind::Resource, next);
                if !next {
                    self.close_dropdown();
                    self.scroll_y = 0.0;
                }

                logger::info("SETTINGS", &format!("Resource widget -> {}", next));
                SettingsAction::ConfigChanged
            }
            ControlId::ToggleResourceCpu => {
                cfg.resource_show_cpu = !cfg.resource_show_cpu;

                SettingsAction::ConfigChanged
            }
            ControlId::ToggleResourceGpu => {
                cfg.resource_show_gpu = !cfg.resource_show_gpu;

                SettingsAction::ConfigChanged
            }
            ControlId::ToggleResourceRam => {
                cfg.resource_show_ram = !cfg.resource_show_ram;

                SettingsAction::ConfigChanged
            }
            ControlId::SelectResourceStyle(style) => {
                if cfg.resource_style != style {
                    cfg.resource_style = style;

                    return SettingsAction::ConfigChanged;
                }
                SettingsAction::None
            }
            ControlId::ToggleNetworkWidget => {
                let next = !cfg.network_widget_enabled;
                cfg.set_widget_enabled(WidgetKind::Network, next);
                if !next {
                    self.close_dropdown();
                    self.scroll_y = 0.0;
                }

                logger::info("SETTINGS", &format!("Network widget -> {}", next));
                SettingsAction::ConfigChanged
            }
            ControlId::ToggleNetworkDownload => {
                cfg.network_show_download = !cfg.network_show_download;

                SettingsAction::ConfigChanged
            }
            ControlId::ToggleNetworkUpload => {
                cfg.network_show_upload = !cfg.network_show_upload;

                SettingsAction::ConfigChanged
            }
            ControlId::SelectNetworkStyle(style) => {
                if cfg.network_style != style {
                    cfg.network_style = style;

                    return SettingsAction::ConfigChanged;
                }
                SettingsAction::None
            }
            ControlId::ToggleWeatherWidget => {
                let next = !cfg.weather_widget_enabled;
                cfg.set_widget_enabled(WidgetKind::Weather, next);
                if !next {
                    self.close_dropdown();
                    self.focused_input = None;
                    self.dragging_input = None;
                    self.scroll_y = 0.0;
                }

                logger::info("SETTINGS", &format!("Weather widget -> {}", next));
                SettingsAction::ConfigChanged
            }
            ControlId::ToggleClipboardWidget => {
                let next = !cfg.clipboard_widget_enabled;
                cfg.set_widget_enabled(WidgetKind::Clipboard, next);
                if !next {
                    self.close_dropdown();
                    self.scroll_y = 0.0;
                }

                logger::info("SETTINGS", &format!("Clipboard widget -> {}", next));
                SettingsAction::ConfigChanged
            }
            ControlId::SelectClipboardStyle(style) => {
                if cfg.clipboard_style != style {
                    cfg.clipboard_style = style;
                    return SettingsAction::ConfigChanged;
                }
                SettingsAction::None
            }
            ControlId::ToggleBatteryWidget => {
                let next = !cfg.battery_widget_enabled;
                cfg.set_widget_enabled(WidgetKind::Battery, next);
                if !next {
                    self.close_dropdown();
                    self.scroll_y = 0.0;
                }
                logger::info("SETTINGS", &format!("Battery widget -> {}", next));
                SettingsAction::ConfigChanged
            }
            ControlId::SelectBatteryStyle(style) => {
                if cfg.battery_style != style {
                    cfg.battery_style = style;
                    return SettingsAction::ConfigChanged;
                }
                SettingsAction::None
            }
            ControlId::ToggleCalendarWidget => {
                let next = !cfg.calendar_widget_enabled;
                cfg.set_widget_enabled(WidgetKind::Calendar, next);
                if !next {
                    self.close_dropdown();
                    self.focused_input = None;
                    self.dragging_input = None;
                    self.cal_composer_open = false;
                    self.scroll_y = 0.0;
                }
                logger::info("SETTINGS", &format!("Calendar widget -> {}", next));
                SettingsAction::ConfigChanged
            }
            ControlId::ToggleClockWidget => {
                let next = !cfg.clock_widget_enabled;
                cfg.set_widget_enabled(WidgetKind::Clock, next);
                if !next {
                    self.close_dropdown();
                    self.focused_input = None;
                    self.dragging_input = None;
                    self.clock_city_scroll = 0;
                    self.scroll_y = 0.0;
                    crate::alarm_audio::stop_alarm_sound();
                }
                logger::info("SETTINGS", &format!("Clock widget -> {}", next));
                SettingsAction::ConfigChanged
            }
            ControlId::ToggleClockAlarmSound => {
                cfg.clock_alarm_sound = !cfg.clock_alarm_sound;
                if !cfg.clock_alarm_sound { crate::alarm_audio::stop_alarm_sound(); }
                SettingsAction::ConfigChanged
            }
            ControlId::BtnClockAlarmPreview => {
                self.try_preview_alarm_sound(cfg);
                SettingsAction::None
            }
            ControlId::BtnClockAlarmPickFile => {
                if !self.alarm_audio_pick_pending {
                    self.alarm_audio_pick_pending = true;
                    self.alarm_audio_pick_status = "请在系统弹窗中选择音频文件…".to_string();
                    self.sync_telemetry_timer();
                    let (slot, en) = (std::sync::Arc::clone(&self.alarm_audio_pick_slot), crate::i18n::is_english());
                    if std::thread::Builder::new().name("wacisland-pick-audio".into()).stack_size(128 * 1024).spawn(move || {
                        let res = crate::alarm_audio::pick_local_audio_file_blocking(en);
                        if let Ok(mut g) = slot.lock() { *g = Some(res); }
                    }).is_err() {
                        self.alarm_audio_pick_pending = false;
                        self.alarm_audio_pick_status = crate::i18n::pick("无法启动文件选择窗口", "Cannot open file picker").to_string();
                        self.sync_telemetry_timer();
                    }
                }
                SettingsAction::None
            }
            ControlId::BtnClockAlarmClearFile => {
                cfg.clock_alarm_custom_path.clear();
                self.alarm_audio_pick_status.clear();
                if cfg.clock_alarm_ringtone == crate::clock::AlarmRingtone::Custom {
                    cfg.clock_alarm_ringtone = crate::clock::AlarmRingtone::Morning;
                }
                crate::alarm_audio::stop_preview_sound();
                SettingsAction::ConfigChanged
            }
            ControlId::BtnClockCityRegion(reg) => {
                self.clock_city_region = reg;
                self.clock_city_scroll = 0;
                SettingsAction::None
            }
            ControlId::BtnClockCityToggle(cid) => {
                if let Some(pos) = cfg.clock_world_cities.iter().position(|c| c == cid) {
                    cfg.clock_world_cities.remove(pos);
                    if cfg.clock_default_city == cid { cfg.clock_default_city.clear(); }
                } else {
                    cfg.clock_world_cities.push(cid.to_string());
                }
                SettingsAction::ConfigChanged
            }
            ControlId::BtnClockCityDefault(cid) => {
                if cfg.clock_default_city == cid {
                    cfg.clock_default_city.clear();
                } else {
                    if !cfg.clock_world_cities.iter().any(|c| c == cid) { cfg.clock_world_cities.push(cid.to_string()); }
                    cfg.clock_default_city = cid.to_string();
                }
                SettingsAction::ConfigChanged
            }
            ControlId::ToggleClockPomoAutoNext => {
                cfg.clock_pomo_auto_next = !cfg.clock_pomo_auto_next;
                SettingsAction::ConfigChanged
            }
            ControlId::ToggleAiQuotaWidget => {
                let next = !cfg.ai_quota_widget_enabled;
                cfg.set_widget_enabled(WidgetKind::AiQuota, next);
                if !next {
                    self.close_dropdown();
                    self.scroll_y = 0.0;
                }
                logger::info("SETTINGS", &format!("AI Quota widget -> {}", next));
                SettingsAction::ConfigChanged
            }
            ControlId::ToggleFileRelayWidget => {
                let next = !cfg.file_relay_widget_enabled;
                cfg.set_widget_enabled(WidgetKind::FileRelay, next);
                if !next {
                    self.close_dropdown();
                    self.scroll_y = 0.0;
                }
                logger::info("SETTINGS", &format!("File Relay widget -> {}", next));
                SettingsAction::ConfigChanged
            }
            ControlId::ToggleFileRelayMoveOnDrag => {
                cfg.file_relay_move_on_drag = !cfg.file_relay_move_on_drag;
                SettingsAction::ConfigChanged
            }
            ControlId::BtnCalendarToggleComposer => {
                self.cal_composer_open = !self.cal_composer_open;
                self.cal_editing_id = None;
                self.cal_form_hint.clear();
                if self.cal_composer_open {
                    let (y, m, d, _) = crate::calendar::local_now();
                    self.cal_title_buf.clear();
                    self.cal_date_buf = crate::calendar::format_ymd(y, m, d);
                    self.cal_time_buf.clear();
                    self.cal_end_time_buf.clear();
                    self.cal_repeat_draft = ScheduleRepeat::Once;
                    self.focused_input = Some(WeatherInputField::CalendarTitle);
                    self.input_caret = 0;
                    self.input_anchor = 0;
                } else {
                    self.focused_input = None;
                }
                SettingsAction::None
            }
            ControlId::BtnCalendarCancelComposer => {
                self.cal_composer_open = false;
                self.cal_editing_id = None;
                self.cal_title_buf.clear();
                self.cal_time_buf.clear();
                self.cal_end_time_buf.clear();
                self.cal_repeat_draft = ScheduleRepeat::Once;
                self.cal_form_hint.clear();
                self.focused_input = None;
                SettingsAction::None
            }
            ControlId::BtnCalendarEditSchedule(id) => {
                if let Some(item) = cfg.calendar_schedules.iter().find(|s| s.id == id) {
                    self.cal_editing_id = Some(id);
                    self.cal_title_buf = item.title.clone();
                    self.cal_date_buf = item.date.clone();
                    self.cal_time_buf = item.time.clone();
                    self.cal_end_time_buf = item.end_time.clone();
                    self.cal_repeat_draft = item.repeat;
                    self.cal_form_hint.clear();
                    self.cal_composer_open = true;
                    self.focused_input = Some(WeatherInputField::CalendarTitle);
                    let end = self.cal_title_buf.chars().count();
                    self.input_caret = end;
                    self.input_anchor = end;
                    self.scroll_y = self.scroll_y.min(110.0);
                }
                SettingsAction::None
            }
            ControlId::BtnCalendarFilter(filter) => {
                self.cal_list_filter = filter;
                self.scroll_y = 0.0;
                SettingsAction::None
            }
            ControlId::BtnCalendarAddSchedule => {
                if self.commit_calendar_composer(cfg) {
                    SettingsAction::ConfigChanged
                } else {
                    SettingsAction::None
                }
            }
            ControlId::BtnCalendarDeleteSchedule(id) => {
                let confirmed = self
                    .cal_delete_confirm
                    .is_some_and(|(cid, at)| cid == id && at.elapsed().as_secs_f32() <= 4.0);
                if !confirmed {
                    self.cal_delete_confirm = Some((id, std::time::Instant::now()));
                    return SettingsAction::None;
                }
                self.cal_delete_confirm = None;
                if self.cal_editing_id == Some(id) {
                    self.cal_editing_id = None;
                    self.cal_composer_open = false;
                    self.focused_input = None;
                }
                let before = cfg.calendar_schedules.len();
                cfg.calendar_schedules.retain(|s| s.id != id);
                if cfg.calendar_schedules.len() != before {
                    return SettingsAction::ConfigChanged;
                }
                SettingsAction::None
            }
            ControlId::InputWeather(field) => {
                let text = self.input_text_clone(field, cfg);
                let char_len = text.chars().count();
                let is_double = self
                    .last_input_click
                    .is_some_and(|(f, at)| f == field && at.elapsed().as_millis() <= 360);
                let was_focused = self.focused_input == Some(field);
                self.focused_input = Some(field);
                if is_double {
                    self.input_anchor = 0;
                    self.input_caret = char_len;
                    self.last_input_click = None;
                    self.dragging_input = None;
                } else if let Some(box_r) = self.slider_rect(ControlId::InputWeather(field)) {
                    let inner_w = (box_r.w - 16.0).max(16.0);
                    let scroll_x = if was_focused {
                        self.compute_input_scroll_x(&text, self.input_caret, inner_w)
                    } else {
                        0.0
                    };
                    let idx = self.hit_test_input_x(&text, (lx - (box_r.x + 8.0)) + scroll_x);
                    self.input_caret = idx;
                    self.input_anchor = idx;
                    self.last_input_click = Some((field, Instant::now()));
                    self.dragging_input = Some((field, box_r));
                    unsafe {
                        let _ = SetCapture(self.hwnd);
                    }
                } else {
                    self.input_caret = char_len;
                    self.input_anchor = char_len;
                }
                SettingsAction::None
            }
            ControlId::BtnWeatherSearchCity => {
                self.trigger_city_search(cfg);
                SettingsAction::None
            }
            ControlId::SelectWeatherCity(idx) => {
                if let Some(cand) = self.city_candidates.get(idx).cloned() {
                    cfg.weather_auto_location = false;
                    cfg.weather_city_name = cand.name.clone();
                    cfg.weather_city_lat = cand.lat;
                    cfg.weather_city_lon = cand.lon;
                    cfg.weather_city_id = cand.location_id;
                    self.city_query_buf = cand.name.clone();
                    self.city_candidates.clear();
                    self.city_search_status = if crate::i18n::is_english() {
                        format!("City set: {} · {}", cand.name, cand.subtitle)
                    } else {
                        format!("已锁定城市：{} · {}", cand.name, cand.subtitle)
                    };
                    self.focused_input = None;

                    return SettingsAction::ConfigChanged;
                }
                SettingsAction::None
            }
            ControlId::BtnWidgetOrderPrev(kind) => {
                if cfg.move_widget_order(kind, -1) {

                    return SettingsAction::ConfigChanged;
                }
                SettingsAction::None
            }
            ControlId::BtnWidgetOrderNext(kind) => {
                if cfg.move_widget_order(kind, 1) {

                    return SettingsAction::ConfigChanged;
                }
                SettingsAction::None
            }
            ControlId::BtnLyricOffsetMinus => {
                cfg.lyrics_offset_secs -= 0.1;
                cfg.sanitize();

                logger::info("SETTINGS", &format!("Lyrics offset -> {:.1}s", cfg.lyrics_offset_secs));
                SettingsAction::ConfigChanged
            }
            ControlId::BtnLyricOffsetPlus => {
                cfg.lyrics_offset_secs += 0.1;
                cfg.sanitize();

                logger::info("SETTINGS", &format!("Lyrics offset -> {:.1}s", cfg.lyrics_offset_secs));
                SettingsAction::ConfigChanged
            }
            ControlId::BtnUiFontSizeMinus => {
                cfg.ui_font_size_px = cfg.ui_font_size_px.saturating_sub(1);
                cfg.sanitize();
                logger::info("SETTINGS", &format!("UI font size -> {}px", cfg.ui_font_size_px));
                SettingsAction::ConfigChanged
            }
            ControlId::BtnUiFontSizePlus => {
                cfg.ui_font_size_px = cfg.ui_font_size_px.saturating_add(1);
                cfg.sanitize();
                logger::info("SETTINGS", &format!("UI font size -> {}px", cfg.ui_font_size_px));
                SettingsAction::ConfigChanged
            }
            ControlId::Dropdown(_)
            | ControlId::DropdownOption(_, _)
            | ControlId::SmtcSessionMove(_, _) => SettingsAction::None,
            ControlId::BtnOpenRepo => {
                open_url("https://github.com/GEORGEWWWU/Wacisland");
                SettingsAction::None
            }
            ControlId::BtnOpenHomepage => {
                open_url("https://georgewu.top");
                SettingsAction::None
            }
            ControlId::BtnOpenBlog => {
                open_url("https://blog.georgewu.top");
                SettingsAction::None
            }
            ControlId::BtnOpenConfigDir => {
                if let Some(dir) = AppConfig::config_path().parent() {
                    let wide = windows::core::HSTRING::from(dir.as_os_str());
                    unsafe {
                        ShellExecuteW(None, w!("open"), &wide, None, None, SW_SHOW);
                    }
                }
                SettingsAction::None
            }
            ControlId::BtnExportConfig | ControlId::BtnImportConfig => {
                if !self.config_io_pending {
                    let is_export = hit == ControlId::BtnExportConfig;
                    self.config_io_pending = true;
                    self.config_io_status.clear();
                    self.sync_telemetry_timer();
                    let (slot, en) = (
                        std::sync::Arc::clone(&self.config_io_slot),
                        crate::i18n::is_english(),
                    );
                    if std::thread::Builder::new()
                        .name("wacisland-pick-config".into())
                        .stack_size(128 * 1024)
                        .spawn(move || {
                            let res = crate::alarm_audio::pick_config_file_blocking(is_export, en);
                            if let Ok(mut g) = slot.lock() {
                                *g = Some((is_export, res));
                            }
                        })
                        .is_err()
                    {
                        self.config_io_pending = false;
                        self.sync_telemetry_timer();
                    }
                }
                SettingsAction::None
            }
            ControlId::BtnOpenLogFile => {
                let path = logger::log_path();
                if path.exists() {
                    let arg = windows::core::HSTRING::from(format!("/select,\"{}\"", path.display()));
                    unsafe {
                        ShellExecuteW(None, w!("open"), w!("explorer.exe"), &arg, None, SW_SHOW);
                    }
                } else if let Some(dir) = path.parent() {
                    let wide = windows::core::HSTRING::from(dir.as_os_str());
                    unsafe {
                        ShellExecuteW(None, w!("open"), &wide, None, None, SW_SHOW);
                    }
                }
                SettingsAction::None
            }
            ControlId::BtnResetDefaults => {
                if !self.reset_confirm_pending {
                    self.reset_confirm_pending = true;
                    return SettingsAction::None;
                }
                self.reset_confirm_pending = false;
                if crate::desktop::starts_at_sign_in() {
                    if let Err(err) = crate::desktop::set_start_at_sign_in(false) {
                        logger::warn("SETTINGS", &format!("Could not reset sign-in startup: {err}"));
                        self.general_error = Some("无法恢复开机自启设置，请检查 Windows 启动项权限。");
                        self.active_tab = SettingsTab::General;
                        self.sync_telemetry_timer();
                        return SettingsAction::None;
                    }
                }
                if cfg.hide_from_capture || cfg.material == GlassMaterial::LiquidGlass {
                    if let Err(err) = crate::desktop::exclude_from_capture(island, false) {
                        logger::warn("SETTINGS", &format!("Could not reset capture exclusion: {err}"));
                        self.general_error = Some("无法恢复截图隐藏，Windows 未能更改此窗口的捕获设置。");
                        self.active_tab = SettingsTab::General;
                        self.sync_telemetry_timer();
                        return SettingsAction::None;
                    }
                }
                self.general_error = None;
                crate::alarm_audio::stop_alarm_sound();
                crate::alarm_audio::cancel_audio_picker();
                self.alarm_audio_pick_status.clear();
                self.clock_city_scroll = 0;
                *cfg = AppConfig::default();

                logger::info("SETTINGS", "Reset all settings to defaults (double-confirmed)");
                SettingsAction::ConfigChanged
            }
        }
    }

    pub fn on_lbutton_up(&mut self, cfg: &mut AppConfig) -> bool {
        if let Some((_, _, _, _, t0)) = self.dragging_window.take() {
            self.last_activity_at = Instant::now();
            unsafe {
                let _ = ReleaseCapture();
            }
            let drag_ms = t0.elapsed().as_millis();
            if drag_ms >= 250 {
                logger::info(
                    "SETTINGS",
                    &format!("Settings window drag ended (duration={}ms, non_modal=true)", drag_ms),
                );
            }
            return false;
        }
        if self.sidebar.dragging {
            self.sidebar.finish();
            if cfg.sidebar_order != self.sidebar.order {
                cfg.sidebar_order.clone_from(&self.sidebar.order);
                cfg.save();
            }
            unsafe { let _ = ReleaseCapture(); }
            return true;
        }
        if self.dragging_input.take().is_some() {
            self.last_activity_at = Instant::now();
            unsafe {
                let _ = ReleaseCapture();
            }
            return true;
        }
        if let Some(sid) = self.dragging_slider.take() {
            self.last_activity_at = Instant::now();
            unsafe { let _ = ReleaseCapture(); }
            cfg.save();
            if sid == ControlId::SliderClockAlarmVolume { self.try_preview_alarm_sound(cfg); }
            return true;
        }
        false
    }

    pub fn cancel_sidebar_drag(&mut self, cfg: &AppConfig) -> bool {
        if self.dragging_window.take().is_some() {
            unsafe {
                let _ = ReleaseCapture();
            }
        }
        if !self.sidebar.dragging { return false; }
        self.sidebar.cancel(&cfg.sidebar_order);
        unsafe { let _ = ReleaseCapture(); }
        true
    }

    fn render_search_highlight(&mut self, cx: f32, cw: f32, located: Option<Rect>, theme: Theme) {
        let Some((index, requested, started)) = self.search_highlight else { return; };
        let title = search::ITEMS[index].1;
        let located = located.or_else(|| if title == "材质" {
            Some(Rect { x: cx, y: 66.0, w: cw, h: 102.0 })
        } else { None });
        let Some(mut row) = located else {
            draw_text_s(&self.dc, "该设置在启用对应功能或选择相应模式后显示", &self.fmt_row_sub,
                Rect { x: cx, y: 40.0, w: cw, h: 20.0 }, theme.text_secondary);
            if requested.elapsed().as_secs_f32() > 2.0 { self.search_highlight = None; }
            return;
        };
        if row.h < 36.0 { row.y -= 8.0; row.h = 38.0; }
        row.x = cx; row.w = cw;
        if row.y < 52.0 || row.y + row.h > SETTINGS_H_DIP - 14.0 {
            let next = (self.scroll_y + row.y - 80.0).clamp(0.0, self.max_scroll_y);
            if (next - self.scroll_y).abs() > 0.5 {
                self.scroll_y = next;
                return;
            }
        }
        let started = started.unwrap_or_else(Instant::now);
        self.search_highlight = Some((index, requested, Some(started)));
        let age = started.elapsed().as_secs_f32();
        if age >= 1.6 { self.search_highlight = None; return; }
        let alpha = search::highlight_alpha(age);
        unsafe { self.dc.PushAxisAlignedClip(&Rect { x: cx - 7.0, y: 48.0, w: cw + 14.0, h: SETTINGS_H_DIP - 58.0 }.d2d(), D2D1_ANTIALIAS_MODE_PER_PRIMITIVE); }
        fill_rr(&self.dc, row, 8.0,
            windows::Win32::Graphics::Direct2D::Common::D2D1_COLOR_F { a: 0.22 * alpha, ..theme.accent });
        unsafe { self.dc.PopAxisAlignedClip(); }
    }

    fn render_search_box(&mut self, theme: Theme) {
        let r = Rect { x: RAIL_INSET + 10.0, y: RAIL_INSET + 64.0, w: RAIL_W - 20.0, h: 30.0 };
        if self.search_focused {
            self.ime_anchor_dip = Some((r.x + 28.0, r.y + r.h + 2.0));
        }
        fill_rr(&self.dc, r, 7.0, if self.search_focused { theme.active_bg } else { theme.pill_bg });
        self.svg.draw(&self.dc, IconKind::Search, r.x + 14.0, r.y + 15.0, 14.0, if self.search_focused { theme.icon_primary } else { theme.icon_muted }, if self.search_focused { 1.0 } else { 0.85 });
        let text = if self.search_text.is_empty() { if self.search_focused { "|" } else { "搜索设置" } } else { &self.search_text };
        draw_text_s(&self.dc, text, &self.fmt_nav, Rect { x: r.x + 28.0, y: r.y, w: r.w - 52.0, h: r.h }, theme.text_secondary);
        self.zones.push(HitZone { id: ControlId::SearchInput, rect: r });
        if !self.search_text.is_empty() {
            self.svg.draw(&self.dc, IconKind::Close, r.x + r.w - 13.0, r.y + 15.0, 11.0, theme.icon_muted, 1.0);
            self.zones.push(HitZone { id: ControlId::SearchClear, rect: Rect { x: r.x + r.w - 26.0, y: r.y, w: 26.0, h: r.h } });
        }
    }

    fn render_search_results(&mut self, cx: f32, cw: f32, theme: Theme, cfg: &AppConfig) {
        draw_text_s(&self.dc, "搜索设置", &self.fmt_page_title, Rect { x: cx, y: 16.0, w: cw, h: 24.0 }, theme.text_primary);
        let query = search::normalize(&self.search_text);
        let mut results: Vec<_> = search::ITEMS.iter().enumerate().filter(|(_, (tab, title, desc))| search::visible(cfg, *tab, title) && search::matches(&query, title, desc)).collect();
        results.sort_by_key(|(index, (tab, _, _))| {
            let rank = match tab {
                SettingsTab::General => 0, SettingsTab::Appearance => 1,
                SettingsTab::Media => 2, SettingsTab::Layout => 3, SettingsTab::About => 4,
                SettingsTab::WidgetResource
                | SettingsTab::WidgetNetwork
                | SettingsTab::WidgetWeather
                | SettingsTab::WidgetClipboard
                | SettingsTab::WidgetBattery
                | SettingsTab::WidgetCalendar
                | SettingsTab::WidgetClock
                | SettingsTab::WidgetAiQuota
                | SettingsTab::WidgetFileRelay => {
                    let kind = match tab {
                        SettingsTab::WidgetResource => WidgetKind::Resource,
                        SettingsTab::WidgetNetwork => WidgetKind::Network,
                        SettingsTab::WidgetWeather => WidgetKind::Weather,
                        SettingsTab::WidgetClipboard => WidgetKind::Clipboard,
                        SettingsTab::WidgetBattery => WidgetKind::Battery,
                        SettingsTab::WidgetCalendar => WidgetKind::Calendar,
                        SettingsTab::WidgetClock => WidgetKind::Clock,
                        SettingsTab::WidgetFileRelay => WidgetKind::FileRelay,
                        _ => WidgetKind::AiQuota,
                    };
                    5 + cfg.sidebar_order.iter().position(|k| *k == kind).unwrap_or(kind.index())
                }
            };
            (rank, *index)
        });
        self.max_scroll_y = (results.len() as f32 * 58.0 - (SETTINGS_H_DIP - 64.0)).max(0.0);
        self.scroll_y = self.scroll_y.min(self.max_scroll_y);
        unsafe { self.dc.PushAxisAlignedClip(&Rect { x: cx, y: 48.0, w: cw, h: SETTINGS_H_DIP - 58.0 }.d2d(), D2D1_ANTIALIAS_MODE_PER_PRIMITIVE); }
        if results.is_empty() {
            draw_text_s(&self.dc, "没有找到匹配的设置项", &self.fmt_row_title, Rect { x: cx, y: 64.0, w: cw, h: 36.0 }, theme.text_muted);
        }
        for (i, (index, (tab, title, desc))) in results.iter().enumerate() {
            let r = Rect { x: cx, y: 52.0 + i as f32 * 58.0 - self.scroll_y, w: cw, h: 54.0 };
            if r.y + r.h <= 48.0 || r.y >= SETTINGS_H_DIP - 10.0 { continue; }
            fill_rr(&self.dc, r, 6.0, if self.hovered == Some(ControlId::SearchResult(*index)) { theme.hover_bg } else { theme.card_bg });
            draw_text_s(&self.dc, title, &self.fmt_row_title, Rect { x: r.x + 12.0, y: r.y + 4.0, w: r.w - 24.0, h: 22.0 }, theme.text_primary);
            let page = match tab { SettingsTab::General => "通用设置", SettingsTab::Appearance => "外观与材质", SettingsTab::Media => "媒体与待机", SettingsTab::Layout => "布局与交互", SettingsTab::About => "性能与关于", SettingsTab::WidgetResource => "资源监控", SettingsTab::WidgetNetwork => "网络监控", SettingsTab::WidgetWeather => "实时天气", SettingsTab::WidgetClipboard => "剪贴板", SettingsTab::WidgetBattery => "设备电量", SettingsTab::WidgetCalendar => "日历日程", SettingsTab::WidgetClock => "时钟计时", SettingsTab::WidgetAiQuota => "Agent 监控", SettingsTab::WidgetFileRelay => "文件中转站" };
            draw_text_s(&self.dc, &format!("{} · {}", crate::i18n::tr(page), crate::i18n::tr(desc)), &self.fmt_row_sub, Rect { x: r.x + 12.0, y: r.y + 27.0, w: r.w - 24.0, h: 20.0 }, theme.text_muted);
            self.zones.push(HitZone { id: ControlId::SearchResult(*index), rect: Rect { y: r.y.max(48.0), h: (r.y+r.h).min(SETTINGS_H_DIP-10.0)-r.y.max(48.0), ..r } });
        }
        unsafe { self.dc.PopAxisAlignedClip(); }
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_nav_row(
        &mut self,
        nr: Rect,
        tab: SettingsTab,
        icon: IconKind,
        label: &str,
        active: bool,
        hovered: bool,
        right_pad: f32,
        theme: Theme,
    ) {
        if active {
            fill_rr(&self.dc, nr, 7.0, theme.active_bg);
        } else if hovered {
            fill_rr(&self.dc, nr, 7.0, theme.hover_bg);
        }
        self.svg.draw(
            &self.dc,
            icon,
            nr.x + 17.0,
            nr.y + nr.h * 0.5,
            15.0,
            if active { theme.icon_primary } else { theme.icon_muted },
            if active { 1.0 } else { 0.85 },
        );
        draw_text_s(
            &self.dc,
            label,
            &self.fmt_nav,
            Rect { x: nr.x + 35.0, y: nr.y, w: nr.w - right_pad, h: nr.h },
            if active { theme.text_primary } else { theme.text_secondary },
        );
        self.zones.push(HitZone { id: ControlId::Nav(tab), rect: nr });
    }

    fn render_sidebar_features(&mut self, theme: Theme) {
        let mut order = [WidgetKind::Resource; WidgetKind::COUNT];
        let mut n = 0;
        for &kind in &self.sidebar.order {
            if self.sidebar.floating != Some(kind) { order[n] = kind; n += 1; }
        }
        if let Some(kind) = self.sidebar.floating { order[n] = kind; }
        for kind in order {
            let (tab, icon) = match kind {
                WidgetKind::Resource => (SettingsTab::WidgetResource, IconKind::Cpu),
                WidgetKind::Network => (SettingsTab::WidgetNetwork, IconKind::Network),
                WidgetKind::Weather => (SettingsTab::WidgetWeather, IconKind::Weather),
                WidgetKind::Clipboard => (SettingsTab::WidgetClipboard, IconKind::Log),
                WidgetKind::Battery => (SettingsTab::WidgetBattery, IconKind::Power),
                WidgetKind::Calendar => (SettingsTab::WidgetCalendar, IconKind::Calendar),
                WidgetKind::Clock => (SettingsTab::WidgetClock, IconKind::Delay),
                WidgetKind::AiQuota => (SettingsTab::WidgetAiQuota, IconKind::Sparkles),
                WidgetKind::FileRelay => (SettingsTab::WidgetFileRelay, IconKind::Folder),
            };
            let lifted = self.sidebar.floating == Some(kind) && self.sidebar.lift > 0.0;
            let nr = Rect { x: RAIL_ITEM_X, y: self.sidebar.y[kind.index()], w: RAIL_ITEM_W, h: sidebar::ROW_H };
            let active = self.active_tab == tab;
            let hovered = self.hovered == Some(ControlId::Nav(tab))
                || self.hovered == Some(ControlId::SidebarGrip(kind));
            self.draw_nav_row(nr, tab, icon, kind.label_zh(), active || lifted, hovered, 60.0, theme);
            let raw_alpha = self.sidebar.grip_alpha[kind.index()];
            if raw_alpha > 0.001 {
                let eased = raw_alpha * raw_alpha * (3.0 - 2.0 * raw_alpha);
                let grip_color = windows::Win32::Graphics::Direct2D::Common::D2D1_COLOR_F {
                    a: theme.text_muted.a * eased,
                    ..theme.text_muted
                };
                for offset in [-2.0, 2.0] {
                    fill_rr(&self.dc, Rect { x: nr.x + nr.w - 18.0,
                        y: nr.y + nr.h * 0.5 - 0.7 + offset, w: 10.0, h: 1.4 }, 0.7, grip_color);
                }
            }
            self.zones.push(HitZone { id: ControlId::SidebarGrip(kind),
                rect: Rect { x: nr.x + nr.w - 26.0, y: nr.y, w: 26.0, h: nr.h } });
        }
    }

    fn refresh_text_formats(&mut self, gpu: &GpuContext) {
        let gen = crate::gfx::ui_font_generation();
        if self.font_gen == gen {
            return;
        }
        if let Ok(([
            fmt_brand,
            fmt_page_title,
            fmt_row_title,
            fmt_row_sub,
            fmt_nav,
            fmt_badge,
            fmt_tag,
            fmt_stat_val,
            fmt_btn,
            fmt_input,
            fmt_brand_ver,
        ], brand_metrics)) = create_settings_text_formats(gpu)
        {
            self.font_gen = gen;
            self.fmt_brand = fmt_brand;
            self.fmt_brand_ver = fmt_brand_ver;
            self.brand_metrics = brand_metrics;
            self.fmt_page_title = fmt_page_title;
            self.fmt_row_title = fmt_row_title;
            self.fmt_row_sub = fmt_row_sub;
            self.fmt_nav = fmt_nav;
            self.fmt_badge = fmt_badge;
            self.fmt_tag = fmt_tag;
            self.fmt_stat_val = fmt_stat_val;
            self.fmt_btn = fmt_btn;
            self.fmt_input = fmt_input;
        }
    }

    pub fn render(
        &mut self,
        gpu: &GpuContext,
        cfg: &AppConfig,
        media: &MediaSnapshot,
        current_fps: f32,
    ) {
        self.refresh_text_formats(gpu);
        let lc = crate::i18n::lang_code();
        if self.last_lang_code != lc {
            self.last_lang_code = lc;
            unsafe { let _ = SetWindowTextW(self.hwnd, &HSTRING::from(crate::i18n::tr("Wacisland 设置").as_ref())); }
        }
        if unsafe { IsIconic(self.hwnd).as_bool() } {
            unsafe { let _ = KillTimer(self.hwnd, SETTINGS_SIDEBAR_TIMER_ID); }
            return;
        }
        if self.sidebar.floating.is_none() && self.sidebar.order != cfg.sidebar_order {
            self.sidebar = sidebar::Sidebar::new(&cfg.sidebar_order);
        }
        let now = Instant::now();
        let hovered_widget = self.sidebar_hovered_widget();
        let dt = if self.sidebar_animating {
            now.duration_since(self.sidebar_tick).as_secs_f32()
        } else {
            0.0
        };
        let moving = self.sidebar.advance(dt, hovered_widget);
        self.sidebar_animating = moving;
        self.sidebar_tick = now;
        let content_alpha = if let Some(ref mut sp) = self.splash {
            sp.advance(now);
            sp.content_alpha()
        } else {
            1.0
        };
        unsafe {
            if moving || self.search_highlight.is_some() || (cfg.performance_mode && self.splash.is_some()) {
                SetTimer(self.hwnd, SETTINGS_SIDEBAR_TIMER_ID, 16, None);
            } else {
                let _ = KillTimer(self.hwnd, SETTINGS_SIDEBAR_TIMER_ID);
            }
        }
        self.resize_for_dpi(gpu, unsafe { GetDpiForWindow(self.hwnd) }, None);
        let Some(target_bitmap) = &self.target_bitmap else { return };
        let is_dark = cfg.is_dark_effective();
        if is_dark != self.last_dark_applied {
            self.acrylic_active = apply_window_glass_frame(self.hwnd, is_dark, self._comp.has_host_backdrop);
            self.last_dark_applied = is_dark;
        }

        let _paint = components::PaintScope::begin(&self.dc);
        let theme = Theme::for_settings(is_dark, self.acrylic_active);
        self.zones.clear();
        self.ime_anchor_dip = None;

        let (ws_mb, priv_mb) = get_process_memory_mb();
        self.last_tele_ws_tenth = (ws_mb * 10.0).round().max(0.0) as u32;
        self.last_tele_priv_tenth = (priv_mb * 10.0).round().max(0.0) as u32;
        self.last_tele_fps = current_fps.round().max(0.0) as u32;

        unsafe {
            self.dc.SetTarget(target_bitmap);
            self.dc.BeginDraw();
            self.dc.SetAntialiasMode(D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
            self.dc.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);
            self.dc.Clear(Some(&rgba(0.0, 0.0, 0.0, 0.0)));

            let win_r = if windows_version().is_win11() { 0.0 } else { 8.0 };
            fill_rr(
                &self.dc,
                Rect {
                    x: 0.0,
                    y: 0.0,
                    w: SETTINGS_W_DIP,
                    h: SETTINGS_H_DIP,
                },
                win_r,
                theme.window_tint,
            );

            let draw_content = content_alpha > 0.005;
            let pushed_content_layer = draw_content && content_alpha < 0.999;
            if pushed_content_layer {
                let params = D2D1_LAYER_PARAMETERS1 {
                    contentBounds: D2D_RECT_F {
                        left: 0.0,
                        top: 0.0,
                        right: SETTINGS_W_DIP,
                        bottom: SETTINGS_H_DIP,
                    },
                    geometricMask: std::mem::ManuallyDrop::new(None),
                    maskAntialiasMode: D2D1_ANTIALIAS_MODE_PER_PRIMITIVE,
                    maskTransform: windows::Foundation::Numerics::Matrix3x2::identity(),
                    opacity: content_alpha,
                    opacityBrush: std::mem::ManuallyDrop::new(None),
                    layerOptions: D2D1_LAYER_OPTIONS1_NONE,
                };
                self.dc.PushLayer(&params, None);
            }
            if draw_content {
            let rail = Rect { x: RAIL_INSET, y: RAIL_INSET, w: RAIL_W, h: SETTINGS_H_DIP - RAIL_INSET * 2.0 };
            let (sh1, sh2, rim) = if theme.dark {
                (rgba(0.0, 0.0, 0.0, 0.16), rgba(0.0, 0.0, 0.0, 0.22), rgba(1.0, 1.0, 1.0, 0.055))
            } else {
                (rgba(0.0, 0.0, 0.0, 0.035), rgba(0.0, 0.0, 0.0, 0.055), rgba(0.0, 0.0, 0.0, 0.055))
            };
            fill_rr(&self.dc, Rect { x: rail.x - 2.0, y: rail.y + 3.0, w: rail.w + 4.0, h: rail.h + 3.0 }, 14.0, sh1);
            fill_rr(&self.dc, Rect { x: rail.x - 0.5, y: rail.y + 1.5, w: rail.w + 1.0, h: rail.h + 1.0 }, 12.5, sh2);
            fill_rr(&self.dc, rail, 12.0, theme.rail_bg);
            stroke_rr(&self.dc, rail, 12.0, 1.0, rim);

            self.zones.push(HitZone {
                id: ControlId::TitleBar,
                rect: Rect { x: 0.0, y: 0.0, w: SETTINGS_W_DIP - 80.0, h: 44.0 },
            });

            let brand_cy = rail.y + BRAND_ICON_CY_OFF;
            self.svg.draw(
                &self.dc,
                IconKind::Brand,
                rail.x + BRAND_ICON_CX_OFF,
                brand_cy,
                BRAND_ICON_SIZE,
                theme.accent_hex,
                1.0,
            );
            draw_text_s(
                &self.dc,
                "Wacisland",
                &self.fmt_brand,
                Rect {
                    x: rail.x + BRAND_TEXT_X_OFF,
                    y: brand_cy - 11.0,
                    w: self.brand_metrics.text_w,
                    h: 22.0,
                },
                theme.text_primary,
            );
            let ver_r = Rect {
                x: rail.x + self.brand_metrics.ver_x_off,
                y: brand_cy - BRAND_VER_PILL_H * 0.5,
                w: self.brand_metrics.ver_pill_w,
                h: BRAND_VER_PILL_H,
            };
            fill_rr(&self.dc, ver_r, ver_r.h * 0.5, theme.pill_bg);
            draw_text_s(
                &self.dc,
                brand_version_text(),
                &self.fmt_brand_ver,
                Rect { y: ver_r.y - 0.5, ..ver_r },
                theme.text_muted,
            );

            draw_text_s(&self.dc, "Wacisland", &self.fmt_row_sub, Rect { x: rail.x + 12.0, y: 120.0, w: RAIL_W - 24.0, h: 14.0 }, theme.text_muted);

            let nav_items = [
                (SettingsTab::General, IconKind::Settings, "通用设置"),
                (SettingsTab::Appearance, IconKind::Palette, "外观与材质"),
                (SettingsTab::Media, IconKind::Music, "媒体与待机"),
                (SettingsTab::Layout, IconKind::Layout, "布局与交互"),
                (SettingsTab::About, IconKind::Gauge, "性能与关于"),
            ];
            self.render_search_box(theme);
            let nav_top = 138.0;
            let nav_step = 32.0;
            for (i, (tab, icon, label)) in nav_items.iter().enumerate() {
                let nr = Rect { x: RAIL_ITEM_X, y: nav_top + (i as f32) * nav_step, w: RAIL_ITEM_W, h: sidebar::ROW_H };
                let active = self.active_tab == *tab;
                let hovered = self.hovered == Some(ControlId::Nav(*tab));
                self.draw_nav_row(nr, *tab, *icon, label, active, hovered, 40.0, theme);
            }

            draw_text_s(&self.dc, "中转站", &self.fmt_row_sub, Rect { x: rail.x + 12.0, y: sidebar::RELAY_HEADER_Y, w: RAIL_W - 24.0, h: 14.0 }, theme.text_muted);
            draw_text_s(&self.dc, "功能区", &self.fmt_row_sub, Rect { x: rail.x + 12.0, y: sidebar::FEATURE_HEADER_Y, w: RAIL_W - 24.0, h: 14.0 }, theme.text_muted);

            self.render_sidebar_features(theme);

            let min_r = Rect {
                x: SETTINGS_W_DIP - 74.0,
                y: 8.0,
                w: 32.0,
                h: 26.0,
            };
            let close_r = Rect {
                x: SETTINGS_W_DIP - 38.0,
                y: 8.0,
                w: 32.0,
                h: 26.0,
            };
            self.zones.push(HitZone {
                id: ControlId::BtnMinimize,
                rect: min_r,
            });
            self.zones.push(HitZone {
                id: ControlId::BtnClose,
                rect: close_r,
            });

            if self.hovered == Some(ControlId::BtnMinimize) {
                fill_rr(&self.dc, min_r, 5.0, theme.hover_bg);
            }
            self.svg.draw(
                &self.dc,
                IconKind::Minimize,
                min_r.x + 16.0,
                min_r.y + 13.0,
                13.0,
                theme.icon_primary,
                0.85,
            );

            let close_hov = self.hovered == Some(ControlId::BtnClose);
            if close_hov {
                fill_rr(&self.dc, close_r, 5.0, rgba(0.86, 0.22, 0.26, 0.92));
            }
            self.svg.draw(
                &self.dc,
                IconKind::Close,
                close_r.x + 16.0,
                close_r.y + 13.0,
                13.0,
                if close_hov { 0xFFFFFF } else { theme.icon_primary },
                0.92,
            );

            let content_x = RAIL_INSET + RAIL_W + 20.0;
            let content_w = SETTINGS_W_DIP - content_x - 20.0;

            let target_title = self.search_highlight.map(|(index, _, _)| match search::ITEMS[index].1 {
                "展开延迟" => "展开方式", "收缩延迟" => "收缩方式",
                "组件排序" => "灵动岛显示排序", title => title,
            });
            components::begin_search_trace(target_title);
            if !search::normalize(&self.search_text).is_empty() {
                self.render_search_results(content_x, content_w, theme, cfg);
            } else { match self.active_tab {
                SettingsTab::General => {
                    self.render_general_tab(content_x, content_w, cfg, &theme);
                }
                SettingsTab::Appearance => {
                    self.max_scroll_y = 0.0;
                    self.scroll_y = 0.0;
                    self.render_appearance_tab(content_x, content_w, cfg, &theme);
                }
                SettingsTab::Media => {
                    self.render_media_tab(content_x, content_w, cfg, media, &theme);
                }
                SettingsTab::Layout => {
                    self.render_layout_tab(content_x, content_w, cfg, &theme);
                }
                SettingsTab::About => {
                    self.max_scroll_y = 0.0;
                    self.scroll_y = 0.0;
                    self.render_about_tab(
                        content_x,
                        content_w,
                        gpu,
                        cfg,
                        ws_mb,
                        priv_mb,
                        current_fps,
                        &theme,
                    );
                }
                SettingsTab::WidgetResource => {
                    if self.gpu_choices.is_empty() {
                        self.refresh_gpus();
                    }
                    self.render_resource_widget_tab(content_x, content_w, cfg, &theme);
                }
                SettingsTab::WidgetNetwork => {
                    self.max_scroll_y = 0.0;
                    self.scroll_y = 0.0;
                    self.render_network_widget_tab(content_x, content_w, cfg, &theme);
                }
                SettingsTab::WidgetWeather => {
                    self.render_weather_widget_tab(content_x, content_w, cfg, &theme);
                }
                SettingsTab::WidgetClipboard => {
                    self.max_scroll_y = 0.0;
                    self.scroll_y = 0.0;
                    self.render_clipboard_widget_tab(content_x, content_w, cfg, &theme);
                }
                SettingsTab::WidgetBattery => {
                    self.max_scroll_y = 0.0;
                    self.scroll_y = 0.0;
                    self.render_battery_widget_tab(content_x, content_w, cfg, &theme);
                }
                SettingsTab::WidgetCalendar => {
                    self.render_calendar_widget_tab(content_x, content_w, cfg, &theme);
                }
                SettingsTab::WidgetClock => {
                    self.render_clock_widget_tab(content_x, content_w, cfg, &theme);
                }
                SettingsTab::WidgetAiQuota => {
                    self.render_ai_quota_widget_tab(content_x, content_w, cfg, &theme);
                }
                SettingsTab::WidgetFileRelay => {
                    self.render_file_relay_widget_tab(content_x, content_w, cfg, &theme);
                }
            }

            }

            let located = components::search_trace_rect();
            self.render_search_highlight(content_x, content_w, located, theme);

            if let Some((kind, anchor)) = self.open_dropdown {
                let display_order: Vec<usize> = if kind == DropdownKind::SmtcSession {
                    let mut order: Vec<usize> = cfg
                        .smtc_manual_source_ids
                        .iter()
                        .filter_map(|sel| {
                            self.smtc_session_choices
                                .iter()
                                .position(|(id, _)| id.eq_ignore_ascii_case(sel))
                        })
                        .collect();
                    for i in 0..self.smtc_session_choices.len() {
                        if !order.contains(&i) {
                            order.push(i);
                        }
                    }
                    order
                } else {
                    Vec::new()
                };
                let dynamic_refs: Vec<&str> = match kind {
                    DropdownKind::SmtcSession => {
                        if self.smtc_session_choices.is_empty() {
                            vec!["暂无活跃会话"]
                        } else {
                            display_order
                                .iter()
                                .map(|&i| self.smtc_session_choices[i].1.as_str())
                                .collect()
                        }
                    }
                    DropdownKind::TargetMonitor
                    | DropdownKind::ResourceGpu
                    | DropdownKind::GameProcessPicker => {
                        let (choices, fallback) = match kind {
                            DropdownKind::TargetMonitor => (&self.monitor_choices, "跟随主显示器"),
                            DropdownKind::ResourceGpu => (&self.gpu_choices, crate::widgets::GPU_AUTO_LABEL),
                            _ => (&self.running_window_choices, "暂无可用窗口"),
                        };
                        if choices.is_empty() {
                            vec![fallback]
                        } else {
                            choices.iter().map(|(_, label)| label.as_str()).collect()
                        }
                    }
                    _ => Vec::new(),
                };
                let font_scroll = self.dropdown_scroll.min(self.font_choices.len().saturating_sub(12));
                let mut font_refs = [""; 12];
                let font_count = self.font_choices.len().min(12);
                for (slot, name) in font_refs.iter_mut().zip(self.font_choices.iter().skip(font_scroll)) {
                    *slot = name;
                }
                let options: &[&str] = if kind == DropdownKind::UiFont {
                    &font_refs[..font_count]
                } else if matches!(
                    kind,
                    DropdownKind::SmtcSession
                        | DropdownKind::TargetMonitor
                        | DropdownKind::ResourceGpu
                        | DropdownKind::GameProcessPicker
                ) {
                    &dynamic_refs
                } else if kind == DropdownKind::LyricTransition {
                    if cfg.dual_line_lyrics {
                        &kind.options()[6..7]
                    } else {
                        &kind.options()[..6]
                    }
                } else {
                    kind.options()
                };
                let multi_selected: Vec<usize> = if kind == DropdownKind::SmtcSession {
                    display_order
                        .iter()
                        .enumerate()
                        .filter(|(_, &choice_idx)| {
                            let (id, _) = &self.smtc_session_choices[choice_idx];
                            cfg.smtc_manual_source_ids
                                .iter()
                                .any(|sel| sel.eq_ignore_ascii_case(id))
                        })
                        .map(|(row, _)| row)
                        .collect()
                } else if kind == DropdownKind::GameProcessPicker {
                    self.running_window_choices.iter().enumerate().filter(|(_, (exe, _))| crate::config::matches_game_process_list(&cfg.game_mode_processes, exe)).map(|(r, _)| r).collect()
                } else if kind == DropdownKind::MediaKeptWidgets {
                    crate::widgets::WidgetKind::ALL
                        .iter()
                        .enumerate()
                        .filter(|(_, wk)| cfg.media_kept_widgets.contains(wk))
                        .map(|(r, _)| r)
                        .collect()
                } else {
                    Vec::new()
                };
                let selected_idx = if matches!(
                    kind,
                    DropdownKind::SmtcSession
                        | DropdownKind::GameProcessPicker
                        | DropdownKind::MediaKeptWidgets
                ) {
                    multi_selected.first().copied().unwrap_or(usize::MAX)
                } else if kind == DropdownKind::CalendarRepeat {
                    ScheduleRepeat::ALL
                        .iter()
                        .position(|&r| r == self.cal_repeat_draft)
                        .unwrap_or(0)
                } else if kind == DropdownKind::CalendarDuration {
                    self.cal_duration_index()
                } else if matches!(kind, DropdownKind::TargetMonitor | DropdownKind::ResourceGpu) {
                    let (choices, selected_id) = if kind == DropdownKind::TargetMonitor {
                        (&self.monitor_choices, cfg.target_monitor_id.as_str())
                    } else {
                        (&self.gpu_choices, cfg.resource_gpu_id.as_str())
                    };
                    dynamic_choice_selected_index(choices, selected_id)
                } else if kind == DropdownKind::UiFont {
                    if cfg.ui_font_family.is_empty() {
                        0
                    } else {
                        self.font_choices
                            .iter()
                            .position(|name| name.eq_ignore_ascii_case(cfg.ui_font_family.trim()))
                            .unwrap_or(0)
                    }
                } else if kind == DropdownKind::LyricTransition && cfg.dual_line_lyrics {
                    0
                } else {
                    kind.selected_index(cfg)
                };
                let item_h = if kind == DropdownKind::AcrylicBorderOpacity {
                    23.0
                } else {
                    28.0
                };
                let visible_count = if kind == DropdownKind::UiFont || kind == DropdownKind::GameProcessPicker {
                    options.len().min(12)
                } else {
                    options.len()
                };
                let scroll = if kind == DropdownKind::UiFont {
                    font_scroll
                } else {
                    0
                };
                let visible_options = if kind == DropdownKind::UiFont { options } else { &options[scroll..scroll + visible_count] };
                let step = item_h + DROPDOWN_ITEM_GAP;
                let popup_h = if visible_count == 0 {
                    8.0
                } else {
                    visible_count as f32 * item_h + (visible_count - 1) as f32 * DROPDOWN_ITEM_GAP + 8.0
                };
                let py = if anchor.y + anchor.h + 4.0 + popup_h <= SETTINGS_H_DIP - 8.0 {
                    anchor.y + anchor.h + 4.0
                } else {
                    (anchor.y - popup_h - 4.0).max(8.0)
                };
                let popup_w = if kind == DropdownKind::SmtcSession {
                    anchor.w.max(216.0)
                } else if kind == DropdownKind::GameProcessPicker {
                    anchor.w.max(280.0)
                } else {
                    anchor.w
                };
                let popup_rect = Rect {
                    x: anchor.x + anchor.w - popup_w,
                    y: py,
                    w: popup_w,
                    h: popup_h,
                };
                let hov_idx = match self.hovered {
                    Some(ControlId::DropdownOption(k, idx)) if k == kind => {
                        if kind == DropdownKind::SmtcSession {
                            display_order.iter().position(|&c| c == idx)
                        } else {
                            Some(idx)
                        }
                    }
                    Some(ControlId::SmtcSessionMove(idx, _))
                        if kind == DropdownKind::SmtcSession =>
                    {
                        display_order.iter().position(|&c| c == idx)
                    }
                    _ => None,
                };
                let vis_selected = selected_idx
                    .checked_sub(scroll)
                    .filter(|i| *i < visible_count)
                    .unwrap_or(usize::MAX);
                let vis_hov = hov_idx
                    .and_then(|i| i.checked_sub(scroll))
                    .filter(|i| *i < visible_count);
                let vis_multi: Vec<usize> = multi_selected
                    .iter()
                    .filter_map(|i| i.checked_sub(scroll))
                    .filter(|i| *i < visible_count)
                    .collect();
                draw_dropdown_popup(
                    &self.dc,
                    &mut self.svg,
                    popup_rect,
                    visible_options,
                    item_h,
                    vis_selected,
                    vis_hov,
                    &theme,
                    &self.fmt_nav,
                    &vis_multi,
                );
                let show_reorder =
                    kind == DropdownKind::SmtcSession && multi_selected.len() > 1;
                let btn = 15.0;
                let gap = 2.0;
                let right = popup_rect.x + popup_rect.w - 7.0;
                if show_reorder {
                    let total = multi_selected.len();
                    for (row, &choice_idx) in display_order.iter().take(total).enumerate() {
                        let row_y = popup_rect.y + 4.0 + (row as f32) * step;
                        let up = Rect {
                            x: right - btn * 2.0 - gap,
                            y: row_y + 3.0,
                            w: btn,
                            h: item_h - 6.0,
                        };
                        let down = Rect {
                            x: right - btn,
                            y: row_y + 3.0,
                            w: btn,
                            h: item_h - 6.0,
                        };
                        let can_up = row > 0;
                        let can_down = row + 1 < total;
                        if can_up && self.hovered == Some(ControlId::SmtcSessionMove(choice_idx, -1))
                        {
                            fill_rr(&self.dc, up, 3.0, theme.hover_bg);
                        }
                        if can_down && self.hovered == Some(ControlId::SmtcSessionMove(choice_idx, 1))
                        {
                            fill_rr(&self.dc, down, 3.0, theme.hover_bg);
                        }
                        draw_text_s(
                            &self.dc, "↑", &self.fmt_badge, up,
                            if can_up { theme.text_primary } else { theme.text_muted },
                        );
                        draw_text_s(
                            &self.dc, "↓", &self.fmt_badge, down,
                            if can_down { theme.text_primary } else { theme.text_muted },
                        );
                    }
                }

                for row in 0..visible_count {
                    let choice_idx = if kind == DropdownKind::SmtcSession {
                        display_order.get(row).copied().unwrap_or(row)
                    } else if kind == DropdownKind::UiFont {
                        scroll + row
                    } else {
                        row
                    };
                    let row_y = popup_rect.y + 4.0 + (row as f32) * step;
                    self.zones.push(HitZone {
                        id: ControlId::DropdownOption(kind, choice_idx),
                        rect: Rect {
                            x: popup_rect.x + 4.0,
                            y: row_y,
                            w: popup_rect.w - 8.0,
                            h: item_h,
                        },
                    });
                    if show_reorder && row < multi_selected.len() {
                        self.zones.push(HitZone {
                            id: ControlId::SmtcSessionMove(choice_idx, -1),
                            rect: Rect {
                                x: right - btn * 2.0 - gap,
                                y: row_y + 3.0,
                                w: btn,
                                h: item_h - 6.0,
                            },
                        });
                        self.zones.push(HitZone {
                            id: ControlId::SmtcSessionMove(choice_idx, 1),
                            rect: Rect {
                                x: right - btn,
                                y: row_y + 3.0,
                                w: btn,
                                h: item_h - 6.0,
                            },
                        });
                    }
                }
            }
            }
            if pushed_content_layer {
                self.dc.PopLayer();
            }
            if let Some(ref mut sp) = self.splash {
                sp.draw(&self.dc, theme.dark);
            }

            let _ = self.dc.EndDraw(None, None);
            let _ = self.swap_chain.Present(0, DXGI_PRESENT(0));
            self.dc.SetTarget(None);
        }
        if self.splash.as_ref().is_some_and(|sp| sp.is_finished()) {
            self.splash = None;
            if cfg.performance_mode {
                unsafe { let _ = KillTimer(self.hwnd, SETTINGS_SIDEBAR_TIMER_ID); }
            }
        }
        if self.ime_anchor_dip.is_some() {
            self.update_ime_position();
        }
    }

    fn render_general_tab(&mut self, cx: f32, cw: f32, cfg: &AppConfig, theme: &Theme) {
        draw_text_s(
            &self.dc, "通用设置", &self.fmt_page_title,
            Rect { x: cx, y: 16.0, w: cw, h: 24.0 }, theme.text_primary,
        );
        let row_h = 46.0;
        let is_game_mode = cfg.fullscreen_behavior == FullscreenBehavior::GameMode;
        let main_rows = if is_game_mode { 7.0 } else { 6.0 };
        let toast_rows = if !cfg.toast_enabled {
            1.0
        } else if cfg.toast_sound == ToastSound::Mute {
            3.0
        } else {
            4.0
        };
        let view_top = 52.0;
        let view_bottom = SETTINGS_H_DIP - 8.0;
        let view_h = view_bottom - view_top;
        let content_total_h = row_h
            + 12.0
            + row_h * main_rows
            + 12.0
            + row_h * 2.0
            + 12.0
            + row_h * toast_rows
            + if self.general_error.is_some() { 34.0 } else { 12.0 };
        self.max_scroll_y = (content_total_h - view_h).max(0.0);
        self.scroll_y = self.scroll_y.clamp(0.0, self.max_scroll_y);

        let clip_rect = D2D_RECT_F {
            left: cx - 6.0,
            top: view_top,
            right: SETTINGS_W_DIP,
            bottom: SETTINGS_H_DIP,
        };
        unsafe {
            self.dc
                .PushAxisAlignedClip(&clip_rect, D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
        }

        let seasonal_card = Rect { x: cx, y: view_top - self.scroll_y, w: cw, h: row_h };
        draw_card(&self.dc, seasonal_card, theme);
        let seasonal_sub = if cfg.performance_mode {
            "性能模式下已自动关闭，关闭性能模式后可用"
        } else {
            "为灵动岛换上冬日限定装扮，积雪与飘雪随形态自适应"
        };
        draw_setting_row_header(
            &self.dc, &mut self.svg, seasonal_card, IconKind::Sparkles,
            "季节性点缀", seasonal_sub,
            theme, &self.fmt_row_title, &self.fmt_row_sub, 88.0,
        );
        let seasonal_toggle = Rect {
            x: seasonal_card.x + seasonal_card.w - 78.0,
            y: seasonal_card.y + (row_h - 20.0) * 0.5,
            w: 38.0,
            h: 20.0,
        };
        if cfg.performance_mode {
            draw_toggle_disabled(&self.dc, seasonal_toggle, theme);
            let rb = Rect {
                x: seasonal_card.x + seasonal_card.w - 30.0,
                y: seasonal_card.y + (seasonal_card.h - 22.0) * 0.5,
                w: 22.0,
                h: 22.0,
            };
            draw_reset_icon_btn(&self.dc, &mut self.svg, rb, false, false, theme);
        } else {
            self.zones.push(HitZone { id: ControlId::ToggleSeasonalDecor, rect: seasonal_toggle });
            draw_toggle(
                &self.dc,
                seasonal_toggle,
                cfg.seasonal_decor,
                self.hovered == Some(ControlId::ToggleSeasonalDecor),
                theme,
            );
            self.push_reset_btn(seasonal_card, ResetField::SeasonalDecor, cfg, theme);
        }

        let card = Rect { x: cx, y: seasonal_card.y + seasonal_card.h + 12.0, w: cw, h: row_h * main_rows };
        draw_card(&self.dc, card, theme);
        let rows = [
            (
                IconKind::Power, "开机自启", "开机登录系统后自动运行",
                ControlId::ToggleStartAtSignIn, ResetField::StartAtSignIn,
                crate::desktop::starts_at_sign_in(),
            ),
            (
                IconKind::Gauge, "性能模式",
                "降低刷新率并关闭复杂特效，更省电省资源",
                ControlId::TogglePerformanceMode, ResetField::PerformanceMode, cfg.performance_mode,
            ),
            (
                IconKind::CaptureOff, "截图时隐藏",
                if crate::desktop::supports_capture_exclusion() {
                    "截图或录屏时自动隐藏，不影响桌面上正常点击"
                } else {
                    "需要 Windows 10 2004 或更高版本"
                },
                ControlId::ToggleHideFromCapture, ResetField::HideFromCapture, cfg.hide_from_capture,
            ),
        ];
        let mut cur_row = 0.0f32;
        for (i, (icon, title, description, control, reset, enabled)) in rows.into_iter().enumerate() {
            if i == 2 {
                let fs_row = Rect { y: card.y + row_h * cur_row, h: row_h, ..card };
                self.draw_dropdown_row(fs_row, IconKind::Fullscreen, "全屏时隐藏", "不隐藏、游戏模式自动忽略鼠标或全屏全部隐藏", DropdownKind::FullscreenBehavior, DropdownKind::FullscreenBehavior.options()[DropdownKind::FullscreenBehavior.selected_index(cfg)], Some(ResetField::HideInFullscreen), None, cfg, theme);
                cur_row += 1.0;
                if is_game_mode {
                    let proc_row = Rect { y: card.y + row_h * cur_row, h: row_h, ..card };
                    let (pick_w, input_w) = (self.dropdown_width(DropdownKind::GameProcessPicker, 110.0), 186.0f32);
                    draw_setting_row_header(&self.dc, &mut self.svg, proc_row, IconKind::Session, "游戏进程名单", "全屏游戏默认自动生效；仅在窗口化或识别失效时再勾选添加", theme, &self.fmt_row_title, &self.fmt_row_sub, pick_w + input_w + 56.0);
                    let dd_pick = Rect { x: proc_row.x + proc_row.w - 38.0 - pick_w, y: proc_row.y + (row_h - 26.0) * 0.5, w: pick_w, h: 26.0 };
                    self.draw_editable_input_box(Rect { x: dd_pick.x - 8.0 - input_w, w: input_w, ..dd_pick }, WeatherInputField::GameModeProcesses, &cfg.game_mode_processes, "如 GenshinImpact.exe, hd-player.exe", false, 0.0, theme, theme.pill_bg);
                    self.draw_inline_dropdown(dd_pick, DropdownKind::GameProcessPicker, "选择窗口", None, theme);
                    self.push_reset_btn(proc_row, ResetField::GameModeProcesses, cfg, theme);
                    cur_row += 1.0;
                }
            }
            let row = Rect { y: card.y + row_h * cur_row, h: row_h, ..card };
            draw_setting_row_header(
                &self.dc, &mut self.svg, row, icon, title, description,
                theme, &self.fmt_row_title, &self.fmt_row_sub, 88.0,
            );
            let toggle = Rect { x: row.x + row.w - 78.0, y: row.y + (row_h - 20.0) * 0.5, w: 38.0, h: 20.0 };
            self.zones.push(HitZone { id: control, rect: toggle });
            draw_toggle(&self.dc, toggle, enabled, self.hovered == Some(control), theme);
            self.push_reset_btn(row, reset, cfg, theme);
            cur_row += 1.0;
        }

        let lang_row = Rect { x: card.x, y: card.y + row_h * cur_row, w: card.w, h: row_h };
        self.draw_dropdown_row(
            lang_row,
            IconKind::Globe,
            "界面语言",
            "自定义灵动岛与设置窗口的显示语言",
            DropdownKind::Language,
            DropdownKind::Language.options()[DropdownKind::Language.selected_index(cfg)],
            Some(ResetField::Language),
            None,
            cfg,
            theme,
        );
        cur_row += 1.0;

        let font_row = Rect { x: card.x, y: card.y + row_h * cur_row, w: card.w, h: row_h };
        draw_setting_row_header(
            &self.dc, &mut self.svg, font_row, IconKind::Lyrics,
            "界面字体", "自定义灵动岛与设置窗口的显示字体",
            theme, &self.fmt_row_title, &self.fmt_row_sub, 296.0,
        );
        let btn_plus = Rect {
            x: font_row.x + font_row.w - 60.0,
            y: font_row.y + (row_h - 24.0) * 0.5,
            w: 24.0,
            h: 24.0,
        };
        let val_rect = Rect {
            x: btn_plus.x - 52.0,
            y: btn_plus.y,
            w: 50.0,
            h: 24.0,
        };
        let btn_minus = Rect { x: val_rect.x - 26.0, y: btn_plus.y, w: 24.0, h: 24.0 };
        let dd_w = self.dropdown_width(DropdownKind::UiFont, (btn_minus.x - font_row.x - 210.0).clamp(110.0, 260.0));
        let dd_font = Rect {
            x: btn_minus.x - 8.0 - dd_w,
            y: font_row.y + (row_h - 26.0) * 0.5,
            w: dd_w,
            h: 26.0,
        };
        self.zones.push(HitZone { id: ControlId::BtnUiFontSizeMinus, rect: btn_minus });
        self.zones.push(HitZone { id: ControlId::BtnUiFontSizePlus, rect: btn_plus });
        let font_label = if cfg.ui_font_family.is_empty() {
            "系统默认"
        } else {
            cfg.ui_font_family.as_str()
        };
        self.draw_inline_dropdown(dd_font, DropdownKind::UiFont, font_label, None, theme);
        draw_stepper_button(
            &self.dc, btn_minus, "-",
            self.hovered == Some(ControlId::BtnUiFontSizeMinus), theme, &self.fmt_btn,
        );
        draw_text_s(
            &self.dc, &format!("{} px", cfg.ui_font_size_px), &self.fmt_badge,
            val_rect, theme.text_primary,
        );
        draw_stepper_button(
            &self.dc, btn_plus, "+",
            self.hovered == Some(ControlId::BtnUiFontSizePlus), theme, &self.fmt_btn,
        );
        self.push_reset_btn(font_row, ResetField::UiFont, cfg, theme);

        let update_card = Rect { x: cx, y: card.y + card.h + 12.0, w: cw, h: row_h * 2.0 };
        draw_card(&self.dc, update_card, theme);
        let ur0 = Rect { x: update_card.x, y: update_card.y, w: update_card.w, h: row_h };
        let toggle = Rect {
            x: ur0.x + ur0.w - 78.0,
            y: ur0.y + (row_h - 20.0) * 0.5,
            w: 38.0,
            h: 20.0,
        };
        let button = Rect {
            x: toggle.x - 112.0,
            y: ur0.y + (row_h - 28.0) * 0.5,
            w: 100.0,
            h: 28.0,
        };
        draw_setting_row_header(
            &self.dc, &mut self.svg, ur0, IconKind::Update, "启动时自动检查更新",
            "打开软件时自动检查新版本并提醒", theme, &self.fmt_row_title, &self.fmt_row_sub,
            ur0.x + ur0.w - button.x + 10.0,
        );
        self.zones.push(HitZone { id: ControlId::BtnCheckUpdates, rect: button });
        draw_action_button(
            &self.dc, &mut self.svg, button, IconKind::Update, "检查更新", false,
            self.hovered == Some(ControlId::BtnCheckUpdates), theme, &self.fmt_btn,
        );
        self.zones.push(HitZone { id: ControlId::ToggleAutoCheckUpdates, rect: toggle });
        draw_toggle(&self.dc, toggle, cfg.auto_check_updates, self.hovered == Some(ControlId::ToggleAutoCheckUpdates), theme);
        self.push_reset_btn(ur0, ResetField::AutoCheckUpdates, cfg, theme);

        let ur1 = Rect { x: update_card.x, y: update_card.y + row_h, w: update_card.w, h: row_h };
        self.draw_dropdown_row(
            ur1, IconKind::Update, "更新通道", "选择仅接收正式版，或同时接收 Beta 测试版",
            DropdownKind::UpdateChannel,
            DropdownKind::UpdateChannel.options()[DropdownKind::UpdateChannel.selected_index(cfg)],
            Some(ResetField::UpdateChannel), Some((view_top, view_bottom)), cfg, theme,
        );

        let card2 = Rect { x: cx, y: update_card.y + update_card.h + 12.0, w: cw, h: row_h * toast_rows };
        draw_card(&self.dc, card2, theme);

        let tr0 = Rect { x: card2.x, y: card2.y, w: card2.w, h: row_h };
        draw_setting_row_header(
            &self.dc, &mut self.svg, tr0, IconKind::Bell,
            "系统通知",
            "在灵动岛上以卡片形式弹出系统通知",
            theme, &self.fmt_row_title, &self.fmt_row_sub, 88.0,
        );
        let tt0 = Rect { x: tr0.x + tr0.w - 78.0, y: tr0.y + (row_h - 20.0) * 0.5, w: 38.0, h: 20.0 };
        self.zones.push(HitZone { id: ControlId::ToggleToastEnabled, rect: tt0 });
        draw_toggle(&self.dc, tt0, cfg.toast_enabled, self.hovered == Some(ControlId::ToggleToastEnabled), theme);
        self.push_reset_btn(tr0, ResetField::ToastEnabled, cfg, theme);

        if cfg.toast_enabled {
            let mut next_row = 1.0f32;

            let tr1 = Rect { x: card2.x, y: card2.y + row_h * next_row, w: card2.w, h: row_h };
            self.draw_dropdown_row(
                tr1, IconKind::BellRing, "通知提示音", "收到新通知时播放的声音样式",
                DropdownKind::ToastSound,
                DropdownKind::ToastSound.options()[DropdownKind::ToastSound.selected_index(cfg)],
                Some(ResetField::ToastSound), None, cfg, theme,
            );
            next_row += 1.0;

            if cfg.toast_sound != ToastSound::Mute {
                let tr2 = Rect { x: card2.x, y: card2.y + row_h * next_row, w: card2.w, h: row_h };
                self.draw_dropdown_row(
                    tr2, IconKind::Volume, "提示音音量", "调整新通知提示音的音量大小",
                    DropdownKind::ToastVolume,
                    DropdownKind::ToastVolume.options()[DropdownKind::ToastVolume.selected_index(cfg)],
                    Some(ResetField::ToastVolume), None, cfg, theme,
                );
                next_row += 1.0;
            }

            let tr_comet = Rect { x: card2.x, y: card2.y + row_h * next_row, w: card2.w, h: row_h };
            let comet_sub = if cfg.performance_mode {
                "性能模式下已自动关闭，关闭性能模式后可用"
            } else {
                "收到通知时在灵动岛边缘亮起一圈流光"
            };
            draw_setting_row_header(
                &self.dc, &mut self.svg, tr_comet, IconKind::Sparkles,
                "流光边框特效",
                comet_sub,
                theme, &self.fmt_row_title, &self.fmt_row_sub, 88.0,
            );
            let tt_comet = Rect {
                x: tr_comet.x + tr_comet.w - 78.0,
                y: tr_comet.y + (row_h - 20.0) * 0.5,
                w: 38.0,
                h: 20.0,
            };
            if cfg.performance_mode {
                draw_toggle_disabled(&self.dc, tt_comet, theme);
                let rb = Rect {
                    x: tr_comet.x + tr_comet.w - 30.0,
                    y: tr_comet.y + (tr_comet.h - 22.0) * 0.5,
                    w: 22.0,
                    h: 22.0,
                };
                draw_reset_icon_btn(&self.dc, &mut self.svg, rb, false, false, theme);
            } else {
                self.zones.push(HitZone { id: ControlId::ToggleToastCometBorder, rect: tt_comet });
                draw_toggle(
                    &self.dc,
                    tt_comet,
                    cfg.toast_comet_border,
                    self.hovered == Some(ControlId::ToggleToastCometBorder),
                    theme,
                );
                self.push_reset_btn(tr_comet, ResetField::ToastCometBorder, cfg, theme);
            }
        }

        if let Some(error) = self.general_error {
            draw_text_s(
                &self.dc, error, &self.fmt_row_title,
                Rect { x: cx, y: card2.y + card2.h + 10.0, w: cw, h: 22.0 }, theme.text_primary,
            );
        }
        unsafe {
            self.dc.PopAxisAlignedClip();
        }
    }

    fn render_appearance_tab(&mut self, cx: f32, cw: f32, cfg: &AppConfig, theme: &Theme) {
        draw_text_s(
            &self.dc, "外观与材质", &self.fmt_page_title,
            Rect { x: cx, y: 16.0, w: cw, h: 24.0 }, theme.text_primary,
        );

        let gap = 10.0;
        let card_w = (cw - gap * 2.0) / 3.0;
        let mats = [
            GlassMaterial::Solid,
            GlassMaterial::Acrylic,
            GlassMaterial::LiquidGlass,
        ];
        for (i, mat) in mats.iter().enumerate() {
            let r = Rect {
                x: cx + (i as f32) * (card_w + gap),
                y: 52.0,
                w: card_w,
                h: 102.0,
            };
            self.zones.push(HitZone {
                id: ControlId::MaterialCard(*mat),
                rect: r,
            });
            draw_material_card(
                &self.dc,
                &mut self.svg,
                r,
                *mat,
                cfg.material == *mat,
                self.hovered == Some(ControlId::MaterialCard(*mat)),
                theme,
                &self.fmt_row_title,
                &self.fmt_row_sub,
            );
        }

        let is_acrylic = cfg.material == GlassMaterial::Acrylic;
        let is_liquid_glass = cfg.material == GlassMaterial::LiquidGlass;
        let is_solid = cfg.material == GlassMaterial::Solid;
        let border_opacity_kind = DropdownKind::AcrylicBorderOpacity;
        if !(is_acrylic || is_solid) && matches!(self.open_dropdown, Some((kind, _)) if kind == border_opacity_kind) {
            self.close_dropdown();
        }
        let material_rows = match cfg.material {
            GlassMaterial::Acrylic => 3.0,
            GlassMaterial::LiquidGlass => 4.0,
            GlassMaterial::Solid => 2.0,
        };
        let scale_rows = if cfg.auto_scale { 0.0 } else { 1.0 };
        let row_count = material_rows + 4.0 + scale_rows;
        let row_h = if row_count >= 9.0 { 41.0 } else { 44.0 };
        let card = Rect {
            x: cx,
            y: 164.0,
            w: cw,
            h: row_h * row_count,
        };
        draw_card(&self.dc, card, theme);
        let mut idx = 0.0;

        if is_acrylic {
            let r1 = Rect { x: card.x, y: card.y + row_h * idx, w: card.w, h: row_h };
            draw_setting_row_header(
                &self.dc, &mut self.svg, r1, IconKind::Blur,
                "亚克力模糊强度",
                "调整磨砂背景的模糊程度",
                theme, &self.fmt_row_title, &self.fmt_row_sub, 232.0,
            );
            let s1 = Rect { x: r1.x + r1.w - 226.0, y: r1.y + (row_h - 24.0) * 0.5, w: 128.0, h: 24.0 };
            self.zones.push(HitZone { id: ControlId::SliderBlur, rect: s1 });
            draw_slider(
                &self.dc, s1,
                (cfg.blur_strength - ACRYLIC_BLUR_MIN) / (ACRYLIC_BLUR_MAX - ACRYLIC_BLUR_MIN),
                &format!("{:.0} px", cfg.blur_strength),
                self.hovered == Some(ControlId::SliderBlur),
                self.dragging_slider == Some(ControlId::SliderBlur),
                theme, &self.fmt_badge,
            );
            self.push_reset_btn(r1, ResetField::BlurStrength, cfg, theme);
            idx += 1.0;

            let r2 = Rect { x: card.x, y: card.y + row_h * idx, w: card.w, h: row_h };
            draw_setting_row_header(
                &self.dc, &mut self.svg, r2, IconKind::Droplet,
                "亚克力着墨浓度",
                "调整背景遮罩深浅，让文字更清晰",
                theme, &self.fmt_row_title, &self.fmt_row_sub, 232.0,
            );
            let s2 = Rect { x: r2.x + r2.w - 226.0, y: r2.y + (row_h - 24.0) * 0.5, w: 128.0, h: 24.0 };
            self.zones.push(HitZone { id: ControlId::SliderOpacity, rect: s2 });
            draw_slider(
                &self.dc, s2,
                (cfg.glass_opacity - ACRYLIC_TINT_OPACITY_MIN)
                    / (ACRYLIC_TINT_OPACITY_MAX - ACRYLIC_TINT_OPACITY_MIN),
                &format!("{:.0}%", cfg.glass_opacity * 100.0),
                self.hovered == Some(ControlId::SliderOpacity),
                self.dragging_slider == Some(ControlId::SliderOpacity),
                theme, &self.fmt_badge,
            );
            self.push_reset_btn(r2, ResetField::GlassOpacity, cfg, theme);
            idx += 1.0;
        } else if is_liquid_glass {
            let lg_rows = [
                (
                    IconKind::Droplet,
                    "背景叠层",
                    "调整玻璃底色的深浅透明度",
                    cfg.liquid_glass_bg_enabled,
                    (cfg.liquid_glass_bg_opacity - LIQUID_GLASS_BG_OPACITY_MIN)
                        / (LIQUID_GLASS_BG_OPACITY_MAX - LIQUID_GLASS_BG_OPACITY_MIN),
                    format!("{:.0}%", cfg.liquid_glass_bg_opacity * 100.0),
                    ControlId::SliderLiquidGlassBgOpacity,
                    ControlId::ToggleLiquidGlassBg,
                    ResetField::LiquidGlassBg,
                ),
                (
                    IconKind::Sun,
                    "上下高光",
                    "调整玻璃顶部与底部的反光亮度",
                    cfg.liquid_glass_specular_enabled,
                    (cfg.liquid_glass_specular_strength - LIQUID_GLASS_SPECULAR_MIN)
                        / (LIQUID_GLASS_SPECULAR_MAX - LIQUID_GLASS_SPECULAR_MIN),
                    format!("{:.0}%", cfg.liquid_glass_specular_strength * 100.0),
                    ControlId::SliderLiquidGlassSpecular,
                    ControlId::ToggleLiquidGlassSpecular,
                    ResetField::LiquidGlassSpecular,
                ),
                (
                    IconKind::Refraction,
                    "内边缘折射",
                    "调整玻璃边缘折射背景画面的强度",
                    cfg.liquid_glass_refraction_enabled,
                    (cfg.liquid_glass_refraction_strength - LIQUID_GLASS_REFRACTION_MIN)
                        / (LIQUID_GLASS_REFRACTION_MAX - LIQUID_GLASS_REFRACTION_MIN),
                    format!("{:.0}%", cfg.liquid_glass_refraction_strength * 100.0),
                    ControlId::SliderLiquidGlassRefraction,
                    ControlId::ToggleLiquidGlassRefraction,
                    ResetField::LiquidGlassRefraction,
                ),
                (
                    IconKind::Magnify,
                    "放大镜效果",
                    "调整玻璃边缘放大背景画面的程度",
                    cfg.liquid_glass_magnify_enabled,
                    (cfg.liquid_glass_magnify_scale - LIQUID_GLASS_MAGNIFY_MIN)
                        / (LIQUID_GLASS_MAGNIFY_MAX - LIQUID_GLASS_MAGNIFY_MIN),
                    format!("{:.2}x", cfg.liquid_glass_magnify_scale),
                    ControlId::SliderLiquidGlassMagnify,
                    ControlId::ToggleLiquidGlassMagnify,
                    ResetField::LiquidGlassMagnify,
                ),
            ];
            for (icon, title, sub, enabled, ratio, badge, slider_id, toggle_id, reset_field) in
                lg_rows
            {
                let row = Rect {
                    x: card.x,
                    y: card.y + row_h * idx,
                    w: card.w,
                    h: row_h,
                };
                let right_reserve = if enabled { 258.0 } else { 88.0 };
                draw_setting_row_header(
                    &self.dc,
                    &mut self.svg,
                    row,
                    icon,
                    title,
                    sub,
                    theme,
                    &self.fmt_row_title,
                    &self.fmt_row_sub,
                    right_reserve,
                );
                if enabled {
                    let sr = Rect {
                        x: row.x + row.w - 250.0,
                        y: row.y + (row_h - 24.0) * 0.5,
                        w: 104.0,
                        h: 24.0,
                    };
                    self.zones.push(HitZone {
                        id: slider_id,
                        rect: sr,
                    });
                    draw_slider(
                        &self.dc,
                        sr,
                        ratio,
                        &badge,
                        self.hovered == Some(slider_id),
                        self.dragging_slider == Some(slider_id),
                        theme,
                        &self.fmt_badge,
                    );
                }
                let tr = Rect {
                    x: row.x + row.w - 78.0,
                    y: row.y + (row_h - 20.0) * 0.5,
                    w: 38.0,
                    h: 20.0,
                };
                self.zones.push(HitZone {
                    id: toggle_id,
                    rect: tr,
                });
                draw_toggle(
                    &self.dc,
                    tr,
                    enabled,
                    self.hovered == Some(toggle_id),
                    theme,
                );
                self.push_reset_btn(row, reset_field, cfg, theme);
                idx += 1.0;
            }
        } else if is_solid {
            let rs = Rect { x: card.x, y: card.y + row_h * idx, w: card.w, h: row_h };
            draw_setting_row_header(
                &self.dc, &mut self.svg, rs, IconKind::BorderOpacity,
                "背景透明度",
                "调整纯色背景的透明程度",
                theme, &self.fmt_row_title, &self.fmt_row_sub, 232.0,
            );
            let ss = Rect { x: rs.x + rs.w - 226.0, y: rs.y + (row_h - 24.0) * 0.5, w: 128.0, h: 24.0 };
            self.zones.push(HitZone { id: ControlId::SliderSolidOpacity, rect: ss });
            draw_slider(
                &self.dc, ss, (cfg.solid_opacity - 0.05) / 0.95,
                &format!("{:.0}%", cfg.solid_opacity * 100.0),
                self.hovered == Some(ControlId::SliderSolidOpacity),
                self.dragging_slider == Some(ControlId::SliderSolidOpacity),
                theme, &self.fmt_badge,
            );
            self.push_reset_btn(rs, ResetField::SolidOpacity, cfg, theme);
            idx += 1.0;
        }

        if is_acrylic || is_solid {
            let border_row = Rect { x: card.x, y: card.y + row_h * idx, w: card.w, h: row_h };
            let border_toggle = Rect { x: border_row.x + border_row.w - 78.0, y: border_row.y + (row_h - 20.0) * 0.5, w: 38.0, h: 20.0 };
            let dd_w = self.dropdown_width(border_opacity_kind, 120.0);
            draw_setting_row_header(
                &self.dc, &mut self.svg, border_row, IconKind::Border,
                if is_acrylic { "亚克力边框" } else { "外边框" },
                "控制灵动岛外边缘细线的显示与明暗",
                theme, &self.fmt_row_title, &self.fmt_row_sub, dd_w + 94.0,
            );
            let opacity_dropdown = Rect { x: border_toggle.x - 8.0 - dd_w, y: border_row.y + (row_h - 26.0) * 0.5, w: dd_w, h: 26.0 };
            self.draw_inline_dropdown(opacity_dropdown, border_opacity_kind, border_opacity_kind.options()[border_opacity_kind.selected_index(cfg)], None, theme);
            let border_enabled = if is_solid { cfg.solid_border } else { cfg.acrylic_border };
            self.zones.push(HitZone { id: ControlId::ToggleAcrylicBorder, rect: border_toggle });
            draw_toggle(&self.dc, border_toggle, border_enabled, self.hovered == Some(ControlId::ToggleAcrylicBorder), theme);
            self.push_reset_btn(border_row, ResetField::AcrylicBorder, cfg, theme);
            idx += 1.0;
        }

        let r3 = Rect { x: card.x, y: card.y + row_h * idx, w: card.w, h: row_h };
        draw_setting_row_header(
            &self.dc, &mut self.svg, r3, IconKind::Blur,
            "展开与切歌模糊过渡",
            "展开收起或切歌时加入柔和的模糊过渡动画",
            theme, &self.fmt_row_title, &self.fmt_row_sub, 88.0,
        );
        let t3 = Rect { x: r3.x + r3.w - 78.0, y: r3.y + (row_h - 20.0) * 0.5, w: 38.0, h: 20.0 };
        self.zones.push(HitZone { id: ControlId::ToggleTransitionBlur, rect: t3 });
        draw_toggle(&self.dc, t3, cfg.transition_blur, self.hovered == Some(ControlId::ToggleTransitionBlur), theme);
        self.push_reset_btn(r3, ResetField::TransitionBlur, cfg, theme);
        idx += 1.0;

        let r4 = Rect { x: card.x, y: card.y + row_h * idx, w: card.w, h: row_h };
        draw_setting_row_header(
            &self.dc, &mut self.svg, r4, IconKind::Palette,
            "封面流光取色",
            "自动提取专辑封面主色作为灵动岛背景光晕",
            theme, &self.fmt_row_title, &self.fmt_row_sub, 88.0,
        );
        let t4 = Rect { x: r4.x + r4.w - 78.0, y: r4.y + (row_h - 20.0) * 0.5, w: 38.0, h: 20.0 };
        self.zones.push(HitZone { id: ControlId::ToggleCoverAccent, rect: t4 });
        draw_toggle(&self.dc, t4, cfg.accent_from_cover, self.hovered == Some(ControlId::ToggleCoverAccent), theme);
        self.push_reset_btn(r4, ResetField::CoverAccent, cfg, theme);
        idx += 1.0;

        let r5 = Rect { x: card.x, y: card.y + row_h * idx, w: card.w, h: row_h };
        self.draw_dropdown_row(
            r5, IconKind::Theme, "主题外观", "切换浅色、深色或跟随系统主题",
            DropdownKind::ThemeMode,
            DropdownKind::ThemeMode.options()[DropdownKind::ThemeMode.selected_index(cfg)],
            Some(ResetField::ThemeMode), None, cfg, theme,
        );
        idx += 1.0;

        let r6 = Rect { x: card.x, y: card.y + row_h * idx, w: card.w, h: row_h };
        draw_setting_row_header(
            &self.dc, &mut self.svg, r6, IconKind::AutoScale,
            "灵动岛自动缩放",
            "自动适配屏幕缩放比例，关闭后可手动调整大小",
            theme, &self.fmt_row_title, &self.fmt_row_sub, 88.0,
        );
        let t6 = Rect { x: r6.x + r6.w - 78.0, y: r6.y + (row_h - 20.0) * 0.5, w: 38.0, h: 20.0 };
        self.zones.push(HitZone { id: ControlId::ToggleAutoScale, rect: t6 });
        draw_toggle(&self.dc, t6, cfg.auto_scale, self.hovered == Some(ControlId::ToggleAutoScale), theme);
        self.push_reset_btn(r6, ResetField::AutoScale, cfg, theme);
        idx += 1.0;

        if !cfg.auto_scale {
            let r7 = Rect { x: card.x, y: card.y + row_h * idx, w: card.w, h: row_h };
            self.draw_dropdown_row(
                r7, IconKind::Scale, "灵动岛手动缩放", "手动调整灵动岛的整体显示大小",
                DropdownKind::ManualScale,
                DropdownKind::ManualScale.options()[DropdownKind::ManualScale.selected_index(cfg)],
                Some(ResetField::ManualScale), None, cfg, theme,
            );
        }
    }

    fn render_media_tab(
        &mut self,
        cx: f32,
        cw: f32,
        cfg: &AppConfig,
        media: &MediaSnapshot,
        theme: &Theme,
    ) {
        draw_text_s(
            &self.dc, "媒体与待机", &self.fmt_page_title,
            Rect { x: cx, y: 16.0, w: cw, h: 24.0 }, theme.text_primary,
        );

        let row_h = 44.0;
        let show_datetime_row =
            cfg.auto_hide_action.keeps_idle() && !cfg.island_position.is_side() && cfg.idle_content == IdleContent::Time;
        let media_rows = 5.0
            + (if cfg.smtc_auto_select { 0.0 } else { 1.0 })
            + (if cfg.auto_hide_action.keeps_idle() { 1.0 } else { 0.0 })
            + (if show_datetime_row { 1.0 } else { 0.0 });
        let lyric_rows = if !cfg.lyrics_enabled {
            1.0
        } else if cfg.lyrics_source_mode == LyricSourceMode::Manual {
            11.0
        } else {
            10.0
        };

        let view_top = 52.0;
        let view_bottom = SETTINGS_H_DIP - 8.0;
        let view_h = view_bottom - view_top;
        let content_total_h = 4.0 + row_h * lyric_rows + 12.0 + row_h * media_rows + 12.0;
        self.max_scroll_y = (content_total_h - view_h).max(0.0);
        self.scroll_y = self.scroll_y.clamp(0.0, self.max_scroll_y);

        let clip_rect = D2D_RECT_F {
            left: cx - 6.0,
            top: view_top,
            right: SETTINGS_W_DIP,
            bottom: SETTINGS_H_DIP,
        };
        unsafe {
            self.dc
                .PushAxisAlignedClip(&clip_rect, D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
        }

        let push_zone_clipped = |zones: &mut Vec<HitZone>, id: ControlId, rect: Rect| {
            let top = rect.y.max(view_top);
            let bottom = (rect.y + rect.h).min(SETTINGS_H_DIP);
            if bottom > top + 1.0 {
                zones.push(HitZone {
                    id,
                    rect: Rect {
                        x: rect.x,
                        y: top,
                        w: rect.w,
                        h: bottom - top,
                    },
                });
            }
        };

        self.smtc_session_choices.clear();
        for s in &media.available_sessions {
            let suffix = if s.is_playing { "播放中" } else { "已暂停" };
            self.smtc_session_choices
                .push((s.source_id.clone(), format!("{} · {}", s.display_name, suffix)));
        }
        for saved_id in &cfg.smtc_manual_source_ids {
            if !self
                .smtc_session_choices
                .iter()
                .any(|(id, _)| id.eq_ignore_ascii_case(saved_id))
            {
                let name = crate::smtc::friendly_app_name(saved_id);
                self.smtc_session_choices
                    .push((saved_id.clone(), format!("{} · 未运行", name)));
            }
        }

        let lyric_card = Rect {
            x: cx,
            y: 66.0 - self.scroll_y,
            w: cw,
            h: row_h * lyric_rows,
        };
        draw_card(&self.dc, lyric_card, theme);
        let mut lidx = 0.0;

        let lr0 = Rect { x: lyric_card.x, y: lyric_card.y + row_h * lidx, w: lyric_card.w, h: row_h };
        draw_setting_row_header(
            &self.dc, &mut self.svg, lr0, IconKind::Lyrics,
            "实时同步歌词",
            "听歌时在灵动岛上实时滚动显示歌词",
            theme, &self.fmt_row_title, &self.fmt_row_sub, 88.0,
        );
        let lt0 = Rect { x: lr0.x + lr0.w - 78.0, y: lr0.y + (row_h - 20.0) * 0.5, w: 38.0, h: 20.0 };
        push_zone_clipped(&mut self.zones, ControlId::ToggleLyricsEnabled, lt0);
        draw_toggle(
            &self.dc, lt0, cfg.lyrics_enabled,
            self.hovered == Some(ControlId::ToggleLyricsEnabled), theme,
        );
        self.push_reset_btn_clipped(lr0, ResetField::LyricsEnabled, cfg, theme, view_top);
        lidx += 1.0;

        if cfg.lyrics_enabled {
            let lrw = Rect { x: lyric_card.x, y: lyric_card.y + row_h * lidx, w: lyric_card.w, h: row_h };
            draw_setting_row_header(
                &self.dc, &mut self.svg, lrw, IconKind::Karaoke,
                "逐字歌词",
                "按演唱进度逐字高亮歌词",
                theme, &self.fmt_row_title, &self.fmt_row_sub, 88.0,
            );
            let ltw = Rect { x: lrw.x + lrw.w - 78.0, y: lrw.y + (row_h - 20.0) * 0.5, w: 38.0, h: 20.0 };
            push_zone_clipped(&mut self.zones, ControlId::ToggleWordByWordLyrics, ltw);
            draw_toggle(
                &self.dc, ltw, cfg.word_by_word_lyrics,
                self.hovered == Some(ControlId::ToggleWordByWordLyrics), theme,
            );
            self.push_reset_btn_clipped(lrw, ResetField::WordByWordLyrics, cfg, theme, view_top);
            lidx += 1.0;

            let lrd = Rect { x: lyric_card.x, y: lyric_card.y + row_h * lidx, w: lyric_card.w, h: row_h };
            draw_setting_row_header(
                &self.dc, &mut self.svg, lrd, IconKind::DualLine,
                "双行歌词",
                "同时显示译文或下一句歌词",
                theme, &self.fmt_row_title, &self.fmt_row_sub, 88.0,
            );
            let ltd = Rect { x: lrd.x + lrd.w - 78.0, y: lrd.y + (row_h - 20.0) * 0.5, w: 38.0, h: 20.0 };
            push_zone_clipped(&mut self.zones, ControlId::ToggleDualLineLyrics, ltd);
            draw_toggle(
                &self.dc, ltd, cfg.dual_line_lyrics,
                self.hovered == Some(ControlId::ToggleDualLineLyrics), theme,
            );
            self.push_reset_btn_clipped(lrd, ResetField::DualLineLyrics, cfg, theme, view_top);
            lidx += 1.0;

            let lr1 = Rect { x: lyric_card.x, y: lyric_card.y + row_h * lidx, w: lyric_card.w, h: row_h };
            draw_setting_row_header(
                &self.dc, &mut self.svg, lr1, IconKind::Delay,
                "歌词延迟调整",
                "歌词快了就减，慢了就加，每次微调 0.1 秒",
                theme, &self.fmt_row_title, &self.fmt_row_sub, 152.0,
            );
            let btn_plus = Rect {
                x: lr1.x + lr1.w - 64.0,
                y: lr1.y + (row_h - 24.0) * 0.5,
                w: 24.0,
                h: 24.0,
            };
            let val_rect = Rect {
                x: btn_plus.x - 52.0,
                y: lr1.y + (row_h - 24.0) * 0.5,
                w: 50.0,
                h: 24.0,
            };
            let btn_minus = Rect {
                x: val_rect.x - 26.0,
                y: lr1.y + (row_h - 24.0) * 0.5,
                w: 24.0,
                h: 24.0,
            };
            push_zone_clipped(&mut self.zones, ControlId::BtnLyricOffsetMinus, btn_minus);
            push_zone_clipped(&mut self.zones, ControlId::BtnLyricOffsetPlus, btn_plus);
            draw_stepper_button(
                &self.dc, btn_minus, "-",
                self.hovered == Some(ControlId::BtnLyricOffsetMinus), theme, &self.fmt_btn,
            );
            let offset_label = format_lyric_offset(cfg.lyrics_offset_secs);
            draw_text_s(&self.dc, &offset_label, &self.fmt_badge, val_rect, theme.text_primary);
            draw_stepper_button(
                &self.dc, btn_plus, "+",
                self.hovered == Some(ControlId::BtnLyricOffsetPlus), theme, &self.fmt_btn,
            );
            self.push_reset_btn_clipped(lr1, ResetField::LyricsOffset, cfg, theme, view_top);
            lidx += 1.0;

            let lr2 = Rect { x: lyric_card.x, y: lyric_card.y + row_h * lidx, w: lyric_card.w, h: row_h };
            let src_sub = if cfg.lyrics_source_mode == LyricSourceMode::Auto {
                "自动从多个音乐平台匹配最佳歌词"
            } else {
                "仅从下方指定的音乐平台获取歌词"
            };
            self.draw_dropdown_row(
                lr2, IconKind::Source, "歌词源选择", src_sub,
                DropdownKind::LyricSourceMode,
                DropdownKind::LyricSourceMode.options()[DropdownKind::LyricSourceMode.selected_index(cfg)],
                Some(ResetField::LyricSourceMode), Some((view_top, SETTINGS_H_DIP)), cfg, theme,
            );
            lidx += 1.0;

            if cfg.lyrics_source_mode == LyricSourceMode::Manual {
                let lr2b = Rect { x: lyric_card.x, y: lyric_card.y + row_h * lidx, w: lyric_card.w, h: row_h };
                self.draw_dropdown_row(
                    lr2b, IconKind::Music, "手动歌词源", "指定获取歌词的音乐平台",
                    DropdownKind::LyricManualSource,
                    DropdownKind::LyricManualSource.options()[DropdownKind::LyricManualSource.selected_index(cfg)],
                    Some(ResetField::LyricManualSource), Some((view_top, SETTINGS_H_DIP)), cfg, theme,
                );
                lidx += 1.0;
            }

            let lr3 = Rect { x: lyric_card.x, y: lyric_card.y + row_h * lidx, w: lyric_card.w, h: row_h };
            let trans_sub = if cfg.performance_mode {
                "性能模式下固定使用简洁上滑动画"
            } else if cfg.dual_line_lyrics {
                "双行歌词模式下固定使用逐句切换"
            } else {
                "设置切换歌词时的动画样式"
            };
            let trans_w = self.dropdown_width(DropdownKind::LyricTransition, (lr3.w * 0.46).min(310.0));
            let trans_label = DropdownKind::LyricTransition.options()
                [DropdownKind::LyricTransition.selected_index(cfg)];
            if cfg.performance_mode {
                draw_setting_row_header(
                    &self.dc, &mut self.svg, lr3, IconKind::Motion,
                    "歌词过渡效果", trans_sub, theme, &self.fmt_row_title, &self.fmt_row_sub, trans_w + 46.0,
                );
                let dd_trans = Rect { x: lr3.x + lr3.w - 38.0 - trans_w, y: lr3.y + (row_h - 26.0) * 0.5, w: trans_w, h: 26.0 };
                draw_dropdown_disabled(&self.dc, &mut self.svg, dd_trans, trans_label, theme, &self.fmt_nav);
                let rb = Rect { x: lr3.x + lr3.w - 30.0, y: lr3.y + (lr3.h - 22.0) * 0.5, w: 22.0, h: 22.0 };
                draw_reset_icon_btn(&self.dc, &mut self.svg, rb, false, false, theme);
            } else {
                self.draw_dropdown_row(
                    lr3, IconKind::Motion, "歌词过渡效果", trans_sub,
                    DropdownKind::LyricTransition, trans_label,
                    Some(ResetField::LyricTransition), Some((view_top, SETTINGS_H_DIP)), cfg, theme,
                );
            }
            lidx += 1.0;

            let bridge_connected = cfg.browser_bridge_enabled && crate::lyrics::is_browser_bridge_connected();
            self.last_bridge_connected = bridge_connected;
            let bridge_sub = if bridge_connected {
                "状态：已连接 · 正在同步浏览器精准进度"
            } else if cfg.browser_bridge_enabled {
                "状态：未连接 · 请安装扩展并在浏览器播放媒体"
            } else {
                "状态：未连接 · 关闭时零后台开销"
            };
            let browser_toggles = [
                (
                    IconKind::Sparkles,
                    "浏览器歌词自动对齐",
                    "针对浏览器视频自动智能匹配与声学对齐歌词",
                    ControlId::ToggleBrowserLyricsAutoAlign,
                    cfg.browser_lyrics_auto_align,
                    ResetField::BrowserLyricsAutoAlign,
                ),
                (
                    IconKind::Globe,
                    "浏览器网址增强（SponsorBlock / 字幕锚定）",
                    "切歌时单次读取浏览器网址，用于跳过非音乐片段与字幕锚定",
                    ControlId::ToggleBrowserUiaUrlProbe,
                    cfg.browser_uia_url_probe,
                    ResetField::BrowserUiaUrlProbe,
                ),
                (
                    IconKind::Network,
                    "浏览器扩展精准同步",
                    bridge_sub,
                    ControlId::ToggleBrowserBridgeEnabled,
                    cfg.browser_bridge_enabled,
                    ResetField::BrowserBridgeEnabled,
                ),
            ];
            for (icon, title, sub, cid, on, reset_field) in browser_toggles {
                let row = Rect { x: lyric_card.x, y: lyric_card.y + row_h * lidx, w: lyric_card.w, h: row_h };
                draw_setting_row_header(&self.dc, &mut self.svg, row, icon, title, sub, theme, &self.fmt_row_title, &self.fmt_row_sub, 88.0);
                let toggle_r = Rect { x: row.x + row.w - 78.0, y: row.y + (row_h - 20.0) * 0.5, w: 38.0, h: 20.0 };
                push_zone_clipped(&mut self.zones, cid, toggle_r);
                draw_toggle(&self.dc, toggle_r, on, self.hovered == Some(cid), theme);
                self.push_reset_btn_clipped(row, reset_field, cfg, theme, view_top);
                lidx += 1.0;
            }

            let lr7 = Rect { x: lyric_card.x, y: lyric_card.y + row_h * lidx, w: lyric_card.w, h: row_h };
            let ext_sub = if self.browser_ext_status.is_empty() {
                "自动生成扩展并复制目录路径，打开浏览器扩展页"
            } else {
                self.browser_ext_status.as_str()
            };
            let btn_ext = Rect { x: lr7.x + lr7.w - 110.0, y: lr7.y + (row_h - 26.0) * 0.5, w: 96.0, h: 26.0 };
            draw_setting_row_header(
                &self.dc, &mut self.svg, lr7, IconKind::Update,
                "一键安装浏览器扩展", ext_sub,
                theme, &self.fmt_row_title, &self.fmt_row_sub,
                lr7.x + lr7.w - btn_ext.x + 12.0,
            );
            if !self.browser_ext_pending {
                push_zone_clipped(&mut self.zones, ControlId::BtnInstallBrowserExtension, btn_ext);
            }
            draw_action_button(
                &self.dc, &mut self.svg, btn_ext, IconKind::Update, "一键安装", self.browser_ext_pending,
                !self.browser_ext_pending && self.hovered == Some(ControlId::BtnInstallBrowserExtension), theme, &self.fmt_btn,
            );
        }

        let card = Rect {
            x: cx,
            y: lyric_card.y + lyric_card.h + 12.0,
            w: cw,
            h: row_h * media_rows,
        };
        draw_card(&self.dc, card, theme);
        let mut idx = 0.0;

        let ra = Rect { x: card.x, y: card.y + row_h * idx, w: card.w, h: row_h };
        draw_setting_row_header(
            &self.dc, &mut self.svg, ra, IconKind::Session,
            "自动选择媒体会话",
            "自动跟随当前正在播放的音乐或视频",
            theme, &self.fmt_row_title, &self.fmt_row_sub, 88.0,
        );
        let ta = Rect { x: ra.x + ra.w - 78.0, y: ra.y + (row_h - 20.0) * 0.5, w: 38.0, h: 20.0 };
        push_zone_clipped(&mut self.zones, ControlId::ToggleSmtcAutoSelect, ta);
        draw_toggle(&self.dc, ta, cfg.smtc_auto_select, self.hovered == Some(ControlId::ToggleSmtcAutoSelect), theme);
        self.push_reset_btn_clipped(ra, ResetField::SmtcAutoSelect, cfg, theme, view_top);
        idx += 1.0;

        if !cfg.smtc_auto_select {
            let rm = Rect { x: card.x, y: card.y + row_h * idx, w: card.w, h: row_h };
            let selected_count = cfg.smtc_manual_source_ids.len();
            let first_label = cfg.smtc_manual_source_ids.first().and_then(|sel| {
                self.smtc_session_choices
                    .iter()
                    .find(|(id, _)| id.eq_ignore_ascii_case(sel))
                    .map(|(_, label)| label.as_str())
            });
            let current_label = if selected_count == 0 {
                if self.smtc_session_choices.is_empty() {
                    "暂无活跃会话".to_string()
                } else {
                    "请选择会话".to_string()
                }
            } else if selected_count == 1 {
                first_label.map(str::to_string).unwrap_or_else(|| "目标会话未运行".to_string())
            } else {
                first_label
                    .map(|label| format!("{} +{}", label, selected_count - 1))
                    .unwrap_or_else(|| if crate::i18n::is_english() {
                        format!("{} sessions selected", selected_count)
                    } else {
                        format!("已选 {} 个会话", selected_count)
                    })
            };
            self.draw_dropdown_row(
                rm, IconKind::Source, "手动选择媒体会话", "只跟随勾选的播放器，有多个时优先正在播放的",
                DropdownKind::SmtcSession, &current_label,
                Some(ResetField::SmtcManualSession), Some((view_top, SETTINGS_H_DIP)), cfg, theme,
            );
            idx += 1.0;
        }

        let r1 = Rect { x: card.x, y: card.y + row_h * idx, w: card.w, h: row_h };
        draw_setting_row_header(
            &self.dc, &mut self.svg, r1, IconKind::Lyrics,
            "胶囊态显示歌曲标题",
            "收起时显示歌名，关闭后只保留封面与律动条",
            theme, &self.fmt_row_title, &self.fmt_row_sub, 88.0,
        );
        let t1 = Rect { x: r1.x + r1.w - 78.0, y: r1.y + (row_h - 20.0) * 0.5, w: 38.0, h: 20.0 };
        push_zone_clipped(&mut self.zones, ControlId::ToggleCompactTitle, t1);
        draw_toggle(&self.dc, t1, cfg.show_compact_title, self.hovered == Some(ControlId::ToggleCompactTitle), theme);
        self.push_reset_btn_clipped(r1, ResetField::CompactTitle, cfg, theme, view_top);
        idx += 1.0;

        let r2 = Rect { x: card.x, y: card.y + row_h * idx, w: card.w, h: row_h };
        draw_setting_row_header(
            &self.dc, &mut self.svg, r2, IconKind::Waveform,
            "实时音频频谱",
            "跟随音乐节奏实时跳动的音律频谱条",
            theme, &self.fmt_row_title, &self.fmt_row_sub, 88.0,
        );
        let t2 = Rect { x: r2.x + r2.w - 78.0, y: r2.y + (row_h - 20.0) * 0.5, w: 38.0, h: 20.0 };
        push_zone_clipped(&mut self.zones, ControlId::ToggleVisualizer, t2);
        draw_toggle(&self.dc, t2, cfg.show_visualizer, self.hovered == Some(ControlId::ToggleVisualizer), theme);
        self.push_reset_btn_clipped(r2, ResetField::Visualizer, cfg, theme, view_top);
        idx += 1.0;

        let r2b = Rect { x: card.x, y: card.y + row_h * idx, w: card.w, h: row_h };
        let t2b = Rect { x: r2b.x + r2b.w - 78.0, y: r2b.y + (row_h - 20.0) * 0.5, w: 38.0, h: 20.0 };
        let kept_label: std::borrow::Cow<'static, str> = if cfg.media_kept_widgets.is_empty() {
            std::borrow::Cow::Borrowed("全部隐藏")
        } else if cfg.media_kept_widgets.len() == 1 {
            let name = crate::i18n::tr(cfg.media_kept_widgets[0].label_zh());
            if crate::i18n::is_english() {
                std::borrow::Cow::Owned(format!("Keep {}", name))
            } else {
                std::borrow::Cow::Owned(format!("保留 {}", name))
            }
        } else if crate::i18n::is_english() {
            std::borrow::Cow::Owned(format!("Keep {}", cfg.media_kept_widgets.len()))
        } else {
            std::borrow::Cow::Owned(format!("保留 {} 项", cfg.media_kept_widgets.len()))
        };
        let dd_kept_w = if cfg.hide_widgets_during_media {
            self.dropdown_width(DropdownKind::MediaKeptWidgets, 140.0)
        } else {
            0.0
        };
        draw_setting_row_header(
            &self.dc, &mut self.svg, r2b, IconKind::Eye,
            "媒体播放时隐藏小组件",
            "播放媒体时自动收起灵动岛小组件，可勾选保留项",
            theme, &self.fmt_row_title, &self.fmt_row_sub,
            if cfg.hide_widgets_during_media { dd_kept_w + 96.0 } else { 88.0 },
        );
        if cfg.hide_widgets_during_media {
            let dd_kept = Rect {
                x: t2b.x - 8.0 - dd_kept_w,
                y: r2b.y + (row_h - 24.0) * 0.5,
                w: dd_kept_w,
                h: 24.0,
            };
            self.draw_inline_dropdown(
                dd_kept,
                DropdownKind::MediaKeptWidgets,
                &kept_label,
                Some((view_top, SETTINGS_H_DIP)),
                theme,
            );
        }
        push_zone_clipped(&mut self.zones, ControlId::ToggleHideWidgetsDuringMedia, t2b);
        draw_toggle(&self.dc, t2b, cfg.hide_widgets_during_media, self.hovered == Some(ControlId::ToggleHideWidgetsDuringMedia), theme);
        self.push_reset_btn_clipped(r2b, ResetField::HideWidgetsDuringMedia, cfg, theme, view_top);
        idx += 1.0;

        let r3 = Rect { x: card.x, y: card.y + row_h * idx, w: card.w, h: row_h };
        let hide_kind = DropdownKind::AutoHideAction;
        self.draw_dropdown_row(
            r3, IconKind::Eye, "自动隐藏操作",
            match cfg.auto_hide_action {
                AutoHideAction::SwitchToIdle => "没有播放媒体时显示待机内容",
                AutoHideAction::HideWhenPaused => "暂停或停止播放时自动隐藏，继续播放后恢复",
                AutoHideAction::HideWithoutMedia => "没有播放器运行时隐藏，暂停时继续保留",
            },
            hide_kind, hide_kind.options()[hide_kind.selected_index(cfg)],
            Some(ResetField::AutoHideAction), Some((view_top, SETTINGS_H_DIP)), cfg, theme,
        );
        idx += 1.0;

        if cfg.auto_hide_action.keeps_idle() {
            let r4 = Rect { x: card.x, y: card.y + row_h * idx, w: card.w, h: row_h };
            let side = cfg.island_position.is_side();
            let idle_kind = if side { DropdownKind::SideIdleContent } else { DropdownKind::IdleContent };
            self.draw_dropdown_row(
                r4, IconKind::Idle, "待机显示内容",
                if side { "没有媒体时侧边灵动岛展示的内容" } else { "没有媒体时灵动岛展示的内容" },
                idle_kind, idle_kind.options()[idle_kind.selected_index(cfg)],
                Some(ResetField::IdleContent), Some((view_top, SETTINGS_H_DIP)), cfg, theme,
            );
            let title_y = r4.y + (r4.h - 34.0).max(8.0) * 0.5;
            draw_feature_tag(&self.dc, Rect { x: r4.x + 38.0 + 86.0, y: title_y + 0.5, w: 56.0, h: 17.0 }, "小雨助手", theme, &self.fmt_tag);
            idx += 1.0;

            if show_datetime_row {
                let r5 = Rect { x: card.x, y: card.y + row_h * idx, w: card.w, h: row_h };
                let sw = self.dropdown_width(DropdownKind::IdleTimeStyle, (r5.w * 0.32).min(220.0));
                let tw = self.dropdown_width(DropdownKind::TimeFormat, 130.0);
                draw_setting_row_header(
                    &self.dc, &mut self.svg, r5, IconKind::Calendar,
                    "时间与日期", "设置待机时钟的制式与日期显示格式",
                    theme, &self.fmt_row_title, &self.fmt_row_sub, sw + tw + 54.0,
                );
                let dd_style = Rect { x: r5.x + r5.w - 38.0 - sw, y: r5.y + (row_h - 26.0) * 0.5, w: sw, h: 26.0 };
                let dd_time = Rect { x: dd_style.x - 8.0 - tw, y: r5.y + (row_h - 26.0) * 0.5, w: tw, h: 26.0 };
                self.draw_inline_dropdown(dd_time, DropdownKind::TimeFormat, DropdownKind::TimeFormat.options()[DropdownKind::TimeFormat.selected_index(cfg)], Some((view_top, SETTINGS_H_DIP)), theme);
                self.draw_inline_dropdown(dd_style, DropdownKind::IdleTimeStyle, DropdownKind::IdleTimeStyle.options()[DropdownKind::IdleTimeStyle.selected_index(cfg)], Some((view_top, SETTINGS_H_DIP)), theme);
                self.push_reset_btn_clipped(r5, ResetField::IdleDateTime, cfg, theme, view_top);
            }
        }

        unsafe {
            self.dc.PopAxisAlignedClip();
        }

        self.draw_scrollbar_thumb(view_top, view_h, content_total_h, theme);
    }

    fn render_layout_tab(&mut self, cx: f32, cw: f32, cfg: &AppConfig, theme: &Theme) {
        draw_text_s(
            &self.dc, "布局与交互", &self.fmt_page_title,
            Rect { x: cx, y: 16.0, w: cw, h: 24.0 }, theme.text_primary,
        );

        let row_h = 48.0;
        let side = cfg.island_position.is_side();
        let width_row = if side { 1.0 } else { 2.0 };
        let card_mon_h = row_h;
        let card1_h = row_h * 4.0;
        let card2_h = row_h * (width_row + 3.0);
        let card3_h = row_h * 2.0;

        let view_top = 52.0;
        let view_bottom = SETTINGS_H_DIP - 8.0;
        let view_h = view_bottom - view_top;
        let content_total_h =
            4.0 + card_mon_h + 10.0 + card1_h + 10.0 + card2_h + 10.0 + card3_h + 12.0;
        self.max_scroll_y = (content_total_h - view_h).max(0.0);
        self.scroll_y = self.scroll_y.clamp(0.0, self.max_scroll_y);

        let clip_rect = D2D_RECT_F {
            left: cx - 6.0,
            top: view_top,
            right: SETTINGS_W_DIP,
            bottom: SETTINGS_H_DIP,
        };
        unsafe {
            self.dc
                .PushAxisAlignedClip(&clip_rect, D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
        }

        let push_zone_clipped = |zones: &mut Vec<HitZone>, id: ControlId, rect: Rect| {
            let top = rect.y.max(view_top);
            let bottom = (rect.y + rect.h).min(SETTINGS_H_DIP);
            if bottom > top + 1.0 {
                zones.push(HitZone {
                    id,
                    rect: Rect {
                        x: rect.x,
                        y: top,
                        w: rect.w,
                        h: bottom - top,
                    },
                });
            }
        };

        let card_mon = Rect {
            x: cx,
            y: view_top + 4.0 - self.scroll_y,
            w: cw,
            h: card_mon_h,
        };
        draw_card(&self.dc, card_mon, theme);
        let r_mon = Rect { x: card_mon.x, y: card_mon.y, w: card_mon.w, h: row_h };
        let (mon_label, mon_disconnected) = resolve_dynamic_choice_label(
            &self.monitor_choices,
            &cfg.target_monitor_id,
            "跟随主显示器",
            "原屏已断开，已切回主屏",
        );
        let mon_sub = if mon_disconnected {
            "原选屏幕已断开，已暂切回主屏，重连后自动恢复"
        } else {
            "选择灵动岛显示在哪一块屏幕上"
        };
        self.draw_dropdown_row(
            r_mon, IconKind::Monitor, "目标显示器", mon_sub,
            DropdownKind::TargetMonitor, &mon_label,
            Some(ResetField::TargetMonitor), Some((view_top, SETTINGS_H_DIP)), cfg, theme,
        );

        let card1 = Rect { x: cx, y: card_mon.y + card_mon.h + 10.0, w: cw, h: card1_h };
        draw_card(&self.dc, card1, theme);

        let r0 = Rect { x: card1.x, y: card1.y, w: card1.w, h: row_h };
        draw_setting_row_header(
            &self.dc, &mut self.svg, r0, IconKind::Pointer,
            "鼠标穿透",
            "鼠标移到灵动岛上时自动淡出并点穿下方窗口",
            theme, &self.fmt_row_title, &self.fmt_row_sub, 88.0,
        );
        let tg_pt = Rect {
            x: r0.x + r0.w - 78.0,
            y: r0.y + (row_h - 20.0) * 0.5,
            w: 38.0,
            h: 20.0,
        };
        push_zone_clipped(&mut self.zones, ControlId::ToggleMousePassthrough, tg_pt);
        draw_toggle(
            &self.dc,
            tg_pt,
            cfg.mouse_passthrough,
            self.hovered == Some(ControlId::ToggleMousePassthrough),
            theme,
        );
        self.push_reset_btn_clipped(r0, ResetField::MousePassthrough, cfg, theme, view_top);

        let r_we = Rect { x: card1.x, y: card1.y + row_h, w: card1.w, h: row_h };
        draw_setting_row_header(
            &self.dc, &mut self.svg, r_we, IconKind::WidgetExpand,
            "功能组件展开",
            "关闭后悬停或点击只展开媒体或待机卡片",
            theme, &self.fmt_row_title, &self.fmt_row_sub, 88.0,
        );
        let tg_we = Rect {
            x: r_we.x + r_we.w - 78.0,
            y: r_we.y + (row_h - 20.0) * 0.5,
            w: 38.0,
            h: 20.0,
        };
        push_zone_clipped(&mut self.zones, ControlId::ToggleWidgetExpand, tg_we);
        draw_toggle(
            &self.dc,
            tg_we,
            cfg.widget_expand_enabled,
            self.hovered == Some(ControlId::ToggleWidgetExpand),
            theme,
        );
        self.push_reset_btn_clipped(r_we, ResetField::WidgetExpandEnabled, cfg, theme, view_top);

        let r1 = Rect { x: card1.x, y: card1.y + row_h * 2.0, w: card1.w, h: row_h };
        let ew = self.dropdown_width(DropdownKind::ExpandTrigger, 180.0);
        let edw = self.dropdown_width(DropdownKind::ExpandDelay, 120.0);
        draw_setting_row_header(
            &self.dc, &mut self.svg, r1, IconKind::Expand,
            "展开方式", "设置悬停还是点击展开，并可调整等待时间",
            theme, &self.fmt_row_title, &self.fmt_row_sub, ew + edw + 54.0,
        );
        let dd_exp = Rect { x: r1.x + r1.w - 38.0 - ew, y: r1.y + 10.0, w: ew, h: 28.0 };
        let dd_exp_delay = Rect { x: dd_exp.x - 8.0 - edw, y: r1.y + 10.0, w: edw, h: 28.0 };
        self.draw_inline_dropdown(dd_exp_delay, DropdownKind::ExpandDelay, DropdownKind::ExpandDelay.options()[DropdownKind::ExpandDelay.selected_index(cfg)], Some((view_top, SETTINGS_H_DIP)), theme);
        self.draw_inline_dropdown(dd_exp, DropdownKind::ExpandTrigger, DropdownKind::ExpandTrigger.options()[DropdownKind::ExpandTrigger.selected_index(cfg)], Some((view_top, SETTINGS_H_DIP)), theme);
        self.push_reset_btn_clipped(r1, ResetField::ExpandTrigger, cfg, theme, view_top);

        let r2 = Rect { x: card1.x, y: card1.y + row_h * 3.0, w: card1.w, h: row_h };
        let cw2 = self.dropdown_width(DropdownKind::CollapseTrigger, 180.0);
        let cdw = self.dropdown_width(DropdownKind::CollapseDelay, 120.0);
        draw_setting_row_header(
            &self.dc, &mut self.svg, r2, IconKind::Collapse,
            "收缩方式", "设置移开还是点击空白处收起，并可调整等待时间",
            theme, &self.fmt_row_title, &self.fmt_row_sub, cw2 + cdw + 54.0,
        );
        let dd_col = Rect { x: r2.x + r2.w - 38.0 - cw2, y: r2.y + 10.0, w: cw2, h: 28.0 };
        let dd_col_delay = Rect { x: dd_col.x - 8.0 - cdw, y: r2.y + 10.0, w: cdw, h: 28.0 };
        self.draw_inline_dropdown(dd_col_delay, DropdownKind::CollapseDelay, DropdownKind::CollapseDelay.options()[DropdownKind::CollapseDelay.selected_index(cfg)], Some((view_top, SETTINGS_H_DIP)), theme);
        self.draw_inline_dropdown(dd_col, DropdownKind::CollapseTrigger, DropdownKind::CollapseTrigger.options()[DropdownKind::CollapseTrigger.selected_index(cfg)], Some((view_top, SETTINGS_H_DIP)), theme);
        self.push_reset_btn_clipped(r2, ResetField::CollapseTrigger, cfg, theme, view_top);

        let card2 = Rect { x: cx, y: card1.y + card1.h + 10.0, w: cw, h: card2_h };
        draw_card(&self.dc, card2, theme);

        let g0 = Rect { x: card2.x, y: card2.y, w: card2.w, h: row_h };
        self.draw_dropdown_row(
            g0, IconKind::Position, "灵动岛位置", "选择灵动岛停靠在屏幕顶部、底部或左右两侧",
            DropdownKind::IslandPosition,
            DropdownKind::IslandPosition.options()[DropdownKind::IslandPosition.selected_index(cfg)],
            Some(ResetField::IslandPosition), Some((view_top, SETTINGS_H_DIP)), cfg, theme,
        );

        if !side {

            let is_bottom = cfg.island_position == IslandPosition::Bottom;
            let offset_val = if is_bottom {
                cfg.bottom_offset
            } else {
                cfg.top_offset
            };
            let g1 = Rect {
                x: card2.x,
                y: card2.y + row_h,
                w: card2.w,
                h: row_h,
            };
            draw_setting_row_header(
                &self.dc,
                &mut self.svg,
                g1,
                IconKind::Offset,
                if is_bottom {
                    "屏幕底部距离"
                } else {
                    "屏幕顶部距离"
                },
                if is_bottom {
                    "调整灵动岛距离屏幕底部的高度"
                } else {
                    "调整灵动岛距离屏幕顶部的高度"
                },
                theme,
                &self.fmt_row_title,
                &self.fmt_row_sub,
                232.0,
            );
            let s2 = Rect {
                x: g1.x + g1.w - 226.0,
                y: g1.y + 12.0,
                w: 128.0,
                h: 24.0,
            };
            push_zone_clipped(&mut self.zones, ControlId::SliderTopOffset, s2);
            draw_slider(
                &self.dc,
                s2,
                offset_val / 48.0,
                &format!("{:.0} px", offset_val),
                self.hovered == Some(ControlId::SliderTopOffset),
                self.dragging_slider == Some(ControlId::SliderTopOffset),
                theme,
                &self.fmt_badge,
            );
            self.push_reset_btn_clipped(
                g1,
                if is_bottom {
                    ResetField::BottomOffset
                } else {
                    ResetField::TopOffset
                },
                cfg,
                theme,
                view_top,
            );
        }

        let g3 = Rect {
            x: card2.x,
            y: card2.y + row_h * width_row,
            w: card2.w,
            h: row_h,
        };
        draw_setting_row_header(
            &self.dc, &mut self.svg, g3, IconKind::PanelWidth,
            "展开面板宽度",
            if side { "调整顶部和底部模式下的展开卡片宽度" } else { "调整展开卡片的显示宽度" },
            theme, &self.fmt_row_title, &self.fmt_row_sub, 232.0,
        );
        let s4 = Rect { x: g3.x + g3.w - 226.0, y: g3.y + 12.0, w: 128.0, h: 24.0 };
        push_zone_clipped(&mut self.zones, ControlId::SliderExpandedWidth, s4);
        draw_slider(
            &self.dc, s4, (cfg.expanded_width - 280.0) / 80.0,
            &format!("{:.0} px", cfg.expanded_width),
            self.hovered == Some(ControlId::SliderExpandedWidth),
            self.dragging_slider == Some(ControlId::SliderExpandedWidth),
            theme, &self.fmt_badge,
        );
        self.push_reset_btn_clipped(g3, ResetField::ExpandedWidth, cfg, theme, view_top);

        let g4 = Rect {
            x: card2.x,
            y: card2.y + row_h * (width_row + 1.0),
            w: card2.w,
            h: row_h,
        };
        draw_setting_row_header(
            &self.dc, &mut self.svg, g4, IconKind::Motion,
            "弹簧动画劲度",
            "数值越大，展开与收起的速度越快",
            theme, &self.fmt_row_title, &self.fmt_row_sub, 232.0,
        );
        let s5 = Rect { x: g4.x + g4.w - 226.0, y: g4.y + 12.0, w: 128.0, h: 24.0 };
        push_zone_clipped(&mut self.zones, ControlId::SliderStiffness, s5);
        draw_slider(
            &self.dc, s5, (cfg.spring_stiffness - 160.0) / 300.0,
            &format!("{:.0}", cfg.spring_stiffness),
            self.hovered == Some(ControlId::SliderStiffness),
            self.dragging_slider == Some(ControlId::SliderStiffness),
            theme, &self.fmt_badge,
        );
        self.push_reset_btn_clipped(g4, ResetField::SpringStiffness, cfg, theme, view_top);

        let g5 = Rect {
            x: card2.x,
            y: card2.y + row_h * (width_row + 2.0),
            w: card2.w,
            h: row_h,
        };
        draw_setting_row_header(
            &self.dc, &mut self.svg, g5, IconKind::Bounce,
            "变形回弹幅度",
            "数值越大，到位后的弹性回弹越明显",
            theme, &self.fmt_row_title, &self.fmt_row_sub, 232.0,
        );
        let s6 = Rect { x: g5.x + g5.w - 226.0, y: g5.y + 12.0, w: 128.0, h: 24.0 };
        push_zone_clipped(&mut self.zones, ControlId::SliderBounce, s6);
        draw_slider(
            &self.dc, s6, cfg.spring_bounce as f32 / MAX_SPRING_BOUNCE as f32,
            &format!("{}%", cfg.spring_bounce),
            self.hovered == Some(ControlId::SliderBounce),
            self.dragging_slider == Some(ControlId::SliderBounce),
            theme, &self.fmt_badge,
        );
        self.push_reset_btn_clipped(g5, ResetField::SpringBounce, cfg, theme, view_top);

        let card3 = Rect { x: cx, y: card2.y + card2.h + 10.0, w: cw, h: card3_h };
        draw_card(&self.dc, card3, theme);

        let hotkey_rows = [
            (
                HotkeySlot::ToggleVisible,
                ControlId::BtnHotkeyToggleVisible,
                ResetField::HotkeyToggleVisible,
                IconKind::Eye,
                "显示 / 隐藏灵动岛",
                "全局快捷键一键隐藏或恢复显示灵动岛",
                cfg.hotkey_toggle_visible.as_str(),
                self.hotkey_conflict_visible,
            ),
            (
                HotkeySlot::ToggleExpand,
                ControlId::BtnHotkeyToggleExpand,
                ResetField::HotkeyToggleExpand,
                IconKind::Expand,
                "展开 / 收起灵动岛",
                "全局快捷键一键呼出展开卡片或收起胶囊",
                cfg.hotkey_toggle_expand.as_str(),
                self.hotkey_conflict_expand,
            ),
        ];
        for (i, (slot, ctrl_id, reset_f, icon, title, sub, raw_hk, conflict)) in
            hotkey_rows.into_iter().enumerate()
        {
            let hr = Rect {
                x: card3.x,
                y: card3.y + row_h * i as f32,
                w: card3.w,
                h: row_h,
            };
            let btn_w = 152.0f32;
            draw_setting_row_header(
                &self.dc, &mut self.svg, hr, icon, title, sub,
                theme, &self.fmt_row_title, &self.fmt_row_sub, btn_w + 48.0,
            );
            let btn = Rect {
                x: hr.x + hr.w - 38.0 - btn_w,
                y: hr.y + (row_h - 26.0) * 0.5,
                w: btn_w,
                h: 26.0,
            };
            push_zone_clipped(&mut self.zones, ctrl_id, btn);
            let recording = self.recording_hotkey == Some(slot);
            let hovered = self.hovered == Some(ctrl_id);
            let border_idle = if theme.dark {
                rgba(1.0, 1.0, 1.0, 0.12)
            } else {
                rgba(0.0, 0.0, 0.0, 0.12)
            };
            let (bg, border, text_color) = if recording {
                (theme.active_bg, theme.accent, theme.text_primary)
            } else if conflict {
                (
                    rgba(0.92, 0.25, 0.25, if theme.dark { 0.16 } else { 0.10 }),
                    rgba(0.92, 0.25, 0.25, 0.72),
                    rgba(0.95, 0.34, 0.34, 0.98),
                )
            } else if hovered {
                (theme.hover_bg, border_idle, theme.text_primary)
            } else {
                (
                    theme.pill_bg,
                    border_idle,
                    if raw_hk.is_empty() {
                        theme.text_secondary
                    } else {
                        theme.text_primary
                    },
                )
            };
            fill_rr(&self.dc, btn, 6.0, bg);
            stroke_rr(&self.dc, btn, 6.0, if recording { 1.3 } else { 1.0 }, border);
            let label = if recording {
                crate::i18n::tr("请按下快捷键…").to_string()
            } else if let Some(disp) = crate::hotkey::display_hotkey_string(raw_hk) {
                if conflict {
                    format!("{} ({})", disp, crate::i18n::tr("已被占用"))
                } else {
                    disp
                }
            } else {
                crate::i18n::tr("未设置").to_string()
            };
            draw_text_s(&self.dc, &label, &self.fmt_badge, btn, text_color);
            self.push_reset_btn_clipped(hr, reset_f, cfg, theme, view_top);
        }

        unsafe {
            self.dc.PopAxisAlignedClip();
        }

        self.draw_scrollbar_thumb(view_top, view_h, content_total_h, theme);
    }

    #[allow(clippy::too_many_arguments)]
    fn render_about_tab(
        &mut self,
        cx: f32,
        cw: f32,
        gpu: &GpuContext,
        cfg: &AppConfig,
        ws_mb: f32,
        priv_mb: f32,
        current_fps: f32,
        theme: &Theme,
    ) {
        draw_text_s(
            &self.dc, "性能与关于", &self.fmt_page_title,
            Rect { x: cx, y: 16.0, w: cw, h: 24.0 }, theme.text_primary,
        );

        let gap = 10.0;
        let sw = (cw - gap * 2.0) / 3.0;
        let fps_val = if current_fps > 0.5 {
            format!("{:.0} FPS", current_fps)
        } else {
            "0 FPS 休眠".to_string()
        };
        let fps_sub = if cfg.performance_mode {
            "性能模式".to_string()
        } else {
            "原生刷新率".to_string()
        };
        let stats = [
            ("当前内存占用", format!("{:.1} MB", ws_mb), if crate::i18n::is_english() { format!("Private {:.1} MB", priv_mb) } else { format!("独立占用 {:.1} MB", priv_mb) }),
            ("图形渲染", if gpu.is_hardware { "D3D11 + D2D 1.3".to_string() } else { "软件兼容".to_string() }, gpu.gpu_name.clone()),
            ("实时刷新率", fps_val, fps_sub),
        ];

        for (i, (label, val, sub)) in stats.iter().enumerate() {
            let sr = Rect { x: cx + (i as f32) * (sw + gap), y: 52.0, w: sw, h: 84.0 };
            draw_card(&self.dc, sr, theme);
            draw_text_s(&self.dc, label, &self.fmt_row_sub, Rect { x: sr.x + 12.0, y: sr.y + 10.0, w: sr.w - 24.0, h: 15.0 }, theme.text_muted);
            draw_text_s(&self.dc, val, &self.fmt_stat_val, Rect { x: sr.x + 12.0, y: sr.y + 30.0, w: sr.w - 24.0, h: 24.0 }, theme.text_primary);
            draw_text_s(&self.dc, sub, &self.fmt_row_sub, Rect { x: sr.x + 12.0, y: sr.y + 58.0, w: sr.w - 24.0, h: 15.0 }, theme.text_secondary);
        }

        let card_w = (cw - gap) / 2.0;
        let card_y = 148.0;
        let card_h = 152.0;

        let c_app = Rect { x: cx, y: card_y, w: card_w, h: card_h };
        draw_card(&self.dc, c_app, theme);
        self.svg.draw(
            &self.dc,
            IconKind::Brand,
            c_app.x + 26.0,
            c_app.y + 30.0,
            28.0,
            theme.icon_primary,
            1.0,
        );
        draw_text_s(
            &self.dc,
            "Wacisland",
            &self.fmt_stat_val,
            Rect { x: c_app.x + 48.0, y: c_app.y + 16.0, w: c_app.w - 60.0, h: 22.0 },
            theme.text_primary,
        );
        draw_text_s(
            &self.dc,
            concat!("v", env!("CARGO_PKG_VERSION"), " · Windows 灵动岛"),
            &self.fmt_row_sub,
            Rect { x: c_app.x + 48.0, y: c_app.y + 38.0, w: c_app.w - 60.0, h: 16.0 },
            theme.text_muted,
        );
        draw_text_s(
            &self.dc,
            "轻量流畅的 Windows 灵动岛开源项目",
            &self.fmt_row_sub,
            Rect { x: c_app.x + 14.0, y: c_app.y + 68.0, w: c_app.w - 28.0, h: 20.0 },
            theme.text_secondary,
        );
        let btn_repo = Rect {
            x: c_app.x + 14.0,
            y: c_app.y + c_app.h - 46.0,
            w: c_app.w - 28.0,
            h: 32.0,
        };
        self.zones.push(HitZone { id: ControlId::BtnOpenRepo, rect: btn_repo });
        draw_action_button(
            &self.dc,
            &mut self.svg,
            btn_repo,
            IconKind::Code,
            "源码仓库",
            true,
            self.hovered == Some(ControlId::BtnOpenRepo),
            theme,
            &self.fmt_btn,
        );

        let c_dev = Rect { x: cx + card_w + gap, y: card_y, w: card_w, h: card_h };
        draw_card(&self.dc, c_dev, theme);
        if self.dev_avatar.is_none() {
            const DEV_AVATAR_JPG: &[u8] = include_bytes!("../../assets/dev_avatar.jpg");
            if let Ok(art) = crate::gfx::album_art::AlbumArt::decode_with_max_edge(DEV_AVATAR_JPG, 96) {
                if let Ok(bmp) = art.upload(&self.dc) {
                    self.dev_avatar = Some(bmp);
                }
            }
        }
        let avatar_cx = c_dev.x + 26.0;
        let avatar_cy = c_dev.y + 30.0;
        let avatar_r = 14.0f32;
        if let Some(ref bmp) = self.dev_avatar {
            unsafe {
                use windows::Win32::Graphics::Direct2D::{
                    D2D1_BITMAP_BRUSH_PROPERTIES1, D2D1_ELLIPSE, D2D1_EXTEND_MODE_CLAMP,
                    D2D1_INTERPOLATION_MODE_HIGH_QUALITY_CUBIC,
                };
                use windows::Win32::Graphics::Direct2D::Common::D2D_POINT_2F;
                use windows::Foundation::Numerics::Matrix3x2;
                let bmp_sz = bmp.GetSize();
                let diameter = avatar_r * 2.0;
                let scale = diameter / bmp_sz.width.max(1.0);
                let bprops = D2D1_BITMAP_BRUSH_PROPERTIES1 {
                    extendModeX: D2D1_EXTEND_MODE_CLAMP,
                    extendModeY: D2D1_EXTEND_MODE_CLAMP,
                    interpolationMode: D2D1_INTERPOLATION_MODE_HIGH_QUALITY_CUBIC,
                };
                if let Ok(brush) = self.dc.CreateBitmapBrush(bmp, Some(&bprops), None) {
                    brush.SetTransform(&Matrix3x2 {
                        M11: scale,
                        M12: 0.0,
                        M21: 0.0,
                        M22: scale,
                        M31: avatar_cx - avatar_r,
                        M32: avatar_cy - avatar_r,
                    });
                    let ellipse = D2D1_ELLIPSE {
                        point: D2D_POINT_2F { x: avatar_cx, y: avatar_cy },
                        radiusX: avatar_r,
                        radiusY: avatar_r,
                    };
                    self.dc.FillEllipse(&ellipse, &brush);
                }
            }
        } else {
            self.svg.draw(
                &self.dc,
                IconKind::User,
                avatar_cx,
                avatar_cy,
                22.0,
                theme.icon_primary,
                0.94,
            );
        }
        draw_text_s(
            &self.dc,
            "Ryenryen",
            &self.fmt_stat_val,
            Rect { x: c_dev.x + 48.0, y: c_dev.y + 16.0, w: c_dev.w - 60.0, h: 22.0 },
            theme.text_primary,
        );
        draw_text_s(
            &self.dc,
            "开发者 · 独立设计与开发",
            &self.fmt_row_sub,
            Rect { x: c_dev.x + 48.0, y: c_dev.y + 38.0, w: c_dev.w - 60.0, h: 16.0 },
            theme.text_muted,
        );
        draw_text_s(
            &self.dc,
            "georgewu.top · blog.georgewu.top",
            &self.fmt_row_sub,
            Rect { x: c_dev.x + 14.0, y: c_dev.y + 68.0, w: c_dev.w - 28.0, h: 20.0 },
            theme.text_secondary,
        );
        let link_gap = 8.0;
        let link_w = (c_dev.w - 28.0 - link_gap) / 2.0;
        let btn_home = Rect {
            x: c_dev.x + 14.0,
            y: c_dev.y + c_dev.h - 46.0,
            w: link_w,
            h: 32.0,
        };
        let btn_blog = Rect {
            x: c_dev.x + 14.0 + link_w + link_gap,
            y: c_dev.y + c_dev.h - 46.0,
            w: link_w,
            h: 32.0,
        };
        self.zones.push(HitZone { id: ControlId::BtnOpenHomepage, rect: btn_home });
        self.zones.push(HitZone { id: ControlId::BtnOpenBlog, rect: btn_blog });
        draw_action_button(
            &self.dc,
            &mut self.svg,
            btn_home,
            IconKind::Globe,
            "个人主页",
            false,
            self.hovered == Some(ControlId::BtnOpenHomepage),
            theme,
            &self.fmt_btn,
        );
        draw_action_button(
            &self.dc,
            &mut self.svg,
            btn_blog,
            IconKind::Log,
            "个人博客",
            false,
            self.hovered == Some(ControlId::BtnOpenBlog),
            theme,
            &self.fmt_btn,
        );

        let btn_y = card_y + card_h + 14.0;
        let btn_w = (cw - 20.0) / 3.0;
        let btn_dir = Rect { x: cx, y: btn_y, w: btn_w, h: 34.0 };
        let btn_log = Rect { x: cx + btn_w + 10.0, y: btn_y, w: btn_w, h: 34.0 };
        let btn_reset = Rect { x: cx + (btn_w + 10.0) * 2.0, y: btn_y, w: btn_w, h: 34.0 };
        self.zones.push(HitZone { id: ControlId::BtnOpenConfigDir, rect: btn_dir });
        self.zones.push(HitZone { id: ControlId::BtnOpenLogFile, rect: btn_log });
        self.zones.push(HitZone { id: ControlId::BtnResetDefaults, rect: btn_reset });
        draw_action_button(&self.dc, &mut self.svg, btn_dir, IconKind::Folder, "打开配置目录", false, self.hovered == Some(ControlId::BtnOpenConfigDir), theme, &self.fmt_btn);
        draw_action_button(&self.dc, &mut self.svg, btn_log, IconKind::Log, "定位运行日志", false, self.hovered == Some(ControlId::BtnOpenLogFile), theme, &self.fmt_btn);
        if self.reset_confirm_pending {
            draw_danger_button(
                &self.dc,
                &mut self.svg,
                btn_reset,
                IconKind::Reset,
                "确定恢复默认设置吗？",
                self.hovered == Some(ControlId::BtnResetDefaults),
                theme,
                &self.fmt_btn,
            );
        } else {
            draw_action_button(
                &self.dc,
                &mut self.svg,
                btn_reset,
                IconKind::Reset,
                "恢复默认设置",
                false,
                self.hovered == Some(ControlId::BtnResetDefaults),
                theme,
                &self.fmt_btn,
            );
        }

        let io_card = Rect {
            x: cx,
            y: btn_y + 34.0 + 12.0,
            w: cw,
            h: 52.0,
        };
        draw_card(&self.dc, io_card, theme);
        let io_sub = if self.config_io_status.is_empty() {
            "导出或导入 wacisland.json，便于备份与分享配置"
        } else {
            self.config_io_status.as_str()
        };
        draw_setting_row_header(
            &self.dc,
            &mut self.svg,
            io_card,
            IconKind::Folder,
            "配置导出与导入",
            io_sub,
            theme,
            &self.fmt_row_title,
            &self.fmt_row_sub,
            220.0,
        );
        let io_btn_w = 96.0;
        let io_btn_h = 28.0;
        let io_btn_y = io_card.y + (io_card.h - io_btn_h) * 0.5;
        let btn_import = Rect {
            x: io_card.x + io_card.w - 14.0 - io_btn_w,
            y: io_btn_y,
            w: io_btn_w,
            h: io_btn_h,
        };
        let btn_export = Rect {
            x: btn_import.x - 8.0 - io_btn_w,
            y: io_btn_y,
            w: io_btn_w,
            h: io_btn_h,
        };
        self.zones.push(HitZone { id: ControlId::BtnExportConfig, rect: btn_export });
        self.zones.push(HitZone { id: ControlId::BtnImportConfig, rect: btn_import });
        draw_action_button(
            &self.dc,
            &mut self.svg,
            btn_export,
            IconKind::Folder,
            "导出配置",
            false,
            self.hovered == Some(ControlId::BtnExportConfig),
            theme,
            &self.fmt_btn,
        );
        draw_action_button(
            &self.dc,
            &mut self.svg,
            btn_import,
            IconKind::Reset,
            "导入配置",
            false,
            self.hovered == Some(ControlId::BtnImportConfig),
            theme,
            &self.fmt_btn,
        );
    }

    fn render_resource_widget_tab(
        &mut self,
        cx: f32,
        cw: f32,
        cfg: &AppConfig,
        theme: &Theme,
    ) {
        draw_text_s(
            &self.dc,
            "资源监控",
            &self.fmt_page_title,
            Rect {
                x: cx,
                y: 16.0,
                w: cw,
                h: 24.0,
            },
            theme.text_primary,
        );

        let clip_top = 48.0;
        let clip_bottom = SETTINGS_H_DIP - 10.0;
        unsafe {
            self.dc.PushAxisAlignedClip(
                &D2D_RECT_F {
                    left: cx - 2.0,
                    top: clip_top,
                    right: cx + cw + 2.0,
                    bottom: clip_bottom,
                },
                D2D1_ANTIALIAS_MODE_PER_PRIMITIVE,
            );
        }

        let row_h = 44.0;
        let card1 = Rect {
            x: cx,
            y: 50.0 - self.scroll_y,
            w: cw,
            h: if cfg.resource_widget_enabled { row_h * 5.0 } else { row_h },
        };
        draw_card(&self.dc, card1, theme);
        let top_rows = [
            (
                IconKind::Gauge,
                "开启资源监控",
                "在灵动岛上实时查看处理器、显卡和内存占用",
                ControlId::ToggleResourceWidget,
                ResetField::ResourceWidgetEnabled,
                cfg.resource_widget_enabled,
            ),
            (
                IconKind::Cpu,
                "显示 CPU 占用",
                "实时显示处理器总使用率",
                ControlId::ToggleResourceCpu,
                ResetField::ResourceShowCpu,
                cfg.resource_show_cpu,
            ),
            (
                IconKind::Gpu,
                "显示 GPU 占用",
                "实时显示显卡使用率",
                ControlId::ToggleResourceGpu,
                ResetField::ResourceShowGpu,
                cfg.resource_show_gpu,
            ),
        ];
        let visible_top_rows = if cfg.resource_widget_enabled { top_rows.len() } else { 1 };
        for (i, (icon, title, desc, control, reset, enabled)) in top_rows.into_iter().take(visible_top_rows).enumerate() {
            let row = Rect {
                y: card1.y + row_h * i as f32,
                h: row_h,
                ..card1
            };
            let show_expand_dd = i == 0 && cfg.resource_widget_enabled && cfg.widget_expand_enabled;
            draw_setting_row_header(
                &self.dc,
                &mut self.svg,
                row,
                icon,
                title,
                desc,
                theme,
                &self.fmt_row_title,
                &self.fmt_row_sub,
                if show_expand_dd { 174.0 } else { 88.0 },
            );
            let toggle = Rect {
                x: row.x + row.w - 78.0,
                y: row.y + (row_h - 20.0) * 0.5,
                w: 38.0,
                h: 20.0,
            };
            if show_expand_dd {
                let w = self.dropdown_width(DropdownKind::ResourceExpandMode, 140.0);
                let dd_exp = Rect { x: toggle.x - 8.0 - w, y: row.y + (row_h - 24.0) * 0.5, w, h: 24.0 };
                self.draw_inline_dropdown(dd_exp, DropdownKind::ResourceExpandMode, cfg.resource_expand_mode.label_zh(), Some((clip_top, clip_bottom)), theme);
            }
            if toggle.y + toggle.h > clip_top && toggle.y < clip_bottom {
                self.zones.push(HitZone {
                    id: control,
                    rect: toggle,
                });
            }
            draw_toggle(
                &self.dc,
                toggle,
                enabled,
                self.hovered == Some(control),
                theme,
            );
            self.push_reset_btn_clipped(row, reset, cfg, theme, clip_top);
        }

        if !cfg.resource_widget_enabled {
            self.max_scroll_y = 0.0;
            self.scroll_y = 0.0;
            unsafe {
                self.dc.PopAxisAlignedClip();
            }
            return;
        }

        let gpu_row = Rect {
            y: card1.y + row_h * 3.0,
            h: row_h,
            ..card1
        };
        let (gpu_label, gpu_missing) = resolve_dynamic_choice_label(
            &self.gpu_choices,
            &cfg.resource_gpu_id,
            crate::widgets::GPU_AUTO_LABEL,
            "原显卡不可用",
        );
        let gpu_sub: Cow<'static, str> = if gpu_missing {
            Cow::Borrowed("原选显卡不可用，已自动切回主力显卡")
        } else if cfg.resource_gpu_id.is_empty() {
            if let Some((_, default_name)) = self.gpu_choices.get(1) {
                if crate::i18n::is_english() {
                    Cow::Owned(format!("Auto-selected: {}", default_name))
                } else {
                    Cow::Owned(format!("当前自动选中：{}", default_name))
                }
            } else {
                Cow::Borrowed("默认自动监控主力显卡，也可手动切换")
            }
        } else {
            Cow::Borrowed("已手动指定监控显卡，点击右侧重置可恢复自动")
        };
        self.draw_dropdown_row(
            gpu_row, IconKind::Gpu, "监控显卡", &gpu_sub,
            DropdownKind::ResourceGpu, &gpu_label,
            Some(ResetField::ResourceGpu), Some((clip_top, clip_bottom)), cfg, theme,
        );

        let ram_row = Rect {
            y: card1.y + row_h * 4.0,
            h: row_h,
            ..card1
        };
        draw_setting_row_header(
            &self.dc,
            &mut self.svg,
            ram_row,
            IconKind::Memory,
            "显示内存占用",
            "实时显示系统内存使用率",
            theme,
            &self.fmt_row_title,
            &self.fmt_row_sub,
            88.0,
        );
        let ram_toggle = Rect {
            x: ram_row.x + ram_row.w - 78.0,
            y: ram_row.y + (row_h - 20.0) * 0.5,
            w: 38.0,
            h: 20.0,
        };
        if ram_toggle.y + ram_toggle.h > clip_top && ram_toggle.y < clip_bottom {
            self.zones.push(HitZone {
                id: ControlId::ToggleResourceRam,
                rect: ram_toggle,
            });
        }
        draw_toggle(
            &self.dc,
            ram_toggle,
            cfg.resource_show_ram,
            self.hovered == Some(ControlId::ToggleResourceRam),
            theme,
        );
        self.push_reset_btn_clipped(ram_row, ResetField::ResourceShowRam, cfg, theme, clip_top);

        let style_card = Rect {
            x: cx,
            y: card1.y + card1.h + 10.0,
            w: cw,
            h: 186.0,
        };
        draw_card(&self.dc, style_card, theme);
        let style_hdr = Rect {
            x: style_card.x,
            y: style_card.y,
            w: style_card.w,
            h: 38.0,
        };
        draw_setting_row_header(
            &self.dc,
            &mut self.svg,
            style_hdr,
            IconKind::Style,
            "灵动岛显示样式",
            "选择收起时在灵动岛上的展示样式",
            theme,
            &self.fmt_row_title,
            &self.fmt_row_sub,
            48.0,
        );
        self.push_reset_btn_clipped(style_hdr, ResetField::ResourceStyle, cfg, theme, clip_top);

        let pad_x = 12.0;
        let gap = 7.0;
        let tile_w = (style_card.w - pad_x * 2.0 - gap) * 0.5;
        let tile_h = 40.0;
        let grid_y = style_card.y + 42.0;
        for (idx, style) in ResourceWidgetStyle::ALL.iter().enumerate() {
            let tr = Rect {
                x: style_card.x + pad_x + ((idx % 2) as f32) * (tile_w + gap),
                y: grid_y + ((idx / 2) as f32) * (tile_h + gap),
                w: tile_w,
                h: tile_h,
            };
            self.draw_style_tile(tr, ControlId::SelectResourceStyle(*style), style.label_zh(), style.subtitle_zh(), cfg.resource_style == *style, Some((clip_top, clip_bottom)), theme);
        }

        let exp_card = Rect {
            x: cx,
            y: style_card.y + style_card.h + 10.0,
            w: cw,
            h: 46.0,
        };
        draw_card(&self.dc, exp_card, theme);
        self.draw_dropdown_row(
            exp_card, IconKind::Layout, "展开态卡片布局", "选择展开后详细硬件面板的排版样式",
            DropdownKind::ResourceExpandedStyle, cfg.resource_expanded_style.label_zh(),
            Some(ResetField::ResourceExpandedStyle), Some((clip_top, clip_bottom)), cfg, theme,
        );

        let order_y = exp_card.y + exp_card.h + 10.0;
        self.render_widget_order_card(
            cx,
            order_y,
            cw,
            WidgetKind::Resource,
            cfg,
            theme,
        );
        let total_bottom = order_y + 48.0 + self.scroll_y;
        self.max_scroll_y = (total_bottom - (SETTINGS_H_DIP - 20.0)).max(0.0);
        self.scroll_y = self.scroll_y.clamp(0.0, self.max_scroll_y);

        unsafe {
            self.dc.PopAxisAlignedClip();
        }

        let view_h = clip_bottom - clip_top;
        self.draw_scrollbar_thumb(clip_top, view_h, (total_bottom - clip_top).max(view_h), theme);
    }

    fn render_network_widget_tab(
        &mut self,
        cx: f32,
        cw: f32,
        cfg: &AppConfig,
        theme: &Theme,
    ) {
        draw_text_s(
            &self.dc,
            "网络监控",
            &self.fmt_page_title,
            Rect {
                x: cx,
                y: 16.0,
                w: cw,
                h: 24.0,
            },
            theme.text_primary,
        );

        let row_h = 46.0;
        let card1 = Rect {
            x: cx,
            y: 52.0,
            w: cw,
            h: if cfg.network_widget_enabled { row_h * 3.0 } else { row_h },
        };
        draw_card(&self.dc, card1, theme);
        let rows = [
            (
                IconKind::Network,
                "开启网络监控",
                "在灵动岛上实时查看当前网速",
                ControlId::ToggleNetworkWidget,
                ResetField::NetworkWidgetEnabled,
                cfg.network_widget_enabled,
            ),
            (
                IconKind::Download,
                "显示下载速度",
                "实时显示当前网络的下载速度",
                ControlId::ToggleNetworkDownload,
                ResetField::NetworkShowDownload,
                cfg.network_show_download,
            ),
            (
                IconKind::Upload,
                "显示上传速度",
                "实时显示当前网络的上传速度",
                ControlId::ToggleNetworkUpload,
                ResetField::NetworkShowUpload,
                cfg.network_show_upload,
            ),
        ];
        let visible_rows = if cfg.network_widget_enabled { rows.len() } else { 1 };
        for (i, (icon, title, desc, control, reset, enabled)) in rows.into_iter().take(visible_rows).enumerate() {
            let row = Rect {
                y: card1.y + row_h * i as f32,
                h: row_h,
                ..card1
            };
            let show_expand_dd = i == 0 && cfg.network_widget_enabled && cfg.widget_expand_enabled;
            draw_setting_row_header(
                &self.dc,
                &mut self.svg,
                row,
                icon,
                title,
                desc,
                theme,
                &self.fmt_row_title,
                &self.fmt_row_sub,
                if show_expand_dd { 174.0 } else { 88.0 },
            );
            let toggle = Rect {
                x: row.x + row.w - 78.0,
                y: row.y + (row_h - 20.0) * 0.5,
                w: 38.0,
                h: 20.0,
            };
            if show_expand_dd {
                let w = self.dropdown_width(DropdownKind::NetworkExpandMode, 140.0);
                let dd_exp = Rect { x: toggle.x - 8.0 - w, y: row.y + (row_h - 24.0) * 0.5, w, h: 24.0 };
                self.draw_inline_dropdown(dd_exp, DropdownKind::NetworkExpandMode, cfg.network_expand_mode.label_zh(), None, theme);
            }
            self.zones.push(HitZone {
                id: control,
                rect: toggle,
            });
            draw_toggle(
                &self.dc,
                toggle,
                enabled,
                self.hovered == Some(control),
                theme,
            );
            self.push_reset_btn(row, reset, cfg, theme);
        }

        if !cfg.network_widget_enabled {
            return;
        }

        let style_card = Rect {
            x: cx,
            y: card1.y + card1.h + 12.0,
            w: cw,
            h: 146.0,
        };
        draw_card(&self.dc, style_card, theme);
        let style_hdr = Rect {
            x: style_card.x,
            y: style_card.y,
            w: style_card.w,
            h: 40.0,
        };
        draw_setting_row_header(
            &self.dc,
            &mut self.svg,
            style_hdr,
            IconKind::Style,
            "灵动岛显示样式",
            "选择收起时网速的展示样式",
            theme,
            &self.fmt_row_title,
            &self.fmt_row_sub,
            48.0,
        );
        self.push_reset_btn(style_hdr, ResetField::NetworkStyle, cfg, theme);

        let pad_x = 12.0;
        let gap = 8.0;
        let tile_w = (style_card.w - pad_x * 2.0 - gap) * 0.5;
        let tile_h = 42.0;
        let grid_y = style_card.y + 46.0;
        for (idx, style) in NetworkWidgetStyle::ALL.iter().enumerate() {
            let tr = Rect {
                x: style_card.x + pad_x + ((idx % 2) as f32) * (tile_w + gap),
                y: grid_y + ((idx / 2) as f32) * (tile_h + gap),
                w: tile_w,
                h: tile_h,
            };
            self.draw_style_tile(tr, ControlId::SelectNetworkStyle(*style), style.label_zh(), style.subtitle_zh(), cfg.network_style == *style, None, theme);
        }

        let exp_card = Rect {
            x: cx,
            y: style_card.y + style_card.h + 12.0,
            w: cw,
            h: 46.0,
        };
        draw_card(&self.dc, exp_card, theme);
        self.draw_dropdown_row(
            exp_card, IconKind::Layout, "展开态卡片布局", "选择展开后流量详情面板的排版样式",
            DropdownKind::NetworkExpandedStyle, cfg.network_expanded_style.label_zh(),
            Some(ResetField::NetworkExpandedStyle), None, cfg, theme,
        );

        self.render_widget_order_card(
            cx,
            exp_card.y + exp_card.h + 12.0,
            cw,
            WidgetKind::Network,
            cfg,
            theme,
        );
    }

    pub fn poll_city_search(&mut self, cfg: &mut AppConfig) -> (bool, bool) {
        let mut ui_changed = false;
        let mut cfg_changed = false;

        if let Some(res) = self.browser_ext_slot.lock().ok().and_then(|mut g| g.take()) {
            self.browser_ext_pending = false;
            self.sync_telemetry_timer();
            ui_changed = true;
            match res {
                Ok(outcome) => {
                    logger::info(
                        "SETTINGS",
                        &format!(
                            "Browser extension prepared at {} (browser={}, clipboard={}, opened={}, folder={})",
                            outcome.dir_path,
                            outcome.browser_name,
                            outcome.clipboard_copied,
                            outcome.browser_opened,
                            outcome.folder_opened
                        ),
                    );
                    self.browser_ext_status = browser_extension_install_status(
                        outcome.browser_opened,
                        outcome.clipboard_copied,
                    )
                    .to_string();
                }
                Err(err) => {
                    logger::warn("SETTINGS", &format!("Browser extension install failed: {err}"));
                    self.browser_ext_status = format!("{}{err}", crate::i18n::tr("扩展安装失败："));
                }
            }
        }

        if self.active_tab == SettingsTab::Media && cfg.browser_bridge_enabled {
            let connected = crate::lyrics::is_browser_bridge_connected();
            if connected != self.last_bridge_connected {
                self.last_bridge_connected = connected;
                ui_changed = true;
            }
        }

        if let Some((is_export, pick_res)) = self
            .config_io_slot
            .lock()
            .ok()
            .and_then(|mut g| g.take())
        {
            self.config_io_pending = false;
            self.sync_telemetry_timer();
            ui_changed = true;
            match pick_res {
                Ok(Some(path)) => {
                    let p = std::path::Path::new(&path);
                    if is_export {
                        match cfg.export_to_path(p) {
                            Ok(()) => {
                                logger::info("CONFIG", &format!("Exported config -> {path}"));
                                self.config_io_status = "已导出配置".to_string();
                            }
                            Err(e) => {
                                logger::warn("CONFIG", &format!("Export config failed ({path}): {e}"));
                                self.config_io_status = e;
                            }
                        }
                    } else {
                        match AppConfig::import_from_path(p) {
                            Ok(imported) => {
                                *cfg = imported;
                                cfg.save();
                                self.city_query_buf = cfg.weather_city_name.clone();
                                logger::info("CONFIG", &format!("Imported config <- {path}"));
                                self.config_io_status = "已导入配置".to_string();
                                cfg_changed = true;
                            }
                            Err(e) => {
                                logger::warn("CONFIG", &format!("Import config failed ({path}): {e}"));
                                self.config_io_status = e;
                            }
                        }
                    }
                }
                Ok(None) => {}
                Err(e) => {
                    self.config_io_status = e;
                }
            }
        }

        if let Some(pick_res) = self.alarm_audio_pick_slot.lock().ok().and_then(|mut g| g.take()) {
            self.alarm_audio_pick_pending = false;
            ui_changed = true;
            match pick_res {
                Ok(Some(path)) => {
                    cfg.clock_alarm_custom_path = path;
                    cfg.clock_alarm_ringtone = crate::clock::AlarmRingtone::Custom;
                    cfg.save();
                    cfg_changed = true;
                    self.alarm_audio_pick_status.clear();
                    self.try_preview_alarm_sound(cfg);
                }
                Ok(None) => self.alarm_audio_pick_status.clear(),
                Err(err) => self.alarm_audio_pick_status = err,
            }
            self.sync_telemetry_timer();
        }

        let result = self
            .city_search_slot
            .lock()
            .ok()
            .and_then(|mut g| g.take());
        let Some(res) = result else {
            return (ui_changed, cfg_changed);
        };
        self.city_search_pending = false;
        self.sync_telemetry_timer();
        if let Some(err) = res.error {
            self.city_candidates.clear();
            cfg.weather_auto_location = true;
            cfg.save();
            cfg_changed = true;
            self.city_search_status = format!("{}，已自动切回按网络定位", err);
        } else if res.candidates.is_empty() {
            self.city_candidates.clear();
            cfg.weather_auto_location = true;
            cfg.save();
            cfg_changed = true;
            self.city_search_status = if crate::i18n::is_english() {
                format!("\"{}\" not found, reverted to auto location", res.query)
            } else {
                format!("未找到“{}”，已自动切回按网络定位", res.query)
            };
        } else {
            self.city_search_status = if crate::i18n::is_english() {
                format!("Found {} cities, click to select", res.candidates.len())
            } else {
                format!("找到 {} 个匹配城市，请点击选择", res.candidates.len())
            };
            self.city_candidates = res.candidates;
        }
        (true, cfg_changed)
    }

    fn trigger_city_search(&mut self, cfg: &AppConfig) {
        self.city_search_pending = true;
        self.city_candidates.clear();
        self.city_search_status = "正在检索匹配城市…".to_string();
        self.sync_telemetry_timer();
        crate::weather::spawn_city_search(
            self.city_query_buf.clone(),
            cfg.clone(),
            std::sync::Arc::clone(&self.city_search_slot),
        );
    }

    pub fn on_char(&mut self, ch: char, cfg: &mut AppConfig) -> (bool, bool) {
        if self.search_focused {
            if (ch.is_alphanumeric() || ch == ' ') && self.search_text.chars().count() < 96 {
                self.search_text.push(ch);
                self.scroll_y = 0.0;
                return (true, false);
            }
            return (false, false);
        }
        let Some(field) = self.focused_input else {
            return (false, false);
        };
        if is_disallowed_single_line_char(ch) {
            return (false, false);
        }
        self.last_activity_at = Instant::now();
        let mut s = [0u8; 4];
        let ins = ch.encode_utf8(&mut s);
        self.apply_input_insert(field, ins, cfg)
    }

    pub fn is_recording_hotkey(&self) -> bool {
        self.recording_hotkey.is_some()
    }

    pub fn set_hotkey_conflicts(&mut self, visible: bool, expand: bool) {
        self.hotkey_conflict_visible = visible;
        self.hotkey_conflict_expand = expand;
    }

    pub fn on_keydown(
        &mut self,
        vk: u32,
        ctrl: bool,
        alt: bool,
        shift: bool,
        win: bool,
        cfg: &mut AppConfig,
    ) -> (bool, bool) {
        if let Some(slot) = self.recording_hotkey {
            if vk == 0x1B {
                self.recording_hotkey = None;
                return (true, false);
            }
            if (vk == 0x08 || vk == 0x2E) && !ctrl && !alt && !shift && !win {
                match slot {
                    HotkeySlot::ToggleVisible => cfg.hotkey_toggle_visible.clear(),
                    HotkeySlot::ToggleExpand => cfg.hotkey_toggle_expand.clear(),
                }
                self.recording_hotkey = None;
                return (true, true);
            }
            if crate::hotkey::is_modifier_vk(vk) {
                return (false, false);
            }
            if let Some(spec) = crate::hotkey::HotkeySpec::from_input(ctrl, alt, shift, win, vk) {
                let canon = spec.format_canonical();
                match slot {
                    HotkeySlot::ToggleVisible => {
                        if cfg.hotkey_toggle_expand == canon {
                            cfg.hotkey_toggle_expand.clear();
                        }
                        cfg.hotkey_toggle_visible = canon;
                    }
                    HotkeySlot::ToggleExpand => {
                        if cfg.hotkey_toggle_visible == canon {
                            cfg.hotkey_toggle_visible.clear();
                        }
                        cfg.hotkey_toggle_expand = canon;
                    }
                }
                self.recording_hotkey = None;
                return (true, true);
            }
            return (false, false);
        }
        if self.search_focused {
            match vk {
                0x08 => { self.search_text.pop(); }
                0x1B => { self.search_text.clear(); self.search_focused = false; }
                0x56 if ctrl => {
                    if let Some(text) = read_clipboard_unicode() {
                        self.search_text = search::normalize(&format!("{}{}", self.search_text, text));
                    }
                }
                _ => return (false, false),
            }
            self.scroll_y = 0.0;
            return (true, false);
        }
        if vk == 0x1B && self.cancel_sidebar_drag(cfg) { return (true, false); }
        let Some(field) = self.focused_input else {
            return (false, false);
        };
        self.last_activity_at = Instant::now();
        match vk {
            0x25 => {
                let text = self.input_text_clone(field, cfg);
                let len = text.chars().count();
                let (sel_s, sel_e) = text_selection_range(self.input_caret, self.input_anchor, len);
                let target = if !shift && sel_s < sel_e {
                    sel_s
                } else {
                    self.input_caret.min(len).saturating_sub(1)
                };
                text_move_caret(len, &mut self.input_caret, &mut self.input_anchor, target, shift);
                (true, false)
            }
            0x27 => {
                let text = self.input_text_clone(field, cfg);
                let len = text.chars().count();
                let (sel_s, sel_e) = text_selection_range(self.input_caret, self.input_anchor, len);
                let target = if !shift && sel_s < sel_e {
                    sel_e
                } else {
                    (self.input_caret.min(len) + 1).min(len)
                };
                text_move_caret(len, &mut self.input_caret, &mut self.input_anchor, target, shift);
                (true, false)
            }
            0x24 => {
                let len = self.input_text_clone(field, cfg).chars().count();
                text_move_caret(len, &mut self.input_caret, &mut self.input_anchor, 0, shift);
                (true, false)
            }
            0x23 => {
                let len = self.input_text_clone(field, cfg).chars().count();
                text_move_caret(len, &mut self.input_caret, &mut self.input_anchor, len, shift);
                (true, false)
            }
            0x41 if ctrl => {
                let len = self.input_text_clone(field, cfg).chars().count();
                self.input_anchor = 0;
                self.input_caret = len;
                (true, false)
            }
            0x43 if ctrl => {
                let text = self.input_text_clone(field, cfg);
                let sel = text_selected_slice(&text, self.input_caret, self.input_anchor);
                let to_copy = if sel.is_empty() { text.as_str() } else { sel };
                if !to_copy.is_empty() {
                    write_clipboard_unicode(to_copy);
                }
                (false, false)
            }
            0x58 if ctrl => {
                let text = self.input_text_clone(field, cfg);
                let sel = text_selected_slice(&text, self.input_caret, self.input_anchor);
                if sel.is_empty() {
                    if !text.is_empty() {
                        write_clipboard_unicode(&text);
                        self.input_anchor = 0;
                        self.input_caret = text.chars().count();
                        return self.apply_input_backspace(field, cfg);
                    }
                    return (false, false);
                }
                write_clipboard_unicode(sel);
                self.apply_input_backspace(field, cfg)
            }
            0x08 => self.apply_input_backspace(field, cfg),
            0x2E => self.apply_input_delete_forward(field, cfg),
            0x0D => {
                if field == WeatherInputField::CityQuery {
                    self.trigger_city_search(cfg);
                    (true, false)
                } else if field == WeatherInputField::ClockCityQuery {
                    self.focused_input = None;
                    (true, false)
                } else if matches!(
                    field,
                    WeatherInputField::CalendarTitle
                        | WeatherInputField::CalendarDate
                        | WeatherInputField::CalendarTime
                        | WeatherInputField::CalendarEndTime
                ) {
                    let saved = self.commit_calendar_composer(cfg);
                    if saved {
                        cfg.save();
                    }
                    (true, saved)
                } else {
                    self.focused_input = None;
                    cfg.save();
                    (true, true)
                }
            }
            0x1B => {
                self.focused_input = None;
                (true, false)
            }
            0x56 if ctrl => {
                if let Some(clip) = read_clipboard_unicode() {
                    let trim_and_collapse_url = matches!(
                        field,
                        WeatherInputField::CalendarIcsUrl
                            | WeatherInputField::QWeatherHost
                            | WeatherInputField::QWeatherKey
                            | WeatherInputField::OwmKey
                    );
                    let clean = sanitize_paste_text(&clip, trim_and_collapse_url);
                    if !clean.is_empty() {
                        return self.apply_input_insert(field, &clean, cfg);
                    }
                }
                (false, false)
            }
            _ => (false, false),
        }
    }

    fn cal_duration_index(&self) -> usize {
        let st_s = self.cal_time_buf.trim();
        let ed_s = self.cal_end_time_buf.trim();
        if st_s.is_empty() {
            return 5; // 全天
        }
        if ed_s.is_empty() {
            return 0; // 单点提醒
        }
        if let (Some(st), Some(ed)) = (crate::calendar::parse_hm(st_s), crate::calendar::parse_hm(ed_s)) {
            if ed > st {
                return match ed - st {
                    15 => 1,
                    30 => 2,
                    60 => 3,
                    120 => 4,
                    _ => usize::MAX,
                };
            }
        }
        usize::MAX
    }

    fn cal_duration_label(&self) -> &'static str {
        match self.cal_duration_index() {
            0 => "单点提醒",
            1 => "15 分钟",
            2 => "30 分钟",
            3 => "1 小时",
            4 => "2 小时",
            5 => "全天",
            _ => "自定义时长",
        }
    }

    fn apply_calendar_duration_preset(&mut self, idx: usize) {
        self.cal_form_hint.clear();
        if idx == 5 {
            self.cal_time_buf.clear();
            self.cal_end_time_buf.clear();
            return;
        }
        let start_min = crate::calendar::parse_hm(self.cal_time_buf.trim()).unwrap_or_else(|| {
            let (_, _, _, now_min) = crate::calendar::local_now();
            self.cal_time_buf = format!("{:02}:{:02}", now_min / 60, now_min % 60);
            now_min
        });
        let dur = match idx {
            1 => Some(15u16),
            2 => Some(30),
            3 => Some(60),
            4 => Some(120),
            _ => None,
        };
        if let Some(d) = dur {
            let end_min = (start_min + d).min(23 * 60 + 59);
            self.cal_end_time_buf = format!("{:02}:{:02}", end_min / 60, end_min % 60);
        } else {
            self.cal_end_time_buf.clear();
        }
    }

    fn commit_calendar_composer(&mut self, cfg: &mut AppConfig) -> bool {
        let title = self.cal_title_buf.trim().to_string();
        let date = self.cal_date_buf.trim().to_string();
        let time = self.cal_time_buf.trim().to_string();
        let end_time = self.cal_end_time_buf.trim().to_string();
        if title.is_empty() {
            self.cal_form_hint = "请填写日程标题".to_string();
            return false;
        }
        if crate::calendar::parse_ymd(&date).is_none() {
            self.cal_form_hint = "日期格式应为 YYYY-MM-DD".to_string();
            return false;
        }
        let start_min = if time.is_empty() {
            None
        } else {
            match crate::calendar::parse_hm(&time) {
                Some(m) => Some(m),
                None => {
                    self.cal_form_hint = "开始时间格式应为 HH:MM，留空表示全天".to_string();
                    return false;
                }
            }
        };
        if !end_time.is_empty() {
            let Some(st) = start_min else {
                self.cal_form_hint = "填写结束时间前请先填写开始时间".to_string();
                return false;
            };
            match crate::calendar::parse_hm(&end_time) {
                Some(ed) if ed > st => {}
                Some(_) => {
                    self.cal_form_hint = "结束时间必须晚于开始时间".to_string();
                    return false;
                }
                None => {
                    self.cal_form_hint = "结束时间格式应为 HH:MM".to_string();
                    return false;
                }
            }
        }
        if let Some(edit_id) = self.cal_editing_id {
            if let Some(existing) = cfg.calendar_schedules.iter_mut().find(|s| s.id == edit_id) {
                existing.title = title;
                existing.date = date;
                existing.time = time;
                existing.end_time = end_time;
                existing.repeat = self.cal_repeat_draft;
            }
        } else {
            let next_id = cfg
                .calendar_schedules
                .iter()
                .map(|s| s.id)
                .max()
                .unwrap_or(0)
                + 1;
            cfg.calendar_schedules.push(LocalScheduleItem {
                id: next_id,
                title,
                date,
                time,
                end_time,
                repeat: self.cal_repeat_draft,
                done_dates: Vec::new(),
            });
        }
        self.cal_editing_id = None;
        self.cal_title_buf.clear();
        self.cal_time_buf.clear();
        self.cal_end_time_buf.clear();
        self.cal_repeat_draft = ScheduleRepeat::Once;
        self.cal_form_hint.clear();
        self.cal_composer_open = false;
        self.focused_input = None;
        true
    }

    fn input_text_clone(&self, field: WeatherInputField, cfg: &AppConfig) -> String {
        match field {
            WeatherInputField::CityQuery => self.city_query_buf.clone(),
            WeatherInputField::QWeatherHost => cfg.weather_qweather_host.clone(),
            WeatherInputField::QWeatherKey => cfg.weather_qweather_key.clone(),
            WeatherInputField::OwmKey => cfg.weather_owm_key.clone(),
            WeatherInputField::CalendarIcsUrl => cfg.calendar_ics_url.clone(),
            WeatherInputField::CalendarTitle => self.cal_title_buf.clone(),
            WeatherInputField::CalendarDate => self.cal_date_buf.clone(),
            WeatherInputField::CalendarTime => self.cal_time_buf.clone(),
            WeatherInputField::CalendarEndTime => self.cal_end_time_buf.clone(),
            WeatherInputField::GameModeProcesses => cfg.game_mode_processes.clone(),
            WeatherInputField::ClockCityQuery => self.clock_city_query_buf.clone(),
        }
    }

    fn input_field_limits(field: WeatherInputField) -> (usize, bool) {
        match field {
            WeatherInputField::CityQuery => (32, false),
            WeatherInputField::QWeatherHost => (96, true),
            WeatherInputField::QWeatherKey => (128, true),
            WeatherInputField::OwmKey => (128, true),
            WeatherInputField::CalendarIcsUrl => (2048, true),
            WeatherInputField::CalendarTitle => (40, false),
            WeatherInputField::CalendarDate => (10, false),
            WeatherInputField::CalendarTime | WeatherInputField::CalendarEndTime => (5, false),
            WeatherInputField::GameModeProcesses => (512, true),
            WeatherInputField::ClockCityQuery => (32, false),
        }
    }

    fn input_char_allowed(field: WeatherInputField, ch: char) -> bool {
        if is_disallowed_single_line_char(ch) {
            return false;
        }
        match field {
            WeatherInputField::CalendarDate => ch.is_ascii_digit() || ch == '-',
            WeatherInputField::CalendarTime | WeatherInputField::CalendarEndTime => {
                ch.is_ascii_digit() || ch == ':'
            }
            _ => true,
        }
    }

    fn mutate_input_buf<F>(
        &mut self,
        field: WeatherInputField,
        cfg: &mut AppConfig,
        f: F,
    ) -> (bool, bool)
    where
        F: FnOnce(&mut String, &mut usize, &mut usize) -> bool,
    {
        let (_, save_cfg) = Self::input_field_limits(field);
        let mut caret = self.input_caret;
        let mut anchor = self.input_anchor;
        let changed = match field {
            WeatherInputField::CityQuery => f(&mut self.city_query_buf, &mut caret, &mut anchor),
            WeatherInputField::QWeatherHost => f(&mut cfg.weather_qweather_host, &mut caret, &mut anchor),
            WeatherInputField::QWeatherKey => f(&mut cfg.weather_qweather_key, &mut caret, &mut anchor),
            WeatherInputField::OwmKey => f(&mut cfg.weather_owm_key, &mut caret, &mut anchor),
            WeatherInputField::CalendarIcsUrl => f(&mut cfg.calendar_ics_url, &mut caret, &mut anchor),
            WeatherInputField::CalendarTitle => f(&mut self.cal_title_buf, &mut caret, &mut anchor),
            WeatherInputField::CalendarDate => f(&mut self.cal_date_buf, &mut caret, &mut anchor),
            WeatherInputField::CalendarTime => f(&mut self.cal_time_buf, &mut caret, &mut anchor),
            WeatherInputField::CalendarEndTime => f(&mut self.cal_end_time_buf, &mut caret, &mut anchor),
            WeatherInputField::GameModeProcesses => f(&mut cfg.game_mode_processes, &mut caret, &mut anchor),
            WeatherInputField::ClockCityQuery => {
                let c = f(&mut self.clock_city_query_buf, &mut caret, &mut anchor);
                if c { self.clock_city_scroll = 0; }
                c
            }
        };
        self.input_caret = caret;
        self.input_anchor = anchor;
        if changed && save_cfg {
            cfg.save();
            (true, true)
        } else {
            (changed, false)
        }
    }

    fn apply_input_insert(
        &mut self,
        field: WeatherInputField,
        insert: &str,
        cfg: &mut AppConfig,
    ) -> (bool, bool) {
        let (max_chars, _) = Self::input_field_limits(field);
        self.mutate_input_buf(field, cfg, |buf, caret, anchor| {
            text_insert_str(buf, caret, anchor, insert, max_chars, |c| {
                Self::input_char_allowed(field, c)
            })
        })
    }

    fn apply_input_backspace(
        &mut self,
        field: WeatherInputField,
        cfg: &mut AppConfig,
    ) -> (bool, bool) {
        self.mutate_input_buf(field, cfg, text_backspace)
    }

    fn apply_input_delete_forward(
        &mut self,
        field: WeatherInputField,
        cfg: &mut AppConfig,
    ) -> (bool, bool) {
        self.mutate_input_buf(field, cfg, text_delete_forward)
    }

    const INPUT_LAYOUT_MAX_W: f32 = 32768.0;

    fn create_input_text_layout(
        &self,
        text: &str,
        height: f32,
    ) -> Option<windows::Win32::Graphics::DirectWrite::IDWriteTextLayout> {
        crate::gfx::with_utf16(text, |wide| unsafe {
            self.dwrite_factory
                .CreateTextLayout(wide, &self.fmt_input, Self::INPUT_LAYOUT_MAX_W, height)
                .ok()
        })
    }

    fn layout_caret_x(
        layout: &windows::Win32::Graphics::DirectWrite::IDWriteTextLayout,
        text: &str,
        char_idx: usize,
    ) -> f32 {
        if text.is_empty() || char_idx == 0 {
            return 0.0;
        }
        let utf16_pos: u32 = text
            .chars()
            .take(char_idx)
            .map(|c| c.len_utf16() as u32)
            .sum();
        let mut px = 0.0f32;
        let mut py = 0.0f32;
        let mut metrics =
            windows::Win32::Graphics::DirectWrite::DWRITE_HIT_TEST_METRICS::default();
        if unsafe {
            layout.HitTestTextPosition(utf16_pos, false, &mut px, &mut py, &mut metrics)
        }
        .is_ok()
        {
            px.max(0.0)
        } else {
            0.0
        }
    }

    fn caret_x_for_index(&self, text: &str, char_idx: usize) -> f32 {
        if text.is_empty() || char_idx == 0 {
            return 0.0;
        }
        let Some(layout) = self.create_input_text_layout(text, 26.0) else {
            return 0.0;
        };
        Self::layout_caret_x(&layout, text, char_idx)
    }

    fn hit_test_input_x(&self, text: &str, local_x: f32) -> usize {
        if text.is_empty() || local_x <= 0.0 {
            return 0;
        }
        let Some(layout) = self.create_input_text_layout(text, 26.0) else {
            return text.chars().count();
        };
        let mut is_trailing = windows::Win32::Foundation::BOOL(0);
        let mut is_inside = windows::Win32::Foundation::BOOL(0);
        let mut metrics =
            windows::Win32::Graphics::DirectWrite::DWRITE_HIT_TEST_METRICS::default();
        if unsafe {
            layout.HitTestPoint(local_x, 12.0, &mut is_trailing, &mut is_inside, &mut metrics)
        }
        .is_err()
        {
            return text.chars().count();
        }
        let target_u16 = metrics.textPosition as usize + usize::from(is_trailing.as_bool());
        let mut u16_acc = 0usize;
        for (ci, ch) in text.chars().enumerate() {
            if u16_acc >= target_u16 {
                return ci;
            }
            u16_acc += ch.len_utf16();
        }
        text.chars().count()
    }

    fn compute_input_scroll_x(&self, text: &str, caret: usize, inner_w: f32) -> f32 {
        scroll_x_for_caret(self.caret_x_for_index(text, caret), inner_w)
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_editable_input_box(
        &mut self,
        box_r: Rect,
        field: WeatherInputField,
        val: &str,
        placeholder: &str,
        mask: bool,
        clip_top: f32,
        theme: &Theme,
        unfocused_bg: D2D1_COLOR_F,
    ) {
        let id = ControlId::InputWeather(field);
        let clip_bottom = if clip_top > 0.0 { SETTINGS_H_DIP - 10.0 } else { SETTINGS_H_DIP };
        if let Some(cr) = clip_rect_y(box_r, clip_top, clip_bottom) {
            self.zones.push(HitZone { id, rect: cr });
        }
        let focused = self.focused_input == Some(field);
        let hovered = self.hovered == Some(id);
        fill_rr(
            &self.dc,
            box_r,
            6.0,
            if focused {
                theme.active_bg
            } else if hovered {
                theme.hover_bg
            } else {
                unfocused_bg
            },
        );

        let inner_r = Rect {
            x: box_r.x + 8.0,
            y: box_r.y,
            w: (box_r.w - 16.0).max(16.0),
            h: box_r.h,
        };
        unsafe {
            self.dc
                .PushAxisAlignedClip(&inner_r.d2d(), D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
        }

        if !focused {
            if val.is_empty() {
                draw_text_s(
                    &self.dc,
                    placeholder,
                    &self.fmt_input,
                    inner_r,
                    theme.text_muted,
                );
            } else {
                let disp: std::borrow::Cow<'_, str> = if mask {
                    std::borrow::Cow::Owned(mask_secret_display(val))
                } else {
                    std::borrow::Cow::Borrowed(val)
                };
                // 未聚焦输入框跳过 i18n::tr 与搜索索引追踪，避免密码/URL 泄漏或误译
                draw_text_raw_s(
                    &self.dc,
                    &disp,
                    &self.fmt_input,
                    Rect { w: Self::INPUT_LAYOUT_MAX_W, ..inner_r },
                    theme.text_primary,
                );
            }
        } else {
            let caret_offset_x = if val.is_empty() {
                0.5
            } else {
                let char_len = val.chars().count();
                let caret = self.input_caret.min(char_len);
                let anchor = self.input_anchor.min(char_len);
                let (sel_s, sel_e) = text_selection_range(caret, anchor, char_len);
                let layout = self.create_input_text_layout(val, inner_r.h);
                let caret_raw_x = layout
                    .as_ref()
                    .map_or(0.0, |l| Self::layout_caret_x(l, val, caret));
                let scroll_x = scroll_x_for_caret(caret_raw_x, inner_r.w);
                if sel_s < sel_e {
                    if let Some(l) = layout.as_ref() {
                        let x0 = Self::layout_caret_x(l, val, sel_s) - scroll_x;
                        let x1 = Self::layout_caret_x(l, val, sel_e) - scroll_x;
                        if x1 > x0 {
                            let sel_r = Rect {
                                x: inner_r.x + x0,
                                y: inner_r.y + (inner_r.h - 16.0) * 0.5,
                                w: (x1 - x0).max(2.0),
                                h: 16.0,
                            };
                            fill_rr(
                                &self.dc,
                                sel_r,
                                2.5,
                                rgba(theme.accent.r, theme.accent.g, theme.accent.b, 0.34),
                            );
                        }
                    }
                }
                if let Some(l) = layout.as_ref() {
                    draw_text_layout_s(
                        &self.dc,
                        l,
                        windows::Win32::Graphics::Direct2D::Common::D2D_POINT_2F {
                            x: inner_r.x - scroll_x,
                            y: inner_r.y,
                        },
                        inner_r,
                        theme.text_primary,
                    );
                } else {
                    draw_text_raw_s(
                        &self.dc,
                        val,
                        &self.fmt_input,
                        Rect {
                            x: inner_r.x - scroll_x,
                            y: inner_r.y,
                            w: Self::INPUT_LAYOUT_MAX_W,
                            h: inner_r.h,
                        },
                        theme.text_primary,
                    );
                }
                caret_raw_x - scroll_x
            };
            let caret_r = Rect {
                x: inner_r.x + caret_offset_x,
                y: inner_r.y + (inner_r.h - 15.0) * 0.5,
                w: 1.4,
                h: 15.0,
            };
            fill_rr(&self.dc, caret_r, 0.7, theme.text_primary);
            self.ime_anchor_dip = Some((caret_r.x, box_r.y + box_r.h + 2.0));
        }

        unsafe {
            self.dc.PopAxisAlignedClip();
        }
    }

    fn render_weather_widget_tab(
        &mut self,
        cx: f32,
        cw: f32,
        cfg: &AppConfig,
        theme: &Theme,
    ) {
        draw_text_s(
            &self.dc,
            "天气监控",
            &self.fmt_page_title,
            Rect {
                x: cx,
                y: 16.0,
                w: cw,
                h: 24.0,
            },
            theme.text_primary,
        );

        let clip_top = 48.0;
        unsafe {
            self.dc.PushAxisAlignedClip(
                &D2D_RECT_F {
                    left: cx - 2.0,
                    top: clip_top,
                    right: cx + cw + 2.0,
                    bottom: SETTINGS_H_DIP - 10.0,
                },
                windows::Win32::Graphics::Direct2D::D2D1_ANTIALIAS_MODE_PER_PRIMITIVE,
            );
        }

        let mut y = 52.0 - self.scroll_y;
        let row_h = 46.0;

        let extra_api_rows = match cfg.weather_provider {
            WeatherProvider::OpenMeteo => 0usize,
            WeatherProvider::QWeather => 2usize,
            WeatherProvider::OpenWeatherMap => 1usize,
        };
        let card1_h = if cfg.weather_widget_enabled {
            row_h * (2 + extra_api_rows) as f32
        } else {
            row_h
        };
        let card1 = Rect {
            x: cx,
            y,
            w: cw,
            h: card1_h,
        };
        draw_card(&self.dc, card1, theme);

        let r0 = Rect { h: row_h, ..card1 };
        let show_weather_expand_dd = cfg.weather_widget_enabled && cfg.widget_expand_enabled;
        draw_setting_row_header(
            &self.dc,
            &mut self.svg,
            r0,
            IconKind::Weather,
            "开启天气显示",
            "每 30 分钟自动更新一次实时天气与预报",
            theme,
            &self.fmt_row_title,
            &self.fmt_row_sub,
            if show_weather_expand_dd { 174.0 } else { 88.0 },
        );
        let toggle = Rect {
            x: r0.x + r0.w - 78.0,
            y: r0.y + (row_h - 20.0) * 0.5,
            w: 38.0,
            h: 20.0,
        };
        if show_weather_expand_dd {
            let w = self.dropdown_width(DropdownKind::WeatherExpandMode, 140.0);
            let dd_exp = Rect { x: toggle.x - 8.0 - w, y: r0.y + (row_h - 24.0) * 0.5, w, h: 24.0 };
            self.draw_inline_dropdown(dd_exp, DropdownKind::WeatherExpandMode, cfg.weather_expand_mode.label_zh(), Some((clip_top, SETTINGS_H_DIP)), theme);
        }
        if toggle.y + toggle.h > clip_top && toggle.y < SETTINGS_H_DIP {
            self.zones.push(HitZone {
                id: ControlId::ToggleWeatherWidget,
                rect: toggle,
            });
        }
        draw_toggle(
            &self.dc,
            toggle,
            cfg.weather_widget_enabled,
            self.hovered == Some(ControlId::ToggleWeatherWidget),
            theme,
        );
        self.push_reset_btn_clipped(r0, ResetField::WeatherWidgetEnabled, cfg, theme, clip_top);

        if !cfg.weather_widget_enabled {
            self.max_scroll_y = 0.0;
            self.scroll_y = 0.0;
            unsafe {
                self.dc.PopAxisAlignedClip();
            }
            return;
        }

        let r1 = Rect {
            y: card1.y + row_h,
            h: row_h,
            ..card1
        };
        self.draw_dropdown_row(
            r1, IconKind::Globe, "天气数据来源", "默认使用免费的 Open-Meteo，也可切换其他天气服务",
            DropdownKind::WeatherProvider, cfg.weather_provider.label_zh(),
            Some(ResetField::WeatherProvider), Some((clip_top, SETTINGS_H_DIP)), cfg, theme,
        );

        let mut api_row_y = card1.y + row_h * 2.0;
        if cfg.weather_provider == WeatherProvider::QWeather {
            self.draw_weather_input_row(
                Rect {
                    x: card1.x,
                    y: api_row_y,
                    w: card1.w,
                    h: row_h,
                },
                "和风 API Host",
                "填写和风天气控制台提供的专属域名",
                WeatherInputField::QWeatherHost,
                &cfg.weather_qweather_host,
                "输入 API Host…",
                false,
                clip_top,
                theme,
            );
            api_row_y += row_h;
            self.draw_weather_input_row(
                Rect {
                    x: card1.x,
                    y: api_row_y,
                    w: card1.w,
                    h: row_h,
                },
                "和风 API Key",
                "点击输入框粘贴密钥后按回车保存",
                WeatherInputField::QWeatherKey,
                &cfg.weather_qweather_key,
                "输入和风 API Key…",
                true,
                clip_top,
                theme,
            );
        } else if cfg.weather_provider == WeatherProvider::OpenWeatherMap {
            self.draw_weather_input_row(
                Rect {
                    x: card1.x,
                    y: api_row_y,
                    w: card1.w,
                    h: row_h,
                },
                "OpenWeatherMap Key",
                "填写个人密钥后按回车保存",
                WeatherInputField::OwmKey,
                &cfg.weather_owm_key,
                "输入 OpenWeatherMap API Key…",
                true,
                clip_top,
                theme,
            );
        }

        y += card1_h + 10.0;

        let show_manual = !cfg.weather_auto_location;
        let cand_rows = if show_manual {
            self.city_candidates.len().min(5)
        } else {
            0
        };
        let status_h = if !self.city_search_status.is_empty() { 20.0 } else { 0.0 };
        let card2_h = row_h
            + if show_manual { 44.0 } else { 0.0 }
            + status_h
            + (cand_rows as f32) * 32.0
            + if cand_rows > 0 { 8.0 } else { 0.0 };
        let card2 = Rect {
            x: cx,
            y,
            w: cw,
            h: card2_h,
        };
        draw_card(&self.dc, card2, theme);

        let loc_sub = if cfg.weather_auto_location {
            "默认按当前网络自动定位，也可手动搜索切换城市".to_string()
        } else if !cfg.weather_city_name.is_empty() {
            if crate::i18n::is_english() {
                format!("Current city: {}, search below to change", cfg.weather_city_name)
            } else {
                format!("当前城市：{}，可在下方重新搜索切换", cfg.weather_city_name)
            }
        } else {
            "在下方输入城市名搜索并点选".to_string()
        };
        let loc_row = Rect { h: row_h, ..card2 };
        self.draw_dropdown_row(
            loc_row, IconKind::Locate, "定位城市", &loc_sub,
            DropdownKind::WeatherLocationMode,
            if cfg.weather_auto_location { "按网络自动定位" } else { "手动指定城市" },
            Some(ResetField::WeatherLocation), Some((clip_top, SETTINGS_H_DIP)), cfg, theme,
        );

        let mut inner_y = card2.y + row_h;
        if show_manual {
            let input_r = Rect {
                x: card2.x + 14.0,
                y: inner_y + 8.0,
                w: card2.w - 102.0,
                h: 28.0,
            };
            let btn_r = Rect {
                x: input_r.x + input_r.w + 8.0,
                y: inner_y + 8.0,
                w: 66.0,
                h: 28.0,
            };
            let city_q = self.city_query_buf.clone();
            self.draw_editable_input_box(
                input_r,
                WeatherInputField::CityQuery,
                &city_q,
                "输入城市名，例如上海或北京…",
                false,
                clip_top,
                theme,
                theme.pill_bg,
            );
            if btn_r.y + btn_r.h > clip_top && btn_r.y < SETTINGS_H_DIP {
                self.zones.push(HitZone {
                    id: ControlId::BtnWeatherSearchCity,
                    rect: btn_r,
                });
            }
            draw_action_button(
                &self.dc,
                &mut self.svg,
                btn_r,
                IconKind::City,
                if self.city_search_pending { "检索中" } else { "检索" },
                false,
                self.hovered == Some(ControlId::BtnWeatherSearchCity),
                theme,
                &self.fmt_btn,
            );
            inner_y += 44.0;
        }

        if !self.city_search_status.is_empty() {
            draw_text_s(
                &self.dc,
                &self.city_search_status,
                &self.fmt_row_sub,
                Rect {
                    x: card2.x + 14.0,
                    y: inner_y,
                    w: card2.w - 28.0,
                    h: 18.0,
                },
                theme.text_secondary,
            );
            inner_y += 20.0;
        }

        if cand_rows > 0 {
            for (i, cand) in self.city_candidates.iter().take(5).enumerate() {
                let cr = Rect {
                    x: card2.x + 12.0,
                    y: inner_y + (i as f32) * 32.0,
                    w: card2.w - 24.0,
                    h: 28.0,
                };
                let id = ControlId::SelectWeatherCity(i);
                if cr.y + cr.h > clip_top && cr.y < SETTINGS_H_DIP {
                    self.zones.push(HitZone { id, rect: cr });
                }
                let hov = self.hovered == Some(id);
                fill_rr(&self.dc, cr, 6.0, if hov { theme.hover_bg } else { theme.pill_bg });
                let label = format!("{}  ·  {}", cand.name, cand.subtitle);
                draw_text_s(
                    &self.dc,
                    &label,
                    &self.fmt_btn,
                    Rect {
                        x: cr.x + 10.0,
                        y: cr.y,
                        w: cr.w - 20.0,
                        h: cr.h,
                    },
                    theme.text_primary,
                );
            }
        }

        y += card2_h + 10.0;

        let card3 = Rect {
            x: cx,
            y,
            w: cw,
            h: row_h * 3.0,
        };
        draw_card(&self.dc, card3, theme);

        let p_row = Rect { h: row_h, ..card3 };
        self.draw_dropdown_row(
            p_row, IconKind::Style, "灵动岛主显示组合", "自定义灵动岛上显示的图标、城市、天气和温度",
            DropdownKind::WeatherPrimaryLayout, cfg.weather_primary_layout.label_zh(),
            Some(ResetField::WeatherPrimaryLayout), Some((clip_top, SETTINGS_H_DIP)), cfg, theme,
        );

        let e_row = Rect { y: card3.y + row_h, h: row_h, ..card3 };
        self.draw_dropdown_row(
            e_row, IconKind::Metric, "附加气象数据", "在主天气旁额外显示湿度、风速或体感温度",
            DropdownKind::WeatherExtraMetric, cfg.weather_extra_metric.label_zh(),
            Some(ResetField::WeatherExtraMetric), Some((clip_top, SETTINGS_H_DIP)), cfg, theme,
        );

        let wexp_row = Rect { y: card3.y + row_h * 2.0, h: row_h, ..card3 };
        self.draw_dropdown_row(
            wexp_row, IconKind::Layout, "展开态天气卡片布局", "选择展开后天气详情卡片的排版样式",
            DropdownKind::WeatherExpandedStyle, cfg.weather_expanded_style.label_zh(),
            Some(ResetField::WeatherExpandedStyle), Some((clip_top, SETTINGS_H_DIP)), cfg, theme,
        );

        y += card3.h + 10.0;

        self.render_widget_order_card(cx, y, cw, WidgetKind::Weather, cfg, theme);
        let total_bottom = y + 48.0 + self.scroll_y;
        self.max_scroll_y = (total_bottom - (SETTINGS_H_DIP - 20.0)).max(0.0);
        self.scroll_y = self.scroll_y.clamp(0.0, self.max_scroll_y);

        unsafe {
            self.dc.PopAxisAlignedClip();
        }
    }

    fn render_clipboard_widget_tab(
        &mut self,
        cx: f32,
        cw: f32,
        cfg: &AppConfig,
        theme: &Theme,
    ) {
        draw_text_s(
            &self.dc,
            "剪贴板",
            &self.fmt_page_title,
            Rect {
                x: cx,
                y: 16.0,
                w: cw,
                h: 24.0,
            },
            theme.text_primary,
        );

        let row_h = 46.0;
        let card1 = Rect {
            x: cx,
            y: 52.0,
            w: cw,
            h: if cfg.clipboard_widget_enabled { row_h * 3.0 } else { row_h },
        };
        draw_card(&self.dc, card1, theme);

        let r0 = Rect { h: row_h, ..card1 };
        let show_expand_dd = cfg.clipboard_widget_enabled && cfg.widget_expand_enabled;
        draw_setting_row_header(
            &self.dc,
            &mut self.svg,
            r0,
            IconKind::Log,
            "开启剪贴板",
            "自动记录复制过的文字和图片，点击即可快速使用",
            theme,
            &self.fmt_row_title,
            &self.fmt_row_sub,
            if show_expand_dd { 174.0 } else { 88.0 },
        );
        let toggle = Rect {
            x: r0.x + r0.w - 78.0,
            y: r0.y + (row_h - 20.0) * 0.5,
            w: 38.0,
            h: 20.0,
        };
        if show_expand_dd {
            let w = self.dropdown_width(DropdownKind::ClipboardExpandMode, 140.0);
            let dd_exp = Rect { x: toggle.x - 8.0 - w, y: r0.y + (row_h - 24.0) * 0.5, w, h: 24.0 };
            self.draw_inline_dropdown(dd_exp, DropdownKind::ClipboardExpandMode, cfg.clipboard_expand_mode.label_zh(), None, theme);
        }
        self.zones.push(HitZone {
            id: ControlId::ToggleClipboardWidget,
            rect: toggle,
        });
        draw_toggle(
            &self.dc,
            toggle,
            cfg.clipboard_widget_enabled,
            self.hovered == Some(ControlId::ToggleClipboardWidget),
            theme,
        );
        self.push_reset_btn(r0, ResetField::ClipboardWidgetEnabled, cfg, theme);

        if !cfg.clipboard_widget_enabled {
            return;
        }

        let r1 = Rect {
            y: card1.y + row_h,
            h: row_h,
            ..card1
        };
        draw_setting_row_header(
            &self.dc,
            &mut self.svg,
            r1,
            IconKind::Log,
            "剪贴板点击自动粘贴",
            "点击剪贴板记录后自动粘贴到当前输入框",
            theme,
            &self.fmt_row_title,
            &self.fmt_row_sub,
            88.0,
        );
        let auto_paste_toggle = Rect {
            x: r1.x + r1.w - 78.0,
            y: r1.y + (row_h - 20.0) * 0.5,
            w: 38.0,
            h: 20.0,
        };
        self.zones.push(HitZone {
            id: ControlId::ToggleClipboardAutoPaste,
            rect: auto_paste_toggle,
        });
        draw_toggle(
            &self.dc,
            auto_paste_toggle,
            cfg.clipboard_auto_paste,
            self.hovered == Some(ControlId::ToggleClipboardAutoPaste),
            theme,
        );
        self.push_reset_btn(r1, ResetField::ClipboardAutoPaste, cfg, theme);

        let r2 = Rect {
            y: card1.y + row_h * 2.0,
            h: row_h,
            ..card1
        };
        let max_label = format!("{} 条", cfg.clipboard_max_items);
        self.draw_dropdown_row(
            r2, IconKind::WidgetExpand, "历史保留条数", "超出条数后自动清理最早的未固定记录",
            DropdownKind::ClipboardMaxItems, &max_label,
            Some(ResetField::ClipboardMaxItems), None, cfg, theme,
        );

        let style_card = Rect {
            x: cx,
            y: card1.y + card1.h + 12.0,
            w: cw,
            h: 142.0,
        };
        draw_card(&self.dc, style_card, theme);
        let style_hdr = Rect {
            x: style_card.x,
            y: style_card.y,
            w: style_card.w,
            h: 40.0,
        };
        draw_setting_row_header(
            &self.dc,
            &mut self.svg,
            style_hdr,
            IconKind::Sparkles,
            "灵动岛显示样式",
            "选择收起时剪贴板的展示样式",
            theme,
            &self.fmt_row_title,
            &self.fmt_row_sub,
            48.0,
        );
        self.push_reset_btn(style_hdr, ResetField::ClipboardStyle, cfg, theme);

        let pad_x = 12.0;
        let gap = 7.0;
        let tile_w = (style_card.w - pad_x * 2.0 - gap) * 0.5;
        let tile_h = 40.0;
        let grid_y = style_card.y + 44.0;
        for (idx, style) in ClipboardWidgetStyle::ALL.iter().enumerate() {
            let tr = Rect {
                x: style_card.x + pad_x + ((idx % 2) as f32) * (tile_w + gap),
                y: grid_y + ((idx / 2) as f32) * (tile_h + gap),
                w: tile_w,
                h: tile_h,
            };
            self.draw_style_tile(tr, ControlId::SelectClipboardStyle(*style), style.label_zh(), style.subtitle_zh(), cfg.clipboard_style == *style, None, theme);
        }

        let exp_card = Rect {
            x: cx,
            y: style_card.y + style_card.h + 12.0,
            w: cw,
            h: 46.0,
        };
        draw_card(&self.dc, exp_card, theme);
        self.draw_dropdown_row(
            exp_card, IconKind::WidgetExpand, "展开态卡片布局", "选择展开后历史记录列表的排版样式",
            DropdownKind::ClipboardExpandedStyle, cfg.clipboard_expanded_style.label_zh(),
            Some(ResetField::ClipboardExpandedStyle), None, cfg, theme,
        );

        self.render_widget_order_card(
            cx,
            exp_card.y + exp_card.h + 12.0,
            cw,
            WidgetKind::Clipboard,
            cfg,
            theme,
        );
    }

    fn render_battery_widget_tab(
        &mut self,
        cx: f32,
        cw: f32,
        cfg: &AppConfig,
        theme: &Theme,
    ) {
        draw_text_s(
            &self.dc,
            "设备电量",
            &self.fmt_page_title,
            Rect { x: cx, y: 16.0, w: cw, h: 24.0 },
            theme.text_primary,
        );

        let row_h = 46.0;
        let card1 = Rect { x: cx, y: 52.0, w: cw, h: row_h };
        draw_card(&self.dc, card1, theme);

        let show_expand_dd = cfg.battery_widget_enabled && cfg.widget_expand_enabled;
        draw_setting_row_header(
            &self.dc,
            &mut self.svg,
            card1,
            IconKind::Power,
            "开启设备电量",
            "实时查看电脑电池及蓝牙、无线外设的剩余电量",
            theme,
            &self.fmt_row_title,
            &self.fmt_row_sub,
            if show_expand_dd { 174.0 } else { 88.0 },
        );
        let toggle = Rect {
            x: card1.x + card1.w - 78.0,
            y: card1.y + (row_h - 20.0) * 0.5,
            w: 38.0,
            h: 20.0,
        };
        if show_expand_dd {
            let w = self.dropdown_width(DropdownKind::BatteryExpandMode, 140.0);
            let dd_exp = Rect { x: toggle.x - 8.0 - w, y: card1.y + (row_h - 24.0) * 0.5, w, h: 24.0 };
            self.draw_inline_dropdown(dd_exp, DropdownKind::BatteryExpandMode, cfg.battery_expand_mode.label_zh(), None, theme);
        }
        self.zones.push(HitZone {
            id: ControlId::ToggleBatteryWidget,
            rect: toggle,
        });
        draw_toggle(
            &self.dc,
            toggle,
            cfg.battery_widget_enabled,
            self.hovered == Some(ControlId::ToggleBatteryWidget),
            theme,
        );
        self.push_reset_btn(card1, ResetField::BatteryWidgetEnabled, cfg, theme);

        if !cfg.battery_widget_enabled {
            return;
        }

        let style_card = Rect {
            x: cx,
            y: card1.y + card1.h + 12.0,
            w: cw,
            h: 142.0,
        };
        draw_card(&self.dc, style_card, theme);
        let style_hdr = Rect {
            x: style_card.x,
            y: style_card.y,
            w: style_card.w,
            h: 40.0,
        };
        draw_setting_row_header(
            &self.dc,
            &mut self.svg,
            style_hdr,
            IconKind::Sparkles,
            "灵动岛显示样式",
            "低电量设备会优先提醒，可选择收起时的展示样式",
            theme,
            &self.fmt_row_title,
            &self.fmt_row_sub,
            48.0,
        );
        self.push_reset_btn(style_hdr, ResetField::BatteryStyle, cfg, theme);

        let pad_x = 12.0;
        let gap = 7.0;
        let tile_w = (style_card.w - pad_x * 2.0 - gap) * 0.5;
        let tile_h = 40.0;
        let grid_y = style_card.y + 44.0;
        for (idx, style) in BatteryWidgetStyle::ALL.iter().enumerate() {
            let tr = Rect {
                x: style_card.x + pad_x + ((idx % 2) as f32) * (tile_w + gap),
                y: grid_y + ((idx / 2) as f32) * (tile_h + gap),
                w: tile_w,
                h: tile_h,
            };
            self.draw_style_tile(tr, ControlId::SelectBatteryStyle(*style), style.label_zh(), style.subtitle_zh(), cfg.battery_style == *style, None, theme);
        }

        let exp_card = Rect {
            x: cx,
            y: style_card.y + style_card.h + 12.0,
            w: cw,
            h: 46.0,
        };
        draw_card(&self.dc, exp_card, theme);
        self.draw_dropdown_row(
            exp_card, IconKind::WidgetExpand, "展开态卡片布局", "选择展开后设备电量面板的排版样式",
            DropdownKind::BatteryExpandedStyle, cfg.battery_expanded_style.label_zh(),
            Some(ResetField::BatteryExpandedStyle), None, cfg, theme,
        );

        self.render_widget_order_card(
            cx,
            exp_card.y + exp_card.h + 12.0,
            cw,
            WidgetKind::Battery,
            cfg,
            theme,
        );
    }

    fn render_clock_widget_tab(&mut self, cx: f32, cw: f32, cfg: &AppConfig, theme: &Theme) {
        draw_text_s(&self.dc, "时钟计时", &self.fmt_page_title, Rect { x: cx, y: 16.0, w: cw, h: 24.0 }, theme.text_primary);
        let (clip_top, clip_bottom) = (48.0, SETTINGS_H_DIP - 10.0);
        let clip_range = Some((clip_top, clip_bottom));
        let push_zone = |zones: &mut Vec<HitZone>, id: ControlId, rect: Rect| {
            if let Some(cr) = clip_rect_y(rect, clip_top, clip_bottom) { zones.push(HitZone { id, rect: cr }); }
        };
        let row_h = 46.0;
        // 绘制前先预计算总高度并 clamp scroll_y，避免折叠卡片或搜索收窄时单帧过卷空白
        let matched = if cfg.clock_widget_enabled {
            crate::clock::search_world_cities(&self.clock_city_query_buf, self.clock_city_region, usize::MAX)
        } else {
            Vec::new()
        };
        let total_matched = matched.len();
        let visible_cities = total_matched.min(6);
        let (sound_h, city_card_h) = (
            row_h * if cfg.clock_alarm_sound { 4.0 } else { 1.0 },
            row_h + 74.0 + visible_cities.max(1) as f32 * 30.0,
        );
        let total_bottom = if cfg.clock_widget_enabled {
            self.clock_city_max_scroll = total_matched.saturating_sub(visible_cities);
            self.clock_city_scroll = self.clock_city_scroll.min(self.clock_city_max_scroll);
            52.0 + row_h + 10.0 + row_h + 10.0 + sound_h + 10.0 + city_card_h + 10.0 + row_h * 4.0 + 10.0 + 48.0
        } else {
            self.clock_city_max_scroll = 0;
            self.clock_city_scroll = 0;
            self.clock_city_list_rect = Rect { x: 0.0, y: 0.0, w: 0.0, h: 0.0 };
            clip_bottom
        };
        self.max_scroll_y = (total_bottom - clip_bottom).max(0.0);
        self.scroll_y = self.scroll_y.clamp(0.0, self.max_scroll_y);

        unsafe {
            self.dc.PushAxisAlignedClip(
                &D2D_RECT_F { left: cx - 2.0, top: clip_top, right: cx + cw + 2.0, bottom: clip_bottom },
                windows::Win32::Graphics::Direct2D::D2D1_ANTIALIAS_MODE_PER_PRIMITIVE,
            );
        }

        let mut y = 52.0 - self.scroll_y;
        let card1 = Rect { x: cx, y, w: cw, h: row_h };
        draw_card(&self.dc, card1, theme);
        let show_expand_dd = cfg.clock_widget_enabled && cfg.widget_expand_enabled;
        draw_setting_row_header(&self.dc, &mut self.svg, card1, IconKind::Delay, "开启时钟计时", "支持世界时钟、闹钟、秒表与番茄钟倒计时", theme, &self.fmt_row_title, &self.fmt_row_sub, if show_expand_dd { 174.0 } else { 88.0 });
        let toggle = Rect { x: card1.x + card1.w - 78.0, y: card1.y + (row_h - 20.0) * 0.5, w: 38.0, h: 20.0 };
        if show_expand_dd {
            let w = self.dropdown_width(DropdownKind::ClockExpandMode, 140.0);
            self.draw_inline_dropdown(Rect { x: toggle.x - 8.0 - w, y: card1.y + (row_h - 24.0) * 0.5, w, h: 24.0 }, DropdownKind::ClockExpandMode, cfg.clock_expand_mode.label_zh(), clip_range, theme);
        }
        push_zone(&mut self.zones, ControlId::ToggleClockWidget, toggle);
        draw_toggle(&self.dc, toggle, cfg.clock_widget_enabled, self.hovered == Some(ControlId::ToggleClockWidget), theme);
        self.push_reset_btn_clipped(card1, ResetField::ClockWidgetEnabled, cfg, theme, clip_top);

        if !cfg.clock_widget_enabled {
            unsafe { self.dc.PopAxisAlignedClip(); }
            return;
        }

        y += row_h + 10.0;
        let style_card = Rect { x: cx, y, w: cw, h: row_h };
        draw_card(&self.dc, style_card, theme);
        self.draw_dropdown_row(style_card, IconKind::Style, "灵动岛显示样式", "选择收起时在灵动岛上展示的时钟样式", DropdownKind::ClockStyle, cfg.clock_style.label_zh(), Some(ResetField::ClockStyle), clip_range, cfg, theme);
        y += row_h + 10.0;

        // 闹钟铃声与音量分组卡片
        let sound_card = Rect { x: cx, y, w: cw, h: sound_h };
        draw_card(&self.dc, sound_card, theme);
        let sr0 = Rect { x: cx, y, w: cw, h: row_h };
        draw_setting_row_header(&self.dc, &mut self.svg, sr0, IconKind::Bell, "闹钟与计时提示音", "闹钟或倒计时结束时播放提示音", theme, &self.fmt_row_title, &self.fmt_row_sub, 88.0);
        let snd_toggle = Rect { x: sr0.x + sr0.w - 78.0, y: sr0.y + (row_h - 20.0) * 0.5, w: 38.0, h: 20.0 };
        push_zone(&mut self.zones, ControlId::ToggleClockAlarmSound, snd_toggle);
        draw_toggle(&self.dc, snd_toggle, cfg.clock_alarm_sound, self.hovered == Some(ControlId::ToggleClockAlarmSound), theme);
        self.push_reset_btn_clipped(sr0, ResetField::ClockAlarmSound, cfg, theme, clip_top);

        if cfg.clock_alarm_sound {
            let sr1 = Rect { x: cx, y: y + row_h, w: cw, h: row_h };
            let (dd_w, prev_w) = (self.dropdown_width(DropdownKind::ClockAlarmRingtone, 118.0), 56.0);
            draw_setting_row_header(&self.dc, &mut self.svg, sr1, IconKind::Music, "闹钟铃声", "内置 7 款高响度铃声，也可选用本地自定义音频", theme, &self.fmt_row_title, &self.fmt_row_sub, dd_w + prev_w + 54.0);
            let dd_r = Rect { x: sr1.x + sr1.w - 40.0 - dd_w, y: sr1.y + (row_h - 24.0) * 0.5, w: dd_w, h: 24.0 };
            let prev_r = Rect { x: dd_r.x - 6.0 - prev_w, y: dd_r.y, w: prev_w, h: 24.0 };
            push_zone(&mut self.zones, ControlId::BtnClockAlarmPreview, prev_r);
            draw_action_button(&self.dc, &mut self.svg, prev_r, IconKind::Play, "试听", false, self.hovered == Some(ControlId::BtnClockAlarmPreview), theme, &self.fmt_btn);
            self.draw_inline_dropdown(dd_r, DropdownKind::ClockAlarmRingtone, cfg.clock_alarm_ringtone.label_zh(), clip_range, theme);
            self.push_reset_btn_clipped(sr1, ResetField::ClockAlarmRingtone, cfg, theme, clip_top);

            let sr2 = Rect { x: cx, y: y + row_h * 2.0, w: cw, h: row_h };
            let has_custom = !cfg.clock_alarm_custom_path.is_empty();
            let custom_sub = if !self.alarm_audio_pick_status.is_empty() {
                self.alarm_audio_pick_status.clone()
            } else if let Some(fname) = crate::alarm_audio::display_custom_audio_name(&cfg.clock_alarm_custom_path) {
                format!("{}{fname}", crate::i18n::pick("当前音频：", "Selected: "))
            } else {
                "支持 WAV / MP3 / M4A / AAC / FLAC / WMA / OGG".to_string()
            };
            let (pick_w, clear_w) = (88.0, if has_custom { 48.0 } else { 0.0 });
            draw_setting_row_header(&self.dc, &mut self.svg, sr2, IconKind::Folder, "自定义本地音频", &custom_sub, theme, &self.fmt_row_title, &self.fmt_row_sub, pick_w + clear_w + 58.0);
            let pick_r = Rect { x: sr2.x + sr2.w - 40.0 - pick_w, y: sr2.y + (row_h - 24.0) * 0.5, w: pick_w, h: 24.0 };
            push_zone(&mut self.zones, ControlId::BtnClockAlarmPickFile, pick_r);
            draw_action_button(&self.dc, &mut self.svg, pick_r, IconKind::Folder, if self.alarm_audio_pick_pending { "选择中" } else { "选择文件" }, false, self.hovered == Some(ControlId::BtnClockAlarmPickFile), theme, &self.fmt_btn);
            if has_custom {
                let clr_r = Rect { x: pick_r.x - 6.0 - clear_w, y: pick_r.y, w: clear_w, h: 24.0 };
                push_zone(&mut self.zones, ControlId::BtnClockAlarmClearFile, clr_r);
                draw_action_button(&self.dc, &mut self.svg, clr_r, IconKind::Close, "清除", false, self.hovered == Some(ControlId::BtnClockAlarmClearFile), theme, &self.fmt_btn);
            }
            self.push_reset_btn_clipped(sr2, ResetField::ClockAlarmCustomAudio, cfg, theme, clip_top);

            let sr3 = Rect { x: cx, y: y + row_h * 3.0, w: cw, h: row_h };
            draw_setting_row_header(&self.dc, &mut self.svg, sr3, IconKind::Volume, "闹钟音量", "独立调整闹钟与倒计时铃声响度，松手自动试听", theme, &self.fmt_row_title, &self.fmt_row_sub, 232.0);
            let vol_s = Rect { x: sr3.x + sr3.w - 226.0, y: sr3.y + 11.0, w: 128.0, h: 24.0 };
            push_zone(&mut self.zones, ControlId::SliderClockAlarmVolume, vol_s);
            let vol_r = cfg.clock_alarm_volume_percent.saturating_sub(crate::alarm_audio::ALARM_VOLUME_MIN) as f32
                / (crate::alarm_audio::ALARM_VOLUME_MAX - crate::alarm_audio::ALARM_VOLUME_MIN) as f32;
            draw_slider(&self.dc, vol_s, vol_r, &format!("{}%", cfg.clock_alarm_volume_percent), self.hovered == Some(ControlId::SliderClockAlarmVolume), self.dragging_slider == Some(ControlId::SliderClockAlarmVolume), theme, &self.fmt_badge);
            self.push_reset_btn_clipped(sr3, ResetField::ClockAlarmVolume, cfg, theme, clip_top);
        }
        y += sound_card.h + 10.0;

        // 世界时钟城市库与即时搜索卡片（191 座全球主流城市，列表内支持滚轮翻阅）
        let city_card = Rect { x: cx, y, w: cw, h: city_card_h };
        draw_card(&self.dc, city_card, theme);
        let def_name = (!cfg.clock_default_city.is_empty()).then(|| crate::clock::find_world_city(&cfg.clock_default_city).map(|c| c.display_name())).flatten();
        let added_n = cfg.clock_world_cities.len();
        let range_tag = if total_matched > visible_cities {
            let (s, e) = (self.clock_city_scroll + 1, (self.clock_city_scroll + visible_cities).min(total_matched));
            if crate::i18n::is_english() { format!(" · {s}–{e}/{total_matched} (Scroll)") } else { format!(" · 第 {s}–{e}/{total_matched}（滚轮浏览）") }
        } else {
            String::new()
        };
        let city_sub = match (crate::i18n::is_english(), def_name) {
            (true, Some(dn)) => format!("{added_n} added · Default: {dn}{range_tag}"),
            (true, None) => format!("{added_n} added · {total_matched} cities{range_tag}"),
            (false, Some(dn)) => format!("已添加 {added_n} 城 · 默认：{dn}{range_tag}"),
            (false, None) => format!("已添加 {added_n} 城 · 共 {total_matched} 城可搜索{range_tag}"),
        };
        let city_hdr = Rect { h: row_h, ..city_card };
        draw_setting_row_header(&self.dc, &mut self.svg, city_hdr, IconKind::Globe, "世界时钟城市", &city_sub, theme, &self.fmt_row_title, &self.fmt_row_sub, 48.0);
        self.push_reset_btn_clipped(city_hdr, ResetField::ClockWorldCities, cfg, theme, clip_top);

        let q_r = Rect { x: city_card.x + 14.0, y: city_card.y + row_h + 4.0, w: city_card.w - 28.0, h: 28.0 };
        let q_val = self.clock_city_query_buf.clone();
        self.draw_editable_input_box(q_r, WeatherInputField::ClockCityQuery, &q_val, "搜索城市、国家、拼音缩写或 UTC 偏移（如 旧金山 / NYC / +9）…", false, clip_top, theme, theme.pill_bg);

        let (reg_y, reg_w) = (q_r.y + 34.0, ((city_card.w - 58.0) / 6.0).floor().max(48.0));
        for (ri, reg) in crate::clock::WorldRegion::ALL.iter().copied().enumerate() {
            let rr = Rect { x: city_card.x + 14.0 + ri as f32 * (reg_w + 6.0), y: reg_y, w: reg_w, h: 22.0 };
            let (id, active) = (ControlId::BtnClockCityRegion(reg), self.clock_city_region == reg);
            fill_rr(&self.dc, rr, 7.0, if active { theme.active_bg } else if self.hovered == Some(id) { theme.hover_bg } else { theme.pill_bg });
            draw_text_s(&self.dc, reg.label_zh(), &self.fmt_btn, rr, if active { theme.accent } else { theme.text_secondary });
            push_zone(&mut self.zones, id, rr);
        }

        let list_top = reg_y + 28.0;
        let list_h = visible_cities.max(1) as f32 * 30.0;
        self.clock_city_list_rect = clip_rect_y(Rect { x: city_card.x + 6.0, y: reg_y, w: city_card.w - 12.0, h: list_h + 28.0 }, clip_top, clip_bottom)
            .unwrap_or(Rect { x: 0.0, y: 0.0, w: 0.0, h: 0.0 });
        let mut list_y = list_top;
        if matched.is_empty() {
            draw_text_s(&self.dc, "未找到匹配城市", &self.fmt_row_sub, Rect { x: city_card.x + 16.0, y: list_y + 4.0, w: city_card.w - 32.0, h: 22.0 }, theme.text_muted);
        } else {
            let right_sb = if self.clock_city_max_scroll > 0 { 8.0 } else { 0.0 };
            for &city in matched.iter().skip(self.clock_city_scroll).take(visible_cities) {
                let row_r = Rect { x: city_card.x + 14.0, y: list_y, w: city_card.w - 28.0 - right_sb, h: 26.0 };
                let (added, is_def) = (cfg.clock_world_cities.iter().any(|id| id == city.id), cfg.clock_default_city == city.id);
                fill_rr(&self.dc, row_r, 7.0, if added { theme.active_bg } else { theme.pill_bg });
                let title_str = format!("{} · {} ({})", crate::i18n::tr(city.display_name()), crate::i18n::tr(city.display_country()), crate::clock::current_city_utc_offset_label(city));
                draw_text_s(&self.dc, &title_str, &self.fmt_row_sub, Rect { x: row_r.x + 10.0, y: row_r.y + 4.0, w: (row_r.w - 134.0).max(80.0), h: 18.0 }, if added { theme.text_primary } else { theme.text_secondary });
                let (tog_r, tog_id) = (Rect { x: row_r.x + row_r.w - 64.0, y: row_r.y + 3.0, w: 60.0, h: 20.0 }, ControlId::BtnClockCityToggle(city.id));
                fill_rr(&self.dc, tog_r, 6.0, if added { theme.accent } else if self.hovered == Some(tog_id) { theme.hover_bg } else { theme.card_bg });
                draw_text_s(&self.dc, if added { "已添加" } else { "+ 添加" }, &self.fmt_badge, tog_r, if added { theme.accent_fg } else { theme.text_primary });
                push_zone(&mut self.zones, tog_id, tog_r);
                let (def_r, def_id) = (Rect { x: tog_r.x - 56.0, y: row_r.y + 3.0, w: 50.0, h: 20.0 }, ControlId::BtnClockCityDefault(city.id));
                if is_def || self.hovered == Some(def_id) { fill_rr(&self.dc, def_r, 6.0, if is_def { theme.active_bg } else { theme.hover_bg }); }
                draw_text_s(&self.dc, if is_def { "★ 默认" } else { "☆ 默认" }, &self.fmt_badge, def_r, if is_def { theme.accent } else { theme.text_muted });
                push_zone(&mut self.zones, def_id, def_r);
                list_y += 30.0;
            }
            if self.clock_city_max_scroll > 0 {
                let track_h = (list_h - 4.0).max(24.0);
                let thumb_h = (track_h * (visible_cities as f32 / total_matched as f32)).clamp(18.0, track_h);
                let frac = self.clock_city_scroll as f32 / self.clock_city_max_scroll as f32;
                fill_rr(&self.dc, Rect { x: city_card.x + city_card.w - 17.5, y: list_top + (track_h - thumb_h) * frac, w: 3.5, h: thumb_h }, 1.75, theme.hover_bg);
            }
        }
        y += city_card.h + 10.0;

        // 番茄钟分组卡片（4 行）
        let pomo_card = Rect { x: cx, y, w: cw, h: row_h * 4.0 };
        draw_card(&self.dc, pomo_card, theme);
        let focus_val = format!("{} 分钟", cfg.clock_pomo_focus_min);
        let short_val = format!("{} 分钟", cfg.clock_pomo_short_break_min);
        let long_val = format!("{} 分钟", cfg.clock_pomo_long_break_min);
        for (i, icon, title, sub, dd, val, rf) in [
            (0.0, IconKind::Delay, "番茄钟专注时长", "设置每轮专注倒计时的分钟数", DropdownKind::ClockPomoFocus, focus_val.as_str(), ResetField::ClockPomoFocus),
            (1.0, IconKind::Idle, "番茄钟短休息时长", "设置专注结束后的短休息分钟数", DropdownKind::ClockPomoShortBreak, short_val.as_str(), ResetField::ClockPomoShortBreak),
            (2.0, IconKind::Idle, "番茄钟长休息时长", "设置每四轮专注后的长休息分钟数", DropdownKind::ClockPomoLongBreak, long_val.as_str(), ResetField::ClockPomoLongBreak),
        ] {
            self.draw_dropdown_row(Rect { x: cx, y: y + row_h * i, w: cw, h: row_h }, icon, title, sub, dd, val, Some(rf), clip_range, cfg, theme);
        }
        let r3 = Rect { x: cx, y: y + row_h * 3.0, w: cw, h: row_h };
        draw_setting_row_header(&self.dc, &mut self.svg, r3, IconKind::Motion, "自动进入下一阶段", "番茄钟每阶段结束后自动开始下一阶段", theme, &self.fmt_row_title, &self.fmt_row_sub, 88.0);
        let auto_toggle = Rect { x: r3.x + r3.w - 78.0, y: r3.y + (row_h - 20.0) * 0.5, w: 38.0, h: 20.0 };
        push_zone(&mut self.zones, ControlId::ToggleClockPomoAutoNext, auto_toggle);
        draw_toggle(&self.dc, auto_toggle, cfg.clock_pomo_auto_next, self.hovered == Some(ControlId::ToggleClockPomoAutoNext), theme);
        self.push_reset_btn_clipped(r3, ResetField::ClockPomoAutoNext, cfg, theme, clip_top);
        y += pomo_card.h + 10.0;

        self.render_widget_order_card(cx, y, cw, WidgetKind::Clock, cfg, theme);
        let view_h = clip_bottom - clip_top;
        unsafe { self.dc.PopAxisAlignedClip(); }
        self.draw_scrollbar_thumb(clip_top, view_h, (total_bottom - clip_top).max(view_h), theme);
    }

    fn render_ai_quota_widget_tab(
        &mut self,
        cx: f32,
        cw: f32,
        cfg: &AppConfig,
        theme: &Theme,
    ) {
        draw_text_s(
            &self.dc,
            "Agent 监控",
            &self.fmt_page_title,
            Rect { x: cx, y: 12.0, w: cw, h: 30.0 },
            theme.text_primary,
        );

        let row_h = 56.0;
        let show_expand_dd = cfg.widget_expand_enabled && cfg.ai_quota_widget_enabled;
        let card1 = Rect { x: cx, y: 52.0, w: cw, h: row_h };
        draw_card(&self.dc, card1, theme);
        draw_setting_row_header(
            &self.dc,
            &mut self.svg,
            card1,
            IconKind::Sparkles,
            "开启 Agent 监控",
            "自动识别本机 Antigravity、Codex、Claude、WorkBuddy 额度与刷新时间",
            theme,
            &self.fmt_row_title,
            &self.fmt_row_sub,
            if show_expand_dd { 174.0 } else { 88.0 },
        );
        let toggle = Rect {
            x: card1.x + card1.w - 78.0,
            y: card1.y + (row_h - 20.0) * 0.5,
            w: 38.0,
            h: 20.0,
        };
        if show_expand_dd {
            let w = self.dropdown_width(DropdownKind::AiQuotaExpandMode, 140.0);
            let dd_exp = Rect { x: toggle.x - 8.0 - w, y: card1.y + (row_h - 24.0) * 0.5, w, h: 24.0 };
            self.draw_inline_dropdown(
                dd_exp,
                DropdownKind::AiQuotaExpandMode,
                cfg.ai_quota_expand_mode.label_zh(),
                None,
                theme,
            );
        }
        self.zones.push(HitZone { id: ControlId::ToggleAiQuotaWidget, rect: toggle });
        draw_toggle(
            &self.dc,
            toggle,
            cfg.ai_quota_widget_enabled,
            self.hovered == Some(ControlId::ToggleAiQuotaWidget),
            theme,
        );
        self.push_reset_btn(card1, ResetField::AiQuotaWidgetEnabled, cfg, theme);

        if !cfg.ai_quota_widget_enabled {
            self.max_scroll_y = 0.0;
            self.scroll_y = 0.0;
            return;
        }

        let mut y = card1.y + card1.h + 12.0;
        let group_card = Rect { x: cx, y, w: cw, h: row_h * 3.0 };
        draw_card(&self.dc, group_card, theme);

        let r0 = Rect { x: cx, y, w: cw, h: row_h };
        self.draw_dropdown_row(
            r0,
            IconKind::Style,
            "灵动岛显示样式",
            "选择收起时在灵动岛上展示的额度形态",
            DropdownKind::AiQuotaStyle,
            cfg.ai_quota_style.label_zh(),
            Some(ResetField::AiQuotaStyle),
            None,
            cfg,
            theme,
        );

        let r1 = Rect { x: cx, y: y + row_h, w: cw, h: row_h };
        self.draw_dropdown_row(
            r1,
            IconKind::Layout,
            "展开卡片样式",
            "选择展开后默认查看单平台双窗详情或多平台总览",
            DropdownKind::AiQuotaExpandedStyle,
            cfg.ai_quota_expanded_style.label_zh(),
            Some(ResetField::AiQuotaExpandedStyle),
            None,
            cfg,
            theme,
        );

        let refresh_label = match cfg.ai_quota_refresh_secs {
            0..=45 => "每 30 秒",
            46..=90 => "每 1 分钟",
            91..=180 => "每 2 分钟",
            _ => "每 5 分钟",
        };
        let r2 = Rect { x: cx, y: y + row_h * 2.0, w: cw, h: row_h };
        self.draw_dropdown_row(
            r2,
            IconKind::Update,
            "自动刷新频率",
            "设置后台自动扫描与拉取各平台额度的间隔时间",
            DropdownKind::AiQuotaRefreshInterval,
            refresh_label,
            Some(ResetField::AiQuotaRefreshInterval),
            None,
            cfg,
            theme,
        );
        y += group_card.h + 12.0;

        self.render_widget_order_card(cx, y, cw, WidgetKind::AiQuota, cfg, theme);
        self.max_scroll_y = 0.0;
        self.scroll_y = 0.0;
    }

    fn render_file_relay_widget_tab(
        &mut self,
        cx: f32,
        cw: f32,
        cfg: &AppConfig,
        theme: &Theme,
    ) {
        draw_text_s(
            &self.dc,
            "文件中转站",
            &self.fmt_page_title,
            Rect { x: cx, y: 12.0, w: cw, h: 28.0 },
            theme.text_primary,
        );

        let row_h = 56.0;
        let card1 = Rect { x: cx, y: 52.0, w: cw, h: row_h };
        draw_card(&self.dc, card1, theme);
        let show_expand_dd = cfg.widget_expand_enabled && cfg.file_relay_widget_enabled;
        draw_setting_row_header(
            &self.dc,
            &mut self.svg,
            card1,
            IconKind::Folder,
            "开启文件中转站",
            "把文件拖入灵动岛即可暂存路径并保持展开，拖出时直接搬运到新位置",
            theme,
            &self.fmt_row_title,
            &self.fmt_row_sub,
            if show_expand_dd { 174.0 } else { 88.0 },
        );
        let toggle = Rect {
            x: card1.x + card1.w - 78.0,
            y: card1.y + (row_h - 20.0) * 0.5,
            w: 38.0,
            h: 20.0,
        };
        if show_expand_dd {
            let w = self.dropdown_width(DropdownKind::FileRelayExpandMode, 140.0);
            let dd_exp = Rect { x: toggle.x - 8.0 - w, y: card1.y + (row_h - 24.0) * 0.5, w, h: 24.0 };
            self.draw_inline_dropdown(
                dd_exp,
                DropdownKind::FileRelayExpandMode,
                cfg.file_relay_expand_mode.label_zh(),
                None,
                theme,
            );
        }
        self.zones.push(HitZone { id: ControlId::ToggleFileRelayWidget, rect: toggle });
        draw_toggle(
            &self.dc,
            toggle,
            cfg.file_relay_widget_enabled,
            self.hovered == Some(ControlId::ToggleFileRelayWidget),
            theme,
        );
        self.push_reset_btn(card1, ResetField::FileRelayWidgetEnabled, cfg, theme);

        if !cfg.file_relay_widget_enabled {
            self.max_scroll_y = 0.0;
            self.scroll_y = 0.0;
            return;
        }

        let mut y = card1.y + card1.h + 12.0;
        let group_card = Rect { x: cx, y, w: cw, h: row_h * 2.0 };
        draw_card(&self.dc, group_card, theme);

        let r0 = Rect { x: cx, y, w: cw, h: row_h };
        self.draw_dropdown_row(
            r0,
            IconKind::Style,
            "灵动岛显示样式",
            "选择收起时在灵动岛上展示的中转站形态",
            DropdownKind::FileRelayStyle,
            cfg.file_relay_style.label_zh(),
            Some(ResetField::FileRelayStyle),
            None,
            cfg,
            theme,
        );

        let r1 = Rect { x: cx, y: y + row_h, w: cw, h: row_h };
        draw_setting_row_header(
            &self.dc,
            &mut self.svg,
            r1,
            IconKind::Upload,
            "拖出时优先移动文件",
            "关闭后拖出文件默认改为复制，保留原位置文件不动",
            theme,
            &self.fmt_row_title,
            &self.fmt_row_sub,
            88.0,
        );
        let t_move = Rect {
            x: r1.x + r1.w - 78.0,
            y: r1.y + (row_h - 20.0) * 0.5,
            w: 38.0,
            h: 20.0,
        };
        self.zones.push(HitZone { id: ControlId::ToggleFileRelayMoveOnDrag, rect: t_move });
        draw_toggle(
            &self.dc,
            t_move,
            cfg.file_relay_move_on_drag,
            self.hovered == Some(ControlId::ToggleFileRelayMoveOnDrag),
            theme,
        );
        self.push_reset_btn(r1, ResetField::FileRelayMoveOnDrag, cfg, theme);

        y += group_card.h + 12.0;
        self.render_widget_order_card(cx, y, cw, WidgetKind::FileRelay, cfg, theme);
        self.max_scroll_y = 0.0;
        self.scroll_y = 0.0;
    }

    fn render_calendar_widget_tab(
        &mut self,
        cx: f32,
        cw: f32,
        cfg: &AppConfig,
        theme: &Theme,
    ) {
        draw_text_s(
            &self.dc,
            "日历日程",
            &self.fmt_page_title,
            Rect { x: cx, y: 16.0, w: cw, h: 24.0 },
            theme.text_primary,
        );

        let clip_top = 48.0;
        let clip_h = SETTINGS_H_DIP - clip_top - 10.0;
        let (ty, tm, td, _) = crate::calendar::local_now();
        let today_key = crate::calendar::format_ymd(ty, tm, td);
        let (wy, wm, wd) = crate::calendar::add_days(ty, tm, td, 7);
        let week_end_key = crate::calendar::format_ymd(wy, wm, wd);

        let all_cnt = cfg.calendar_schedules.len();
        let today_cnt = cfg
            .calendar_schedules
            .iter()
            .filter(|s| s.date == today_key || (s.repeat == ScheduleRepeat::Daily && s.date <= today_key))
            .count();
        let recent_cnt = cfg
            .calendar_schedules
            .iter()
            .filter(|s| {
                (s.date >= today_key && s.date <= week_end_key)
                    || (s.repeat != ScheduleRepeat::Once && s.date <= week_end_key)
            })
            .count();

        let mut filtered: Vec<usize> = cfg
            .calendar_schedules
            .iter()
            .enumerate()
            .filter(|(_, s)| match self.cal_list_filter {
                1 => s.date == today_key || (s.repeat == ScheduleRepeat::Daily && s.date <= today_key),
                2 => {
                    (s.date >= today_key && s.date <= week_end_key)
                        || (s.repeat != ScheduleRepeat::Once && s.date <= week_end_key)
                }
                _ => true,
            })
            .map(|(i, _)| i)
            .collect();
        filtered.sort_by(|&a, &b| {
            let sa = &cfg.calendar_schedules[a];
            let sb = &cfg.calendar_schedules[b];
            let a_today = sa.date == today_key;
            let b_today = sb.date == today_key;
            (!a_today)
                .cmp(&(!b_today))
                .then_with(|| sa.date.cmp(&sb.date))
                .then_with(|| sa.time.cmp(&sb.time))
        });

        let row_step = 32.0;
        let composer_h = if self.cal_composer_open {
            if self.cal_form_hint.is_empty() { 76.0 } else { 96.0 }
        } else {
            0.0
        };
        let list_h = if filtered.is_empty() {
            34.0
        } else {
            (filtered.len() as f32) * row_step + 4.0
        };
        let total_h = if cfg.calendar_widget_enabled {
            46.0 + 10.0 + 46.0 + 16.0 + 30.0 + composer_h + list_h + 14.0 + 46.0 + 24.0
        } else {
            46.0
        };
        self.max_scroll_y = (total_h - clip_h).max(0.0);
        self.scroll_y = self.scroll_y.clamp(0.0, self.max_scroll_y);

        unsafe {
            self.dc.PushAxisAlignedClip(
                &Rect { x: cx - 2.0, y: clip_top, w: cw + 4.0, h: clip_h }.d2d(),
                D2D1_ANTIALIAS_MODE_PER_PRIMITIVE,
            );
        }

        let mut y = 52.0 - self.scroll_y;
        let row_h = 46.0;

        let card1 = Rect { x: cx, y, w: cw, h: row_h };
        draw_card(&self.dc, card1, theme);
        let show_expand_dd = cfg.calendar_widget_enabled && cfg.widget_expand_enabled;
        draw_setting_row_header(
            &self.dc,
            &mut self.svg,
            card1,
            IconKind::Calendar,
            "开启日历日程",
            "在灵动岛上提醒即将到来的日程，展开可查看月历",
            theme,
            &self.fmt_row_title,
            &self.fmt_row_sub,
            if show_expand_dd { 174.0 } else { 88.0 },
        );
        let toggle = Rect {
            x: card1.x + card1.w - 78.0,
            y: card1.y + (row_h - 20.0) * 0.5,
            w: 38.0,
            h: 20.0,
        };
        if show_expand_dd {
            let w = self.dropdown_width(DropdownKind::CalendarExpandMode, 140.0);
            let dd_exp = Rect { x: toggle.x - 8.0 - w, y: card1.y + (row_h - 24.0) * 0.5, w, h: 24.0 };
            self.draw_inline_dropdown(dd_exp, DropdownKind::CalendarExpandMode, cfg.calendar_expand_mode.label_zh(), Some((clip_top, SETTINGS_H_DIP)), theme);
        }
        if toggle.y + toggle.h > clip_top && toggle.y < SETTINGS_H_DIP {
            self.zones.push(HitZone {
                id: ControlId::ToggleCalendarWidget,
                rect: toggle,
            });
        }
        draw_toggle(
            &self.dc,
            toggle,
            cfg.calendar_widget_enabled,
            self.hovered == Some(ControlId::ToggleCalendarWidget),
            theme,
        );
        self.push_reset_btn(card1, ResetField::CalendarWidgetEnabled, cfg, theme);
        if !cfg.calendar_widget_enabled {
            unsafe {
                self.dc.PopAxisAlignedClip();
            }
            return;
        }
        y += card1.h + 10.0;

        let card2 = Rect { x: cx, y, w: cw, h: row_h };
        draw_card(&self.dc, card2, theme);
        self.draw_weather_input_row(
            card2,
            "日历订阅",
            "粘贴 iCloud、Outlook、飞书或钉钉的订阅链接，也支持本地文件",
            WeatherInputField::CalendarIcsUrl,
            &cfg.calendar_ics_url,
            "https://... 或本地 .ics 路径",
            false,
            clip_top,
            theme,
        );
        y += card2.h + 16.0;

        let mut tab_x = cx;
        for (filter_idx, label) in [
            (0u8, if crate::i18n::is_english() { format!("All {}", all_cnt) } else { format!("全部 {}", all_cnt) }),
            (1u8, if crate::i18n::is_english() { format!("Today {}", today_cnt) } else { format!("今日 {}", today_cnt) }),
            (2u8, if crate::i18n::is_english() { format!("Upcoming {}", recent_cnt) } else { format!("近期 {}", recent_cnt) }),
        ] {
            let tw = (label.chars().count() as f32 * 8.5 + 18.0).clamp(62.0, 108.0);
            let tr = Rect { x: tab_x, y, w: tw, h: 24.0 };
            let id = ControlId::BtnCalendarFilter(filter_idx);
            if tr.y + tr.h > clip_top && tr.y < SETTINGS_H_DIP {
                self.zones.push(HitZone { id, rect: tr });
            }
            let active = self.cal_list_filter == filter_idx;
            let hov = self.hovered == Some(id);
            if active || hov {
                fill_rr(
                    &self.dc,
                    tr,
                    5.0,
                    if active { theme.active_bg } else { theme.hover_bg },
                );
            }
            draw_text_s(
                &self.dc,
                &label,
                &self.fmt_btn,
                Rect { x: tr.x, y: tr.y + 3.0, w: tr.w, h: 18.0 },
                if active { theme.text_primary } else { theme.text_secondary },
            );
            tab_x += tw + 6.0;
        }

        let toggle_add_r = Rect { x: cx + cw - 88.0, y, w: 88.0, h: 24.0 };
        if toggle_add_r.y + toggle_add_r.h > clip_top && toggle_add_r.y < SETTINGS_H_DIP {
            self.zones.push(HitZone {
                id: ControlId::BtnCalendarToggleComposer,
                rect: toggle_add_r,
            });
        }
        let tog_hov = self.hovered == Some(ControlId::BtnCalendarToggleComposer);
        fill_rr(
            &self.dc,
            toggle_add_r,
            6.0,
            if self.cal_composer_open {
                theme.pill_bg
            } else if tog_hov {
                theme.active_bg
            } else {
                theme.accent
            },
        );
        draw_text_s(
            &self.dc,
            if self.cal_composer_open { "收起" } else { "+ 新建日程" },
            &self.fmt_btn,
            Rect { x: toggle_add_r.x, y: toggle_add_r.y + 3.0, w: toggle_add_r.w, h: 18.0 },
            if self.cal_composer_open {
                theme.text_secondary
            } else if tog_hov {
                theme.text_primary
            } else {
                theme.accent_fg
            },
        );
        y += 30.0;

        if self.cal_composer_open {
            let save_w = if self.cal_editing_id.is_some() { 68.0 } else { 58.0 };
            let title_r = Rect { x: cx, y, w: cw - save_w - 66.0, h: 28.0 };
            let save_r = Rect { x: title_r.x + title_r.w + 6.0, y, w: save_w, h: 28.0 };
            let cancel_r = Rect { x: save_r.x + save_r.w + 4.0, y, w: 56.0, h: 28.0 };

            let row_b_y = y + 36.0;
            let date_r = Rect { x: cx, y: row_b_y, w: 94.0, h: 26.0 };
            let start_r = Rect { x: date_r.x + date_r.w + 6.0, y: row_b_y, w: 58.0, h: 26.0 };
            let dash_x = start_r.x + start_r.w + 2.0;
            let end_r = Rect { x: dash_x + 12.0, y: row_b_y, w: 58.0, h: 26.0 };
            let rep_w = self.dropdown_width(DropdownKind::CalendarRepeat, 120.0);
            let dur_w = self.dropdown_width(DropdownKind::CalendarDuration, (cx + cw - (end_r.x + end_r.w + 8.0) - rep_w - 6.0).max(78.0));
            let dur_r = Rect { x: cx + cw - rep_w - 6.0 - dur_w, y: row_b_y, w: dur_w, h: 26.0 };
            let rep_r = Rect { x: cx + cw - rep_w, y: row_b_y, w: rep_w, h: 26.0 };

            let cal_t = self.cal_title_buf.clone();
            let cal_d = self.cal_date_buf.clone();
            let cal_m = self.cal_time_buf.clone();
            let cal_e = self.cal_end_time_buf.clone();
            for (box_r, field, val, placeholder) in [
                (title_r, WeatherInputField::CalendarTitle, cal_t.as_str(), "输入日程标题，按回车直接保存"),
                (date_r, WeatherInputField::CalendarDate, cal_d.as_str(), "YYYY-MM-DD"),
                (start_r, WeatherInputField::CalendarTime, cal_m.as_str(), "开始"),
                (end_r, WeatherInputField::CalendarEndTime, cal_e.as_str(), "结束"),
            ] {
                self.draw_editable_input_box(
                    box_r,
                    field,
                    val,
                    placeholder,
                    false,
                    clip_top,
                    theme,
                    theme.card_bg,
                );
            }
            draw_text_s(
                &self.dc,
                "-",
                &self.fmt_btn,
                Rect { x: dash_x, y: row_b_y + 4.0, w: 10.0, h: 18.0 },
                theme.text_muted,
            );

            if save_r.y + save_r.h > clip_top && save_r.y < SETTINGS_H_DIP {
                self.zones.push(HitZone { id: ControlId::BtnCalendarAddSchedule, rect: save_r });
            }
            let save_hov = self.hovered == Some(ControlId::BtnCalendarAddSchedule);
            fill_rr(&self.dc, save_r, 6.0, if save_hov { theme.active_bg } else { theme.accent });
            draw_text_s(
                &self.dc,
                if self.cal_editing_id.is_some() { "保存修改" } else { "保存" },
                &self.fmt_btn,
                Rect { x: save_r.x, y: save_r.y + 5.0, w: save_r.w, h: 18.0 },
                if save_hov { theme.text_primary } else { theme.accent_fg },
            );

            if cancel_r.y + cancel_r.h > clip_top && cancel_r.y < SETTINGS_H_DIP {
                self.zones.push(HitZone { id: ControlId::BtnCalendarCancelComposer, rect: cancel_r });
            }
            let cancel_hov = self.hovered == Some(ControlId::BtnCalendarCancelComposer);
            fill_rr(&self.dc, cancel_r, 5.0, if cancel_hov { theme.hover_bg } else { theme.card_bg });
            draw_text_s(
                &self.dc,
                "取消",
                &self.fmt_btn,
                Rect { x: cancel_r.x, y: cancel_r.y + 5.0, w: cancel_r.w, h: 18.0 },
                theme.text_secondary,
            );

            let dur_lbl = self.cal_duration_label();
            self.draw_inline_dropdown(dur_r, DropdownKind::CalendarDuration, dur_lbl, Some((clip_top, SETTINGS_H_DIP)), theme);
            self.draw_inline_dropdown(rep_r, DropdownKind::CalendarRepeat, self.cal_repeat_draft.label_zh(), Some((clip_top, SETTINGS_H_DIP)), theme);

            if !self.cal_form_hint.is_empty() {
                draw_text_s(
                    &self.dc,
                    &self.cal_form_hint,
                    &self.fmt_row_sub,
                    Rect { x: cx + 2.0, y: row_b_y + 30.0, w: cw - 4.0, h: 16.0 },
                    rgba(0.92, 0.38, 0.38, 1.0),
                );
            }

            y += composer_h;
        }

        let list_start_y = y;
        if filtered.is_empty() {
            let empty_msg = match self.cal_list_filter {
                1 => "今日暂无日程，点击右上角「+ 新建日程」添加",
                2 => "未来 7 天暂无日程，点击右上角「+ 新建日程」添加",
                _ => "暂无本地日程，点击右上角「+ 新建日程」添加",
            };
            draw_text_s(
                &self.dc,
                empty_msg,
                &self.fmt_row_sub,
                Rect { x: cx + 2.0, y: list_start_y + 6.0, w: cw, h: 18.0 },
                theme.text_muted,
            );
            y = list_start_y + list_h;
        } else {
            let first_vis = (((clip_top - list_start_y) / row_step).floor().max(0.0) as usize)
                .min(filtered.len());
            let last_vis = ((((SETTINGS_H_DIP - list_start_y) / row_step).ceil().max(0.0) as usize) + 1)
                .min(filtered.len());

            for pos in first_vis..last_vis {
                let item = &cfg.calendar_schedules[filtered[pos]];
                let row_y = list_start_y + (pos as f32) * row_step;
                let is_today = item.date == today_key;
                let ir = Rect { x: cx, y: row_y, w: cw, h: 28.0 };

                let arm_del = self
                    .cal_delete_confirm
                    .is_some_and(|(cid, at)| cid == item.id && at.elapsed().as_secs_f32() <= 4.0);
                let edit_id = ControlId::BtnCalendarEditSchedule(item.id);
                let is_editing = self.cal_editing_id == Some(item.id);
                let edit_r = Rect {
                    x: ir.x,
                    y: ir.y,
                    w: (ir.w - if arm_del { 72.0 } else { 40.0 }).max(80.0),
                    h: ir.h,
                };
                self.zones.push(HitZone { id: edit_id, rect: edit_r });
                let ehov = self.hovered == Some(edit_id);

                fill_rr(
                    &self.dc,
                    ir,
                    6.0,
                    if is_editing {
                        theme.active_bg
                    } else if ehov {
                        theme.hover_bg
                    } else {
                        theme.card_bg
                    },
                );

                let date_part = if is_today { "今天" } else { item.date.as_str() };
                let time_part = if item.time.is_empty() {
                    "全天".to_string()
                } else if !item.end_time.is_empty() {
                    format!("{}-{}", item.time, item.end_time)
                } else {
                    item.time.clone()
                };
                draw_text_s(
                    &self.dc,
                    &format!("{} {}", date_part, time_part),
                    &self.fmt_row_sub,
                    Rect { x: ir.x + 10.0, y: ir.y + 5.0, w: 146.0, h: 18.0 },
                    if is_today { theme.accent } else { theme.text_secondary },
                );

                let right_reserved = if arm_del { 78.0 } else { 126.0 };
                draw_text_s(
                    &self.dc,
                    &item.title,
                    &self.fmt_row_sub,
                    Rect {
                        x: ir.x + 160.0,
                        y: ir.y + 5.0,
                        w: (ir.w - 160.0 - right_reserved).max(60.0),
                        h: 18.0,
                    },
                    theme.text_primary,
                );

                let del_id = ControlId::BtnCalendarDeleteSchedule(item.id);
                if arm_del {
                    let del_r = Rect { x: ir.x + ir.w - 68.0, y: ir.y + 3.0, w: 62.0, h: 22.0 };
                    self.zones.push(HitZone { id: del_id, rect: del_r });
                    let dhov = self.hovered == Some(del_id);
                    fill_rr(
                        &self.dc,
                        del_r,
                        4.0,
                        rgba(if dhov { 0.94 } else { 0.84 }, 0.22, 0.22, 0.95),
                    );
                    draw_text_s(
                        &self.dc,
                        "确认删除",
                        &self.fmt_btn,
                        Rect { x: del_r.x, y: del_r.y + 2.0, w: del_r.w, h: 18.0 },
                        rgba(1.0, 1.0, 1.0, 1.0),
                    );
                } else {
                    draw_text_s(
                        &self.dc,
                        item.repeat.label_zh(),
                        &self.fmt_row_sub,
                        Rect { x: ir.x + ir.w - 118.0, y: ir.y + 5.0, w: 42.0, h: 18.0 },
                        theme.text_muted,
                    );
                    if is_editing || ehov {
                        draw_text_s(
                            &self.dc,
                            if is_editing { "编辑中" } else { "编辑" },
                            &self.fmt_row_sub,
                            Rect { x: ir.x + ir.w - 76.0, y: ir.y + 5.0, w: 38.0, h: 18.0 },
                            if is_editing { theme.accent } else { theme.text_secondary },
                        );
                    }
                    let del_r = Rect { x: ir.x + ir.w - 36.0, y: ir.y + 3.0, w: 30.0, h: 22.0 };
                    self.zones.push(HitZone { id: del_id, rect: del_r });
                    let dhov = self.hovered == Some(del_id);
                    if dhov {
                        fill_rr(&self.dc, del_r, 4.0, theme.hover_bg);
                    }
                    draw_text_s(
                        &self.dc,
                        "×",
                        &self.fmt_row_title,
                        Rect { x: del_r.x + 8.0, y: del_r.y + 1.0, w: 16.0, h: 18.0 },
                        if dhov { theme.text_primary } else { theme.text_muted },
                    );
                }
            }
            y = list_start_y + list_h;
        }
        y += 14.0;

        self.render_widget_order_card(cx, y, cw, WidgetKind::Calendar, cfg, theme);

        unsafe {
            self.dc.PopAxisAlignedClip();
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_weather_input_row(
        &mut self,
        row: Rect,
        title: &str,
        sub: &str,
        field: WeatherInputField,
        value: &str,
        placeholder: &str,
        mask: bool,
        clip_top: f32,
        theme: &Theme,
    ) {
        draw_setting_row_header(
            &self.dc,
            &mut self.svg,
            row,
            match field { WeatherInputField::CityQuery => IconKind::City, WeatherInputField::QWeatherHost => IconKind::Globe, _ => IconKind::Key },
            title,
            sub,
            theme,
            &self.fmt_row_title,
            &self.fmt_row_sub,
            234.0,
        );
        let box_r = Rect {
            x: row.x + row.w - 224.0,
            y: row.y + (row.h - 26.0) * 0.5,
            w: 210.0,
            h: 26.0,
        };
        self.draw_editable_input_box(
            box_r,
            field,
            value,
            placeholder,
            mask,
            clip_top,
            theme,
            theme.pill_bg,
        );
    }

    fn render_widget_order_card(
        &mut self,
        cx: f32,
        y: f32,
        cw: f32,
        kind: WidgetKind,
        cfg: &AppConfig,
        theme: &Theme,
    ) {
        let card = Rect {
            x: cx,
            y,
            w: cw,
            h: 48.0,
        };
        draw_card(&self.dc, card, theme);
        let pos = cfg.widget_order_position(kind);
        let subtitle = match pos {
            Some((rank, total)) if total > 1 => {
                if crate::i18n::is_english() {
                    format!("Position {} of {}, reorder left or right", rank, total)
                } else {
                    format!("当前排在第 {} 位，共 {} 项，可左右调整显示顺序", rank, total)
                }
            }
            Some(_) => "当前仅开启了这 1 项，开启更多功能后可调整顺序".to_string(),
            None => "开启后自动加入灵动岛，支持手动调整左右顺序".to_string(),
        };
        draw_setting_row_header(
            &self.dc,
            &mut self.svg,
            card,
            IconKind::Order,
            "灵动岛显示排序",
            &subtitle,
            theme,
            &self.fmt_row_title,
            &self.fmt_row_sub,
            106.0,
        );

        let can_prev = pos.is_some_and(|(rank, _)| rank > 1);
        let can_next = pos.is_some_and(|(rank, total)| rank < total);

        let btn_w = 28.0;
        let btn_h = 24.0;
        let btn_y = card.y + (card.h - btn_h) * 0.5;
        let next_rect = Rect {
            x: card.x + card.w - 14.0 - btn_w,
            y: btn_y,
            w: btn_w,
            h: btn_h,
        };
        let prev_rect = Rect {
            x: next_rect.x - 6.0 - btn_w,
            y: btn_y,
            w: btn_w,
            h: btn_h,
        };

        for (rect, id, icon, enabled) in [
            (
                prev_rect,
                ControlId::BtnWidgetOrderPrev(kind),
                IconKind::ChevronLeft,
                can_prev,
            ),
            (
                next_rect,
                ControlId::BtnWidgetOrderNext(kind),
                IconKind::ChevronRight,
                can_next,
            ),
        ] {
            if enabled {
                if let Some(cr) = clip_rect_y(rect, 48.0, SETTINGS_H_DIP - 10.0) {
                    self.zones.push(HitZone { id, rect: cr });
                }
            }
            let hovered = enabled && self.hovered == Some(id);
            fill_rr(
                &self.dc,
                rect,
                6.0,
                if hovered {
                    theme.hover_bg
                } else {
                    theme.pill_bg
                },
            );
            self.svg.draw(
                &self.dc,
                icon,
                rect.x + rect.w * 0.5,
                rect.y + rect.h * 0.5,
                13.0,
                if enabled {
                    theme.icon_primary
                } else {
                    theme.icon_muted
                },
                if enabled { 0.95 } else { 0.35 },
            );
        }
    }

    fn dropdown_width(&self, kind: DropdownKind, max_w: f32) -> f32 {
        let est = |s: &str| -> f32 {
            let s = crate::i18n::tr(s);
            s.chars().map(|c| {
                if !c.is_ascii() { 13.6 }
                else if matches!(c, ' ' | '.' | ':' | '-' | 'i' | 'l' | 'I' | '1' | '/') { 4.8 }
                else if matches!(c, 'M' | 'W' | 'm' | 'w' | '%') { 9.6 }
                else { 7.6 }
            }).sum::<f32>() + 38.0
        };
        let mut best = 0.0f32;
        match kind {
            DropdownKind::TargetMonitor => {
                best = est("跟随主显示器");
                for (_, lbl) in &self.monitor_choices { best = best.max(est(lbl)); }
            }
            DropdownKind::SmtcSession => {
                best = est("自动选择");
                for (_, lbl) in &self.smtc_session_choices { best = best.max(est(lbl)); }
            }
            DropdownKind::ResourceGpu => {
                for (_, lbl) in &self.gpu_choices { best = best.max(est(lbl)); }
                best = best.max(est(crate::widgets::GPU_AUTO_LABEL));
            }
            DropdownKind::GameProcessPicker => best = est("选择窗口"),
            DropdownKind::UiFont => {
                best = est("系统默认");
                for lbl in self.font_choices.iter().take(40) { best = best.max(est(lbl)); }
            }
            _ => {
                for &lbl in kind.options() { best = best.max(est(lbl)); }
            }
        }
        best.ceil().clamp(68.0, max_w.max(68.0))
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_dropdown_row(
        &mut self,
        row: Rect,
        icon: IconKind,
        title: &str,
        sub: &str,
        kind: DropdownKind,
        label: &str,
        reset: Option<ResetField>,
        clip: Option<(f32, f32)>,
        cfg: &AppConfig,
        theme: &Theme,
    ) {
        let right_pad = if reset.is_some() { 38.0 } else { 14.0 };
        let dd_w = self.dropdown_width(kind, (row.w * 0.46).min(310.0));
        draw_setting_row_header(
            &self.dc, &mut self.svg, row, icon, title, sub, theme,
            &self.fmt_row_title, &self.fmt_row_sub, dd_w + right_pad + 8.0,
        );
        let dd = Rect { x: row.x + row.w - right_pad - dd_w, y: row.y + (row.h - 26.0) * 0.5, w: dd_w, h: 26.0 };
        if let Some(cr) = clip.map_or(Some(dd), |(t, b)| clip_rect_y(dd, t, b)) {
            self.zones.push(HitZone { id: ControlId::Dropdown(kind), rect: cr });
        }
        draw_dropdown(
            &self.dc, &mut self.svg, dd, label,
            self.open_dropdown.is_some_and(|(k, _)| k == kind),
            self.hovered == Some(ControlId::Dropdown(kind)),
            theme, &self.fmt_nav,
        );
        if let Some(field) = reset {
            self.push_reset_btn_clipped(row, field, cfg, theme, clip.map_or(0.0, |(t, _)| t));
        }
    }

    fn draw_inline_dropdown(&mut self, rect: Rect, kind: DropdownKind, label: &str, clip: Option<(f32, f32)>, theme: &Theme) {
        if let Some(cr) = clip.map_or(Some(rect), |(t, b)| clip_rect_y(rect, t, b)) {
            self.zones.push(HitZone { id: ControlId::Dropdown(kind), rect: cr });
        }
        draw_dropdown(
            &self.dc, &mut self.svg, rect, label,
            self.open_dropdown.is_some_and(|(k, _)| k == kind),
            self.hovered == Some(ControlId::Dropdown(kind)),
            theme, &self.fmt_nav,
        );
    }

    fn draw_scrollbar_thumb(&self, view_top: f32, view_h: f32, content_h: f32, theme: &Theme) {
        if self.max_scroll_y <= 0.5 { return; }
        let track_h = view_h - 8.0;
        let thumb_h = (track_h * (view_h / content_h)).clamp(28.0, track_h);
        let frac = (self.scroll_y / self.max_scroll_y).clamp(0.0, 1.0);
        fill_rr(&self.dc, Rect { x: SETTINGS_W_DIP - 7.0, y: view_top + 4.0 + (track_h - thumb_h) * frac, w: 3.5, h: thumb_h }, 1.75, theme.hover_bg);
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_style_tile(&mut self, tr: Rect, id: ControlId, title: &str, sub: &str, selected: bool, clip: Option<(f32, f32)>, theme: &Theme) {
        if let Some(cr) = clip.map_or(Some(tr), |(t, b)| clip_rect_y(tr, t, b)) {
            self.zones.push(HitZone { id, rect: cr });
        }
        let bg = if selected { theme.active_bg } else if self.hovered == Some(id) { theme.hover_bg } else { theme.pill_bg };
        fill_rr(&self.dc, tr, 6.0, bg);
        draw_text_s(&self.dc, title, &self.fmt_row_title, Rect { x: tr.x + 12.0, y: tr.y + 5.0, w: tr.w - 32.0, h: 16.0 }, theme.text_primary);
        draw_text_s(&self.dc, sub, &self.fmt_row_sub, Rect { x: tr.x + 12.0, y: tr.y + 22.0, w: tr.w - 24.0, h: 14.0 }, theme.text_secondary);
        if selected {
            self.svg.draw(&self.dc, IconKind::Check, tr.x + tr.w - 16.0, tr.y + 14.0, 12.5, theme.icon_primary, 0.95);
        }
    }

    fn push_reset_btn(&mut self, row: Rect, field: ResetField, cfg: &AppConfig, theme: &Theme) {
        self.push_reset_btn_clipped(row, field, cfg, theme, 0.0);
    }

    fn push_reset_btn_clipped(
        &mut self,
        row: Rect,
        field: ResetField,
        cfg: &AppConfig,
        theme: &Theme,
        clip_top: f32,
    ) {
        let rb = Rect {
            x: row.x + row.w - 30.0,
            y: row.y + (row.h - 22.0) * 0.5,
            w: 22.0,
            h: 22.0,
        };
        let id = ControlId::ResetParam(field);
        let clip_bottom = if clip_top > 0.0 { SETTINGS_H_DIP - 10.0 } else { SETTINGS_H_DIP };
        if let Some(cr) = clip_rect_y(rb, clip_top, clip_bottom) {
            self.zones.push(HitZone { id, rect: cr });
        }
        draw_reset_icon_btn(
            &self.dc,
            &mut self.svg,
            rb,
            field.is_modified(cfg),
            self.hovered == Some(id),
            theme,
        );
    }

    fn try_preview_alarm_sound(&mut self, cfg: &AppConfig) {
        if !cfg.clock_alarm_sound { return; }
        if cfg.clock_alarm_ringtone == crate::clock::AlarmRingtone::Custom {
            if cfg.clock_alarm_custom_path.is_empty() {
                self.alarm_audio_pick_status = "请先选择本地音频文件".to_string();
                crate::alarm_audio::stop_preview_sound();
                return;
            }
            if !std::path::Path::new(&cfg.clock_alarm_custom_path).is_file() {
                self.alarm_audio_pick_status = "所选音频文件不存在".to_string();
                crate::alarm_audio::stop_preview_sound();
                return;
            }
        }
        self.alarm_audio_pick_status.clear();
        crate::alarm_audio::play_alarm_sound(
            cfg.clock_alarm_ringtone,
            &cfg.clock_alarm_custom_path,
            cfg.clock_alarm_volume_percent,
            false,
        );
    }
}

#[inline]
fn clip_rect_y(r: Rect, clip_top: f32, clip_bottom: f32) -> Option<Rect> {
    let top = r.y.max(clip_top);
    let bottom = (r.y + r.h).min(clip_bottom);
    (bottom > top + 1.0).then_some(Rect { x: r.x, y: top, w: r.w, h: bottom - top })
}

impl Drop for SettingsWindow {
    fn drop(&mut self) {
        crate::alarm_audio::stop_preview_sound();
        crate::alarm_audio::cancel_audio_picker();
        self.svg.clear();
        unsafe {
            let _ = KillTimer(self.hwnd, SETTINGS_SIDEBAR_TIMER_ID);
            self.dc.SetTarget(None);
            let _ = self.dc.Flush(None, None);
            let _ = DestroyWindow(self.hwnd);
        }
    }
}

fn apply_slider_ratio(id: ControlId, ratio: f32, cfg: &mut AppConfig) -> bool {
    let r = clamp01(ratio);
    match id {
        ControlId::SliderBlur => {
            let v = (ACRYLIC_BLUR_MIN + r * (ACRYLIC_BLUR_MAX - ACRYLIC_BLUR_MIN)).round();
            if cfg.blur_strength != v {
                cfg.blur_strength = v;
                return true;
            }
        }
        ControlId::SliderOpacity => {
            let opacity =
                ACRYLIC_TINT_OPACITY_MIN + r * (ACRYLIC_TINT_OPACITY_MAX - ACRYLIC_TINT_OPACITY_MIN);
            let v = (opacity * 100.0).round() / 100.0;
            if cfg.glass_opacity != v {
                cfg.glass_opacity = v;
                return true;
            }
        }
        ControlId::SliderSolidOpacity => {
            let v = ((0.05 + r * 0.95) * 100.0).round() / 100.0;
            if (cfg.solid_opacity - v).abs() > 0.005 {
                cfg.solid_opacity = v;
                return true;
            }
        }
        ControlId::SliderLiquidGlassBgOpacity => {
            let raw = LIQUID_GLASS_BG_OPACITY_MIN
                + r * (LIQUID_GLASS_BG_OPACITY_MAX - LIQUID_GLASS_BG_OPACITY_MIN);
            let v = (raw * 100.0).round() / 100.0;
            if (cfg.liquid_glass_bg_opacity - v).abs() > 0.005 {
                cfg.liquid_glass_bg_opacity = v;
                return true;
            }
        }
        ControlId::SliderLiquidGlassSpecular => {
            let raw = LIQUID_GLASS_SPECULAR_MIN
                + r * (LIQUID_GLASS_SPECULAR_MAX - LIQUID_GLASS_SPECULAR_MIN);
            let v = (raw * 100.0).round() / 100.0;
            if (cfg.liquid_glass_specular_strength - v).abs() > 0.005 {
                cfg.liquid_glass_specular_strength = v;
                return true;
            }
        }
        ControlId::SliderLiquidGlassRefraction => {
            let raw = LIQUID_GLASS_REFRACTION_MIN
                + r * (LIQUID_GLASS_REFRACTION_MAX - LIQUID_GLASS_REFRACTION_MIN);
            let v = (raw * 100.0).round() / 100.0;
            if (cfg.liquid_glass_refraction_strength - v).abs() > 0.005 {
                cfg.liquid_glass_refraction_strength = v;
                return true;
            }
        }
        ControlId::SliderLiquidGlassMagnify => {
            let raw = LIQUID_GLASS_MAGNIFY_MIN
                + r * (LIQUID_GLASS_MAGNIFY_MAX - LIQUID_GLASS_MAGNIFY_MIN);
            let v = (raw * 100.0).round() / 100.0;
            if (cfg.liquid_glass_magnify_scale - v).abs() > 0.005 {
                cfg.liquid_glass_magnify_scale = v;
                return true;
            }
        }
        ControlId::SliderTopOffset => {
            let v = (r * 48.0).round();
            if cfg.island_position == IslandPosition::Bottom {
                if (cfg.bottom_offset - v).abs() > 0.1 {
                    cfg.bottom_offset = v;
                    return true;
                }
            } else if (cfg.top_offset - v).abs() > 0.1 {
                cfg.top_offset = v;
                return true;
            }
        }
        ControlId::SliderExpandedWidth => {
            let v = (280.0 + r * 80.0).round();
            if (cfg.expanded_width - v).abs() > 0.1 {
                cfg.expanded_width = v;
                return true;
            }
        }
        ControlId::SliderStiffness => {
            let v = (160.0 + r * 300.0).round();
            if (cfg.spring_stiffness - v).abs() > 0.1 {
                cfg.spring_stiffness = v;
                return true;
            }
        }
        ControlId::SliderBounce => {
            let v = (r * MAX_SPRING_BOUNCE as f32).round() as u32;
            if cfg.spring_bounce != v {
                cfg.spring_bounce = v;
                return true;
            }
        }
        ControlId::SliderClockAlarmVolume => {
            let span = (crate::alarm_audio::ALARM_VOLUME_MAX
                - crate::alarm_audio::ALARM_VOLUME_MIN) as f32;
            let v = (crate::alarm_audio::ALARM_VOLUME_MIN as f32 + r * span).round() as u32;
            if cfg.clock_alarm_volume_percent != v {
                cfg.clock_alarm_volume_percent = v;
                return true;
            }
        }
        _ => {}
    }
    false
}

fn open_url(url: &str) {
    let wide = windows::core::HSTRING::from(url);
    unsafe {
        ShellExecuteW(None, w!("open"), &wide, None, None, SW_SHOW);
    }
}

fn system_transparency_enabled() -> bool {
    use windows::Win32::System::Registry::{RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_DWORD};
    let mut val = 1u32;
    let mut len = std::mem::size_of::<u32>() as u32;
    let ok = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            w!("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize"),
            w!("EnableTransparency"),
            RRF_RT_REG_DWORD,
            None,
            Some(&mut val as *mut u32 as *mut _),
            Some(&mut len),
        )
        .is_ok()
    };
    !ok || val != 0
}

fn apply_window_glass_frame(hwnd: HWND, dark: bool, has_host_backdrop: bool) -> bool {
    let os = windows_version();
    let want_acrylic = system_transparency_enabled();
    unsafe {
        let margins = MARGINS {
            cxLeftWidth: -1,
            cxRightWidth: -1,
            cyTopHeight: -1,
            cyBottomHeight: -1,
        };
        let _ = DwmExtendFrameIntoClientArea(hwnd, &margins);

        let use_dark = BOOL(if dark { 1 } else { 0 });
        if DwmSetWindowAttribute(
            hwnd,
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            &use_dark as *const _ as *const _,
            std::mem::size_of::<BOOL>() as u32,
        )
        .is_err()
        {
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWINDOWATTRIBUTE(19),
                &use_dark as *const _ as *const _,
                std::mem::size_of::<BOOL>() as u32,
            );
        }

        if os.is_win11() {
            let corner = DWMWCP_ROUND.0;
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWA_WINDOW_CORNER_PREFERENCE,
                &corner as *const _ as *const _,
                std::mem::size_of::<i32>() as u32,
            );
        }

        if !want_acrylic {
            if !os.is_win11_22h2_or_newer() && !has_host_backdrop {
                set_win10_swca_acrylic(hwnd, false, 0);
            }
            return false;
        }

        if os.is_win11_22h2_or_newer() {
            let backdrop = DWMSBT_TRANSIENTWINDOW.0;
            let dwm_ok = DwmSetWindowAttribute(
                hwnd,
                DWMWA_SYSTEMBACKDROP_TYPE,
                &backdrop as *const _ as *const _,
                std::mem::size_of::<i32>() as u32,
            )
            .is_ok();
            dwm_ok || has_host_backdrop
        } else if has_host_backdrop {
            true
        } else {
            let tint = if dark { 0x5518_1818 } else { 0x55F2_F2F2 };
            set_win10_swca_acrylic(hwnd, true, tint)
        }
    }
}

fn format_lyric_offset(secs: f32) -> String {
    if secs.abs() < 0.05 {
        "0.0s".to_string()
    } else if secs > 0.0 {
        format!("+{:.1}s", secs)
    } else {
        format!("{:.1}s", secs)
    }
}

fn resolve_dynamic_choice_label(
    choices: &[(String, String)],
    selected_id: &str,
    auto_label: &'static str,
    missing_label: &'static str,
) -> (Cow<'static, str>, bool) {
    if selected_id.is_empty() {
        return (Cow::Borrowed(auto_label), false);
    }
    if let Some((_, label)) = choices
        .iter()
        .find(|(id, _)| !id.is_empty() && id.eq_ignore_ascii_case(selected_id))
    {
        (Cow::Owned(label.clone()), false)
    } else {
        (Cow::Borrowed(missing_label), true)
    }
}

fn browser_extension_install_status(browser_opened: bool, clipboard_copied: bool) -> &'static str {
    match (browser_opened, clipboard_copied) {
        (true, true) => "已复制路径并打开扩展页：开启开发者模式 → 加载已解压的扩展程序 → 粘贴路径",
        (true, false) => "已打开扩展页（路径未复制）：开启开发者模式 → 加载已解压的扩展程序 → 选择扩展目录",
        (false, true) => "已复制路径，请手动打开浏览器扩展页：开启开发者模式 → 加载已解压的扩展程序 → 粘贴路径",
        (false, false) => "已生成扩展，请手动打开浏览器扩展页：开启开发者模式 → 加载已解压的扩展程序 → 选择扩展目录",
    }
}

fn dynamic_choice_selected_index(choices: &[(String, String)], selected_id: &str) -> usize {
    if selected_id.is_empty() {
        0
    } else {
        choices
            .iter()
            .position(|(id, _)| !id.is_empty() && id.eq_ignore_ascii_case(selected_id))
            .unwrap_or(usize::MAX)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn auto_hide_dropdown_persists_modes_and_resets_without_losing_idle_content() {
        let mut cfg = AppConfig::default();
        cfg.idle_content = IdleContent::Time;
        let kind = DropdownKind::AutoHideAction;
        assert_eq!(kind.options(), &["切换至待机", "暂停媒体后隐藏", "无媒体时隐藏"]);
        assert_eq!(kind.selected_index(&cfg), 0);
        assert!(!ResetField::AutoHideAction.is_modified(&cfg));
        for index in [1, 2, 0] {
            assert!(kind.apply_index(index, &mut cfg));
            assert_eq!(kind.selected_index(&cfg), index);
            assert_eq!(cfg.auto_hide_action.keeps_idle(), index == 0);
            assert_eq!(ResetField::AutoHideAction.is_modified(&cfg), index != 0);
            let saved: AppConfig = serde_json::from_str(&serde_json::to_string(&cfg).unwrap()).unwrap();
            assert_eq!(kind.selected_index(&saved), index);
            assert!(!kind.apply_index(index, &mut cfg));
        }
        assert!(!kind.apply_index(3, &mut cfg));
        assert!(kind.apply_index(1, &mut cfg));
        assert!(ResetField::AutoHideAction.reset(&mut cfg));
        assert_eq!(kind.selected_index(&cfg), 0);
        assert_eq!(cfg.idle_content, IdleContent::Time);
    }

    #[test]
    fn acrylic_defaults_and_resets_match_the_slider_minimums() {
        let defaults = AppConfig::default();
        assert_eq!(defaults.blur_strength, 4.0);
        assert_eq!(defaults.glass_opacity, 0.35);

        let missing: AppConfig = serde_json::from_str("{}").unwrap();
        assert_eq!(missing.blur_strength, defaults.blur_strength);
        assert_eq!(missing.glass_opacity, defaults.glass_opacity);

        let mut cfg: AppConfig =
            serde_json::from_str(r#"{"blur_strength":22.0,"glass_opacity":0.72}"#).unwrap();
        cfg.sanitize();
        assert_eq!(cfg.blur_strength, 22.0);
        assert_eq!(cfg.glass_opacity, 0.72);
        assert!(apply_slider_ratio(ControlId::SliderBlur, 0.0, &mut cfg));
        assert!(apply_slider_ratio(ControlId::SliderOpacity, 0.0, &mut cfg));
        assert_eq!(cfg.blur_strength, defaults.blur_strength);
        assert_eq!(cfg.glass_opacity, defaults.glass_opacity);

        cfg.blur_strength = 4.05;
        cfg.glass_opacity = 0.353;
        assert!(ResetField::BlurStrength.reset(&mut cfg));
        assert!(ResetField::GlassOpacity.reset(&mut cfg));
        assert_eq!(cfg.blur_strength, defaults.blur_strength);
        assert_eq!(cfg.glass_opacity, defaults.glass_opacity);
    }

    #[test]
    fn side_position_and_idle_choice_round_trip_independently() {
        let mut cfg: AppConfig =
            serde_json::from_str(r#"{"island_position":"Bottom","idle_content":"Time"}"#).unwrap();
        let position = DropdownKind::IslandPosition;
        let idle = DropdownKind::SideIdleContent;
        assert_eq!(position.selected_index(&cfg), 1);
        assert_eq!(cfg.side_idle_content, SideIdleContent::Xiaoyu);
        for (index, side) in [(2, IslandPosition::Left), (3, IslandPosition::Right)] {
            assert!(position.apply_index(index, &mut cfg));
            assert_eq!(cfg.island_position, side);
            assert_eq!(position.selected_index(&cfg), index);
        }
        assert_eq!(idle.options(), &["小雨助手", "空白"]);
        assert!(idle.apply_index(1, &mut cfg));
        let saved: AppConfig = serde_json::from_str(&serde_json::to_string(&cfg).unwrap()).unwrap();
        assert_eq!(saved.island_position, IslandPosition::Right);
        assert_eq!(saved.side_idle_content, SideIdleContent::Blank);
        assert_eq!(saved.idle_content, IdleContent::Time);
        assert!(ResetField::IdleContent.reset(&mut cfg));
        assert_eq!(cfg.side_idle_content, SideIdleContent::Xiaoyu);
        assert_eq!(cfg.idle_content, IdleContent::Time);
    }

    #[test]
    fn acrylic_border_opacity_options_match_saved_values_and_reset() {
        let mut cfg = AppConfig::default();
        let kind = DropdownKind::AcrylicBorderOpacity;
        assert_eq!(kind.options()[kind.selected_index(&cfg)], "30%");

        for (idx, &label) in kind.options().iter().enumerate() {
            assert!(kind.apply_index(idx, &mut cfg));
            assert_eq!(kind.selected_index(&cfg), idx);
            assert_eq!(format!("{}%", cfg.acrylic_border_opacity_percent), label);
        }
        assert!(!kind.apply_index(kind.options().len(), &mut cfg));
        assert!(ResetField::AcrylicBorder.reset(&mut cfg));
        assert_eq!(cfg.acrylic_border_opacity_percent, 30);

        cfg.material = GlassMaterial::Solid;
        assert!(!cfg.solid_border);
        assert_eq!(cfg.solid_border_opacity_percent, 10);
        assert!(kind.apply_index(4, &mut cfg));
        assert_eq!(cfg.solid_border_opacity_percent, 40);
        assert_eq!(cfg.acrylic_border_opacity_percent, 30);
        cfg.solid_border = true;
        assert!(ResetField::AcrylicBorder.is_modified(&cfg));
        assert!(ResetField::AcrylicBorder.reset(&mut cfg));
        assert!(!cfg.solid_border);
        assert_eq!(cfg.solid_border_opacity_percent, 10);

        cfg.material = GlassMaterial::LiquidGlass;
        assert!(!kind.apply_index(0, &mut cfg));
    }

    #[test]
    fn appearance_material_strip_places_liquid_glass_to_the_right_of_acrylic() {
        let cw = 552.0f32;
        let gap = 10.0f32;
        let card_w = (cw - gap * 2.0) / 3.0;
        let mats = [
            GlassMaterial::Solid,
            GlassMaterial::Acrylic,
            GlassMaterial::LiquidGlass,
        ];
        assert_eq!(mats[0].label_zh(), "实体纯色");
        assert_eq!(mats[1].label_zh(), "亚克力磨砂");
        assert_eq!(mats[2].label_zh(), "液态玻璃");
        assert!((card_w * 3.0 + gap * 2.0 - cw).abs() < 1e-4);
        assert!(card_w - 20.0 > 150.0, "3-column card text lane must fit concise subtitles");
    }

    #[test]
    fn liquid_glass_sliders_and_resets_apply_and_restore_defaults() {
        let mut cfg = AppConfig::default();
        let def = AppConfig::default();
        assert_eq!(cfg.liquid_glass_bg_opacity, 0.15);
        assert_eq!(cfg.liquid_glass_refraction_strength, 0.80);

        assert!(apply_slider_ratio(ControlId::SliderLiquidGlassBgOpacity, 0.5, &mut cfg));
        assert_eq!(cfg.liquid_glass_bg_opacity, 0.40);
        cfg.liquid_glass_bg_enabled = false;
        assert!(ResetField::LiquidGlassBg.reset(&mut cfg));
        assert!(cfg.liquid_glass_bg_enabled);
        assert_eq!(cfg.liquid_glass_bg_opacity, def.liquid_glass_bg_opacity);

        assert!(apply_slider_ratio(ControlId::SliderLiquidGlassSpecular, 1.0, &mut cfg));
        assert_eq!(cfg.liquid_glass_specular_strength, 1.0);
        assert!(ResetField::LiquidGlassSpecular.reset(&mut cfg));
        assert_eq!(cfg.liquid_glass_specular_strength, def.liquid_glass_specular_strength);

        assert!(apply_slider_ratio(ControlId::SliderLiquidGlassRefraction, 1.0, &mut cfg));
        assert_eq!(cfg.liquid_glass_refraction_strength, 1.0);
        assert!(ResetField::LiquidGlassRefraction.reset(&mut cfg));
        assert_eq!(cfg.liquid_glass_refraction_strength, def.liquid_glass_refraction_strength);

        assert!(cfg.liquid_glass_magnify_enabled);
        assert_eq!(cfg.liquid_glass_magnify_scale, 1.12);
        assert!(apply_slider_ratio(ControlId::SliderLiquidGlassMagnify, 0.5, &mut cfg));
        assert!(apply_slider_ratio(ControlId::SliderClockAlarmVolume, 0.0, &mut cfg));
        assert_eq!(cfg.clock_alarm_volume_percent, crate::alarm_audio::ALARM_VOLUME_MIN);
        assert!(apply_slider_ratio(ControlId::SliderClockAlarmVolume, 1.0, &mut cfg));
        assert_eq!(cfg.clock_alarm_volume_percent, crate::alarm_audio::ALARM_VOLUME_MAX);
        assert_eq!(cfg.liquid_glass_magnify_scale, 1.25);
        cfg.liquid_glass_magnify_enabled = false;
        assert!(ResetField::LiquidGlassMagnify.reset(&mut cfg));
        assert!(cfg.liquid_glass_magnify_enabled);
        assert_eq!(cfg.liquid_glass_magnify_scale, def.liquid_glass_magnify_scale);
    }

    #[test]
    fn idle_datetime_dropdown_and_reset_work_independently() {
        let mut cfg = AppConfig::default();
        assert_eq!(cfg.idle_time_style, IdleTimeStyle::MonthDayCn);
        assert!(cfg.use_24h_time);

        let style_dd = DropdownKind::IdleTimeStyle;
        assert_eq!(style_dd.options().len(), 8);
        assert_eq!(style_dd.selected_index(&cfg), 0);

        for (idx, expected) in [
            (0, IdleTimeStyle::MonthDayCn),
            (1, IdleTimeStyle::MonthDayCnSeconds),
            (2, IdleTimeStyle::YearMonthDaySlash),
            (3, IdleTimeStyle::MonthDaySlash),
            (4, IdleTimeStyle::YearMonthDayDash),
            (5, IdleTimeStyle::MonthDayWeek),
            (6, IdleTimeStyle::TimeOnly),
            (7, IdleTimeStyle::TimeSecondsOnly),
        ] {
            if idx == 0 {
                assert!(!style_dd.apply_index(idx, &mut cfg));
            } else {
                assert!(style_dd.apply_index(idx, &mut cfg));
            }
            assert_eq!(cfg.idle_time_style, expected);
            assert_eq!(style_dd.selected_index(&cfg), idx);
        }
        assert!(!style_dd.apply_index(8, &mut cfg));

        assert!(DropdownKind::TimeFormat.apply_index(1, &mut cfg));
        assert!(!cfg.use_24h_time);

        let saved: AppConfig = serde_json::from_str(&serde_json::to_string(&cfg).unwrap()).unwrap();
        assert_eq!(saved.idle_time_style, IdleTimeStyle::TimeSecondsOnly);
        assert!(!saved.use_24h_time);

        assert!(!ResetField::IdleContent.is_modified(&cfg));
        assert!(ResetField::IdleDateTime.is_modified(&cfg));
        assert!(ResetField::IdleDateTime.reset(&mut cfg));
        assert_eq!(cfg.idle_time_style, IdleTimeStyle::MonthDayCn);
        assert!(cfg.use_24h_time);
    }

    #[test]
    fn all_interactive_controls_use_hand_cursor() {
        for id in [
            ControlId::ToggleClockWidget,
            ControlId::ToggleAiQuotaWidget,
            ControlId::ToggleClockAlarmSound,
            ControlId::BtnClockAlarmPreview,
            ControlId::BtnClockAlarmPickFile,
            ControlId::SliderClockAlarmVolume,
            ControlId::Dropdown(DropdownKind::ClockAlarmRingtone),
            ControlId::BtnClockCityToggle("tokyo"),
            ControlId::ToggleClockPomoAutoNext,
            ControlId::ToggleStartAtSignIn,
            ControlId::Dropdown(DropdownKind::FullscreenBehavior),
            ControlId::Dropdown(DropdownKind::GameProcessPicker),
            ControlId::ToggleHideFromCapture,
            ControlId::ToggleCalendarWidget,
            ControlId::Dropdown(DropdownKind::ClockStyle),
            ControlId::Dropdown(DropdownKind::AiQuotaStyle),
            ControlId::SliderExpandedWidth,
            ControlId::BtnResetDefaults,
        ] {
            assert_eq!(SettingsWindow::cursor_for_control(Some(id), false, false), 1, "{:?} must use hand cursor", id);
        }
        assert_eq!(SettingsWindow::cursor_for_control(None, false, false), 0);
        assert_eq!(SettingsWindow::cursor_for_control(Some(ControlId::TitleBar), false, false), 0);
        assert_eq!(SettingsWindow::cursor_for_control(Some(ControlId::SidebarGrip(WidgetKind::Clock)), false, false), 2);
        assert_eq!(SettingsWindow::cursor_for_control(Some(ControlId::SearchInput), false, false), 3);
        assert_eq!(SettingsWindow::cursor_for_control(Some(ControlId::InputWeather(WeatherInputField::CityQuery)), false, false), 3);
    }

    #[test]
    fn dynamic_choice_selected_index_handles_default_match_and_missing() {
        let choices = vec![
            (String::new(), "自动".to_string()),
            ("10de:28e0:10000001:01#0".to_string(), "RTX 4060".to_string()),
            ("8086:46a6:10000001:01#0".to_string(), "Iris Xe".to_string()),
        ];
        assert_eq!(dynamic_choice_selected_index(&choices, ""), 0);
        assert_eq!(
            dynamic_choice_selected_index(&choices, "10DE:28E0:10000001:01#0"),
            1
        );
        assert_eq!(
            dynamic_choice_selected_index(&choices, "8086:46a6:10000001:01#0"),
            2
        );
        assert_eq!(
            dynamic_choice_selected_index(&choices, "missing:id"),
            usize::MAX
        );
    }

    #[test]
    fn browser_extension_install_status_covers_open_and_copy_outcomes() {
        let both = browser_extension_install_status(true, true);
        let open_only = browser_extension_install_status(true, false);
        let copy_only = browser_extension_install_status(false, true);
        let neither = browser_extension_install_status(false, false);

        assert!(both.contains("已复制路径并打开扩展页") && both.contains("粘贴路径"));
        assert!(open_only.contains("已打开扩展页") && open_only.contains("路径未复制") && open_only.contains("选择扩展目录"));
        assert!(copy_only.contains("已复制路径") && copy_only.contains("手动打开浏览器扩展页") && copy_only.contains("粘贴路径"));
        assert!(neither.contains("已生成扩展") && neither.contains("手动打开浏览器扩展页") && neither.contains("选择扩展目录"));

        // 校验全部 4 种状态均具备英文 DICT 词条，且简/繁/英在设置列副标题实际可用宽度内均不发生截断
        // 直接以 DirectWrite 创建默认/最大字号格式，避免改动全局字体状态导致并行单测竞态
        let gpu = GpuContext::new().expect("GpuContext init");
        let content_x = RAIL_INSET + RAIL_W + 20.0;
        let content_w = SETTINGS_W_DIP - content_x - 20.0;
        let tw = (content_w - 46.0 - 122.0).max(80.0);
        for font_size in [11.7f32, 11.85f32] {
            let fmt_sub = unsafe {
                gpu.dwrite_factory
                    .CreateTextFormat(
                        w!("Microsoft YaHei UI"),
                        None,
                        DWRITE_FONT_WEIGHT_NORMAL,
                        windows::Win32::Graphics::DirectWrite::DWRITE_FONT_STYLE_NORMAL,
                        windows::Win32::Graphics::DirectWrite::DWRITE_FONT_STRETCH_NORMAL,
                        font_size,
                        w!("zh-CN"),
                    )
                    .expect("CreateTextFormat")
            };
            for raw in [both, open_only, copy_only, neither] {
                let en = crate::i18n::lookup_en(raw)
                    .unwrap_or_else(|| panic!("missing EN i18n DICT entry for {raw:?}"));
                let tw_text = crate::i18n::to_zh_tw(raw);
                for (lang, txt) in [("zh-CN", raw), ("zh-TW", tw_text.as_ref()), ("en-US", en)] {
                    let w = measure_single_line_width(&gpu.dwrite_factory, txt, &fmt_sub);
                    assert!(
                        w <= tw,
                        "font_size={font_size} lang={lang}: width {w:.1} exceeds subtitle width {tw:.1} for {txt:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn brand_header_fits_at_max_font_size_and_wide_fonts() {
        let gpu = GpuContext::new().expect("GpuContext init");
        for family in ["", "Microsoft YaHei UI", "Consolas", "Courier New", "Verdana"] {
            for size in [
                crate::config::UI_FONT_SIZE_PX_MIN,
                crate::config::UI_FONT_SIZE_PX_DEFAULT,
                crate::config::UI_FONT_SIZE_PX_MAX,
            ] {
                crate::gfx::set_ui_font(family, size);
                let ([fmt_brand, _, _, _, _, _, _, _, _, _, fmt_brand_ver], m) =
                    create_settings_text_formats(&gpu).expect("create_settings_text_formats");
                let brand_w = measure_single_line_width(&gpu.dwrite_factory, "Wacisland", &fmt_brand);
                let ver_w = measure_single_line_width(&gpu.dwrite_factory, brand_version_text(), &fmt_brand_ver);
                assert!(
                    brand_w <= m.text_w,
                    "family={family:?} size={size}: brand width {brand_w:.1} exceeds {:.1}",
                    m.text_w
                );
                assert!(
                    BRAND_TEXT_X_OFF + brand_w <= m.ver_x_off + 0.5,
                    "family={family:?} size={size}: brand overlaps version pill"
                );
                assert!(
                    m.ver_pill_w >= ver_w + 6.0,
                    "family={family:?} size={size}: ver_pill_w={:.1} ver_w={ver_w:.1}",
                    m.ver_pill_w
                );
                assert!(
                    m.ver_x_off + m.ver_pill_w <= RAIL_W - BRAND_RIGHT_PAD + 0.5,
                    "family={family:?} size={size}: version pill overflows rail"
                );
            }
        }
        crate::gfx::set_ui_font("", crate::config::UI_FONT_SIZE_PX_DEFAULT);
    }
}
