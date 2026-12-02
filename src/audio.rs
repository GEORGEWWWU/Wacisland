use std::f32::consts::PI;
use std::sync::{
    atomic::{AtomicBool, AtomicU32, Ordering},
    Arc,
};
use std::thread;
use std::time::{Duration, Instant};

use windows::core::{implement, Result, PCWSTR};
use windows::Win32::Media::Audio::{
    eConsole, eRender, EDataFlow, ERole, IAudioCaptureClient, IAudioClient, IMMDeviceEnumerator,
    IMMNotificationClient, IMMNotificationClient_Impl, MMDeviceEnumerator,
    AUDCLNT_BUFFERFLAGS_SILENT, AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_LOOPBACK, DEVICE_STATE,
    WAVEFORMATEX,
};
use windows::Win32::UI::Shell::PropertiesSystem::PROPERTYKEY;
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, CLSCTX_ALL,
    COINIT_MULTITHREADED,
};

use crate::logger;

pub const SPECTRUM_BANDS: usize = 5;
const FFT_SIZE: usize = 2048;
const WAVE_FORMAT_PCM: u16 = 1;
const WAVE_FORMAT_IEEE_FLOAT: u16 = 3;
const WAVE_FORMAT_EXTENSIBLE: u16 = 0xFFFE;
// KSDATAFORMAT_SUBTYPE_IEEE_FLOAT = {00000003-0000-0010-8000-00AA00389B71}
const SUBTYPE_IEEE_FLOAT_DATA1: u32 = 0x0000_0003;

/// Real-time WASAPI system audio loopback spectrum analyzer.
/// - Zero heap allocations in the audio/FFT hot loop
/// - Lock-free atomic 5-band output (lowest bass on left -> highest treble on right)
/// - Auto-suspends audio capture when paused/idle or visualizer disabled (0% idle CPU)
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
            .stack_size(256 * 1024)
            .spawn(move || {
                wasapi_worker(b_clone, a_clone, s_clone);
            })
            .ok()
            .map(|handle| handle.thread().clone());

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

    /// Lock-free read of the 5 normalized real-time frequency bands (0.0..=1.0, low -> high).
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
        if let Some(worker) = &self.worker {
            worker.unpark();
        }
    }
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

struct EndpointNotifications {
    enumerator: IMMDeviceEnumerator,
    callback: IMMNotificationClient,
}

