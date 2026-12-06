use std::f32::consts::FRAC_PI_2;
use std::time::Instant;
use serde::{Deserialize, Serialize};
use windows::core::HSTRING;
use windows::Win32::Foundation::FILETIME;
use windows::Win32::Graphics::Direct2D::Common::{D2D1_COLOR_F, D2D_POINT_2F, D2D_RECT_F};
use windows::Win32::Graphics::Direct2D::{
    ID2D1DeviceContext5, ID2D1RenderTarget, ID2D1SolidColorBrush, ID2D1StrokeStyle,
    D2D1_ANTIALIAS_MODE_PER_PRIMITIVE, D2D1_CAP_STYLE_ROUND, D2D1_DRAW_TEXT_OPTIONS_CLIP,
    D2D1_ELLIPSE, D2D1_LINE_JOIN_ROUND, D2D1_ROUNDED_RECT, D2D1_STROKE_STYLE_PROPERTIES,
};
use windows::Win32::Graphics::DirectWrite::{
    IDWriteTextFormat, DWRITE_FONT_WEIGHT_BOLD, DWRITE_FONT_WEIGHT_SEMI_BOLD,
    DWRITE_MEASURING_MODE_NATURAL, DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
    DWRITE_TEXT_ALIGNMENT_CENTER, DWRITE_TEXT_ALIGNMENT_LEADING, DWRITE_TEXT_ALIGNMENT_TRAILING,
};
use windows::Win32::NetworkManagement::IpHelper::{FreeMibTable, GetIfTable2, MIB_IF_TABLE2};
use windows::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
use windows::Win32::System::Threading::GetSystemTimes;

use crate::config::AppConfig;
use crate::gfx::{rgba, GpuContext};
use crate::island::renderer::Rect;
use crate::physics::{clamp01, Spring};

/// Abstract identifier for every Dynamic Island functional widget.
/// Adding future widgets only requires adding a variant here and wiring its
/// measurement/draw/config hooks inside this module.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum WidgetKind {
    Resource,
    Network,
}

impl WidgetKind {
    pub const COUNT: usize = 2;
    pub const ALL: [Self; Self::COUNT] = [Self::Resource, Self::Network];

    #[inline]
    pub const fn index(self) -> usize {
        match self {
            Self::Resource => 0,
            Self::Network => 1,
        }
    }

    pub fn label_zh(self) -> &'static str {
        match self {
            Self::Resource => "资源",
            Self::Network => "网络",
        }
    }
}

/// Visual layout styles for the CPU / RAM resource widget on the island.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ResourceWidgetStyle {
    /// Crisp circular progress rings with centered initial (C / R) + 11.5dp percentage.
    Rings,
    /// Compact two-row label + proportional value.
    Stacked,
    /// Horizontal micro progress bar + 11.5dp value.
    Bars,
    /// Minimal colored initial + 11.5dp percentage.
    Compact,
}

impl ResourceWidgetStyle {
    pub const ALL: [Self; 4] = [Self::Rings, Self::Stacked, Self::Bars, Self::Compact];

    pub fn label_zh(self) -> &'static str {
        match self {
            Self::Rings => "圆环仪表",
            Self::Stacked => "极简双行",
            Self::Bars => "微条胶囊",
            Self::Compact => "纯净数值",
        }
    }

    pub fn subtitle_zh(self) -> &'static str {
        match self {
            Self::Rings => "大圆环首字母指示与百分比",
            Self::Stacked => "上下双行标签与自适应数字",
            Self::Bars => "水平微进度条与清晰数值",
            Self::Compact => "极窄首字母徽标与单行数值",
        }
    }
}

/// Visual layout styles for the live network speed & status widget on the island.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum NetworkWidgetStyle {
    /// Two-row stacked upload / download rates with optional status icon (default).
    Stacked,
    /// Single-row horizontal rates (11.5dp, matching lyric text size).
    Inline,
    /// Stacked rates paired with live logarithmic activity bars.
    Meter,
    /// Ultra-compact status badge + dominant live rate (11.5dp).
    Minimal,
}

impl NetworkWidgetStyle {
    pub const ALL: [Self; 4] = [Self::Stacked, Self::Inline, Self::Meter, Self::Minimal];

