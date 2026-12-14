use windows::core::PCWSTR;
use windows::Win32::Foundation::{BOOL, LPARAM, POINT, RECT};
use windows::Win32::Graphics::Gdi::{
    EnumDisplayDevicesW, EnumDisplayMonitors, EnumDisplaySettingsW, GetMonitorInfoW,
    MonitorFromPoint, DEVMODEW, DISPLAY_DEVICEW, ENUM_CURRENT_SETTINGS, HDC, HMONITOR,
    MONITORINFO, MONITORINFOEXW, MONITOR_DEFAULTTOPRIMARY,
};
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};

use crate::config::IslandPosition;

const MONITORINFOF_PRIMARY: u32 = 1;
const EDD_GET_DEVICE_INTERFACE_NAME: u32 = 1;

#[derive(Debug, Clone, PartialEq)]
pub struct DisplayInfo {
    pub id: String,
    pub device_name: String,
    pub hmon_raw: isize,
    pub screen: RECT,
    pub work: RECT,
    pub dpi: f32,
    pub refresh_hz: u32,
    pub is_primary: bool,
    pub index: usize,
    pub label: String,
}

#[derive(Debug, Clone)]
pub struct ResolvedMonitor {
    pub active: DisplayInfo,
    pub primary_refresh_hz: u32,
    pub fell_back_to_primary: bool,
}

impl DisplayInfo {
    pub fn hmonitor(&self) -> Option<HMONITOR> {
        if self.hmon_raw != 0 {
            Some(HMONITOR(self.hmon_raw as *mut core::ffi::c_void))
        } else {
            None
        }
    }

    pub fn width(&self) -> i32 {
        (self.screen.right - self.screen.left).max(1)
    }

    pub fn height(&self) -> i32 {
        (self.screen.bottom - self.screen.top).max(1)
    }

    pub fn anchor(&self, position: IslandPosition, width: i32, height: i32) -> (i32, i32) {
        let centered_x = self.screen.left + (self.width() - width) / 2;
        let middle_y = self.work.top + (self.work.bottom - self.work.top - height) / 2;
        match position {
            IslandPosition::Top => (centered_x, self.screen.top),
            IslandPosition::Bottom => (centered_x, self.work.bottom - height),
            IslandPosition::Left => (self.screen.left, middle_y),
            IslandPosition::Right => (self.screen.right - width, middle_y),
        }
    }

    pub fn query_live_dpi(&self) -> f32 {
        if let Some(hmon) = self.hmonitor() {
            if let Some(dpi) = query_monitor_dpi(hmon) {
                return dpi;
            }
        }
        self.dpi.max(96.0)
    }

    fn fallback_primary() -> Self {
        let screen = RECT {
            left: 0,
            top: 0,
            right: 1920,
            bottom: 1080,
        };
        let work = RECT {
            left: 0,
            top: 0,
            right: 1920,
            bottom: 1040,
        };
        let label = format_monitor_label(1, true, 1920, 1080, 60);
        Self {
            id: r"\\.\DISPLAY1".to_string(),
            device_name: r"\\.\DISPLAY1".to_string(),
            hmon_raw: 0,
            screen,
            work,
            dpi: 96.0,
            refresh_hz: 60,
            is_primary: true,
            index: 1,
            label,
        }
    }
}

pub fn enumerate_monitors() -> Vec<DisplayInfo> {
    let mut monitors: Vec<DisplayInfo> = Vec::with_capacity(4);
    unsafe {
        let ptr = &mut monitors as *mut Vec<DisplayInfo>;
        let _ = EnumDisplayMonitors(
            HDC::default(),
            None,
            Some(enum_monitor_proc),
            LPARAM(ptr as isize),
        );
    }

    if monitors.is_empty() {
        if let Some(primary) = query_primary_monitor_direct() {
            monitors.push(primary);
        } else {
            monitors.push(DisplayInfo::fallback_primary());
        }
    }

    assign_deterministic_order(&mut monitors);
    monitors
}

pub fn resolve_target_monitor(target_monitor_id: &str) -> ResolvedMonitor {
    let monitors = enumerate_monitors();
    resolve_monitor_from_list(&monitors, target_monitor_id)
}

