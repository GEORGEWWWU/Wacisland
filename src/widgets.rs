use std::f32::consts::FRAC_PI_2;
use std::time::Instant;
use serde::{Deserialize, Serialize};
use windows::core::HSTRING;
use windows::Win32::Foundation::{FILETIME, LUID};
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
use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, IDXGIFactory1, DXGI_ADAPTER_FLAG_SOFTWARE};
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

/// Visual layout styles for the CPU / GPU / RAM resource widget on the island.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ResourceWidgetStyle {
    /// Crisp circular progress rings with centered initial (C / G / R) + 11.5dp percentage.
    Rings,
    /// Compact two-row label + proportional value.
    Stacked,
    /// Horizontal micro progress bar + 11.5dp value.
    Bars,
    /// Minimal colored initial + 11.5dp percentage.
    Compact,
    /// Per-logical-processor vertical LED bar matrix + CPU percentage.
    CoreMatrix,
    /// Live scrolling CPU load sparkline curve + CPU percentage.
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
            Self::Rings => "三联环首字母指示与百分比",
            Self::Stacked => "上下双行标签与自适应数字",
            Self::Bars => "水平微进度条与清晰数值",
            Self::Compact => "极窄首字母徽标与单行数值",
            Self::CoreMatrix => "每个逻辑处理器一列灯",
            Self::CpuPulse => "占用率与实时负载曲线",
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

pub const CORE_MATRIX_MAX_BARS: usize = 10;
pub const CPU_PULSE_POINTS: usize = 16;

/// Latest sampled telemetry snapshot shared with the island renderer.
#[derive(Debug, Clone, Copy)]
pub struct WidgetSnapshot {
    pub cpu_percent: f32,
    pub gpu_percent: f32,
    pub ram_percent: f32,
    pub core_loads: [f32; CORE_MATRIX_MAX_BARS],
    pub core_bar_count: usize,
    pub cpu_history: [f32; CPU_PULSE_POINTS],
    pub cpu_history_len: usize,
    pub rx_bps: f64,
    pub tx_bps: f64,
    pub net_status: NetworkStatus,
}

impl Default for WidgetSnapshot {
    fn default() -> Self {
        Self {
            cpu_percent: 0.0,
            gpu_percent: 0.0,
            ram_percent: 0.0,
            core_loads: [0.0; CORE_MATRIX_MAX_BARS],
            core_bar_count: 8,
            cpu_history: [0.0; CPU_PULSE_POINTS],
            cpu_history_len: 0,
            rx_bps: 0.0,
            tx_bps: 0.0,
            net_status: NetworkStatus::Offline,
        }
    }
}

/// Zero-thread, on-demand system monitor for CPU, GPU, RAM, per-core, and Network telemetry.
/// Uses only already-loaded Win32/kernel DLLs (`kernel32`, `ntdll`, `gdi32`, `dxgi`, `iphlpapi`)
/// so memory overhead is virtually zero.
pub struct WidgetMonitor {
    snapshot: WidgetSnapshot,
    last_sample_at: Option<Instant>,
    prev_cpu: Option<(u64, u64, u64)>,
    prev_cores: Vec<(i64, i64, i64)>,
    gpu_luid: Option<(LUID, u32)>,
    gpu_probed: bool,
    prev_gpu_nodes: Vec<i64>,
    prev_gpu_at: Option<Instant>,
    prev_net: Option<(u64, u64, Instant)>,
    primed: bool,
}