    pub fn label_zh(self) -> &'static str {
        match self {
            Self::Stacked => "双行叠排",
            Self::Inline => "单行并排",
            Self::Meter => "微条律动",
            Self::Minimal => "极简状态",
        }
    }

    pub fn subtitle_zh(self) -> &'static str {
        match self {
            Self::Stacked => "经典上下双行实时速率",
            Self::Inline => "横向单行清晰大字排布",
            Self::Meter => "速率搭配动态流量微条",
            Self::Minimal => "状态徽章与精简主速率",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NetworkStatus {
    Offline,
    Ethernet,
    Wifi,
    Online,
}

/// Latest sampled telemetry snapshot shared with the island renderer.
#[derive(Debug, Clone, Copy)]
pub struct WidgetSnapshot {
    pub cpu_percent: f32,
    pub ram_percent: f32,
    pub rx_bps: f64,
    pub tx_bps: f64,
    pub net_status: NetworkStatus,
}

impl Default for WidgetSnapshot {
    fn default() -> Self {
        Self {
            cpu_percent: 0.0,
            ram_percent: 0.0,
            rx_bps: 0.0,
            tx_bps: 0.0,
            net_status: NetworkStatus::Offline,
        }
    }
}

/// Zero-thread, on-demand system monitor for CPU, RAM, and Network telemetry.
/// Samples at ~1 Hz ONLY when at least one widget is enabled and visible.
pub struct WidgetMonitor {
    snapshot: WidgetSnapshot,
    last_sample_at: Option<Instant>,
    prev_cpu: Option<(u64, u64, u64)>,
    prev_net: Option<(u64, u64, Instant)>,
    primed: bool,
}

impl WidgetMonitor {
    pub fn new() -> Self {
        Self {
            snapshot: WidgetSnapshot::default(),
            last_sample_at: None,
            prev_cpu: None,
            prev_net: None,
            primed: false,
        }
    }

    pub fn snapshot(&self) -> WidgetSnapshot {
        self.snapshot
    }

    /// Polls enabled widgets on a 1-second cadence (with a fast 250ms first-sample warm-up).
    /// Returns `true` when new data was sampled and the island should repaint.
    pub fn poll(&mut self, cfg: &AppConfig) -> bool {
        let want_cpu = cfg.resource_widget_enabled && cfg.resource_show_cpu;
        let want_ram = cfg.resource_widget_enabled && cfg.resource_show_ram;
        let want_net = cfg.network_widget_enabled
            && (cfg.network_show_download || cfg.network_show_upload || cfg.network_show_status);

        if !want_cpu && !want_ram && !want_net {
            self.last_sample_at = None;
            self.prev_cpu = None;
            self.prev_net = None;
            self.primed = false;
            return false;
        }

        let now = Instant::now();
        let interval_ms = if self.primed { 1000 } else { 250 };
        if let Some(last) = self.last_sample_at {
            if now.duration_since(last).as_millis() < interval_ms {
                return false;
            }
        }

        let first_tick = self.last_sample_at.is_none();
        self.last_sample_at = Some(now);
        if !first_tick {
            self.primed = true;
        }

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
                    }
                }
                self.prev_cpu = Some((idle, kernel, user));
            }
        } else {
            self.prev_cpu = None;
        }

        if want_ram {
            if let Some(pct) = read_memory_load_percent() {
                self.snapshot.ram_percent = pct;
            }
        }

        if want_net {
            if let Some((rx_total, tx_total, status)) = read_network_counters() {
                self.snapshot.net_status = status;
                if let Some((prx, ptx, prev_at)) = self.prev_net {
                    let dt = now.duration_since(prev_at).as_secs_f64();
                    if dt > 0.05 {
                        self.snapshot.rx_bps = rx_total.saturating_sub(prx) as f64 / dt;
                        self.snapshot.tx_bps = tx_total.saturating_sub(ptx) as f64 / dt;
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

        true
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

fn read_memory_load_percent() -> Option<f32> {
    let mut ms = MEMORYSTATUSEX {
        dwLength: std::mem::size_of::<MEMORYSTATUSEX>() as u32,
        ..Default::default()
    };
    unsafe {
        GlobalMemoryStatusEx(&mut ms).ok()?;
    }
    if ms.ullTotalPhys > 0 {
        let used = ms.ullTotalPhys.saturating_sub(ms.ullAvailPhys);
        Some(((used as f64 / ms.ullTotalPhys as f64) * 100.0).clamp(0.0, 100.0) as f32)
    } else {
        Some((ms.dwMemoryLoad as f32).clamp(0.0, 100.0))
    }
}

fn read_network_counters() -> Option<(u64, u64, NetworkStatus)> {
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
            // Bit 0: HardwareInterface, Bit 1: FilterInterface, Bit 2: ConnectorPresent
            let flags = row.InterfaceAndOperStatusFlags._bitfield;
            let is_hardware = (flags & 0x01) != 0;
            let is_filter = (flags & 0x02) != 0;
            if is_filter {
                continue;
            }

            if row.Type == IF_TYPE_IEEE80211 || row.PhysicalMediumType.0 == NDIS_MEDIUM_NATIVE_802_11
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

        let (rx, tx, online) = if hw_count > 0 {
            (hw_rx, hw_tx, true)
        } else if fb_count > 0 {
            (fb_rx, fb_tx, true)
        } else {
            (0, 0, false)
        };

        let status = if !online {
            NetworkStatus::Offline
        } else if has_wifi {
            NetworkStatus::Wifi
        } else if has_eth {
            NetworkStatus::Ethernet
        } else {
            NetworkStatus::Online
        };

        Some((rx, tx, status))
    }
}

/// Formats bytes/sec into a crisp, compact 3-5 character string without jitter.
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

/// Returns active widgets in user-defined order (only widgets that have at least
/// one visible sub-item are included).
pub fn visible_widgets(cfg: &AppConfig) -> [Option<WidgetKind>; WidgetKind::COUNT] {
    let mut out = [None; WidgetKind::COUNT];
    let mut idx = 0usize;
    for &kind in &cfg.widget_order {
        if is_widget_visible(cfg, kind) && idx < out.len() {
            out[idx] = Some(kind);
            idx += 1;
        }
    }
    out
}

pub fn has_any_visible_widget(cfg: &AppConfig) -> bool {
    visible_widgets(cfg)[0].is_some()
}

pub fn is_widget_visible(cfg: &AppConfig, kind: WidgetKind) -> bool {
    match kind {
        WidgetKind::Resource => {
            cfg.resource_widget_enabled && (cfg.resource_show_cpu || cfg.resource_show_ram)
        }
        WidgetKind::Network => {
            cfg.network_widget_enabled
                && (cfg.network_show_download || cfg.network_show_upload || cfg.network_show_status)
        }
    }
}

/// Gap between adjacent widgets inside the widget strip.
const WIDGET_ITEM_GAP: f32 = 9.0;
/// Clean breathing gap between base island content (idle/media) and the widget strip (no divider line).
pub const WIDGET_STRIP_LEADING_GAP: f32 = 8.0;
/// Right margin inside the pill edge after the last widget (extra breathing room for pill curvature).
pub const WIDGET_STRIP_RIGHT_PAD: f32 = 13.0;

/// Measures the fixed, non-jittering logical width (DIP) required for a single widget.
/// Widgets NEVER alter island height; they adapt purely to the read-only pill height.
pub fn measure_widget_width(cfg: &AppConfig, kind: WidgetKind) -> f32 {
    match kind {
        WidgetKind::Resource => {
            let count = (cfg.resource_show_cpu as usize) + (cfg.resource_show_ram as usize);
            if count == 0 {
                return 0.0;
            }
            let per_item = match cfg.resource_style {
                // 18.5dp ring outer + 4.0dp gap + 31.0dp 11.5pt percentage
                ResourceWidgetStyle::Rings => 53.5,
                // Two-row label + proportional 9.8pt value
                ResourceWidgetStyle::Stacked => 34.0,
                // 22dp bar + 4dp gap + 31dp 11.5pt percentage
                ResourceWidgetStyle::Bars => 57.0,
                // Colored initial badge + 11.5pt percentage
                ResourceWidgetStyle::Compact => 44.0,
            };
            let gap = if count > 1 { 7.0 } else { 0.0 };
            per_item * (count as f32) + gap
        }
        WidgetKind::Network => {
            let has_dl = cfg.network_show_download;
            let has_ul = cfg.network_show_upload;
            let has_st = cfg.network_show_status;
            if !has_dl && !has_ul && !has_st {
                return 0.0;
            }
            let icon_w = if has_st { 14.0 } else { 0.0 };
            let icon_gap = if has_st && (has_dl || has_ul) { 4.5 } else { 0.0 };
            let single_rate = has_dl ^ has_ul;
            match cfg.network_style {
                NetworkWidgetStyle::Stacked => {
                    let rate_w = if !has_dl && !has_ul {
                        0.0
                    } else if single_rate {
                        // Single-line 11.5dp text (matches lyric size)
                        54.0
                    } else {
                        // Two-row 9.6dp text
                        48.0
                    };
                    icon_w + icon_gap + rate_w
                }
                NetworkWidgetStyle::Inline => {
                    let rates = (has_dl as usize) + (has_ul as usize);
                    let rate_w = match rates {
                        0 => 0.0,
                        1 => 54.0,
                        _ => 115.0,
                    };
                    icon_w + icon_gap + rate_w
                }
                NetworkWidgetStyle::Meter => {
                    let rate_w = if !has_dl && !has_ul {
                        0.0
                    } else if single_rate {
                        65.0
                    } else {
                        59.0
                    };
                    icon_w + icon_gap + rate_w
                }
                NetworkWidgetStyle::Minimal => {
                    let rate_w = if has_dl || has_ul { 54.0 } else { 0.0 };
                    icon_w + icon_gap + rate_w
                }
            }
        }
    }
}

/// Measures the total width of all visible widgets (content only, without outer pill margins).
pub fn measure_widgets_content_width(cfg: &AppConfig) -> f32 {
    let mut total = 0.0f32;
    let mut count = 0usize;
    for kind in visible_widgets(cfg).into_iter().flatten() {
        let w = measure_widget_width(cfg, kind);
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

/// Measures the extra width to append to an existing base island (time / xiaoyu / media).
pub fn measure_widgets_extension_width(cfg: &AppConfig) -> f32 {
    let content = measure_widgets_content_width(cfg);
    if content <= 0.0 {
        0.0
    } else {
        WIDGET_STRIP_LEADING_GAP + content + WIDGET_STRIP_RIGHT_PAD
    }
}

/// Measures standalone pill width when idle content is Blank and widgets are enabled.
pub fn measure_widgets_standalone_width(cfg: &AppConfig) -> f32 {
    let content = measure_widgets_content_width(cfg);
    if content <= 0.0 {
        0.0
    } else {
        (content + WIDGET_STRIP_RIGHT_PAD * 2.0).max(80.0)
    }
}

/// Per-frame animated geometry for all widgets, driven by the exact same spring
/// stiffness & bounce as the Dynamic Island shell (`width_spring` / `morph_spring`).
#[derive(Debug, Clone, Copy)]
pub struct WidgetAnimFrame {
    /// Smoothed width occupied by the widget extension (gap + widgets + right pad).
    pub ext_width: f32,
    /// Smoothed total content width of active widgets.
    pub content_width: f32,
    /// Per-widget animated horizontal offset within the strip.
    pub slot_x: [f32; WidgetKind::COUNT],
    /// Per-widget animated width.
    pub slot_w: [f32; WidgetKind::COUNT],
    /// Per-widget smooth visibility opacity (0..1).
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

/// Spring animator that keeps widget sliding, reordering, and show/hide transitions
/// 100% phase-locked to the main island's physics parameters.
pub struct WidgetAnimator {
    ext_spring: Spring,
    content_w_spring: Spring,
    slot_x_springs: [Spring; WidgetKind::COUNT],
    slot_w_springs: [Spring; WidgetKind::COUNT],
    opacity_springs: [Spring; WidgetKind::COUNT],
}

impl WidgetAnimator {
    pub fn new(cfg: &AppConfig, stiffness: f32, bounce: f32) -> Self {
        let init_content = measure_widgets_content_width(cfg);
        let init_ext = measure_widgets_extension_width(cfg);
        let mut slot_x = [0.0f32; WidgetKind::COUNT];
        let mut slot_w = [0.0f32; WidgetKind::COUNT];
        let mut opacity = [0.0f32; WidgetKind::COUNT];

        let mut cursor = 0.0f32;
        let mut count = 0usize;
        for kind in visible_widgets(cfg).into_iter().flatten() {
            let w = measure_widget_width(cfg, kind);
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

    /// Synchronizes physics parameters with `IslandWindow::width_spring` / `morph_spring`.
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

    /// Advances all widget springs for this frame. Returns `(frame, still_animating)`.
    pub fn update(
        &mut self,
        cfg: &AppConfig,
        side_mode: bool,
        standalone_mode: bool,
        dt: f32,
        motion_enabled: bool,
    ) -> (WidgetAnimFrame, bool) {
        let mut target_visible = [false; WidgetKind::COUNT];
        let mut target_x = [0.0f32; WidgetKind::COUNT];
        let mut target_w = [0.0f32; WidgetKind::COUNT];

        let mut cursor = 0.0f32;
        let mut count = 0usize;
        if !side_mode {
            for kind in visible_widgets(cfg).into_iter().flatten() {
                let w = measure_widget_width(cfg, kind);
                if w > 0.0 {
                    if count > 0 {
                        cursor += WIDGET_ITEM_GAP;
                    }
                    let i = kind.index();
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
                    // Freshly enabled widget starts at its target slot and fades in cleanly
                    // instead of flying across from x = 0.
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

/// Dedicated zero-allocation Direct2D renderer for all functional widgets on the island.
pub struct WidgetRenderer {
    /// 11.5dp SemiBold leading (matches lyric/title text size 1:1)
    fmt_single_lead: IDWriteTextFormat,
    /// 11.5dp SemiBold trailing (single-line right-aligned values/speeds)
    fmt_single_trail: IDWriteTextFormat,
    /// 9.8dp SemiBold centered (two-row stacked resource value)
    fmt_dual_center: IDWriteTextFormat,
    /// 9.6dp SemiBold trailing (two-row stacked network speed)
    fmt_dual_trail: IDWriteTextFormat,
    /// 7.8dp Bold centered (two-row micro label CPU / RAM)
    fmt_micro_label: IDWriteTextFormat,
    /// 8.8dp Bold centered (ring center initial: C / R / G)
    fmt_ring_initial: IDWriteTextFormat,
    /// 9.6dp Bold centered (compact initial badge)
    fmt_compact_initial: IDWriteTextFormat,
    round_stroke: Option<ID2D1StrokeStyle>,
}

impl WidgetRenderer {
    pub fn new(gpu: &GpuContext, dc: &ID2D1DeviceContext5) -> windows::core::Result<Self> {
        let font = crate::gfx::windows_version().ui_text_font();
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
            8.8,
            DWRITE_FONT_WEIGHT_BOLD,
            DWRITE_TEXT_ALIGNMENT_CENTER,
            DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
            false,
        )?;
        let fmt_compact_initial = gpu.create_text_format(
            font,
            9.8,
            DWRITE_FONT_WEIGHT_BOLD,
            DWRITE_TEXT_ALIGNMENT_CENTER,
            DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
            false,
        )?;
        let round_stroke = unsafe {
            dc.GetFactory().ok().and_then(|factory| {
                let props = D2D1_STROKE_STYLE_PROPERTIES {
                    startCap: D2D1_CAP_STYLE_ROUND,
                    endCap: D2D1_CAP_STYLE_ROUND,
                    lineJoin: D2D1_LINE_JOIN_ROUND,
                    ..Default::default()
                };
                factory.CreateStrokeStyle(&props, None).ok()
            })
        };

        Ok(Self {
            fmt_single_lead,
            fmt_single_trail,
            fmt_dual_center,
            fmt_dual_trail,
            fmt_micro_label,
            fmt_ring_initial,
            fmt_compact_initial,
            round_stroke,
        })
    }

    /// Draws all active/animating widgets anchored smoothly inside `pill`.
    /// `pill.h` is strictly read-only; widgets NEVER alter island height.
    /// No divider line is drawn—widgets blend seamlessly with idle/media content.
    #[allow(clippy::too_many_arguments)]
    pub fn draw_strip(
        &self,
        dc: &ID2D1DeviceContext5,
        brush: &ID2D1SolidColorBrush,
        cfg: &AppConfig,
        snap: WidgetSnapshot,
        anim: WidgetAnimFrame,
        pill: Rect,
        standalone_centered: bool,
        alpha: f32,
    ) {
        if alpha <= 0.01 || pill.w < 24.0 || pill.h < 18.0 {
            return;
        }
        let any_visible = anim.opacity.iter().any(|&o| o > 0.01);
        if !any_visible {
            return;
        }
        let is_dark = cfg.is_dark_effective();

        // Right-anchor to the spring-driven pill edge (or center when standalone in Blank idle).
        // Because `pill.x + pill.w` moves smoothly with `width_spring`, every widget rides
        // the exact same spring curve as the island shell—zero snapping or teleporting!
        let origin_x = if standalone_centered {
            pill.x + ((pill.w - anim.content_width) * 0.5).max(WIDGET_STRIP_RIGHT_PAD)
        } else {
            pill.x + pill.w - WIDGET_STRIP_RIGHT_PAD - anim.content_width
        };

        unsafe {
            dc.PushAxisAlignedClip(
                &D2D_RECT_F {
                    left: pill.x + 2.0,
                    top: pill.y,
                    right: pill.x + pill.w - 2.0,
                    bottom: pill.y + pill.h,
                },
                D2D1_ANTIALIAS_MODE_PER_PRIMITIVE,
            );
        }

        for kind in WidgetKind::ALL {
            let i = kind.index();
            let item_alpha = alpha * anim.opacity[i];
            let w = anim.slot_w[i];
            if item_alpha <= 0.01 || w < 4.0 {
                continue;
            }
            let slot = Rect {
                x: origin_x + anim.slot_x[i],
                y: pill.y,
                w,
                h: pill.h,
            };
            match kind {
                WidgetKind::Resource => {
                    self.draw_resource_widget(dc, brush, cfg, snap, slot, is_dark, item_alpha);
                }
                WidgetKind::Network => {
                    self.draw_network_widget(dc, brush, cfg, snap, slot, is_dark, item_alpha);
                }
            }
        }

        unsafe {
            dc.PopAxisAlignedClip();
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_resource_widget(
        &self,
        dc: &ID2D1DeviceContext5,
        brush: &ID2D1SolidColorBrush,
        cfg: &AppConfig,
        snap: WidgetSnapshot,
        slot: Rect,
        is_dark: bool,
        alpha: f32,
    ) {
        let items: [(bool, &str, &str, f32, D2D1_COLOR_F); 2] = [
            (
                cfg.resource_show_cpu,
                "CPU",
                "C",
                snap.cpu_percent.clamp(0.0, 100.0),
                cpu_accent_color(snap.cpu_percent, is_dark, alpha),
            ),
            (
                cfg.resource_show_ram,
                "RAM",
                "R",
                snap.ram_percent.clamp(0.0, 100.0),
                ram_accent_color(snap.ram_percent, is_dark, alpha),
            ),
        ];
        let active_count = items.iter().filter(|it| it.0).count();
        if active_count == 0 {
            return;
        }
        let gap = if active_count > 1 { 7.0 } else { 0.0 };
        let item_w = ((slot.w - gap) / (active_count as f32)).max(24.0);
        let text_col = primary_text_color(is_dark, alpha);
        let track_col = track_bg_color(is_dark, alpha);
        let cy = slot.y + slot.h * 0.5;

        let mut x = slot.x;
        for (enabled, label, initial, pct, accent) in items {
            if !enabled {
                continue;
            }
            let pct_str = format!("{:.0}%", pct.round().clamp(0.0, 100.0));
            let frac = (pct / 100.0).clamp(0.0, 1.0);
            match cfg.resource_style {
                ResourceWidgetStyle::Rings => {
                    // Enlarged ring (+5-6dp diameter vs prior 11.2dp) adapting cleanly to 26..28dp pill height
                    let stroke_w = 1.9;
                    let r = (slot.h * 0.315).clamp(8.1, 9.0);
                    let ring_cx = x + r + stroke_w * 0.5;
                    self.draw_progress_ring(
                        dc, brush, ring_cx, cy, r, stroke_w, frac, track_col, accent,
                    );
                    // Crisp centered indicator initial (C for CPU, R for RAM)
                    self.draw_text(
                        dc,
                        initial,
                        &self.fmt_ring_initial,
                        Rect {
                            x: ring_cx - r,
                            y: cy - r + 0.25,
                            w: r * 2.0,
                            h: r * 2.0,
                        },
                        brush,
                        accent,
                    );
                    // 11.5dp SemiBold percentage matching lyric text size
                    let text_x = ring_cx + r + stroke_w * 0.5 + 3.8;
                    self.draw_text(
                        dc,
                        &pct_str,
                        &self.fmt_single_lead,
                        Rect {
                            x: text_x,
                            y: slot.y - 0.3,
                            w: (x + item_w - text_x).max(24.0),
                            h: slot.h,
                        },
                        brush,
                        text_col,
                    );
                }
                ResourceWidgetStyle::Stacked => {
                    // Proportionally scaled two-row layout adapting to pill height
                    let pad_y = (slot.h * 0.075).clamp(1.5, 2.6);
                    let top_h = (slot.h - pad_y * 2.0) * 0.42;
                    let bot_h = (slot.h - pad_y * 2.0) * 0.58;
                    self.draw_text(
                        dc,
                        label,
                        &self.fmt_micro_label,
                        Rect {
                            x,
                            y: slot.y + pad_y,
                            w: item_w,
                            h: top_h,
                        },
                        brush,
                        accent,
                    );
                    self.draw_text(
                        dc,
                        &pct_str,
                        &self.fmt_dual_center,
                        Rect {
                            x,
                            y: slot.y + pad_y + top_h - 1.0,
                            w: item_w,
                            h: bot_h + 1.0,
                        },
                        brush,
                        text_col,
                    );
                }
                ResourceWidgetStyle::Bars => {
                    let pct_w = 31.0;
                    let bar_w = (item_w - pct_w - 4.0).max(16.0);
                    let bar_h = 3.8;
                    let bar_x = x;
                    let pad_y = (slot.h * 0.14).clamp(3.0, 4.5);
                    self.draw_text(
                        dc,
                        label,
                        &self.fmt_micro_label,
                        Rect {
                            x: bar_x - 1.0,
                            y: slot.y + pad_y - 1.0,
                            w: bar_w + 2.0,
                            h: 9.0,
                        },
                        brush,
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
                    self.draw_text(
                        dc,
                        &pct_str,
                        &self.fmt_single_trail,
                        Rect {
                            x: bar_x + bar_w + 3.0,
                            y: slot.y - 0.3,
                            w: pct_w,
                            h: slot.h,
                        },
                        brush,
                        text_col,
                    );
                }
                ResourceWidgetStyle::Compact => {
                    let badge_w = 10.5;
                    self.draw_text(
                        dc,
                        initial,
                        &self.fmt_compact_initial,
                        Rect {
                            x,
                            y: slot.y - 0.1,
                            w: badge_w,
                            h: slot.h,
                        },
                        brush,
                        accent,
                    );
                    self.draw_text(
                        dc,
                        &pct_str,
                        &self.fmt_single_lead,
                        Rect {
                            x: x + badge_w + 2.5,
                            y: slot.y - 0.3,
                            w: (item_w - badge_w - 2.5).max(24.0),
                            h: slot.h,
                        },
                        brush,
                        text_col,
                    );
                }
            }
            x += item_w + gap;
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_network_widget(
        &self,
        dc: &ID2D1DeviceContext5,
        brush: &ID2D1SolidColorBrush,
        cfg: &AppConfig,
        snap: WidgetSnapshot,
        slot: Rect,
        is_dark: bool,
        alpha: f32,
    ) {
        let has_dl = cfg.network_show_download;
        let has_ul = cfg.network_show_upload;
        let has_st = cfg.network_show_status;
        let cy = slot.y + slot.h * 0.5;
        let mut x = slot.x;

        if has_st {
            self.draw_network_status_icon(dc, brush, snap.net_status, x + 6.5, cy, is_dark, alpha);
            x += 14.0 + if has_dl || has_ul { 4.5 } else { 0.0 };
        }
        if !has_dl && !has_ul {
            return;
        }

        let dl_col = if is_dark {
            rgba(0.13, 0.83, 0.93, 0.96 * alpha) // #22D3EE electric cyan
        } else {
            rgba(0.03, 0.57, 0.70, 0.96 * alpha) // #0891B2 deep cyan
        };
        let ul_col = if is_dark {
            rgba(0.20, 0.83, 0.60, 0.96 * alpha) // #34D399 mint emerald
        } else {
            rgba(0.02, 0.59, 0.41, 0.96 * alpha) // #059669 deep emerald
        };
        let text_col = primary_text_color(is_dark, alpha);
        let dl_text = format_speed_compact(snap.rx_bps);
        let ul_text = format_speed_compact(snap.tx_bps);
        let rem_w = (slot.x + slot.w - x).max(24.0);
        // Adaptive dual-row vertical offset proportional to pill height (26dp -> 5.5, 28dp -> 6.0)
        let dual_dy = (slot.h * 0.215).clamp(5.2, 6.4);

        match cfg.network_style {
            NetworkWidgetStyle::Stacked => {
                if has_ul && has_dl {
                    self.draw_speed_line(
                        dc, brush, x, cy - dual_dy, rem_w, true, &ul_text, ul_col, text_col, false,
                    );
                    self.draw_speed_line(
                        dc, brush, x, cy + dual_dy, rem_w, false, &dl_text, dl_col, text_col, false,
                    );
                } else if has_dl {
                    self.draw_speed_line(
                        dc, brush, x, cy, rem_w, false, &dl_text, dl_col, text_col, true,
                    );
                } else {
                    self.draw_speed_line(
                        dc, brush, x, cy, rem_w, true, &ul_text, ul_col, text_col, true,
                    );
                }
            }
            NetworkWidgetStyle::Inline => {
                if has_dl && has_ul {
                    let gap = 7.0;
                    let half = (rem_w - gap) * 0.5;
                    self.draw_speed_line(
                        dc, brush, x, cy, half, false, &dl_text, dl_col, text_col, true,
                    );
                    self.draw_speed_line(
                        dc,
                        brush,
                        x + half + gap,
                        cy,
                        half,
                        true,
                        &ul_text,
                        ul_col,
                        text_col,
                        true,
                    );
                } else if has_dl {
                    self.draw_speed_line(
                        dc, brush, x, cy, rem_w, false, &dl_text, dl_col, text_col, true,
                    );
                } else {
                    self.draw_speed_line(
                        dc, brush, x, cy, rem_w, true, &ul_text, ul_col, text_col, true,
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
                        dc, brush, x, cy - dual_dy, text_w, true, &ul_text, ul_col, text_col, false,
                    );
                    self.draw_speed_line(
                        dc, brush, x, cy + dual_dy, text_w, false, &dl_text, dl_col, text_col, false,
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
                        dc, brush, x, cy, text_w, false, &dl_text, dl_col, text_col, true,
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
                        dc, brush, x, cy, text_w, true, &ul_text, ul_col, text_col, true,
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
                        dc, brush, x, cy, rem_w, true, &ul_text, ul_col, text_col, true,
                    );
                } else {
                    self.draw_speed_line(
                        dc, brush, x, cy, rem_w, false, &dl_text, dl_col, text_col, true,
                    );
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_speed_line(
        &self,
        dc: &ID2D1DeviceContext5,
        brush: &ID2D1SolidColorBrush,
        x: f32,
        cy: f32,
        w: f32,
        is_up: bool,
        value: &str,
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
                self.round_stroke.as_ref(),
            );
            dc.DrawLine(
                D2D_POINT_2F {
                    x: ax - wing_x,
                    y: wing_y,
                },
                D2D_POINT_2F { x: ax, y: tip_y },
                brush,
                stroke_w,
                self.round_stroke.as_ref(),
            );
            dc.DrawLine(
                D2D_POINT_2F {
                    x: ax + wing_x,
                    y: wing_y,
                },
                D2D_POINT_2F { x: ax, y: tip_y },
                brush,
                stroke_w,
                self.round_stroke.as_ref(),
            );
        }
        let text_x = ax + wing_x + 2.2;
        let line_h = if single_line { 15.0 } else { 11.4 };
        let fmt = if single_line {
            &self.fmt_single_trail
        } else {
            &self.fmt_dual_trail
        };
        self.draw_text(
            dc,
            value,
            fmt,
            Rect {
                x: text_x,
                y: cy - line_h * 0.5 - 0.2,
                w: (x + w - text_x).max(16.0),
                h: line_h,
            },
            brush,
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
    fn draw_network_status_icon(
        &self,
        dc: &ID2D1DeviceContext5,
        brush: &ID2D1SolidColorBrush,
        status: NetworkStatus,
        cx: f32,
        cy: f32,
        is_dark: bool,
        alpha: f32,
    ) {
        let stroke = self.round_stroke.as_ref();
        match status {
            NetworkStatus::Wifi => {
                let col = if is_dark {
                    rgba(0.22, 0.74, 0.97, 0.95 * alpha)
                } else {
                    rgba(0.01, 0.52, 0.78, 0.95 * alpha)
                };
                unsafe {
                    brush.SetColor(&col);
                    dc.FillEllipse(
                        &D2D1_ELLIPSE {
                            point: D2D_POINT_2F { x: cx, y: cy + 3.8 },
                            radiusX: 1.25,
                            radiusY: 1.25,
                        },
                        brush,
                    );
                }
                self.draw_arc_segments(dc, brush, cx, cy + 4.0, 4.4, -2.35, -0.79, 1.3, col);
                self.draw_arc_segments(dc, brush, cx, cy + 4.0, 7.3, -2.35, -0.79, 1.3, col);
            }
            NetworkStatus::Ethernet | NetworkStatus::Online => {
                let col = if is_dark {
                    rgba(0.20, 0.83, 0.60, 0.95 * alpha)
                } else {
                    rgba(0.02, 0.59, 0.41, 0.95 * alpha)
                };
                unsafe {
                    brush.SetColor(&col);
                    dc.DrawEllipse(
                        &D2D1_ELLIPSE {
                            point: D2D_POINT_2F { x: cx, y: cy },
                            radiusX: 4.9,
                            radiusY: 4.9,
                        },
                        brush,
                        1.3,
                        stroke,
                    );
                    dc.FillEllipse(
                        &D2D1_ELLIPSE {
                            point: D2D_POINT_2F { x: cx, y: cy },
                            radiusX: 1.9,
                            radiusY: 1.9,
                        },
                        brush,
                    );
                }
            }
            NetworkStatus::Offline => {
                let col = if is_dark {
                    rgba(0.97, 0.44, 0.44, 0.95 * alpha)
                } else {
                    rgba(0.86, 0.15, 0.15, 0.95 * alpha)
                };
                unsafe {
                    brush.SetColor(&col);
                    dc.DrawLine(
                        D2D_POINT_2F { x: cx - 3.5, y: cy - 3.5 },
                        D2D_POINT_2F { x: cx + 3.5, y: cy + 3.5 },
                        brush,
                        1.5,
                        stroke,
                    );
                    dc.DrawLine(
                        D2D_POINT_2F { x: cx + 3.5, y: cy - 3.5 },
                        D2D_POINT_2F { x: cx - 3.5, y: cy + 3.5 },
                        brush,
                        1.5,
                        stroke,
                    );
                }
            }
        }
    }

    /// Zero-allocation circular progress ring rendered directly with antialiased GPU segments.
    #[allow(clippy::too_many_arguments)]
    fn draw_progress_ring(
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
                &D2D1_ELLIPSE {
                    point: D2D_POINT_2F { x: cx, y: cy },
                    radiusX: r,
                    radiusY: r,
                },
                brush,
                stroke_w,
                None,
            );
        }
        let clamped = frac.clamp(0.0, 1.0);
        if clamped <= 0.005 {
            return;
        }
        let start = -FRAC_PI_2;
        let end = start + clamped * std::f32::consts::TAU;
        self.draw_arc_segments(dc, brush, cx, cy, r, start, end, stroke_w, accent_col);
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_arc_segments(
        &self,
        dc: &ID2D1DeviceContext5,
        brush: &ID2D1SolidColorBrush,
        cx: f32,
        cy: f32,
        r: f32,
        start_rad: f32,
        end_rad: f32,
        stroke_w: f32,
        color: D2D1_COLOR_F,
    ) {
        let sweep = end_rad - start_rad;
        if sweep.abs() < 1e-4 {
            return;
        }
        let steps = ((sweep.abs() / 0.18).ceil() as usize).clamp(6, 40);
        let stroke = self.round_stroke.as_ref();
        unsafe {
            brush.SetColor(&color);
            let mut prev = D2D_POINT_2F {
                x: cx + r * start_rad.cos(),
                y: cy + r * start_rad.sin(),
            };
            for i in 1..=steps {
                let a = start_rad + sweep * (i as f32 / steps as f32);
                let next = D2D_POINT_2F {
                    x: cx + r * a.cos(),
                    y: cy + r * a.sin(),
                };
                dc.DrawLine(prev, next, brush, stroke_w, stroke);
                prev = next;
            }
        }
    }

    fn draw_text(
        &self,
        dc: &ID2D1DeviceContext5,
        text: &str,
        fmt: &IDWriteTextFormat,
        rect: Rect,
        brush: &ID2D1SolidColorBrush,
        color: D2D1_COLOR_F,
    ) {
        let wide = HSTRING::from(text);
        unsafe {
            brush.SetColor(&color);
            ID2D1RenderTarget::DrawText(
                dc,
                wide.as_wide(),
                fmt,
                &rect.d2d(),
                brush,
                D2D1_DRAW_TEXT_OPTIONS_CLIP,
                DWRITE_MEASURING_MODE_NATURAL,
            );
        }
    }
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
            rgba(0.98, 0.44, 0.52, 0.96 * alpha) // #FB7185 coral rose
        } else {
            rgba(0.88, 0.11, 0.28, 0.96 * alpha) // #E11D48 crimson
        }
    } else if pct >= 60.0 {
        if is_dark {
            rgba(0.98, 0.75, 0.14, 0.96 * alpha) // #FBBF24 warm amber
        } else {
            rgba(0.85, 0.47, 0.02, 0.96 * alpha) // #D97706 amber
        }
    } else if is_dark {
        rgba(0.22, 0.74, 0.97, 0.96 * alpha) // #38BDF8 sky cyan
    } else {
        rgba(0.01, 0.52, 0.78, 0.96 * alpha) // #0284C7 ocean blue
    }
}

fn ram_accent_color(pct: f32, is_dark: bool, alpha: f32) -> D2D1_COLOR_F {
    if pct >= 88.0 {
        if is_dark {
            rgba(0.97, 0.44, 0.44, 0.96 * alpha) // #F87171 soft red
        } else {
            rgba(0.86, 0.15, 0.15, 0.96 * alpha) // #DC2626 red
        }
    } else if pct >= 70.0 {
        if is_dark {
            rgba(0.98, 0.57, 0.24, 0.96 * alpha) // #FB923C vivid orange
        } else {
            rgba(0.92, 0.35, 0.05, 0.96 * alpha) // #EA580C burnt orange
        }
    } else if is_dark {
        rgba(0.65, 0.55, 0.98, 0.96 * alpha) // #A78BFA violet
    } else {
        rgba(0.49, 0.23, 0.93, 0.96 * alpha) // #7C3AED deep violet
    }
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
        assert_eq!(measure_widgets_extension_width(&cfg), 0.0);

        cfg.set_widget_enabled(WidgetKind::Resource, true);
        let res_w = measure_widgets_extension_width(&cfg);
        assert!(res_w > 100.0);

        cfg.set_widget_enabled(WidgetKind::Network, true);
        let both_w = measure_widgets_extension_width(&cfg);
        assert!(both_w > res_w + 50.0);
    }

    #[test]
    fn widget_animator_smoothly_slides_on_reorder_with_island_physics() {
        let mut cfg = AppConfig::default();
        cfg.set_widget_enabled(WidgetKind::Resource, true);
        cfg.set_widget_enabled(WidgetKind::Network, true);

        let mut anim = WidgetAnimator::new(&cfg, 290.0, 0.34);
        let (f0, _) = anim.update(&cfg, false, false, 0.016, true);
        assert_eq!(f0.slot_x[WidgetKind::Resource.index()], 0.0);
        assert!(f0.slot_x[WidgetKind::Network.index()] > 100.0);

        // Swap order: Network first, Resource second
        assert!(cfg.move_widget_order(WidgetKind::Network, -1));
        let (f1, active) = anim.update(&cfg, false, false, 0.016, true);
        assert!(active);
        // Must slide smoothly rather than teleporting on frame 1
        assert!(f1.slot_x[WidgetKind::Resource.index()] > 0.0);
        assert!(f1.slot_x[WidgetKind::Resource.index()] < f0.slot_x[WidgetKind::Network.index()]);
        assert!(f1.slot_x[WidgetKind::Network.index()] < f0.slot_x[WidgetKind::Network.index()]);

        // Converge to exact swapped targets
        let mut final_frame = f1;
        for _ in 0..180 {
            let (f, _) = anim.update(&cfg, false, false, 0.016, true);
            final_frame = f;
        }
        assert!(final_frame.slot_x[WidgetKind::Network.index()].abs() < 0.2);
        assert!(final_frame.slot_x[WidgetKind::Resource.index()] > 50.0);
    }
}
