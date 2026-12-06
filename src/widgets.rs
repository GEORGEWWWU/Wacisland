use std::f32::consts::FRAC_PI_2;
use std::time::Instant;
use serde::{Deserialize, Serialize};
use windows::core::HSTRING;
use windows::Win32::Foundation::{FILETIME, LUID};
use windows::Win32::Graphics::Direct2D::Common::{
    D2D1_COLOR_F, D2D1_FIGURE_BEGIN_HOLLOW, D2D1_FIGURE_END_OPEN, D2D_POINT_2F, D2D_RECT_F,
    D2D_SIZE_F,
};
use windows::Win32::Graphics::Direct2D::{
    ID2D1Bitmap1, ID2D1DeviceContext5, ID2D1Factory, ID2D1PathGeometry, ID2D1SolidColorBrush,
    ID2D1StrokeStyle, D2D1_ANTIALIAS_MODE_PER_PRIMITIVE, D2D1_ARC_SEGMENT, D2D1_ARC_SIZE_LARGE,
    D2D1_ARC_SIZE_SMALL, D2D1_BITMAP_INTERPOLATION_MODE_LINEAR, D2D1_CAP_STYLE_ROUND,
    D2D1_DRAW_TEXT_OPTIONS_CLIP, D2D1_ELLIPSE, D2D1_LINE_JOIN_ROUND, D2D1_ROUNDED_RECT,
    D2D1_STROKE_STYLE_PROPERTIES, D2D1_SWEEP_DIRECTION_CLOCKWISE,
    D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE,
};
use windows::Win32::Graphics::DirectWrite::{
    IDWriteTextFormat, IDWriteTextLayout, DWRITE_FONT_WEIGHT_BOLD, DWRITE_FONT_WEIGHT_SEMI_BOLD,
};
use windows::Win32::Graphics::Dxgi::{IDXGIFactory2, DXGI_ADAPTER_FLAG_SOFTWARE};
use windows::Win32::NetworkManagement::IpHelper::{FreeMibTable, GetIfTable2, MIB_IF_TABLE2};
use windows::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
use windows::Win32::System::Threading::GetSystemTimes;

use crate::config::AppConfig;
use crate::gfx::{rgba, GpuContext};
use crate::island::renderer::Rect;
use crate::physics::{clamp01, Spring};
use crate::weather::{WeatherData, WeatherIcon, WeatherService};

/// Abstract identifier for every Dynamic Island functional widget.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum WidgetKind {
    Resource,
    Network,
    Weather,
}

impl WidgetKind {
    pub const COUNT: usize = 3;
    pub const ALL: [Self; Self::COUNT] = [Self::Resource, Self::Network, Self::Weather];

    #[inline]
    pub const fn index(self) -> usize {
        match self {
            Self::Resource => 0,
            Self::Network => 1,
            Self::Weather => 2,
        }
    }

    pub fn label_zh(self) -> &'static str {
        match self {
            Self::Resource => "资源",
            Self::Network => "网络",
            Self::Weather => "天气",
        }
    }
}

/// Visual layout styles for the CPU / GPU / RAM resource widget on the island.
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
            Self::Rings => "三联环首字母指示与百分比",
            Self::Stacked => "上下双行标签与自适应数字",
            Self::Bars => "水平微进度条与清晰数值",
            Self::Compact => "极窄首字母徽标与单行数值",
            Self::CoreMatrix => "每个逻辑处理器一列灯",
            Self::CpuPulse => "占用率与实时负载曲线",
        }
    }
}

/// Visual layout styles for the live network speed widget on the island.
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

pub const CORE_MATRIX_MAX_BARS: usize = 10;
pub const CPU_PULSE_POINTS: usize = 16;

/// Latest sampled telemetry snapshot shared with the island renderer.
#[derive(Debug, Clone)]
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
    pub weather: WeatherData,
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
            weather: WeatherData::default(),
        }
    }
}

