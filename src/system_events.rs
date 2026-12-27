use crate::{battery::BatteryTransport, gfx::svg::IconKind, logger, power::PowerBanner};
use serde::{Deserialize, Serialize};
use std::sync::{
    atomic::{AtomicBool, AtomicIsize, Ordering},
    Arc, Mutex,
};
use windows::core::{implement, w, Interface, Result, GUID, PCWSTR};
use windows::Win32::Foundation::{CloseHandle, HWND, LPARAM, WPARAM};
use windows::Win32::Media::Audio::{Endpoints::*, *};
use windows::Win32::Networking::NetworkListManager::*;
use windows::Win32::Storage::FileSystem::*;
use windows::Win32::System::Com::*;
use windows::Win32::System::DataExchange::COPYDATASTRUCT;
use windows::Win32::System::Ioctl::*;
use windows::Win32::System::IO::DeviceIoControl;
use windows::Win32::UI::Accessibility::{SetWinEventHook, UnhookWinEvent, HWINEVENTHOOK};
use windows::Win32::UI::Input::{Ime::ImmGetDescriptionW, KeyboardAndMouse::GetKeyboardLayout};
use windows::Win32::UI::Shell::PropertiesSystem::PROPERTYKEY;
use windows::Win32::UI::TextServices::*;
use windows::Win32::UI::WindowsAndMessaging::*;

pub const WM_INPUT_NOTICE: u32 = 0x8000 + 230;
pub const WM_VOLUME_NOTICE: u32 = 0x8000 + 231;
pub const WM_AUDIO_DEVICE: u32 = 0x8000 + 232;
pub const WM_NETWORK_NOTICE: u32 = 0x8000 + 233;
pub const WM_CAPSLOCK_NOTICE: u32 = 0x8000 + 234;
pub const WM_PERIPHERAL_NOTICE: u32 = 0x8000 + 235;
pub const TIMER_INPUT_SETTLE: usize = 0x5a01;
pub const TIMER_PERIPHERAL_SETTLE: usize = 0x5a02;
const PBT_POWERSETTINGCHANGE: usize = 0x8013;
const GUID_VIDEO_BRIGHTNESS: GUID = GUID::from_u128(0xaded5e82_b909_4619_9949_f5d71dac0bcb);
const COPY_NOTICE: usize = 0x57414353;
static INPUT_HWND: AtomicIsize = AtomicIsize::new(0);

#[repr(C)]
struct PowerBroadcastSetting {
    power_setting: GUID,
    data_length: u32,
    data: [u8; 4],
}