pub fn resolve_monitor_from_list(
    monitors: &[DisplayInfo],
    target_monitor_id: &str,
) -> ResolvedMonitor {
    let primary = monitors
        .iter()
        .find(|m| m.is_primary)
        .or_else(|| monitors.first())
        .cloned()
        .unwrap_or_else(DisplayInfo::fallback_primary);
    let primary_refresh_hz = primary.refresh_hz;

    let wanted = target_monitor_id.trim();
    if wanted.is_empty() {
        return ResolvedMonitor {
            active: primary,
            primary_refresh_hz,
            fell_back_to_primary: false,
        };
    }

    if let Some(found) = monitors
        .iter()
        .find(|m| m.id.eq_ignore_ascii_case(wanted) || m.device_name.eq_ignore_ascii_case(wanted))
    {
        return ResolvedMonitor {
            active: found.clone(),
            primary_refresh_hz,
            fell_back_to_primary: false,
        };
    }

    ResolvedMonitor {
        active: primary,
        primary_refresh_hz,
        fell_back_to_primary: true,
    }
}

pub fn monitor_dropdown_choices() -> Vec<(String, String)> {
    let monitors = enumerate_monitors();
    let mut choices = Vec::with_capacity(monitors.len() + 1);
    choices.push((String::new(), "跟随主显示器".to_string()));
    for mon in monitors {
        choices.push((mon.id, mon.label));
    }
    choices
}

fn assign_deterministic_order(monitors: &mut [DisplayInfo]) {
    monitors.sort_by(|a, b| {
        b.is_primary
            .cmp(&a.is_primary)
            .then_with(|| a.screen.left.cmp(&b.screen.left))
            .then_with(|| a.screen.top.cmp(&b.screen.top))
            .then_with(|| a.device_name.cmp(&b.device_name))
    });
    for (i, mon) in monitors.iter_mut().enumerate() {
        mon.index = i + 1;
        mon.label = format_monitor_label(
            mon.index,
            mon.is_primary,
            mon.width(),
            mon.height(),
            mon.refresh_hz,
        );
    }
}

pub fn format_monitor_label(
    index: usize,
    is_primary: bool,
    width: i32,
    height: i32,
    refresh_hz: u32,
) -> String {
    let role = if is_primary { "主屏" } else { "副屏" };
    if refresh_hz >= 24 {
        format!("显示器 {index} · {role} ({width}×{height} · {refresh_hz}Hz)")
    } else {
        format!("显示器 {index} · {role} ({width}×{height})")
    }
}

unsafe extern "system" fn enum_monitor_proc(
    hmon: HMONITOR,
    _hdc: HDC,
    _rect: *mut RECT,
    lparam: LPARAM,
) -> BOOL {
    let monitors = &mut *(lparam.0 as *mut Vec<DisplayInfo>);
    if let Some(info) = inspect_hmonitor(hmon) {
        monitors.push(info);
    }
    BOOL(1)
}

fn query_primary_monitor_direct() -> Option<DisplayInfo> {
    unsafe {
        let hmon = MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY);
        if hmon.is_invalid() {
            return None;
        }
        inspect_hmonitor(hmon)
    }
}

fn inspect_hmonitor(hmon: HMONITOR) -> Option<DisplayInfo> {
    unsafe {
        let mut info = MONITORINFOEXW::default();
        info.monitorInfo.cbSize = std::mem::size_of::<MONITORINFOEXW>() as u32;
        if !GetMonitorInfoW(hmon, (&mut info as *mut MONITORINFOEXW).cast::<MONITORINFO>())
            .as_bool()
        {
            return None;
        }

        let device_name = utf16_z_to_string(&info.szDevice);
        let is_primary = (info.monitorInfo.dwFlags & MONITORINFOF_PRIMARY) != 0;
        let dpi = query_monitor_dpi(hmon).unwrap_or(96.0);
        let refresh_hz = query_refresh_hz(&info.szDevice);
        let id = query_stable_monitor_id(&info.szDevice)
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| device_name.clone());

        let screen = info.monitorInfo.rcMonitor;
        let work = info.monitorInfo.rcWork;
        let w = (screen.right - screen.left).max(1);
        let h = (screen.bottom - screen.top).max(1);

        Some(DisplayInfo {
            id,
            device_name,
            hmon_raw: hmon.0 as isize,
            screen,
            work,
            dpi,
            refresh_hz,
            is_primary,
            index: 1,
            label: format_monitor_label(1, is_primary, w, h, refresh_hz),
        })
    }
}

fn query_monitor_dpi(hmon: HMONITOR) -> Option<f32> {
    let mut dpi_x = 0u32;
    let mut dpi_y = 0u32;
    unsafe {
        if GetDpiForMonitor(hmon, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y).is_ok()
            && dpi_x >= 72
        {
            return Some((dpi_x as f32).max(96.0));
        }
    }
    None
}

