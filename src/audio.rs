use std::f32::consts::PI;
use std::sync::{
    atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering},
    Arc, Mutex, OnceLock,
};
use std::thread;
use std::time::{Duration, Instant};

use windows::core::{implement, Result, GUID, HRESULT, PCWSTR};
use windows::Win32::Media::Audio::{
    eCommunications, eConsole, eMultimedia, eRender, EDataFlow, ERole, IAudioCaptureClient,
    IAudioClient, IMMDeviceEnumerator, IMMNotificationClient, IMMNotificationClient_Impl,
    MMDeviceEnumerator, AUDCLNT_BUFFERFLAGS_SILENT, AUDCLNT_SHAREMODE_SHARED,
    AUDCLNT_STREAMFLAGS_LOOPBACK, DEVICE_STATE, DEVICE_STATE_ACTIVE, WAVEFORMATEX,
};
use windows::Win32::System::Com::StructuredStorage::PropVariantClear;
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, CLSCTX_ALL,
    COINIT_MULTITHREADED, STGM_READ,
};
use windows::Win32::UI::Shell::PropertiesSystem::PROPERTYKEY;

use crate::logger;

pub const SPECTRUM_BANDS: usize = 5;
pub const VOCAL_RING_CAPACITY: usize = 900;
const VOCAL_EMIT_INTERVAL: Duration = Duration::from_millis(100);
const FFT_SIZE: usize = 2048;
const WAVE_FORMAT_PCM: u16 = 1;
const WAVE_FORMAT_IEEE_FLOAT: u16 = 3;
const WAVE_FORMAT_EXTENSIBLE: u16 = 0xFFFE;
const SUBTYPE_PCM: GUID = GUID::from_u128(0x00000001_0000_0010_8000_00aa00389b71);
const SUBTYPE_IEEE_FLOAT: GUID = GUID::from_u128(0x00000003_0000_0010_8000_00aa00389b71);
// 避免 SMTC 播放/暂停抖动时高频拆建 WASAPI/COM 会话
const SUSPEND_GRACE: Duration = Duration::from_secs(3);
const OPEN_RETRY_MIN: Duration = Duration::from_millis(400);
const OPEN_RETRY_MAX: Duration = Duration::from_secs(5);
const MAX_PACKETS_PER_TICK: usize = 64;
const WASAPI_THREAD_STACK_BYTES: usize = 1024 * 1024;

/// 仅在音频服务重启或 COM RPC 断线时重建枚举器，避免无设备/独占模式反复拆建
pub(crate) fn is_audio_service_disconnect(err: &windows::core::Error) -> bool {
    let code = err.code().0 as u32;
    code == 0x8889_0010
        || (code & 0xFFFF_0000) == 0x8001_0000
        || matches!(code, 0x8007_06BA | 0x8007_06BE | 0x8007_06BF)
}

fn next_retry_delay(current: Duration) -> Duration {
    current.saturating_mul(2).min(OPEN_RETRY_MAX)
}

/// 10Hz 人声活动特征帧（每 100ms 采样一次，供歌词声学自动对齐使用）
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct VocalFrame {
    pub timestamp_ms: u64,
    pub rms: f32,
    pub vocal_ratio: f32,
    pub mid_side_ratio: f32,
    pub flatness: f32,
}

struct VocalRing {
    buf: Box<[VocalFrame]>,
    head: usize,
    len: usize,
}

impl VocalRing {
    fn new() -> Self {
        Self { buf: vec![VocalFrame::default(); VOCAL_RING_CAPACITY].into_boxed_slice(), head: 0, len: 0 }
    }

    #[inline]
    fn push(&mut self, frame: VocalFrame) {
        self.buf[self.head] = frame;
        self.head = (self.head + 1) % self.buf.len();
        self.len = (self.len + 1).min(self.buf.len());
    }

    fn snapshot(&self) -> Vec<VocalFrame> {
        let cap = self.buf.len();
        let start = if self.len < cap { 0 } else { self.head };
        (0..self.len).map(|i| self.buf[(start + i) % cap]).collect()
    }
}

const VOCAL_CONSUMER_TIMEOUT_MS: u64 = 7_000;

static VOCAL_CAPTURE_ENABLED: AtomicBool = AtomicBool::new(false);
static VOCAL_CONSUMER_LAST_MS: AtomicU64 = AtomicU64::new(0);
static VOCAL_RING: OnceLock<Mutex<VocalRing>> = OnceLock::new();
static VOCAL_EPOCH: OnceLock<Instant> = OnceLock::new();
static WASAPI_WORKER: OnceLock<Mutex<Option<thread::Thread>>> = OnceLock::new();

#[inline]
fn vocal_epoch_ms() -> u64 {
    (VOCAL_EPOCH.get_or_init(Instant::now).elapsed().as_millis() as u64).max(1)
}

#[inline]
fn vocal_consumer_is_alive() -> bool {
    let last = VOCAL_CONSUMER_LAST_MS.load(Ordering::Acquire);
    last > 0 && vocal_epoch_ms().saturating_sub(last) <= VOCAL_CONSUMER_TIMEOUT_MS
}

fn wake_wasapi_worker() {
    if let Some(worker_lock) = WASAPI_WORKER.get() {
        if let Ok(guard) = worker_lock.lock() {
            if let Some(t) = guard.as_ref() {
                t.unpark();
            }
        }
    }
}

/// 灵动岛可见帧刷新 VAD 消费端心跳（不论 vad_eligible），超 7s 无心跳时纯 VAD 自动休眠 WASAPI
pub fn touch_vocal_consumer() {
    let now_ms = vocal_epoch_ms();
    let prev = VOCAL_CONSUMER_LAST_MS.swap(now_ms, Ordering::AcqRel);
    if VOCAL_CAPTURE_ENABLED.load(Ordering::Acquire)
        && (prev == 0 || now_ms.saturating_sub(prev) > VOCAL_CONSUMER_TIMEOUT_MS)
    {
        wake_wasapi_worker();
    }
}

pub fn set_vocal_capture_enabled(enabled: bool) {
    if enabled {
        VOCAL_CONSUMER_LAST_MS.store(vocal_epoch_ms(), Ordering::Release);
    }
    let prev = VOCAL_CAPTURE_ENABLED.swap(enabled, Ordering::AcqRel);
    if enabled && !prev {
        wake_wasapi_worker();
    }
}

#[inline]
pub fn is_vocal_capture_enabled() -> bool {
    VOCAL_CAPTURE_ENABLED.load(Ordering::Acquire)
}

pub fn snapshot_vocal_frames() -> Vec<VocalFrame> {
    VOCAL_RING.get().and_then(|r| r.lock().ok().map(|g| g.snapshot())).unwrap_or_default()
}

pub fn clear_vocal_frames() {
    if let Some(Ok(mut g)) = VOCAL_RING.get().map(|r| r.lock()) {
        g.head = 0;
        g.len = 0;
    }
}

