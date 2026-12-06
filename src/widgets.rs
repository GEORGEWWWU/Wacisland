use std::f32::consts::FRAC_PI_2;
use std::time::Instant;
use serde::{Deserialize, Serialize};
use windows::core::HSTRING;
use windows::Win32::Foundation::FILETIME;
use windows::Win32::Graphics::Direct2D::Common::{D2D1_COLOR_F, D2D_POINT_2F, D2D_RECT_F};
use windows::Win32::Graphics::Direct2D::{
    ID2D1DeviceContext5, ID2D1SolidColorBrush, ID2D1StrokeStyle, D2D1_CAP_STYLE_ROUND,
    D2D1_ELLIPSE, D2D1_LINE_JOIN_ROUND, D2D1_ROUNDED_RECT, D2D1_STROKE_STYLE_PROPERTIES,
};
use windows::Win32::Graphics::DirectWrite::{
    IDWriteTextFormat, DWRITE_FONT_WEIGHT_MEDIUM, DWRITE_FONT_WEIGHT_SEMI_BOLD,
    DWRITE_PARAGRAPH_ALIGNMENT_CENTER, DWRITE_TEXT_ALIGNMENT_CENTER,
    DWRITE_TEXT_ALIGNMENT_LEADING, DWRITE_TEXT_ALIGNMENT_TRAILING,
};
use windows::Win32::NetworkManagement::IpHelper::{FreeMibTable, GetIfTable2, MIB_IF_TABLE2};
use windows::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
use windows::Win32::System::Threading::GetSystemTimes;

use crate::config::AppConfig;
use crate::gfx::{rgba, GpuContext};
use crate::island::renderer::Rect;

/// Abstract identifier for every Dynamic Island functional widget.
/// Adding future widgets only requires adding a variant here and wiring its
/// measurement/draw/config hooks inside this module.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum WidgetKind {
    Resource,
    Network,
}

impl WidgetKind {
    pub const ALL: [Self; 2] = [Self::Resource, Self::Network];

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
    /// Delicate circular progress rings + crisp percentage (default, iOS / Daozai inspired).
    Rings,
    /// Ultra-compact two-row label + tabular value.
    Stacked,
    /// Horizontal micro progress bar + value.
    Bars,
    /// Minimal colored dot + percentage only.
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
            Self::Rings => "精致圆弧进度环与百分比",
            Self::Stacked => "上下双行标签与等宽数字",
            Self::Bars => "水平微进度条直观指示",
            Self::Compact => "极窄色点与单行数值",
        }
    }
}