fn query_refresh_hz(device_w: &[u16; 32]) -> u32 {
    unsafe {
        let mut dm = DEVMODEW {
            dmSize: std::mem::size_of::<DEVMODEW>() as u16,
            ..Default::default()
        };
        if EnumDisplaySettingsW(
            PCWSTR(device_w.as_ptr()),
            ENUM_CURRENT_SETTINGS,
            &mut dm,
        )
        .as_bool()
            && dm.dmDisplayFrequency >= 24
        {
            return dm.dmDisplayFrequency.clamp(24, 500);
        }
    }
    60
}

fn query_stable_monitor_id(device_w: &[u16; 32]) -> Option<String> {
    unsafe {
        let mut dd = DISPLAY_DEVICEW {
            cb: std::mem::size_of::<DISPLAY_DEVICEW>() as u32,
            ..Default::default()
        };
        if EnumDisplayDevicesW(
            PCWSTR(device_w.as_ptr()),
            0,
            &mut dd,
            EDD_GET_DEVICE_INTERFACE_NAME,
        )
        .as_bool()
        {
            let iface = utf16_z_to_string(&dd.DeviceID);
            if !iface.is_empty() {
                return Some(iface);
            }
        }

        let mut dd_plain = DISPLAY_DEVICEW {
            cb: std::mem::size_of::<DISPLAY_DEVICEW>() as u32,
            ..Default::default()
        };
        if EnumDisplayDevicesW(PCWSTR(device_w.as_ptr()), 0, &mut dd_plain, 0).as_bool() {
            let dev_id = utf16_z_to_string(&dd_plain.DeviceID);
            if !dev_id.is_empty() {
                return Some(dev_id);
            }
        }
    }
    None
}

fn utf16_z_to_string(buf: &[u16]) -> String {
    let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..len])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mock_display(
        id: &str,
        device_name: &str,
        left: i32,
        w: i32,
        h: i32,
        dpi: f32,
        hz: u32,
        is_primary: bool,
    ) -> DisplayInfo {
        DisplayInfo {
            id: id.to_string(),
            device_name: device_name.to_string(),
            hmon_raw: 0,
            screen: RECT {
                left,
                top: 0,
                right: left + w,
                bottom: h,
            },
            work: RECT {
                left,
                top: 0,
                right: left + w,
                bottom: h - 40,
            },
            dpi,
            refresh_hz: hz,
            is_primary,
            index: 0,
            label: String::new(),
        }
    }

    #[test]
    fn resolves_secondary_falls_back_on_unplug_and_restores_on_replug() {
        let mut dual = vec![
            mock_display("PNP-SEC", r"\\.\DISPLAY2", 2560, 1920, 1080, 96.0, 60, false),
            mock_display("PNP-PRI", r"\\.\DISPLAY1", 0, 2560, 1440, 144.0, 280, true),
        ];
        assign_deterministic_order(&mut dual);

        assert_eq!(dual[0].index, 1);
        assert!(dual[0].is_primary);
        assert_eq!(dual[0].label, "显示器 1 · 主屏 (2560×1440 · 280Hz)");
        assert_eq!(dual[1].index, 2);
        assert_eq!(dual[1].label, "显示器 2 · 副屏 (1920×1080 · 60Hz)");

        let r_auto = resolve_monitor_from_list(&dual, "");
        assert_eq!(r_auto.active.id, "PNP-PRI");
        assert!(!r_auto.fell_back_to_primary);
        assert_eq!(r_auto.primary_refresh_hz, 280);

        let r_sec = resolve_monitor_from_list(&dual, "PNP-SEC");
        assert_eq!(r_sec.active.id, "PNP-SEC");
        assert!(!r_sec.fell_back_to_primary);
        assert_eq!(r_sec.active.dpi, 96.0);
        assert_eq!(r_sec.active.refresh_hz, 60);

        let single = vec![dual[0].clone()];
        let r_unplugged = resolve_monitor_from_list(&single, "PNP-SEC");
        assert_eq!(r_unplugged.active.id, "PNP-PRI");
        assert!(r_unplugged.fell_back_to_primary);

        let mut replugged = vec![
            dual[0].clone(),
            mock_display("PNP-SEC", r"\\.\DISPLAY3", -1920, 1920, 1080, 120.0, 144, false),
        ];
        assign_deterministic_order(&mut replugged);
        let r_restored = resolve_monitor_from_list(&replugged, "PNP-SEC");
        assert_eq!(r_restored.active.id, "PNP-SEC");
        assert!(!r_restored.fell_back_to_primary);
        assert_eq!(r_restored.active.dpi, 120.0);
        assert_eq!(r_restored.active.refresh_hz, 144);
        assert_eq!(r_restored.active.anchor(IslandPosition::Top, 680, 220), (-1300, 0));
        assert_eq!(r_restored.active.anchor(IslandPosition::Right, 200, 300), (-200, 370));
    }
}