#[inline]
fn push_vocal_frame_nonblocking(frame: VocalFrame) {
    if let Ok(mut g) = VOCAL_RING.get_or_init(|| Mutex::new(VocalRing::new())).try_lock() {
        g.push(frame);
    }
}

/// 基于现有 FFT 复谱计算人声频段占比（300-3400Hz / 80-11000Hz）与频谱平坦度
fn compute_vocal_spectral_features(re: &[f32], im: &[f32], bin_hz: f32) -> (f32, f32) {
    let half = (re.len() / 2).min(im.len() / 2);
    if half < 4 || !bin_hz.is_finite() || bin_hz <= 0.0 {
        return (0.0, 1.0);
    }
    let full_b0 = ((80.0 / bin_hz).floor() as usize).clamp(1, half - 1);
    let full_b1 = ((11_000.0 / bin_hz).ceil() as usize).clamp(full_b0 + 1, half);
    let vocal_b0 = ((300.0 / bin_hz).floor() as usize).clamp(full_b0, half - 1);
    let vocal_b1 = ((3_400.0 / bin_hz).ceil() as usize).clamp(vocal_b0 + 1, full_b1);

    let (mut full_power, mut vocal_power, mut vocal_log_sum, mut vocal_bins) = (0.0f64, 0.0f64, 0.0f64, 0usize);
    for k in full_b0..full_b1 {
        let p = (re[k] as f64).powi(2) + (im[k] as f64).powi(2);
        if !p.is_finite() { continue; }
        full_power += p;
        if k >= vocal_b0 && k < vocal_b1 {
            vocal_power += p;
            vocal_log_sum += (p + 1e-12).ln();
            vocal_bins += 1;
        }
    }
    if full_power <= 1e-10 || vocal_bins == 0 {
        return (0.0, 1.0);
    }
    let vocal_ratio = (vocal_power / full_power).clamp(0.0, 1.0) as f32;
    let arith = vocal_power / (vocal_bins as f64);
    let flatness = if arith <= 1e-12 {
        1.0
    } else {
        ((vocal_log_sum / (vocal_bins as f64)).exp() / (arith + 1e-12)).clamp(0.0, 1.0) as f32
    };
    (vocal_ratio, flatness)
}

struct VocalAccumulator {
    mid_sq_sum: f64,
    side_sq_sum: f64,
    frame_count: usize,
    has_stereo: bool,
    last_vocal_ratio: f32,
    last_flatness: f32,
    last_emit: Instant,
    was_enabled: bool,
}

impl VocalAccumulator {
    fn new() -> Self {
        Self {
            mid_sq_sum: 0.0, side_sq_sum: 0.0, frame_count: 0, has_stereo: false,
            last_vocal_ratio: 0.0, last_flatness: 1.0, last_emit: Instant::now(), was_enabled: false,
        }
    }

    #[inline]
    fn reset_window(&mut self, now: Instant) {
        self.mid_sq_sum = 0.0;
        self.side_sq_sum = 0.0;
        self.frame_count = 0;
        self.has_stereo = false;
        self.last_emit = now;
    }

    #[inline]
    fn add_sample(&mut self, mid: f32, side: f32, stereo: bool) {
        self.mid_sq_sum += (mid as f64) * (mid as f64);
        if stereo {
            self.side_sq_sum += (side as f64) * (side as f64);
            self.has_stereo = true;
        }
        self.frame_count += 1;
    }

    #[inline]
    fn is_emit_due(&self, now: Instant) -> bool {
        now.saturating_duration_since(self.last_emit) >= VOCAL_EMIT_INTERVAL
    }

    fn maybe_emit(&mut self, now: Instant) {
        if !self.is_emit_due(now) {
            return;
        }
        let (rms, mid_side_ratio, vocal_ratio, flatness) = if self.frame_count == 0 {
            (0.0, 0.0, 0.0, 1.0)
        } else {
            let raw_rms = (self.mid_sq_sum / (self.frame_count as f64)).sqrt() as f32;
            let rms = if raw_rms.is_finite() { raw_rms } else { 0.0 };
            let total_ms = self.mid_sq_sum + self.side_sq_sum;
            let ms = if total_ms <= 1e-12 { 0.0 } else if self.has_stereo { (self.mid_sq_sum / total_ms).clamp(0.0, 1.0) as f32 } else { 0.5 };
            let (vr, fl) = if rms <= 1e-5 { (0.0, 1.0) } else { (self.last_vocal_ratio, self.last_flatness) };
            (rms, ms, vr, fl)
        };
        let ts = VOCAL_EPOCH.get_or_init(Instant::now).elapsed().as_millis() as u64;
        push_vocal_frame_nonblocking(VocalFrame { timestamp_ms: ts, rms, vocal_ratio, mid_side_ratio, flatness });
        self.reset_window(now);
    }
}

pub struct AudioSpectrum {
    bands: Arc<[AtomicU32; SPECTRUM_BANDS]>,
    active: Arc<AtomicBool>,
    stop: Arc<AtomicBool>,
    worker: Option<thread::Thread>,
}

impl AudioSpectrum {
    pub fn start() -> Self {
        let bands = Arc::new([
            AtomicU32::new(0.0f32.to_bits()),
            AtomicU32::new(0.0f32.to_bits()),
            AtomicU32::new(0.0f32.to_bits()),
            AtomicU32::new(0.0f32.to_bits()),
            AtomicU32::new(0.0f32.to_bits()),
        ]);
        let active = Arc::new(AtomicBool::new(false));
        let stop = Arc::new(AtomicBool::new(false));
        let b_clone = Arc::clone(&bands);
        let a_clone = Arc::clone(&active);
        let s_clone = Arc::clone(&stop);

        let worker = thread::Builder::new()
            .name("wacisland-wasapi".into())
            .stack_size(WASAPI_THREAD_STACK_BYTES)
            .spawn(move || {
                wasapi_worker(b_clone, a_clone, s_clone);
            })
            .ok()
            .map(|handle| handle.thread().clone());

        if let Some(ref t) = worker {
            if let Ok(mut g) = WASAPI_WORKER.get_or_init(|| Mutex::new(None)).lock() {
                *g = Some(t.clone());
            }
        }

        Self {
            bands,
            active,
            stop,
            worker,
        }
    }

    pub fn set_active(&self, enabled: bool) {
        let prev = self.active.swap(enabled, Ordering::Release);
        if prev != enabled {
            if let Some(worker) = &self.worker {
                worker.unpark();
            }
            if !enabled {
                for b in self.bands.iter() {
                    b.store(0.0f32.to_bits(), Ordering::Relaxed);
                }
            }
        }
    }