impl EndpointNotifications {
    fn register(changed: Arc<AtomicBool>) -> Result<Self> {
        let callback = DefaultOutputNotification {
            changed,
            worker: thread::current(),
        }
        .into();
        unsafe {
            let enumerator: IMMDeviceEnumerator =
                CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
            enumerator.RegisterEndpointNotificationCallback(&callback)?;
            Ok(Self { enumerator, callback })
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

#[derive(Clone, Copy)]
enum SampleFmt {
    F32,
    I16,
}

struct CaptureSession {
    client: IAudioClient,
    capture: IAudioCaptureClient,
    channels: usize,
    sample_rate: u32,
    fmt: SampleFmt,
}

impl CaptureSession {
    fn open() -> Option<Self> {
        unsafe {
            let enumerator: IMMDeviceEnumerator =
                CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).ok()?;
            let device = enumerator
                .GetDefaultAudioEndpoint(eRender, eConsole)
                .ok()?;
            let client: IAudioClient = device.Activate(CLSCTX_ALL, None).ok()?;
            let fmt_ptr = client.GetMixFormat().ok()?;
            if fmt_ptr.is_null() {
                return None;
            }
            let wf: WAVEFORMATEX = *fmt_ptr;
            let channels = (wf.nChannels as usize).max(1);
            let sample_rate = wf.nSamplesPerSec.max(8000);
            let fmt = detect_sample_fmt(fmt_ptr, &wf);

            // 25ms shared loopback buffer (250,000 * 100ns)
            let init_res = client.Initialize(
                AUDCLNT_SHAREMODE_SHARED,
                AUDCLNT_STREAMFLAGS_LOOPBACK,
                250_000,
                0,
                fmt_ptr,
                None,
            );
            CoTaskMemFree(Some(fmt_ptr as *const _));
            init_res.ok()?;

            let capture: IAudioCaptureClient = client.GetService().ok()?;
            client.Start().ok()?;

            logger::info(
                "AUDIO",
                &format!(
                    "WASAPI loopback started: {} Hz, {} ch, fmt={}",
                    sample_rate,
                    channels,
                    match fmt {
                        SampleFmt::F32 => "f32",
                        SampleFmt::I16 => "i16",
                    }
                ),
            );

            Some(Self {
                client,
                capture,
                channels,
                sample_rate,
                fmt,
            })
        }
    }
}

impl Drop for CaptureSession {
    fn drop(&mut self) {
        unsafe {
            let _ = self.client.Stop();
        }
    }
}

unsafe fn detect_sample_fmt(ptr: *const WAVEFORMATEX, wf: &WAVEFORMATEX) -> SampleFmt {
    if wf.wFormatTag == WAVE_FORMAT_IEEE_FLOAT {
        return SampleFmt::F32;
    }
    if wf.wFormatTag == WAVE_FORMAT_PCM && wf.wBitsPerSample == 16 {
        return SampleFmt::I16;
    }
    if wf.wFormatTag == WAVE_FORMAT_EXTENSIBLE && wf.cbSize >= 22 {
        // SubFormat GUID starts at offset 24 bytes into WAVEFORMATEXTENSIBLE (18 + 6)
        let sub_data1 = *((ptr as *const u8).add(24) as *const u32);
        if sub_data1 == SUBTYPE_IEEE_FLOAT_DATA1 {
            return SampleFmt::F32;
        }
        if wf.wBitsPerSample == 16 {
            return SampleFmt::I16;
        }
    }
    if wf.wBitsPerSample == 32 {
        SampleFmt::F32
    } else {
        SampleFmt::I16
    }
}

fn wasapi_worker(
    bands_out: Arc<[AtomicU32; SPECTRUM_BANDS]>,
    active: Arc<AtomicBool>,
    stop: Arc<AtomicBool>,
) {
    if unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_err() {
        return;
    }

    // Precomputed Hann window + zero-allocation 2048-pt FFT ring/work buffers
    // (~23.4 Hz/bin at 48 kHz -> accurate sub-bass & bass resolution!)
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

    let mut session: Option<CaptureSession> = None;
    let output_changed = Arc::new(AtomicBool::new(false));
    let mut notifications = None;
    let mut next_registration = Instant::now();

    while !stop.load(Ordering::Acquire) {
        if !active.load(Ordering::Acquire) {
            if session.take().is_some() {
                for band in bands_out.iter() {
                    band.store(0.0f32.to_bits(), Ordering::Relaxed);
                }
                logger::info("AUDIO", "WASAPI loopback suspended (idle/paused)");
            }
            if !active.load(Ordering::Acquire) && !stop.load(Ordering::Acquire) {
                thread::park();
            }
            continue;
        }

        if notifications.is_none() && Instant::now() >= next_registration {
            match EndpointNotifications::register(Arc::clone(&output_changed)) {
                Ok(subscription) => {
                    notifications = Some(subscription);
                    // The default may have changed while registration was unavailable.
                    output_changed.store(true, Ordering::Release);
                }
                Err(err) => {
                    logger::warn("AUDIO", &format!("WASAPI device notifications unavailable: {err}"));
                    next_registration = Instant::now() + Duration::from_secs(5);
                }
            }
        }

        // Consume the notification before opening so changes during open stay pending.
        if output_changed.swap(false, Ordering::AcqRel) && session.take().is_some() {
            logger::info("AUDIO", "Default audio output changed; reopening WASAPI loopback");
        }

        if session.is_none() {
            for band in bands_out.iter() {
                band.store(0.0f32.to_bits(), Ordering::Relaxed);
            }
            session = CaptureSession::open();
            if session.is_none() {
                thread::park_timeout(Duration::from_millis(400));
                continue;
            }
            ring.fill(0.0);
            ring_pos = 0;
            smooth = [0.0; SPECTRUM_BANDS];
            peak_agc = 0.18;
        }

        let mut device_lost = false;
        let mut got_audio = false;

        if let Some(ref cap) = session {
            loop {
                let packet_frames = match unsafe { cap.capture.GetNextPacketSize() } {
                    Ok(n) => n,
                    Err(_) => {
                        device_lost = true;
                        break;
                    }
                };
                if packet_frames == 0 {
                    break;
                }

                let mut data_ptr: *mut u8 = std::ptr::null_mut();
                let mut num_frames: u32 = 0;
                let mut flags: u32 = 0;
                if unsafe {
                    cap.capture
                        .GetBuffer(&mut data_ptr, &mut num_frames, &mut flags, None, None)
                }
                .is_err()
                {
                    device_lost = true;
                    break;
                }

                let is_silent = (flags & (AUDCLNT_BUFFERFLAGS_SILENT.0 as u32)) != 0;
                let frames = num_frames as usize;

                if is_silent || data_ptr.is_null() {
                    for _ in 0..frames.min(FFT_SIZE) {
                        ring[ring_pos] = 0.0;
                        ring_pos = (ring_pos + 1) & (FFT_SIZE - 1);
                    }
                } else {
                    got_audio = true;
                    let ch = cap.channels;
                    match cap.fmt {
                        SampleFmt::F32 => {
                            let samples = unsafe {
                                std::slice::from_raw_parts(data_ptr as *const f32, frames * ch)
                            };
                            for f in 0..frames {
                                let base = f * ch;
                                let mono = if ch >= 2 {
                                    0.5 * (samples[base] + samples[base + 1])
                                } else {
                                    samples[base]
                                };
                                ring[ring_pos] = mono;
                                ring_pos = (ring_pos + 1) & (FFT_SIZE - 1);
                            }
                        }
                        SampleFmt::I16 => {
                            let samples = unsafe {
                                std::slice::from_raw_parts(data_ptr as *const i16, frames * ch)
                            };
                            for f in 0..frames {
                                let base = f * ch;
                                let mono = if ch >= 2 {
                                    0.5 * (samples[base] as f32 + samples[base + 1] as f32)
                                        / 32768.0
                                } else {
                                    samples[base] as f32 / 32768.0
                                };
                                ring[ring_pos] = mono;
                                ring_pos = (ring_pos + 1) & (FFT_SIZE - 1);
                            }
                        }
                    }
                }

                if unsafe { cap.capture.ReleaseBuffer(num_frames) }.is_err() {
                    device_lost = true;
                    break;
                }
            }

            if !device_lost {
                if got_audio {
                    // Remove DC offset before Hann windowing so low-frequency bin 1 stays clean
                    let mut dc_sum = 0.0f32;
                    for &s in ring.iter() {
                        dc_sum += s;
                    }
                    let dc_mean = dc_sum / (FFT_SIZE as f32);

                    // Copy circular ring into windowed FFT input (oldest -> newest)
                    for i in 0..FFT_SIZE {
                        let idx = (ring_pos + i) & (FFT_SIZE - 1);
                        re[i] = (ring[idx] - dc_mean) * hann[i];
                        im[i] = 0.0;
                    }
                    fft_radix2(&mut re, &mut im, &twiddles);

                    let bin_hz = (cap.sample_rate as f32) / (FFT_SIZE as f32);
                    // 5 true logarithmic bands: leftmost = deepest sub-bass, rightmost = highest treble.
                    // Pink-noise perceptual gains compensate natural -3dB/octave music roll-off so
                    // mid-range energy does not peg the bass bar and treble remains lively.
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
                        raw_bands[bi] = val;
                        if val > frame_max {
                            frame_max = val;
                        }
                    }

                    // Adaptive AGC peak tracker (fast rise, gentle fall)
                    if frame_max > peak_agc {
                        peak_agc = peak_agc * 0.62 + frame_max * 0.38;
                    } else {
                        peak_agc = (peak_agc * 0.992).max(0.06);
                    }

                    for i in 0..SPECTRUM_BANDS {
                        let norm = (raw_bands[i] / peak_agc).clamp(0.0, 1.0);
                        // Fast attack, silky decay
                        if norm > smooth[i] {
                            smooth[i] = smooth[i] * 0.36 + norm * 0.64;
                        } else {
                            smooth[i] = smooth[i] * 0.78 + norm * 0.22;
                        }
                        bands_out[i].store(smooth[i].to_bits(), Ordering::Relaxed);
                    }
                } else {
                    // Silence decay
                    for i in 0..SPECTRUM_BANDS {
                        smooth[i] *= 0.80;
                        if smooth[i] < 0.01 {
                            smooth[i] = 0.0;
                        }
                        bands_out[i].store(smooth[i].to_bits(), Ordering::Relaxed);
                    }
                }
            }
        }

        if device_lost {
            logger::warn("AUDIO", "WASAPI audio endpoint invalidated; reopening...");
            session = None;
            for band in bands_out.iter() {
                band.store(0.0f32.to_bits(), Ordering::Relaxed);
            }
            thread::park_timeout(Duration::from_millis(250));
        } else {
            // A new spectrum sample for each ambient frame is sufficient.
            thread::park_timeout(Duration::from_millis(16));
        }
    }

    drop(session);
    drop(notifications);
    unsafe {
        CoUninitialize();
    }
}

/// Zero-allocation in-place Radix-2 Cooley-Tukey FFT (`re.len()` must be power of 2).
fn fft_radix2(re: &mut [f32], im: &mut [f32], twiddles: &[(f32, f32)]) {
    let n = re.len();
    // Bit-reversal permutation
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

            // Windows supplies a null endpoint ID when there is no default device left.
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
}
