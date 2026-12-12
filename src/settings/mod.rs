pub mod components;
mod input;
mod sidebar;
mod search;

use input::{
    read_clipboard_unicode, text_backspace, text_delete_forward, text_insert_str, text_move_caret,
    text_selected_slice, text_selection_range, write_clipboard_unicode,
};

use std::time::{Duration, Instant};

use windows::core::{w, HSTRING, Result};
use windows::Win32::Foundation::{BOOL, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Direct2D::Common::{D2D1_COLOR_F, D2D_RECT_F};
use windows::Win32::Graphics::Direct2D::{
    ID2D1Bitmap1, ID2D1DeviceContext5, D2D1_ANTIALIAS_MODE_PER_PRIMITIVE,
    D2D1_TEXT_ANTIALIAS_MODE_DEFAULT,
};
use windows::Win32::Graphics::DirectWrite::{
    IDWriteTextFormat, DWRITE_FONT_WEIGHT_BOLD, DWRITE_FONT_WEIGHT_MEDIUM,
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
    CreateWindowExW, DestroyWindow, GetSystemMetrics, GetWindowRect, IsIconic, KillTimer,
    LoadCursorW, LoadIconW, RegisterClassExW, SetCursor, SetForegroundWindow, SetTimer, ShowWindow,
    HCURSOR, IDC_ARROW, IDC_HAND, IDC_IBEAM, IDC_SIZENS, SM_CXSCREEN, SM_CYSCREEN, SW_MINIMIZE, SW_RESTORE, SW_SHOW,
    WNDCLASSEXW, SetWindowPos, SWP_NOACTIVATE, SWP_NOZORDER, WS_EX_NOREDIRECTIONBITMAP, WS_POPUP,
    WS_VISIBLE, MessageBoxW, IDOK, MB_ICONWARNING, MB_OKCANCEL,
};

use crate::battery::{BatteryExpandedStyle, BatteryWidgetStyle};
use crate::calendar::{LocalScheduleItem, ScheduleRepeat};
use crate::clipboard::{ClipboardExpandedStyle, ClipboardWidgetStyle};
use crate::config::{
    AppConfig, AutoHideAction, CollapseTrigger, ExpandTrigger, GlassMaterial, IdleContent, IdleTimeStyle,
    IslandPosition, LyricSource, LyricSourceMode, LyricTransition, SideIdleContent, ThemeMode,
    ToastSound, WidgetExpandMode, ACRYLIC_BLUR_MAX, ACRYLIC_BLUR_MIN, ACRYLIC_BORDER_OPACITY_STEP,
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
use crate::media_enhance::{ProviderKind, BILIBILI_PORT, KUGOU_PORT, NETEASE_PORT};
use crate::physics::clamp01;
use crate::settings::components::{
    draw_action_button, draw_card, draw_danger_button, draw_dropdown, draw_dropdown_disabled,
    draw_dropdown_popup, draw_feature_tag, draw_material_card, draw_reset_icon_btn,
    draw_setting_row_header, draw_slider, draw_stepper_button, draw_text_s, draw_toggle,
    draw_toggle_disabled, fill_rr, stroke_rr, Theme,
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

pub const SETTINGS_W_DIP: f32 = 760.0;
pub const SETTINGS_H_DIP: f32 = 564.0;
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
    CalendarRepeat,
    CalendarDuration,
    ResourceGpu,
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
            Self::IslandPosition => &["顶部", "底部", "屏幕左边", "屏幕右边"],
            Self::TargetMonitor => &["跟随主显示器"],
            Self::SmtcSession => &["暂无活跃会话"],
            Self::LyricSourceMode => &["自动选择", "手动选择"],
            Self::LyricManualSource => &["QQ 音乐", "网易云音乐", "LRCLIB", "酷狗音乐", "酷我音乐"],
            Self::LyricTransition => &[
                "向上滑入滑出 + 模糊",
                "向上位移滑入滑出",
                "模糊过渡",
                "上滑位移 + 逐字滑入滑出",
                "上滑位移 + 逐字 + 模糊",
                "逐句轮播",
            ],
            Self::WeatherProvider => &[
                "Open-Meteo（免费免密钥）",
                "和风天气（需填写 Key）",
                "OpenWeatherMap（付费/需 Key）",
            ],
            Self::WeatherLocationMode => &["自动定位（出口 IP）", "手动指定城市"],
            Self::WeatherPrimaryLayout => &[
                "图标 + 温度（默认）",
                "城市 + 温度",
                "图标 + 城市 + 温度",
                "天气 + 温度",
                "图标 + 天气 + 温度",
                "城市 + 天气",
                "城市 + 天气 + 温度",
            ],
            Self::WeatherExtraMetric => &[
                "无附加数据",
                "附加湿度（%）",
                "附加风速（km/h）",
                "附加体感温度",
                "湿度 + 风速",
            ],
            Self::ResourceExpandedStyle => &[
                "光影三联卡（默认）",
                "核心矩阵 + 实时曲线",
                "三环光影仪表",
            ],
            Self::NetworkExpandedStyle => &[
                "双擎流光卡（默认）",
                "全景波形仪表",
                "极简速率 + 吞吐条",
            ],
            Self::WeatherExpandedStyle => &[
                "逐时气象卡",
                "多日温差趋势卡（默认）",
                "沉浸气象宫格",
            ],
            Self::ClipboardExpandedStyle => &["极简列表（默认）", "三列平面卡"],
            Self::BatteryExpandedStyle => &["四联电量环（默认）", "设备详情列表", "主从聚焦卡"],
            Self::ClipboardMaxItems => &["10 条", "20 条（默认）", "30 条", "50 条"],
            Self::ResourceExpandMode
            | Self::NetworkExpandMode
            | Self::WeatherExpandMode
            | Self::ClipboardExpandMode
            | Self::BatteryExpandMode
            | Self::CalendarExpandMode => &["可展开", "仅翻页", "不交互"],
            Self::CalendarRepeat => &["仅一次", "每天", "每周", "每月"],
            Self::CalendarDuration => &["单点提醒", "15 分钟", "30 分钟", "1 小时", "2 小时", "全天"],
            Self::ResourceGpu => &[crate::widgets::GPU_AUTO_LABEL],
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
                (cfg.acrylic_border_opacity_percent / ACRYLIC_BORDER_OPACITY_STEP) as usize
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
            Self::IslandPosition => IslandPosition::OPTIONS
                .iter()
                .position(|&position| position == cfg.island_position)
                .unwrap_or(0),
            Self::TargetMonitor => 0,
            Self::SmtcSession => 0,
            // Dynamic font list is resolved against SettingsWindow::font_choices.
            Self::UiFont => 0,
            Self::LyricSourceMode => {
                if cfg.lyrics_source_mode == LyricSourceMode::Auto { 0 } else { 1 }
            }
            Self::LyricManualSource => match cfg.lyrics_manual_source {
                LyricSource::QqMusic => 0,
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
                LyricTransition::LineCarousel => 5,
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
                if cfg.material != GlassMaterial::Acrylic || idx >= self.options().len() {
                    return false;
                }
                let percent = idx as u32 * ACRYLIC_BORDER_OPACITY_STEP;
                if cfg.acrylic_border_opacity_percent != percent {
                    cfg.acrylic_border_opacity_percent = percent;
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
            Self::IslandPosition => {
                let Some(&v) = IslandPosition::OPTIONS.get(idx) else {
                    return false;
                };
                if cfg.island_position != v {
                    cfg.island_position = v;
                    return true;
                }
            }
            Self::TargetMonitor | Self::SmtcSession | Self::ResourceGpu => {}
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
                    // Dual-line lyrics mode only exposes and selects "逐句轮播"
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
            // Handled by SettingsWindow::on_lbutton_down with dynamic/draft state.
            Self::UiFont | Self::CalendarRepeat | Self::CalendarDuration => {}
        }
        false
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResetField {
    StartAtSignIn,
    HideInFullscreen,
    HideFromCapture,
    AutoCheckUpdates,
    UiFont,
    ToastEnabled,
    ToastCometBorder,
    ToastSound,
    ToastVolume,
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
    MediaEnhance,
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
    ExpandTrigger,
    CollapseTrigger,
    MousePassthrough,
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
}

impl ResetField {
    fn is_modified(self, cfg: &AppConfig) -> bool {
        let def = AppConfig::default();
        match self {
            Self::StartAtSignIn => crate::desktop::starts_at_sign_in(),
            Self::HideInFullscreen => cfg.hide_in_fullscreen,
            Self::HideFromCapture => cfg.hide_from_capture,
            Self::AutoCheckUpdates => cfg.auto_check_updates != def.auto_check_updates,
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
            Self::PerformanceMode => cfg.performance_mode != def.performance_mode,
            Self::BlurStrength => cfg.blur_strength != def.blur_strength,
            Self::GlassOpacity => cfg.glass_opacity != def.glass_opacity,
            Self::AcrylicBorder => {
                cfg.acrylic_border != def.acrylic_border
                    || cfg.acrylic_border_opacity_percent != def.acrylic_border_opacity_percent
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
            Self::MediaEnhance => {
                cfg.media_enhance_enabled != def.media_enhance_enabled
                    || cfg.media_enhance_netease != def.media_enhance_netease
                    || cfg.media_enhance_kugou != def.media_enhance_kugou
                    || cfg.media_enhance_bilibili != def.media_enhance_bilibili
                    || cfg.media_enhance_dead_session != def.media_enhance_dead_session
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
            Self::ExpandTrigger => {
                cfg.expand_trigger != def.expand_trigger || cfg.expand_delay_ms != def.expand_delay_ms
            }
            Self::CollapseTrigger => {
                cfg.collapse_trigger != def.collapse_trigger
                    || cfg.collapse_delay_ms != def.collapse_delay_ms
            }
            Self::MousePassthrough => cfg.mouse_passthrough != def.mouse_passthrough,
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
        }
    }

    fn reset(self, cfg: &mut AppConfig) -> bool {
        if !self.is_modified(cfg) {
            return false;
        }
        let def = AppConfig::default();
        match self {
            Self::StartAtSignIn | Self::HideFromCapture => return false,
            Self::HideInFullscreen => cfg.hide_in_fullscreen = false,
            Self::AutoCheckUpdates => cfg.auto_check_updates = def.auto_check_updates,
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
            Self::PerformanceMode => cfg.performance_mode = def.performance_mode,
            Self::BlurStrength => cfg.blur_strength = def.blur_strength,
            Self::GlassOpacity => cfg.glass_opacity = def.glass_opacity,
            Self::AcrylicBorder => {
                cfg.acrylic_border = def.acrylic_border;
                cfg.acrylic_border_opacity_percent = def.acrylic_border_opacity_percent;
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
            Self::MediaEnhance => {
                cfg.media_enhance_enabled = def.media_enhance_enabled;
                cfg.media_enhance_netease = def.media_enhance_netease;
                cfg.media_enhance_kugou = def.media_enhance_kugou;
                cfg.media_enhance_bilibili = def.media_enhance_bilibili;
                cfg.media_enhance_dead_session = def.media_enhance_dead_session;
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
            Self::ExpandTrigger => {
                cfg.expand_trigger = def.expand_trigger;
                cfg.expand_delay_ms = def.expand_delay_ms;
            }
            Self::CollapseTrigger => {
                cfg.collapse_trigger = def.collapse_trigger;
                cfg.collapse_delay_ms = def.collapse_delay_ms;
            }
            Self::MousePassthrough => cfg.mouse_passthrough = def.mouse_passthrough,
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
    ToggleHideInFullscreen,
    ToggleHideFromCapture,
    ToggleAutoCheckUpdates,
    BtnCheckUpdates,
    ToggleToastEnabled,
    ToggleToastCometBorder,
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
    ToggleMediaEnhance,
    ToggleMediaEnhanceNetease,
    ToggleMediaEnhanceKugou,
    ToggleMediaEnhanceBilibili,
    ToggleMediaEnhanceDeadSession,
    BtnMediaEnhanceUpdate,
    BtnKugouRepair,
    ToggleLyricsEnabled,
    ToggleWordByWordLyrics,
    ToggleDualLineLyrics,
    ToggleMousePassthrough,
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
    /// Reorder a selected SMTC session: (row index, -1 = move up, +1 = move down).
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
    StartDragTitleBar,
    CloseRequested,
    CheckUpdates,
    MediaEnhanceUpdate,
    KugouRepair,
}

// All click mutations commit here, including early returns from dropdown/reset paths.
// Sliders retain their existing one-write-on-release behavior.
fn persist_click_change(action: SettingsAction, dragging_slider: bool, save: impl FnOnce()) {
    if matches!(action, SettingsAction::ConfigChanged) && !dragging_slider { save(); }
}

/// One-time-per-enable usage declaration (similar to the NPS media plugin disclaimer):
/// auto takeover restarts clients with a local debugging port and may request UAC to patch
/// KuGou's DLL, so the user must explicitly acknowledge before the feature turns on.
fn media_enhance_disclaimer(parent: HWND) -> bool {
    let text = "开启「媒体增强」后，Wacisland 会：\n\n\
        · 自动重启正在运行的网易云音乐 / 哔哩哔哩，并为它们开启本机 CDP 调试端口；\n\
        · 自动重启可能让客户端短暂闪退或启动失败：遇到时请等待系统自动拉起；\n\
        · 若等待后仍无法拉起，请提交 issue，并先关闭「媒体增强」后手动启动软件；\n\
        · 在需要时请求管理员权限，为酷狗音乐的 libcef.dll 打补丁（修改前自动备份，失败回滚）；\n\
        · 这些调试端口对本机其它程序可见，存在播放信息被本机程序读取的风险。\n\n\
        该功能只为三家客户端补充精确播放时间轴与 B 站死会话判定，\n\
        标题、封面、播放控制等仍走系统媒体会话。\n\n\
        确认了解以上行为后再开启。是否继续？";
    unsafe {
        MessageBoxW(
            parent,
            &HSTRING::from(text),
            &HSTRING::from("媒体增强 · 使用声明"),
            MB_OKCANCEL | MB_ICONWARNING,
        )
        .0 == IDOK.0
    }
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

/// On-demand modern Fluent 2 / Glass Settings Window.
/// Completely destroyed when closed -> 0 bytes resident RAM when idle!
/// Builds all settings-window text formats from the current shared UI font.
/// Kept in one place so a runtime font change can rebuild every cached format.
fn create_settings_text_formats(gpu: &GpuContext) -> Result<[IDWriteTextFormat; 10]> {
    let display = windows_version().ui_display_font();
    let text = windows_version().ui_text_font();
    let make = |family, size, weight, align, ellipsis| gpu.create_text_format(
        family, size, weight, align, DWRITE_PARAGRAPH_ALIGNMENT_CENTER, ellipsis);
    Ok([
        make(display, 14.5, DWRITE_FONT_WEIGHT_BOLD, DWRITE_TEXT_ALIGNMENT_LEADING, true)?,
        make("Microsoft YaHei UI", 18.0, DWRITE_FONT_WEIGHT_BOLD, DWRITE_TEXT_ALIGNMENT_LEADING, false)?,
        make("Microsoft YaHei UI", 12.8, DWRITE_FONT_WEIGHT_SEMI_BOLD, DWRITE_TEXT_ALIGNMENT_LEADING, true)?,
        make("Microsoft YaHei UI", 11.2, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_TEXT_ALIGNMENT_LEADING, true)?,
        make("Microsoft YaHei UI", 12.5, DWRITE_FONT_WEIGHT_MEDIUM, DWRITE_TEXT_ALIGNMENT_LEADING, false)?,
        make(text, 10.8, DWRITE_FONT_WEIGHT_SEMI_BOLD, DWRITE_TEXT_ALIGNMENT_CENTER, false)?,
        make("Microsoft YaHei UI", 10.2, DWRITE_FONT_WEIGHT_SEMI_BOLD, DWRITE_TEXT_ALIGNMENT_CENTER, false)?,
        make(display, 18.0, DWRITE_FONT_WEIGHT_BOLD, DWRITE_TEXT_ALIGNMENT_LEADING, true)?,
        make("Microsoft YaHei UI", 12.0, DWRITE_FONT_WEIGHT_SEMI_BOLD, DWRITE_TEXT_ALIGNMENT_CENTER, false)?,
        make("Microsoft YaHei UI", 12.0, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_TEXT_ALIGNMENT_LEADING, false)?,
    ])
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
    font_choices: Vec<String>,
    dropdown_scroll: usize,
    reset_confirm_pending: bool,
    last_dark_applied: bool,
    last_activity_at: Instant,
    last_tele_ws_tenth: u32,
    last_tele_priv_tenth: u32,
    last_tele_fps: u32,
    focused_input: Option<WeatherInputField>,
    input_caret: usize,
    input_anchor: usize,
    dragging_input: Option<(WeatherInputField, Rect)>,
    last_input_click: Option<(WeatherInputField, Instant)>,
    city_query_buf: String,
    city_candidates: Vec<WeatherCityCandidate>,
    city_search_pending: bool,
    city_search_status: String,
    city_search_slot: std::sync::Arc<std::sync::Mutex<Option<CitySearchResult>>>,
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
}

impl SettingsWindow {
    pub fn create(
        gpu: &GpuContext,
        comp_host: &CompositionHost,
        cfg: &AppConfig,
        wndproc: unsafe extern "system" fn(HWND, u32, WPARAM, LPARAM) -> LRESULT,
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

            let hwnd = CreateWindowExW(
                WS_EX_NOREDIRECTIONBITMAP,
                class_name,
                w!("Wacisland 设置"),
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
            apply_window_glass_frame(hwnd, is_dark, comp.has_host_backdrop);

            let [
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
            ] = create_settings_text_formats(gpu)?;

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
                font_choices: Vec::new(),
                font_gen: crate::gfx::ui_font_generation(),
                dropdown_scroll: 0,
                reset_confirm_pending: false,
                last_dark_applied: is_dark,
                last_activity_at: Instant::now(),
                last_tele_ws_tenth: 0,
                last_tele_priv_tenth: 0,
                last_tele_fps: 0,
                focused_input: None,
                input_caret: 0,
                input_anchor: 0,
                dragging_input: None,
                last_input_click: None,
                city_query_buf: cfg.weather_city_name.clone(),
                city_candidates: Vec::new(),
                city_search_pending: false,
                city_search_status: String::new(),
                city_search_slot: std::sync::Arc::new(std::sync::Mutex::new(None)),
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

    pub fn refresh_monitors(&mut self) {
        self.monitor_choices = crate::display::monitor_dropdown_choices();
    }

    fn refresh_gpus(&mut self) {
        self.gpu_choices = crate::widgets::gpu_dropdown_choices(&self.dxgi_factory);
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

    pub fn is_idle_for_trim(&self) -> bool {
        if unsafe { IsIconic(self.hwnd).as_bool() } {
            return true;
        }
        !self.sidebar.dragging && self.sidebar.floating.is_none()
            && self.dragging_slider.is_none()
            && self.open_dropdown.is_none()
            && self.last_activity_at.elapsed() >= Duration::from_secs(3)
    }

    pub fn on_mouse_wheel(&mut self, delta: i16) -> bool {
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
        if self.max_scroll_y <= 0.5 {
            return false;
        }
        let step = -(delta as f32 / 120.0) * 44.0;
        let next = (self.scroll_y + step).clamp(0.0, self.max_scroll_y);
        if (next - self.scroll_y).abs() > 0.1 {
            self.scroll_y = next;
            self.open_dropdown = None;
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
        // Avoid observer-effect redraw loops when idle trimming lowers working set.
        ws_tenth > self.last_tele_ws_tenth + 10
    }

    fn sync_telemetry_timer(&self) {
        unsafe {
            if self.city_search_pending {
                SetTimer(self.hwnd, SETTINGS_TELEMETRY_TIMER_ID, 150, None);
            } else if self.active_tab == SettingsTab::About {
                SetTimer(self.hwnd, SETTINGS_TELEMETRY_TIMER_ID, 2000, None);
            } else {
                let _ = KillTimer(self.hwnd, SETTINGS_TELEMETRY_TIMER_ID);
            }
        }
    }

    pub fn apply_cursor(&self) {
        if self.sidebar.dragging || matches!(self.hovered, Some(ControlId::SidebarGrip(_))) {
            unsafe { SetCursor(self.cursor_drag); }
            return;
        }
        let pointer = matches!(
            self.hovered,
            Some(
                ControlId::Nav(_)
                    | ControlId::SearchInput
                    | ControlId::SearchClear
                    | ControlId::SearchResult(_)
                    | ControlId::SidebarGrip(_)
                    | ControlId::MaterialCard(_)
                    | ControlId::ToggleToastEnabled
                    | ControlId::ToggleToastCometBorder
                    | ControlId::TogglePerformanceMode
                    | ControlId::ToggleAutoCheckUpdates
                    | ControlId::BtnCheckUpdates
                    | ControlId::ToggleTransitionBlur
                    | ControlId::ToggleAcrylicBorder
                    | ControlId::ToggleLiquidGlassBg
                    | ControlId::ToggleLiquidGlassSpecular
                    | ControlId::ToggleLiquidGlassRefraction
                    | ControlId::ToggleLiquidGlassMagnify
                    | ControlId::ToggleCoverAccent
                    | ControlId::ToggleAutoScale
                    | ControlId::ToggleCompactTitle
                    | ControlId::ToggleSmtcAutoSelect
                    | ControlId::ToggleVisualizer
                    | ControlId::ToggleMediaEnhance
                    | ControlId::ToggleMediaEnhanceNetease
                    | ControlId::ToggleMediaEnhanceKugou
                    | ControlId::ToggleMediaEnhanceBilibili
                    | ControlId::ToggleMediaEnhanceDeadSession
                    | ControlId::BtnMediaEnhanceUpdate
                    | ControlId::BtnKugouRepair
                    | ControlId::ToggleLyricsEnabled
                    | ControlId::ToggleWordByWordLyrics
                    | ControlId::ToggleDualLineLyrics
                    | ControlId::ToggleMousePassthrough
                    | ControlId::ToggleWidgetExpand
                    | ControlId::ToggleResourceWidget
                    | ControlId::ToggleResourceCpu
                    | ControlId::ToggleResourceGpu
                    | ControlId::ToggleResourceRam
                    | ControlId::SelectResourceStyle(_)
                    | ControlId::ToggleNetworkWidget
                    | ControlId::ToggleNetworkDownload
                    | ControlId::ToggleNetworkUpload
                    | ControlId::SelectNetworkStyle(_)
                    | ControlId::ToggleWeatherWidget
                    | ControlId::ToggleClipboardWidget
                    | ControlId::SelectClipboardStyle(_)
                    | ControlId::ToggleBatteryWidget
                    | ControlId::SelectBatteryStyle(_)
                    | ControlId::ToggleCalendarWidget
                    | ControlId::BtnCalendarToggleComposer
                    | ControlId::BtnCalendarCancelComposer
                    | ControlId::BtnCalendarFilter(_)
                    | ControlId::BtnCalendarAddSchedule
                    | ControlId::BtnCalendarEditSchedule(_)
                    | ControlId::BtnCalendarDeleteSchedule(_)
                    | ControlId::BtnWeatherSearchCity
                    | ControlId::SelectWeatherCity(_)
                    | ControlId::BtnWidgetOrderPrev(_)
                    | ControlId::BtnWidgetOrderNext(_)
                    | ControlId::BtnLyricOffsetMinus
                    | ControlId::BtnLyricOffsetPlus
                    | ControlId::BtnUiFontSizeMinus
                    | ControlId::BtnUiFontSizePlus
                    | ControlId::Dropdown(_)
                    | ControlId::DropdownOption(_, _)
                    | ControlId::SmtcSessionMove(_, _)
                    | ControlId::ResetParam(_)
                    | ControlId::SliderBlur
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
                    | ControlId::BtnOpenRepo
                    | ControlId::BtnOpenHomepage
                    | ControlId::BtnOpenBlog
                    | ControlId::BtnOpenConfigDir
                    | ControlId::BtnOpenLogFile
                    | ControlId::BtnResetDefaults
                    | ControlId::BtnMinimize
                    | ControlId::BtnClose
            )
        );
        let ibeam = self.dragging_input.is_some()
            || matches!(
                self.hovered,
                Some(ControlId::InputWeather(_) | ControlId::SearchInput)
            );
        unsafe {
            SetCursor(if ibeam {
                self.cursor_ibeam
            } else if pointer {
                self.cursor_hand
            } else {
                self.cursor_arrow
            });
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
        let scale = self.dpi / 96.0;
        let lx = x_px as f32 / scale;
        let ly = y_px as f32 / scale;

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
            _ => None,
        }
    }

    pub fn on_lbutton_down(
        &mut self, x_px: i32, y_px: i32, cfg: &mut AppConfig, island: HWND,
    ) -> SettingsAction {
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
            self.open_dropdown = None;
            self.reset_confirm_pending = false;
            self.focused_input = None;
            self.cal_delete_confirm = None;
            return SettingsAction::None;
        };

        if !matches!(hit, ControlId::SearchInput | ControlId::SearchClear) {
            self.search_focused = false;
        }
        if hit != ControlId::BtnResetDefaults {
            self.reset_confirm_pending = false;
        }
        // Any click outside the dropdown family dismisses the popup.
        if !matches!(
            hit,
            ControlId::Dropdown(_)
                | ControlId::DropdownOption(_, _)
                | ControlId::SmtcSessionMove(_, _)
        ) {
            self.open_dropdown = None;
        }

        // Reorder a selected SMTC target; the popup stays open for further edits.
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

        // If a dropdown popup is open, handle option selection or dismiss first
        if let ControlId::DropdownOption(kind, idx) = hit {
            // Manual SMTC sessions are multi-select: toggling a row keeps the popup
            // open so several targets can be picked in one pass.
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
                // Clicking the empty-state placeholder dismisses the popup.
                self.open_dropdown = None;
                return SettingsAction::None;
            }
            self.open_dropdown = None;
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
            if kind == DropdownKind::TargetMonitor {
                if let Some((mon_id, label)) = self.monitor_choices.get(idx) {
                    if !cfg.target_monitor_id.eq_ignore_ascii_case(mon_id) {
                        cfg.target_monitor_id = mon_id.clone();

                        logger::info(
                            "SETTINGS",
                            &format!(
                                "Target monitor -> {} ({})",
                                label,
                                if mon_id.is_empty() { "primary" } else { mon_id }
                            ),
                        );
                        return SettingsAction::ConfigChanged;
                    }
                }
                return SettingsAction::None;
            }
            if kind == DropdownKind::ResourceGpu {
                if let Some((gpu_id, label)) = self.gpu_choices.get(idx) {
                    if !cfg.resource_gpu_id.eq_ignore_ascii_case(gpu_id) {
                        cfg.resource_gpu_id = gpu_id.clone();

                        logger::info(
                            "SETTINGS",
                            &format!(
                                "Resource GPU -> {} ({})",
                                label,
                                if gpu_id.is_empty() { "auto" } else { gpu_id }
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
            if kind.apply_index(idx, cfg) {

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
                self.open_dropdown = None;
            } else if let Some(anchor) = self.slider_rect(hit) {
                if kind == DropdownKind::TargetMonitor {
                    self.refresh_monitors();
                } else if kind == DropdownKind::ResourceGpu {
                    self.refresh_gpus();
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
            self.open_dropdown = None;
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
                self.scroll_y = 0.0;
                self.sync_telemetry_timer();
                SettingsAction::None
            }
            ControlId::SidebarGrip(kind) => {
                self.sidebar.begin(kind, ly);
                self.sidebar_tick = Instant::now();
                unsafe { SetCapture(self.hwnd); }
                SettingsAction::None
            }
            ControlId::TitleBar => SettingsAction::StartDragTitleBar,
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
            ControlId::Nav(tab) => {
                self.search_highlight = None;
                self.search_text.clear();
                self.search_focused = false;
                self.open_dropdown = None;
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
            ControlId::ToggleHideInFullscreen => {
                cfg.hide_in_fullscreen = !cfg.hide_in_fullscreen;

                SettingsAction::ConfigChanged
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
            | ControlId::SliderBounce => {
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
                cfg.acrylic_border = !cfg.acrylic_border;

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
            ControlId::ToggleMediaEnhance => {
                if cfg.media_enhance_enabled {
                    cfg.media_enhance_enabled = false;
                } else if media_enhance_disclaimer(self.hwnd) {
                    cfg.media_enhance_enabled = true;
                } else {
                    return SettingsAction::None;
                }
                logger::info(
                    "SETTINGS",
                    &format!("Media enhancement -> {}", cfg.media_enhance_enabled),
                );
                SettingsAction::ConfigChanged
            }
            ControlId::ToggleMediaEnhanceNetease => {
                cfg.media_enhance_netease = !cfg.media_enhance_netease;
                logger::info(
                    "SETTINGS",
                    &format!("Media enhancement netease -> {}", cfg.media_enhance_netease),
                );
                SettingsAction::ConfigChanged
            }
            ControlId::ToggleMediaEnhanceKugou => {
                cfg.media_enhance_kugou = !cfg.media_enhance_kugou;
                logger::info(
                    "SETTINGS",
                    &format!("Media enhancement kugou -> {}", cfg.media_enhance_kugou),
                );
                SettingsAction::ConfigChanged
            }
            ControlId::ToggleMediaEnhanceBilibili => {
                cfg.media_enhance_bilibili = !cfg.media_enhance_bilibili;
                logger::info(
                    "SETTINGS",
                    &format!("Media enhancement bilibili -> {}", cfg.media_enhance_bilibili),
                );
                SettingsAction::ConfigChanged
            }
            ControlId::ToggleMediaEnhanceDeadSession => {
                cfg.media_enhance_dead_session = !cfg.media_enhance_dead_session;
                logger::info(
                    "SETTINGS",
                    &format!(
                        "Media enhancement dead-session -> {}",
                        cfg.media_enhance_dead_session
                    ),
                );
                SettingsAction::ConfigChanged
            }
            ControlId::BtnMediaEnhanceUpdate => SettingsAction::MediaEnhanceUpdate,
            ControlId::BtnKugouRepair => SettingsAction::KugouRepair,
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
            ControlId::ToggleMousePassthrough => {
                cfg.mouse_passthrough = !cfg.mouse_passthrough;

                logger::info(
                    "SETTINGS",
                    &format!("Mouse passthrough -> {}", cfg.mouse_passthrough),
                );
                SettingsAction::ConfigChanged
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
                    self.open_dropdown = None;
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
                    self.open_dropdown = None;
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
                    self.open_dropdown = None;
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
                    self.open_dropdown = None;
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
                    self.open_dropdown = None;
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
                    self.open_dropdown = None;
                    self.focused_input = None;
                    self.dragging_input = None;
                    self.cal_composer_open = false;
                    self.scroll_y = 0.0;
                }
                logger::info("SETTINGS", &format!("Calendar widget -> {}", next));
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
                    self.city_search_status = format!("已锁定城市：{}（{}）", cand.name, cand.subtitle);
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
                *cfg = AppConfig::default();

                logger::info("SETTINGS", "Reset all settings to defaults (double-confirmed)");
                SettingsAction::ConfigChanged
            }
        }
    }

    pub fn on_lbutton_up(&mut self, cfg: &mut AppConfig) -> bool {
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
        if self.dragging_slider.take().is_some() {
            self.last_activity_at = Instant::now();
            unsafe {
                let _ = ReleaseCapture();
            }
            cfg.save();
            return true;
        }
        false
    }

    pub fn cancel_sidebar_drag(&mut self, cfg: &AppConfig) -> bool {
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
            // Conditional controls stay discoverable without silently changing user preferences.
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
        for pad in (1..=5).rev() {
            let p = pad as f32;
            stroke_rr(&self.dc, Rect { x: row.x-p, y: row.y-p+1.0, w: row.w+2.0*p, h: row.h+2.0*p },
                6.0+p, 2.0, windows::Win32::Graphics::Direct2D::Common::D2D1_COLOR_F { a: 0.018*alpha, ..theme.accent });
        }
        stroke_rr(&self.dc, row, 6.0, 2.5,
            windows::Win32::Graphics::Direct2D::Common::D2D1_COLOR_F { a: alpha, ..theme.text_primary });
        unsafe { self.dc.PopAxisAlignedClip(); }
    }

    fn render_search_box(&mut self, theme: Theme) {
        let r = Rect { x: 8.0, y: 54.0, w: 156.0, h: 28.0 };
        fill_rr(&self.dc, r, 6.0, theme.hover_bg);
        stroke_rr(&self.dc, r, 6.0, 1.0, if self.search_focused { theme.accent } else { theme.card_border });
        self.svg.draw(&self.dc, IconKind::Search, 22.0, 68.0, 13.0, theme.icon_muted, 1.0);
        let text = if self.search_text.is_empty() { if self.search_focused { "|" } else { "搜索设置" } } else { &self.search_text };
        draw_text_s(&self.dc, text, &self.fmt_nav, Rect { x: 34.0, y: 54.0, w: 103.0, h: 28.0 }, theme.text_secondary);
        self.zones.push(HitZone { id: ControlId::SearchInput, rect: r });
        if !self.search_text.is_empty() {
            self.svg.draw(&self.dc, IconKind::Close, 150.0, 68.0, 11.0, theme.icon_muted, 1.0);
            self.zones.push(HitZone { id: ControlId::SearchClear, rect: Rect { x: 138.0, y: 54.0, w: 26.0, h: 28.0 } });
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
                | SettingsTab::WidgetCalendar => {
                    let kind = match tab {
                        SettingsTab::WidgetResource => WidgetKind::Resource,
                        SettingsTab::WidgetNetwork => WidgetKind::Network,
                        SettingsTab::WidgetWeather => WidgetKind::Weather,
                        SettingsTab::WidgetClipboard => WidgetKind::Clipboard,
                        SettingsTab::WidgetBattery => WidgetKind::Battery,
                        _ => WidgetKind::Calendar,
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
            let page = match tab { SettingsTab::General => "通用设置", SettingsTab::Appearance => "外观与材质", SettingsTab::Media => "媒体与待机", SettingsTab::Layout => "布局与交互", SettingsTab::About => "性能与关于", SettingsTab::WidgetResource => "资源监控", SettingsTab::WidgetNetwork => "网络监控", SettingsTab::WidgetWeather => "实时天气", SettingsTab::WidgetClipboard => "剪贴板", SettingsTab::WidgetBattery => "设备电量", SettingsTab::WidgetCalendar => "日历日程" };
            draw_text_s(&self.dc, &format!("{page} · {desc}"), &self.fmt_row_sub, Rect { x: r.x + 12.0, y: r.y + 27.0, w: r.w - 24.0, h: 20.0 }, theme.text_muted);
            self.zones.push(HitZone { id: ControlId::SearchResult(*index), rect: Rect { y: r.y.max(48.0), h: (r.y+r.h).min(SETTINGS_H_DIP-10.0)-r.y.max(48.0), ..r } });
        }
        unsafe { self.dc.PopAxisAlignedClip(); }
    }

    fn render_sidebar_features(&mut self, theme: Theme) {
        // Draw the lifted row last, above siblings and their hit zones.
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
            };
            let lift = if self.sidebar.floating == Some(kind) { self.sidebar.lift } else { 0.0 };
            let nr = Rect { x: 8.0, y: self.sidebar.y[kind.index()], w: 156.0, h: 30.0 };
            let active = self.active_tab == tab;
            let hovered = self.hovered == Some(ControlId::Nav(tab))
                || self.hovered == Some(ControlId::SidebarGrip(kind));
            if lift > 0.0 {
                // Small layered falloff avoids a blur bitmap/effect allocation.
                for pad in (1..=5).rev() {
                    let p = pad as f32;
                    fill_rr(&self.dc, Rect { x: nr.x - p, y: nr.y - p + 2.0,
                        w: nr.w + 2.0*p, h: nr.h + 2.0*p }, 6.0 + p,
                        windows::Win32::Graphics::Direct2D::Common::D2D1_COLOR_F {
                            a: 0.008 * lift, ..theme.accent });
                }
                fill_rr(&self.dc, nr, 6.0, if theme.dark { rgba(0.12,0.12,0.135,1.0) }
                    else { rgba(0.99,0.99,0.995,1.0) });
            }
            if active { fill_rr(&self.dc, nr, 5.0, theme.active_bg); }
            else if hovered { fill_rr(&self.dc, nr, 5.0, theme.hover_bg); }
            if active {
                fill_rr(&self.dc, Rect { x: nr.x + 1.5, y: nr.y + 7.5, w: 2.5, h: 15.0 },
                    1.25, theme.accent);
            }
            if lift > 0.0 {
                stroke_rr(&self.dc, nr, 6.0, 2.5,
                    windows::Win32::Graphics::Direct2D::Common::D2D1_COLOR_F {
                        a: lift, ..theme.text_primary });
            }
            self.svg.draw(&self.dc, icon, nr.x + 18.0, nr.y + 15.0, 14.0,
                if active { theme.icon_primary } else { theme.icon_muted }, 1.0);
            draw_text_s(&self.dc, kind.label_zh(), &self.fmt_nav,
                Rect { x: nr.x + 34.0, y: nr.y, w: nr.w - 62.0, h: nr.h },
                if active { theme.text_primary } else { theme.text_secondary });
            // Two rounded bars with a generous 26 DIP grab target; fade in/out over 0.2s on hover.
            let raw_alpha = self.sidebar.grip_alpha[kind.index()];
            if raw_alpha > 0.001 {
                let eased = raw_alpha * raw_alpha * (3.0 - 2.0 * raw_alpha);
                let grip_color = windows::Win32::Graphics::Direct2D::Common::D2D1_COLOR_F {
                    a: theme.text_muted.a * eased,
                    ..theme.text_muted
                };
                for offset in [-2.0, 2.0] {
                    fill_rr(&self.dc, Rect { x: nr.x + nr.w - 19.0,
                        y: nr.y + 14.3 + offset, w: 10.0, h: 1.4 }, 0.7, grip_color);
                }
            }
            self.zones.push(HitZone { id: ControlId::Nav(tab), rect: nr });
            self.zones.push(HitZone { id: ControlId::SidebarGrip(kind),
                rect: Rect { x: nr.x + nr.w - 26.0, y: nr.y, w: 26.0, h: nr.h } });
        }
    }

    /// Rebuilds cached DirectWrite formats when the shared UI font changed at runtime.
    fn refresh_text_formats(&mut self, gpu: &GpuContext) {
        let gen = crate::gfx::ui_font_generation();
        if self.font_gen == gen {
            return;
        }
        if let Ok([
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
        ]) = create_settings_text_formats(gpu)
        {
            self.font_gen = gen;
            self.fmt_brand = fmt_brand;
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
        unsafe {
            if moving || self.search_highlight.is_some() { SetTimer(self.hwnd, SETTINGS_SIDEBAR_TIMER_ID, 16, None); }
            else { let _ = KillTimer(self.hwnd, SETTINGS_SIDEBAR_TIMER_ID); }
        }
        self.resize_for_dpi(gpu, unsafe { GetDpiForWindow(self.hwnd) }, None);
        let Some(target_bitmap) = &self.target_bitmap else { return };
        let is_dark = cfg.is_dark_effective();
        if is_dark != self.last_dark_applied {
            apply_window_glass_frame(self.hwnd, is_dark, self._comp.has_host_backdrop);
            self.last_dark_applied = is_dark;
        }

        let _paint = components::PaintScope::begin(&self.dc);
        let theme = Theme::from_dark(is_dark);
        self.zones.clear();

        let (ws_mb, priv_mb) = get_process_memory_mb();
        self.last_tele_ws_tenth = (ws_mb * 10.0).round().max(0.0) as u32;
        self.last_tele_priv_tenth = (priv_mb * 10.0).round().max(0.0) as u32;
        self.last_tele_fps = current_fps.round().max(0.0) as u32;

        unsafe {
            self.dc.SetTarget(target_bitmap);
            self.dc.BeginDraw();
            self.dc.SetAntialiasMode(D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
            self.dc.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_DEFAULT);
            self.dc.Clear(Some(&rgba(0.0, 0.0, 0.0, 0.0)));

            // Translucent Acrylic glass overlay tint (crisp 8dp rounded on Win10)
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

            // --- Compact Left Navigation Rail (172 dp) ---
            let rail_w = 172.0;
            fill_rr(
                &self.dc,
                Rect {
                    x: 0.0,
                    y: 0.0,
                    w: rail_w,
                    h: SETTINGS_H_DIP,
                },
                0.0,
                theme.rail_bg,
            );
            // Vertical hairline separator
            fill_rr(
                &self.dc,
                Rect {
                    x: rail_w,
                    y: 0.0,
                    w: 1.0,
                    h: SETTINGS_H_DIP,
                },
                0.0,
                theme.divider,
            );

            // Draggable top titlebar hit zone
            self.zones.push(HitZone {
                id: ControlId::TitleBar,
                rect: Rect {
                    x: 0.0,
                    y: 0.0,
                    w: SETTINGS_W_DIP - 80.0,
                    h: 40.0,
                },
            });

            // Compact Brand Header inside rail
            self.svg.draw(
                &self.dc,
                IconKind::Brand,
                28.0,
                30.0,
                32.0,
                theme.accent_hex,
                1.0,
            );
            draw_text_s(
                &self.dc,
                "Wacisland",
                &self.fmt_brand,
                Rect {
                    x: 50.0,
                    y: 14.0,
                    w: 112.0,
                    h: 18.0,
                },
                theme.text_primary,
            );
            draw_text_s(
                &self.dc,
                concat!("v", env!("CARGO_PKG_VERSION"), " · Native"),
                &self.fmt_row_sub,
                Rect {
                    x: 50.0,
                    y: 31.0,
                    w: 112.0,
                    h: 14.0,
                },
                theme.text_muted,
            );

            // Section Header: "Wacisland"
            draw_text_s(
                &self.dc,
                "Wacisland",
                &self.fmt_row_sub,
                Rect {
                    x: 14.0,
                    y: 90.0,
                    w: rail_w - 28.0,
                    h: 14.0,
                },
                theme.text_muted,
            );

            // Nav items (tight 30dp rows, 5dp radius)
            let nav_items = [
                (SettingsTab::General, IconKind::Settings, "通用设置"),
                (SettingsTab::Appearance, IconKind::Palette, "外观与材质"),
                (SettingsTab::Media, IconKind::Music, "媒体与待机"),
                (SettingsTab::Layout, IconKind::Layout, "布局与交互"),
                (SettingsTab::About, IconKind::Gauge, "性能与关于"),
            ];
            self.render_search_box(theme);
            let nav_top = 110.0;
            let nav_step = 33.0;
            for (i, (tab, icon, label)) in nav_items.iter().enumerate() {
                let nr = Rect {
                    x: 8.0,
                    y: nav_top + (i as f32) * nav_step,
                    w: rail_w - 16.0,
                    h: 30.0,
                };
                self.zones.push(HitZone {
                    id: ControlId::Nav(*tab),
                    rect: nr,
                });
                let active = self.active_tab == *tab;
                let hovered = self.hovered == Some(ControlId::Nav(*tab));
                if active {
                    fill_rr(&self.dc, nr, 5.0, theme.active_bg);
                    fill_rr(
                        &self.dc,
                        Rect {
                            x: nr.x + 1.5,
                            y: nr.y + 7.5,
                            w: 2.5,
                            h: 15.0,
                        },
                        1.25,
                        theme.accent,
                    );
                } else if hovered {
                    fill_rr(&self.dc, nr, 5.0, theme.hover_bg);
                }
                self.svg.draw(
                    &self.dc,
                    *icon,
                    nr.x + 18.0,
                    nr.y + nr.h * 0.5,
                    14.0,
                    if active {
                        theme.icon_primary
                    } else {
                        theme.icon_muted
                    },
                    if active { 1.0 } else { 0.85 },
                );
                draw_text_s(
                    &self.dc,
                    label,
                    &self.fmt_nav,
                    Rect {
                        x: nr.x + 34.0,
                        y: nr.y,
                        w: nr.w - 40.0,
                        h: nr.h,
                    },
                    if active {
                        theme.text_primary
                    } else {
                        theme.text_secondary
                    },
                );
            }

            // Ultra-subtle hairline divider separating Wacisland core settings from Feature Zone
            let divider_y = nav_top + (nav_items.len() as f32) * nav_step + 7.0;
            let subtle_divider = windows::Win32::Graphics::Direct2D::Common::D2D1_COLOR_F {
                a: theme.divider.a * 0.65,
                ..theme.divider
            };
            fill_rr(
                &self.dc,
                Rect {
                    x: 14.0,
                    y: divider_y,
                    w: rail_w - 28.0,
                    h: 0.75,
                },
                0.0,
                subtle_divider,
            );

            // Section Header: "功能区"
            let feat_header_y = divider_y + 9.0;
            draw_text_s(
                &self.dc,
                "功能区",
                &self.fmt_row_sub,
                Rect {
                    x: 14.0,
                    y: feat_header_y,
                    w: rail_w - 28.0,
                    h: 14.0,
                },
                theme.text_muted,
            );

            self.render_sidebar_features(theme);

            // --- Window Caption Buttons (Top-Right, crisp 5dp) ---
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

            // --- Right Content Area (tight 18dp horizontal inset) ---
            let content_x = rail_w + 18.0;
            let content_w = SETTINGS_W_DIP - content_x - 18.0;

            let target_title = self.search_highlight.map(|(index, _, _)| match search::ITEMS[index].1 {
                "展开延迟" => "展开方式", "收缩延迟" => "收缩方式",
                "组件排序" => "灵动岛显示排序", title => title,
            });
            components::begin_search_trace(target_title);
            if !search::normalize(&self.search_text).is_empty() {
                self.render_search_results(content_x, content_w, theme, cfg);
            } else { match self.active_tab {
                SettingsTab::General => {
                    self.max_scroll_y = 0.0;
                    self.scroll_y = 0.0;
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
            }

            }

            let located = components::search_trace_rect();
            self.render_search_highlight(content_x, content_w, located, theme);

            // Render active floating dropdown popup LAST so it layers above all cards & intercepts clicks
            if let Some((kind, anchor)) = self.open_dropdown {
                // Multi-select list: selected sessions are shown first in priority
                // order, so the physical row order itself conveys the ranking.
                // Unselected sessions follow in discovery order.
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
                let dynamic_labels: Vec<String> = if kind == DropdownKind::SmtcSession {
                    if self.smtc_session_choices.is_empty() {
                        vec!["暂无活跃会话".to_string()]
                    } else {
                        display_order
                            .iter()
                            .map(|&i| self.smtc_session_choices[i].1.clone())
                            .collect()
                    }
                } else if kind == DropdownKind::TargetMonitor {
                    if self.monitor_choices.is_empty() {
                        vec!["跟随主显示器".to_string()]
                    } else {
                        self.monitor_choices
                            .iter()
                            .map(|(_, label)| label.clone())
                            .collect()
                    }
                } else if kind == DropdownKind::ResourceGpu {
                    if self.gpu_choices.is_empty() {
                        vec![crate::widgets::GPU_AUTO_LABEL.to_string()]
                    } else {
                        self.gpu_choices
                            .iter()
                            .map(|(_, label)| label.clone())
                            .collect()
                    }
                } else {
                    Vec::new()
                };
                let font_scroll = self.dropdown_scroll.min(self.font_choices.len().saturating_sub(12));
                let mut font_refs = [""; 12];
                let font_count = self.font_choices.len().min(12);
                for (slot, name) in font_refs.iter_mut().zip(self.font_choices.iter().skip(font_scroll)) {
                    *slot = name;
                }
                let label_refs: Vec<&str> = dynamic_labels.iter().map(String::as_str).collect();
                let options: &[&str] = if kind == DropdownKind::UiFont {
                    &font_refs[..font_count]
                } else if kind == DropdownKind::SmtcSession
                    || kind == DropdownKind::TargetMonitor
                    || kind == DropdownKind::ResourceGpu
                    || kind == DropdownKind::UiFont
                {
                    &label_refs
                } else if kind == DropdownKind::LyricTransition {
                    if cfg.dual_line_lyrics {
                        &kind.options()[5..6]
                    } else {
                        &kind.options()[..5]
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
                } else {
                    Vec::new()
                };
                let selected_idx = if kind == DropdownKind::SmtcSession {
                    multi_selected.first().copied().unwrap_or(usize::MAX)
                } else if kind == DropdownKind::CalendarRepeat {
                    ScheduleRepeat::ALL
                        .iter()
                        .position(|&r| r == self.cal_repeat_draft)
                        .unwrap_or(0)
                } else if kind == DropdownKind::CalendarDuration {
                    self.cal_duration_index()
                } else if kind == DropdownKind::TargetMonitor {
                    if cfg.target_monitor_id.is_empty() {
                        0
                    } else {
                        self.monitor_choices
                            .iter()
                            .position(|(id, _)| {
                                !id.is_empty() && id.eq_ignore_ascii_case(&cfg.target_monitor_id)
                            })
                            .unwrap_or(usize::MAX)
                    }
                } else if kind == DropdownKind::ResourceGpu {
                    if cfg.resource_gpu_id.is_empty() {
                        0
                    } else {
                        self.gpu_choices
                            .iter()
                            .position(|(id, _)| {
                                !id.is_empty() && id.eq_ignore_ascii_case(&cfg.resource_gpu_id)
                            })
                            .unwrap_or(usize::MAX)
                    }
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
                    // Fit all eleven values above the appearance row without covering its trigger.
                    23.0
                } else {
                    28.0
                };
                // Installed fonts can be hundreds of families: cap the popup to
                // 12 rows and scroll with the wheel (no visual scrollbar).
                let visible_count = if kind == DropdownKind::UiFont {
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
                let popup_h = visible_count as f32 * item_h + 6.0;
                let py = if anchor.y + anchor.h + 4.0 + popup_h <= SETTINGS_H_DIP - 8.0 {
                    anchor.y + anchor.h + 4.0
                } else {
                    (anchor.y - popup_h - 4.0).max(8.0)
                };
                let popup_w = if kind == DropdownKind::SmtcSession {
                    anchor.w.max(216.0)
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
                // When 2+ SMTC targets are selected, draw centered ↑/↓ reorder buttons.
                let show_reorder =
                    kind == DropdownKind::SmtcSession && multi_selected.len() > 1;
                let btn = 15.0;
                let gap = 2.0;
                let right = popup_rect.x + popup_rect.w - 7.0;
                if show_reorder {
                    let total = multi_selected.len();
                    for (row, &choice_idx) in display_order.iter().take(total).enumerate() {
                        let row_y = popup_rect.y + 3.0 + (row as f32) * item_h;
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
                    // Hit zones keep the original choices index as id so the
                    // click handlers stay valid after display reordering/scrolling.
                    let choice_idx = if kind == DropdownKind::SmtcSession {
                        display_order.get(row).copied().unwrap_or(row)
                    } else if kind == DropdownKind::UiFont {
                        scroll + row
                    } else {
                        row
                    };
                    self.zones.push(HitZone {
                        id: ControlId::DropdownOption(kind, choice_idx),
                        rect: Rect {
                            x: popup_rect.x + 3.0,
                            y: popup_rect.y + 3.0 + (row as f32) * item_h,
                            w: popup_rect.w - 6.0,
                            h: item_h,
                        },
                    });
                    if show_reorder && row < multi_selected.len() {
                        let row_y = popup_rect.y + 3.0 + (row as f32) * item_h;
                        // Push arrows AFTER the row zone so hit_test (reverse
                        // iteration) resolves arrows before the whole row.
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

            let _ = self.dc.EndDraw(None, None);
            // Non-blocking Present(0, 0): DWM composites on VSync without stalling UI input
            let _ = self.swap_chain.Present(0, DXGI_PRESENT(0));
            // Detach target between event-driven frames so idle GPU trimming can release scratch state
            self.dc.SetTarget(None);
        }
    }

    fn render_general_tab(&mut self, cx: f32, cw: f32, cfg: &AppConfig, theme: &Theme) {
        draw_text_s(
            &self.dc, "通用设置", &self.fmt_page_title,
            Rect { x: cx, y: 16.0, w: cw, h: 24.0 }, theme.text_primary,
        );
        let row_h = 46.0;
        let card = Rect { x: cx, y: 52.0, w: cw, h: row_h * 5.0 };
        draw_card(&self.dc, card, theme);
        let rows = [
            (
                IconKind::Power, "开机自启", "登录 Windows 后自动启动 Wacisland",
                ControlId::ToggleStartAtSignIn, ResetField::StartAtSignIn,
                crate::desktop::starts_at_sign_in(),
            ),
            (
                IconKind::Gauge, "性能模式",
                "开启后节能降帧并跳过离屏模糊",
                ControlId::TogglePerformanceMode, ResetField::PerformanceMode, cfg.performance_mode,
            ),
            (
                IconKind::Fullscreen, "全屏时隐藏", "全屏游戏、视频或独占全屏期间隐藏灵动岛，退出全屏后恢复",
                ControlId::ToggleHideInFullscreen, ResetField::HideInFullscreen, cfg.hide_in_fullscreen,
            ),
            (
                IconKind::CaptureOff, "截图时隐藏",
                if crate::desktop::supports_capture_exclusion() {
                    "从 Windows 屏幕捕获画面中排除灵动岛，桌面上仍可操作"
                } else {
                    "需要 Windows 10 2004 或更高版本"
                },
                ControlId::ToggleHideFromCapture, ResetField::HideFromCapture, cfg.hide_from_capture,
            ),
        ];
        for (i, (icon, title, description, control, reset, enabled)) in rows.into_iter().enumerate() {
            let row = Rect { y: card.y + row_h * i as f32, h: row_h, ..card };
            if i > 0 {
                self.draw_divider(card.x + 12.0, row.y, card.w - 24.0, theme);
            }
            draw_setting_row_header(
                &self.dc, &mut self.svg, row, icon, title, description,
                theme, &self.fmt_row_title, &self.fmt_row_sub, 88.0,
            );
            let toggle = Rect { x: row.x + row.w - 78.0, y: row.y + (row_h - 20.0) * 0.5, w: 38.0, h: 20.0 };
            self.zones.push(HitZone { id: control, rect: toggle });
            draw_toggle(&self.dc, toggle, enabled, self.hovered == Some(control), theme);
            self.push_reset_btn(row, reset, cfg, theme);
        }

        // One shared font keeps the island and settings typography consistent.
        // Size scaling stays inside the fixed capsule height envelope.
        let font_row = Rect { x: card.x, y: card.y + row_h * 4.0, w: card.w, h: row_h };
        self.draw_divider(card.x + 12.0, font_row.y, card.w - 24.0, theme);
        draw_setting_row_header(
            &self.dc, &mut self.svg, font_row, IconKind::Lyrics,
            "界面字体", "字形自动适配固定行高，即时生效",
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
        let dd_font = Rect {
            x: btn_minus.x - 148.0,
            y: font_row.y + (row_h - 26.0) * 0.5,
            w: 140.0,
            h: 26.0,
        };
        self.zones.push(HitZone { id: ControlId::BtnUiFontSizeMinus, rect: btn_minus });
        self.zones.push(HitZone { id: ControlId::BtnUiFontSizePlus, rect: btn_plus });
        self.zones.push(HitZone { id: ControlId::Dropdown(DropdownKind::UiFont), rect: dd_font });
        let font_label = if cfg.ui_font_family.is_empty() {
            "系统默认"
        } else {
            cfg.ui_font_family.as_str()
        };
        draw_dropdown(
            &self.dc, &mut self.svg, dd_font, font_label,
            matches!(self.open_dropdown, Some((DropdownKind::UiFont, _))),
            self.hovered == Some(ControlId::Dropdown(DropdownKind::UiFont)),
            theme, &self.fmt_nav,
        );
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

        let update_card = Rect { x: cx, y: card.y + card.h + 12.0, w: cw, h: row_h };
        draw_card(&self.dc, update_card, theme);
        let toggle = Rect {
            x: update_card.x + update_card.w - 78.0,
            y: update_card.y + (row_h - 20.0) * 0.5,
            w: 38.0,
            h: 20.0,
        };
        let button = Rect {
            x: toggle.x - 112.0,
            y: update_card.y + (row_h - 28.0) * 0.5,
            w: 100.0,
            h: 28.0,
        };
        draw_setting_row_header(
            &self.dc, &mut self.svg, update_card, IconKind::Update, "启动时自动检查更新",
            "发现新版时弹窗提示", theme, &self.fmt_row_title, &self.fmt_row_sub,
            update_card.x + update_card.w - button.x + 10.0,
        );
        self.zones.push(HitZone { id: ControlId::BtnCheckUpdates, rect: button });
        draw_action_button(
            &self.dc, &mut self.svg, button, IconKind::Update, "检查更新", false,
            self.hovered == Some(ControlId::BtnCheckUpdates), theme, &self.fmt_btn,
        );
        self.zones.push(HitZone { id: ControlId::ToggleAutoCheckUpdates, rect: toggle });
        draw_toggle(&self.dc, toggle, cfg.auto_check_updates, self.hovered == Some(ControlId::ToggleAutoCheckUpdates), theme);
        self.push_reset_btn(update_card, ResetField::AutoCheckUpdates, cfg, theme);

        // Collapse the notification rows when their master toggle is off.
        let toast_rows = if !cfg.toast_enabled {
            1.0
        } else if cfg.toast_sound == ToastSound::Mute {
            3.0
        } else {
            4.0
        };
        let card2 = Rect { x: cx, y: update_card.y + update_card.h + 12.0, w: cw, h: row_h * toast_rows };
        draw_card(&self.dc, card2, theme);

        let tr0 = Rect { x: card2.x, y: card2.y, w: card2.w, h: row_h };
        draw_setting_row_header(
            &self.dc, &mut self.svg, tr0, IconKind::Bell,
            "系统通知",
            "在灵动岛上以紧凑卡片显示 Windows 系统通知",
            theme, &self.fmt_row_title, &self.fmt_row_sub, 88.0,
        );
        let tt0 = Rect { x: tr0.x + tr0.w - 78.0, y: tr0.y + (row_h - 20.0) * 0.5, w: 38.0, h: 20.0 };
        self.zones.push(HitZone { id: ControlId::ToggleToastEnabled, rect: tt0 });
        draw_toggle(&self.dc, tt0, cfg.toast_enabled, self.hovered == Some(ControlId::ToggleToastEnabled), theme);
        self.push_reset_btn(tr0, ResetField::ToastEnabled, cfg, theme);

        if cfg.toast_enabled {
            let mut next_row = 1.0f32;
            self.draw_divider(card2.x + 12.0, card2.y + row_h * next_row, card2.w - 24.0, theme);

            let tr1 = Rect { x: card2.x, y: card2.y + row_h * next_row, w: card2.w, h: row_h };
            draw_setting_row_header(
                &self.dc, &mut self.svg, tr1, IconKind::BellRing,
                "通知提示音",
                "收到系统通知时播放的提示音",
                theme, &self.fmt_row_title, &self.fmt_row_sub, 182.0,
            );
            let dd_sound = Rect { x: tr1.x + tr1.w - 172.0, y: tr1.y + (row_h - 26.0) * 0.5, w: 132.0, h: 26.0 };
            self.zones.push(HitZone { id: ControlId::Dropdown(DropdownKind::ToastSound), rect: dd_sound });
            draw_dropdown(
                &self.dc, &mut self.svg, dd_sound,
                DropdownKind::ToastSound.options()[DropdownKind::ToastSound.selected_index(cfg)],
                matches!(self.open_dropdown, Some((DropdownKind::ToastSound, _))),
                self.hovered == Some(ControlId::Dropdown(DropdownKind::ToastSound)),
                theme, &self.fmt_nav,
            );
            self.push_reset_btn(tr1, ResetField::ToastSound, cfg, theme);
            next_row += 1.0;

            if cfg.toast_sound != ToastSound::Mute {
                self.draw_divider(card2.x + 12.0, card2.y + row_h * next_row, card2.w - 24.0, theme);

                let tr2 = Rect { x: card2.x, y: card2.y + row_h * next_row, w: card2.w, h: row_h };
                draw_setting_row_header(
                    &self.dc, &mut self.svg, tr2, IconKind::Volume,
                    "提示音音量",
                    "调节系统通知提示音的播放音量",
                    theme, &self.fmt_row_title, &self.fmt_row_sub, 182.0,
                );
                let dd_vol = Rect { x: tr2.x + tr2.w - 172.0, y: tr2.y + (row_h - 26.0) * 0.5, w: 132.0, h: 26.0 };
                self.zones.push(HitZone { id: ControlId::Dropdown(DropdownKind::ToastVolume), rect: dd_vol });
                draw_dropdown(
                    &self.dc, &mut self.svg, dd_vol,
                    DropdownKind::ToastVolume.options()[DropdownKind::ToastVolume.selected_index(cfg)],
                    matches!(self.open_dropdown, Some((DropdownKind::ToastVolume, _))),
                    self.hovered == Some(ControlId::Dropdown(DropdownKind::ToastVolume)),
                    theme, &self.fmt_nav,
                );
                self.push_reset_btn(tr2, ResetField::ToastVolume, cfg, theme);
                next_row += 1.0;
            }

            self.draw_divider(card2.x + 12.0, card2.y + row_h * next_row, card2.w - 24.0, theme);
            let tr_comet = Rect { x: card2.x, y: card2.y + row_h * next_row, w: card2.w, h: row_h };
            let comet_sub = if cfg.performance_mode {
                "性能模式下已自动关闭，关闭性能模式后可开启"
            } else {
                "收到系统通知时在灵动岛外侧显示彗星流光边框特效"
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
    }

    fn render_appearance_tab(&mut self, cx: f32, cw: f32, cfg: &AppConfig, theme: &Theme) {
        draw_text_s(
            &self.dc,
            "外观与材质",
            &self.fmt_page_title,
            Rect {
                x: cx,
                y: 16.0,
                w: cw,
                h: 24.0,
            },
            theme.text_primary,
        );
        draw_text_s(
            &self.dc,
            "Direct2D 1.3 + Windows.UI.Composition 原生 GPU 合成管线",
            &self.fmt_row_sub,
            Rect {
                x: cx,
                y: 42.0,
                w: cw,
                h: 16.0,
            },
            theme.text_muted,
        );

        // 3 Compact Material Preview Cards: Solid | Acrylic | LiquidGlass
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
                y: 66.0,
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

        // Material controls, theme and island scaling.
        let is_acrylic = cfg.material == GlassMaterial::Acrylic;
        let is_liquid_glass = cfg.material == GlassMaterial::LiquidGlass;
        let is_solid = cfg.material == GlassMaterial::Solid;
        let border_opacity_kind = DropdownKind::AcrylicBorderOpacity;
        if !is_acrylic && matches!(self.open_dropdown, Some((kind, _)) if kind == border_opacity_kind) {
            self.open_dropdown = None;
        }
        let material_rows = match cfg.material {
            GlassMaterial::Acrylic => 3.0,
            GlassMaterial::LiquidGlass => 4.0,
            GlassMaterial::Solid => 1.0,
        };
        let scale_rows = if cfg.auto_scale { 0.0 } else { 1.0 };
        let row_count = material_rows + 4.0 + scale_rows;
        let row_h = if row_count >= 9.0 { 41.0 } else { 44.0 };
        let card = Rect {
            x: cx,
            y: 176.0,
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
                "调节桌面实时高斯模糊半径",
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

            self.draw_divider(card.x + 12.0, card.y + row_h * idx, card.w - 24.0, theme);
            let r2 = Rect { x: card.x, y: card.y + row_h * idx, w: card.w, h: row_h };
            draw_setting_row_header(
                &self.dc, &mut self.svg, r2, IconKind::Droplet,
                "亚克力着墨浓度",
                "平衡背景通透度与前景文字的清晰对比度",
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

            self.draw_divider(card.x + 12.0, card.y + row_h * idx, card.w - 24.0, theme);
            let border_row = Rect {
                x: card.x,
                y: card.y + row_h * idx,
                w: card.w,
                h: row_h,
            };
            draw_setting_row_header(
                &self.dc,
                &mut self.svg,
                border_row,
                IconKind::Border,
                "亚克力边框",
                "调节灵动岛白色描边的透明度",
                theme,
                &self.fmt_row_title,
                &self.fmt_row_sub,
                168.0,
            );
            let border_toggle = Rect {
                x: border_row.x + border_row.w - 78.0,
                y: border_row.y + (row_h - 20.0) * 0.5,
                w: 38.0,
                h: 20.0,
            };
            let opacity_dropdown = Rect {
                x: border_toggle.x - 8.0 - 72.0,
                y: border_row.y + (row_h - 26.0) * 0.5,
                w: 72.0,
                h: 26.0,
            };
            let opacity_control = ControlId::Dropdown(border_opacity_kind);
            self.zones.push(HitZone {
                id: opacity_control,
                rect: opacity_dropdown,
            });
            draw_dropdown(
                &self.dc,
                &mut self.svg,
                opacity_dropdown,
                border_opacity_kind.options()[border_opacity_kind.selected_index(cfg)],
                matches!(self.open_dropdown, Some((kind, _)) if kind == border_opacity_kind),
                self.hovered == Some(opacity_control),
                theme,
                &self.fmt_nav,
            );
            self.zones.push(HitZone {
                id: ControlId::ToggleAcrylicBorder,
                rect: border_toggle,
            });
            draw_toggle(
                &self.dc,
                border_toggle,
                cfg.acrylic_border,
                self.hovered == Some(ControlId::ToggleAcrylicBorder),
                theme,
            );
            self.push_reset_btn(border_row, ResetField::AcrylicBorder, cfg, theme);
            idx += 1.0;
        } else if is_liquid_glass {
            let lg_rows = [
                (
                    IconKind::Droplet,
                    "背景叠层",
                    "调节暗/浅色背景叠层透明度",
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
                    "开启并调节顶部主高光与底部次高光",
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
                    "开启并调节胶囊内边缘真实折射强度",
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
                    "开启并调节液态玻璃凸透镜放大倍率",
                    cfg.liquid_glass_magnify_enabled,
                    (cfg.liquid_glass_magnify_scale - LIQUID_GLASS_MAGNIFY_MIN)
                        / (LIQUID_GLASS_MAGNIFY_MAX - LIQUID_GLASS_MAGNIFY_MIN),
                    format!("{:.2}x", cfg.liquid_glass_magnify_scale),
                    ControlId::SliderLiquidGlassMagnify,
                    ControlId::ToggleLiquidGlassMagnify,
                    ResetField::LiquidGlassMagnify,
                ),
            ];
            for (i, (icon, title, sub, enabled, ratio, badge, slider_id, toggle_id, reset_field)) in
                lg_rows.into_iter().enumerate()
            {
                if i > 0 {
                    self.draw_divider(card.x + 12.0, card.y + row_h * idx, card.w - 24.0, theme);
                }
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
                "调节实体纯色背景图层的透明度",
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

        if idx > 0.0 {
            self.draw_divider(card.x + 12.0, card.y + row_h * idx, card.w - 24.0, theme);
        }
        let r3 = Rect { x: card.x, y: card.y + row_h * idx, w: card.w, h: row_h };
        draw_setting_row_header(
            &self.dc, &mut self.svg, r3, IconKind::Blur,
            "展开与切歌模糊过渡",
            "形态切换时启用 GPU 高斯模糊淡入淡出效果",
            theme, &self.fmt_row_title, &self.fmt_row_sub, 88.0,
        );
        let t3 = Rect { x: r3.x + r3.w - 78.0, y: r3.y + (row_h - 20.0) * 0.5, w: 38.0, h: 20.0 };
        self.zones.push(HitZone { id: ControlId::ToggleTransitionBlur, rect: t3 });
        draw_toggle(&self.dc, t3, cfg.transition_blur, self.hovered == Some(ControlId::ToggleTransitionBlur), theme);
        self.push_reset_btn(r3, ResetField::TransitionBlur, cfg, theme);
        idx += 1.0;

        self.draw_divider(card.x + 12.0, card.y + row_h * idx, card.w - 24.0, theme);
        let r4 = Rect { x: card.x, y: card.y + row_h * idx, w: card.w, h: row_h };
        draw_setting_row_header(
            &self.dc, &mut self.svg, r4, IconKind::Palette,
            "封面流光取色",
            "仅将专辑封面的主色用于灵动岛背景流光",
            theme, &self.fmt_row_title, &self.fmt_row_sub, 88.0,
        );
        let t4 = Rect { x: r4.x + r4.w - 78.0, y: r4.y + (row_h - 20.0) * 0.5, w: 38.0, h: 20.0 };
        self.zones.push(HitZone { id: ControlId::ToggleCoverAccent, rect: t4 });
        draw_toggle(&self.dc, t4, cfg.accent_from_cover, self.hovered == Some(ControlId::ToggleCoverAccent), theme);
        self.push_reset_btn(r4, ResetField::CoverAccent, cfg, theme);
        idx += 1.0;

        self.draw_divider(card.x + 12.0, card.y + row_h * idx, card.w - 24.0, theme);
        let r5 = Rect { x: card.x, y: card.y + row_h * idx, w: card.w, h: row_h };
        draw_setting_row_header(
            &self.dc, &mut self.svg, r5, IconKind::Theme,
            "主题外观",
            "灵动岛与设置窗口同步浅色、深色或跟随系统",
            theme, &self.fmt_row_title, &self.fmt_row_sub, 182.0,
        );
        let dd_theme = Rect { x: r5.x + r5.w - 172.0, y: r5.y + (row_h - 26.0) * 0.5, w: 132.0, h: 26.0 };
        self.zones.push(HitZone { id: ControlId::Dropdown(DropdownKind::ThemeMode), rect: dd_theme });
        draw_dropdown(
            &self.dc, &mut self.svg, dd_theme,
            DropdownKind::ThemeMode.options()[DropdownKind::ThemeMode.selected_index(cfg)],
            matches!(self.open_dropdown, Some((DropdownKind::ThemeMode, _))),
            self.hovered == Some(ControlId::Dropdown(DropdownKind::ThemeMode)),
            theme, &self.fmt_nav,
        );
        self.push_reset_btn(r5, ResetField::ThemeMode, cfg, theme);
        idx += 1.0;

        self.draw_divider(card.x + 12.0, card.y + row_h * idx, card.w - 24.0, theme);
        let r6 = Rect { x: card.x, y: card.y + row_h * idx, w: card.w, h: row_h };
        draw_setting_row_header(
            &self.dc, &mut self.svg, r6, IconKind::AutoScale,
            "灵动岛自动缩放",
            "开启时自动适配当前屏幕 DPI；关闭后可手动指定 Windows DPI 缩放比例",
            theme, &self.fmt_row_title, &self.fmt_row_sub, 88.0,
        );
        let t6 = Rect { x: r6.x + r6.w - 78.0, y: r6.y + (row_h - 20.0) * 0.5, w: 38.0, h: 20.0 };
        self.zones.push(HitZone { id: ControlId::ToggleAutoScale, rect: t6 });
        draw_toggle(&self.dc, t6, cfg.auto_scale, self.hovered == Some(ControlId::ToggleAutoScale), theme);
        self.push_reset_btn(r6, ResetField::AutoScale, cfg, theme);
        idx += 1.0;

        if !cfg.auto_scale {
            self.draw_divider(card.x + 12.0, card.y + row_h * idx, card.w - 24.0, theme);
            let r7 = Rect { x: card.x, y: card.y + row_h * idx, w: card.w, h: row_h };
            draw_setting_row_header(
                &self.dc, &mut self.svg, r7, IconKind::Scale,
                "灵动岛手动缩放",
                "手动指定 Windows DPI 缩放百分比",
                theme, &self.fmt_row_title, &self.fmt_row_sub, 182.0,
            );
            let dd_scale = Rect { x: r7.x + r7.w - 172.0, y: r7.y + (row_h - 26.0) * 0.5, w: 132.0, h: 26.0 };
            self.zones.push(HitZone { id: ControlId::Dropdown(DropdownKind::ManualScale), rect: dd_scale });
            draw_dropdown(
                &self.dc, &mut self.svg, dd_scale,
                DropdownKind::ManualScale.options()[DropdownKind::ManualScale.selected_index(cfg)],
                matches!(self.open_dropdown, Some((DropdownKind::ManualScale, _))),
                self.hovered == Some(ControlId::Dropdown(DropdownKind::ManualScale)),
                theme, &self.fmt_nav,
            );
            self.push_reset_btn(r7, ResetField::ManualScale, cfg, theme);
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
        draw_text_s(
            &self.dc, "原生 WinRT SMTC 媒体监听、待机胶囊与实时同步歌词配置", &self.fmt_row_sub,
            Rect { x: cx, y: 42.0, w: cw, h: 16.0 }, theme.text_muted,
        );

        let row_h = 44.0;
        let show_datetime_row =
            cfg.auto_hide_action.keeps_idle() && !cfg.island_position.is_side() && cfg.idle_content == IdleContent::Time;
        let media_rows = 4.0
            + (if cfg.smtc_auto_select { 0.0 } else { 1.0 })
            + (if cfg.auto_hide_action.keeps_idle() { 1.0 } else { 0.0 })
            + (if show_datetime_row { 1.0 } else { 0.0 });
        let lyric_rows = if !cfg.lyrics_enabled {
            1.0
        } else if cfg.lyrics_source_mode == LyricSourceMode::Manual {
            7.0
        } else {
            6.0
        };
        // Master row + (three clients + dead-session + data source) when expanded.
        let enhance_rows = if cfg.media_enhance_enabled { 6.0 } else { 1.0 };

        let view_top = 62.0;
        let view_bottom = SETTINGS_H_DIP - 8.0;
        let view_h = view_bottom - view_top;
        let content_total_h = 4.0
            + row_h * lyric_rows
            + 12.0
            + row_h * media_rows
            + 12.0
            + row_h * enhance_rows
            + 12.0;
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

        // Sync live SMTC session dropdown options from snapshot
        self.smtc_session_choices.clear();
        for s in &media.available_sessions {
            let suffix = if s.is_playing { "播放中" } else { "已暂停" };
            self.smtc_session_choices
                .push((s.source_id.clone(), format!("{} · {}", s.display_name, suffix)));
        }
        // Append configured offline targets so users can always reorder or uncheck them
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

        // Card 1: Dedicated Lyrics System Container Card (top priority on Media & Idle page)
        let lyric_card = Rect {
            x: cx,
            y: 66.0 - self.scroll_y,
            w: cw,
            h: row_h * lyric_rows,
        };
        draw_card(&self.dc, lyric_card, theme);
        let mut lidx = 0.0;

        // 1) Lyrics master switch
        let lr0 = Rect { x: lyric_card.x, y: lyric_card.y + row_h * lidx, w: lyric_card.w, h: row_h };
        draw_setting_row_header(
            &self.dc, &mut self.svg, lr0, IconKind::Lyrics,
            "实时同步歌词",
            "媒体常态单行同步显示实时歌词，展开态不显示歌词",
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
            // 1b) Word-by-word Karaoke scan highlight switch (default ON)
            self.draw_divider(lyric_card.x + 12.0, lyric_card.y + row_h * lidx, lyric_card.w - 24.0, theme);
            let lrw = Rect { x: lyric_card.x, y: lyric_card.y + row_h * lidx, w: lyric_card.w, h: row_h };
            draw_setting_row_header(
                &self.dc, &mut self.svg, lrw, IconKind::Karaoke,
                "逐字歌词",
                "卡拉OK扫描逐字高亮，与所有歌词过渡效果及延迟调整兼容",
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

            // 1c) Dual-line lyrics (translation or next-line preview; default ON)
            self.draw_divider(lyric_card.x + 12.0, lyric_card.y + row_h * lidx, lyric_card.w - 24.0, theme);
            let lrd = Rect { x: lyric_card.x, y: lyric_card.y + row_h * lidx, w: lyric_card.w, h: row_h };
            draw_setting_row_header(
                &self.dc, &mut self.svg, lrd, IconKind::DualLine,
                "双行歌词",
                "有译文时显示译文，无译文时显示下一句；无第二行时自动退回原高度",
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

            // 2) Lyrics delay offset: [ - ]  0.0s  [ + ]  [ Reset ]
            self.draw_divider(lyric_card.x + 12.0, lyric_card.y + row_h * lidx, lyric_card.w - 24.0, theme);
            let lr1 = Rect { x: lyric_card.x, y: lyric_card.y + row_h * lidx, w: lyric_card.w, h: row_h };
            draw_setting_row_header(
                &self.dc, &mut self.svg, lr1, IconKind::Delay,
                "歌词延迟调整",
                "正值提前显示，负值延后显示（每次步进 0.1s）",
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

            // 3) Lyric source mode (Auto / Manual)
            self.draw_divider(lyric_card.x + 12.0, lyric_card.y + row_h * lidx, lyric_card.w - 24.0, theme);
            let lr2 = Rect { x: lyric_card.x, y: lyric_card.y + row_h * lidx, w: lyric_card.w, h: row_h };
            let src_sub = if cfg.lyrics_source_mode == LyricSourceMode::Auto {
                "自动并发检索三源并择优打分，默认优先 QQ 音乐"
            } else {
                "手动指定下方单一歌词源进行检索与同步"
            };
            draw_setting_row_header(
                &self.dc, &mut self.svg, lr2, IconKind::Source,
                "歌词源选择",
                src_sub,
                theme, &self.fmt_row_title, &self.fmt_row_sub, 174.0,
            );
            let dd_mode = Rect { x: lr2.x + lr2.w - 164.0, y: lr2.y + (row_h - 26.0) * 0.5, w: 124.0, h: 26.0 };
            push_zone_clipped(&mut self.zones, ControlId::Dropdown(DropdownKind::LyricSourceMode), dd_mode);
            draw_dropdown(
                &self.dc, &mut self.svg, dd_mode,
                DropdownKind::LyricSourceMode.options()[DropdownKind::LyricSourceMode.selected_index(cfg)],
                matches!(self.open_dropdown, Some((DropdownKind::LyricSourceMode, _))),
                self.hovered == Some(ControlId::Dropdown(DropdownKind::LyricSourceMode)),
                theme, &self.fmt_nav,
            );
            self.push_reset_btn_clipped(lr2, ResetField::LyricSourceMode, cfg, theme, view_top);
            lidx += 1.0;

            // Conditional sub-row: Manual lyric source list (only shown in Manual mode)
            if cfg.lyrics_source_mode == LyricSourceMode::Manual {
                self.draw_divider(lyric_card.x + 12.0, lyric_card.y + row_h * lidx, lyric_card.w - 24.0, theme);
                let lr2b = Rect { x: lyric_card.x, y: lyric_card.y + row_h * lidx, w: lyric_card.w, h: row_h };
                draw_setting_row_header(
                    &self.dc, &mut self.svg, lr2b, IconKind::Music,
                    "手动歌词源",
                    "选择 QQ 音乐、网易云音乐、LRCLIB、酷狗音乐或酷我音乐",
                    theme, &self.fmt_row_title, &self.fmt_row_sub, 174.0,
                );
                let dd_src = Rect { x: lr2b.x + lr2b.w - 164.0, y: lr2b.y + (row_h - 26.0) * 0.5, w: 124.0, h: 26.0 };
                push_zone_clipped(&mut self.zones, ControlId::Dropdown(DropdownKind::LyricManualSource), dd_src);
                draw_dropdown(
                    &self.dc, &mut self.svg, dd_src,
                    DropdownKind::LyricManualSource.options()[DropdownKind::LyricManualSource.selected_index(cfg)],
                    matches!(self.open_dropdown, Some((DropdownKind::LyricManualSource, _))),
                    self.hovered == Some(ControlId::Dropdown(DropdownKind::LyricManualSource)),
                    theme, &self.fmt_nav,
                );
                self.push_reset_btn_clipped(lr2b, ResetField::LyricManualSource, cfg, theme, view_top);
                lidx += 1.0;
            }

            // 4) Lyric transition effect (locked to Slide-only in Performance Mode)
            self.draw_divider(lyric_card.x + 12.0, lyric_card.y + row_h * lidx, lyric_card.w - 24.0, theme);
            let lr3 = Rect { x: lyric_card.x, y: lyric_card.y + row_h * lidx, w: lyric_card.w, h: row_h };
            let trans_sub = if cfg.performance_mode {
                "性能模式已自动锁定为向上位移滑入滑出，关闭性能模式后可选"
            } else if cfg.dual_line_lyrics {
                "双行歌词模式下专属使用逐句轮播，关闭双行歌词后恢复原有过渡效果"
            } else {
                "媒体常态逐句切换时的位移与柔和模糊过渡动画"
            };
            draw_setting_row_header(
                &self.dc, &mut self.svg, lr3, IconKind::Motion,
                "歌词过渡效果",
                trans_sub,
                theme, &self.fmt_row_title, &self.fmt_row_sub, 226.0,
            );
            let dd_trans = Rect { x: lr3.x + lr3.w - 216.0, y: lr3.y + (row_h - 26.0) * 0.5, w: 176.0, h: 26.0 };
            let trans_label = DropdownKind::LyricTransition.options()
                [DropdownKind::LyricTransition.selected_index(cfg)];
            if cfg.performance_mode {
                draw_dropdown_disabled(&self.dc, &mut self.svg, dd_trans, trans_label, theme, &self.fmt_nav);
                let rb = Rect {
                    x: lr3.x + lr3.w - 30.0,
                    y: lr3.y + (lr3.h - 22.0) * 0.5,
                    w: 22.0,
                    h: 22.0,
                };
                draw_reset_icon_btn(&self.dc, &mut self.svg, rb, false, false, theme);
            } else {
                push_zone_clipped(&mut self.zones, ControlId::Dropdown(DropdownKind::LyricTransition), dd_trans);
                draw_dropdown(
                    &self.dc, &mut self.svg, dd_trans,
                    trans_label,
                    matches!(self.open_dropdown, Some((DropdownKind::LyricTransition, _))),
                    self.hovered == Some(ControlId::Dropdown(DropdownKind::LyricTransition)),
                    theme, &self.fmt_nav,
                );
                self.push_reset_btn_clipped(lr3, ResetField::LyricTransition, cfg, theme, view_top);
            }
        }

        // Card 2: Media & Idle Preferences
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
            "自动优先跟踪正在播放的音乐与媒体会话",
            theme, &self.fmt_row_title, &self.fmt_row_sub, 88.0,
        );
        let ta = Rect { x: ra.x + ra.w - 78.0, y: ra.y + (row_h - 20.0) * 0.5, w: 38.0, h: 20.0 };
        push_zone_clipped(&mut self.zones, ControlId::ToggleSmtcAutoSelect, ta);
        draw_toggle(&self.dc, ta, cfg.smtc_auto_select, self.hovered == Some(ControlId::ToggleSmtcAutoSelect), theme);
        self.push_reset_btn_clipped(ra, ResetField::SmtcAutoSelect, cfg, theme, view_top);
        idx += 1.0;

        if !cfg.smtc_auto_select {
            self.draw_divider(card.x + 12.0, card.y + row_h * idx, card.w - 24.0, theme);
            let rm = Rect { x: card.x, y: card.y + row_h * idx, w: card.w, h: row_h };
            draw_setting_row_header(
                &self.dc, &mut self.svg, rm, IconKind::Source,
                "手动选择媒体会话",
                "可勾选多个目标，自动跟随其中正在播放的会话",
                theme, &self.fmt_row_title, &self.fmt_row_sub, 206.0,
            );
            let dd_smtc = Rect { x: rm.x + rm.w - 196.0, y: rm.y + (row_h - 26.0) * 0.5, w: 156.0, h: 26.0 };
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
                // Show the top-priority target so the ranking is visible even
                // while the dropdown is collapsed.
                first_label
                    .map(|label| format!("{} +{}", label, selected_count - 1))
                    .unwrap_or_else(|| format!("已选 {} 个会话", selected_count))
            };
            push_zone_clipped(&mut self.zones, ControlId::Dropdown(DropdownKind::SmtcSession), dd_smtc);
            draw_dropdown(
                &self.dc, &mut self.svg, dd_smtc,
                &current_label,
                matches!(self.open_dropdown, Some((DropdownKind::SmtcSession, _))),
                self.hovered == Some(ControlId::Dropdown(DropdownKind::SmtcSession)),
                theme, &self.fmt_nav,
            );
            self.push_reset_btn_clipped(rm, ResetField::SmtcManualSession, cfg, theme, view_top);
            idx += 1.0;
        }

        self.draw_divider(card.x + 12.0, card.y + row_h * idx, card.w - 24.0, theme);
        let r1 = Rect { x: card.x, y: card.y + row_h * idx, w: card.w, h: row_h };
        draw_setting_row_header(
            &self.dc, &mut self.svg, r1, IconKind::Lyrics,
            "胶囊态显示歌曲标题",
            "关闭后呈现紧凑的纯封面与频谱胶囊",
            theme, &self.fmt_row_title, &self.fmt_row_sub, 88.0,
        );
        let t1 = Rect { x: r1.x + r1.w - 78.0, y: r1.y + (row_h - 20.0) * 0.5, w: 38.0, h: 20.0 };
        push_zone_clipped(&mut self.zones, ControlId::ToggleCompactTitle, t1);
        draw_toggle(&self.dc, t1, cfg.show_compact_title, self.hovered == Some(ControlId::ToggleCompactTitle), theme);
        self.push_reset_btn_clipped(r1, ResetField::CompactTitle, cfg, theme, view_top);
        idx += 1.0;

        self.draw_divider(card.x + 12.0, card.y + row_h * idx, card.w - 24.0, theme);
        let r2 = Rect { x: card.x, y: card.y + row_h * idx, w: card.w, h: row_h };
        draw_setting_row_header(
            &self.dc, &mut self.svg, r2, IconKind::Waveform,
            "WASAPI 实时音频频谱",
            "系统音频回环零分配 FFT 实时采样频段律动",
            theme, &self.fmt_row_title, &self.fmt_row_sub, 88.0,
        );
        let t2 = Rect { x: r2.x + r2.w - 78.0, y: r2.y + (row_h - 20.0) * 0.5, w: 38.0, h: 20.0 };
        push_zone_clipped(&mut self.zones, ControlId::ToggleVisualizer, t2);
        draw_toggle(&self.dc, t2, cfg.show_visualizer, self.hovered == Some(ControlId::ToggleVisualizer), theme);
        self.push_reset_btn_clipped(r2, ResetField::Visualizer, cfg, theme, view_top);
        idx += 1.0;

        self.draw_divider(card.x + 12.0, card.y + row_h * idx, card.w - 24.0, theme);
        let r3 = Rect { x: card.x, y: card.y + row_h * idx, w: card.w, h: row_h };
        draw_setting_row_header(
            &self.dc, &mut self.svg, r3, IconKind::Eye,
            "自动隐藏操作",
            match cfg.auto_hide_action {
                AutoHideAction::SwitchToIdle => "无媒体时显示所选待机内容",
                AutoHideAction::HideWhenPaused => "暂停、停止或无媒体时隐藏，播放后恢复",
                AutoHideAction::HideWithoutMedia => "无媒体时隐藏，暂停时仍显示媒体卡片",
            },
            theme, &self.fmt_row_title, &self.fmt_row_sub, 198.0,
        );
        let t3 = Rect { x: r3.x + r3.w - 188.0, y: r3.y + (row_h - 26.0) * 0.5, w: 148.0, h: 26.0 };
        let hide_kind = DropdownKind::AutoHideAction;
        push_zone_clipped(&mut self.zones, ControlId::Dropdown(hide_kind), t3);
        draw_dropdown(
            &self.dc, &mut self.svg, t3,
            hide_kind.options()[hide_kind.selected_index(cfg)],
            matches!(self.open_dropdown, Some((DropdownKind::AutoHideAction, _))),
            self.hovered == Some(ControlId::Dropdown(hide_kind)),
            theme, &self.fmt_nav,
        );
        self.push_reset_btn_clipped(r3, ResetField::AutoHideAction, cfg, theme, view_top);
        idx += 1.0;

        if cfg.auto_hide_action.keeps_idle() {
            self.draw_divider(card.x + 12.0, card.y + row_h * idx, card.w - 24.0, theme);

            let r4 = Rect { x: card.x, y: card.y + row_h * idx, w: card.w, h: row_h };
            let side = cfg.island_position.is_side();
            let idle_kind = if side {
                DropdownKind::SideIdleContent
            } else {
                DropdownKind::IdleContent
            };
            let right_reserve = 174.0;
            draw_setting_row_header(
                &self.dc, &mut self.svg, r4, IconKind::Idle,
                "待机显示内容",
                if side { "选择侧边待机时显示小雨助手或空白" } else { "选择无媒体时显示日期时间、纯空白胶囊或小雨助手" },
                theme, &self.fmt_row_title, &self.fmt_row_sub, right_reserve,
            );
            let title_y = r4.y + (r4.h - 34.0).max(8.0) * 0.5;
            draw_feature_tag(
                &self.dc,
                Rect {
                    x: r4.x + 38.0 + 82.0,
                    y: title_y + 0.5,
                    w: 54.0,
                    h: 17.0,
                },
                "小雨助手",
                theme,
                &self.fmt_tag,
            );
            let dd_idle = Rect { x: r4.x + r4.w - 164.0, y: r4.y + (row_h - 26.0) * 0.5, w: 124.0, h: 26.0 };
            push_zone_clipped(&mut self.zones, ControlId::Dropdown(idle_kind), dd_idle);
            draw_dropdown(
                &self.dc, &mut self.svg, dd_idle,
                idle_kind.options()[idle_kind.selected_index(cfg)],
                matches!(self.open_dropdown, Some((kind, _)) if kind == idle_kind),
                self.hovered == Some(ControlId::Dropdown(idle_kind)),
                theme, &self.fmt_nav,
            );
            self.push_reset_btn_clipped(r4, ResetField::IdleContent, cfg, theme, view_top);
            idx += 1.0;

            if show_datetime_row {
                self.draw_divider(card.x + 12.0, card.y + row_h * idx, card.w - 24.0, theme);
                let r5 = Rect { x: card.x, y: card.y + row_h * idx, w: card.w, h: row_h };
                draw_setting_row_header(
                    &self.dc, &mut self.svg, r5, IconKind::Calendar,
                    "时间与日期",
                    "选择待机时间制式与灵动岛日期时间布局样式",
                    theme, &self.fmt_row_title, &self.fmt_row_sub, 308.0,
                );
                let dd_style = Rect { x: r5.x + r5.w - 196.0, y: r5.y + (row_h - 26.0) * 0.5, w: 156.0, h: 26.0 };
                let dd_time = Rect { x: dd_style.x - 104.0, y: r5.y + (row_h - 26.0) * 0.5, w: 96.0, h: 26.0 };
                push_zone_clipped(&mut self.zones, ControlId::Dropdown(DropdownKind::TimeFormat), dd_time);
                draw_dropdown(
                    &self.dc, &mut self.svg, dd_time,
                    DropdownKind::TimeFormat.options()[DropdownKind::TimeFormat.selected_index(cfg)],
                    matches!(self.open_dropdown, Some((DropdownKind::TimeFormat, _))),
                    self.hovered == Some(ControlId::Dropdown(DropdownKind::TimeFormat)),
                    theme, &self.fmt_nav,
                );
                push_zone_clipped(&mut self.zones, ControlId::Dropdown(DropdownKind::IdleTimeStyle), dd_style);
                draw_dropdown(
                    &self.dc, &mut self.svg, dd_style,
                    DropdownKind::IdleTimeStyle.options()[DropdownKind::IdleTimeStyle.selected_index(cfg)],
                    matches!(self.open_dropdown, Some((DropdownKind::IdleTimeStyle, _))),
                    self.hovered == Some(ControlId::Dropdown(DropdownKind::IdleTimeStyle)),
                    theme, &self.fmt_nav,
                );
                self.push_reset_btn_clipped(r5, ResetField::IdleDateTime, cfg, theme, view_top);
            }
        }

        // Card 3: Media enhancement over CDP (Netease / Kugou / Bilibili).
        let enhance_card = Rect {
            x: cx,
            y: card.y + card.h + 12.0,
            w: cw,
            h: row_h * enhance_rows,
        };
        draw_card(&self.dc, enhance_card, theme);
        let mut eidx = 0.0;

        let er0 = Rect { x: enhance_card.x, y: enhance_card.y + row_h * eidx, w: enhance_card.w, h: row_h };
        draw_setting_row_header(
            &self.dc, &mut self.svg, er0, IconKind::Music,
            "媒体增强",
            if cfg.media_enhance_enabled {
                "仅补充播放时间轴与 B 站死会话判定，标题 / 封面 / 控制仍走系统媒体会话"
            } else {
                "开启后连接三家客户端，只为它们补充精确时间轴与死会话判定"
            },
            theme, &self.fmt_row_title, &self.fmt_row_sub, 88.0,
        );
        let et0 = Rect { x: er0.x + er0.w - 78.0, y: er0.y + (row_h - 20.0) * 0.5, w: 38.0, h: 20.0 };
        push_zone_clipped(&mut self.zones, ControlId::ToggleMediaEnhance, et0);
        draw_toggle(
            &self.dc, et0, cfg.media_enhance_enabled,
            self.hovered == Some(ControlId::ToggleMediaEnhance), theme,
        );
        self.push_reset_btn_clipped(er0, ResetField::MediaEnhance, cfg, theme, view_top);
        eidx += 1.0;

        if cfg.media_enhance_enabled {
            let provider_rows = [
                (ProviderKind::Netease, "网易云音乐", NETEASE_PORT, cfg.media_enhance_netease, ControlId::ToggleMediaEnhanceNetease),
                (ProviderKind::Kugou, "酷狗音乐", KUGOU_PORT, cfg.media_enhance_kugou, ControlId::ToggleMediaEnhanceKugou),
                (ProviderKind::Bilibili, "哔哩哔哩", BILIBILI_PORT, cfg.media_enhance_bilibili, ControlId::ToggleMediaEnhanceBilibili),
            ];
            for (kind, title, port, enabled, toggle_id) in provider_rows {
                self.draw_divider(enhance_card.x + 12.0, enhance_card.y + row_h * eidx, enhance_card.w - 24.0, theme);
                let row = Rect { x: enhance_card.x, y: enhance_card.y + row_h * eidx, w: enhance_card.w, h: row_h };
                let state = media.enhance.provider(kind);
                let status = if !enabled {
                    "已关闭"
                } else if state.taking_over {
                    "正在自动接管…"
                } else if state.connected {
                    if state.playing { "已连接 · 播放中" } else { "已连接" }
                } else {
                    match kind {
                        ProviderKind::Kugou => "未连接，需先修复酷狗调试端口",
                        ProviderKind::Netease => "未连接，需以调试端口 9222 启动",
                        ProviderKind::Bilibili => "未连接，需以调试端口 9333 启动",
                    }
                };
                let mut subtitle = format!("CDP 127.0.0.1:{port} · {status}");
                let mut right_reserve = 88.0;
                if kind == ProviderKind::Kugou {
                    right_reserve = 152.0;
                    if media.enhance.kugou_busy {
                        subtitle = format!("CDP 127.0.0.1:{port} · 修复中…");
                    } else if !media.enhance.kugou_message.is_empty() {
                        subtitle = format!(
                            "CDP 127.0.0.1:{port} · {}",
                            media.enhance.kugou_message
                        );
                    }
                }
                draw_setting_row_header(
                    &self.dc, &mut self.svg, row, IconKind::Session,
                    title, &subtitle,
                    theme, &self.fmt_row_title, &self.fmt_row_sub, right_reserve,
                );
                if kind == ProviderKind::Kugou {
                    let repair = Rect {
                        x: row.x + row.w - 136.0,
                        y: row.y + (row_h - 24.0) * 0.5,
                        w: 50.0,
                        h: 24.0,
                    };
                    push_zone_clipped(&mut self.zones, ControlId::BtnKugouRepair, repair);
                    let hovered = self.hovered == Some(ControlId::BtnKugouRepair);
                    fill_rr(
                        &self.dc,
                        repair,
                        5.0,
                        if hovered { theme.hover_bg } else { theme.pill_bg },
                    );
                    stroke_rr(&self.dc, repair, 5.0, 1.0, theme.card_border);
                    draw_text_s(
                        &self.dc,
                        if media.enhance.kugou_busy { "修复中" } else { "修复" },
                        &self.fmt_btn,
                        repair,
                        theme.text_primary,
                    );
                }
                let toggle = Rect { x: row.x + row.w - 78.0, y: row.y + (row_h - 20.0) * 0.5, w: 38.0, h: 20.0 };
                push_zone_clipped(&mut self.zones, toggle_id, toggle);
                draw_toggle(&self.dc, toggle, enabled, self.hovered == Some(toggle_id), theme);
                eidx += 1.0;
            }

            self.draw_divider(enhance_card.x + 12.0, enhance_card.y + row_h * eidx, enhance_card.w - 24.0, theme);
            let dead_row = Rect { x: enhance_card.x, y: enhance_card.y + row_h * eidx, w: enhance_card.w, h: row_h };
            let dead_sub = if !cfg.media_enhance_dead_session {
                "关闭后不再过滤 B 站关闭视频后残留的系统媒体会话".to_string()
            } else if media.enhance.rules_version.is_empty() {
                "规则未加载，使用内置兜底判定".to_string()
            } else {
                let verdict = match media.enhance.dead_verdict {
                    "stale" => " · 当前判残留",
                    "alive" => " · 当前有效",
                    "pending" => " · 观察中",
                    _ => "",
                };
                format!(
                    "规则 v{} · {} · {} 个应用{}",
                    media.enhance.rules_version,
                    media.enhance.rules_source,
                    media.enhance.rule_count,
                    verdict
                )
            };
            draw_setting_row_header(
                &self.dc, &mut self.svg, dead_row, IconKind::Eye,
                "B 站死会话判定", &dead_sub,
                theme, &self.fmt_row_title, &self.fmt_row_sub, 88.0,
            );
            let dead_toggle = Rect {
                x: dead_row.x + dead_row.w - 78.0,
                y: dead_row.y + (row_h - 20.0) * 0.5,
                w: 38.0,
                h: 20.0,
            };
            push_zone_clipped(&mut self.zones, ControlId::ToggleMediaEnhanceDeadSession, dead_toggle);
            draw_toggle(
                &self.dc, dead_toggle, cfg.media_enhance_dead_session,
                self.hovered == Some(ControlId::ToggleMediaEnhanceDeadSession), theme,
            );
            eidx += 1.0;

            self.draw_divider(enhance_card.x + 12.0, enhance_card.y + row_h * eidx, enhance_card.w - 24.0, theme);
            let source_row = Rect { x: enhance_card.x, y: enhance_card.y + row_h * eidx, w: enhance_card.w, h: row_h };
            let update_sub = if !media.enhance.update_message.is_empty() {
                media.enhance.update_message.clone()
            } else if media.enhance.update_busy {
                "正在更新…".to_string()
            } else {
                "与 NPS 同源：api.georgewu.top/nps-dsous/v1/rules".to_string()
            };
            draw_setting_row_header(
                &self.dc, &mut self.svg, source_row, IconKind::Update,
                "更新数据源", &update_sub,
                theme, &self.fmt_row_title, &self.fmt_row_sub, 140.0,
            );
            let update_btn = Rect {
                x: source_row.x + source_row.w - 132.0,
                y: source_row.y + (row_h - 26.0) * 0.5,
                w: 112.0,
                h: 26.0,
            };
            push_zone_clipped(&mut self.zones, ControlId::BtnMediaEnhanceUpdate, update_btn);
            let update_label = if media.enhance.update_busy { "更新中…" } else { "更新数据源" };
            draw_action_button(
                &self.dc, &mut self.svg, update_btn, IconKind::Update, update_label, false,
                self.hovered == Some(ControlId::BtnMediaEnhanceUpdate), theme, &self.fmt_btn,
            );
        }

        unsafe {
            self.dc.PopAxisAlignedClip();
        }

        // Subtle scrollbar thumb when scrollable
        if self.max_scroll_y > 0.5 {
            let track_h = view_h - 8.0;
            let thumb_h = (track_h * (view_h / content_total_h)).clamp(28.0, track_h);
            let frac = (self.scroll_y / self.max_scroll_y).clamp(0.0, 1.0);
            let thumb_y = view_top + 4.0 + (track_h - thumb_h) * frac;
            fill_rr(
                &self.dc,
                Rect {
                    x: SETTINGS_W_DIP - 7.0,
                    y: thumb_y,
                    w: 3.5,
                    h: thumb_h,
                },
                1.75,
                theme.card_border,
            );
        }
    }

    fn render_layout_tab(&mut self, cx: f32, cw: f32, cfg: &AppConfig, theme: &Theme) {
        draw_text_s(
            &self.dc, "布局与交互", &self.fmt_page_title,
            Rect { x: cx, y: 16.0, w: cw, h: 24.0 }, theme.text_primary,
        );
        draw_text_s(
            &self.dc, "自由选择目标显示器、展开/收缩方式与延迟，精细调节尺寸与弹簧动效", &self.fmt_row_sub,
            Rect { x: cx, y: 42.0, w: cw, h: 16.0 }, theme.text_muted,
        );

        let row_h = 48.0;
        let side = cfg.island_position.is_side();
        let width_row = if side { 1.0 } else { 2.0 };
        let card_mon_h = row_h;
        let card1_h = row_h * 4.0;
        let card2_h = row_h * (width_row + 3.0);

        let view_top = 62.0;
        let view_bottom = SETTINGS_H_DIP - 8.0;
        let view_h = view_bottom - view_top;
        let content_total_h = 4.0 + card_mon_h + 10.0 + card1_h + 10.0 + card2_h + 12.0;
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

        // Standalone top card: Target Monitor selector
        let card_mon = Rect {
            x: cx,
            y: view_top + 4.0 - self.scroll_y,
            w: cw,
            h: card_mon_h,
        };
        draw_card(&self.dc, card_mon, theme);
        let r_mon = Rect { x: card_mon.x, y: card_mon.y, w: card_mon.w, h: row_h };
        let mon_match = if cfg.target_monitor_id.is_empty() {
            Some("跟随主显示器")
        } else {
            self.monitor_choices
                .iter()
                .find(|(id, _)| !id.is_empty() && id.eq_ignore_ascii_case(&cfg.target_monitor_id))
                .map(|(_, label)| label.as_str())
        };
        let mon_disconnected = !cfg.target_monitor_id.is_empty() && mon_match.is_none();
        let mon_label = mon_match.unwrap_or("原屏已断开 (已回退主屏)");
        let mon_sub = if mon_disconnected {
            "原选显示器已断开，已回退主屏（重新接入后自动恢复）"
        } else {
            "自动识别可用显示器，断开后自动回退主屏并记住原屏"
        };
        draw_setting_row_header(
            &self.dc, &mut self.svg, r_mon, IconKind::Monitor,
            "目标显示器",
            mon_sub,
            theme, &self.fmt_row_title, &self.fmt_row_sub, 274.0,
        );
        let dd_mon = Rect { x: r_mon.x + r_mon.w - 264.0, y: r_mon.y + 10.0, w: 224.0, h: 28.0 };
        push_zone_clipped(&mut self.zones, ControlId::Dropdown(DropdownKind::TargetMonitor), dd_mon);
        draw_dropdown(
            &self.dc, &mut self.svg, dd_mon,
            mon_label,
            matches!(self.open_dropdown, Some((DropdownKind::TargetMonitor, _))),
            self.hovered == Some(ControlId::Dropdown(DropdownKind::TargetMonitor)),
            theme, &self.fmt_nav,
        );
        self.push_reset_btn_clipped(r_mon, ResetField::TargetMonitor, cfg, theme, view_top);

        let card1 = Rect { x: cx, y: card_mon.y + card_mon.h + 10.0, w: cw, h: card1_h };
        draw_card(&self.dc, card1, theme);

        let r0 = Rect { x: card1.x, y: card1.y, w: card1.w, h: row_h };
        draw_setting_row_header(
            &self.dc, &mut self.svg, r0, IconKind::Pointer,
            "鼠标穿透",
            "悬停灵动岛时瞬间穿透操作下层窗口，并渐隐暂避",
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

        self.draw_divider(card1.x + 12.0, card1.y + row_h, card1.w - 24.0, theme);

        let r_we = Rect { x: card1.x, y: card1.y + row_h, w: card1.w, h: row_h };
        draw_setting_row_header(
            &self.dc, &mut self.svg, r_we, IconKind::WidgetExpand,
            "功能组件展开",
            "关闭后悬停或点击任意位置均只展开媒体控制或待机显示",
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

        self.draw_divider(card1.x + 12.0, card1.y + row_h * 2.0, card1.w - 24.0, theme);

        let r1 = Rect { x: card1.x, y: card1.y + row_h * 2.0, w: card1.w, h: row_h };
        draw_setting_row_header(
            &self.dc, &mut self.svg, r1, IconKind::Expand,
            "展开方式",
            "悬停或点击展开，可调节悬停展开延迟",
            theme, &self.fmt_row_title, &self.fmt_row_sub, 282.0,
        );
        let dd_exp = Rect { x: r1.x + r1.w - 172.0, y: r1.y + 10.0, w: 132.0, h: 28.0 };
        let dd_exp_delay = Rect { x: dd_exp.x - 100.0, y: r1.y + 10.0, w: 92.0, h: 28.0 };
        push_zone_clipped(&mut self.zones, ControlId::Dropdown(DropdownKind::ExpandDelay), dd_exp_delay);
        draw_dropdown(
            &self.dc, &mut self.svg, dd_exp_delay,
            DropdownKind::ExpandDelay.options()[DropdownKind::ExpandDelay.selected_index(cfg)],
            matches!(self.open_dropdown, Some((DropdownKind::ExpandDelay, _))),
            self.hovered == Some(ControlId::Dropdown(DropdownKind::ExpandDelay)),
            theme, &self.fmt_nav,
        );
        push_zone_clipped(&mut self.zones, ControlId::Dropdown(DropdownKind::ExpandTrigger), dd_exp);
        draw_dropdown(
            &self.dc, &mut self.svg, dd_exp,
            DropdownKind::ExpandTrigger.options()[DropdownKind::ExpandTrigger.selected_index(cfg)],
            matches!(self.open_dropdown, Some((DropdownKind::ExpandTrigger, _))),
            self.hovered == Some(ControlId::Dropdown(DropdownKind::ExpandTrigger)),
            theme, &self.fmt_nav,
        );
        self.push_reset_btn_clipped(r1, ResetField::ExpandTrigger, cfg, theme, view_top);

        self.draw_divider(card1.x + 12.0, card1.y + row_h * 3.0, card1.w - 24.0, theme);

        let r2 = Rect { x: card1.x, y: card1.y + row_h * 3.0, w: card1.w, h: row_h };
        draw_setting_row_header(
            &self.dc, &mut self.svg, r2, IconKind::Collapse,
            "收缩方式",
            "离开或点击岛外收缩，可调节离开收缩延迟",
            theme, &self.fmt_row_title, &self.fmt_row_sub, 282.0,
        );
        let dd_col = Rect { x: r2.x + r2.w - 172.0, y: r2.y + 10.0, w: 132.0, h: 28.0 };
        let dd_col_delay = Rect { x: dd_col.x - 100.0, y: r2.y + 10.0, w: 92.0, h: 28.0 };
        push_zone_clipped(&mut self.zones, ControlId::Dropdown(DropdownKind::CollapseDelay), dd_col_delay);
        draw_dropdown(
            &self.dc, &mut self.svg, dd_col_delay,
            DropdownKind::CollapseDelay.options()[DropdownKind::CollapseDelay.selected_index(cfg)],
            matches!(self.open_dropdown, Some((DropdownKind::CollapseDelay, _))),
            self.hovered == Some(ControlId::Dropdown(DropdownKind::CollapseDelay)),
            theme, &self.fmt_nav,
        );
        push_zone_clipped(&mut self.zones, ControlId::Dropdown(DropdownKind::CollapseTrigger), dd_col);
        draw_dropdown(
            &self.dc, &mut self.svg, dd_col,
            DropdownKind::CollapseTrigger.options()[DropdownKind::CollapseTrigger.selected_index(cfg)],
            matches!(self.open_dropdown, Some((DropdownKind::CollapseTrigger, _))),
            self.hovered == Some(ControlId::Dropdown(DropdownKind::CollapseTrigger)),
            theme, &self.fmt_nav,
        );
        self.push_reset_btn_clipped(r2, ResetField::CollapseTrigger, cfg, theme, view_top);

        let card2 = Rect {
            x: cx,
            y: card1.y + card1.h + 10.0,
            w: cw,
            h: card2_h,
        };
        draw_card(&self.dc, card2, theme);

        let g0 = Rect { x: card2.x, y: card2.y, w: card2.w, h: row_h };
        draw_setting_row_header(
            &self.dc, &mut self.svg, g0, IconKind::Position,
            "灵动岛位置",
            "选择顶部、底部或贴附在屏幕两侧",
            theme, &self.fmt_row_title, &self.fmt_row_sub, 182.0,
        );
        let dd_pos = Rect { x: g0.x + g0.w - 172.0, y: g0.y + 10.0, w: 132.0, h: 28.0 };
        push_zone_clipped(&mut self.zones, ControlId::Dropdown(DropdownKind::IslandPosition), dd_pos);
        draw_dropdown(
            &self.dc, &mut self.svg, dd_pos,
            DropdownKind::IslandPosition.options()[DropdownKind::IslandPosition.selected_index(cfg)],
            matches!(self.open_dropdown, Some((DropdownKind::IslandPosition, _))),
            self.hovered == Some(ControlId::Dropdown(DropdownKind::IslandPosition)),
            theme, &self.fmt_nav,
        );
        self.push_reset_btn_clipped(g0, ResetField::IslandPosition, cfg, theme, view_top);

        if !side {
            self.draw_divider(card2.x + 12.0, card2.y + row_h, card2.w - 24.0, theme);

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
                    "控制灵动岛与任务栏上边缘的悬浮间距"
                } else {
                    "控制灵动岛与屏幕最上边缘的悬浮间距"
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

        self.draw_divider(
            card2.x + 12.0,
            card2.y + row_h * width_row,
            card2.w - 24.0,
            theme,
        );

        let g3 = Rect {
            x: card2.x,
            y: card2.y + row_h * width_row,
            w: card2.w,
            h: row_h,
        };
        draw_setting_row_header(
            &self.dc, &mut self.svg, g3, IconKind::PanelWidth,
            "展开面板宽度",
            if side { "用于顶部和底部，侧边宽度随歌词伸缩" } else { "调整完整媒体控制卡片的展开宽度" },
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

        self.draw_divider(
            card2.x + 12.0,
            card2.y + row_h * (width_row + 1.0),
            card2.w - 24.0,
            theme,
        );

        let g4 = Rect {
            x: card2.x,
            y: card2.y + row_h * (width_row + 1.0),
            w: card2.w,
            h: row_h,
        };
        draw_setting_row_header(
            &self.dc, &mut self.svg, g4, IconKind::Motion,
            "弹簧动画劲度",
            "数值越高，展开和收缩的动作越快",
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

        self.draw_divider(
            card2.x + 12.0,
            card2.y + row_h * (width_row + 2.0),
            card2.w - 24.0,
            theme,
        );

        let g5 = Rect {
            x: card2.x,
            y: card2.y + row_h * (width_row + 2.0),
            w: card2.w,
            h: row_h,
        };
        draw_setting_row_header(
            &self.dc, &mut self.svg, g5, IconKind::Bounce,
            "变形回弹幅度",
            "数值越高，展开和收缩到位后的回弹越明显",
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

        unsafe {
            self.dc.PopAxisAlignedClip();
        }

        if self.max_scroll_y > 0.5 {
            let track_h = view_h - 8.0;
            let thumb_h = (track_h * (view_h / content_total_h)).clamp(28.0, track_h);
            let frac = (self.scroll_y / self.max_scroll_y).clamp(0.0, 1.0);
            let thumb_y = view_top + 4.0 + (track_h - thumb_h) * frac;
            fill_rr(
                &self.dc,
                Rect {
                    x: SETTINGS_W_DIP - 7.0,
                    y: thumb_y,
                    w: 3.5,
                    h: thumb_h,
                },
                1.75,
                theme.card_border,
            );
        }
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
        draw_text_s(
            &self.dc, "关闭本设置窗口后将彻底释放设置页 GPU 与内存资源", &self.fmt_row_sub,
            Rect { x: cx, y: 42.0, w: cw, h: 16.0 }, theme.text_muted,
        );

        let gap = 10.0;
        let sw = (cw - gap * 2.0) / 3.0;
        let fps_val = if current_fps > 0.5 {
            format!("{:.0} FPS", current_fps)
        } else {
            "0 FPS (休眠)".to_string()
        };
        let fps_sub = if cfg.performance_mode {
            "性能模式".to_string()
        } else {
            "原生 VSync 无上限".to_string()
        };
        let stats = [
            ("工作集内存 (含设置页)", format!("{:.1} MB", ws_mb), format!("私有提交 {:.1} MB", priv_mb)),
            ("硬件加速渲染器", if gpu.is_hardware { "D3D11 + D2D 1.3".to_string() } else { "WARP 回退".to_string() }, gpu.gpu_name.clone()),
            ("实时刷新率 / 帧控", fps_val, fps_sub),
        ];

        for (i, (label, val, sub)) in stats.iter().enumerate() {
            let sr = Rect { x: cx + (i as f32) * (sw + gap), y: 66.0, w: sw, h: 84.0 };
            draw_card(&self.dc, sr, theme);
            draw_text_s(&self.dc, label, &self.fmt_row_sub, Rect { x: sr.x + 12.0, y: sr.y + 10.0, w: sr.w - 24.0, h: 15.0 }, theme.text_muted);
            draw_text_s(&self.dc, val, &self.fmt_stat_val, Rect { x: sr.x + 12.0, y: sr.y + 30.0, w: sr.w - 24.0, h: 24.0 }, theme.text_primary);
            draw_text_s(&self.dc, sub, &self.fmt_row_sub, Rect { x: sr.x + 12.0, y: sr.y + 58.0, w: sr.w - 24.0, h: 15.0 }, theme.text_secondary);
        }

        // Two About Cards side-by-side: Wacisland & Developer Ryenryen
        let card_w = (cw - gap) / 2.0;
        let card_y = 162.0;
        let card_h = 152.0;

        // Card 1: Wacisland + Source Repository button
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
            concat!("v", env!("CARGO_PKG_VERSION"), " · Windows 原生 GPU 灵动岛"),
            &self.fmt_row_sub,
            Rect { x: c_app.x + 48.0, y: c_app.y + 38.0, w: c_app.w - 60.0, h: 16.0 },
            theme.text_muted,
        );
        draw_text_s(
            &self.dc,
            "Pure Rust + Direct3D 11 + Direct2D 1.3 开源项目",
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
            "源码仓库 (GitHub)",
            true,
            self.hovered == Some(ControlId::BtnOpenRepo),
            theme,
            &self.fmt_btn,
        );

        // Card 2: Developer Ryenryen + Homepage & Blog buttons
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
                    if let Ok(ring) = self.dc.CreateSolidColorBrush(&theme.card_border, None) {
                        self.dc.DrawEllipse(&ellipse, &ring, 1.0, None);
                    }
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
                "在灵动岛右侧独立显示 CPU、GPU 与内存占用，不改变灵动岛高度",
                ControlId::ToggleResourceWidget,
                ResetField::ResourceWidgetEnabled,
                cfg.resource_widget_enabled,
            ),
            (
                IconKind::Cpu,
                "显示 CPU 占用",
                "实时采样处理器总占用率（圆环显示 C）",
                ControlId::ToggleResourceCpu,
                ResetField::ResourceShowCpu,
                cfg.resource_show_cpu,
            ),
            (
                IconKind::Gpu,
                "显示 GPU 占用",
                "WDDM 硬件引擎实时采样显卡占用率（圆环显示 G）",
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
            if i > 0 {
                self.draw_divider(card1.x + 12.0, row.y, card1.w - 24.0, theme);
            }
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
                let dd_exp = Rect {
                    x: toggle.x - 86.0,
                    y: row.y + (row_h - 24.0) * 0.5,
                    w: 78.0,
                    h: 24.0,
                };
                if dd_exp.y + dd_exp.h > clip_top && dd_exp.y < clip_bottom {
                    self.zones.push(HitZone {
                        id: ControlId::Dropdown(DropdownKind::ResourceExpandMode),
                        rect: dd_exp,
                    });
                }
                draw_dropdown(
                    &self.dc,
                    &mut self.svg,
                    dd_exp,
                    cfg.resource_expand_mode.label_zh(),
                    self.hovered == Some(ControlId::Dropdown(DropdownKind::ResourceExpandMode)),
                    self.open_dropdown
                        .is_some_and(|(k, _)| k == DropdownKind::ResourceExpandMode),
                    theme,
                    &self.fmt_btn,
                );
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

        // Row 3: 监控显卡选择（位于「显示 GPU 占用」正下方，默认自动最高性能显卡）
        let gpu_row = Rect {
            y: card1.y + row_h * 3.0,
            h: row_h,
            ..card1
        };
        self.draw_divider(card1.x + 12.0, gpu_row.y, card1.w - 24.0, theme);
        let gpu_match = if cfg.resource_gpu_id.is_empty() {
            Some(crate::widgets::GPU_AUTO_LABEL)
        } else {
            self.gpu_choices
                .iter()
                .find(|(id, _)| !id.is_empty() && id.eq_ignore_ascii_case(&cfg.resource_gpu_id))
                .map(|(_, label)| label.as_str())
        };
        let gpu_missing = !cfg.resource_gpu_id.is_empty() && gpu_match.is_none();
        let gpu_label = gpu_match.unwrap_or("原显卡不可用（已回退自动）");
        let gpu_sub = if gpu_missing {
            "原选显卡不可用，已自动回退最高性能显卡".to_string()
        } else if cfg.resource_gpu_id.is_empty() {
            if let Some((_, default_name)) = self.gpu_choices.get(1) {
                format!("当前自动选中：{}", default_name)
            } else {
                "默认自动选择最高性能显卡，可手动指定监控目标".to_string()
            }
        } else {
            "已手动指定监控显卡，点右侧重置可恢复自动".to_string()
        };
        draw_setting_row_header(
            &self.dc,
            &mut self.svg,
            gpu_row,
            IconKind::Gpu,
            "监控显卡",
            &gpu_sub,
            theme,
            &self.fmt_row_title,
            &self.fmt_row_sub,
            274.0,
        );
        let dd_gpu = Rect {
            x: gpu_row.x + gpu_row.w - 264.0,
            y: gpu_row.y + (row_h - 26.0) * 0.5,
            w: 224.0,
            h: 26.0,
        };
        if dd_gpu.y + dd_gpu.h > clip_top && dd_gpu.y < clip_bottom {
            self.zones.push(HitZone {
                id: ControlId::Dropdown(DropdownKind::ResourceGpu),
                rect: dd_gpu,
            });
        }
        draw_dropdown(
            &self.dc,
            &mut self.svg,
            dd_gpu,
            gpu_label,
            matches!(self.open_dropdown, Some((DropdownKind::ResourceGpu, _))),
            self.hovered == Some(ControlId::Dropdown(DropdownKind::ResourceGpu)),
            theme,
            &self.fmt_nav,
        );
        self.push_reset_btn_clipped(gpu_row, ResetField::ResourceGpu, cfg, theme, clip_top);

        // Row 4: 显示内存占用
        let ram_row = Rect {
            y: card1.y + row_h * 4.0,
            h: row_h,
            ..card1
        };
        self.draw_divider(card1.x + 12.0, ram_row.y, card1.w - 24.0, theme);
        draw_setting_row_header(
            &self.dc,
            &mut self.svg,
            ram_row,
            IconKind::Memory,
            "显示内存占用",
            "实时采样物理内存占用百分比（圆环显示 R）",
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

        // Style selector card (3x2 grid: 4 classic styles + CoreMatrix + CpuPulse)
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
            "选择资源监控在灵动岛上的形态与布局",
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
            let col = (idx % 2) as f32;
            let row = (idx / 2) as f32;
            let tr = Rect {
                x: style_card.x + pad_x + col * (tile_w + gap),
                y: grid_y + row * (tile_h + gap),
                w: tile_w,
                h: tile_h,
            };
            let id = ControlId::SelectResourceStyle(*style);
            if tr.y + tr.h > clip_top && tr.y < clip_bottom {
                self.zones.push(HitZone { id, rect: tr });
            }
            let selected = cfg.resource_style == *style;
            let hovered = self.hovered == Some(id);
            fill_rr(
                &self.dc,
                tr,
                5.0,
                if selected {
                    theme.active_bg
                } else if hovered {
                    theme.hover_bg
                } else {
                    theme.pill_bg
                },
            );
            stroke_rr(
                &self.dc,
                tr,
                5.0,
                if selected { 1.4 } else { 1.0 },
                if selected {
                    theme.accent
                } else {
                    theme.card_border
                },
            );
            draw_text_s(
                &self.dc,
                style.label_zh(),
                &self.fmt_row_title,
                Rect {
                    x: tr.x + 12.0,
                    y: tr.y + 5.0,
                    w: tr.w - 32.0,
                    h: 16.0,
                },
                theme.text_primary,
            );
            draw_text_s(
                &self.dc,
                style.subtitle_zh(),
                &self.fmt_row_sub,
                Rect {
                    x: tr.x + 12.0,
                    y: tr.y + 22.0,
                    w: tr.w - 24.0,
                    h: 14.0,
                },
                theme.text_secondary,
            );
            if selected {
                self.svg.draw(
                    &self.dc,
                    IconKind::Check,
                    tr.x + tr.w - 16.0,
                    tr.y + 14.0,
                    12.5,
                    theme.icon_primary,
                    0.95,
                );
            }
        }

        // Expanded card layout dropdown
        let exp_card = Rect {
            x: cx,
            y: style_card.y + style_card.h + 10.0,
            w: cw,
            h: 46.0,
        };
        draw_card(&self.dc, exp_card, theme);
        draw_setting_row_header(
            &self.dc,
            &mut self.svg,
            exp_card,
            IconKind::Layout,
            "展开态卡片布局",
            "悬停或点击资源区域时展开的详细硬件卡片样式",
            theme,
            &self.fmt_row_title,
            &self.fmt_row_sub,
            216.0,
        );
        let dd_res_exp = Rect {
            x: exp_card.x + exp_card.w - 208.0,
            y: exp_card.y + (exp_card.h - 26.0) * 0.5,
            w: 170.0,
            h: 26.0,
        };
        if dd_res_exp.y + dd_res_exp.h > clip_top && dd_res_exp.y < clip_bottom {
            self.zones.push(HitZone {
                id: ControlId::Dropdown(DropdownKind::ResourceExpandedStyle),
                rect: dd_res_exp,
            });
        }
        draw_dropdown(
            &self.dc,
            &mut self.svg,
            dd_res_exp,
            cfg.resource_expanded_style.label_zh(),
            self.open_dropdown
                .is_some_and(|(k, _)| k == DropdownKind::ResourceExpandedStyle),
            self.hovered == Some(ControlId::Dropdown(DropdownKind::ResourceExpandedStyle)),
            theme,
            &self.fmt_btn,
        );
        self.push_reset_btn_clipped(exp_card, ResetField::ResourceExpandedStyle, cfg, theme, clip_top);

        // Order control card (< >)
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

        if self.max_scroll_y > 0.5 {
            let view_h = clip_bottom - clip_top;
            let content_h = (total_bottom - clip_top).max(view_h);
            let track_h = view_h - 8.0;
            let thumb_h = (track_h * (view_h / content_h)).clamp(28.0, track_h);
            let frac = (self.scroll_y / self.max_scroll_y).clamp(0.0, 1.0);
            let thumb_y = clip_top + 4.0 + (track_h - thumb_h) * frac;
            fill_rr(
                &self.dc,
                Rect {
                    x: SETTINGS_W_DIP - 7.0,
                    y: thumb_y,
                    w: 3.5,
                    h: thumb_h,
                },
                1.75,
                theme.card_border,
            );
        }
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
                "在灵动岛右侧独立显示实时上传与下载速度，不改变灵动岛高度",
                ControlId::ToggleNetworkWidget,
                ResetField::NetworkWidgetEnabled,
                cfg.network_widget_enabled,
            ),
            (
                IconKind::Download,
                "显示下载速度",
                "实时显示当前活跃网卡的下行吞吐速率",
                ControlId::ToggleNetworkDownload,
                ResetField::NetworkShowDownload,
                cfg.network_show_download,
            ),
            (
                IconKind::Upload,
                "显示上传速度",
                "实时显示当前活跃网卡的上行吞吐速率",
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
            if i > 0 {
                self.draw_divider(card1.x + 12.0, row.y, card1.w - 24.0, theme);
            }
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
                let dd_exp = Rect {
                    x: toggle.x - 86.0,
                    y: row.y + (row_h - 24.0) * 0.5,
                    w: 78.0,
                    h: 24.0,
                };
                self.zones.push(HitZone {
                    id: ControlId::Dropdown(DropdownKind::NetworkExpandMode),
                    rect: dd_exp,
                });
                draw_dropdown(
                    &self.dc,
                    &mut self.svg,
                    dd_exp,
                    cfg.network_expand_mode.label_zh(),
                    self.hovered == Some(ControlId::Dropdown(DropdownKind::NetworkExpandMode)),
                    self.open_dropdown
                        .is_some_and(|(k, _)| k == DropdownKind::NetworkExpandMode),
                    theme,
                    &self.fmt_btn,
                );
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

        // Style selector card (2x2 grid)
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
            "选择网络监控在灵动岛上的形态与布局",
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
            let col = (idx % 2) as f32;
            let row = (idx / 2) as f32;
            let tr = Rect {
                x: style_card.x + pad_x + col * (tile_w + gap),
                y: grid_y + row * (tile_h + gap),
                w: tile_w,
                h: tile_h,
            };
            let id = ControlId::SelectNetworkStyle(*style);
            self.zones.push(HitZone { id, rect: tr });
            let selected = cfg.network_style == *style;
            let hovered = self.hovered == Some(id);
            fill_rr(
                &self.dc,
                tr,
                5.0,
                if selected {
                    theme.active_bg
                } else if hovered {
                    theme.hover_bg
                } else {
                    theme.pill_bg
                },
            );
            stroke_rr(
                &self.dc,
                tr,
                5.0,
                if selected { 1.4 } else { 1.0 },
                if selected {
                    theme.accent
                } else {
                    theme.card_border
                },
            );
            draw_text_s(
                &self.dc,
                style.label_zh(),
                &self.fmt_row_title,
                Rect {
                    x: tr.x + 12.0,
                    y: tr.y + 5.0,
                    w: tr.w - 32.0,
                    h: 16.0,
                },
                theme.text_primary,
            );
            draw_text_s(
                &self.dc,
                style.subtitle_zh(),
                &self.fmt_row_sub,
                Rect {
                    x: tr.x + 12.0,
                    y: tr.y + 22.0,
                    w: tr.w - 24.0,
                    h: 14.0,
                },
                theme.text_secondary,
            );
            if selected {
                self.svg.draw(
                    &self.dc,
                    IconKind::Check,
                    tr.x + tr.w - 16.0,
                    tr.y + 14.0,
                    12.5,
                    theme.icon_primary,
                    0.95,
                );
            }
        }

        // Expanded card layout dropdown
        let exp_card = Rect {
            x: cx,
            y: style_card.y + style_card.h + 12.0,
            w: cw,
            h: 46.0,
        };
        draw_card(&self.dc, exp_card, theme);
        draw_setting_row_header(
            &self.dc,
            &mut self.svg,
            exp_card,
            IconKind::Layout,
            "展开态卡片布局",
            "悬停或点击网络区域时展开的流量与吞吐卡片样式",
            theme,
            &self.fmt_row_title,
            &self.fmt_row_sub,
            216.0,
        );
        let dd_net_exp = Rect {
            x: exp_card.x + exp_card.w - 208.0,
            y: exp_card.y + (exp_card.h - 26.0) * 0.5,
            w: 170.0,
            h: 26.0,
        };
        self.zones.push(HitZone {
            id: ControlId::Dropdown(DropdownKind::NetworkExpandedStyle),
            rect: dd_net_exp,
        });
        draw_dropdown(
            &self.dc,
            &mut self.svg,
            dd_net_exp,
            cfg.network_expanded_style.label_zh(),
            self.hovered == Some(ControlId::Dropdown(DropdownKind::NetworkExpandedStyle)),
            self.open_dropdown
                .is_some_and(|(k, _)| k == DropdownKind::NetworkExpandedStyle),
            theme,
            &self.fmt_btn,
        );
        self.push_reset_btn(exp_card, ResetField::NetworkExpandedStyle, cfg, theme);

        // Order control card (< >)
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
        let result = self
            .city_search_slot
            .lock()
            .ok()
            .and_then(|mut g| g.take());
        let Some(res) = result else {
            return (false, false);
        };
        self.city_search_pending = false;
        self.sync_telemetry_timer();
        let mut cfg_changed = false;
        if let Some(err) = res.error {
            self.city_candidates.clear();
            // Auto-fallback to outbound IP location when search fails or yields no match
            cfg.weather_auto_location = true;
            cfg.save();
            cfg_changed = true;
            self.city_search_status = format!("{}，已自动切换回出口 IP 定位", err);
        } else if res.candidates.is_empty() {
            self.city_candidates.clear();
            cfg.weather_auto_location = true;
            cfg.save();
            cfg_changed = true;
            self.city_search_status = format!("未匹配到“{}”，已自动切换回出口 IP 定位", res.query);
        } else {
            self.city_search_status = format!("找到 {} 个匹配城市，请点击选择", res.candidates.len());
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
        if ch.is_control() {
            return (false, false);
        }
        self.last_activity_at = Instant::now();
        let mut s = [0u8; 4];
        let ins = ch.encode_utf8(&mut s);
        self.apply_input_insert(field, ins, cfg)
    }

    pub fn on_keydown(
        &mut self,
        vk: u32,
        ctrl: bool,
        shift: bool,
        cfg: &mut AppConfig,
    ) -> (bool, bool) {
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
        // VK_BACK=0x08, VK_RETURN=0x0D, VK_ESCAPE=0x1B, VK_END=0x23, VK_HOME=0x24,
        // VK_LEFT=0x25, VK_RIGHT=0x27, VK_DELETE=0x2E, A=0x41, C=0x43, V=0x56, X=0x58
        match vk {
            0x25 => {
                // VK_LEFT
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
                // VK_RIGHT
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
                // VK_HOME
                let len = self.input_text_clone(field, cfg).chars().count();
                text_move_caret(len, &mut self.input_caret, &mut self.input_anchor, 0, shift);
                (true, false)
            }
            0x23 => {
                // VK_END
                let len = self.input_text_clone(field, cfg).chars().count();
                text_move_caret(len, &mut self.input_caret, &mut self.input_anchor, len, shift);
                (true, false)
            }
            0x41 if ctrl => {
                // Ctrl+A
                let len = self.input_text_clone(field, cfg).chars().count();
                self.input_anchor = 0;
                self.input_caret = len;
                (true, false)
            }
            0x43 if ctrl => {
                // Ctrl+C
                let text = self.input_text_clone(field, cfg);
                let sel = text_selected_slice(&text, self.input_caret, self.input_anchor);
                let to_copy = if sel.is_empty() { text.as_str() } else { sel };
                if !to_copy.is_empty() {
                    write_clipboard_unicode(to_copy);
                }
                (false, false)
            }
            0x58 if ctrl => {
                // Ctrl+X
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
                    let clean: String = clip
                        .chars()
                        .filter(|c| !c.is_control())
                        .take(128)
                        .collect();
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
                    self.cal_form_hint = "开始时间格式应为 HH:MM（留空为全天）".to_string();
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
        }
    }

    fn input_field_limits(field: WeatherInputField) -> (usize, bool) {
        // Returns (max_chars, persists_to_cfg_immediately)
        match field {
            WeatherInputField::CityQuery => (32, false),
            WeatherInputField::QWeatherHost => (96, true),
            WeatherInputField::QWeatherKey => (128, true),
            WeatherInputField::OwmKey => (128, true),
            WeatherInputField::CalendarIcsUrl => (256, true),
            WeatherInputField::CalendarTitle => (40, false),
            WeatherInputField::CalendarDate => (10, false),
            WeatherInputField::CalendarTime | WeatherInputField::CalendarEndTime => (5, false),
        }
    }

    fn input_char_allowed(field: WeatherInputField, ch: char) -> bool {
        if ch.is_control() {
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

    fn caret_x_for_index(&self, text: &str, char_idx: usize) -> f32 {
        if text.is_empty() || char_idx == 0 {
            return 0.0;
        }
        let utf16_pos: u32 = text
            .chars()
            .take(char_idx)
            .map(|c| c.len_utf16() as u32)
            .sum();
        crate::gfx::with_utf16(text, |wide| unsafe {
            let Ok(layout) = self
                .dwrite_factory
                .CreateTextLayout(wide, &self.fmt_input, 4096.0, 26.0)
            else {
                return 0.0;
            };
            let mut px = 0.0f32;
            let mut py = 0.0f32;
            let mut metrics =
                windows::Win32::Graphics::DirectWrite::DWRITE_HIT_TEST_METRICS::default();
            if layout
                .HitTestTextPosition(utf16_pos, false, &mut px, &mut py, &mut metrics)
                .is_ok()
            {
                px.max(0.0)
            } else {
                0.0
            }
        })
    }

    fn hit_test_input_x(&self, text: &str, local_x: f32) -> usize {
        if text.is_empty() || local_x <= 0.0 {
            return 0;
        }
        crate::gfx::with_utf16(text, |wide| unsafe {
            let Ok(layout) = self
                .dwrite_factory
                .CreateTextLayout(wide, &self.fmt_input, 4096.0, 26.0)
            else {
                return text.chars().count();
            };
            let mut is_trailing = windows::Win32::Foundation::BOOL(0);
            let mut is_inside = windows::Win32::Foundation::BOOL(0);
            let mut metrics =
                windows::Win32::Graphics::DirectWrite::DWRITE_HIT_TEST_METRICS::default();
            if layout
                .HitTestPoint(local_x, 12.0, &mut is_trailing, &mut is_inside, &mut metrics)
                .is_err()
            {
                return text.chars().count();
            }
            let target_u16 =
                metrics.textPosition as usize + usize::from(is_trailing.as_bool());
            let mut u16_acc = 0usize;
            for (ci, ch) in text.chars().enumerate() {
                if u16_acc >= target_u16 {
                    return ci;
                }
                u16_acc += ch.len_utf16();
            }
            text.chars().count()
        })
    }

    fn compute_input_scroll_x(&self, text: &str, caret: usize, inner_w: f32) -> f32 {
        let cx = self.caret_x_for_index(text, caret);
        let pad = 6.0;
        if cx > inner_w - pad {
            (cx - (inner_w - pad)).max(0.0)
        } else {
            0.0
        }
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
        unfocused_border: bool,
    ) {
        let id = ControlId::InputWeather(field);
        if box_r.y + box_r.h > clip_top && box_r.y < SETTINGS_H_DIP {
            self.zones.push(HitZone { id, rect: box_r });
        }
        let focused = self.focused_input == Some(field);
        let hovered = self.hovered == Some(id);
        fill_rr(
            &self.dc,
            box_r,
            5.0,
            if focused {
                theme.active_bg
            } else if hovered {
                theme.hover_bg
            } else {
                unfocused_bg
            },
        );
        if focused {
            stroke_rr(&self.dc, box_r, 5.0, 1.3, theme.accent);
        } else if unfocused_border {
            stroke_rr(&self.dc, box_r, 5.0, 1.0, theme.card_border);
        }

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

        if val.is_empty() {
            if !focused {
                draw_text_s(
                    &self.dc,
                    placeholder,
                    &self.fmt_input,
                    inner_r,
                    theme.text_muted,
                );
            } else {
                let caret_r = Rect {
                    x: inner_r.x + 0.5,
                    y: inner_r.y + (inner_r.h - 15.0) * 0.5,
                    w: 1.4,
                    h: 15.0,
                };
                fill_rr(&self.dc, caret_r, 0.7, theme.text_primary);
            }
        } else if !focused {
            let disp = if mask && val.len() > 6 {
                format!("{}••••{}", &val[..3], &val[val.len() - 3..])
            } else {
                val.to_string()
            };
            draw_text_s(
                &self.dc,
                &disp,
                &self.fmt_input,
                Rect { w: 4096.0, ..inner_r },
                theme.text_primary,
            );
        } else {
            let char_len = val.chars().count();
            let caret = self.input_caret.min(char_len);
            let anchor = self.input_anchor.min(char_len);
            let scroll_x = self.compute_input_scroll_x(val, caret, inner_r.w);
            let (sel_s, sel_e) = text_selection_range(caret, anchor, char_len);
            if sel_s < sel_e {
                let x0 = self.caret_x_for_index(val, sel_s) - scroll_x;
                let x1 = self.caret_x_for_index(val, sel_e) - scroll_x;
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
            draw_text_s(
                &self.dc,
                val,
                &self.fmt_input,
                Rect {
                    x: inner_r.x - scroll_x,
                    y: inner_r.y,
                    w: 4096.0,
                    h: inner_r.h,
                },
                theme.text_primary,
            );
            let cx = self.caret_x_for_index(val, caret) - scroll_x;
            let caret_r = Rect {
                x: inner_r.x + cx,
                y: inner_r.y + (inner_r.h - 15.0) * 0.5,
                w: 1.4,
                h: 15.0,
            };
            fill_rr(&self.dc, caret_r, 0.7, theme.text_primary);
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

        // Card 1: Master toggle + Weather provider + optional API Host / Key inputs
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

        // Row 1: Master toggle (+ per-widget expand mode dropdown when global widget expand is on)
        let r0 = Rect { h: row_h, ..card1 };
        let show_weather_expand_dd = cfg.weather_widget_enabled && cfg.widget_expand_enabled;
        draw_setting_row_header(
            &self.dc,
            &mut self.svg,
            r0,
            IconKind::Weather,
            "开启天气显示",
            "每 30 分钟自动更新一次，极低额度消耗且不改变灵动岛高度",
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
            let dd_exp = Rect {
                x: toggle.x - 86.0,
                y: r0.y + (row_h - 24.0) * 0.5,
                w: 78.0,
                h: 24.0,
            };
            if dd_exp.y + dd_exp.h > clip_top && dd_exp.y < SETTINGS_H_DIP {
                self.zones.push(HitZone {
                    id: ControlId::Dropdown(DropdownKind::WeatherExpandMode),
                    rect: dd_exp,
                });
            }
            draw_dropdown(
                &self.dc,
                &mut self.svg,
                dd_exp,
                cfg.weather_expand_mode.label_zh(),
                self.hovered == Some(ControlId::Dropdown(DropdownKind::WeatherExpandMode)),
                self.open_dropdown
                    .is_some_and(|(k, _)| k == DropdownKind::WeatherExpandMode),
                theme,
                &self.fmt_btn,
            );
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

        // Row 2: Weather Provider dropdown
        let r1 = Rect {
            y: card1.y + row_h,
            h: row_h,
            ..card1
        };
        self.draw_divider(card1.x + 12.0, r1.y, card1.w - 24.0, theme);
        draw_setting_row_header(
            &self.dc,
            &mut self.svg,
            r1,
            IconKind::Globe,
            "天气数据来源",
            "默认 Open-Meteo 免费直连；如需和风/付费源请切换并填 Key",
            theme,
            &self.fmt_row_title,
            &self.fmt_row_sub,
            234.0,
        );
        let dd_prov = Rect {
            x: r1.x + r1.w - 224.0,
            y: r1.y + (row_h - 26.0) * 0.5,
            w: 186.0,
            h: 26.0,
        };
        if dd_prov.y + dd_prov.h > clip_top && dd_prov.y < SETTINGS_H_DIP {
            self.zones.push(HitZone {
                id: ControlId::Dropdown(DropdownKind::WeatherProvider),
                rect: dd_prov,
            });
        }
        draw_dropdown(
            &self.dc,
            &mut self.svg,
            dd_prov,
            cfg.weather_provider.label_zh(),
            self.hovered == Some(ControlId::Dropdown(DropdownKind::WeatherProvider)),
            self.open_dropdown.is_some_and(|(k, _)| k == DropdownKind::WeatherProvider),
            theme,
            &self.fmt_btn,
        );
        self.push_reset_btn_clipped(r1, ResetField::WeatherProvider, cfg, theme, clip_top);

        // Optional API Host / Key rows for QWeather or OpenWeatherMap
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
                "和风控制台专属域名（如 devapi.qweather.com）",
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
                "点击输入框粘贴（Ctrl+V）并按回车生效",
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
                "需用户自备付费/个人 Key，点击粘贴（Ctrl+V）生效",
                WeatherInputField::OwmKey,
                &cfg.weather_owm_key,
                "输入 OpenWeatherMap API Key…",
                true,
                clip_top,
                theme,
            );
        }

        y += card1_h + 10.0;

        // Card 2: City location mode + manual city search + candidate list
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
            "自动依据出口 IP 定位所在城市（未匹配手动城市时亦自动回退）".to_string()
        } else if !cfg.weather_city_name.is_empty() {
            format!("当前已锁定：{}（可在下方重新检索切换）", cfg.weather_city_name)
        } else {
            "请在下方输入城市名并点击检索，选择匹配结果".to_string()
        };
        let loc_row = Rect { h: row_h, ..card2 };
        draw_setting_row_header(
            &self.dc,
            &mut self.svg,
            loc_row,
            IconKind::Locate,
            "定位城市",
            &loc_sub,
            theme,
            &self.fmt_row_title,
            &self.fmt_row_sub,
            210.0,
        );
        let dd_loc = Rect {
            x: loc_row.x + loc_row.w - 200.0,
            y: loc_row.y + (row_h - 26.0) * 0.5,
            w: 162.0,
            h: 26.0,
        };
        if dd_loc.y + dd_loc.h > clip_top && dd_loc.y < SETTINGS_H_DIP {
            self.zones.push(HitZone {
                id: ControlId::Dropdown(DropdownKind::WeatherLocationMode),
                rect: dd_loc,
            });
        }
        draw_dropdown(
            &self.dc,
            &mut self.svg,
            dd_loc,
            if cfg.weather_auto_location {
                "自动定位（出口 IP）"
            } else {
                "手动指定城市"
            },
            self.hovered == Some(ControlId::Dropdown(DropdownKind::WeatherLocationMode)),
            self.open_dropdown
                .is_some_and(|(k, _)| k == DropdownKind::WeatherLocationMode),
            theme,
            &self.fmt_btn,
        );
        self.push_reset_btn_clipped(loc_row, ResetField::WeatherLocation, cfg, theme, clip_top);

        let mut inner_y = card2.y + row_h;
        if show_manual {
            self.draw_divider(card2.x + 12.0, inner_y, card2.w - 24.0, theme);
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
                "输入城市名（如 上海 / Beijing）…",
                false,
                clip_top,
                theme,
                theme.pill_bg,
                true,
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
                fill_rr(&self.dc, cr, 5.0, if hov { theme.hover_bg } else { theme.pill_bg });
                stroke_rr(&self.dc, cr, 5.0, 1.0, theme.card_border);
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

        // Card 3: Combination dropdowns for Island compact & expanded layout styles
        let card3 = Rect {
            x: cx,
            y,
            w: cw,
            h: row_h * 3.0,
        };
        draw_card(&self.dc, card3, theme);

        let p_row = Rect { h: row_h, ..card3 };
        draw_setting_row_header(
            &self.dc,
            &mut self.svg,
            p_row,
            IconKind::Style,
            "灵动岛主显示组合",
            "自由选择图标、城市、天气状况与温度的搭配形态",
            theme,
            &self.fmt_row_title,
            &self.fmt_row_sub,
            210.0,
        );
        let dd_prim = Rect {
            x: p_row.x + p_row.w - 200.0,
            y: p_row.y + (row_h - 26.0) * 0.5,
            w: 162.0,
            h: 26.0,
        };
        if dd_prim.y + dd_prim.h > clip_top && dd_prim.y < SETTINGS_H_DIP {
            self.zones.push(HitZone {
                id: ControlId::Dropdown(DropdownKind::WeatherPrimaryLayout),
                rect: dd_prim,
            });
        }
        draw_dropdown(
            &self.dc,
            &mut self.svg,
            dd_prim,
            cfg.weather_primary_layout.label_zh(),
            self.hovered == Some(ControlId::Dropdown(DropdownKind::WeatherPrimaryLayout)),
            self.open_dropdown
                .is_some_and(|(k, _)| k == DropdownKind::WeatherPrimaryLayout),
            theme,
            &self.fmt_btn,
        );
        self.push_reset_btn_clipped(p_row, ResetField::WeatherPrimaryLayout, cfg, theme, clip_top);

        let e_row = Rect {
            y: card3.y + row_h,
            h: row_h,
            ..card3
        };
        self.draw_divider(card3.x + 12.0, e_row.y, card3.w - 24.0, theme);
        draw_setting_row_header(
            &self.dc,
            &mut self.svg,
            e_row,
            IconKind::Metric,
            "附加气象数据",
            "可叠加显示湿度、风速或体感温度",
            theme,
            &self.fmt_row_title,
            &self.fmt_row_sub,
            210.0,
        );
        let dd_extra = Rect {
            x: e_row.x + e_row.w - 200.0,
            y: e_row.y + (row_h - 26.0) * 0.5,
            w: 162.0,
            h: 26.0,
        };
        if dd_extra.y + dd_extra.h > clip_top && dd_extra.y < SETTINGS_H_DIP {
            self.zones.push(HitZone {
                id: ControlId::Dropdown(DropdownKind::WeatherExtraMetric),
                rect: dd_extra,
            });
        }
        draw_dropdown(
            &self.dc,
            &mut self.svg,
            dd_extra,
            cfg.weather_extra_metric.label_zh(),
            self.hovered == Some(ControlId::Dropdown(DropdownKind::WeatherExtraMetric)),
            self.open_dropdown
                .is_some_and(|(k, _)| k == DropdownKind::WeatherExtraMetric),
            theme,
            &self.fmt_btn,
        );
        self.push_reset_btn_clipped(e_row, ResetField::WeatherExtraMetric, cfg, theme, clip_top);

        let wexp_row = Rect {
            y: card3.y + row_h * 2.0,
            h: row_h,
            ..card3
        };
        self.draw_divider(card3.x + 12.0, wexp_row.y, card3.w - 24.0, theme);
        draw_setting_row_header(
            &self.dc,
            &mut self.svg,
            wexp_row,
            IconKind::Layout,
            "展开态天气卡片布局",
            "悬停或点击天气区域时展开的动态气象卡片样式",
            theme,
            &self.fmt_row_title,
            &self.fmt_row_sub,
            210.0,
        );
        let dd_wexp = Rect {
            x: wexp_row.x + wexp_row.w - 200.0,
            y: wexp_row.y + (row_h - 26.0) * 0.5,
            w: 162.0,
            h: 26.0,
        };
        if dd_wexp.y + dd_wexp.h > clip_top && dd_wexp.y < SETTINGS_H_DIP {
            self.zones.push(HitZone {
                id: ControlId::Dropdown(DropdownKind::WeatherExpandedStyle),
                rect: dd_wexp,
            });
        }
        draw_dropdown(
            &self.dc,
            &mut self.svg,
            dd_wexp,
            cfg.weather_expanded_style.label_zh(),
            self.hovered == Some(ControlId::Dropdown(DropdownKind::WeatherExpandedStyle)),
            self.open_dropdown
                .is_some_and(|(k, _)| k == DropdownKind::WeatherExpandedStyle),
            theme,
            &self.fmt_btn,
        );
        self.push_reset_btn_clipped(
            wexp_row,
            ResetField::WeatherExpandedStyle,
            cfg,
            theme,
            clip_top,
        );

        y += card3.h + 10.0;

        // Card 4: Island display ordering (< >)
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
            h: if cfg.clipboard_widget_enabled { row_h * 2.0 } else { row_h },
        };
        draw_card(&self.dc, card1, theme);

        // Row 0: Master toggle + per-widget expand mode dropdown
        let r0 = Rect { h: row_h, ..card1 };
        let show_expand_dd = cfg.clipboard_widget_enabled && cfg.widget_expand_enabled;
        draw_setting_row_header(
            &self.dc,
            &mut self.svg,
            r0,
            IconKind::Log,
            "开启剪贴板",
            "直连 Windows 系统剪贴板（支持文本与图片），一键回贴与同步管理",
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
            let dd_exp = Rect {
                x: toggle.x - 86.0,
                y: r0.y + (row_h - 24.0) * 0.5,
                w: 78.0,
                h: 24.0,
            };
            self.zones.push(HitZone {
                id: ControlId::Dropdown(DropdownKind::ClipboardExpandMode),
                rect: dd_exp,
            });
            draw_dropdown(
                &self.dc,
                &mut self.svg,
                dd_exp,
                cfg.clipboard_expand_mode.label_zh(),
                self.hovered == Some(ControlId::Dropdown(DropdownKind::ClipboardExpandMode)),
                self.open_dropdown
                    .is_some_and(|(k, _)| k == DropdownKind::ClipboardExpandMode),
                theme,
                &self.fmt_btn,
            );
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

        // Row 1: Max retained items dropdown
        let r1 = Rect {
            y: card1.y + row_h,
            h: row_h,
            ..card1
        };
        self.draw_divider(card1.x + 12.0, r1.y, card1.w - 24.0, theme);
        draw_setting_row_header(
            &self.dc,
            &mut self.svg,
            r1,
            IconKind::WidgetExpand,
            "历史保留条数",
            "自动淘汰最早的未固定记录，始终保持极低内存占用",
            theme,
            &self.fmt_row_title,
            &self.fmt_row_sub,
            190.0,
        );
        let dd_max = Rect {
            x: r1.x + r1.w - 180.0,
            y: r1.y + (row_h - 26.0) * 0.5,
            w: 142.0,
            h: 26.0,
        };
        self.zones.push(HitZone {
            id: ControlId::Dropdown(DropdownKind::ClipboardMaxItems),
            rect: dd_max,
        });
        let max_label = format!("{} 条", cfg.clipboard_max_items);
        draw_dropdown(
            &self.dc,
            &mut self.svg,
            dd_max,
            &max_label,
            self.hovered == Some(ControlId::Dropdown(DropdownKind::ClipboardMaxItems)),
            self.open_dropdown
                .is_some_and(|(k, _)| k == DropdownKind::ClipboardMaxItems),
            theme,
            &self.fmt_btn,
        );
        self.push_reset_btn(r1, ResetField::ClipboardMaxItems, cfg, theme);

        // Card 2: Compact island display style (3 monochrome flat tiles)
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
            "选择剪贴板在灵动岛常态下的极简黑白形态",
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
            let col = (idx % 2) as f32;
            let row = (idx / 2) as f32;
            let tr = Rect {
                x: style_card.x + pad_x + col * (tile_w + gap),
                y: grid_y + row * (tile_h + gap),
                w: tile_w,
                h: tile_h,
            };
            let id = ControlId::SelectClipboardStyle(*style);
            self.zones.push(HitZone { id, rect: tr });
            let selected = cfg.clipboard_style == *style;
            let hovered = self.hovered == Some(id);
            fill_rr(
                &self.dc,
                tr,
                5.0,
                if selected {
                    theme.active_bg
                } else if hovered {
                    theme.hover_bg
                } else {
                    theme.pill_bg
                },
            );
            stroke_rr(
                &self.dc,
                tr,
                5.0,
                if selected { 1.4 } else { 1.0 },
                if selected {
                    theme.accent
                } else {
                    theme.card_border
                },
            );
            draw_text_s(
                &self.dc,
                style.label_zh(),
                &self.fmt_row_title,
                Rect {
                    x: tr.x + 12.0,
                    y: tr.y + 5.0,
                    w: tr.w - 32.0,
                    h: 16.0,
                },
                theme.text_primary,
            );
            draw_text_s(
                &self.dc,
                style.subtitle_zh(),
                &self.fmt_row_sub,
                Rect {
                    x: tr.x + 12.0,
                    y: tr.y + 22.0,
                    w: tr.w - 24.0,
                    h: 14.0,
                },
                theme.text_secondary,
            );
            if selected {
                self.svg.draw(
                    &self.dc,
                    IconKind::Check,
                    tr.x + tr.w - 16.0,
                    tr.y + 14.0,
                    12.5,
                    theme.icon_primary,
                    0.95,
                );
            }
        }

        // Card 3: Expanded layout dropdown
        let exp_card = Rect {
            x: cx,
            y: style_card.y + style_card.h + 12.0,
            w: cw,
            h: 46.0,
        };
        draw_card(&self.dc, exp_card, theme);
        draw_setting_row_header(
            &self.dc,
            &mut self.svg,
            exp_card,
            IconKind::WidgetExpand,
            "展开态卡片布局",
            "悬停、点击或翻页至剪贴板时的平面黑白卡片布局",
            theme,
            &self.fmt_row_title,
            &self.fmt_row_sub,
            216.0,
        );
        let dd_exp = Rect {
            x: exp_card.x + exp_card.w - 208.0,
            y: exp_card.y + (exp_card.h - 26.0) * 0.5,
            w: 170.0,
            h: 26.0,
        };
        self.zones.push(HitZone {
            id: ControlId::Dropdown(DropdownKind::ClipboardExpandedStyle),
            rect: dd_exp,
        });
        draw_dropdown(
            &self.dc,
            &mut self.svg,
            dd_exp,
            cfg.clipboard_expanded_style.label_zh(),
            self.hovered == Some(ControlId::Dropdown(DropdownKind::ClipboardExpandedStyle)),
            self.open_dropdown
                .is_some_and(|(k, _)| k == DropdownKind::ClipboardExpandedStyle),
            theme,
            &self.fmt_btn,
        );
        self.push_reset_btn(exp_card, ResetField::ClipboardExpandedStyle, cfg, theme);

        // Card 4: Island display ordering (< >)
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
            "自动读取本机电池、蓝牙外设及全品牌 2.4G HID 无线设备电量",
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
            let dd_exp = Rect {
                x: toggle.x - 86.0,
                y: card1.y + (row_h - 24.0) * 0.5,
                w: 78.0,
                h: 24.0,
            };
            self.zones.push(HitZone {
                id: ControlId::Dropdown(DropdownKind::BatteryExpandMode),
                rect: dd_exp,
            });
            draw_dropdown(
                &self.dc,
                &mut self.svg,
                dd_exp,
                cfg.battery_expand_mode.label_zh(),
                self.hovered == Some(ControlId::Dropdown(DropdownKind::BatteryExpandMode)),
                self.open_dropdown
                    .is_some_and(|(k, _)| k == DropdownKind::BatteryExpandMode),
                theme,
                &self.fmt_btn,
            );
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

        // Card 2: Compact island display style (3 tiles)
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
            "低电设备自动优先上岛提醒，选择常态电量呈现形态",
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
            let col = (idx % 2) as f32;
            let row = (idx / 2) as f32;
            let tr = Rect {
                x: style_card.x + pad_x + col * (tile_w + gap),
                y: grid_y + row * (tile_h + gap),
                w: tile_w,
                h: tile_h,
            };
            let id = ControlId::SelectBatteryStyle(*style);
            self.zones.push(HitZone { id, rect: tr });
            let selected = cfg.battery_style == *style;
            let hovered = self.hovered == Some(id);
            fill_rr(
                &self.dc,
                tr,
                5.0,
                if selected {
                    theme.active_bg
                } else if hovered {
                    theme.hover_bg
                } else {
                    theme.pill_bg
                },
            );
            stroke_rr(
                &self.dc,
                tr,
                5.0,
                if selected { 1.4 } else { 1.0 },
                if selected { theme.accent } else { theme.card_border },
            );
            draw_text_s(
                &self.dc,
                style.label_zh(),
                &self.fmt_row_title,
                Rect { x: tr.x + 12.0, y: tr.y + 5.0, w: tr.w - 32.0, h: 16.0 },
                theme.text_primary,
            );
            draw_text_s(
                &self.dc,
                style.subtitle_zh(),
                &self.fmt_row_sub,
                Rect { x: tr.x + 12.0, y: tr.y + 22.0, w: tr.w - 24.0, h: 14.0 },
                theme.text_secondary,
            );
            if selected {
                self.svg.draw(
                    &self.dc,
                    IconKind::Check,
                    tr.x + tr.w - 16.0,
                    tr.y + 14.0,
                    12.5,
                    theme.icon_primary,
                    0.95,
                );
            }
        }

        // Card 3: Expanded card layout dropdown
        let exp_card = Rect {
            x: cx,
            y: style_card.y + style_card.h + 12.0,
            w: cw,
            h: 46.0,
        };
        draw_card(&self.dc, exp_card, theme);
        draw_setting_row_header(
            &self.dc,
            &mut self.svg,
            exp_card,
            IconKind::WidgetExpand,
            "展开态卡片布局",
            "悬停、点击或翻页至设备电量时的有光 Bento 卡片样式",
            theme,
            &self.fmt_row_title,
            &self.fmt_row_sub,
            216.0,
        );
        let dd_exp = Rect {
            x: exp_card.x + exp_card.w - 208.0,
            y: exp_card.y + (exp_card.h - 26.0) * 0.5,
            w: 170.0,
            h: 26.0,
        };
        self.zones.push(HitZone {
            id: ControlId::Dropdown(DropdownKind::BatteryExpandedStyle),
            rect: dd_exp,
        });
        draw_dropdown(
            &self.dc,
            &mut self.svg,
            dd_exp,
            cfg.battery_expanded_style.label_zh(),
            self.hovered == Some(ControlId::Dropdown(DropdownKind::BatteryExpandedStyle)),
            self.open_dropdown
                .is_some_and(|(k, _)| k == DropdownKind::BatteryExpandedStyle),
            theme,
            &self.fmt_btn,
        );
        self.push_reset_btn(exp_card, ResetField::BatteryExpandedStyle, cfg, theme);

        // Card 4: Island display ordering (< >)
        self.render_widget_order_card(
            cx,
            exp_card.y + exp_card.h + 12.0,
            cw,
            WidgetKind::Battery,
            cfg,
            theme,
        );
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

        // Section 1: Master toggle + 3-state expand dropdown (single flat card)
        let card1 = Rect { x: cx, y, w: cw, h: row_h };
        draw_card(&self.dc, card1, theme);
        let show_expand_dd = cfg.calendar_widget_enabled && cfg.widget_expand_enabled;
        draw_setting_row_header(
            &self.dc,
            &mut self.svg,
            card1,
            IconKind::Calendar,
            "开启日历日程",
            "常态仅显示「无日程」或「取快递 24m后」，超大展开态支持年月钻取与双栏日程",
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
            let dd_exp = Rect {
                x: toggle.x - 86.0,
                y: card1.y + (row_h - 24.0) * 0.5,
                w: 78.0,
                h: 24.0,
            };
            if dd_exp.y + dd_exp.h > clip_top && dd_exp.y < SETTINGS_H_DIP {
                self.zones.push(HitZone {
                    id: ControlId::Dropdown(DropdownKind::CalendarExpandMode),
                    rect: dd_exp,
                });
            }
            draw_dropdown(
                &self.dc,
                &mut self.svg,
                dd_exp,
                cfg.calendar_expand_mode.label_zh(),
                self.hovered == Some(ControlId::Dropdown(DropdownKind::CalendarExpandMode)),
                self.open_dropdown
                    .is_some_and(|(k, _)| k == DropdownKind::CalendarExpandMode),
                theme,
                &self.fmt_btn,
            );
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

        // Section 2: ICS Subscription URL / Local .ics path (single flat card)
        let card2 = Rect { x: cx, y, w: cw, h: row_h };
        draw_card(&self.dc, card2, theme);
        self.draw_weather_input_row(
            card2,
            "ICS 日历订阅（可选）",
            "粘贴 iCloud / Outlook / 飞书 / 钉钉 .ics 链接或本地文件路径",
            WeatherInputField::CalendarIcsUrl,
            &cfg.calendar_ics_url,
            "https://... 或本地 .ics 路径",
            false,
            clip_top,
            theme,
        );
        y += card2.h + 16.0;

        // Section 3: Calm Agenda Header — flat filter tabs + single "+ 新建日程" toggle
        let mut tab_x = cx;
        for (filter_idx, label) in [
            (0u8, format!("全部 ({})", all_cnt)),
            (1u8, format!("今日 ({})", today_cnt)),
            (2u8, format!("近期 ({})", recent_cnt)),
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
            5.0,
            if self.cal_composer_open {
                theme.card_bg
            } else if tog_hov {
                theme.hover_bg
            } else {
                theme.active_bg
            },
        );
        if !self.cal_composer_open {
            stroke_rr(&self.dc, toggle_add_r, 5.0, 1.0, theme.accent);
        }
        draw_text_s(
            &self.dc,
            if self.cal_composer_open { "收起" } else { "+ 新建日程" },
            &self.fmt_btn,
            Rect { x: toggle_add_r.x, y: toggle_add_r.y + 3.0, w: toggle_add_r.w, h: 18.0 },
            if self.cal_composer_open { theme.text_secondary } else { theme.text_primary },
        );
        y += 30.0;

        // Progressive disclosure: inline flat composer only appears when user clicks "+ 新建日程" or clicks a row to edit
        if self.cal_composer_open {
            let save_w = if self.cal_editing_id.is_some() { 68.0 } else { 58.0 };
            let title_r = Rect { x: cx, y, w: cw - save_w - 66.0, h: 28.0 };
            let save_r = Rect { x: title_r.x + title_r.w + 6.0, y, w: save_w, h: 28.0 };
            let cancel_r = Rect { x: save_r.x + save_r.w + 4.0, y, w: 56.0, h: 28.0 };

            // Row 2: Compact structured Notion/Apple-Calendar bar — Date + Start - End + Duration dropdown + Repeat dropdown
            let row_b_y = y + 36.0;
            let date_r = Rect { x: cx, y: row_b_y, w: 94.0, h: 26.0 };
            let start_r = Rect { x: date_r.x + date_r.w + 6.0, y: row_b_y, w: 58.0, h: 26.0 };
            let dash_x = start_r.x + start_r.w + 2.0;
            let end_r = Rect { x: dash_x + 12.0, y: row_b_y, w: 58.0, h: 26.0 };
            let rep_w = 78.0;
            let dur_w = (cx + cw - (end_r.x + end_r.w + 8.0) - rep_w - 6.0).clamp(78.0, 108.0);
            let dur_r = Rect { x: cx + cw - rep_w - 6.0 - dur_w, y: row_b_y, w: dur_w, h: 26.0 };
            let rep_r = Rect { x: cx + cw - rep_w, y: row_b_y, w: rep_w, h: 26.0 };

            let cal_t = self.cal_title_buf.clone();
            let cal_d = self.cal_date_buf.clone();
            let cal_m = self.cal_time_buf.clone();
            let cal_e = self.cal_end_time_buf.clone();
            for (box_r, field, val, placeholder) in [
                (title_r, WeatherInputField::CalendarTitle, cal_t.as_str(), "输入日程标题（按 Enter 直接保存）"),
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
                    false,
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
            fill_rr(&self.dc, save_r, 5.0, if save_hov { theme.hover_bg } else { theme.active_bg });
            stroke_rr(&self.dc, save_r, 5.0, 1.0, theme.accent);
            draw_text_s(
                &self.dc,
                if self.cal_editing_id.is_some() { "保存修改" } else { "保存" },
                &self.fmt_btn,
                Rect { x: save_r.x, y: save_r.y + 5.0, w: save_r.w, h: 18.0 },
                theme.text_primary,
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

            // Duration preset dropdown (单点提醒 / 15分钟 / 30分钟 / 1小时 / 2小时 / 全天)
            if dur_r.y + dur_r.h > clip_top && dur_r.y < SETTINGS_H_DIP {
                self.zones.push(HitZone {
                    id: ControlId::Dropdown(DropdownKind::CalendarDuration),
                    rect: dur_r,
                });
            }
            let dur_lbl = self.cal_duration_label();
            draw_dropdown(
                &self.dc,
                &mut self.svg,
                dur_r,
                dur_lbl,
                self.hovered == Some(ControlId::Dropdown(DropdownKind::CalendarDuration)),
                self.open_dropdown
                    .is_some_and(|(k, _)| k == DropdownKind::CalendarDuration),
                theme,
                &self.fmt_btn,
            );

            // Repeat cycle dropdown (仅一次 / 每天 / 每周 / 每月)
            if rep_r.y + rep_r.h > clip_top && rep_r.y < SETTINGS_H_DIP {
                self.zones.push(HitZone {
                    id: ControlId::Dropdown(DropdownKind::CalendarRepeat),
                    rect: rep_r,
                });
            }
            draw_dropdown(
                &self.dc,
                &mut self.svg,
                rep_r,
                self.cal_repeat_draft.label_zh(),
                self.hovered == Some(ControlId::Dropdown(DropdownKind::CalendarRepeat)),
                self.open_dropdown
                    .is_some_and(|(k, _)| k == DropdownKind::CalendarRepeat),
                theme,
                &self.fmt_btn,
            );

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

        // Section 4: O(1) Virtualized Flat Agenda List (scales smoothly to 999+ schedules!)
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
                    5.0,
                    if is_editing {
                        theme.active_bg
                    } else if ehov {
                        theme.hover_bg
                    } else {
                        theme.card_bg
                    },
                );
                if is_editing {
                    stroke_rr(&self.dc, ir, 5.0, 1.0, theme.accent);
                }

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

        // Section 5: Island display ordering (< >)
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
        self.draw_divider(row.x + 12.0, row.y, row.w - 24.0, theme);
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
            true,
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
                format!("当前第 {} 位（共 {} 项），可与其余已开启功能调换位置", rank, total)
            }
            Some((rank, _)) => format!("当前第 {} 位（仅此 1 项已开启，开启更多功能后可排序）", rank),
            None => "开启该功能后按开启顺序自动登记，支持手动调整左右顺位".to_string(),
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
            if enabled && rect.y + rect.h > 48.0 && rect.y < SETTINGS_H_DIP - 10.0 {
                self.zones.push(HitZone { id, rect });
            }
            let hovered = enabled && self.hovered == Some(id);
            fill_rr(
                &self.dc,
                rect,
                5.0,
                if hovered {
                    theme.hover_bg
                } else {
                    theme.pill_bg
                },
            );
            stroke_rr(&self.dc, rect, 5.0, 1.0, theme.card_border);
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
        let top = rb.y.max(clip_top);
        let bottom = (rb.y + rb.h).min(SETTINGS_H_DIP);
        if bottom > top + 1.0 {
            self.zones.push(HitZone {
                id,
                rect: Rect {
                    x: rb.x,
                    y: top,
                    w: rb.w,
                    h: bottom - top,
                },
            });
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

    fn draw_divider(&self, x: f32, y: f32, w: f32, theme: &Theme) {
        fill_rr(
            &self.dc,
            Rect { x, y, w, h: 1.0 },
            0.0,
            theme.divider,
        );
    }
}

impl Drop for SettingsWindow {
    fn drop(&mut self) {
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

fn apply_window_glass_frame(hwnd: HWND, dark: bool, has_host_backdrop: bool) {
    let os = windows_version();
    unsafe {
        let margins = MARGINS {
            cxLeftWidth: -1,
            cxRightWidth: -1,
            cyTopHeight: -1,
            cyBottomHeight: -1,
        };
        let _ = DwmExtendFrameIntoClientArea(hwnd, &margins);

        // Dark mode attribute (Win10 2004+ / Win11 uses 20; Win10 1809–1909 used 19)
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

        if os.is_win11_22h2_or_newer() {
            // Windows 11 22H2+ Desktop Acrylic system backdrop
            let backdrop = DWMSBT_TRANSIENTWINDOW.0;
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWA_SYSTEMBACKDROP_TYPE,
                &backdrop as *const _ as *const _,
                std::mem::size_of::<i32>() as u32,
            );
        } else if !has_host_backdrop {
            // Windows 10 (or Win11 21H2) fallback: native SWCA Acrylic blur
            let tint = if dark { 0x6616_1210 } else { 0x66F4_F2F0 };
            set_win10_swca_acrylic(hwnd, true, tint);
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

        // Saved values close to the minimum still reset to its exact value.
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
        assert!(!kind.apply_index(0, &mut cfg));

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
}