/// Visual layout styles for the live network speed & status widget on the island.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum NetworkWidgetStyle {
    /// Two-row stacked upload / download rates with optional status icon (default).
    Stacked,
    /// Single-row horizontal rates.
    Inline,
    /// Stacked rates paired with live logarithmic activity bars.
    Meter,
    /// Ultra-compact status badge + dominant live rate.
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
            Self::Inline => "横向单行扁平通透排布",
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
            // Reset baselines when all widgets are turned off so re-enabling starts fresh.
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
pub fn visible_widgets(cfg: &AppConfig) -> [Option<WidgetKind>; 2] {
    let mut out = [None; 2];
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
const WIDGET_ITEM_GAP: f32 = 8.0;
/// Left padding after the vertical divider separating base island content from widgets.
pub const WIDGET_STRIP_DIVIDER_GAP: f32 = 10.0;
/// Right padding inside the pill edge after the last widget.
pub const WIDGET_STRIP_RIGHT_PAD: f32 = 9.0;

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
                ResourceWidgetStyle::Rings => 39.0,
                ResourceWidgetStyle::Stacked => 26.0,
                ResourceWidgetStyle::Bars => 48.0,
                ResourceWidgetStyle::Compact => 30.0,
            };
            let gap = if count > 1 { 6.0 } else { 0.0 };
            per_item * (count as f32) + gap
        }
        WidgetKind::Network => {
            let has_dl = cfg.network_show_download;
            let has_ul = cfg.network_show_upload;
            let has_st = cfg.network_show_status;
            if !has_dl && !has_ul && !has_st {
                return 0.0;
            }
            let icon_w = if has_st { 13.0 } else { 0.0 };
            let icon_gap = if has_st && (has_dl || has_ul) { 4.0 } else { 0.0 };
            match cfg.network_style {
                NetworkWidgetStyle::Stacked => {
                    let rate_w = if has_dl || has_ul { 41.0 } else { 0.0 };
                    icon_w + icon_gap + rate_w
                }
                NetworkWidgetStyle::Inline => {
                    let rates = (has_dl as usize) + (has_ul as usize);
                    let rate_w = match rates {
                        0 => 0.0,
                        1 => 43.0,
                        _ => 86.0,
                    };
                    icon_w + icon_gap + rate_w
                }
                NetworkWidgetStyle::Meter => {
                    let rate_w = if has_dl || has_ul { 51.0 } else { 0.0 };
                    icon_w + icon_gap + rate_w
                }
                NetworkWidgetStyle::Minimal => {
                    let rate_w = if has_dl || has_ul { 41.0 } else { 0.0 };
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
        WIDGET_STRIP_DIVIDER_GAP + content + WIDGET_STRIP_RIGHT_PAD
    }
}

/// Measures standalone pill width when idle content is Blank and widgets are enabled.
pub fn measure_widgets_standalone_width(cfg: &AppConfig) -> f32 {
    let content = measure_widgets_content_width(cfg);
    if content <= 0.0 {
        0.0
    } else {
        (content + 22.0).max(76.0)
    }
}

/// Dedicated zero-allocation Direct2D renderer for all functional widgets on the island.
pub struct WidgetRenderer {
    fmt_value_md: IDWriteTextFormat,
    fmt_value_sm: IDWriteTextFormat,
    fmt_value_sm_right: IDWriteTextFormat,
    fmt_micro_label: IDWriteTextFormat,
    round_stroke: Option<ID2D1StrokeStyle>,
}

impl WidgetRenderer {
    pub fn new(gpu: &GpuContext, dc: &ID2D1DeviceContext5) -> windows::core::Result<Self> {
        let font = crate::gfx::windows_version().ui_text_font();
        let fmt_value_md = gpu.create_text_format(
            font,
            10.0,
            DWRITE_FONT_WEIGHT_SEMI_BOLD,
            DWRITE_TEXT_ALIGNMENT_LEADING,
            DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
            false,
        )?;
        let fmt_value_sm = gpu.create_text_format(
            font,
            8.8,
            DWRITE_FONT_WEIGHT_SEMI_BOLD,
            DWRITE_TEXT_ALIGNMENT_LEADING,
            DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
            false,
        )?;
        let fmt_value_sm_right = gpu.create_text_format(
            font,
            8.6,
            DWRITE_FONT_WEIGHT_SEMI_BOLD,
            DWRITE_TEXT_ALIGNMENT_TRAILING,
            DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
            false,
        )?;
        let fmt_micro_label = gpu.create_text_format(
            font,
            6.8,
            DWRITE_FONT_WEIGHT_MEDIUM,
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
            fmt_value_md,
            fmt_value_sm,
            fmt_value_sm_right,
            fmt_micro_label,
            round_stroke,
        })
    }

    /// Draws all visible widgets inside the strictly bounded `strip` rect.
    /// `strip.h` is read-only and equals the current island pill height.
    #[allow(clippy::too_many_arguments)]
    pub fn draw_strip(
        &self,
        dc: &ID2D1DeviceContext5,
        brush: &ID2D1SolidColorBrush,
        cfg: &AppConfig,
        snap: WidgetSnapshot,
        strip: Rect,
        draw_leading_divider: bool,
        alpha: f32,
    ) {
        if alpha <= 0.01 || strip.w < 12.0 || strip.h < 16.0 {
            return;
        }
        let is_dark = cfg.is_dark_effective();

        unsafe {
            dc.PushAxisAlignedClip(
                &D2D_RECT_F {
                    left: strip.x,
                    top: strip.y,
                    right: strip.x + strip.w,
                    bottom: strip.y + strip.h,
                },
                windows::Win32::Graphics::Direct2D::D2D1_ANTIALIAS_MODE_PER_PRIMITIVE,
            );
        }

        let mut cursor_x = strip.x;
        if draw_leading_divider {
            // Hairline vertical separator between base island content and widget strip
            let div_x = strip.x + 2.0;
            let div_h = (strip.h * 0.48).clamp(10.0, 14.0);
            let div_y = strip.y + (strip.h - div_h) * 0.5;
            let div_col = if is_dark {
                rgba(1.0, 1.0, 1.0, 0.16 * alpha)
            } else {
                rgba(0.08, 0.09, 0.12, 0.14 * alpha)
            };
            unsafe {
                brush.SetColor(&div_col);
                dc.FillRoundedRectangle(
                    &D2D1_ROUNDED_RECT {
                        rect: D2D_RECT_F {
                            left: div_x,
                            top: div_y,
                            right: div_x + 1.0,
                            bottom: div_y + div_h,
                        },
                        radiusX: 0.5,
                        radiusY: 0.5,
                    },
                    brush,
                );
            }
            cursor_x += WIDGET_STRIP_DIVIDER_GAP;
        } else {
            // Centered horizontally when standalone (Blank idle mode)
            let content_w = measure_widgets_content_width(cfg);
            cursor_x = strip.x + ((strip.w - content_w) * 0.5).max(8.0);
        }

        let mut drawn_any = false;
        for kind in visible_widgets(cfg).into_iter().flatten() {
            let w = measure_widget_width(cfg, kind);
            if w <= 0.0 {
                continue;
            }
            if drawn_any {
                cursor_x += WIDGET_ITEM_GAP;
            }
            let slot = Rect {
                x: cursor_x,
                y: strip.y,
                w,
                h: strip.h,
            };
            match kind {
                WidgetKind::Resource => {
                    self.draw_resource_widget(dc, brush, cfg, snap, slot, is_dark, alpha);
                }
                WidgetKind::Network => {
                    self.draw_network_widget(dc, brush, cfg, snap, slot, is_dark, alpha);
                }
            }
            cursor_x += w;
            drawn_any = true;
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
        let mut items: [(bool, &str, f32, D2D1_COLOR_F); 2] = [
            (
                cfg.resource_show_cpu,
                "CPU",
                snap.cpu_percent.clamp(0.0, 100.0),
                cpu_accent_color(snap.cpu_percent, is_dark, alpha),
            ),
            (
                cfg.resource_show_ram,
                "RAM",
                snap.ram_percent.clamp(0.0, 100.0),
                ram_accent_color(snap.ram_percent, is_dark, alpha),
            ),
        ];
        // Keep order deterministic: CPU then RAM
        let active_count = items.iter().filter(|it| it.0).count();
        if active_count == 0 {
            return;
        }
        let gap = if active_count > 1 { 6.0 } else { 0.0 };
        let item_w = (slot.w - gap) / (active_count as f32);
        let text_col = primary_text_color(is_dark, alpha);
        let track_col = track_bg_color(is_dark, alpha);
        let cy = slot.y + slot.h * 0.5;

        let mut x = slot.x;
        for (enabled, label, pct, accent) in &mut items {
            if !*enabled {
                continue;
            }
            let pct_str = format!("{:.0}%", pct.round().clamp(0.0, 100.0));
            let frac = (*pct / 100.0).clamp(0.0, 1.0);
            match cfg.resource_style {
                ResourceWidgetStyle::Rings => {
                    let r = 5.6;
                    let ring_cx = x + r + 1.5;
                    self.draw_progress_ring(dc, brush, ring_cx, cy, r, 1.9, frac, track_col, *accent);
                    // Subtle center dot matching semantic accent
                    unsafe {
                        brush.SetColor(&D2D1_COLOR_F {
                            a: accent.a * 0.55,
                            ..*accent
                        });
                        dc.FillEllipse(
                            &D2D1_ELLIPSE {
                                point: D2D_POINT_2F { x: ring_cx, y: cy },
                                radiusX: 1.4,
                                radiusY: 1.4,
                            },
                            brush,
                        );
                    }
                    self.draw_text(
                        dc,
                        &pct_str,
                        &self.fmt_value_sm,
                        Rect {
                            x: ring_cx + r + 3.2,
                            y: slot.y,
                            w: (item_w - (r * 2.0 + 4.7)).max(18.0),
                            h: slot.h,
                        },
                        brush,
                        text_col,
                    );
                }
                ResourceWidgetStyle::Stacked => {
                    self.draw_text(
                        dc,
                        label,
                        &self.fmt_micro_label,
                        Rect {
                            x,
                            y: cy - 9.2,
                            w: item_w,
                            h: 8.2,
                        },
                        brush,
                        *accent,
                    );
                    self.draw_text(
                        dc,
                        &pct_str,
                        &self.fmt_value_sm,
                        Rect {
                            x: x + 2.0,
                            y: cy - 1.2,
                            w: item_w - 2.0,
                            h: 10.5,
                        },
                        brush,
                        text_col,
                    );
                }
                ResourceWidgetStyle::Bars => {
                    let bar_w = (item_w - 22.0).max(16.0);
                    let bar_h = 3.6;
                    let bar_x = x + 1.0;
                    let bar_y = cy + 2.2;
                    // Micro label above bar
                    self.draw_text(
                        dc,
                        label,
                        &self.fmt_micro_label,
                        Rect {
                            x: bar_x - 2.0,
                            y: cy - 8.2,
                            w: bar_w + 4.0,
                            h: 8.5,
                        },
                        brush,
                        *accent,
                    );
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
                            brush.SetColor(accent);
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
                        &self.fmt_value_sm_right,
                        Rect {
                            x: bar_x + bar_w + 1.0,
                            y: slot.y,
                            w: 21.0,
                            h: slot.h,
                        },
                        brush,
                        text_col,
                    );
                }
                ResourceWidgetStyle::Compact => {
                    unsafe {
                        brush.SetColor(accent);
                        dc.FillEllipse(
                            &D2D1_ELLIPSE {
                                point: D2D_POINT_2F { x: x + 3.2, y: cy },
                                radiusX: 2.4,
                                radiusY: 2.4,
                            },
                            brush,
                        );
                    }
                    self.draw_text(
                        dc,
                        &pct_str,
                        &self.fmt_value_md,
                        Rect {
                            x: x + 8.0,
                            y: slot.y,
                            w: (item_w - 8.0).max(18.0),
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
            self.draw_network_status_icon(dc, brush, snap.net_status, x + 6.0, cy, is_dark, alpha);
            x += 13.0 + if has_dl || has_ul { 4.0 } else { 0.0 };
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
        let rem_w = (slot.x + slot.w - x).max(16.0);

        match cfg.network_style {
            NetworkWidgetStyle::Stacked => {
                if has_ul && has_dl {
                    self.draw_speed_line(dc, brush, x, cy - 5.2, rem_w, true, &ul_text, ul_col, text_col);
                    self.draw_speed_line(dc, brush, x, cy + 5.2, rem_w, false, &dl_text, dl_col, text_col);
                } else if has_dl {
                    self.draw_speed_line(dc, brush, x, cy, rem_w, false, &dl_text, dl_col, text_col);
                } else {
                    self.draw_speed_line(dc, brush, x, cy, rem_w, true, &ul_text, ul_col, text_col);
                }
            }
            NetworkWidgetStyle::Inline => {
                if has_dl && has_ul {
                    let half = (rem_w - 4.0) * 0.5;
                    self.draw_speed_line(dc, brush, x, cy, half, false, &dl_text, dl_col, text_col);
                    self.draw_speed_line(
                        dc,
                        brush,
                        x + half + 4.0,
                        cy,
                        half,
                        true,
                        &ul_text,
                        ul_col,
                        text_col,
                    );
                } else if has_dl {
                    self.draw_speed_line(dc, brush, x, cy, rem_w, false, &dl_text, dl_col, text_col);
                } else {
                    self.draw_speed_line(dc, brush, x, cy, rem_w, true, &ul_text, ul_col, text_col);
                }
            }
            NetworkWidgetStyle::Meter => {
                let text_w = (rem_w - 10.0).max(28.0);
                let meter_x = x + text_w + 3.0;
                let track_col = track_bg_color(is_dark, alpha);
                if has_ul && has_dl {
                    self.draw_speed_line(dc, brush, x, cy - 5.2, text_w, true, &ul_text, ul_col, text_col);
                    self.draw_speed_line(dc, brush, x, cy + 5.2, text_w, false, &dl_text, dl_col, text_col);
                    self.draw_micro_meter_bar(dc, brush, meter_x, cy - 5.2, 6.5, speed_log_norm(snap.tx_bps), track_col, ul_col);
                    self.draw_micro_meter_bar(dc, brush, meter_x, cy + 5.2, 6.5, speed_log_norm(snap.rx_bps), track_col, dl_col);
                } else if has_dl {
                    self.draw_speed_line(dc, brush, x, cy, text_w, false, &dl_text, dl_col, text_col);
                    self.draw_micro_meter_bar(dc, brush, meter_x, cy, 6.5, speed_log_norm(snap.rx_bps), track_col, dl_col);
                } else {
                    self.draw_speed_line(dc, brush, x, cy, text_w, true, &ul_text, ul_col, text_col);
                    self.draw_micro_meter_bar(dc, brush, meter_x, cy, 6.5, speed_log_norm(snap.tx_bps), track_col, ul_col);
                }
            }
            NetworkWidgetStyle::Minimal => {
                // Show dominant active direction when both are enabled, or the single enabled one
                let show_up = has_ul && (!has_dl || snap.tx_bps > snap.rx_bps * 1.15);
                if show_up {
                    self.draw_speed_line(dc, brush, x, cy, rem_w, true, &ul_text, ul_col, text_col);
                } else {
                    self.draw_speed_line(dc, brush, x, cy, rem_w, false, &dl_text, dl_col, text_col);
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
    ) {
        // Crisp tiny vector arrow (up or down) so glyph alignment never varies by font
        let ax = x + 3.0;
        let tip_y = if is_up { cy - 3.0 } else { cy + 3.0 };
        let tail_y = if is_up { cy + 3.0 } else { cy - 3.0 };
        let wing_y = if is_up { cy - 0.6 } else { cy + 0.6 };
        unsafe {
            brush.SetColor(&arrow_col);
            dc.DrawLine(
                D2D_POINT_2F { x: ax, y: tail_y },
                D2D_POINT_2F { x: ax, y: tip_y },
                brush,
                1.25,
                self.round_stroke.as_ref(),
            );
            dc.DrawLine(
                D2D_POINT_2F { x: ax - 2.1, y: wing_y },
                D2D_POINT_2F { x: ax, y: tip_y },
                brush,
                1.2,
                self.round_stroke.as_ref(),
            );
            dc.DrawLine(
                D2D_POINT_2F { x: ax + 2.1, y: wing_y },
                D2D_POINT_2F { x: ax, y: tip_y },
                brush,
                1.2,
                self.round_stroke.as_ref(),
            );
        }
        self.draw_text(
            dc,
            value,
            &self.fmt_value_sm_right,
            Rect {
                x: x + 6.5,
                y: cy - 5.2,
                w: (w - 6.5).max(12.0),
                h: 10.4,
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
        let h = 2.6;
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
                    radiusX: 1.3,
                    radiusY: 1.3,
                },
                brush,
            );
            let fw = (w * norm.clamp(0.0, 1.0)).max(if norm > 0.01 { 2.2 } else { 0.0 });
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
                        radiusX: 1.3,
                        radiusY: 1.3,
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
                    // Bottom dot
                    dc.FillEllipse(
                        &D2D1_ELLIPSE {
                            point: D2D_POINT_2F { x: cx, y: cy + 3.4 },
                            radiusX: 1.15,
                            radiusY: 1.15,
                        },
                        brush,
                    );
                }
                // Two clean upper Wi-Fi arcs
                self.draw_arc_segments(dc, brush, cx, cy + 3.6, 4.1, -2.35, -0.79, 1.2, col);
                self.draw_arc_segments(dc, brush, cx, cy + 3.6, 6.8, -2.35, -0.79, 1.2, col);
            }
            NetworkStatus::Ethernet | NetworkStatus::Online => {
                let col = if is_dark {
                    rgba(0.20, 0.83, 0.60, 0.95 * alpha)
                } else {
                    rgba(0.02, 0.59, 0.41, 0.95 * alpha)
                };
                unsafe {
                    brush.SetColor(&col);
                    // Clean modern globe/link node icon: outer ring + inner core
                    dc.DrawEllipse(
                        &D2D1_ELLIPSE {
                            point: D2D_POINT_2F { x: cx, y: cy },
                            radiusX: 4.5,
                            radiusY: 4.5,
                        },
                        brush,
                        1.2,
                        stroke,
                    );
                    dc.FillEllipse(
                        &D2D1_ELLIPSE {
                            point: D2D_POINT_2F { x: cx, y: cy },
                            radiusX: 1.7,
                            radiusY: 1.7,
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
                        D2D_POINT_2F { x: cx - 3.2, y: cy - 3.2 },
                        D2D_POINT_2F { x: cx + 3.2, y: cy + 3.2 },
                        brush,
                        1.45,
                        stroke,
                    );
                    dc.DrawLine(
                        D2D_POINT_2F { x: cx + 3.2, y: cy - 3.2 },
                        D2D_POINT_2F { x: cx - 3.2, y: cy + 3.2 },
                        brush,
                        1.45,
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
        let steps = ((sweep.abs() / 0.22).ceil() as usize).clamp(4, 32);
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
            windows::Win32::Graphics::Direct2D::ID2D1RenderTarget::DrawText(
                dc,
                wide.as_wide(),
                fmt,
                &rect.d2d(),
                brush,
                windows::Win32::Graphics::Direct2D::D2D1_DRAW_TEXT_OPTIONS_CLIP,
                windows::Win32::Graphics::DirectWrite::DWRITE_MEASURING_MODE_NATURAL,
            );
        }
    }
}

fn speed_log_norm(bps: f64) -> f32 {
    if bps <= 64.0 || !bps.is_finite() {
        return 0.0;
    }
    // Maps ~1 KB/s .. 50 MB/s cleanly onto 0.15 .. 1.0
    let log_v = (bps / 1024.0).max(1.0).log10();
    ((log_v / 4.7) as f32).clamp(0.12, 1.0)
}

fn primary_text_color(is_dark: bool, alpha: f32) -> D2D1_COLOR_F {
    if is_dark {
        rgba(0.96, 0.97, 0.99, 0.94 * alpha)
    } else {
        rgba(0.08, 0.09, 0.12, 0.92 * alpha)
    }
}

fn track_bg_color(is_dark: bool, alpha: f32) -> D2D1_COLOR_F {
    if is_dark {
        rgba(1.0, 1.0, 1.0, 0.16 * alpha)
    } else {
        rgba(0.08, 0.09, 0.12, 0.14 * alpha)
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
        assert!(res_w > 40.0);

        cfg.set_widget_enabled(WidgetKind::Network, true);
        let both_w = measure_widgets_extension_width(&cfg);
        assert!(both_w > res_w + 30.0);
    }
}