#[link(name = "user32")]
extern "system" {
    fn RegisterPowerSettingNotification(hrecipient: isize, powersettingguid: *const GUID, flags: u32) -> isize;
    fn UnregisterPowerSettingNotification(handle: isize) -> i32;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum NoticeKind {
    Input,
    Volume,
    Brightness,
    CapsLock,
    UsbInserted,
    UsbRemoved,
    NetworkConnected,
    NetworkDisconnected,
    PeripheralConnected,
    PeripheralDisconnected,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SystemNotice {
    pub kind: NoticeKind,
    pub text: String,
    pub percent: u8,
    pub muted: bool,
}

impl SystemNotice {
    pub fn text(kind: NoticeKind, text: impl Into<String>) -> Self {
        Self {
            kind,
            text: text
                .into()
                .chars()
                .filter(|c| !c.is_control())
                .take(160)
                .collect(),
            percent: 0,
            muted: false,
        }
    }
    pub fn volume(percent: u8, muted: bool) -> Self {
        Self {
            kind: NoticeKind::Volume,
            text: String::new(),
            percent: percent.min(100),
            muted,
        }
    }
    pub fn brightness(percent: u8) -> Self {
        Self {
            kind: NoticeKind::Brightness,
            text: String::new(),
            percent: percent.min(100),
            muted: false,
        }
    }
    pub fn capslock(enabled: bool) -> Self {
        Self::text(
            NoticeKind::CapsLock,
            if crate::i18n::is_english() {
                if enabled { "Caps Lock On" } else { "Caps Lock Off" }
            } else if enabled {
                "大写锁定 已开启"
            } else {
                "大写锁定 已关闭"
            },
        )
    }
    pub fn peripheral(connected: bool, name: &str, percent: u8) -> Self {
        let label = if crate::i18n::is_english() {
            if connected && percent > 0 {
                format!("Connected \"{name}\" {}%", percent.min(100))
            } else if connected {
                format!("Connected \"{name}\"")
            } else {
                format!("Disconnected \"{name}\"")
            }
        } else if connected && percent > 0 {
            format!("已连接 “{name}” {}%", percent.min(100))
        } else if connected {
            format!("已连接 “{name}”")
        } else {
            format!("已断开 “{name}”")
        };
        let mut n = Self::text(
            if connected {
                NoticeKind::PeripheralConnected
            } else {
                NoticeKind::PeripheralDisconnected
            },
            label,
        );
        n.percent = percent.min(100);
        n
    }
    pub fn icon(&self) -> IconKind {
        match self.kind {
            NoticeKind::Input | NoticeKind::CapsLock => IconKind::Keyboard,
            NoticeKind::Volume if self.muted => IconKind::VolumeMuted,
            NoticeKind::Volume => IconKind::Volume,
            NoticeKind::Brightness => IconKind::Sun,
            NoticeKind::UsbInserted | NoticeKind::UsbRemoved => IconKind::Usb,
            NoticeKind::NetworkConnected => IconKind::Network,
            NoticeKind::NetworkDisconnected => IconKind::NetworkOff,
            NoticeKind::PeripheralConnected | NoticeKind::PeripheralDisconnected => IconKind::Power,
        }
    }
}

pub enum Banner {
    Power(PowerBanner),
    System(SystemNotice),
}
impl Banner {
    pub fn duration_ms(&self) -> u64 {
        match self {
            Self::Power(p) => p.duration_ms(),
            Self::System(n) => match n.kind {
                NoticeKind::Volume | NoticeKind::Brightness => 1600,
                NoticeKind::CapsLock => 1500,
                NoticeKind::Input => 2000,
                _ => 2800,
            },
        }
    }
}

fn post(hwnd: isize, msg: u32, value: usize) {
    unsafe {
        let _ = PostMessageW(HWND(hwnd as *mut _), msg, WPARAM(value), LPARAM(0));
    }
}
unsafe extern "system" fn input_event(
    _: HWINEVENTHOOK,
    _: u32,
    _: HWND,
    _: i32,
    _: i32,
    _: u32,
    _: u32,
) {
    let hwnd = INPUT_HWND.load(Ordering::Relaxed);
    if hwnd != 0 {
        post(hwnd, WM_INPUT_NOTICE, 0);
    }
}

#[implement(ITfLangBarEventSink)]
struct LanguageEvents { hwnd: isize }
impl ITfLangBarEventSink_Impl for LanguageEvents_Impl {
 fn OnSetFocus(&self,_:u32)->Result<()> { post(self.hwnd,WM_INPUT_NOTICE,0); Ok(()) }
 fn OnThreadItemChange(&self,_:u32)->Result<()> { post(self.hwnd,WM_INPUT_NOTICE,0); Ok(()) }
 fn OnThreadTerminate(&self,_:u32)->Result<()> { Ok(()) }
 fn OnModalInput(&self,_:u32,_:u32,_:WPARAM,_:LPARAM)->Result<()> { Ok(()) }
 fn ShowFloating(&self,_:u32)->Result<()> { Ok(()) }
 fn GetItemFloatingRect(&self,_:u32,_:*const GUID)->Result<windows::Win32::Foundation::RECT> { Err(windows::core::Error::from_hresult(windows::Win32::Foundation::E_NOTIMPL)) }
}
unsafe extern "system" fn keyboard_event(code:i32,wp:WPARAM,lp:LPARAM)->windows::Win32::Foundation::LRESULT {
 if code>=0 && (wp.0==WM_KEYUP as usize || wp.0==WM_SYSKEYUP as usize) {
  let key=(*(lp.0 as *const KBDLLHOOKSTRUCT)).vkCode;
  if key==0x14 {
   let hwnd=INPUT_HWND.load(Ordering::Relaxed); if hwnd!=0 { post(hwnd,WM_CAPSLOCK_NOTICE,0); }
  } else if matches!(key,0x10|0x11|0x12|0x5b|0x5c|0xa0..=0xa5) || (key==0x20 && windows::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState(0x5b)<0) {
   let hwnd=INPUT_HWND.load(Ordering::Relaxed); if hwnd!=0 { post(hwnd,WM_INPUT_NOTICE,0); }
  }
 }
 CallNextHookEx(None,code,wp,lp)
}

#[implement(IAudioEndpointVolumeCallback, IMMNotificationClient)]
struct AudioEvents {
    hwnd: isize,
}
impl IAudioEndpointVolumeCallback_Impl for AudioEvents_Impl {
    fn OnNotify(&self, data: *mut AUDIO_VOLUME_NOTIFICATION_DATA) -> Result<()> {
        if let Some(data) = unsafe { data.as_ref() } {
            let percent = (data.fMasterVolume.clamp(0.0, 1.0) * 100.0).round() as usize;
            post(
                self.hwnd,
                WM_VOLUME_NOTICE,
                percent | (usize::from(data.bMuted.as_bool()) << 8),
            );
        }
        Ok(())
    }
}
impl IMMNotificationClient_Impl for AudioEvents_Impl {
    fn OnDefaultDeviceChanged(&self, flow: EDataFlow, role: ERole, _: &PCWSTR) -> Result<()> {
        if flow == eRender && role == eConsole {
            post(self.hwnd, WM_AUDIO_DEVICE, 0);
        }
        Ok(())
    }
    fn OnDeviceStateChanged(&self, _: &PCWSTR, _: DEVICE_STATE) -> Result<()> {
        Ok(())
    }
    fn OnDeviceAdded(&self, _: &PCWSTR) -> Result<()> {
        Ok(())
    }
    fn OnDeviceRemoved(&self, _: &PCWSTR) -> Result<()> {
        Ok(())
    }
    fn OnPropertyValueChanged(&self, _: &PCWSTR, _: &PROPERTYKEY) -> Result<()> {
        Ok(())
    }
}

#[implement(INetworkEvents)]
struct NetworkEvents {
    hwnd: isize,
}
impl INetworkEvents_Impl for NetworkEvents_Impl {
    fn NetworkAdded(&self, _: &GUID) -> Result<()> {
        post(self.hwnd, WM_NETWORK_NOTICE, 0);
        Ok(())
    }
    fn NetworkDeleted(&self, _: &GUID) -> Result<()> {
        post(self.hwnd, WM_NETWORK_NOTICE, 0);
        Ok(())
    }
    fn NetworkConnectivityChanged(&self, _: &GUID, _: NLM_CONNECTIVITY) -> Result<()> {
        post(self.hwnd, WM_NETWORK_NOTICE, 0);
        Ok(())
    }
    fn NetworkPropertyChanged(&self, _: &GUID, _: NLM_NETWORK_PROPERTY_CHANGE) -> Result<()> {
        post(self.hwnd, WM_NETWORK_NOTICE, 0);
        Ok(())
    }
}

pub struct SystemMonitor {
    pub shell_message: u32,
    hwnd: HWND,
    hooks: Vec<HWINEVENTHOOK>,
    langbar: Option<ITfLangBarMgr>,
    language_cookie: Option<u32>,
    keyboard_hook: HHOOK,
    last_input: String,
    enumerator: Option<IMMDeviceEnumerator>,
    audio_events: IMMNotificationClient,
    volume: Option<IAudioEndpointVolume>,
    last_volume: Option<(u8, bool)>,
    network: Option<INetworkListManager>,
    network_subscription: Option<(IConnectionPoint, u32)>,
    networks: Vec<(GUID, String)>,
    drives: [Option<String>; 26],
    last_capslock: bool,
    brightness_notify: isize,
    last_brightness: Option<u8>,
    peripherals: Option<Vec<(String, String, u8)>>,
    peripheral_slot: Arc<Mutex<Option<Vec<(String, String, u8)>>>>,
    peripheral_in_flight: Arc<AtomicBool>,
}

impl SystemMonitor {
    pub fn new(hwnd: HWND) -> Self {
        let audio_events: IMMNotificationClient = AudioEvents {
            hwnd: hwnd.0 as isize,
        }
        .into();
        let mut mon = Self {
            shell_message: unsafe { RegisterWindowMessageW(w!("SHELLHOOK")) },
            hwnd,
            hooks: Vec::new(),
            langbar: None,
            language_cookie: None,
            keyboard_hook: HHOOK::default(),
            last_input: String::new(),
            enumerator: None,
            audio_events,
            volume: None,
            last_volume: None,
            network: None,
            network_subscription: None,
            networks: Vec::new(),
            drives: std::array::from_fn(|_| None),
            last_capslock: unsafe {
                (windows::Win32::UI::Input::KeyboardAndMouse::GetKeyState(0x14) & 1) != 0
            },
            brightness_notify: 0,
            last_brightness: None,
            peripherals: None,
            peripheral_slot: Arc::new(Mutex::new(None)),
            peripheral_in_flight: Arc::new(AtomicBool::new(false)),
        };
        unsafe {
            INPUT_HWND.store(hwnd.0 as isize, Ordering::Relaxed);
            mon.keyboard_hook=SetWindowsHookExW(WH_KEYBOARD_LL,Some(keyboard_event),windows::Win32::System::LibraryLoader::GetModuleHandleW(None).unwrap_or_default(),0).unwrap_or_default();
            mon.langbar=CoCreateInstance(&CLSID_TF_LangBarMgr,None,CLSCTX_INPROC_SERVER).ok();
            if let Some(bar)=&mon.langbar {
                let sink: ITfLangBarEventSink=LanguageEvents{hwnd:hwnd.0 as isize}.into();
                let mut cookie=0u32;
                if bar.AdviseEventSink(&sink,hwnd,0,&mut cookie).is_ok() { mon.language_cookie=Some(cookie); }
            }
            if !RegisterShellHookWindow(hwnd).as_bool() {
                logger::warn(
                    "SYSTEM",
                    "Shell input-language hook unavailable; using WinEvent notifications",
                );
            }
            for event in [EVENT_SYSTEM_FOREGROUND, EVENT_OBJECT_IME_CHANGE] {
                let hook = SetWinEventHook(
                    event,
                    event,
                    None,
                    Some(input_event),
                    0,
                    0,
                    WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS,
                );
                if !hook.0.is_null() {
                    mon.hooks.push(hook);
                }
            }
            match CoCreateInstance::<_, IMMDeviceEnumerator>(
                &MMDeviceEnumerator,
                None,
                CLSCTX_INPROC_SERVER,
            ) {
                Ok(e) => {
                    if let Err(err) = e.RegisterEndpointNotificationCallback(&mon.audio_events) {
                        logger::warn("SYSTEM", &format!("Audio device notifications: {err}"));
                    }
                    mon.enumerator = Some(e);
                    mon.rebind_audio();
                }
                Err(err) => logger::warn("SYSTEM", &format!("Audio monitor: {err}")),
            }
            let network_init = (|| -> Result<()> {
                let manager: INetworkListManager =
                    CoCreateInstance(&NetworkListManager, None, CLSCTX_ALL)?;
                let source: IConnectionPointContainer = manager.cast()?;
                let cp = source.FindConnectionPoint(&INetworkEvents::IID)?;
                let sink: INetworkEvents = NetworkEvents {
                    hwnd: hwnd.0 as isize,
                }
                .into();
                let cookie = cp.Advise(&sink)?;
                mon.network_subscription = Some((cp, cookie));
                mon.network = Some(manager);
                mon.networks = mon.read_networks()?;
                Ok(())
            })();
            if let Err(err) = network_init {
                logger::warn("SYSTEM", &format!("Network monitor: {err}"));
            }
            let mask = GetLogicalDrives();
            for i in 0..26 {
                if mask & (1 << i) != 0 {
                    mon.drives[i] = usb_volume_name(i);
                }
            }
            mon.brightness_notify =
                RegisterPowerSettingNotification(hwnd.0 as isize, &GUID_VIDEO_BRIGHTNESS, 0);
        }
        mon.last_input = mon.read_input_name().unwrap_or_default();
        mon.poll_peripherals_async();
        mon
    }

    pub fn rebind_audio(&mut self) {
        unsafe {
            let callback: IAudioEndpointVolumeCallback =
                self.audio_events.cast().expect("Audio callback interface");
            if let Some(old) = self.volume.take() {
                let _ = old.UnregisterControlChangeNotify(&callback);
            }
            self.last_volume = None;
            let bind = (|| -> Result<()> {
                let Some(enumerator) = &self.enumerator else {
                    return Ok(());
                };
                let device = enumerator.GetDefaultAudioEndpoint(eRender, eConsole)?;
                let volume: IAudioEndpointVolume = device.Activate(CLSCTX_INPROC_SERVER, None)?;
                self.last_volume = Some((
                    (volume.GetMasterVolumeLevelScalar()?.clamp(0.0, 1.0) * 100.0).round() as u8,
                    volume.GetMute()?.as_bool(),
                ));
                volume.RegisterControlChangeNotify(&callback)?;
                self.volume = Some(volume);
                Ok(())
            })();
            if let Err(err) = bind {
                logger::warn("SYSTEM", &format!("Default output volume: {err}"));
            }
        }
    }
    pub fn volume_changed(&mut self, packed: usize) -> Option<SystemNotice> {
        let value = ((packed & 255).min(100) as u8, packed & 256 != 0);
        if self.last_volume == Some(value) {
            return None;
        }
        self.last_volume = Some(value);
        Some(SystemNotice::volume(value.0, value.1))
    }
    fn read_networks(&self) -> Result<Vec<(GUID, String)>> {
        let mut out = Vec::new();
        let Some(manager) = &self.network else {
            return Ok(out);
        };
        unsafe {
            let list = manager.GetNetworks(NLM_ENUM_NETWORK_CONNECTED)?;
            loop {
                let mut one = [None];
                let mut fetched = 0;
                list.Next(&mut one, Some(&mut fetched))?;
                if fetched == 0 {
                    break;
                }
                if let Some(n) = one[0].take() {
                    out.push((n.GetNetworkId()?, n.GetName()?.to_string()));
                }
            }
        }
        Ok(out)
    }
    pub fn network_changed(&mut self) -> Vec<SystemNotice> {
        let next = match self.read_networks() {
            Ok(next) => next,
            Err(err) => {
                logger::warn("SYSTEM", &format!("Network state: {err}"));
                return Vec::new();
            }
        };
        let notices = network_changes(&self.networks, &next);
        self.networks = next;
        notices
    }
    pub fn input_changed(&mut self) -> Option<SystemNotice> {
        let name = self.read_input_name()?;
        if name == self.last_input {
            return None;
        }
        self.last_input.clone_from(&name);
        Some(SystemNotice::text(NoticeKind::Input, name))
    }
    pub fn schedule_input_check(&self) {
        unsafe {
            SetTimer(self.hwnd, TIMER_INPUT_SETTLE, 50, None);
        }
    }
    fn read_input_name(&mut self) -> Option<String> {
        unsafe {
            let foreground = GetForegroundWindow();
            if foreground.0.is_null() {
                return None;
            }
            let tid = GetWindowThreadProcessId(foreground, None);
            if tid == 0 {
                return None;
            }
            let hkl = GetKeyboardLayout(tid);
            if hkl.0.is_null() {
                return None;
            }
            self.input_name_for_thread(tid, hkl)
        }
    }
    unsafe fn input_name_for_thread(
        &mut self,
        tid: u32,
        hkl: windows::Win32::UI::Input::KeyboardAndMouse::HKL,
    ) -> Option<String> {
        if self.langbar.is_none() {
            self.langbar = CoCreateInstance(&CLSID_TF_LangBarMgr, None, CLSCTX_INPROC_SERVER).ok();
        }
        if let Some(bar) = &self.langbar {
            let mut profiles = None;
            let mut actual_tid = 0;
            if bar
                .GetInputProcessorProfiles(tid, &mut profiles, &mut actual_tid)
                .is_ok()
            {
                if let Some(profiles) = profiles {
                    let mut active = TF_INPUTPROCESSORPROFILE::default();
                    if let Ok(manager) = profiles.cast::<ITfInputProcessorProfileMgr>() {
                        if manager
                            .GetActiveProfile(&GUID_TFCAT_TIP_KEYBOARD, &mut active)
                            .is_ok()
                            && active.dwProfileType == TF_PROFILETYPE_INPUTPROCESSOR
                            && active.langid == (hkl.0 as usize & 0xffff) as u16
                        {
                            if let Ok(name) = profiles.GetLanguageProfileDescription(
                                &active.clsid,
                                active.langid,
                                &active.guidProfile,
                            ) {
                                if !name.is_empty() {
                                    return Some(name.to_string());
                                }
                            }
                        }
                    }
                    if let Ok(list) =
                        profiles.EnumLanguageProfiles((hkl.0 as usize & 0xffff) as u16)
                    {
                        loop {
                            let mut p = [TF_LANGUAGEPROFILE::default()];
                            let mut fetched = 0;
                            if list.Next(&mut p, &mut fetched).is_err() || fetched == 0 {
                                break;
                            }
                            if p[0].fActive.as_bool() && p[0].catid == GUID_TFCAT_TIP_KEYBOARD {
                                if let Ok(name) = profiles.GetLanguageProfileDescription(
                                    &p[0].clsid,
                                    p[0].langid,
                                    &p[0].guidProfile,
                                ) {
                                    if !name.is_empty() {
                                        return Some(name.to_string());
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
        let mut text = [0u16; 128];
        let count = ImmGetDescriptionW(hkl, Some(&mut text)) as usize;
        if count > 0 {
            return Some(String::from_utf16_lossy(&text[..count.min(text.len())]));
        }
        keyboard_layout_name(hkl.0 as usize)
    }
    pub unsafe fn device_changed(&mut self, event: usize, data: LPARAM) -> Vec<SystemNotice> {
        if ![
            DBT_DEVICEARRIVAL as usize,
            DBT_DEVICEREMOVECOMPLETE as usize,
        ]
        .contains(&event)
            || data.0 == 0
        {
            return Vec::new();
        }
        let header = &*(data.0 as *const DEV_BROADCAST_HDR);
        if header.dbch_devicetype != DBT_DEVTYP_VOLUME
            || header.dbch_size < std::mem::size_of::<DEV_BROADCAST_VOLUME>() as u32
        {
            return Vec::new();
        }
        let volume = &*(data.0 as *const DEV_BROADCAST_VOLUME);
        if volume.dbcv_flags.0 & DBTF_NET.0 != 0 {
            return Vec::new();
        }
        let inserted = event == DBT_DEVICEARRIVAL as usize;
        if !inserted {
            return removed_usb_volumes(&mut self.drives, volume.dbcv_unitmask);
        }
        let mut notices = Vec::new();
        for i in 0..26 {
            if volume.dbcv_unitmask & (1 << i) == 0 {
                continue;
            }
            if inserted {
                if let Some(name) = usb_volume_name(i) {
                    if self.drives[i].as_ref() != Some(&name) {
                        notices.push(SystemNotice::text(
                            NoticeKind::UsbInserted,
                            if crate::i18n::is_english() {
                                format!("Connected \"{name}\"")
                            } else {
                                format!("已插入 “{name}”")
                            },
                        ));
                        self.drives[i] = Some(name);
                    }
                }
            }
        }
        notices
    }

    pub fn capslock_changed(&mut self) -> Option<SystemNotice> {
        let on = unsafe { (windows::Win32::UI::Input::KeyboardAndMouse::GetKeyState(0x14) & 1) != 0 };
        if on == self.last_capslock {
            return None;
        }
        self.last_capslock = on;
        Some(SystemNotice::capslock(on))
    }

    pub unsafe fn brightness_changed(&mut self, wparam: usize, lparam: LPARAM) -> Option<SystemNotice> {
        if wparam != PBT_POWERSETTINGCHANGE || lparam.0 == 0 {
            return None;
        }
        let setting = &*(lparam.0 as *const PowerBroadcastSetting);
        if setting.power_setting != GUID_VIDEO_BRIGHTNESS || setting.data_length < 4 {
            return None;
        }
        let pct = u32::from_le_bytes(setting.data).min(100) as u8;
        apply_brightness_sample(&mut self.last_brightness, pct)
    }

    pub fn schedule_peripheral_check(&self) {
        unsafe {
            let _ = SetTimer(self.hwnd, TIMER_PERIPHERAL_SETTLE, 900, None);
        }
    }

    pub fn poll_peripherals_async(&self) {
        if self
            .peripheral_in_flight
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return;
        }
        let slot = Arc::clone(&self.peripheral_slot);
        let in_flight = Arc::clone(&self.peripheral_in_flight);
        let hwnd = self.hwnd.0 as isize;
        let _ = std::thread::Builder::new()
            .name("wac-periph".into())
            .stack_size(1024 * 1024)
            .spawn(move || {
                crate::logger::ensure_thread_stack_guarantee();
                let list: Vec<(String, String, u8)> = crate::battery::collect_all_batteries()
                    .into_iter()
                    .filter(|d| d.transport != BatteryTransport::System)
                    .map(|d| (d.id, d.name, d.percent))
                    .collect();
                if let Ok(mut g) = slot.lock() {
                    *g = Some(list);
                }
                in_flight.store(false, Ordering::Release);
                post(hwnd, WM_PERIPHERAL_NOTICE, 0);
            });
    }

    pub fn peripheral_changed(&mut self) -> Vec<SystemNotice> {
        let Some(next) = self.peripheral_slot.lock().ok().and_then(|mut g| g.take()) else {
            return Vec::new();
        };
        let Some(prev) = self.peripherals.replace(next.clone()) else {
            return Vec::new(); // Seed initial wireless peripherals silently on startup.
        };
        peripheral_changes(&prev, &next)
    }
}

fn apply_brightness_sample(last: &mut Option<u8>, pct: u8) -> Option<SystemNotice> {
    let pct = pct.min(100);
    let prev = last.replace(pct)?;
    (prev != pct).then(|| SystemNotice::brightness(pct))
}

fn peripheral_changes(
    previous: &[(String, String, u8)],
    next: &[(String, String, u8)],
) -> Vec<SystemNotice> {
    let mut out = Vec::new();
    for (id, name, _) in previous {
        if !next.iter().any(|(other_id, _, _)| other_id == id) {
            out.push(SystemNotice::peripheral(false, name, 0));
        }
    }
    for (id, name, pct) in next {
        if !previous.iter().any(|(other_id, _, _)| other_id == id) {
            out.push(SystemNotice::peripheral(true, name, *pct));
        }
    }
    out
}

fn removed_usb_volumes(drives: &mut [Option<String>; 26], mask: u32) -> Vec<SystemNotice> {
    drives
        .iter_mut()
        .enumerate()
        .filter_map(|(i, name)| {
            if mask & (1 << i) == 0 {
                return None;
            }
            name.take()
                .map(|name| SystemNotice::text(NoticeKind::UsbRemoved, if crate::i18n::is_english() { format!("Removed \"{name}\"") } else { format!("已拔出 “{name}”") }))
        })
        .collect()
}

fn network_changes(previous: &[(GUID, String)], next: &[(GUID, String)]) -> Vec<SystemNotice> {
    let mut out = Vec::new();
    for (old, new, kind, verb_zh, verb_en) in [
        (previous, next, NoticeKind::NetworkDisconnected, "已断开", "Disconnected"),
        (next, previous, NoticeKind::NetworkConnected, "已连接", "Connected"),
    ] {
        for (id, name) in old {
            if !new.iter().any(|(other, _)| id == other) {
                let text = if crate::i18n::is_english() {
                    format!("{verb_en} \"{name}\"")
                } else {
                    format!("{verb_zh} “{name}”")
                };
                out.push(SystemNotice::text(kind, text));
            }
        }
    }
    out
}

unsafe fn usb_volume_name(index: usize) -> Option<String> {
    let letter = (b'A' + index as u8) as char;
    let root: Vec<u16> = format!("{letter}:\\\0").encode_utf16().collect();
    let drive_type = GetDriveTypeW(PCWSTR(root.as_ptr()));
    if drive_type != 2 && drive_type != 3 {
        return None;
    }
    let path: Vec<u16> = format!("\\\\.\\{letter}:\0").encode_utf16().collect();
    let handle = CreateFileW(
        PCWSTR(path.as_ptr()),
        0,
        FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
        None,
        OPEN_EXISTING,
        FILE_ATTRIBUTE_NORMAL,
        None,
    )
    .ok()?;
    let query = STORAGE_PROPERTY_QUERY {
        PropertyId: StorageDeviceProperty,
        QueryType: PropertyStandardQuery,
        ..Default::default()
    };
    let mut descriptor = [0u8; 1024];
    let mut returned = 0;
    let ok = DeviceIoControl(
        handle,
        IOCTL_STORAGE_QUERY_PROPERTY,
        Some((&query as *const STORAGE_PROPERTY_QUERY).cast()),
        std::mem::size_of_val(&query) as u32,
        Some(descriptor.as_mut_ptr().cast()),
        descriptor.len() as u32,
        Some(&mut returned),
        None,
    )
    .is_ok();
    let _ = CloseHandle(handle);
    if !ok || returned < std::mem::size_of::<STORAGE_DEVICE_DESCRIPTOR>() as u32 {
        return None;
    }
    let device = std::ptr::read_unaligned(descriptor.as_ptr().cast::<STORAGE_DEVICE_DESCRIPTOR>());
    if device.BusType != BusTypeUsb {
        return None;
    }
    let mut label = [0u16; 261];
    let _ = GetVolumeInformationW(
        PCWSTR(root.as_ptr()),
        Some(&mut label),
        None,
        None,
        None,
        None,
    );
    let end = label.iter().position(|c| *c == 0).unwrap_or(label.len());
    let name = String::from_utf16_lossy(&label[..end]);
    Some(if name.trim().is_empty() {
        if crate::i18n::is_english() {
            format!("USB Drive ({letter}:)")
        } else {
            format!("USB 驱动器 ({letter}:)")
        }
    } else {
        format!("{name} ({letter}:)")
    })
}

fn keyboard_layout_name(hkl: usize) -> Option<String> {
    use windows::Win32::System::Registry::*;
    let high = (hkl >> 16) & 0xffff;
    let klid = if high & 0xf000 == 0xe000 {
        hkl as u32
    } else {
        (hkl & 0xffff) as u32
    };
    let key: Vec<u16> =
        format!("SYSTEM\\CurrentControlSet\\Control\\Keyboard Layouts\\{klid:08X}\0")
            .encode_utf16()
            .collect();
    let mut text = [0u16; 256];
    let mut size = std::mem::size_of_val(&text) as u32;
    unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            PCWSTR(key.as_ptr()),
            w!("Layout Text"),
            RRF_RT_REG_SZ,
            None,
            Some(text.as_mut_ptr().cast()),
            Some(&mut size),
        )
        .ok()
        .ok()?;
    }
    let end = text.iter().position(|c| *c == 0).unwrap_or(text.len());
    (end > 0).then(|| String::from_utf16_lossy(&text[..end]))
}

impl Drop for SystemMonitor {
    fn drop(&mut self) {
        INPUT_HWND.store(0, Ordering::Relaxed);
        unsafe {
            for hook in self.hooks.drain(..) {
                let _ = UnhookWinEvent(hook);
            }
            if !self.keyboard_hook.0.is_null() { let _=UnhookWindowsHookEx(self.keyboard_hook); }
            if let (Some(bar),Some(cookie))=(&self.langbar,self.language_cookie) { let _=bar.UnadviseEventSink(cookie); }
            let _ = DeregisterShellHookWindow(self.hwnd);
            let _ = KillTimer(self.hwnd, TIMER_INPUT_SETTLE);
            let _ = KillTimer(self.hwnd, TIMER_PERIPHERAL_SETTLE);
            if self.brightness_notify != 0 {
                let _ = UnregisterPowerSettingNotification(self.brightness_notify);
                self.brightness_notify = 0;
            }
            if let Some((cp, cookie)) = self.network_subscription.take() {
                let _ = cp.Unadvise(cookie);
            }
            if let Some(volume) = self.volume.take() {
                if let Ok(callback) = self.audio_events.cast::<IAudioEndpointVolumeCallback>() {
                    let _ = volume.UnregisterControlChangeNotify(&callback);
                }
            }
            if let Some(e) = &self.enumerator {
                let _ = e.UnregisterEndpointNotificationCallback(&self.audio_events);
            }
        }
    }
}

pub fn preview_args(args: impl IntoIterator<Item = String>) -> Option<SystemNotice> {
    let mut args = args.into_iter();
    while let Some(arg) = args.next() {
        if arg != "--preview-system" {
            continue;
        }
        let mode = args.next()?;
        let value = args.next();
        return Some(match mode.as_str() {
            "input" => SystemNotice::text(
                NoticeKind::Input,
                value.unwrap_or_else(|| "微信输入法".into()),
            ),
            "volume" => {
                SystemNotice::volume(value.and_then(|v| v.parse().ok()).unwrap_or(65), false)
            }
            "mute" => SystemNotice::volume(0, true),
            "brightness" => {
                SystemNotice::brightness(value.and_then(|v| v.parse().ok()).unwrap_or(75))
            }
            "caps-on" => SystemNotice::capslock(true),
            "caps-off" => SystemNotice::capslock(false),
            "bt-in" | "bt-out" => {
                let connected = mode == "bt-in";
                let name = value.unwrap_or_else(|| "AirPods Pro".into());
                SystemNotice::peripheral(connected, &name, if connected { 85 } else { 0 })
            }
            "usb-in" | "usb-out" => {
                let inserted = mode == "usb-in";
                SystemNotice::text(
                    if inserted {
                        NoticeKind::UsbInserted
                    } else {
                        NoticeKind::UsbRemoved
                    },
                    format!(
                        "{} “{}”",
                        if inserted { "已插入" } else { "已拔出" },
                        value.unwrap_or_else(|| "测试U盘 (E:)".into())
                    ),
                )
            }
            "network-on" | "network-off" => {
                let connected = mode == "network-on";
                SystemNotice::text(
                    if connected {
                        NoticeKind::NetworkConnected
                    } else {
                        NoticeKind::NetworkDisconnected
                    },
                    format!(
                        "{} “{}”",
                        if connected { "已连接" } else { "已断开" },
                        value.unwrap_or_else(|| "测试 Wi-Fi".into())
                    ),
                )
            }
            _ => return None,
        });
    }
    None
}
pub fn send_preview(notice: &SystemNotice) {
    if let Ok(bytes) = serde_json::to_vec(notice) {
        unsafe {
            if let Ok(hwnd) = FindWindowW(w!("Wacisland_MainPill_Class"), None) {
                let data = COPYDATASTRUCT {
                    dwData: COPY_NOTICE,
                    cbData: bytes.len() as u32,
                    lpData: bytes.as_ptr().cast_mut().cast(),
                };
                let _ = SendMessageTimeoutW(
                    hwnd,
                    WM_COPYDATA,
                    WPARAM(0),
                    LPARAM((&data as *const COPYDATASTRUCT) as isize),
                    SMTO_ABORTIFHUNG,
                    2000,
                    None,
                );
            }
        }
    }
}
pub unsafe fn receive_preview(data: LPARAM) -> Option<SystemNotice> {
    let data = (data.0 as *const COPYDATASTRUCT).as_ref()?;
    if data.dwData != COPY_NOTICE || data.cbData == 0 || data.cbData > 4096 || data.lpData.is_null()
    {
        return None;
    }
    let mut notice: SystemNotice = serde_json::from_slice(std::slice::from_raw_parts(
        data.lpData.cast(),
        data.cbData as usize,
    ))
    .ok()?;
    notice.text = notice
        .text
        .chars()
        .filter(|c| !c.is_control())
        .take(160)
        .collect();
    notice.percent = notice.percent.min(100);
    Some(notice)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn usb_removal_keeps_cached_names_handles_multiple_volumes_and_deduplicates() {
        let mut drives = std::array::from_fn(|_| None);
        drives[4] = Some("我的U盘 (E:)".into());
        drives[5] = Some("备份 (F:)".into());
        let mask = (1 << 4) | (1 << 5) | (1 << 6);
        let removed = removed_usb_volumes(&mut drives, mask);
        assert_eq!(removed.len(), 2);
        assert!(removed[0].text.contains("我的U盘 (E:)"));
        assert!(removed[1].text.contains("备份 (F:)"));
        assert!(removed_usb_volumes(&mut drives, mask).is_empty());
    }

    #[test]
    fn network_events_preserve_removed_names_and_distinguish_multiple_connections() {
        let a = GUID::from_u128(1);
        let b = GUID::from_u128(2);
        let before = vec![(a, "家里的 Wi-Fi".into()), (b, "以太网".into())];
        assert!(network_changes(&before, &before).is_empty());
        let notices = network_changes(&before, &[(b, "以太网".into())]);
        assert_eq!(notices.len(), 1);
        assert_eq!(notices[0].kind, NoticeKind::NetworkDisconnected);
        assert!(notices[0].text.contains("家里的 Wi-Fi"));
        assert!(network_changes(&before, &[(a, "重命名".into()), (b, "以太网".into())]).is_empty());
        let switched = network_changes(&[(a, "旧网络".into())], &[(b, "新网络".into())]);
        assert_eq!(
            switched.iter().map(|n| n.kind).collect::<Vec<_>>(),
            [
                NoticeKind::NetworkDisconnected,
                NoticeKind::NetworkConnected
            ]
        );
    }

    #[test]
    fn brightness_seeding_suppresses_initial_and_emits_changes() {
        let mut last = None;
        assert!(apply_brightness_sample(&mut last, 60).is_none());
        assert!(apply_brightness_sample(&mut last, 60).is_none());
        let n = apply_brightness_sample(&mut last, 85).unwrap();
        assert_eq!(n.kind, NoticeKind::Brightness);
        assert_eq!(n.percent, 85);
        assert_eq!(n.icon(), IconKind::Sun);
    }

    #[test]
    fn peripheral_changes_detect_connect_and_disconnect_with_battery() {
        let before = vec![("bt:1".into(), "AirPods Pro".into(), 82)];
        let after = vec![("24g:2".into(), "ROG 鼠标".into(), 91)];
        let notices = peripheral_changes(&before, &after);
        assert_eq!(notices.len(), 2);
        assert_eq!(notices[0].kind, NoticeKind::PeripheralDisconnected);
        assert!(notices[0].text.contains("AirPods Pro"));
        assert_eq!(notices[1].kind, NoticeKind::PeripheralConnected);
        assert!(notices[1].text.contains("ROG 鼠标") && notices[1].text.contains("91%"));
    }

    #[test]
    fn explicit_previews_are_bounded_and_volume_handles_mute_and_limits() {
        for mode in [
            "input",
            "volume",
            "mute",
            "brightness",
            "caps-on",
            "caps-off",
            "bt-in",
            "bt-out",
            "usb-in",
            "usb-out",
            "network-on",
            "network-off",
        ] {
            let notice =
                preview_args(["app", "--preview-system", mode].map(str::to_owned)).unwrap();
            let bytes = serde_json::to_vec(&notice).unwrap();
            let data = COPYDATASTRUCT {
                dwData: COPY_NOTICE,
                cbData: bytes.len() as u32,
                lpData: bytes.as_ptr().cast_mut().cast(),
            };
            let received =
                unsafe { receive_preview(LPARAM((&data as *const COPYDATASTRUCT) as isize)) }
                    .unwrap();
            assert_eq!(received, notice);
        }
        assert!(preview_args(["--preview-system", "invalid"].map(str::to_owned)).is_none());
        assert_eq!(SystemNotice::volume(255, false).percent, 100);
        assert_eq!(SystemNotice::volume(70, true).icon(), IconKind::VolumeMuted);
        let long = SystemNotice::text(NoticeKind::Input, "字\n".repeat(300));
        assert_eq!(long.text.chars().count(), 160);
        assert!(!long.text.contains('\n'));
        assert!(unsafe { receive_preview(LPARAM(0)) }.is_none());
        let invalid = COPYDATASTRUCT {
            dwData: COPY_NOTICE,
            cbData: 4097,
            lpData: std::ptr::null_mut(),
        };
        assert!(
            unsafe { receive_preview(LPARAM((&invalid as *const COPYDATASTRUCT) as isize)) }
                .is_none()
        );
    }
}