    #[inline]
    pub fn levels(&self) -> [f32; SPECTRUM_BANDS] {
        [
            f32::from_bits(self.bands[0].load(Ordering::Relaxed)),
            f32::from_bits(self.bands[1].load(Ordering::Relaxed)),
            f32::from_bits(self.bands[2].load(Ordering::Relaxed)),
            f32::from_bits(self.bands[3].load(Ordering::Relaxed)),
            f32::from_bits(self.bands[4].load(Ordering::Relaxed)),
        ]
    }
}

impl Drop for AudioSpectrum {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(worker_lock) = WASAPI_WORKER.get() {
            if let Ok(mut g) = worker_lock.lock() {
                *g = None;
            }
        }
        if let Some(worker) = &self.worker {
            worker.unpark();
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AudioOutputDevice {
    pub id: String,
    pub name: String,
    pub is_default: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AudioOutputSwitchResult {
    pub device_name: String,
    pub device_count: usize,
    pub switched: bool,
}

const CLSID_POLICY_CONFIG_CLIENT: GUID =
    GUID::from_u128(0x870af99c_171d_4f9e_af0d_e63df40c2bc9);
const IID_IPOLICY_CONFIG: GUID =
    GUID::from_u128(0xf8679f50_850a_41cf_9c72_430f290290c8);
const PKEY_DEVICE_FRIENDLY_NAME: PROPERTYKEY = PROPERTYKEY {
    fmtid: GUID::from_u128(0xa45c254e_df1c_4efd_8020_67d146a850e0),
    pid: 14,
};

#[repr(C)]
struct IPolicyConfigVtbl {
    query_interface: usize,
    add_ref: usize,
    release: unsafe extern "system" fn(*mut std::ffi::c_void) -> u32,
    _slots_3_to_12: [usize; 10],
    set_default_endpoint: unsafe extern "system" fn(
        *mut std::ffi::c_void,
        PCWSTR,
        ERole,
    ) -> HRESULT,
}

#[repr(C)]
struct RawPolicyConfig {
    vtbl: *const IPolicyConfigVtbl,
}

fn with_com_initialized<T>(f: impl FnOnce() -> T) -> T {
    let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
    let need_uninit = hr.is_ok();
    let out = f();
    if need_uninit {
        unsafe {
            CoUninitialize();
        }
    }
    out
}

pub fn list_active_audio_outputs() -> Vec<AudioOutputDevice> {
    with_com_initialized(|| unsafe {
        let Ok(enumerator): Result<IMMDeviceEnumerator> =
            CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)
        else {
            return Vec::new();
        };
        let default_id = enumerator
            .GetDefaultAudioEndpoint(eRender, eConsole)
            .ok()
            .and_then(|dev| {
                let pw = dev.GetId().ok()?;
                let s = pw.to_string().ok();
                CoTaskMemFree(Some(pw.0 as *const _));
                s
            })
            .unwrap_or_default();

        let Ok(collection) = enumerator.EnumAudioEndpoints(eRender, DEVICE_STATE_ACTIVE) else {
            return Vec::new();
        };
        let count = collection.GetCount().unwrap_or(0);
        let mut out = Vec::with_capacity(count as usize);
        for i in 0..count {
            let Ok(dev) = collection.Item(i) else {
                continue;
            };
            let id = match dev.GetId() {
                Ok(pw) => {
                    let s = pw.to_string().unwrap_or_default();
                    CoTaskMemFree(Some(pw.0 as *const _));
                    s
                }
                Err(_) => continue,
            };
            if id.is_empty() {
                continue;
            }
            let name = dev
                .OpenPropertyStore(STGM_READ)
                .ok()
                .and_then(|store| {
                    let mut prop = store.GetValue(&PKEY_DEVICE_FRIENDLY_NAME).ok()?;
                    let text = prop.to_string();
                    let _ = PropVariantClear(&mut prop);
                    let trimmed = text.trim();
                    if trimmed.is_empty() {
                        None
                    } else {
                        Some(trimmed.to_string())
                    }
                })
                .unwrap_or_else(|| format!("Audio {}", i + 1));
            let is_default = !default_id.is_empty() && id.eq_ignore_ascii_case(&default_id);
            out.push(AudioOutputDevice {
                id,
                name,
                is_default,
            });
        }
        out
    })
}

pub fn set_default_audio_output(device_id: &str) -> bool {
    if device_id.is_empty() {
        return false;
    }
    let wide: Vec<u16> = device_id.encode_utf16().chain(std::iter::once(0)).collect();
    with_com_initialized(|| unsafe {
        let mut raw: *mut std::ffi::c_void = std::ptr::null_mut();
        let hr = windows::Win32::System::Com::CoCreateInstance(
            &CLSID_POLICY_CONFIG_CLIENT,
            None,
            CLSCTX_ALL,
        )
        .and_then(|unk: windows::core::IUnknown| {
            use windows::core::Interface;
            let qhr = (unk.vtable().QueryInterface)(
                unk.as_raw(),
                &IID_IPOLICY_CONFIG,
                &mut raw,
            );
            qhr.ok()
        });
        if hr.is_err() || raw.is_null() {
            return false;
        }
        let cfg = &*(raw as *const RawPolicyConfig);
        let vtbl = &*cfg.vtbl;
        let mut ok = true;
        for role in [eConsole, eMultimedia, eCommunications] {
            if (vtbl.set_default_endpoint)(raw, PCWSTR(wide.as_ptr()), role).is_err() {
                ok = false;
            }
        }
        (vtbl.release)(raw);
        ok
    })
}

pub fn cycle_default_audio_output() -> Option<AudioOutputSwitchResult> {
    let devices = list_active_audio_outputs();
    if devices.is_empty() {
        return None;
    }
    if devices.len() == 1 {
        return Some(AudioOutputSwitchResult {
            device_name: devices[0].name.clone(),
            device_count: 1,
            switched: false,
        });
    }
    let cur_idx = devices.iter().position(|d| d.is_default).unwrap_or(0);
    let next = &devices[(cur_idx + 1) % devices.len()];
    let ok = set_default_audio_output(&next.id);
    if ok {
        logger::info(
            "AUDIO",
            &format!(
                "Switched default output -> {} ({}/{})",
                next.name,
                ((cur_idx + 1) % devices.len()) + 1,
                devices.len()
            ),
        );
    } else {
        logger::warn(
            "AUDIO",
            &format!("Failed to switch default output -> {}", next.name),
        );
    }
    Some(AudioOutputSwitchResult {
        device_name: next.name.clone(),
        device_count: devices.len(),
        switched: ok,
    })
}

#[implement(IMMNotificationClient)]
struct DefaultOutputNotification {
    changed: Arc<AtomicBool>,
    worker: thread::Thread,
}

impl IMMNotificationClient_Impl for DefaultOutputNotification_Impl {
    fn OnDefaultDeviceChanged(&self, flow: EDataFlow, role: ERole, _: &PCWSTR) -> Result<()> {
        if flow == eRender && role == eConsole {
            self.changed.store(true, Ordering::Release);
            self.worker.unpark();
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

struct ComGuard;

impl ComGuard {
    fn init_mta() -> Option<Self> {
        unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }
            .is_ok()
            .then_some(Self)
    }
}

impl Drop for ComGuard {
    fn drop(&mut self) {
        unsafe {
            CoUninitialize();
        }
    }
}

struct EndpointNotifications {
    enumerator: IMMDeviceEnumerator,
    callback: IMMNotificationClient,
}

impl EndpointNotifications {
    fn register(enumerator: &IMMDeviceEnumerator, changed: Arc<AtomicBool>) -> Result<Self> {
        let callback = DefaultOutputNotification {
            changed,
            worker: thread::current(),
        }
        .into();
        unsafe {
            enumerator.RegisterEndpointNotificationCallback(&callback)?;
            Ok(Self {
                enumerator: enumerator.clone(),
                callback,
            })
        }
    }
}

impl Drop for EndpointNotifications {
    fn drop(&mut self) {
        unsafe {
            let _ = self.enumerator.UnregisterEndpointNotificationCallback(&self.callback);
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SampleFmt {
    F32,
    I16,
    I32,
}

enum OpenError {
    ServiceLost,
    UnsupportedFormat {
        tag: u16,
        bits: u16,
        channels: u16,
        block_align: u16,
    },
    Unavailable,
}

struct CaptureSession {
    // 子服务必须先于父对象 IAudioClient 释放，保证 COM 销毁顺序安全
    capture: IAudioCaptureClient,
    client: IAudioClient,
    channels: usize,
    sample_rate: u32,
    block_align: usize,
    fmt: SampleFmt,
}

impl CaptureSession {
    fn open(enumerator: &IMMDeviceEnumerator) -> std::result::Result<Self, OpenError> {
        let map_err = |err: windows::core::Error| {
            if is_audio_service_disconnect(&err) {
                OpenError::ServiceLost
            } else {
                OpenError::Unavailable
            }
        };
        unsafe {
            let device = enumerator
                .GetDefaultAudioEndpoint(eRender, eConsole)
                .map_err(map_err)?;
            let client: IAudioClient = device.Activate(CLSCTX_ALL, None).map_err(map_err)?;
            let fmt_ptr = client.GetMixFormat().map_err(map_err)?;
            if fmt_ptr.is_null() {
                return Err(OpenError::Unavailable);
            }
            let wf: WAVEFORMATEX = *fmt_ptr;
            let Some(fmt) = detect_sample_fmt(fmt_ptr, &wf) else {
                let tag = wf.wFormatTag;
                let bits = wf.wBitsPerSample;
                let channels = wf.nChannels;
                let block_align = wf.nBlockAlign;
                CoTaskMemFree(Some(fmt_ptr as *const _));
                return Err(OpenError::UnsupportedFormat {
                    tag,
                    bits,
                    channels,
                    block_align,
                });
            };
            let channels = wf.nChannels as usize;
            let sample_rate = wf.nSamplesPerSec.max(8000);
            let block_align = wf.nBlockAlign as usize;

            let init_res = client.Initialize(
                AUDCLNT_SHAREMODE_SHARED,
                AUDCLNT_STREAMFLAGS_LOOPBACK,
                250_000,
                0,
                fmt_ptr,
                None,
            );
            CoTaskMemFree(Some(fmt_ptr as *const _));
            init_res.map_err(map_err)?;

            let capture: IAudioCaptureClient = client.GetService().map_err(map_err)?;
            client.Start().map_err(map_err)?;

            logger::info(
                "AUDIO",
                &format!(
                    "WASAPI loopback started: {} Hz, {} ch, fmt={}",
                    sample_rate,
                    channels,
                    match fmt {
                        SampleFmt::F32 => "f32",
                        SampleFmt::I16 => "i16",
                        SampleFmt::I32 => "i32",
                    }
                ),
            );

            Ok(Self {
                capture,
                client,
                channels,
                sample_rate,
                block_align,
                fmt,
            })
        }
    }
}

impl Drop for CaptureSession {
    fn drop(&mut self) {
        unsafe {
            let _ = self.client.Stop();
            let _ = self.client.Reset();
        }
    }
}

fn should_suspend_session(idle_since: Option<Instant>, now: Instant) -> bool {
    idle_since.is_some_and(|since| now.saturating_duration_since(since) >= SUSPEND_GRACE)
}

unsafe fn drain_pending_packets(capture: &IAudioCaptureClient) {
    for _ in 0..32 {
        let Ok(packet_frames) = capture.GetNextPacketSize() else {
            break;
        };
        if packet_frames == 0 {
            break;
        }
        let mut data_ptr: *mut u8 = std::ptr::null_mut();
        let mut num_frames: u32 = 0;
        let mut flags: u32 = 0;
        if capture
            .GetBuffer(&mut data_ptr, &mut num_frames, &mut flags, None, None)
            .is_err()
        {
            break;
        }
        if capture.ReleaseBuffer(num_frames).is_err() {
            break;
        }
    }
}

unsafe fn detect_sample_fmt(ptr: *const WAVEFORMATEX, wf: &WAVEFORMATEX) -> Option<SampleFmt> {
    let channels = wf.nChannels as usize;
    let block_align = wf.nBlockAlign as usize;
    if channels == 0 {
        return None;
    }
    let fits_32 = wf.wBitsPerSample == 32 && block_align >= channels.saturating_mul(4);
    let fits_16 = wf.wBitsPerSample == 16 && block_align >= channels.saturating_mul(2);
    match wf.wFormatTag {
        WAVE_FORMAT_IEEE_FLOAT => fits_32.then_some(SampleFmt::F32),
        WAVE_FORMAT_PCM => {
            if fits_16 {
                Some(SampleFmt::I16)
            } else if fits_32 {
                Some(SampleFmt::I32)
            } else {
                None
            }
        }
        WAVE_FORMAT_EXTENSIBLE if wf.cbSize >= 22 => {
            let sub = std::ptr::read_unaligned((ptr as *const u8).add(24) as *const GUID);
            if sub == SUBTYPE_IEEE_FLOAT {
                fits_32.then_some(SampleFmt::F32)
            } else if sub == SUBTYPE_PCM {
                if fits_16 {
                    Some(SampleFmt::I16)
                } else if fits_32 {
                    Some(SampleFmt::I32)
                } else {
                    None
                }
            } else {
                None
            }
        }
        _ => None,
    }
}

fn wasapi_worker(
    bands_out: Arc<[AtomicU32; SPECTRUM_BANDS]>,
    active: Arc<AtomicBool>,
    stop: Arc<AtomicBool>,
) {
    logger::ensure_thread_stack_guarantee();
    // _com_guard 必须声明在所有 COM 句柄之前，保证逆序 drop 时最后才 CoUninitialize
    let Some(_com_guard) = ComGuard::init_mta() else {
        return;
    };

    let mut hann = vec![0.0f32; FFT_SIZE];
    for (i, w) in hann.iter_mut().enumerate() {
        *w = 0.5 * (1.0 - (2.0 * PI * (i as f32) / (FFT_SIZE as f32 - 1.0)).cos());
    }
    let twiddles: Vec<_> = (0..FFT_SIZE / 2)
        .map(|i| (-2.0 * PI * i as f32 / FFT_SIZE as f32).sin_cos())
        .collect();
    let mut ring = vec![0.0f32; FFT_SIZE];
    let mut ring_pos = 0usize;
    let mut re = vec![0.0f32; FFT_SIZE];
    let mut im = vec![0.0f32; FFT_SIZE];
    let mut smooth = [0.0f32; SPECTRUM_BANDS];
    let mut peak_agc = 0.18f32;
    let mut vocal_acc = VocalAccumulator::new();

    let mut enumerator: Option<IMMDeviceEnumerator> = None;
    let mut notifications: Option<EndpointNotifications> = None;
    let mut session: Option<CaptureSession> = None;
    let output_changed = Arc::new(AtomicBool::new(false));
    let mut next_registration = Instant::now();
    let mut idle_since: Option<Instant> = None;
    let mut retry_delay = OPEN_RETRY_MIN;
    let mut warned_unsupported = false;

    while !stop.load(Ordering::Acquire) {
        let spec_active = active.load(Ordering::Acquire);
        let vocal_enabled = VOCAL_CAPTURE_ENABLED.load(Ordering::Acquire) && vocal_consumer_is_alive();
        let need_capture = spec_active || vocal_enabled;
        if !need_capture {
            for band in bands_out.iter() {
                band.store(0.0f32.to_bits(), Ordering::Relaxed);
            }
            if session.is_some() {
                let now = Instant::now();
                let since = *idle_since.get_or_insert(now);
                if output_changed.swap(false, Ordering::AcqRel)
                    || should_suspend_session(Some(since), now)
                {
                    session = None;
                    idle_since = None;
                    logger::info("AUDIO", "WASAPI loopback suspended (idle/paused)");
                } else {
                    let remain = SUSPEND_GRACE.saturating_sub(now.saturating_duration_since(since));
                    if !active.load(Ordering::Acquire)
                        && !(VOCAL_CAPTURE_ENABLED.load(Ordering::Acquire) && vocal_consumer_is_alive())
                        && !stop.load(Ordering::Acquire)
                    {
                        thread::park_timeout(remain.min(Duration::from_millis(250)));
                    }
                    continue;
                }
            }
            if !active.load(Ordering::Acquire)
                && !(VOCAL_CAPTURE_ENABLED.load(Ordering::Acquire) && vocal_consumer_is_alive())
                && !stop.load(Ordering::Acquire)
            {
                thread::park();
            }
            continue;
        }
        if !spec_active {
            // 仅 VAD 模式保持频谱原子值为 0，避免残留旧柱状能量
            for band in bands_out.iter() {
                band.store(0.0f32.to_bits(), Ordering::Relaxed);
            }
        }

        if enumerator.is_none() {
            enumerator =
                unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) }.ok();
            if enumerator.is_none() {
                let wait = retry_delay;
                retry_delay = next_retry_delay(retry_delay);
                thread::park_timeout(wait);
                continue;
            }
        }

        if notifications.is_none() && Instant::now() >= next_registration {
            if let Some(ref enum_ref) = enumerator {
                match EndpointNotifications::register(enum_ref, Arc::clone(&output_changed)) {
                    Ok(subscription) => {
                        notifications = Some(subscription);
                        output_changed.store(true, Ordering::Release);
                    }
                    Err(err) => {
                        logger::warn(
                            "AUDIO",
                            &format!("WASAPI device notifications unavailable: {err}"),
                        );
                        if is_audio_service_disconnect(&err) {
                            enumerator = None;
                        }
                        next_registration = Instant::now() + Duration::from_secs(5);
                    }
                }
            }
        }

        if output_changed.swap(false, Ordering::AcqRel) {
            retry_delay = OPEN_RETRY_MIN;
            warned_unsupported = false;
            if session.take().is_some() {
                idle_since = None;
                logger::info("AUDIO", "Default audio output changed; reopening WASAPI loopback");
            }
        }

        if idle_since.take().is_some() {
            if let Some(ref cap) = session {
                unsafe {
                    drain_pending_packets(&cap.capture);
                }
                ring.fill(0.0);
                ring_pos = 0;
                smooth = [0.0; SPECTRUM_BANDS];
                peak_agc = 0.18;
                vocal_acc.reset_window(Instant::now());
            }
        }

        if session.is_none() {
            for band in bands_out.iter() {
                band.store(0.0f32.to_bits(), Ordering::Relaxed);
            }
            let open_res = match enumerator.as_ref() {
                Some(enum_ref) => CaptureSession::open(enum_ref),
                None => Err(OpenError::ServiceLost),
            };
            match open_res {
                Ok(cap) => {
                    session = Some(cap);
                    retry_delay = OPEN_RETRY_MIN;
                    warned_unsupported = false;
                }
                Err(err) => {
                    match err {
                        OpenError::ServiceLost => {
                            notifications = None;
                            enumerator = None;
                        }
                        OpenError::UnsupportedFormat {
                            tag,
                            bits,
                            channels,
                            block_align,
                        } => {
                            if !warned_unsupported {
                                warned_unsupported = true;
                                logger::warn(
                                    "AUDIO",
                                    &format!(
                                        "Unsupported WASAPI mix format (tag=0x{:04X}, bits={}, ch={}, align={}); spectrum paused until device change",
                                        tag, bits, channels, block_align
                                    ),
                                );
                            }
                        }
                        OpenError::Unavailable => {}
                    }
                    let wait = retry_delay;
                    retry_delay = next_retry_delay(retry_delay);
                    thread::park_timeout(wait);
                    continue;
                }
            }
            ring.fill(0.0);
            ring_pos = 0;
            smooth = [0.0; SPECTRUM_BANDS];
            peak_agc = 0.18;
        }

        let mut device_lost = false;
        let mut service_lost = false;
        let mut got_audio = false;
        if vocal_enabled != vocal_acc.was_enabled {
            vocal_acc.was_enabled = vocal_enabled;
            vocal_acc.reset_window(Instant::now());
        }

        if let Some(ref cap) = session {
            for _ in 0..MAX_PACKETS_PER_TICK {
                let packet_frames = match unsafe { cap.capture.GetNextPacketSize() } {
                    Ok(n) => n,
                    Err(err) => {
                        device_lost = true;
                        service_lost = is_audio_service_disconnect(&err);
                        break;
                    }
                };
                if packet_frames == 0 {
                    break;
                }

                let mut data_ptr: *mut u8 = std::ptr::null_mut();
                let mut num_frames: u32 = 0;
                let mut flags: u32 = 0;
                if let Err(err) = unsafe {
                    cap.capture
                        .GetBuffer(&mut data_ptr, &mut num_frames, &mut flags, None, None)
                } {
                    device_lost = true;
                    service_lost = is_audio_service_disconnect(&err);
                    break;
                }

                let is_silent = (flags & (AUDCLNT_BUFFERFLAGS_SILENT.0 as u32)) != 0;
                let frames = num_frames as usize;

                if frames == 0 {
                    // 空包仍需 ReleaseBuffer(0) 配对
                } else if is_silent || data_ptr.is_null() {
                    for _ in 0..frames.min(FFT_SIZE) {
                        ring[ring_pos] = 0.0;
                        ring_pos = (ring_pos + 1) & (FFT_SIZE - 1);
                    }
                    if vocal_enabled {
                        vocal_acc.frame_count = vocal_acc.frame_count.saturating_add(frames);
                    }
                } else {
                    got_audio = true;
                    let ch = cap.channels;
                    let stride = cap.block_align;
                    match cap.fmt {
                        SampleFmt::F32 => {
                            for f in 0..frames {
                                let frame_ptr = unsafe { data_ptr.add(f * stride) };
                                let l = unsafe { std::ptr::read_unaligned(frame_ptr as *const f32) };
                                let (mono, side) = if ch >= 2 {
                                    let r = unsafe {
                                        std::ptr::read_unaligned(frame_ptr.add(4) as *const f32)
                                    };
                                    (0.5 * (l + r), 0.5 * (l - r))
                                } else {
                                    (l, 0.0)
                                };
                                let safe_mono = if mono.is_finite() {
                                    mono.clamp(-4.0, 4.0)
                                } else {
                                    0.0
                                };
                                ring[ring_pos] = safe_mono;
                                ring_pos = (ring_pos + 1) & (FFT_SIZE - 1);
                                if vocal_enabled {
                                    let safe_side = if side.is_finite() {
                                        side.clamp(-4.0, 4.0)
                                    } else {
                                        0.0
                                    };
                                    vocal_acc.add_sample(safe_mono, safe_side, ch >= 2);
                                }
                            }
                        }
                        SampleFmt::I16 => {
                            for f in 0..frames {
                                let frame_ptr = unsafe { data_ptr.add(f * stride) };
                                let l = unsafe { std::ptr::read_unaligned(frame_ptr as *const i16) }
                                    as f32;
                                let (mono, side) = if ch >= 2 {
                                    let r = unsafe {
                                        std::ptr::read_unaligned(frame_ptr.add(2) as *const i16)
                                    } as f32;
                                    (0.5 * (l + r) / 32768.0, 0.5 * (l - r) / 32768.0)
                                } else {
                                    (l / 32768.0, 0.0)
                                };
                                ring[ring_pos] = mono;
                                ring_pos = (ring_pos + 1) & (FFT_SIZE - 1);
                                if vocal_enabled {
                                    vocal_acc.add_sample(mono, side, ch >= 2);
                                }
                            }
                        }
                        SampleFmt::I32 => {
                            const SCALE_I32: f32 = 1.0 / 2_147_483_648.0;
                            for f in 0..frames {
                                let frame_ptr = unsafe { data_ptr.add(f * stride) };
                                let l = unsafe { std::ptr::read_unaligned(frame_ptr as *const i32) }
                                    as f32;
                                let (mono, side) = if ch >= 2 {
                                    let r = unsafe {
                                        std::ptr::read_unaligned(frame_ptr.add(4) as *const i32)
                                    } as f32;
                                    (0.5 * (l + r) * SCALE_I32, 0.5 * (l - r) * SCALE_I32)
                                } else {
                                    (l * SCALE_I32, 0.0)
                                };
                                ring[ring_pos] = mono;
                                ring_pos = (ring_pos + 1) & (FFT_SIZE - 1);
                                if vocal_enabled {
                                    vocal_acc.add_sample(mono, side, ch >= 2);
                                }
                            }
                        }
                    }
                }

                if let Err(err) = unsafe { cap.capture.ReleaseBuffer(num_frames) } {
                    device_lost = true;
                    service_lost = is_audio_service_disconnect(&err);
                    break;
                }
            }

            if !device_lost {
                let now = Instant::now();
                // 纯 VAD 模式仅在到达 100ms 发射周期时跑 2048 点 FFT，省去 ~83% 无谓频谱计算
                let need_fft = spec_active || (vocal_enabled && vocal_acc.is_emit_due(now));
                if got_audio {
                    if need_fft {
                        let mut dc_sum = 0.0f32;
                        for &s in ring.iter() {
                            dc_sum += s;
                        }
                        let dc_mean = dc_sum / (FFT_SIZE as f32);

                        for i in 0..FFT_SIZE {
                            let idx = (ring_pos + i) & (FFT_SIZE - 1);
                            re[i] = (ring[idx] - dc_mean) * hann[i];
                            im[i] = 0.0;
                        }
                        fft_radix2(&mut re, &mut im, &twiddles);

                        let bin_hz = (cap.sample_rate as f32) / (FFT_SIZE as f32);
                        // 仅在频谱显示启用时计算 5 频段 AGC 与平滑，VAD 独占模式省去多余计算
                        if spec_active {
                            let ranges: [(f32, f32, f32); SPECTRUM_BANDS] = [
                                (20.0, 90.0, 0.52),     // 0: Sub-bass & Kick (leftmost)
                                (90.0, 260.0, 0.88),    // 1: Bass & Low-mid
                                (260.0, 850.0, 1.38),   // 2: Mid & Vocals
                                (850.0, 2800.0, 2.05),  // 3: High-mid & Presence
                                (2800.0, 11000.0, 3.10), // 4: Treble & Air (rightmost)
                            ];

                            let mut raw_bands = [0.0f32; SPECTRUM_BANDS];
                            let mut frame_max = 0.0f32;
                            let inv_norm = 1.0 / (FFT_SIZE as f32 * 0.25);
                            for (bi, &(f0, f1, gain)) in ranges.iter().enumerate() {
                                let b0 = ((f0 / bin_hz).floor() as usize).clamp(1, FFT_SIZE / 2 - 1);
                                let b1 = ((f1 / bin_hz).ceil() as usize).clamp(b0 + 1, FFT_SIZE / 2);
                                let count = (b1 - b0) as f32;
                                let mut sum_sq = 0.0f32;
                                let mut peak = 0.0f32;
                                for k in b0..b1 {
                                    let mag = (re[k] * re[k] + im[k] * im[k]).sqrt() * inv_norm;
                                    sum_sq += mag * mag;
                                    if mag > peak {
                                        peak = mag;
                                    }
                                }
                                let rms = (sum_sq / count).sqrt();
                                let energy = rms * 0.65 + peak * 0.35;
                                let val = (energy * gain).powf(0.62);
                                let safe_val = if val.is_finite() { val } else { 0.0 };
                                raw_bands[bi] = safe_val;
                                if safe_val > frame_max {
                                    frame_max = safe_val;
                                }
                            }

                            if !peak_agc.is_finite() {
                                peak_agc = 0.18;
                            }
                            if frame_max > peak_agc {
                                peak_agc = peak_agc * 0.62 + frame_max * 0.38;
                            } else {
                                peak_agc = (peak_agc * 0.992).max(0.06);
                            }

                            for i in 0..SPECTRUM_BANDS {
                                let ratio = raw_bands[i] / peak_agc;
                                let norm = if ratio.is_finite() {
                                    ratio.clamp(0.0, 1.0)
                                } else {
                                    0.0
                                };
                                if !smooth[i].is_finite() {
                                    smooth[i] = 0.0;
                                }
                                if norm > smooth[i] {
                                    smooth[i] = smooth[i] * 0.36 + norm * 0.64;
                                } else {
                                    smooth[i] = smooth[i] * 0.78 + norm * 0.22;
                                }
                                bands_out[i].store(smooth[i].to_bits(), Ordering::Relaxed);
                            }
                        }

                        if vocal_enabled {
                            let (vr, fl) = compute_vocal_spectral_features(&re, &im, bin_hz);
                            vocal_acc.last_vocal_ratio = vr;
                            vocal_acc.last_flatness = fl;
                        }
                    }
                } else {
                    if spec_active {
                        for i in 0..SPECTRUM_BANDS {
                            smooth[i] = if smooth[i].is_finite() {
                                smooth[i] * 0.80
                            } else {
                                0.0
                            };
                            if smooth[i] < 0.01 {
                                smooth[i] = 0.0;
                            }
                            bands_out[i].store(smooth[i].to_bits(), Ordering::Relaxed);
                        }
                    }
                    if vocal_enabled && vocal_acc.is_emit_due(now) {
                        vocal_acc.last_vocal_ratio = 0.0;
                        vocal_acc.last_flatness = 1.0;
                    }
                }
                if vocal_enabled {
                    vocal_acc.maybe_emit(now);
                }
            }
        }

        if device_lost {
            logger::warn("AUDIO", "WASAPI audio endpoint invalidated; reopening...");
            session = None;
            if service_lost {
                notifications = None;
                enumerator = None;
            }
            for band in bands_out.iter() {
                band.store(0.0f32.to_bits(), Ordering::Relaxed);
            }
            thread::park_timeout(Duration::from_millis(250));
        } else {
            thread::park_timeout(Duration::from_millis(16));
        }
    }

    drop(session);
    drop(notifications);
    drop(enumerator);
}

fn fft_radix2(re: &mut [f32], im: &mut [f32], twiddles: &[(f32, f32)]) {
    let n = re.len();
    let mut j = 0usize;
    for i in 1..n {
        let mut bit = n >> 1;
        while j & bit != 0 {
            j ^= bit;
            bit >>= 1;
        }
        j ^= bit;
        if i < j {
            re.swap(i, j);
            im.swap(i, j);
        }
    }

    let mut len = 2usize;
    while len <= n {
        let half = len >> 1;
        let stride = n / len;

        let mut i = 0usize;
        while i < n {
            for k in 0..half {
                let (wi, wr) = twiddles[k * stride];
                let u_r = re[i + k];
                let u_i = im[i + k];
                let v_r = re[i + k + half] * wr - im[i + k + half] * wi;
                let v_i = re[i + k + half] * wi + im[i + k + half] * wr;

                re[i + k] = u_r + v_r;
                im[i + k] = u_i + v_i;
                re[i + k + half] = u_r - v_r;
                im[i + k + half] = u_i - v_i;
            }
            i += len;
        }
        len <<= 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Media::Audio::{eCapture, eCommunications};

    #[test]
    fn only_default_playback_changes_request_reopen() {
        let changed = Arc::new(AtomicBool::new(false));
        let callback: IMMNotificationClient = DefaultOutputNotification {
            changed: Arc::clone(&changed),
            worker: thread::current(),
        }
        .into();

        unsafe {
            callback
                .OnDefaultDeviceChanged(eCapture, eConsole, PCWSTR::null())
                .unwrap();
            callback
                .OnDefaultDeviceChanged(eRender, eCommunications, PCWSTR::null())
                .unwrap();
            assert!(!changed.load(Ordering::Acquire));

            callback
                .OnDefaultDeviceChanged(eRender, eConsole, PCWSTR::null())
                .unwrap();
            assert!(changed.swap(false, Ordering::AcqRel));
        }
    }

    #[test]
    fn precomputed_twiddles_keep_frequency_bins_in_place() {
        let mut real = std::array::from_fn::<_, 8, _>(|i| (2.0 * PI * i as f32 / 8.0).cos());
        let mut imaginary = [0.0; 8];
        let twiddles = std::array::from_fn::<_, 4, _>(|i| (-2.0 * PI * i as f32 / 8.0).sin_cos());
        fft_radix2(&mut real, &mut imaginary, &twiddles);

        for (i, &value) in real.iter().enumerate() {
            let expected = if i == 1 || i == 7 { 4.0 } else { 0.0 };
            assert!((value - expected).abs() < 0.0001, "bin {i}: {value}");
            assert!(imaginary[i].abs() < 0.0001, "bin {i}: {}", imaginary[i]);
        }
    }

    #[test]
    fn suspend_grace_debounces_brief_pauses_and_suspends_after_deadline() {
        let start = Instant::now();
        assert!(!should_suspend_session(None, start));
        assert!(!should_suspend_session(
            Some(start),
            start + SUSPEND_GRACE - Duration::from_millis(1)
        ));
        assert!(should_suspend_session(Some(start), start + SUSPEND_GRACE));
    }

    #[test]
    fn detect_sample_fmt_validates_extensible_guid_and_rejects_malformed() {
        #[repr(C, packed)]
        struct WaveExt {
            wf: WAVEFORMATEX,
            valid_bits: u16,
            channel_mask: u32,
            sub_format: GUID,
        }
        let make_wf = |tag, channels, bits, align, cb| WAVEFORMATEX {
            wFormatTag: tag,
            nChannels: channels,
            nSamplesPerSec: 48_000,
            nAvgBytesPerSec: 48_000 * u32::from(align),
            nBlockAlign: align,
            wBitsPerSample: bits,
            cbSize: cb,
        };

        let pcm32_ext = WaveExt {
            wf: make_wf(WAVE_FORMAT_EXTENSIBLE, 2, 32, 8, 22),
            valid_bits: 24,
            channel_mask: 3,
            sub_format: SUBTYPE_PCM,
        };
        let f32_ext = WaveExt {
            wf: make_wf(WAVE_FORMAT_EXTENSIBLE, 2, 32, 8, 22),
            valid_bits: 32,
            channel_mask: 3,
            sub_format: SUBTYPE_IEEE_FLOAT,
        };
        let short_ext = make_wf(WAVE_FORMAT_EXTENSIBLE, 2, 32, 8, 18);
        let zero_ch = make_wf(WAVE_FORMAT_IEEE_FLOAT, 0, 32, 8, 0);
        let unknown_guid = WaveExt {
            wf: make_wf(WAVE_FORMAT_EXTENSIBLE, 2, 32, 8, 22),
            valid_bits: 32,
            channel_mask: 3,
            sub_format: GUID::from_u128(0xdeadbeef_0000_0010_8000_00aa00389b71),
        };

        unsafe {
            let wf = pcm32_ext.wf;
            assert_eq!(detect_sample_fmt(&pcm32_ext as *const _ as *const WAVEFORMATEX, &wf), Some(SampleFmt::I32));
            let wf = f32_ext.wf;
            assert_eq!(detect_sample_fmt(&f32_ext as *const _ as *const WAVEFORMATEX, &wf), Some(SampleFmt::F32));
            assert_eq!(detect_sample_fmt(&short_ext, &short_ext), None);
            assert_eq!(detect_sample_fmt(&zero_ch, &zero_ch), None);
            let wf = unknown_guid.wf;
            assert_eq!(detect_sample_fmt(&unknown_guid as *const _ as *const WAVEFORMATEX, &wf), None);
        }

        assert!(is_audio_service_disconnect(&windows::core::Error::from_hresult(windows::core::HRESULT(0x8889_0010u32 as i32))));
        assert!(is_audio_service_disconnect(&windows::core::Error::from_hresult(windows::core::HRESULT(0x8007_06BAu32 as i32))));
        assert!(!is_audio_service_disconnect(&windows::core::Error::from_hresult(windows::core::HRESULT(0x8007_0490u32 as i32))));
        assert_eq!(next_retry_delay(OPEN_RETRY_MIN), Duration::from_millis(800));
        assert_eq!(next_retry_delay(OPEN_RETRY_MAX), OPEN_RETRY_MAX);
    }

    #[test]
    fn enumerates_active_audio_outputs_safely() {
        let devices = list_active_audio_outputs();
        for d in &devices {
            assert!(!d.id.is_empty());
            assert!(!d.name.is_empty());
        }
    }

    #[test]
    fn vocal_ring_buffer_overwrites_oldest_and_global_toggle_works() {
        let mut ring = VocalRing::new();
        assert_eq!(ring.snapshot().len(), 0);
        for i in 0..(VOCAL_RING_CAPACITY + 25) {
            ring.push(VocalFrame {
                timestamp_ms: (i as u64) * 100,
                rms: 0.25,
                vocal_ratio: 0.7,
                mid_side_ratio: 0.85,
                flatness: 0.15,
            });
        }
        let snap = ring.snapshot();
        assert_eq!(snap.len(), VOCAL_RING_CAPACITY);
        assert_eq!(snap[0].timestamp_ms, 25 * 100);
        assert_eq!(
            snap[VOCAL_RING_CAPACITY - 1].timestamp_ms,
            ((VOCAL_RING_CAPACITY + 24) as u64) * 100
        );
        ring.head = 0;
        ring.len = 0;
        assert!(ring.snapshot().is_empty());

        // 验证全局开关与清空接口
        let prev = is_vocal_capture_enabled();
        set_vocal_capture_enabled(false);
        assert!(!is_vocal_capture_enabled());
        clear_vocal_frames();
        push_vocal_frame_nonblocking(VocalFrame {
            timestamp_ms: 100,
            rms: 0.3,
            vocal_ratio: 0.6,
            mid_side_ratio: 0.8,
            flatness: 0.2,
        });
        assert_eq!(snapshot_vocal_frames().len(), 1);
        clear_vocal_frames();
        assert!(snapshot_vocal_frames().is_empty());
        set_vocal_capture_enabled(prev);
    }

    #[test]
    fn vocal_spectral_features_distinguish_tonal_voice_from_flat_noise() {
        let bin_hz = 48_000.0 / (FFT_SIZE as f32);
        let mut re = vec![0.0f32; FFT_SIZE];
        let mut im = vec![0.0f32; FFT_SIZE];

        // 模拟 1000Hz 谐波人声（集中在 300-3400Hz 且低平坦度）
        for freq in [440.0f32, 880.0, 1320.0, 1760.0] {
            let k = (freq / bin_hz).round() as usize;
            re[k] = 50.0;
        }
        let (vr_voice, fl_voice) = compute_vocal_spectral_features(&re, &im, bin_hz);
        assert!(vr_voice > 0.9, "expected high vocal_ratio, got {vr_voice}");
        assert!(fl_voice < 0.1, "expected low tonal flatness, got {fl_voice}");

        // 模拟全频段平坦噪声（高平坦度、较低人声频段占比）
        re.fill(1.0);
        im.fill(0.0);
        let (vr_noise, fl_noise) = compute_vocal_spectral_features(&re, &im, bin_hz);
        assert!(vr_noise < 0.45, "expected lower vocal_ratio for flat noise, got {vr_noise}");
        assert!(fl_noise > 0.9, "expected high flatness for flat noise, got {fl_noise}");
    }

    #[test]
    #[ignore = "temporarily cycles system default audio output and restores it"]
    fn live_cycle_and_restore_default_audio_output() {
        let before = list_active_audio_outputs();
        println!("ACTIVE_OUTPUTS ({}):", before.len());
        for (i, d) in before.iter().enumerate() {
            println!("  [{}] default={} name={}", i, d.is_default, d.name);
        }
        let Some(orig) = before.iter().find(|d| d.is_default).cloned() else {
            println!("No default playback device found on host.");
            return;
        };
        if before.len() < 2 {
            println!("Only 1 active output device; skipping switch mutation.");
            return;
        }
        let res = cycle_default_audio_output().expect("cycle should return result");
        assert!(res.switched, "IPolicyConfig::SetDefaultEndpoint must succeed");
        let after = list_active_audio_outputs();
        let now_def = after.iter().find(|d| d.is_default).expect("default after switch");
        println!("SWITCHED_TO: {} (was {})", now_def.name, orig.name);
        assert_ne!(now_def.id, orig.id, "default device ID must change after cycle");

        // Restore original default device
        assert!(set_default_audio_output(&orig.id), "must restore original default device");
        let restored = list_active_audio_outputs();
        let rest_def = restored.iter().find(|d| d.is_default).expect("default after restore");
        println!("RESTORED_TO: {}", rest_def.name);
        assert_eq!(rest_def.id, orig.id);
    }
}
