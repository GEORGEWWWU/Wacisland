use std::collections::{HashMap, HashSet};
use std::ffi::c_void;
use std::sync::{
    atomic::{AtomicBool, AtomicU64, Ordering},
    Arc, Mutex,
};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

const REFRESH_INTERVAL_SECS: u64 = 45;
const EMPTY_RETRY_INTERVAL_SECS: u64 = 3;
const EXPANDED_REFRESH_SECS: u64 = 5;
const HID_TRANSIENT_MISS_LIMIT: u8 = 10;
const HID_IO_TIMEOUT_MS: u32 = 90;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum BatteryWidgetStyle {
    #[default]
    RingPercent,
    CapsulePercent,
    DualRings,
}

impl BatteryWidgetStyle {
    pub const ALL: [Self; 3] = [Self::RingPercent, Self::CapsulePercent, Self::DualRings];

    pub fn label_zh(self) -> &'static str {
        match self {
            Self::RingPercent => "电量环 + 数值",
            Self::CapsulePercent => "电池胶囊 + 数值",
            Self::DualRings => "双设备电量环",
        }
    }

    pub fn subtitle_zh(self) -> &'static str {
        match self {
            Self::RingPercent => "彩色电量环配百分比，最省宽度",
            Self::CapsulePercent => "横向电池图标搭配充电闪电",
            Self::DualRings => "同时展示两台主力或低电设备",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum BatteryExpandedStyle {
    #[default]
    QuadRings,
    DetailList,
    HeroSplit,
}

impl BatteryExpandedStyle {
    pub const ALL: [Self; 3] = [Self::QuadRings, Self::DetailList, Self::HeroSplit];

    pub fn label_zh(self) -> &'static str {
        match self {
            Self::QuadRings => "四联电量环",
            Self::DetailList => "设备详情列表",
            Self::HeroSplit => "主从聚焦卡",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BatteryDeviceKind {
    Laptop,
    Mouse,
    Keyboard,
    Headset,
    Gamepad,
    Generic,
}

impl BatteryDeviceKind {
    pub fn short_label(self) -> &'static str {
        match self {
            Self::Laptop => "本机",
            Self::Mouse => "鼠标",
            Self::Keyboard => "键盘",
            Self::Headset => "耳机",
            Self::Gamepad => "手柄",
            Self::Generic => "外设",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BatteryTransport {
    System,
    Bluetooth,
    Wireless24G,
}

impl BatteryTransport {
    pub fn badge(self) -> &'static str {
        match self {
            Self::System => "本机",
            Self::Bluetooth => "蓝牙",
            Self::Wireless24G => "2.4G",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BatteryDevice {
    pub id: String,
    pub name: String,
    pub percent: u8,
    pub charging: bool,
    pub kind: BatteryDeviceKind,
    pub transport: BatteryTransport,
}

#[derive(Debug, Clone, Default)]
pub struct BatterySnapshot {
    pub devices: Vec<BatteryDevice>,
    pub revision: u64,
    pub probing: bool,
}

impl BatterySnapshot {
    pub fn primary_device(&self) -> Option<&BatteryDevice> {
        if let Some(low) = self
            .devices
            .iter()
            .filter(|d| !d.charging && d.percent <= 25)
            .min_by_key(|d| d.percent)
        {
            return Some(low);
        }
        self.devices.first()
    }

    pub fn top_two(&self) -> (Option<&BatteryDevice>, Option<&BatteryDevice>) {
        let first = self.primary_device();
        let second = first.and_then(|f| self.devices.iter().find(|d| d.id != f.id));
        (first, second)
    }
}

pub struct BatteryService {
    latest: Arc<Mutex<BatterySnapshot>>,
    revision: Arc<AtomicU64>,
    is_empty: Arc<AtomicBool>,
    in_flight: Arc<AtomicBool>,
    last_refresh: Option<Instant>,
    miss_counts: Arc<Mutex<HashMap<String, u8>>>,
}

impl Default for BatteryService {
    fn default() -> Self {
        Self::new()
    }
}

impl BatteryService {
    pub fn new() -> Self {
        Self {
            latest: Arc::new(Mutex::new(BatterySnapshot::default())),
            revision: Arc::new(AtomicU64::new(0)),
            is_empty: Arc::new(AtomicBool::new(true)),
            in_flight: Arc::new(AtomicBool::new(false)),
            last_refresh: None,
            miss_counts: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    pub fn snapshot_if_changed(&self, last_rev: u64) -> Option<BatterySnapshot> {
        if self.revision.load(Ordering::Acquire) == last_rev {
            return None;
        }
        self.latest
            .lock()
            .ok()
            .filter(|g| g.revision != last_rev)
            .map(|g| g.clone())
    }

    pub fn poll_if_due(&mut self, force: bool, expanded: bool) {
        let is_empty = self.is_empty.load(Ordering::Acquire);
        let interval = if is_empty {
            EMPTY_RETRY_INTERVAL_SECS
        } else if expanded {
            EXPANDED_REFRESH_SECS
        } else {
            REFRESH_INTERVAL_SECS
        };
        let due = force
            || self
                .last_refresh
                .is_none_or(|t| t.elapsed() >= Duration::from_secs(interval));
        if !due {
            return;
        }
        if self
            .in_flight
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return;
        }
        self.last_refresh = Some(Instant::now());
        if let Ok(mut g) = self.latest.lock() {
            g.probing = true;
        }
        let latest = Arc::clone(&self.latest);
        let revision = Arc::clone(&self.revision);
        let is_empty_flag = Arc::clone(&self.is_empty);
        let in_flight = Arc::clone(&self.in_flight);
        let miss_counts = Arc::clone(&self.miss_counts);
        let _ = std::thread::Builder::new()
            .name("wac-batt-probe".into())
            .stack_size(1024 * 1024)
            .spawn(move || {
                crate::logger::ensure_thread_stack_guarantee();
                let fresh = collect_all_batteries();
                if let Ok(mut g) = latest.lock() {
                    let merged = if let Ok(mut misses) = miss_counts.lock() {
                        merge_with_24g_grace(&g.devices, fresh, &mut misses)
                    } else {
                        fresh
                    };
                    if g.devices != merged {
                        let empty = merged.is_empty();
                        g.devices = merged;
                        g.revision = g.revision.wrapping_add(1);
                        is_empty_flag.store(empty, Ordering::Release);
                        revision.store(g.revision, Ordering::Release);
                    }
                    g.probing = false;
                }
                in_flight.store(false, Ordering::Release);
            });
    }
}

fn merge_with_24g_grace(
    previous: &[BatteryDevice],
    mut fresh: Vec<BatteryDevice>,
    misses: &mut HashMap<String, u8>,
) -> Vec<BatteryDevice> {
    let mut fresh_keys: HashSet<String> = HashSet::with_capacity(fresh.len());
    for dev in &fresh {
        let key = normalize_name(&dev.name);
        misses.remove(&key);
        fresh_keys.insert(key);
    }

    for prev in previous {
        if prev.transport != BatteryTransport::Wireless24G {
            continue;
        }
        let key = normalize_name(&prev.name);
        if fresh_keys.contains(&key) {
            continue;
        }
        let count = misses.entry(key.clone()).or_insert(0);
        *count = count.saturating_add(1);
        if *count <= HID_TRANSIENT_MISS_LIMIT {
            fresh.push(prev.clone());
            fresh_keys.insert(key);
        } else {
            misses.remove(&key);
        }
    }

    fresh.sort_by(|a, b| {
        let rank = |t: BatteryTransport| match t {
            BatteryTransport::System => 0u8,
            BatteryTransport::Wireless24G => 1u8,
            BatteryTransport::Bluetooth => 2u8,
        };
        rank(a.transport)
            .cmp(&rank(b.transport))
            .then_with(|| a.name.cmp(&b.name))
    });
    fresh
}

pub fn collect_all_batteries() -> Vec<BatteryDevice> {
    let mut devices = Vec::new();
    let mut seen_names: HashSet<String> = HashSet::new();

    if let Some(sys) = probe_system_battery() {
        seen_names.insert(normalize_name(&sys.name));
        devices.push(sys);
    }

    for dev in probe_all_hid_batteries() {
        let key = normalize_name(&dev.name);
        if seen_names.insert(key) {
            devices.push(dev);
        }
    }

    for dev in probe_bluetooth_batteries() {
        let key = normalize_name(&dev.name);
        if seen_names.insert(key) {
            devices.push(dev);
        }
    }

    devices.sort_by(|a, b| {
        let rank = |t: BatteryTransport| match t {
            BatteryTransport::System => 0u8,
            BatteryTransport::Wireless24G => 1u8,
            BatteryTransport::Bluetooth => 2u8,
        };
        rank(a.transport)
            .cmp(&rank(b.transport))
            .then_with(|| a.name.cmp(&b.name))
    });
    devices
}

fn normalize_name(s: &str) -> String {
    s.chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(|c| c.to_lowercase())
        .collect()
}

pub fn infer_device_kind(name: &str, usage_page: u16, usage: u16) -> BatteryDeviceKind {
    let lower = name.to_ascii_lowercase();
    let is_baseus = lower.contains("baseus") || name.contains("倍思");
    if lower.contains("mouse")
        || lower.contains("鼠标")
        || lower.contains("superlight")
        || lower.contains("gpw")
        || lower.contains("g502")
        || lower.contains("g304")
        || lower.contains("g305")
        || lower.contains("viper")
        || lower.contains("deathadder")
        || lower.contains("basilisk")
        || lower.contains("orochi")
        || lower.contains("aerox")
        || lower.contains("rival")
        || lower.contains("mx master")
        || lower.contains("mx anywhere")
        || lower.contains("dragonfly")
        || lower.contains("vxe")
        || lower.contains("atk")
        || lower.contains("vgn")
        || lower.contains("vt9")
        || lower.contains("gladius")
        || lower.contains("keris")
        || lower.contains("harpe")
        || lower.contains("chakram")
        || lower.contains("spatha")
        || lower.contains("pugio")
        || lower.contains("impact")
        || lower.contains("strix carry")
        || (is_baseus && ["f01", "f02", "bs-f0"].iter().any(|k| lower.contains(k)))
        || (usage_page == 0x01 && usage == 0x02)
    {
        return BatteryDeviceKind::Mouse;
    }
    if lower.contains("keyboard")
        || lower.contains("键盘")
        || lower.contains("keychron")
        || lower.contains("mx keys")
        || lower.contains("mx mechanical")
        || lower.contains("blackwidow")
        || lower.contains("huntsman")
        || lower.contains("apex")
        || lower.contains("azoth")
        || lower.contains("falchion")
        || lower.contains("claymore")
        || lower.contains("strix scope")
        || lower.contains("strix flare")
        || (is_baseus && ["k01", "k02", "bs-k0"].iter().any(|k| lower.contains(k)))
        || (usage_page == 0x01 && usage == 0x06)
    {
        return BatteryDeviceKind::Keyboard;
    }
    if lower.contains("headset")
        || lower.contains("headphone")
        || lower.contains("earbud")
        || lower.contains("airpods")
        || lower.contains("buds")
        || lower.contains("pods")
        || lower.contains("耳机")
        || lower.contains("sony wh-")
        || lower.contains("sony wf-")
        || lower.contains("bose")
        || lower.contains("arctis")
        || lower.contains("cloud ")
        || lower.contains("barracuda")
        || lower.contains("blackshark")
        || lower.contains("cetra")
        || lower.contains("pelta")
        || lower.contains("strix go")
        || lower.contains("rog delta")
        || lower.contains("rog fusion")
        || lower.contains("audio")
        || ["bowie", "encok", "aequr", "airnora", "airgo"].iter().any(|k| lower.contains(k))
        || (is_baseus
            && [
                "eli", "bass", "storm", "simu", "inspire", "wm0", "ma10", "ma20", "bp1", "e16",
                "e19", "ez10", "m2", "m3", "h1", "d02", "d05", "w04", "w05", "w09",
            ]
            .iter()
            .any(|k| lower.contains(k)))
    {
        return BatteryDeviceKind::Headset;
    }
    if lower.contains("controller")
        || lower.contains("gamepad")
        || lower.contains("dualsense")
        || lower.contains("dualshock")
        || lower.contains("xbox")
        || lower.contains("raikiri")
        || lower.contains("手柄")
        || (usage_page == 0x01 && (usage == 0x04 || usage == 0x05))
    {
        return BatteryDeviceKind::Gamepad;
    }
    BatteryDeviceKind::Generic
}

fn clean_device_name(raw: &str, fallback_kind: BatteryDeviceKind) -> String {
    let mut s = raw.trim().to_string();
    for suffix in [
        " Hands-Free AG Audio",
        " Hands-Free HF Audio",
        " Hands-Free AG",
        " Hands-Free HF",
        " Hands-Free",
        " Avrcp Transport",
        " Stereo",
        " Wireless Receiver",
        " USB Receiver",
        " 2.4G Receiver",
        " Gaming Mouse",
        " Wireless Mouse",
    ] {
        if let Some(stripped) = s.strip_suffix(suffix) {
            if !stripped.trim().is_empty() {
                s = stripped.trim().to_string();
            }
        }
    }
    if s.is_empty() || s.eq_ignore_ascii_case("HID-compliant device") {
        fallback_kind.short_label().to_string()
    } else {
        s
    }
}

#[repr(C)]
#[derive(Default)]
struct SystemPowerStatus {
    ac_line_status: u8,
    battery_flag: u8,
    battery_life_percent: u8,
    system_status_flag: u8,
    battery_life_time: u32,
    battery_full_life_time: u32,
}

fn probe_system_battery() -> Option<BatteryDevice> {
    #[link(name = "kernel32")]
    extern "system" {
        fn GetSystemPowerStatus(lp: *mut SystemPowerStatus) -> i32;
    }
    let mut sps = SystemPowerStatus::default();
    if unsafe { GetSystemPowerStatus(&mut sps) } == 0 {
        return None;
    }
    if (sps.battery_flag & 128) != 0 || sps.battery_life_percent == 255 {
        return None;
    }
    let charging = sps.ac_line_status == 1 || (sps.battery_flag & 8) != 0;
    Some(BatteryDevice {
        id: "sys:laptop".to_string(),
        name: "本机电池".to_string(),
        percent: sps.battery_life_percent.min(100),
        charging,
        kind: BatteryDeviceKind::Laptop,
        transport: BatteryTransport::System,
    })
}

#[repr(C)]
#[derive(Clone, Copy, PartialEq, Eq)]
struct Guid {
    data1: u32,
    data2: u16,
    data3: u16,
    data4: [u8; 8],
}

#[repr(C)]
#[derive(Clone, Copy)]
struct DevPropKey {
    fmtid: Guid,
    pid: u32,
}

#[repr(C)]
struct SpDevInfoData {
    cb_size: u32,
    class_guid: Guid,
    dev_inst: u32,
    reserved: usize,
}

const DIGCF_PRESENT: u32 = 0x0000_0002;
const DIGCF_ALLCLASSES: u32 = 0x0000_0004;
const DIGCF_DEVICEINTERFACE: u32 = 0x0000_0010;
const INVALID_HANDLE_VALUE: isize = -1;

const DEVPKEY_BLUETOOTH_BATTERY: DevPropKey = DevPropKey {
    fmtid: Guid {
        data1: 0x104E_A319,
        data2: 0x6EE2,
        data3: 0x4701,
        data4: [0xBD, 0x47, 0x8D, 0xDB, 0xF4, 0x25, 0xBB, 0xE5],
    },
    pid: 2,
};

const DEVPKEY_DEVICE_FRIENDLYNAME: DevPropKey = DevPropKey {
    fmtid: Guid {
        data1: 0xA45C_254E,
        data2: 0xDF1C,
        data3: 0x4EFD,
        data4: [0x80, 0x20, 0x67, 0xD1, 0x46, 0xA8, 0x50, 0xE0],
    },
    pid: 14,
};

const DEVPKEY_DEVICE_DESC: DevPropKey = DevPropKey {
    fmtid: Guid {
        data1: 0xA45C_254E,
        data2: 0xDF1C,
        data3: 0x4EFD,
        data4: [0x80, 0x20, 0x67, 0xD1, 0x46, 0xA8, 0x50, 0xE0],
    },
    pid: 2,
};

const DEVPKEY_DEVICE_IS_CONNECTED: DevPropKey = DevPropKey {
    fmtid: Guid {
        data1: 0x83DA_6326,
        data2: 0x97A6,
        data3: 0x4088,
        data4: [0x94, 0x53, 0xA1, 0x92, 0x3F, 0x57, 0x3B, 0x29],
    },
    pid: 15,
};

const DEVPKEY_DEVICE_CONTAINER_ID: DevPropKey = DevPropKey {
    fmtid: Guid {
        data1: 0x8C7E_D206,
        data2: 0x3F8A,
        data3: 0x4827,
        data4: [0xB3, 0xAB, 0xAE, 0x9E, 0x1F, 0xAE, 0xFC, 0x6C],
    },
    pid: 2,
};

// DEVPKEY_Bluetooth_DeviceAddress = {2BD67D8B-8BEB-48D5-87E0-6CDA3428040A}, 1 (DEVPROP_TYPE_STRING)
const DEVPKEY_BLUETOOTH_DEVICE_ADDRESS: DevPropKey = DevPropKey {
    fmtid: Guid {
        data1: 0x2BD6_7D8B,
        data2: 0x8BEB,
        data3: 0x48D5,
        data4: [0x87, 0xE0, 0x6C, 0xDA, 0x34, 0x28, 0x04, 0x0A],
    },
    pid: 1,
};

// DEVPKEY_Bluetooth_ClassOfDevice = {2BD67D8B-8BEB-48D5-87E0-6CDA3428040A}, 10 (DEVPROP_TYPE_UINT32)
const DEVPKEY_BLUETOOTH_CLASS_OF_DEVICE: DevPropKey = DevPropKey {
    fmtid: DEVPKEY_BLUETOOTH_DEVICE_ADDRESS.fmtid,
    pid: 10,
};

#[link(name = "setupapi")]
extern "system" {
    fn SetupDiGetClassDevsW(
        class_guid: *const Guid,
        enumerator: *const u16,
        hwnd_parent: *mut c_void,
        flags: u32,
    ) -> isize;
    fn SetupDiEnumDeviceInfo(
        dev_info_set: isize,
        member_index: u32,
        dev_info_data: *mut SpDevInfoData,
    ) -> i32;
    fn SetupDiGetDevicePropertyW(
        dev_info_set: isize,
        dev_info_data: *const SpDevInfoData,
        property_key: *const DevPropKey,
        property_type: *mut u32,
        property_buffer: *mut u8,
        property_buffer_size: u32,
        required_size: *mut u32,
        flags: u32,
    ) -> i32;
    fn SetupDiGetDeviceInstanceIdW(
        dev_info_set: isize,
        dev_info_data: *const SpDevInfoData,
        instance_id: *mut u16,
        instance_id_size: u32,
        required_size: *mut u32,
    ) -> i32;
    fn SetupDiDestroyDeviceInfoList(dev_info_set: isize) -> i32;
    fn SetupDiEnumDeviceInterfaces(
        dev_info_set: isize,
        dev_info_data: *const SpDevInfoData,
        interface_class_guid: *const Guid,
        member_index: u32,
        device_interface_data: *mut SpDeviceInterfaceData,
    ) -> i32;
    fn SetupDiGetDeviceInterfaceDetailW(
        dev_info_set: isize,
        device_interface_data: *const SpDeviceInterfaceData,
        detail_data: *mut u8,
        detail_data_size: u32,
        required_size: *mut u32,
        dev_info_data: *mut SpDevInfoData,
    ) -> i32;
}

fn read_dev_prop_wide<const N: usize>(
    hdev: isize,
    info: &SpDevInfoData,
    key: &DevPropKey,
) -> Option<([u16; N], u32)> {
    let mut prop_type = 0u32;
    let mut buf = [0u16; N];
    let ok = unsafe {
        SetupDiGetDevicePropertyW(
            hdev,
            info,
            key,
            &mut prop_type,
            buf.as_mut_ptr().cast(),
            (buf.len() * 2) as u32,
            std::ptr::null_mut(),
            0,
        )
    };
    (ok != 0).then_some((buf, prop_type))
}

fn read_dev_prop_string(hdev: isize, info: &SpDevInfoData, key: &DevPropKey) -> Option<String> {
    let (buf, _) = read_dev_prop_wide::<256>(hdev, info, key)?;
    let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    let s = String::from_utf16_lossy(&buf[..len]).trim().to_string();
    (!s.is_empty()).then_some(s)
}

fn read_dev_prop_bytes<const N: usize>(
    hdev: isize,
    info: &SpDevInfoData,
    key: &DevPropKey,
) -> Option<[u8; N]> {
    let mut prop_type = 0u32;
    let mut buf = [0u8; N];
    let mut req = 0u32;
    let ok = unsafe {
        SetupDiGetDevicePropertyW(
            hdev,
            info,
            key,
            &mut prop_type,
            buf.as_mut_ptr(),
            N as u32,
            &mut req,
            0,
        )
    };
    (ok != 0 && req >= N as u32).then_some(buf)
}

fn is_valid_bt_container_id(g: &[u8; 16]) -> bool {
    const BASE_CONTAINER_ID: [u8; 16] =
        [0, 0, 0, 0, 0, 0, 0, 0, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF];
    *g != [0u8; 16] && *g != BASE_CONTAINER_ID
}

const DEVPROP_TYPE_UINT32: u32 = 7;
const DEVPROP_TYPE_STRING: u32 = 18;

fn read_bt_cod(hdev: isize, info: &SpDevInfoData) -> Option<u32> {
    let mut prop_type = 0u32;
    let mut buf = [0u8; 4];
    let mut req = 0u32;
    let ok = unsafe {
        SetupDiGetDevicePropertyW(
            hdev,
            info,
            &DEVPKEY_BLUETOOTH_CLASS_OF_DEVICE,
            &mut prop_type,
            buf.as_mut_ptr(),
            4,
            &mut req,
            0,
        )
    };
    (ok != 0 && prop_type == DEVPROP_TYPE_UINT32 && req >= 4).then(|| u32::from_le_bytes(buf))
}

fn infer_kind_from_bt_cod(cod: u32) -> BatteryDeviceKind {
    let major = (cod >> 8) & 0x1F;
    let minor = (cod >> 2) & 0x3F;
    match major {
        0x04 => match minor {
            0x01 | 0x02 | 0x04 | 0x05 | 0x06 | 0x07 | 0x08 | 0x0A => BatteryDeviceKind::Headset,
            _ => BatteryDeviceKind::Generic,
        },
        0x05 => {
            if matches!(minor & 0x0F, 0x01 | 0x02) {
                BatteryDeviceKind::Gamepad
            } else if (cod & 0x80) != 0 && (cod & 0x40) == 0 {
                BatteryDeviceKind::Mouse
            } else if (cod & 0x40) != 0 {
                BatteryDeviceKind::Keyboard
            } else {
                BatteryDeviceKind::Generic
            }
        }
        _ => BatteryDeviceKind::Generic,
    }
}

fn ascii_contains_ignore_case_utf16(wide: &[u16], needle: &[u8]) -> bool {
    let len = wide.iter().position(|&c| c == 0).unwrap_or(wide.len());
    let s = &wide[..len];
    if needle.is_empty() || s.len() < needle.len() {
        return false;
    }
    s.windows(needle.len()).any(|w| {
        w.iter()
            .zip(needle.iter())
            .all(|(&wc, &nb)| wc <= 0x7F && (wc as u8).to_ascii_lowercase() == nb)
    })
}

fn is_bt_hfp_instance_id_utf16(wide: &[u16]) -> bool {
    ascii_contains_ignore_case_utf16(wide, b"{0000111e-")
        || ascii_contains_ignore_case_utf16(wide, b"{00001108-")
}

fn is_bluetooth_hid_path_utf16(wide: &[u16]) -> bool {
    ascii_contains_ignore_case_utf16(wide, b"{00001812-")
        || ascii_contains_ignore_case_utf16(wide, b"bthenum")
        || ascii_contains_ignore_case_utf16(wide, b"bthle")
}

fn is_generic_bt_service_name(name: &str) -> bool {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return true;
    }
    let lower = trimmed.to_ascii_lowercase();
    [
        "battery service",
        "generic attribute",
        "generic access",
        "bluetooth low energy gatt",
        "bluetooth hands-free",
        "microsoft bluetooth",
        "bluetooth device",
        "hid-compliant",
    ]
    .iter()
    .any(|kw| lower.contains(kw))
        || ["电池服务", "電池服務", "蓝牙低功耗", "藍牙低功耗", "蓝牙设备", "藍牙裝置", "符合 hid"]
            .iter()
            .any(|kw| trimmed.contains(kw))
}

fn resolve_bt_device_name_and_kind(
    raw_name: Option<&str>,
    fallback_name: Option<&str>,
    cod: Option<u32>,
    is_hfp_node: bool,
) -> (String, BatteryDeviceKind) {
    let chosen_raw = raw_name
        .filter(|s| !is_generic_bt_service_name(s))
        .or_else(|| fallback_name.filter(|s| !is_generic_bt_service_name(s)))
        .or(raw_name)
        .unwrap_or("蓝牙设备");
    let mut kind = infer_device_kind(chosen_raw, 0, 0);
    if kind == BatteryDeviceKind::Generic {
        if let Some(c) = cod {
            kind = infer_kind_from_bt_cod(c);
        }
    }
    if kind == BatteryDeviceKind::Generic && is_hfp_node {
        kind = BatteryDeviceKind::Headset;
    }
    let name = clean_device_name(chosen_raw, kind);
    (name, kind)
}

fn is_bt_class_guid(g: &Guid) -> bool {
    // 标准蓝牙类别：{E0CBF06C-CD8B-4647-BB8A-263B43F0F974}
    const BT_CLASS: Guid = Guid {
        data1: 0xE0CB_F06C,
        data2: 0xCD8B,
        data3: 0x4647,
        data4: [0xBB, 0x8A, 0x26, 0x3B, 0x43, 0xF0, 0xF9, 0x74],
    };
    // 蓝牙 LE 设备类别：{781AEE18-7733-4CE4-ADD0-91F41C67B592}
    const BT_LE_CLASS: Guid = Guid {
        data1: 0x781A_EE18,
        data2: 0x7733,
        data3: 0x4CE4,
        data4: [0xAD, 0xD0, 0x91, 0xF4, 0x1C, 0x67, 0xB5, 0x92],
    };
    *g == BT_CLASS || *g == BT_LE_CLASS
}

fn is_bt_instance_id_utf16(wide: &[u16]) -> bool {
    let len = wide.iter().position(|&c| c == 0).unwrap_or(wide.len());
    let s = &wide[..len];
    let has_prefix = |pfx: &[u8]| {
        s.len() >= pfx.len()
            && pfx
                .iter()
                .zip(s.iter())
                .all(|(&p, &wc)| wc <= 0x7F && (wc as u8).to_ascii_uppercase() == p)
    };
    has_prefix(b"BTHENUM\\")
        || has_prefix(b"BTHLE\\")
        || has_prefix(b"BTHLEDEVICE\\")
        || has_prefix(b"BTH\\")
}

fn read_bt_instance_id(hdev: isize, info: &SpDevInfoData) -> Option<[u16; 256]> {
    let mut buf = [0u16; 256];
    let ok = unsafe {
        SetupDiGetDeviceInstanceIdW(
            hdev,
            info,
            buf.as_mut_ptr(),
            buf.len() as u32,
            std::ptr::null_mut(),
        )
    };
    (ok != 0).then_some(buf)
}

fn parse_bt_mac_utf16(wide: &[u16]) -> Option<[u8; 12]> {
    let mut out = [0u8; 12];
    let mut len = 0usize;
    let mut any_nonzero = false;
    for &wc in wide {
        if wc == 0 {
            break;
        }
        if wc > 0x7F {
            return None;
        }
        let b = wc as u8;
        if b.is_ascii_hexdigit() {
            if len >= 12 {
                return None;
            }
            let lc = b.to_ascii_lowercase();
            if lc != b'0' {
                any_nonzero = true;
            }
            out[len] = lc;
            len += 1;
        } else if matches!(b, b':' | b'-' | b' ' | b'\t') {
            continue;
        } else {
            return None;
        }
    }
    (len == 12 && any_nonzero).then_some(out)
}

fn read_bt_mac_key(hdev: isize, info: &SpDevInfoData) -> Option<[u8; 12]> {
    let (buf, prop_type) = read_dev_prop_wide::<32>(hdev, info, &DEVPKEY_BLUETOOTH_DEVICE_ADDRESS)?;
    if prop_type != DEVPROP_TYPE_STRING {
        return None;
    }
    parse_bt_mac_utf16(&buf)
}

/// 判断蓝牙电量候选节点是否在线：
/// Windows 下 HFP 电量节点（Hands-Free AG/HF）在耳机或手机已连接时自身常回报
/// DEVPKEY_Device_IsConnected=false，而同 ContainerId 或同 MAC 的主蓝牙节点／音频端点为 true；
/// 仅当节点自身与同容器／同 MAC 全数未连接时，才视为离线历史电量缓存并过滤。
fn resolve_bluetooth_online(
    is_conn: Option<bool>,
    cid_online: Option<bool>,
    mac_online: Option<bool>,
) -> bool {
    let s = [is_conn, cid_online, mac_online];
    s.contains(&Some(true)) || !s.contains(&Some(false))
}

macro_rules! win_drop_guard {
    ($name:ident($ty:ty), $valid:expr, $free:ident) => {
        struct $name($ty);
        impl Drop for $name {
            fn drop(&mut self) {
                if ($valid)(self.0) { unsafe { let _ = $free(self.0); } }
            }
        }
    };
}

win_drop_guard!(SetupDiInfoSet(isize), |h| h != 0 && h != INVALID_HANDLE_VALUE, SetupDiDestroyDeviceInfoList);

fn probe_bluetooth_batteries() -> Vec<BatteryDevice> {
    let mut out = Vec::new();
    let hdev = unsafe {
        SetupDiGetClassDevsW(
            std::ptr::null(),
            std::ptr::null(),
            std::ptr::null_mut(),
            DIGCF_PRESENT | DIGCF_ALLCLASSES,
        )
    };
    if hdev == INVALID_HANDLE_VALUE || hdev == 0 {
        return out;
    }
    let hdev = SetupDiInfoSet(hdev);

    let mut candidates = Vec::new();
    let mut cid_connected: HashMap<[u8; 16], bool> = HashMap::new();
    let mut mac_connected: HashMap<[u8; 12], bool> = HashMap::new();
    let mut cid_name: HashMap<[u8; 16], String> = HashMap::new();
    let mut mac_name: HashMap<[u8; 12], String> = HashMap::new();
    let mut cid_cod: HashMap<[u8; 16], u32> = HashMap::new();
    let mut mac_cod: HashMap<[u8; 12], u32> = HashMap::new();

    let mut idx = 0u32;
    loop {
        let mut info = SpDevInfoData {
            cb_size: std::mem::size_of::<SpDevInfoData>() as u32,
            class_guid: Guid { data1: 0, data2: 0, data3: 0, data4: [0; 8] },
            dev_inst: 0,
            reserved: 0,
        };
        if unsafe { SetupDiEnumDeviceInfo(hdev.0, idx, &mut info) } == 0 {
            break;
        }
        idx += 1;

        // 仅纳管蓝牙类别或 BTHENUM/BTHLE/BTH 实例节点，避免 USB 有线同容器污染并减少非蓝牙 SetupAPI 查询。
        let mut inst_wide = None;
        if !is_bt_class_guid(&info.class_guid) {
            let Some(w) = read_bt_instance_id(hdev.0, &info).filter(|w| is_bt_instance_id_utf16(w)) else {
                continue;
            };
            inst_wide = Some(w);
        }

        let is_conn = read_dev_prop_bytes::<1>(hdev.0, &info, &DEVPKEY_DEVICE_IS_CONNECTED).map(|b| b[0] != 0);
        let cid = read_dev_prop_bytes::<16>(hdev.0, &info, &DEVPKEY_DEVICE_CONTAINER_ID)
            .filter(is_valid_bt_container_id);
        let mac = read_bt_mac_key(hdev.0, &info);
        if let Some(conn) = is_conn {
            if let Some(g) = cid {
                cid_connected.entry(g).and_modify(|v| *v |= conn).or_insert(conn);
            }
            if let Some(m) = mac {
                mac_connected.entry(m).and_modify(|v| *v |= conn).or_insert(conn);
            }
        }
        let cod = read_bt_cod(hdev.0, &info).filter(|&c| c != 0);
        if let Some(c) = cod {
            if let Some(g) = cid {
                cid_cod.entry(g).or_insert(c);
            }
            if let Some(m) = mac {
                mac_cod.entry(m).or_insert(c);
            }
        }
        let friendly = read_dev_prop_string(hdev.0, &info, &DEVPKEY_DEVICE_FRIENDLYNAME);
        if let Some(ref name) = friendly {
            if !is_generic_bt_service_name(name) {
                if let Some(g) = cid {
                    cid_name.entry(g).or_insert_with(|| name.clone());
                }
                if let Some(m) = mac {
                    mac_name.entry(m).or_insert_with(|| name.clone());
                }
            }
        }

        if let Some([batt]) = read_dev_prop_bytes::<1>(hdev.0, &info, &DEVPKEY_BLUETOOTH_BATTERY) {
            if batt <= 100 {
                let raw_name = friendly
                    .or_else(|| read_dev_prop_string(hdev.0, &info, &DEVPKEY_DEVICE_DESC));
                let is_hfp = inst_wide
                    .or_else(|| read_bt_instance_id(hdev.0, &info))
                    .is_some_and(|w| is_bt_hfp_instance_id_utf16(&w));
                candidates.push((info.dev_inst, raw_name, batt, is_conn, cid, mac, cod, is_hfp));
            }
        }
    }
    drop(hdev);

    // 优先处理明确在线的电量节点，避免同设备的过期离线节点抢占 seen_names。
    candidates.sort_by_key(|c| c.3 != Some(true));

    for (dev_inst, raw_name, batt, is_conn, cid, mac, cod, is_hfp) in candidates {
        let cid_online = cid.and_then(|g| cid_connected.get(&g).copied());
        let mac_online = mac.and_then(|m| mac_connected.get(&m).copied());
        if !resolve_bluetooth_online(is_conn, cid_online, mac_online) {
            continue;
        }
        let fallback_name = cid
            .and_then(|g| cid_name.get(&g))
            .or_else(|| mac.and_then(|m| mac_name.get(&m)))
            .map(String::as_str);
        let eff_cod = cod
            .or_else(|| cid.and_then(|g| cid_cod.get(&g).copied()))
            .or_else(|| mac.and_then(|m| mac_cod.get(&m).copied()));
        let (name, kind) =
            resolve_bt_device_name_and_kind(raw_name.as_deref(), fallback_name, eff_cod, is_hfp);
        out.push(BatteryDevice {
            id: format!("bt:{}:{}", dev_inst, normalize_name(&name)),
            name,
            percent: batt,
            charging: false,
            kind,
            transport: BatteryTransport::Bluetooth,
        });
    }
    out
}

#[repr(C)]
struct SpDeviceInterfaceData {
    cb_size: u32,
    interface_class_guid: Guid,
    flags: u32,
    reserved: usize,
}

#[repr(C)]
#[derive(Default)]
struct HiddAttributes {
    size: u32,
    vendor_id: u16,
    product_id: u16,
    version_number: u16,
}

#[repr(C)]
#[derive(Default)]
struct HidpCaps {
    usage: u16,
    usage_page: u16,
    input_report_byte_length: u16,
    output_report_byte_length: u16,
    feature_report_byte_length: u16,
    reserved: [u16; 17],
    number_link_collection_nodes: u16,
    number_input_button_caps: u16,
    number_input_value_caps: u16,
    number_input_data_indices: u16,
    number_output_button_caps: u16,
    number_output_value_caps: u16,
    number_output_data_indices: u16,
    number_feature_button_caps: u16,
    number_feature_value_caps: u16,
    number_feature_data_indices: u16,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct HidpValueCaps {
    usage_page: u16,
    report_id: u8,
    is_alias: u8,
    bit_field: u16,
    link_collection: u16,
    link_usage: u16,
    link_usage_page: u16,
    is_range: u8,
    is_string_range: u8,
    is_designator_range: u8,
    is_absolute: u8,
    has_null: u8,
    reserved: u8,
    bit_size: u16,
    report_count: u16,
    reserved2: [u16; 5],
    units_exp: u32,
    units: u32,
    logical_min: i32,
    logical_max: i32,
    physical_min: i32,
    physical_max: i32,
    usage_min: u16,
    usage_max: u16,
    string_min: u16,
    string_max: u16,
    designator_min: u16,
    designator_max: u16,
    data_index_min: u16,
    data_index_max: u16,
}

impl Default for HidpValueCaps {
    fn default() -> Self {
        unsafe { std::mem::zeroed() }
    }
}

#[repr(C)]
#[derive(Default)]
struct Overlapped {
    internal: usize,
    internal_high: usize,
    offset: u32,
    offset_high: u32,
    h_event: isize,
}

const GENERIC_READ: u32 = 0x8000_0000;
const GENERIC_WRITE: u32 = 0x4000_0000;
const FILE_SHARE_READ: u32 = 0x0000_0001;
const FILE_SHARE_WRITE: u32 = 0x0000_0002;
const OPEN_EXISTING: u32 = 3;
const FILE_FLAG_OVERLAPPED: u32 = 0x4000_0000;
const ERROR_IO_PENDING: u32 = 997;
const ERROR_IO_INCOMPLETE: u32 = 996;
const WAIT_OBJECT_0: u32 = 0;
const WAIT_TIMEOUT: u32 = 258;
const HID_CANCEL_WAIT_MS: u32 = 200;
const HIDP_REPORT_OUTPUT: i32 = 1;
const HIDP_REPORT_FEATURE: i32 = 2;
const HIDP_STATUS_SUCCESS: i32 = 0x0011_0000;

#[link(name = "hid")]
extern "system" {
    fn HidD_GetHidGuid(hid_guid: *mut Guid);
    fn HidD_GetAttributes(hid_dev: isize, attrs: *mut HiddAttributes) -> u8;
    fn HidD_GetProductString(hid_dev: isize, buf: *mut c_void, buf_len: u32) -> u8;
    fn HidD_GetPreparsedData(hid_dev: isize, preparsed: *mut *mut c_void) -> u8;
    fn HidD_FreePreparsedData(preparsed: *mut c_void) -> u8;
    fn HidD_GetFeature(hid_dev: isize, report_buf: *mut u8, report_len: u32) -> u8;
    fn HidD_SetFeature(hid_dev: isize, report_buf: *const u8, report_len: u32) -> u8;
    fn HidP_GetCaps(preparsed: *mut c_void, caps: *mut HidpCaps) -> i32;
    fn HidP_GetValueCaps(
        report_type: i32,
        value_caps: *mut HidpValueCaps,
        value_caps_len: *mut u16,
        preparsed: *mut c_void,
    ) -> i32;
    fn HidP_GetUsageValue(
        report_type: i32,
        usage_page: u16,
        link_collection: u16,
        usage: u16,
        usage_value: *mut u32,
        preparsed: *mut c_void,
        report: *mut u8,
        report_len: u32,
    ) -> i32;
}

#[link(name = "kernel32")]
extern "system" {
    fn CreateFileW(
        name: *const u16,
        desired_access: u32,
        share_mode: u32,
        sec_attrs: *mut c_void,
        creation: u32,
        flags: u32,
        template: isize,
    ) -> isize;
    fn CloseHandle(h: isize) -> i32;
    fn ReadFile(
        h: isize,
        buf: *mut u8,
        n_bytes: u32,
        bytes_read: *mut u32,
        overlapped: *mut Overlapped,
    ) -> i32;
    fn WriteFile(
        h: isize,
        buf: *const u8,
        n_bytes: u32,
        bytes_written: *mut u32,
        overlapped: *mut Overlapped,
    ) -> i32;
    fn CreateEventW(
        sec_attrs: *mut c_void,
        manual_reset: i32,
        initial_state: i32,
        name: *const u16,
    ) -> isize;
    fn ResetEvent(h: isize) -> i32;
    fn WaitForSingleObject(h: isize, ms: u32) -> u32;
    fn GetOverlappedResult(
        h: isize,
        overlapped: *mut Overlapped,
        bytes_transferred: *mut u32,
        wait: i32,
    ) -> i32;
    fn GetOverlappedResultEx(
        h: isize,
        overlapped: *mut Overlapped,
        bytes_transferred: *mut u32,
        wait_ms: u32,
        alertable: i32,
    ) -> i32;
    fn CancelIoEx(h: isize, overlapped: *mut Overlapped) -> i32;
    fn GetLastError() -> u32;
}

win_drop_guard!(HidHandle(isize), |h| h != 0 && h != INVALID_HANDLE_VALUE, CloseHandle);
win_drop_guard!(HidPreparsedData(*mut c_void), |p: *mut c_void| !p.is_null(), HidD_FreePreparsedData);

fn open_hid(path_wide: &[u16], rw: bool) -> Option<HidHandle> {
    let access = if rw { GENERIC_READ | GENERIC_WRITE } else { 0 };
    let h = unsafe {
        CreateFileW(path_wide.as_ptr(), access, FILE_SHARE_READ | FILE_SHARE_WRITE, std::ptr::null_mut(), OPEN_EXISTING, FILE_FLAG_OVERLAPPED, 0)
    };
    (h != INVALID_HANDLE_VALUE && h != 0).then_some(HidHandle(h))
}

struct HidIoCtx { handle: isize, evt: isize, poisoned: bool }

impl HidIoCtx {
    fn new(handle: isize, evt: isize) -> Self { Self { handle, evt, poisoned: false } }
    fn is_usable(&self) -> bool { !self.poisoned && self.handle != 0 && self.evt != 0 }
}

struct PendingHidIo {
    ov: Overlapped,
    buf: Box<[u8]>,
}

enum HidIoOp<'a> {
    Read(&'a mut [u8]),
    Write(&'a [u8]),
}

fn hid_overlapped_io(
    io: &mut HidIoCtx,
    op: HidIoOp<'_>,
    timeout_ms: u32,
) -> Option<usize> {
    if !io.is_usable() || unsafe { ResetEvent(io.evt) } == 0 {
        return None;
    }
    let buf: Box<[u8]> = match &op {
        HidIoOp::Read(dst) => vec![0u8; dst.len()].into_boxed_slice(),
        HidIoOp::Write(src) => src.to_vec().into_boxed_slice(),
    };
    // 将 Overlapped 与缓冲区托管到堆上，防止超时无法取消时驱动回写已释放栈帧导致 UAF。
    let mut pending = Box::new(PendingHidIo {
        ov: Overlapped {
            h_event: io.evt,
            ..Default::default()
        },
        buf,
    });
    let mut transferred = 0u32;
    let ok = match op {
        HidIoOp::Read(_) => unsafe {
            ReadFile(
                io.handle,
                pending.buf.as_mut_ptr(),
                pending.buf.len() as u32,
                &mut transferred,
                &mut pending.ov,
            )
        },
        HidIoOp::Write(_) => unsafe {
            WriteFile(
                io.handle,
                pending.buf.as_ptr(),
                pending.buf.len() as u32,
                &mut transferred,
                &mut pending.ov,
            )
        },
    };
    if ok != 0 {
        // 同步完成分支同样经由 GetOverlappedResult 确认字节数，必要时回退 internal_high。
        let got = unsafe {
            GetOverlappedResult(io.handle, &mut pending.ov, &mut transferred, 0)
        };
        if (got == 0 || transferred == 0) && pending.ov.internal_high != 0 {
            transferred = pending.ov.internal_high as u32;
        }
    } else {
        if unsafe { GetLastError() } != ERROR_IO_PENDING {
            return None;
        }
        if unsafe { WaitForSingleObject(io.evt, timeout_ms) } != WAIT_OBJECT_0 {
            unsafe {
                let _ = CancelIoEx(io.handle, &mut pending.ov);
                // 取消后限时等待 200ms：正常完成则回收 Box；极端坏驱动卡死则先关句柄并泄漏小 Box 防 UAF 且绝不锁死 in_flight。
                let res = GetOverlappedResultEx(
                    io.handle,
                    &mut pending.ov,
                    &mut transferred,
                    HID_CANCEL_WAIT_MS,
                    0,
                );
                if res == 0 {
                    let err = GetLastError();
                    if err == WAIT_TIMEOUT || err == ERROR_IO_INCOMPLETE {
                        let _ = CloseHandle(io.handle);
                        io.poisoned = true;
                        std::mem::forget(pending);
                    }
                }
            }
            return None;
        }
        if unsafe { GetOverlappedResult(io.handle, &mut pending.ov, &mut transferred, 0) } == 0 {
            return None;
        }
    }
    if let HidIoOp::Read(dst) = op {
        let n = (transferred as usize).min(dst.len());
        dst[..n].copy_from_slice(&pending.buf[..n]);
        Some(n)
    } else {
        Some(transferred as usize)
    }
}

fn hid_read_only(io: &mut HidIoCtx, in_buf: &mut [u8], timeout_ms: u32) -> Option<usize> {
    hid_overlapped_io(io, HidIoOp::Read(in_buf), timeout_ms)
}

fn hid_write_read(
    io: &mut HidIoCtx,
    out_report: &[u8],
    in_buf: &mut [u8],
    timeout_ms: u32,
) -> Option<usize> {
    hid_overlapped_io(io, HidIoOp::Write(out_report), timeout_ms)?;
    hid_overlapped_io(io, HidIoOp::Read(in_buf), timeout_ms)
}

fn hid_read_product_name(handle: isize) -> String {
    let mut buf = [0u16; 128];
    if unsafe { HidD_GetProductString(handle, buf.as_mut_ptr().cast(), (buf.len() * 2) as u32) } != 0
    {
        let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        let s = String::from_utf16_lossy(&buf[..len]).trim().to_string();
        if !s.is_empty() {
            return s;
        }
    }
    String::new()
}

fn probe_all_hid_batteries() -> Vec<BatteryDevice> {
    let mut out = Vec::new();
    let mut seen_keys: HashSet<String> = HashSet::new();

    let mut hid_guid = Guid {
        data1: 0,
        data2: 0,
        data3: 0,
        data4: [0; 8],
    };
    unsafe { HidD_GetHidGuid(&mut hid_guid) };

    let hdev = unsafe {
        SetupDiGetClassDevsW(
            &hid_guid,
            std::ptr::null(),
            std::ptr::null_mut(),
            DIGCF_PRESENT | DIGCF_DEVICEINTERFACE,
        )
    };
    if hdev == INVALID_HANDLE_VALUE || hdev == 0 {
        return out;
    }
    let hdev = SetupDiInfoSet(hdev);

    let cb_size: u32 = if std::mem::size_of::<usize>() == 8 { 8 } else { 6 };
    let mut detail_buf: Vec<u8> = Vec::new();
    let mut path_wide: Vec<u16> = Vec::new();
    // 整个枚举周期复用单个内核 Event，避免单次探测频繁 CreateEventW / CloseHandle。
    let mut shared_evt: Option<HidHandle> = None;

    let mut idx = 0u32;
    loop {
        let mut if_data = SpDeviceInterfaceData {
            cb_size: std::mem::size_of::<SpDeviceInterfaceData>() as u32,
            interface_class_guid: hid_guid,
            flags: 0,
            reserved: 0,
        };
        if unsafe {
            SetupDiEnumDeviceInterfaces(hdev.0, std::ptr::null(), &hid_guid, idx, &mut if_data)
        } == 0
        {
            break;
        }
        idx += 1;

        let mut req_size = 0u32;
        unsafe {
            let _ = SetupDiGetDeviceInterfaceDetailW(
                hdev.0,
                &if_data,
                std::ptr::null_mut(),
                0,
                &mut req_size,
                std::ptr::null_mut(),
            );
        }
        if req_size < 8 || req_size > 4096 {
            continue;
        }
        detail_buf.clear();
        detail_buf.resize(req_size as usize, 0);
        detail_buf[0..4].copy_from_slice(&cb_size.to_le_bytes());
        if unsafe {
            SetupDiGetDeviceInterfaceDetailW(
                hdev.0,
                &if_data,
                detail_buf.as_mut_ptr(),
                req_size,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            )
        } == 0
        {
            continue;
        }
        path_wide.clear();
        path_wide.extend(
            detail_buf[4..]
                .chunks_exact(2)
                .map(|c| u16::from_le_bytes([c[0], c[1]])),
        );
        if path_wide.is_empty() {
            continue;
        }
        if path_wide.last().copied() != Some(0) {
            path_wide.push(0);
        }

        let (dev, has_rw) = match open_hid(&path_wide, true) {
            Some(h) => (h, true),
            None => match open_hid(&path_wide, false) {
                Some(h) => (h, false),
                None => continue,
            },
        };

        let mut attrs = HiddAttributes {
            size: std::mem::size_of::<HiddAttributes>() as u32,
            ..Default::default()
        };
        if unsafe { HidD_GetAttributes(dev.0, &mut attrs) } == 0 {
            continue;
        }

        let mut preparsed_ptr: *mut c_void = std::ptr::null_mut();
        if unsafe { HidD_GetPreparsedData(dev.0, &mut preparsed_ptr) } == 0
            || preparsed_ptr.is_null()
        {
            continue;
        }
        let preparsed = HidPreparsedData(preparsed_ptr);
        let mut caps = HidpCaps::default();
        let caps_ok = unsafe { HidP_GetCaps(preparsed.0, &mut caps) } == HIDP_STATUS_SUCCESS;

        let raw_name = hid_read_product_name(dev.0);
        let vid = attrs.vendor_id;
        let pid = attrs.product_id;
        let is_bt_hid = is_bluetooth_hid_path_utf16(&path_wide);

        if caps_ok {
            if let Some((pct, chg)) = probe_standard_hid_battery(dev.0, preparsed.0, &caps) {
                let kind = infer_device_kind(&raw_name, caps.usage_page, caps.usage);
                let name = clean_device_name(&raw_name, kind);
                let key = format!("hid:{:04x}:{:04x}:{}", vid, pid, normalize_name(&name));
                if seen_keys.insert(key.clone()) {
                    out.push(BatteryDevice {
                        id: key,
                        name,
                        percent: pct,
                        charging: chg,
                        kind,
                        transport: if is_bt_hid {
                            BatteryTransport::Bluetooth
                        } else {
                            BatteryTransport::Wireless24G
                        },
                    });
                }
            } else {
                let evt_h = match shared_evt.as_ref() {
                    Some(h) => h.0,
                    None => {
                        let e = unsafe { CreateEventW(std::ptr::null_mut(), 1, 0, std::ptr::null()) };
                        if e != 0 {
                            shared_evt = Some(HidHandle(e));
                        }
                        e
                    }
                };
                let mut io = HidIoCtx::new(dev.0, evt_h);
                let vendor_results = match vid {
                    0x1532 => probe_razer_hyperspeed(dev.0, &caps, &raw_name, pid),
                    0x5253 | 0x3837 | 0x41E4 => {
                        probe_mchose_realtek_hid(&mut io, has_rw, &caps, &raw_name, vid, pid)
                    }
                    0x046D | 0x1038 | 0x0B05 | 0x1B1C | 0x24AE | 0x054C if !has_rw => Vec::new(),
                    0x046D => probe_logitech_hidpp(&mut io, &caps, &raw_name, pid),
                    0x1038 => probe_steelseries_hid(&mut io, &caps, &raw_name, pid),
                    0x0B05 => probe_asus_rog_hid(&mut io, preparsed.0, &caps, &raw_name, pid),
                    0x1B1C => probe_corsair_hid(&mut io, &caps, &raw_name, pid),
                    0x24AE => probe_rapoo_hid(&mut io, &caps, &raw_name, pid),
                    0x054C => probe_sony_dualsense_hid(&mut io, &caps, &raw_name, pid),
                    // 炬芯 Actions 芯片（如部分倍思 2.4G 接收器）禁止私有盲探，避免误触发 ADFU 引导模式。
                    0x10D6 => Vec::new(),
                    0x373B | 0x3554 | 0x248A | 0x3710 | 0x1D57 | 0x093A | 0x25A7 | 0x3151
                    | 0x3434 | 0x3537 | 0x2F68 | 0x1EA7 | 0x320F | 0x361D | 0x372E | 0x19F5
                    | 0x260D | 0x3540 => {
                        let mut r = if has_rw {
                            probe_compx_nordic_hid(&mut io, &caps, &raw_name, vid, pid)
                        } else {
                            Vec::new()
                        };
                        if r.is_empty() && io.is_usable() {
                            r = probe_mchose_realtek_hid(&mut io, has_rw, &caps, &raw_name, vid, pid);
                        }
                        r
                    }
                    _ if is_bt_hid => Vec::new(),
                    _ => {
                        let mut r =
                            probe_mchose_realtek_hid(&mut io, has_rw, &caps, &raw_name, vid, pid);
                        if r.is_empty() && has_rw && io.is_usable() {
                            r = probe_compx_nordic_hid(&mut io, &caps, &raw_name, vid, pid);
                        }
                        r
                    }
                };
                if io.poisoned {
                    // 失控 IRP 可能在未来置位旧事件，隔离泄漏旧句柄避免后续设备收到幽灵信号。
                    if let Some(old_evt) = shared_evt.take() {
                        std::mem::forget(old_evt);
                    }
                    // 句柄已在超时隔离分支关闭，避免 HidHandle::drop 重复 CloseHandle。
                    std::mem::forget(dev);
                }
                for item in vendor_results {
                    if seen_keys.insert(item.id.clone()) {
                        out.push(item);
                    }
                }
            }
        }
    }

    out
}

fn probe_standard_hid_battery(
    handle: isize,
    preparsed: *mut c_void,
    caps: &HidpCaps,
) -> Option<(u8, bool)> {
    if caps.number_feature_value_caps == 0 || caps.feature_report_byte_length < 2 {
        return None;
    }
    let mut count = caps.number_feature_value_caps;
    let mut vcaps = vec![HidpValueCaps::default(); count as usize];
    if unsafe { HidP_GetValueCaps(HIDP_REPORT_FEATURE, vcaps.as_mut_ptr(), &mut count, preparsed) }
        != HIDP_STATUS_SUCCESS
    {
        return None;
    }
    for vc in vcaps.iter().take(count as usize) {
        let usage = vc.usage_min;
        let is_batt = (vc.usage_page == 0x0006 && usage == 0x0020)
            || ((vc.usage_page == 0x0084 || vc.usage_page == 0x0085)
                && (usage == 0x0066 || usage == 0x0065));
        if !is_batt {
            continue;
        }
        let mut buf = vec![0u8; caps.feature_report_byte_length as usize];
        buf[0] = vc.report_id;
        if unsafe { HidD_GetFeature(handle, buf.as_mut_ptr(), buf.len() as u32) } == 0 {
            continue;
        }
        let mut raw_val = 0u32;
        if unsafe {
            HidP_GetUsageValue(
                HIDP_REPORT_FEATURE,
                vc.usage_page,
                vc.link_collection,
                usage,
                &mut raw_val,
                preparsed,
                buf.as_mut_ptr(),
                buf.len() as u32,
            )
        } != HIDP_STATUS_SUCCESS
        {
            continue;
        }
        let lo = vc.logical_min.max(0) as u32;
        let hi = vc.logical_max.max(100) as u32;
        if hi > lo {
            let pct = ((raw_val.saturating_sub(lo) as f32 / (hi - lo) as f32) * 100.0)
                .round()
                .clamp(0.0, 100.0) as u8;
            return Some((pct, false));
        }
    }
    None
}

fn probe_logitech_hidpp(
    io: &mut HidIoCtx,
    caps: &HidpCaps,
    raw_name: &str,
    pid: u16,
) -> Vec<BatteryDevice> {
    if caps.usage_page != 0xFF00 {
        return Vec::new();
    }
    let long_len = caps.output_report_byte_length as usize;
    let in_len = caps.input_report_byte_length as usize;
    if long_len < 7 || in_len < 7 {
        return Vec::new();
    }
    let use_long = long_len >= 20 && in_len >= 20;
    let report_id: u8 = if use_long { 0x11 } else { 0x10 };
    let msg_len = if use_long { 20 } else { 7 };

    let mut results = Vec::new();
    let dev_indices: &[u8] = &[0xFF, 1, 2, 3, 4, 5, 6];
    for &dev_idx in dev_indices {
        for &feat_id in &[0x1004u16, 0x1000u16, 0x1001u16] {
            let mut req = vec![0u8; long_len];
            req[0] = report_id;
            req[1] = dev_idx;
            req[2] = 0x00; // Root feature
            req[3] = 0x0A; // func 0, sw_id 0xA
            req[4] = (feat_id >> 8) as u8;
            req[5] = (feat_id & 0xFF) as u8;
            let mut resp = vec![0u8; in_len];
            let Some(n) = hid_write_read(io, &req[..msg_len.min(long_len)], &mut resp, HID_IO_TIMEOUT_MS) else {
                if !io.is_usable() {
                    return results;
                }
                break; // Device index silent / not connected
            };
            if n < 7 || resp[1] != dev_idx || resp[2] == 0x8F || resp[4] == 0 {
                continue;
            }
            let feat_idx = resp[4];

            let mut breq = vec![0u8; long_len];
            breq[0] = report_id;
            breq[1] = dev_idx;
            breq[2] = feat_idx;
            breq[3] = if feat_id == 0x1004 { 0x1A } else { 0x0A };
            let mut bresp = vec![0u8; in_len];
            let Some(bn) = hid_write_read(io, &breq[..msg_len.min(long_len)], &mut bresp, HID_IO_TIMEOUT_MS) else {
                if !io.is_usable() {
                    return results;
                }
                break;
            };
            if bn < 7 || bresp[1] != dev_idx || bresp[2] != feat_idx {
                continue;
            }
            let parsed = match feat_id {
                0x1004 => {
                    let pct = bresp[4].min(100);
                    let status = bresp[6];
                    let chg = matches!(status, 1 | 2 | 3);
                    Some((pct, chg))
                }
                0x1000 => {
                    let pct = bresp[4].min(100);
                    let status = bresp[6];
                    let chg = matches!(status, 1 | 2 | 3);
                    Some((pct, chg))
                }
                0x1001 => {
                    let mv = u16::from_be_bytes([bresp[4], bresp[5]]);
                    let chg = (bresp[6] & 0x80) != 0;
                    Some((lipo_mv_to_percent(mv), chg))
                }
                _ => None,
            };
            if let Some((pct, chg)) = parsed {
                let kind = infer_device_kind(raw_name, caps.usage_page, caps.usage);
                let mut name = clean_device_name(raw_name, kind);
                if name.eq_ignore_ascii_case("Logitech") || name == kind.short_label() {
                    name = if crate::i18n::is_english() {
                        format!("Logitech #{dev_idx}")
                    } else {
                        format!("罗技设备 #{dev_idx}")
                    };
                }
                results.push(BatteryDevice {
                    id: format!("logi:{:04x}:{}", pid, dev_idx),
                    name,
                    percent: pct,
                    charging: chg,
                    kind,
                    transport: BatteryTransport::Wireless24G,
                });
                break;
            }
        }
        if dev_idx == 0xFF && !results.is_empty() {
            break;
        }
    }
    results
}

fn probe_razer_hyperspeed(
    handle: isize,
    caps: &HidpCaps,
    raw_name: &str,
    pid: u16,
) -> Vec<BatteryDevice> {
    if caps.feature_report_byte_length < 91 {
        return Vec::new();
    }
    let query_razer = |cmd: u8| -> Option<[u8; 91]> {
        for &tx_id in &[0x1Fu8, 0x3Fu8] {
            let mut pkt = [0u8; 91];
            pkt[0] = 0x00; // Report ID
            pkt[1] = 0x00; // Status: new command
            pkt[2] = tx_id; // Transaction ID (0x1F modern, 0x3F legacy HyperSpeed)
            pkt[6] = 0x02; // Data size
            pkt[7] = 0x07; // Command class: Power
            pkt[8] = cmd; // 0x80 = battery level, 0x84 = charging status
            let mut crc = 0u8;
            for &b in &pkt[3..89] {
                crc ^= b;
            }
            pkt[89] = crc;
            if unsafe { HidD_SetFeature(handle, pkt.as_ptr(), 91) } == 0 {
                continue;
            }
            std::thread::sleep(Duration::from_millis(25));
            let mut resp = [0u8; 91];
            if unsafe { HidD_GetFeature(handle, resp.as_mut_ptr(), 91) } == 0 {
                continue;
            }
            if resp[1] == 0x02 && resp[7] == 0x07 && resp[8] == cmd {
                return Some(resp);
            }
        }
        None
    };

    if let Some(batt_resp) = query_razer(0x80) {
        let raw_lvl = batt_resp[10];
        let pct = ((raw_lvl as u16 * 100 + 127) / 255).min(100) as u8;
        let chg = query_razer(0x84).is_some_and(|r| r[10] != 0);
        let kind = infer_device_kind(raw_name, caps.usage_page, caps.usage);
        let name = clean_device_name(raw_name, kind);
        return vec![BatteryDevice {
            id: format!("razer:{:04x}", pid),
            name,
            percent: pct,
            charging: chg,
            kind,
            transport: BatteryTransport::Wireless24G,
        }];
    }
    Vec::new()
}

fn probe_mchose_realtek_hid(
    io: &mut HidIoCtx,
    has_rw: bool,
    caps: &HidpCaps,
    raw_name: &str,
    vid: u16,
    pid: u16,
) -> Vec<BatteryDevice> {
    if caps.usage_page < 0xFF00 {
        return Vec::new();
    }
    let known_vid = matches!(vid, 0x5253 | 0x3837 | 0x41E4);
    if !known_vid && caps.usage_page != 0xFF01 {
        return Vec::new();
    }

    let parse_realtek_0x11 = |resp: &[u8]| -> Option<(u8, bool)> {
        if resp.len() < 15 || resp[0] != 0x11 {
            return None;
        }
        let cmd_echo = resp[1] ^ 0xFF;
        if cmd_echo != 0x06 {
            return None;
        }
        let sig0 = resp[2] ^ 0xFF;
        let sig1 = resp[3] ^ 0xFF;
        if sig0 == 0 && sig1 == 0 {
            return None;
        }
        let pct_13 = resp[13] ^ 0xFF;
        let pct_11 = resp[11] ^ 0xFF;
        let chg_12 = resp[12] ^ 0xFF;
        let pct = if (1..=100).contains(&pct_13) {
            pct_13
        } else if (1..=100).contains(&pct_11) {
            pct_11
        } else {
            return None;
        };
        let charging = chg_12 == 1 || chg_12 == 2;
        Some((pct, charging))
    };

    let make_device = |pct: u8, chg: bool| -> Vec<BatteryDevice> {
        let mut kind = infer_device_kind(raw_name, caps.usage_page, caps.usage);
        if known_vid && kind == BatteryDeviceKind::Generic {
            kind = BatteryDeviceKind::Mouse;
        }
        let mut name = clean_device_name(raw_name, kind);
        if name == kind.short_label() && known_vid {
            name = "MCHOSE 鼠标".to_string();
        }
        vec![BatteryDevice {
            id: format!("mchose:{:04x}:{:04x}", vid, pid),
            name,
            percent: pct,
            charging: chg,
            kind,
            transport: BatteryTransport::Wireless24G,
        }]
    };

    let out_len = caps.output_report_byte_length as usize;
    let in_len = caps.input_report_byte_length as usize;
    if has_rw && (16..=128).contains(&out_len) && (16..=128).contains(&in_len) {
        let mut req = vec![0xFFu8; out_len];
        req[0] = 0x11;
        req[1] = 0xF9; // 0x06 ^ 0xFF
        let mut resp = vec![0u8; in_len];
        if let Some(n) = hid_write_read(io, &req, &mut resp, 160) {
            if let Some((pct, chg)) = parse_realtek_0x11(&resp[..n]) {
                return make_device(pct, chg);
            }
        } else if !io.is_usable() {
            return Vec::new();
        }
    }

    let feat_len = caps.feature_report_byte_length as usize;
    if (16..=128).contains(&feat_len) {
        let mut req = vec![0xFFu8; feat_len];
        req[0] = 0x11;
        req[1] = 0xF9;
        if unsafe { HidD_SetFeature(io.handle, req.as_ptr(), feat_len as u32) } != 0 {
            if has_rw && (16..=128).contains(&in_len) {
                let mut in_resp = vec![0u8; in_len];
                if let Some(n) = hid_read_only(io, &mut in_resp, 160) {
                    if let Some((pct, chg)) = parse_realtek_0x11(&in_resp[..n]) {
                        return make_device(pct, chg);
                    }
                } else if !io.is_usable() {
                    return Vec::new();
                }
            }
            std::thread::sleep(Duration::from_millis(20));
            let mut resp = vec![0u8; feat_len];
            resp[0] = 0x11;
            if unsafe { HidD_GetFeature(io.handle, resp.as_mut_ptr(), feat_len as u32) } != 0 {
                if let Some((pct, chg)) = parse_realtek_0x11(&resp) {
                    return make_device(pct, chg);
                }
            }
        }
    }

    Vec::new()
}

fn probe_rapoo_hid(
    io: &mut HidIoCtx,
    caps: &HidpCaps,
    raw_name: &str,
    pid: u16,
) -> Vec<BatteryDevice> {
    if caps.usage_page < 0xFF00 || caps.output_report_byte_length < 16 || caps.input_report_byte_length < 16 {
        return Vec::new();
    }
    let mut req = vec![0u8; caps.output_report_byte_length as usize];
    req[0] = 0x08;
    req[1] = 0x07;
    let mut resp = vec![0u8; caps.input_report_byte_length as usize];
    if let Some(n) = hid_write_read(io, &req, &mut resp, HID_IO_TIMEOUT_MS) {
        if n >= 6 && resp[0] == 0x08 && resp[4] <= 100 && resp[4] > 0 {
            let kind = infer_device_kind(raw_name, caps.usage_page, caps.usage);
            let name = clean_device_name(raw_name, kind);
            return vec![BatteryDevice {
                id: format!("rapoo:{:04x}", pid),
                name,
                percent: resp[4],
                charging: resp[5] != 0,
                kind,
                transport: BatteryTransport::Wireless24G,
            }];
        }
    }
    Vec::new()
}

fn probe_compx_nordic_hid(
    io: &mut HidIoCtx,
    caps: &HidpCaps,
    raw_name: &str,
    vid: u16,
    pid: u16,
) -> Vec<BatteryDevice> {
    if caps.usage_page < 0xFF00 || caps.output_report_byte_length < 17 || caps.input_report_byte_length < 17 {
        return Vec::new();
    }
    let mut req = vec![0u8; caps.output_report_byte_length as usize];
    req[0] = 0x08;
    req[1] = 0x04;
    req[16] = 0x49;
    let mut resp = vec![0u8; caps.input_report_byte_length as usize];
    if let Some(n) = hid_write_read(io, &req, &mut resp, HID_IO_TIMEOUT_MS) {
        if n >= 8 && resp[0] == 0x08 && resp[1] == 0x04 && resp[6] <= 100 {
            let pct = resp[6];
            let chg = resp[7] != 0;
            let kind = infer_device_kind(raw_name, caps.usage_page, caps.usage);
            let name = clean_device_name(raw_name, kind);
            return vec![BatteryDevice {
                id: format!("compx:{:04x}:{:04x}", vid, pid),
                name,
                percent: pct,
                charging: chg,
                kind,
                transport: BatteryTransport::Wireless24G,
            }];
        }
    }
    Vec::new()
}

fn probe_steelseries_hid(
    io: &mut HidIoCtx,
    caps: &HidpCaps,
    raw_name: &str,
    pid: u16,
) -> Vec<BatteryDevice> {
    if caps.usage_page < 0xFF00 || caps.output_report_byte_length < 4 || caps.input_report_byte_length < 4 {
        return Vec::new();
    }
    for &cmd in &[0xD2u8, 0x92u8] {
        let mut req = vec![0u8; caps.output_report_byte_length as usize];
        req[0] = 0x00;
        req[1] = cmd;
        let mut resp = vec![0u8; caps.input_report_byte_length as usize];
        if let Some(n) = hid_write_read(io, &req, &mut resp, HID_IO_TIMEOUT_MS) {
            if n >= 3 && resp[1] == cmd && resp[2] <= 100 {
                let kind = infer_device_kind(raw_name, caps.usage_page, caps.usage);
                let name = clean_device_name(raw_name, kind);
                return vec![BatteryDevice {
                    id: format!("ss:{:04x}", pid),
                    name,
                    percent: resp[2],
                    charging: n >= 4 && resp[3] != 0,
                    kind,
                    transport: BatteryTransport::Wireless24G,
                }];
            }
        } else if !io.is_usable() {
            return Vec::new();
        }
    }
    Vec::new()
}

fn hid_output_report_ids(preparsed: *mut c_void, caps: &HidpCaps) -> Vec<u8> {
    let mut ids = Vec::new();
    if caps.number_output_value_caps > 0 {
        let mut count = caps.number_output_value_caps;
        let mut vcaps = vec![HidpValueCaps::default(); count as usize];
        if unsafe { HidP_GetValueCaps(HIDP_REPORT_OUTPUT, vcaps.as_mut_ptr(), &mut count, preparsed) }
            == HIDP_STATUS_SUCCESS
        {
            for vc in vcaps.iter().take(count as usize) {
                if !ids.contains(&vc.report_id) {
                    ids.push(vc.report_id);
                }
            }
        }
    }
    if ids.is_empty() {
        ids.push(0x00);
    }
    ids
}

fn is_non_battery_asus_device(raw_name: &str) -> bool {
    let lower = raw_name.to_ascii_lowercase();
    [
        "aura",
        "led controller",
        "n-key",
        "ryujin",
        "ryuo",
        "delta",
        "fusion",
        "theta",
        "clavis",
        "throne",
        "balteus",
    ]
    .iter()
    .any(|kw| lower.contains(kw))
}

fn parse_asus_rog_kb_mouse_response(
    cmd: u8,
    resp: &[u8],
) -> Option<(u8, bool, BatteryDeviceKind)> {
    if resp.len() < 11 || resp[1] != 0x12 || resp[2] != cmd {
        return None;
    }
    match cmd {
        0x01 => {
            let pct = resp[6];
            if pct > 100 {
                return None;
            }
            let charging = resp[9] != 0;
            let mv = if resp.len() >= 14 { u16::from_le_bytes([resp[12], resp[13]]) } else { 0 };
            let valid_mv = (2500..=5000).contains(&mv);
            let valid_legacy = mv == 0 && resp.len() >= 12 && resp[11] == pct && pct > 0;
            ((valid_mv || valid_legacy) && (pct > 0 || charging))
                .then_some((pct, charging, BatteryDeviceKind::Keyboard))
        }
        0x07 => {
            let pct = resp[5];
            if pct > 100 {
                return None;
            }
            let mv = u16::from_le_bytes([resp[8], resp[9]]);
            let valid_mv = (2500..=5000).contains(&mv);
            let charging = if valid_mv { resp[10] != 0 } else { resp[10] != 0 || resp[4] != 0 };
            let valid_legacy = mv == 0 && pct > 0 && resp[7] > 0 && resp[7] <= 50;
            ((valid_mv || valid_legacy) && (pct > 0 || charging))
                .then_some((pct, charging, BatteryDeviceKind::Mouse))
        }
        0x04 => {
            let pct = resp[5];
            if pct > 100 {
                return None;
            }
            let mv = u16::from_le_bytes([resp[8], resp[9]]);
            let charging = resp[10] != 0;
            ((2500..=5000).contains(&mv) && resp[7] <= 80 && (pct > 0 || charging))
                .then_some((pct, charging, BatteryDeviceKind::Gamepad))
        }
        _ => None,
    }
}

fn probe_asus_rog_hid(
    io: &mut HidIoCtx,
    preparsed: *mut c_void,
    caps: &HidpCaps,
    raw_name: &str,
    pid: u16,
) -> Vec<BatteryDevice> {
    if caps.usage_page < 0xFF00
        || caps.output_report_byte_length < 16
        || caps.input_report_byte_length < 16
        || is_non_battery_asus_device(raw_name)
    {
        return Vec::new();
    }
    let is_omni = raw_name.to_ascii_lowercase().contains("omni");
    let inferred = infer_device_kind(raw_name, caps.usage_page, caps.usage);
    let mut req = vec![0u8; caps.output_report_byte_length as usize];
    let mut resp = vec![0u8; caps.input_report_byte_length as usize];

    for rid in hid_output_report_ids(preparsed, caps) {
        let cmds: &[u8] = match rid {
            0xB0 => &[0x04],
            0x03 => &[0x07, 0x01],
            0x02 => &[0x01, 0x07],
            0x00 if inferred == BatteryDeviceKind::Keyboard => &[0x01, 0x07],
            0x00 => &[0x07, 0x01],
            _ => continue,
        };

        for &cmd in cmds {
            req.fill(0);
            req[0] = rid;
            req[1] = 0x12;
            req[2] = cmd;
            resp.fill(0);
            let Some(n) = hid_write_read(io, &req, &mut resp, 80) else {
                return Vec::new();
            };
            if n >= 3 && resp[1] == 0xFF && resp[2] == 0xAA {
                continue;
            }
            if let Some((pct, charging, cmd_kind)) = parse_asus_rog_kb_mouse_response(cmd, &resp[..n]) {
                let kind = if inferred != BatteryDeviceKind::Generic { inferred } else { cmd_kind };
                let name = if is_omni {
                    match kind {
                        BatteryDeviceKind::Keyboard => "ROG Omni 键盘".to_string(),
                        BatteryDeviceKind::Mouse => "ROG Omni 鼠标".to_string(),
                        _ => clean_device_name(raw_name, kind),
                    }
                } else {
                    clean_device_name(raw_name, kind)
                };
                let role = match kind {
                    BatteryDeviceKind::Keyboard => "kb",
                    BatteryDeviceKind::Gamepad => "pad",
                    _ => "mouse",
                };
                return vec![BatteryDevice {
                    id: format!("rog:{:04x}:{}", pid, role),
                    name,
                    percent: pct,
                    charging,
                    kind,
                    transport: BatteryTransport::Wireless24G,
                }];
            }
        }
    }
    Vec::new()
}

fn probe_corsair_hid(
    io: &mut HidIoCtx,
    caps: &HidpCaps,
    raw_name: &str,
    pid: u16,
) -> Vec<BatteryDevice> {
    if caps.usage_page < 0xFF00 || caps.output_report_byte_length < 8 || caps.input_report_byte_length < 8 {
        return Vec::new();
    }
    let mut req = vec![0u8; caps.output_report_byte_length as usize];
    req[0] = 0x00;
    req[1] = 0x08;
    req[2] = 0x02;
    req[3] = 0x0F;
    let mut resp = vec![0u8; caps.input_report_byte_length as usize];
    if let Some(n) = hid_write_read(io, &req, &mut resp, HID_IO_TIMEOUT_MS) {
        if n >= 6 && resp[2] == 0x02 && resp[3] == 0x0F {
            let val = u16::from_le_bytes([resp[4], resp[5]]);
            let pct = (val / 10).min(100) as u8;
            let kind = infer_device_kind(raw_name, caps.usage_page, caps.usage);
            let name = clean_device_name(raw_name, kind);
            return vec![BatteryDevice {
                id: format!("corsair:{:04x}", pid),
                name,
                percent: pct,
                charging: false,
                kind,
                transport: BatteryTransport::Wireless24G,
            }];
        }
    }
    Vec::new()
}

fn probe_sony_dualsense_hid(
    io: &mut HidIoCtx,
    caps: &HidpCaps,
    raw_name: &str,
    pid: u16,
) -> Vec<BatteryDevice> {
    if !matches!(pid, 0x0CE6 | 0x0DF2 | 0x09CC | 0x05C4) || caps.input_report_byte_length < 55 {
        return Vec::new();
    }
    let mut buf = vec![0u8; caps.input_report_byte_length as usize];
    let Some(read) = hid_read_only(io, &mut buf, HID_IO_TIMEOUT_MS) else {
        return Vec::new();
    };
    if read >= 54 {
        let batt_byte = if pid == 0x0CE6 || pid == 0x0DF2 {
            buf[53]
        } else {
            buf[30]
        };
        let level = (batt_byte & 0x0F).min(10);
        let pct = (level * 10).min(100);
        let chg = ((batt_byte >> 4) & 0x0F) == 1;
        let name = clean_device_name(raw_name, BatteryDeviceKind::Gamepad);
        return vec![BatteryDevice {
            id: format!("sony:{:04x}", pid),
            name,
            percent: pct,
            charging: chg,
            kind: BatteryDeviceKind::Gamepad,
            transport: BatteryTransport::Wireless24G,
        }];
    }
    Vec::new()
}

pub fn lipo_mv_to_percent(mv: u16) -> u8 {
    const TABLE: [(u16, u8); 11] = [
        (4180, 100),
        (4060, 90),
        (3980, 80),
        (3920, 70),
        (3860, 60),
        (3810, 50),
        (3770, 40),
        (3730, 30),
        (3680, 20),
        (3580, 10),
        (3350, 0),
    ];
    if mv >= TABLE[0].0 {
        return 100;
    }
    for w in TABLE.windows(2) {
        let (hi_v, hi_p) = w[0];
        let (lo_v, lo_p) = w[1];
        if mv >= lo_v {
            let frac = (mv - lo_v) as f32 / (hi_v - lo_v).max(1) as f32;
            return (lo_p as f32 + frac * (hi_p - lo_p) as f32).round() as u8;
        }
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lipo_curve_maps_millivolts_monotonically() {
        assert_eq!(lipo_mv_to_percent(4200), 100);
        assert_eq!(lipo_mv_to_percent(3810), 50);
        assert_eq!(lipo_mv_to_percent(3300), 0);
        assert!(lipo_mv_to_percent(4000) > lipo_mv_to_percent(3750));
    }

    #[test]
    fn infers_device_kinds_and_prioritizes_low_battery_on_island() {
        assert_eq!(
            infer_device_kind("PRO X SUPERLIGHT 2", 0, 0),
            BatteryDeviceKind::Mouse
        );
        assert_eq!(
            infer_device_kind("AirPods Pro Hands-Free", 0, 0),
            BatteryDeviceKind::Headset
        );
        assert_eq!(
            infer_device_kind("Keychron K2 Pro", 0, 0),
            BatteryDeviceKind::Keyboard
        );
        assert_eq!(
            clean_device_name("Device Hands-Free HF", BatteryDeviceKind::Generic),
            "Device"
        );
        assert!(!is_valid_bt_container_id(&[0u8; 16]));
        assert!(!is_valid_bt_container_id(&[0, 0, 0, 0, 0, 0, 0, 0, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF]));
        assert!(is_valid_bt_container_id(&[1u8; 16]));
        let mac_u16 = |s: &str| -> Vec<u16> { s.encode_utf16().chain(Some(0)).collect() };
        assert_eq!(parse_bt_mac_utf16(&mac_u16("B0:A3:F2:F8:5C:C9")), Some(*b"b0a3f2f85cc9"));
        assert_eq!(parse_bt_mac_utf16(&mac_u16("B0-A3-F2-F8-5C-C9")), Some(*b"b0a3f2f85cc9"));
        assert_eq!(parse_bt_mac_utf16(&mac_u16("B0 A3 F2 F8 5C C9")), Some(*b"b0a3f2f85cc9"));
        assert_eq!(parse_bt_mac_utf16(&mac_u16("882F92C2A67C")), Some(*b"882f92c2a67c"));
        assert_eq!(parse_bt_mac_utf16(&mac_u16("B0:A3:F2:F8:5C:ZZ")), None);
        assert_eq!(parse_bt_mac_utf16(&mac_u16("B0/A3/F2/F8/5C/C9")), None);
        assert_eq!(parse_bt_mac_utf16(&mac_u16("B0:A3:F2:F8:5C:C9x")), None);
        assert_eq!(parse_bt_mac_utf16(&mac_u16("000000000000")), None);
        assert_eq!(parse_bt_mac_utf16(&mac_u16("bad")), None);
        assert!(is_bt_instance_id_utf16(&mac_u16("BTHENUM\\Dev_B0A3F2F85CC9\\7&1234")));
        assert!(is_bt_instance_id_utf16(&mac_u16("bthledevice\\{0000180f}\\abc")));
        assert!(is_bt_instance_id_utf16(&mac_u16("BTHLE\\Dev_112233445566\\abc")));
        assert!(!is_bt_instance_id_utf16(&mac_u16("USB\\VID_046D&PID_C547\\abc")));
        assert!(!is_bt_instance_id_utf16(&mac_u16("PCI\\VEN_8086&DEV_1234\\abc")));

        // HFP 子节点为 false 但同 ContainerId 或同 MAC 已有节点在线时，必须判定为在线
        assert!(resolve_bluetooth_online(Some(false), Some(true), Some(false)));
        assert!(resolve_bluetooth_online(Some(false), Some(false), Some(true)));
        assert!(resolve_bluetooth_online(Some(true), Some(false), Some(false)));
        // 整个设备容器与 MAC 均未连接时，必须过滤离线电量缓存
        assert!(!resolve_bluetooth_online(Some(false), Some(false), Some(false)));
        assert!(!resolve_bluetooth_online(Some(false), None, None));
        assert!(!resolve_bluetooth_online(None, Some(false), None));
        // 旧系统完全不提供 IsConnected 时保守显示
        assert!(resolve_bluetooth_online(None, None, None));

        let snap = BatterySnapshot {
            devices: vec![
                BatteryDevice {
                    id: "sys".into(),
                    name: "本机电池".into(),
                    percent: 82,
                    charging: false,
                    kind: BatteryDeviceKind::Laptop,
                    transport: BatteryTransport::System,
                },
                BatteryDevice {
                    id: "mouse".into(),
                    name: "GPW 2".into(),
                    percent: 16,
                    charging: false,
                    kind: BatteryDeviceKind::Mouse,
                    transport: BatteryTransport::Wireless24G,
                },
            ],
            revision: 1,
            probing: false,
        };
        assert_eq!(snap.primary_device().unwrap().id, "mouse");
    }

    #[test]
    fn wireless_24g_device_survives_transient_missed_probes_and_recovers() {
        let mouse = BatteryDevice {
            id: "mchose:1021".into(),
            name: "MCHOSE A7 Pro".into(),
            percent: 48,
            charging: false,
            kind: BatteryDeviceKind::Mouse,
            transport: BatteryTransport::Wireless24G,
        };
        let mut misses = HashMap::new();
        let mut cur = vec![mouse.clone()];

        for _ in 0..HID_TRANSIENT_MISS_LIMIT {
            cur = merge_with_24g_grace(&cur, Vec::new(), &mut misses);
            assert_eq!(cur.len(), 1);
            assert_eq!(cur[0].percent, 48);
        }

        let mut woke = mouse.clone();
        woke.percent = 45;
        cur = merge_with_24g_grace(&cur, vec![woke], &mut misses);
        assert_eq!(cur.len(), 1);
        assert_eq!(cur[0].percent, 45);
        assert!(misses.is_empty());

        for _ in 0..=HID_TRANSIENT_MISS_LIMIT {
            cur = merge_with_24g_grace(&cur, Vec::new(), &mut misses);
        }
        assert!(cur.is_empty());
    }

    #[test]
    fn parses_rog_mouse_and_omni_keyboard_packets() {
        let mouse_pkt = [0x03, 0x12, 0x07, 0x00, 0x01, 0x59, 0x02, 0x14, 0x2C, 0x10, 0x00, 0x00, 0x01, 0x00];
        assert_eq!(parse_asus_rog_kb_mouse_response(0x07, &mouse_pkt), Some((89, false, BatteryDeviceKind::Mouse)));
        let sleep_mouse = [0x03, 0x12, 0x07, 0x00, 0x00, 0x00, 0x02, 0x14, 0x2C, 0x10, 0x00, 0x00, 0x01, 0x00];
        assert_eq!(parse_asus_rog_kb_mouse_response(0x07, &sleep_mouse), None);
        let bogus_07 = [0x02, 0x12, 0x07, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00];
        assert_eq!(parse_asus_rog_kb_mouse_response(0x07, &bogus_07), None);
        let kb_pkt = [0x02, 0x12, 0x01, 0x00, 0x00, 0x00, 0x4A, 0x03, 0x01, 0x00, 0x1E, 0x4A, 0xAC, 0x0F];
        assert_eq!(parse_asus_rog_kb_mouse_response(0x01, &kb_pkt), Some((74, false, BatteryDeviceKind::Keyboard)));
        let pad_pkt = [0xB0, 0x12, 0x04, 0x00, 0x00, 0x64, 0x00, 0x1E, 0x48, 0x10, 0x01];
        assert_eq!(parse_asus_rog_kb_mouse_response(0x04, &pad_pkt), Some((100, true, BatteryDeviceKind::Gamepad)));
        let warm_pad = [0xB0, 0x12, 0x04, 0x00, 0x00, 0x55, 0x00, 0x3C, 0x48, 0x10, 0x00];
        assert_eq!(parse_asus_rog_kb_mouse_response(0x04, &warm_pad), Some((85, false, BatteryDeviceKind::Gamepad)));
        let sleep_pad = [0xB0, 0x12, 0x04, 0x00, 0x00, 0x00, 0x00, 0x1E, 0x48, 0x10, 0x00];
        assert_eq!(parse_asus_rog_kb_mouse_response(0x04, &sleep_pad), None);
        assert!(is_non_battery_asus_device("AURA LED Controller"));
        assert!(!is_non_battery_asus_device("ROG GLADIUS IV ACE"));
        assert_eq!(infer_device_kind("ROG Cetra True Wireless", 0, 0), BatteryDeviceKind::Headset);
        assert_eq!(infer_device_kind("ROG RAIKIRI II XBOX WIRELESS", 0, 0), BatteryDeviceKind::Gamepad);
    }

    #[test]
    fn snapshot_if_changed_skips_unchanged_revision() {
        let svc = BatteryService::new();
        assert!(svc.snapshot_if_changed(0).is_none());
        if let Ok(mut g) = svc.latest.lock() {
            g.revision = 2;
            svc.revision.store(2, Ordering::Release);
        }
        let snap = svc.snapshot_if_changed(0).expect("changed revision should return snapshot");
        assert_eq!(snap.revision, 2);
        assert!(svc.snapshot_if_changed(2).is_none());
    }

    #[test]
    fn hid_io_ctx_blocks_closed_or_poisoned_handles() {
        let mut ctx = HidIoCtx::new(1, 2);
        assert!(ctx.is_usable());
        ctx.poisoned = true;
        assert!(!ctx.is_usable());
        let mut buf = [0u8; 8];
        assert!(hid_read_only(&mut ctx, &mut buf, 10).is_none());
        assert!(hid_write_read(&mut ctx, &[1, 2], &mut buf, 10).is_none());

        let mut empty = HidIoCtx::new(0, 0);
        assert!(!empty.is_usable());
        assert!(hid_read_only(&mut empty, &mut buf, 10).is_none());
    }

    #[test]
    fn baseus_and_bt_cod_classification_and_name_fallback() {
        // 倍思耳机 / 鼠标 / 键盘名称识别
        for name in [
            "Baseus Bowie M2s",
            "Baseus Bowie H1i",
            "Baseus Encok WM02",
            "Baseus AeQur GH02",
            "Baseus Bass BP1 Pro",
            "Baseus Eli Sport 1",
            "Baseus Storm 3",
            "Baseus H1 Pro",
        ] {
            assert_eq!(infer_device_kind(name, 0, 0), BatteryDeviceKind::Headset, "{name}");
        }
        for name in ["Baseus F01B", "Baseus F02", "Baseus Creator Mouse"] {
            assert_eq!(infer_device_kind(name, 0, 0), BatteryDeviceKind::Mouse, "{name}");
        }
        for name in ["Baseus K01A-BT5.0", "Baseus K01B-BT3.0", "Baseus K02", "Baseus Creator Keyboard"] {
            assert_eq!(infer_device_kind(name, 0, 0), BatteryDeviceKind::Keyboard, "{name}");
        }

        // 蓝牙 CoD 通用分类（未知型号也能按硬件类别归类）
        assert_eq!(infer_kind_from_bt_cod(0x240404), BatteryDeviceKind::Headset);
        assert_eq!(infer_kind_from_bt_cod(0x240418), BatteryDeviceKind::Headset);
        assert_eq!(infer_kind_from_bt_cod(0x002540), BatteryDeviceKind::Keyboard);
        assert_eq!(infer_kind_from_bt_cod(0x002580), BatteryDeviceKind::Mouse);
        assert_eq!(infer_kind_from_bt_cod(0x0025C0), BatteryDeviceKind::Keyboard);
        assert_eq!(infer_kind_from_bt_cod(0x002508), BatteryDeviceKind::Gamepad);

        // BLE Battery Service 泛用子节名回退到同容器主设备名，HFP/CoD 作为类型兜底
        assert!(is_generic_bt_service_name("Battery Service"));
        assert!(is_generic_bt_service_name("Bluetooth Low Energy GATT compliant HID device"));
        assert!(!is_generic_bt_service_name("Baseus K01A-BT5.0"));
        assert_eq!(
            resolve_bt_device_name_and_kind(
                Some("Battery Service"),
                Some("Baseus K01A-BT5.0"),
                Some(0x002540),
                false,
            ),
            ("Baseus K01A-BT5.0".into(), BatteryDeviceKind::Keyboard)
        );
        assert_eq!(
            resolve_bt_device_name_and_kind(Some("Baseus NewModel"), None, None, true),
            ("Baseus NewModel".into(), BatteryDeviceKind::Headset)
        );

        let to_u16 = |s: &str| -> Vec<u16> { s.encode_utf16().chain(Some(0)).collect() };
        assert!(is_bt_hfp_instance_id_utf16(&to_u16("BTHENUM\\{0000111E-0000-1000-8000-00805F9B34FB}_LOCALMFG\\8&1")));
        assert!(!is_bt_hfp_instance_id_utf16(&to_u16("BTHLEDEVICE\\{0000180F-0000-1000-8000-00805F9B34FB}\\8&1")));
        assert!(is_bluetooth_hid_path_utf16(&to_u16("\\\\?\\hid#{00001812-0000-1000-8000-00805f9b34fb}_dev#1")));
        assert!(!is_bluetooth_hid_path_utf16(&to_u16("\\\\?\\hid#vid_046d&pid_c548#1")));
    }

    #[test]
    fn live_battery_probe_runs_safely_without_hanging() {
        let t0 = Instant::now();
        let devs = collect_all_batteries();
        eprintln!(
            "Live battery probe finished in {:?}, found {} device(s): {:?}",
            t0.elapsed(),
            devs.len(),
            devs
        );
    }
}