impl WidgetMonitor {
    pub fn new() -> Self {
        Self {
            snapshot: WidgetSnapshot::default(),
            last_sample_at: None,
            prev_cpu: None,
            prev_cores: Vec::new(),
            gpu_luid: None,
            gpu_probed: false,
            prev_gpu_nodes: Vec::new(),
            prev_gpu_at: None,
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
        let want_core_matrix =
            cfg.resource_widget_enabled && cfg.resource_style == ResourceWidgetStyle::CoreMatrix;
        let want_cpu_pulse =
            cfg.resource_widget_enabled && cfg.resource_style == ResourceWidgetStyle::CpuPulse;
        let want_cpu =
            cfg.resource_widget_enabled && (cfg.resource_show_cpu || want_core_matrix || want_cpu_pulse);
        let want_gpu = cfg.resource_widget_enabled
            && cfg.resource_show_gpu
            && !want_core_matrix
            && !want_cpu_pulse;
        let want_ram = cfg.resource_widget_enabled
            && cfg.resource_show_ram
            && !want_core_matrix
            && !want_cpu_pulse;
        let want_net = cfg.network_widget_enabled
            && (cfg.network_show_download || cfg.network_show_upload || cfg.network_show_status);

        if !want_cpu && !want_gpu && !want_ram && !want_net {
            self.last_sample_at = None;
            self.prev_cpu = None;
            self.prev_cores.clear();
            self.prev_gpu_nodes.clear();
            self.prev_gpu_at = None;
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
                        self.push_cpu_history(raw / 100.0);
                    }
                }
                self.prev_cpu = Some((idle, kernel, user));
            }
        } else {
            self.prev_cpu = None;
        }

        if want_core_matrix {
            self.sample_per_core_loads();
        } else if !self.prev_cores.is_empty() {
            self.prev_cores.clear();
        }

        if want_gpu {
            self.sample_gpu_utilization(now);
        } else {
            self.prev_gpu_nodes.clear();
            self.prev_gpu_at = None;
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

    fn push_cpu_history(&mut self, frac: f32) {
        let v = frac.clamp(0.0, 1.0);
        if self.snapshot.cpu_history_len < CPU_PULSE_POINTS {
            let idx = self.snapshot.cpu_history_len;
            self.snapshot.cpu_history[idx] = v;
            self.snapshot.cpu_history_len += 1;
        } else {
            self.snapshot.cpu_history.copy_within(1..CPU_PULSE_POINTS, 0);
            self.snapshot.cpu_history[CPU_PULSE_POINTS - 1] = v;
        }
    }

    fn sample_per_core_loads(&mut self) {
        let Some(cur) = read_per_core_times() else {
            return;
        };
        let n = cur.len();
        if n == 0 {
            return;
        }
        if self.prev_cores.len() == n {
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
        self.prev_cores = cur;
    }

    fn sample_gpu_utilization(&mut self, now: Instant) {
        if !self.gpu_probed {
            self.gpu_probed = true;
            self.gpu_luid = probe_primary_gpu_luid();
        }
        let Some((luid, node_count)) = self.gpu_luid else {
            return;
        };
        let cur_nodes = read_gpu_node_running_times(luid, node_count);
        if cur_nodes.is_empty() {
            return;
        }
        if let Some(prev_at) = self.prev_gpu_at {
            let dt_100ns = now.duration_since(prev_at).as_secs_f64() * 10_000_000.0;
            if dt_100ns > 500_000.0 && self.prev_gpu_nodes.len() == cur_nodes.len() {
                let mut max_util = 0.0f64;
                for (prev, cur) in self.prev_gpu_nodes.iter().zip(cur_nodes.iter()) {
                    let delta = (*cur - *prev).max(0) as f64;
                    let util = (delta / dt_100ns) * 100.0;
                    if util > max_util {
                        max_util = util;
                    }
                }
                self.snapshot.gpu_percent = max_util.clamp(0.0, 100.0) as f32;
            }
        }
        self.prev_gpu_nodes = cur_nodes;
        self.prev_gpu_at = Some(now);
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

/// Zero-overhead per-logical-processor CPU times via `ntdll::NtQuerySystemInformation`.
fn read_per_core_times() -> Option<Vec<(i64, i64, i64)>> {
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
        return None;
    }
    let count = (ret_len as usize / std::mem::size_of::<SystemProcessorPerformanceInformation>())
        .min(buf.len());
    let mut out = Vec::with_capacity(count);
    for item in &buf[..count] {
        out.push((item.idle_time, item.kernel_time, item.user_time));
    }
    Some(out)
}

/// WDDM `D3DKMT_QUERYSTATISTICS` ABI-compatible struct (Windows 7–11, 0 extra DLLs).
/// `QueryResult` union is 776 bytes (`0x308`), followed by `QueryNode` (`NodeId: u32`).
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

#[link(name = "gdi32")]
extern "system" {
    fn D3DKMTQueryStatistics(stats: *mut D3dkmtQueryStatistics) -> i32;
}

/// Finds the primary hardware GPU adapter LUID via DXGI and queries its WDDM engine node count.
fn probe_primary_gpu_luid() -> Option<(LUID, u32)> {
    const D3DKMT_QUERYSTATISTICS_ADAPTER: u32 = 0;
    unsafe {
        let factory: IDXGIFactory1 = CreateDXGIFactory1().ok()?;
        let mut idx = 0u32;
        while let Ok(adapter) = factory.EnumAdapters1(idx) {
            idx += 1;
            let Ok(desc) = adapter.GetDesc1() else {
                continue;
            };
            if (desc.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32) != 0 {
                continue;
            }
            let mut stats = D3dkmtQueryStatistics {
                query_type: D3DKMT_QUERYSTATISTICS_ADAPTER,
                adapter_luid: desc.AdapterLuid,
                ..Default::default()
            };
            if D3DKMTQueryStatistics(&mut stats) == 0 {
                // D3DKMT_QUERYSTATISTICS_ADAPTER_INFORMATION:
                // offset 0: NbSegments (u32), offset 4: NodeCount (u32)
                let node_count = u32::from_ne_bytes([
                    stats.query_result[4],
                    stats.query_result[5],
                    stats.query_result[6],
                    stats.query_result[7],
                ]);
                if node_count > 0 && node_count <= 64 {
                    return Some((desc.AdapterLuid, node_count));
                }
            }
        }
    }
    None
}

/// Reads cumulative 100ns `RunningTime` for each WDDM GPU engine node (same source as Task Manager).
fn read_gpu_node_running_times(luid: LUID, node_count: u32) -> Vec<i64> {
    const D3DKMT_QUERYSTATISTICS_NODE: u32 = 4;
    let count = node_count.min(64) as usize;
    let mut times = Vec::with_capacity(count);
    for node_id in 0..count {
        let mut stats = D3dkmtQueryStatistics {
            query_type: D3DKMT_QUERYSTATISTICS_NODE,
            adapter_luid: luid,
            ..Default::default()
        };
        stats.query_param[0] = node_id as u32;
        let status = unsafe { D3DKMTQueryStatistics(&mut stats) };
        if status == 0 {
            let running = i64::from_ne_bytes([
                stats.query_result[0],
                stats.query_result[1],
                stats.query_result[2],
                stats.query_result[3],
                stats.query_result[4],
                stats.query_result[5],
                stats.query_result[6],
                stats.query_result[7],
            ]);
            times.push(running);
        } else {
            times.push(0);
        }
    }
    times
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
            cfg.resource_widget_enabled
                && (matches!(
                    cfg.resource_style,
                    ResourceWidgetStyle::CoreMatrix | ResourceWidgetStyle::CpuPulse
                ) || cfg.resource_show_cpu
                    || cfg.resource_show_gpu
                    || cfg.resource_show_ram)
        }
        WidgetKind::Network => {
            cfg.network_widget_enabled
                && (cfg.network_show_download || cfg.network_show_upload || cfg.network_show_status)
        }
    }
}