/// Zero-thread, zero-heap-allocation, on-demand system monitor for CPU, GPU, RAM,
/// per-core CPU, Network, and Weather telemetry.
pub struct WidgetMonitor {
    snapshot: WidgetSnapshot,
    last_sample_at: Option<Instant>,
    prev_cpu: Option<(u64, u64, u64)>,
    prev_cores: [(i64, i64, i64); 64],
    prev_cores_len: usize,
    gpu_luid: Option<(LUID, u32)>,
    prev_gpu_nodes: [i64; 64],
    prev_gpu_nodes_len: usize,
    prev_gpu_at: Option<Instant>,
    prev_net: Option<(u64, u64, Instant)>,
    weather_service: WeatherService,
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
            gpu_luid: probe_primary_gpu_luid(dxgi_factory),
            prev_gpu_nodes: [0; 64],
            prev_gpu_nodes_len: 0,
            prev_gpu_at: None,
            prev_net: None,
            weather_service: WeatherService::new(),
            primed: false,
        }
    }

    pub fn snapshot(&self) -> &WidgetSnapshot {
        &self.snapshot
    }

    /// Polls enabled widgets on a 1-second cadence (with a fast 250ms first-sample warm-up).
    /// Returns `true` when new data was sampled and the island should repaint.
    pub fn poll(&mut self, cfg: &AppConfig) -> bool {
        let want_core_matrix =
            cfg.resource_widget_enabled && cfg.resource_style == ResourceWidgetStyle::CoreMatrix;
        let want_cpu_pulse =
            cfg.resource_widget_enabled && cfg.resource_style == ResourceWidgetStyle::CpuPulse;
        let want_cpu = cfg.resource_widget_enabled
            && (cfg.resource_show_cpu || want_core_matrix || want_cpu_pulse);
        let want_gpu = cfg.resource_widget_enabled
            && cfg.resource_show_gpu
            && !want_core_matrix
            && !want_cpu_pulse;
        let want_ram = cfg.resource_widget_enabled
            && cfg.resource_show_ram
            && !want_core_matrix
            && !want_cpu_pulse;
        let want_net =
            cfg.network_widget_enabled && (cfg.network_show_download || cfg.network_show_upload);

        let weather_changed = if cfg.weather_widget_enabled && self.weather_service.poll(cfg) {
            self.snapshot.weather = self.weather_service.snapshot();
            true
        } else {
            false
        };

        if !want_cpu && !want_gpu && !want_ram && !want_net {
            self.last_sample_at = None;
            self.prev_cpu = None;
            self.prev_cores_len = 0;
            self.prev_gpu_nodes_len = 0;
            self.prev_gpu_at = None;
            self.prev_net = None;
            self.primed = false;
            return weather_changed;
        }

        let now = Instant::now();
        let interval_ms = if self.primed { 1000 } else { 250 };
        if let Some(last) = self.last_sample_at {
            if now.duration_since(last).as_millis() < interval_ms {
                return weather_changed;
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
        } else {
            self.prev_cores_len = 0;
        }

        if want_gpu {
            self.sample_gpu_utilization(now);
        } else {
            self.prev_gpu_nodes_len = 0;
            self.prev_gpu_at = None;
        }

        if want_ram {
            if let Some(pct) = read_memory_load_percent() {
                self.snapshot.ram_percent = pct;
            }
        }

        if want_net {
            if let Some((rx_total, tx_total)) = read_network_counters() {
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

        weather_changed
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
        let mut cur = [(0i64, 0i64, 0i64); 64];
        let n = read_per_core_times(&mut cur);
        if n == 0 {
            return;
        }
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

    fn sample_gpu_utilization(&mut self, now: Instant) {
        let Some((luid, node_count)) = self.gpu_luid else {
            return;
        };
        let mut cur_nodes = [0i64; 64];
        let count = read_gpu_node_running_times(luid, node_count, &mut cur_nodes);
        if count == 0 {
            return;
        }
        if let Some(prev_at) = self.prev_gpu_at {
            let dt_100ns = now.duration_since(prev_at).as_secs_f64() * 10_000_000.0;
            if dt_100ns > 500_000.0 && self.prev_gpu_nodes_len == count {
                let mut max_util = 0.0f64;
                for i in 0..count {
                    // WDDM node RunningTime counters may be negative/signed cumulative values; use wrapping_sub to avoid overflow.
                    let delta = cur_nodes[i].wrapping_sub(self.prev_gpu_nodes[i]).max(0) as f64;
                    let util = (delta / dt_100ns) * 100.0;
                    if util > max_util {
                        max_util = util;
                    }
                }
                self.snapshot.gpu_percent = max_util.clamp(0.0, 100.0) as f32;
            }
        }
        self.prev_gpu_nodes[..count].copy_from_slice(&cur_nodes[..count]);
        self.prev_gpu_nodes_len = count;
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

#[link(name = "gdi32")]
extern "system" {
    fn D3DKMTQueryStatistics(stats: *mut D3dkmtQueryStatistics) -> i32;
}

/// Reuses the existing `GpuContext::dxgi_factory` (zero extra DXGI factory allocation).
fn probe_primary_gpu_luid(factory: &IDXGIFactory2) -> Option<(LUID, u32)> {
    const D3DKMT_QUERYSTATISTICS_ADAPTER: u32 = 0;
    unsafe {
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

fn read_gpu_node_running_times(luid: LUID, node_count: u32, out: &mut [i64; 64]) -> usize {
    // D3DKMT_QUERYSTATISTICS_NODE = 5 (4 is PROCESS_SEGMENT, which returns STATUS_INVALID_PARAMETER with hProcess = 0).
    const D3DKMT_QUERYSTATISTICS_NODE: u32 = 5;
    let count = node_count.min(64) as usize;
    let mut ok_nodes = 0usize;
    for node_id in 0..count {
        let mut stats = D3dkmtQueryStatistics {
            query_type: D3DKMT_QUERYSTATISTICS_NODE,
            adapter_luid: luid,
            ..Default::default()
        };
        stats.query_param[0] = node_id as u32;
        let status = unsafe { D3DKMTQueryStatistics(&mut stats) };
        if status == 0 {
            ok_nodes += 1;
            out[node_id] = i64::from_ne_bytes([
                stats.query_result[0],
                stats.query_result[1],
                stats.query_result[2],
                stats.query_result[3],
                stats.query_result[4],
                stats.query_result[5],
                stats.query_result[6],
                stats.query_result[7],
            ]);
        } else {
            out[node_id] = 0;
        }
    }
    if ok_nodes == 0 {
        0
    } else {
        count
    }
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

fn read_network_counters() -> Option<(u64, u64)> {
    const IF_OPER_STATUS_UP: i32 = 1;
    const IF_TYPE_SOFTWARE_LOOPBACK: u32 = 24;
    const IF_TYPE_TUNNEL: u32 = 131;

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

        if hw_count > 0 {
            Some((hw_rx, hw_tx))
        } else if fb_count > 0 {
            Some((fb_rx, fb_tx))
        } else {
            Some((0, 0))
        }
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
            cfg.network_widget_enabled && (cfg.network_show_download || cfg.network_show_upload)
        }
        WidgetKind::Weather => cfg.weather_widget_enabled,
    }
}

const WIDGET_ITEM_GAP: f32 = 6.0;
pub const WIDGET_STRIP_LEADING_GAP: f32 = 6.0;
pub const WIDGET_STRIP_RIGHT_PAD: f32 = 13.0;
/// Matches `LYRIC_TEXT_OPTICAL_Y_OFFSET` (-0.85dp) and lyric 17dp line box 1:1
/// so every single-line widget text sits on the exact same optical baseline as lyrics!
const SINGLE_LINE_H: f32 = 17.0;
const SINGLE_LINE_OPTICAL_Y: f32 = -0.85;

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

pub fn measure_widget_width(cfg: &AppConfig, kind: WidgetKind, weather: &WeatherData) -> f32 {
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
        },
        WidgetKind::Network => {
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
                19.0
            } else {
                0.0
            };
            (icon_w + estimate_weather_text_width(&text) + 4.0).clamp(32.0, 220.0)
        }
    }
}

pub fn measure_widgets_content_width(cfg: &AppConfig, weather: &WeatherData) -> f32 {
    let mut total = 0.0f32;
    let mut count = 0usize;
    for kind in visible_widgets(cfg).into_iter().flatten() {
        let w = measure_widget_width(cfg, kind, weather);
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

pub fn measure_widgets_extension_width(cfg: &AppConfig, weather: &WeatherData) -> f32 {
    let content = measure_widgets_content_width(cfg, weather);
    if content <= 0.0 {
        0.0
    } else {
        WIDGET_STRIP_LEADING_GAP + content + WIDGET_STRIP_RIGHT_PAD
    }
}

pub fn measure_widgets_standalone_width(cfg: &AppConfig, weather: &WeatherData) -> f32 {
    let content = measure_widgets_content_width(cfg, weather);
    if content <= 0.0 {
        0.0
    } else {
        (content + WIDGET_STRIP_RIGHT_PAD * 2.0).max(80.0)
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
        let init_content = measure_widgets_content_width(cfg, &def_w);
        let init_ext = measure_widgets_extension_width(cfg, &def_w);
        let mut slot_x = [0.0f32; WidgetKind::COUNT];
        let mut slot_w = [0.0f32; WidgetKind::COUNT];
        let mut opacity = [0.0f32; WidgetKind::COUNT];

        let mut cursor = 0.0f32;
        let mut count = 0usize;
        for kind in visible_widgets(cfg).into_iter().flatten() {
            let w = measure_widget_width(cfg, kind, &def_w);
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
        weather: &WeatherData,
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
                let w = measure_widget_width(cfg, kind, weather);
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

/// Cached GPU arc geometry (1 single native D2D `AddArc` instead of 40 `DrawLine` calls!).
/// Only rebuilt when quantized percentage (0..100) or radius changes (<= 1 Hz).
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

/// Cached `IDWriteTextLayout` so 280 Hz rendering performs 0 `format!`, 0 `HSTRING`,
/// and 0 DirectWrite layout allocations per frame.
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
        let key = (val_key, w_q, h_q, fmt_tag);
        if self.key != key || self.layout.is_none() {
            let s = text_fn();
            let wide = HSTRING::from(s);
            self.layout = unsafe {
                gpu.dwrite_factory
                    .CreateTextLayout(wide.as_wide(), fmt, rect.w.max(8.0), rect.h.max(8.0))
                    .ok()
            };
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

/// Ultra-low-overhead Direct2D renderer for all functional widgets on the island.
/// At 280 Hz steady state: 0 heap allocations, 1 GPU `DrawGeometry` per ring, cached `TextLayout`s.
pub struct WidgetRenderer {
    d2d_factory: Option<ID2D1Factory>,
    fmt_single_lead: IDWriteTextFormat,
    fmt_single_trail: IDWriteTextFormat,
    fmt_dual_center: IDWriteTextFormat,
    fmt_dual_trail: IDWriteTextFormat,
    fmt_micro_label: IDWriteTextFormat,
    fmt_ring_initial: IDWriteTextFormat,
    round_stroke: Option<ID2D1StrokeStyle>,

    // Per-metric cached GPU arc geometries (CPU / GPU / RAM)
    ring_arcs: [CachedArc; 3],
    // Cached DirectWrite text layouts (zero per-frame alloc at 280 Hz!)
    txt_res_val: [CachedText; 3],
    txt_res_lbl: [CachedText; 3],
    txt_net_dl: CachedText,
    txt_net_ul: CachedText,
    txt_weather: CachedText,

    // 1 Hz offscreen bitmap cache so 60Hz/280Hz main pass renders all widgets in 1 DrawBitmap!
    cache_bmp: Option<ID2D1Bitmap1>,
    cache_px_size: (u32, u32),
    cache_dip_size: (f32, f32),
    cache_key: u64,
}

impl WidgetRenderer {
    pub fn new(gpu: &GpuContext, dc: &ID2D1DeviceContext5) -> windows::core::Result<Self> {
        use windows::Win32::Graphics::DirectWrite::{
            DWRITE_PARAGRAPH_ALIGNMENT_CENTER, DWRITE_TEXT_ALIGNMENT_CENTER,
            DWRITE_TEXT_ALIGNMENT_LEADING, DWRITE_TEXT_ALIGNMENT_TRAILING,
        };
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
            d2d_factory,
            fmt_single_lead,
            fmt_single_trail,
            fmt_dual_center,
            fmt_dual_trail,
            fmt_micro_label,
            fmt_ring_initial,
            round_stroke,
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
        })
    }

    pub fn release_cache(&mut self) {
        self.cache_bmp = None;
        self.cache_px_size = (0, 0);
        self.cache_dip_size = (0.0, 0.0);
        self.cache_key = 0;
    }

    /// Pre-renders the widget strip onto a tiny offscreen bitmap ONLY when telemetry,
    /// style, theme, or animation state actually changes (~1 Hz in steady state).
    /// During 60Hz/280Hz playback & lyric animations, this is a zero-cost hash check!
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
        let dip_w = (anim.content_width.ceil() + 4.0).clamp(16.0, 512.0);
        let dip_h = pill_h.clamp(18.0, 48.0);
        let key = compute_widget_cache_key(cfg, snap, anim, is_dark, dip_w, dip_h, dpi);
        if self.cache_key == key && self.cache_bmp.is_some() {
            return;
        }

        let scale = dpi / 96.0;
        let req_px_w = ((dip_w * scale).ceil() as u32).clamp(16, 2048);
        let req_px_h = ((dip_h * scale).ceil() as u32).clamp(16, 256);
        let need_realloc = self.cache_bmp.is_none()
            || req_px_w > self.cache_px_size.0
            || req_px_h > self.cache_px_size.1;
        if need_realloc {
            let alloc_w = ((req_px_w + 31) & !31).clamp(32, 2048);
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
            dc.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);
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
            }
        }

        let ok = unsafe { dc.EndDraw(None, None).is_ok() };
        if ok {
            self.cache_dip_size = (dip_w, dip_h);
            self.cache_key = key;
        }
    }

    /// Blits the pre-rendered 1 Hz widget strip onto the main SwapChain in ONE single
    /// hardware `DrawBitmap` call (~0.0% GPU overhead at 60Hz/280Hz).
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
                    // Centered initial shifted up by ~1px for crisp optical centering inside the ring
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
    fn draw_weather_icon(
        &self,
        dc: &ID2D1DeviceContext5,
        brush: &ID2D1SolidColorBrush,
        icon: WeatherIcon,
        cx: f32,
        cy: f32,
        is_dark: bool,
        alpha: f32,
    ) {
        let sun_col = if is_dark {
            rgba(0.99, 0.78, 0.24, 0.98 * alpha)
        } else {
            rgba(0.92, 0.55, 0.05, 0.98 * alpha)
        };
        let moon_col = if is_dark {
            rgba(0.60, 0.78, 0.99, 0.96 * alpha)
        } else {
            rgba(0.24, 0.45, 0.86, 0.96 * alpha)
        };
        let cloud_col = if is_dark {
            rgba(0.92, 0.95, 0.99, 0.92 * alpha)
        } else {
            rgba(0.32, 0.37, 0.45, 0.90 * alpha)
        };
        let rain_col = if is_dark {
            rgba(0.22, 0.74, 0.97, 0.96 * alpha)
        } else {
            rgba(0.02, 0.52, 0.78, 0.96 * alpha)
        };
        let snow_col = if is_dark {
            rgba(0.74, 0.90, 0.99, 0.96 * alpha)
        } else {
            rgba(0.16, 0.56, 0.82, 0.96 * alpha)
        };
        let stroke = self.round_stroke.as_ref();

        let draw_cloud = |ox: f32, oy: f32, s: f32, col: D2D1_COLOR_F| unsafe {
            brush.SetColor(&col);
            dc.FillEllipse(
                &D2D1_ELLIPSE {
                    point: D2D_POINT_2F { x: ox - 2.3 * s, y: oy + 0.8 * s },
                    radiusX: 2.6 * s,
                    radiusY: 2.4 * s,
                },
                brush,
            );
            dc.FillEllipse(
                &D2D1_ELLIPSE {
                    point: D2D_POINT_2F { x: ox + 0.5 * s, y: oy - 0.8 * s },
                    radiusX: 3.1 * s,
                    radiusY: 2.9 * s,
                },
                brush,
            );
            dc.FillEllipse(
                &D2D1_ELLIPSE {
                    point: D2D_POINT_2F { x: ox + 3.0 * s, y: oy + 0.9 * s },
                    radiusX: 2.3 * s,
                    radiusY: 2.2 * s,
                },
                brush,
            );
            dc.FillRoundedRectangle(
                &D2D1_ROUNDED_RECT {
                    rect: D2D_RECT_F {
                        left: ox - 4.6 * s,
                        top: oy + 0.4 * s,
                        right: ox + 5.1 * s,
                        bottom: oy + 3.1 * s,
                    },
                    radiusX: 1.4 * s,
                    radiusY: 1.4 * s,
                },
                brush,
            );
        };

        unsafe {
            match icon {
                WeatherIcon::ClearDay => {
                    brush.SetColor(&sun_col);
                    dc.FillEllipse(
                        &D2D1_ELLIPSE {
                            point: D2D_POINT_2F { x: cx, y: cy },
                            radiusX: 3.5,
                            radiusY: 3.5,
                        },
                        brush,
                    );
                    for i in 0..8 {
                        let a = (i as f32) * std::f32::consts::FRAC_PI_4;
                        let p0 = D2D_POINT_2F {
                            x: cx + 5.1 * a.cos(),
                            y: cy + 5.1 * a.sin(),
                        };
                        let p1 = D2D_POINT_2F {
                            x: cx + 6.5 * a.cos(),
                            y: cy + 6.5 * a.sin(),
                        };
                        dc.DrawLine(p0, p1, brush, 1.3, stroke);
                    }
                }
                WeatherIcon::ClearNight => {
                    brush.SetColor(&moon_col);
                    dc.DrawEllipse(
                        &D2D1_ELLIPSE {
                            point: D2D_POINT_2F { x: cx, y: cy },
                            radiusX: 4.5,
                            radiusY: 4.5,
                        },
                        brush,
                        1.6,
                        None,
                    );
                    dc.FillEllipse(
                        &D2D1_ELLIPSE {
                            point: D2D_POINT_2F { x: cx - 1.2, y: cy + 0.6 },
                            radiusX: 2.6,
                            radiusY: 2.6,
                        },
                        brush,
                    );
                }
                WeatherIcon::PartlyCloudy => {
                    brush.SetColor(&sun_col);
                    dc.FillEllipse(
                        &D2D1_ELLIPSE {
                            point: D2D_POINT_2F { x: cx - 2.4, y: cy - 2.3 },
                            radiusX: 2.9,
                            radiusY: 2.9,
                        },
                        brush,
                    );
                    draw_cloud(cx + 1.0, cy + 1.4, 0.92, cloud_col);
                }
                WeatherIcon::Cloudy => {
                    draw_cloud(cx, cy + 0.2, 1.05, cloud_col);
                }
                WeatherIcon::Fog => {
                    draw_cloud(cx, cy - 1.8, 0.85, cloud_col);
                    brush.SetColor(&cloud_col);
                    for dy in [3.2_f32, 5.4] {
                        dc.DrawLine(
                            D2D_POINT_2F { x: cx - 4.5, y: cy + dy },
                            D2D_POINT_2F { x: cx + 4.5, y: cy + dy },
                            brush,
                            1.2,
                            stroke,
                        );
                    }
                }
                WeatherIcon::Rain => {
                    draw_cloud(cx, cy - 2.0, 0.92, cloud_col);
                    brush.SetColor(&rain_col);
                    for dx in [-2.6_f32, 0.4, 3.2] {
                        dc.DrawLine(
                            D2D_POINT_2F { x: cx + dx, y: cy + 2.4 },
                            D2D_POINT_2F { x: cx + dx - 1.0, y: cy + 5.2 },
                            brush,
                            1.3,
                            stroke,
                        );
                    }
                }
                WeatherIcon::Storm => {
                    draw_cloud(cx, cy - 2.2, 0.92, cloud_col);
                    brush.SetColor(&sun_col);
                    dc.DrawLine(
                        D2D_POINT_2F { x: cx + 0.8, y: cy + 1.4 },
                        D2D_POINT_2F { x: cx - 1.2, y: cy + 3.8 },
                        brush,
                        1.4,
                        stroke,
                    );
                    dc.DrawLine(
                        D2D_POINT_2F { x: cx - 1.2, y: cy + 3.8 },
                        D2D_POINT_2F { x: cx + 1.0, y: cy + 3.8 },
                        brush,
                        1.4,
                        stroke,
                    );
                    dc.DrawLine(
                        D2D_POINT_2F { x: cx + 1.0, y: cy + 3.8 },
                        D2D_POINT_2F { x: cx - 0.8, y: cy + 6.0 },
                        brush,
                        1.4,
                        stroke,
                    );
                }
                WeatherIcon::Snow => {
                    draw_cloud(cx, cy - 2.0, 0.92, cloud_col);
                    brush.SetColor(&snow_col);
                    for dx in [-2.8_f32, 0.2, 3.2] {
                        dc.FillEllipse(
                            &D2D1_ELLIPSE {
                                point: D2D_POINT_2F { x: cx + dx, y: cy + 4.0 },
                                radiusX: 1.0,
                                radiusY: 1.0,
                            },
                            brush,
                        );
                    }
                }
            }
        }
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

    /// Single-draw-call GPU progress ring using a cached `ID2D1PathGeometry` arc.
    /// Replaces 40 `DrawLine` calls/ring -> ~40x less GPU work at 280 Hz!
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
        assert_eq!(measure_widgets_extension_width(&cfg, &w), 0.0);

        cfg.set_widget_enabled(WidgetKind::Resource, true);
        let res_w = measure_widgets_extension_width(&cfg, &w);
        assert!(res_w > 120.0);

        cfg.set_widget_enabled(WidgetKind::Network, true);
        let both_w = measure_widgets_extension_width(&cfg, &w);
        assert!(both_w > res_w + 40.0);

        cfg.set_widget_enabled(WidgetKind::Weather, true);
        let three_w = measure_widgets_extension_width(&cfg, &w);
        assert!(three_w > both_w + 30.0);
    }

    #[test]
    fn widget_animator_smoothly_slides_on_reorder_with_island_physics() {
        let mut cfg = AppConfig::default();
        let w = WeatherData::default();
        cfg.set_widget_enabled(WidgetKind::Resource, true);
        cfg.set_widget_enabled(WidgetKind::Network, true);

        let mut anim = WidgetAnimator::new(&cfg, 290.0, 0.34);
        let (f0, _) = anim.update(&cfg, &w, false, false, 0.016, true);
        assert_eq!(f0.slot_x[WidgetKind::Resource.index()], 0.0);
        assert!(f0.slot_x[WidgetKind::Network.index()] > 120.0);

        assert!(cfg.move_widget_order(WidgetKind::Network, -1));
        let (f1, active) = anim.update(&cfg, &w, false, false, 0.016, true);
        assert!(active);
        assert!(f1.slot_x[WidgetKind::Resource.index()] > 0.0);
        assert!(f1.slot_x[WidgetKind::Resource.index()] < f0.slot_x[WidgetKind::Network.index()]);
        assert!(f1.slot_x[WidgetKind::Network.index()] < f0.slot_x[WidgetKind::Network.index()]);

        let mut final_frame = f1;
        for _ in 0..180 {
            let (f, _) = anim.update(&cfg, &w, false, false, 0.016, true);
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

        // Verify x64 D3DKMT_QUERYSTATISTICS layout: QueryNode.NodeId starts at offset 800 (24 + 776).
        let stats = D3dkmtQueryStatistics::default();
        let base = (&stats as *const D3dkmtQueryStatistics) as usize;
        let param_off = (&stats.query_param as *const [u32; 8]) as usize - base;
        assert_eq!(param_off, 800);

        // Verify WDDM GPU node queries succeed on machines with a hardware GPU (skipped on headless CI).
        if let Ok(factory) = unsafe {
            windows::Win32::Graphics::Dxgi::CreateDXGIFactory1::<IDXGIFactory2>()
        } {
            if let Some((luid, node_count)) = probe_primary_gpu_luid(&factory) {
                let mut nodes = [0i64; 64];
                let ok_count = read_gpu_node_running_times(luid, node_count, &mut nodes);
                assert!(
                    ok_count > 0,
                    "D3DKMTQueryStatistics NODE query failed for all {} nodes",
                    node_count
                );
            }
        }
    }
}