/// Gap between adjacent widgets inside the widget strip.
const WIDGET_ITEM_GAP: f32 = 6.0;
/// Clean breathing gap between base island content (idle/media) and the widget strip (no divider line).
pub const WIDGET_STRIP_LEADING_GAP: f32 = 6.0;
/// Right margin inside the pill edge after the last widget (extra breathing room for pill curvature).
pub const WIDGET_STRIP_RIGHT_PAD: f32 = 13.0;

/// Measures the fixed, non-jittering logical width (DIP) required for a single widget.
/// Widgets NEVER alter island height; they adapt purely to the read-only pill height.
pub fn measure_widget_width(cfg: &AppConfig, kind: WidgetKind) -> f32 {
    match kind {
        WidgetKind::Resource => match cfg.resource_style {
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
                    // Shrunk ring (~16.5dp outer) + 3.0dp gap + 27.5dp 11.5pt percentage
                    ResourceWidgetStyle::Rings => 47.0,
                    ResourceWidgetStyle::Stacked => 32.0,
                    ResourceWidgetStyle::Bars => 53.0,
                    ResourceWidgetStyle::Compact => 40.5,
                    ResourceWidgetStyle::CoreMatrix | ResourceWidgetStyle::CpuPulse => 0.0,
                };
                let gap = if count > 1 { 3.5 * ((count - 1) as f32) } else { 0.0 };
                per_item * (count as f32) + gap
            }
        },
        WidgetKind::Network => {
            let has_dl = cfg.network_show_download;
            let has_ul = cfg.network_show_upload;
            let has_st = cfg.network_show_status;
            if !has_dl && !has_ul && !has_st {
                return 0.0;
            }
            let icon_w = if has_st { 13.5 } else { 0.0 };
            let icon_gap = if has_st && (has_dl || has_ul) { 3.5 } else { 0.0 };
            let single_rate = has_dl ^ has_ul;
            match cfg.network_style {
                NetworkWidgetStyle::Stacked => {
                    let rate_w = if !has_dl && !has_ul {
                        0.0
                    } else if single_rate {
                        48.0
                    } else {
                        43.0
                    };
                    icon_w + icon_gap + rate_w
                }
                NetworkWidgetStyle::Inline => {
                    let rates = (has_dl as usize) + (has_ul as usize);
                    let rate_w = match rates {
                        0 => 0.0,
                        1 => 48.0,
                        _ => 102.0,
                    };
                    icon_w + icon_gap + rate_w
                }
                NetworkWidgetStyle::Meter => {
                    let rate_w = if !has_dl && !has_ul {
                        0.0
                    } else if single_rate {
                        59.0
                    } else {
                        54.0
                    };
                    icon_w + icon_gap + rate_w
                }
                NetworkWidgetStyle::Minimal => {
                    let rate_w = if has_dl || has_ul { 48.0 } else { 0.0 };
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
    fmt_single_lead: IDWriteTextFormat,
    fmt_single_trail: IDWriteTextFormat,
    fmt_dual_center: IDWriteTextFormat,
    fmt_dual_trail: IDWriteTextFormat,
    fmt_micro_label: IDWriteTextFormat,
    fmt_ring_initial: IDWriteTextFormat,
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
            8.2,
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
        let text_col = primary_text_color(is_dark, alpha);
        let track_col = track_bg_color(is_dark, alpha);
        let cpu_col = cpu_accent_color(snap.cpu_percent, is_dark, alpha);

        // New styles: CoreMatrix (per-core LED columns) & CpuPulse (live load sparkline)
        match cfg.resource_style {
            ResourceWidgetStyle::CoreMatrix => {
                let left_w = 32.0;
                let pad_y = (slot.h * 0.08).clamp(1.5, 2.6);
                let top_h = (slot.h - pad_y * 2.0) * 0.42;
                let bot_h = (slot.h - pad_y * 2.0) * 0.58;
                let pct_str = format!("{:.0}%", snap.cpu_percent.round().clamp(0.0, 100.0));
                self.draw_text(
                    dc,
                    "CPU",
                    &self.fmt_micro_label,
                    Rect {
                        x: slot.x,
                        y: slot.y + pad_y,
                        w: left_w,
                        h: top_h,
                    },
                    brush,
                    cpu_col,
                );
                self.draw_text(
                    dc,
                    &pct_str,
                    &self.fmt_dual_center,
                    Rect {
                        x: slot.x,
                        y: slot.y + pad_y + top_h - 1.0,
                        w: left_w,
                        h: bot_h + 1.0,
                    },
                    brush,
                    text_col,
                );

                // Per-logical-processor vertical LED bars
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
                        // Dim vertical LED track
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
                        // Active bottom-up lit portion (minimum glowing base dot like reference)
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
                let pct_str = format!("{:.0}%", snap.cpu_percent.round().clamp(0.0, 100.0));
                self.draw_text(
                    dc,
                    "CPU",
                    &self.fmt_micro_label,
                    Rect {
                        x: slot.x,
                        y: slot.y + pad_y,
                        w: left_w,
                        h: top_h,
                    },
                    brush,
                    cpu_col,
                );
                self.draw_text(
                    dc,
                    &pct_str,
                    &self.fmt_dual_center,
                    Rect {
                        x: slot.x,
                        y: slot.y + pad_y + top_h - 1.0,
                        w: left_w,
                        h: bot_h + 1.0,
                    },
                    brush,
                    text_col,
                );

                // Live scrolling CPU load sparkline curve
                let graph_x = slot.x + left_w + 5.0;
                let graph_w = (slot.w - left_w - 8.0).max(24.0);
                let graph_h = (slot.h * 0.50).clamp(11.0, 14.5);
                let graph_top = slot.y + (slot.h - graph_h) * 0.5;
                let graph_bot = graph_top + graph_h;

                // Subtle baseline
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
                        self.round_stroke.as_ref(),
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
                            dc.DrawLine(prev, pt, brush, 1.55, stroke);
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
                        let y = graph_bot
                            - (snap.cpu_percent / 100.0).clamp(0.0, 1.0) * graph_h;
                        dc.DrawLine(
                            D2D_POINT_2F { x: graph_x, y },
                            D2D_POINT_2F {
                                x: graph_x + graph_w,
                                y,
                            },
                            brush,
                            1.5,
                            stroke,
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

        let items: [(bool, &str, &str, f32, D2D1_COLOR_F); 3] = [
            (
                cfg.resource_show_cpu,
                "CPU",
                "C",
                snap.cpu_percent.clamp(0.0, 100.0),
                cpu_accent_color(snap.cpu_percent, is_dark, alpha),
            ),
            (
                cfg.resource_show_gpu,
                "GPU",
                "G",
                snap.gpu_percent.clamp(0.0, 100.0),
                gpu_accent_color(snap.gpu_percent, is_dark, alpha),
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
        let gap = if active_count > 1 { 3.5 } else { 0.0 };
        let total_gap = gap * ((active_count - 1) as f32);
        let item_w = ((slot.w - total_gap) / (active_count as f32)).max(24.0);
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
                    // Refined ring size (1.5-2px smaller diameter than prior 16.4-17.6dp)
                    let stroke_w = 1.75;
                    let r = (slot.h * 0.275).clamp(7.0, 7.8);
                    let ring_cx = x + r + stroke_w * 0.5;
                    self.draw_progress_ring(
                        dc, brush, ring_cx, cy, r, stroke_w, frac, track_col, accent,
                    );
                    // Centered indicator initial (C / G / R)
                    self.draw_text(
                        dc,
                        initial,
                        &self.fmt_ring_initial,
                        Rect {
                            x: ring_cx - r,
                            y: cy - r + 0.2,
                            w: r * 2.0,
                            h: r * 2.0,
                        },
                        brush,
                        accent,
                    );
                    let text_x = ring_cx + r + stroke_w * 0.5 + 3.0;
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
                    let pct_w = 30.0;
                    let bar_w = (item_w - pct_w - 3.5).max(15.0);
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
                            x: bar_x + bar_w + 2.5,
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
                            x: x + badge_w + 2.2,
                            y: slot.y - 0.3,
                            w: (item_w - badge_w - 2.2).max(24.0),
                            h: slot.h,
                        },
                        brush,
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
            self.draw_network_status_icon(dc, brush, snap.net_status, x + 6.2, cy, is_dark, alpha);
            x += 13.5 + if has_dl || has_ul { 3.5 } else { 0.0 };
        }
        if !has_dl && !has_ul {
            return;
        }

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
        let dl_text = format_speed_compact(snap.rx_bps);
        let ul_text = format_speed_compact(snap.tx_bps);
        let rem_w = (slot.x + slot.w - x).max(24.0);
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
                    let gap = 6.0;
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

/// Modern teal/cyan for CPU, shifting to amber/rose under heavy load.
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
        rgba(0.24, 0.85, 0.77, 0.96 * alpha) // #3DD9C4 mint teal
    } else {
        rgba(0.05, 0.58, 0.53, 0.96 * alpha) // #0D9488 deep teal
    }
}

/// Modern lavender violet for GPU, shifting to rose under heavy load.
fn gpu_accent_color(pct: f32, is_dark: bool, alpha: f32) -> D2D1_COLOR_F {
    if pct >= 88.0 {
        if is_dark {
            rgba(0.98, 0.44, 0.52, 0.96 * alpha)
        } else {
            rgba(0.88, 0.11, 0.28, 0.96 * alpha)
        }
    } else if is_dark {
        rgba(0.67, 0.56, 0.98, 0.96 * alpha) // #AB8FFA lavender violet
    } else {
        rgba(0.49, 0.23, 0.93, 0.96 * alpha) // #7C3AED deep violet
    }
}

/// Modern warm gold amber for RAM, shifting to red under heavy load.
fn ram_accent_color(pct: f32, is_dark: bool, alpha: f32) -> D2D1_COLOR_F {
    if pct >= 88.0 {
        if is_dark {
            rgba(0.97, 0.44, 0.44, 0.96 * alpha)
        } else {
            rgba(0.86, 0.15, 0.15, 0.96 * alpha)
        }
    } else if is_dark {
        rgba(0.96, 0.76, 0.34, 0.96 * alpha) // #F5C257 warm gold
    } else {
        rgba(0.85, 0.47, 0.02, 0.96 * alpha) // #D97706 deep amber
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
        assert!(res_w > 120.0);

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
        assert!(f0.slot_x[WidgetKind::Network.index()] > 120.0);

        assert!(cfg.move_widget_order(WidgetKind::Network, -1));
        let (f1, active) = anim.update(&cfg, false, false, 0.016, true);
        assert!(active);
        assert!(f1.slot_x[WidgetKind::Resource.index()] > 0.0);
        assert!(f1.slot_x[WidgetKind::Resource.index()] < f0.slot_x[WidgetKind::Network.index()]);
        assert!(f1.slot_x[WidgetKind::Network.index()] < f0.slot_x[WidgetKind::Network.index()]);

        let mut final_frame = f1;
        for _ in 0..180 {
            let (f, _) = anim.update(&cfg, false, false, 0.016, true);
            final_frame = f;
        }
        assert!(final_frame.slot_x[WidgetKind::Network.index()].abs() < 0.2);
        assert!(final_frame.slot_x[WidgetKind::Resource.index()] > 50.0);
    }

    #[test]
    fn probes_real_per_core_cpu_and_wddm_gpu_without_error() {
        let cores = read_per_core_times().expect("per-core CPU times must succeed");
        assert!(!cores.is_empty());

        if let Some((luid, nodes)) = probe_primary_gpu_luid() {
            assert!(nodes > 0);
            let running = read_gpu_node_running_times(luid, nodes);
            assert_eq!(running.len(), nodes as usize);
        }
    }
}
