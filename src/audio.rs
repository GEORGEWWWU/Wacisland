use std::f32::consts::PI;
use std::sync::{
    atomic::{AtomicBool, AtomicU32, Ordering},
    Arc, Condvar, Mutex,
};
use std::thread;
use std::time::Duration;

use windows::Win32::Media::Audio::{
    eConsole, eRender, IAudioCaptureClient, IAudioClient, IMMDeviceEnumerator, MMDeviceEnumerator,
    AUDCLNT_BUFFERFLAGS_SILENT, AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_LOOPBACK,
    WAVEFORMATEX,
};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, CLSCTX_ALL,
    COINIT_MULTITHREADED,
};

use crate::logger;

const FFT_SIZE: usize = 256;
const WAVE_FORMAT_PCM: u16 = 1;
const WAVE_FORMAT_IEEE_FLOAT: u16 = 3;
const WAVE_FORMAT_EXTENSIBLE: u16 = 0xFFFE;
// KSDATAFORMAT_SUBTYPE_IEEE_FLOAT = {00000003-0000-0010-8000-00AA00389B71}
const SUBTYPE_IEEE_FLOAT_DATA1: u32 = 0x0000_0003;

/// Real-time WASAPI system audio loopback spectrum analyzer.
/// - Zero heap allocations in the audio/FFT hot loop
/// - Lock-free atomic 4-band output (no mutex on render thread)
/// - Auto-suspends audio capture when paused/idle or visualizer disabled (0% idle CPU)
pub struct AudioSpectrum {
    bands: Arc<[AtomicU32; 4]>,
    active: Arc<AtomicBool>,
    stop: Arc<AtomicBool>,
    wake: Arc<(Mutex<bool>, Condvar)>,
}

impl AudioSpectrum {
    pub fn start() -> Self {
        let bands = Arc::new([
            AtomicU32::new(0.0f32.to_bits()),
            AtomicU32::new(0.0f32.to_bits()),
            AtomicU32::new(0.0f32.to_bits()),
            AtomicU32::new(0.0f32.to_bits()),
        ]);
        let active = Arc::new(AtomicBool::new(false));
        let stop = Arc::new(AtomicBool::new(false));
        let wake = Arc::new((Mutex::new(false), Condvar::new()));

        let b_clone = Arc::clone(&bands);
        let a_clone = Arc::clone(&active);
        let s_clone = Arc::clone(&stop);
        let w_clone = Arc::clone(&wake);

        let _ = thread::Builder::new()
            .name("wacisland-wasapi".into())
            .stack_size(256 * 1024)
            .spawn(move || {
                wasapi_worker(b_clone, a_clone, s_clone, w_clone);
            });

        Self {
            bands,
            active,
            stop,
            wake,
        }
    }

    pub fn set_active(&self, enabled: bool) {
        let prev = self.active.swap(enabled, Ordering::Relaxed);
        if prev != enabled {
            if let Ok(mut guard) = self.wake.0.lock() {
                *guard = enabled;
                self.wake.1.notify_one();
            }
            if !enabled {
                for b in self.bands.iter() {
                    b.store(0.0f32.to_bits(), Ordering::Relaxed);
                }
            }
        }
    }

    /// Lock-free read of the 4 normalized real-time frequency bands (0.0..=1.0).
    #[inline]
    pub fn levels(&self) -> [f32; 4] {
        [
            f32::from_bits(self.bands[0].load(Ordering::Relaxed)),
            f32::from_bits(self.bands[1].load(Ordering::Relaxed)),
            f32::from_bits(self.bands[2].load(Ordering::Relaxed)),
            f32::from_bits(self.bands[3].load(Ordering::Relaxed)),
        ]
    }
}

impl Drop for AudioSpectrum {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        self.active.store(false, Ordering::Relaxed);
        if let Ok(mut guard) = self.wake.0.lock() {
            *guard = true;
            self.wake.1.notify_one();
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
    bands_out: Arc<[AtomicU32; 4]>,
    active: Arc<AtomicBool>,
    stop: Arc<AtomicBool>,
    wake: Arc<(Mutex<bool>, Condvar)>,
) {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
    }

    // Precomputed Hann window + zero-allocation FFT ring/work buffers
    let mut hann = [0.0f32; FFT_SIZE];
    for (i, w) in hann.iter_mut().enumerate() {
        *w = 0.5 * (1.0 - (2.0 * PI * (i as f32) / (FFT_SIZE as f32 - 1.0)).cos());
    }
    let mut ring = [0.0f32; FFT_SIZE];
    let mut ring_pos = 0usize;
    let mut re = [0.0f32; FFT_SIZE];
    let mut im = [0.0f32; FFT_SIZE];
    let mut smooth = [0.0f32; 4];
    let mut peak_agc = 0.25f32;

    let mut session: Option<CaptureSession> = None;

    while !stop.load(Ordering::Relaxed) {
        if !active.load(Ordering::Relaxed) {
            if session.is_some() {
                session = None;
                smooth = [0.0; 4];
                logger::info("AUDIO", "WASAPI loopback suspended (idle/paused)");
            }
            if let Ok(mut guard) = wake.0.lock() {
                while !active.load(Ordering::Relaxed) && !stop.load(Ordering::Relaxed) {
                    let res = wake.1.wait_timeout(guard, Duration::from_millis(500));
                    guard = match res {
                        Ok((g, _)) => g,
                        Err(e) => e.into_inner().0,
                    };
                }
            }
            continue;
        }

        if session.is_none() {
            session = CaptureSession::open();
            if session.is_none() {
                thread::sleep(Duration::from_millis(400));
                continue;
            }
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

                let _ = unsafe { cap.capture.ReleaseBuffer(num_frames) };
            }

            if !device_lost {
                if got_audio {
                    // Copy circular ring into windowed FFT input (oldest -> newest)
                    for i in 0..FFT_SIZE {
                        let idx = (ring_pos + i) & (FFT_SIZE - 1);
                        re[i] = ring[idx] * hann[i];
                        im[i] = 0.0;
                    }
                    fft_radix2(&mut re, &mut im);

                    let bin_hz = (cap.sample_rate as f32) / (FFT_SIZE as f32);
                    let ranges: [(f32, f32, f32); 4] = [
                        (55.0, 220.0, 0.85),   // Sub-bass & Bass
                        (220.0, 720.0, 1.05),  // Low-mid
                        (720.0, 2400.0, 1.35), // Vocals / Mid
                        (2400.0, 8200.0, 1.80), // Treble / Sparkle
                    ];

                    let mut raw_bands = [0.0f32; 4];
                    let mut frame_max = 0.0f32;
                    for (bi, &(f0, f1, gain)) in ranges.iter().enumerate() {
                        let b0 = ((f0 / bin_hz).floor() as usize).clamp(1, FFT_SIZE / 2 - 1);
                        let b1 = ((f1 / bin_hz).ceil() as usize).clamp(b0 + 1, FFT_SIZE / 2);
                        let mut energy = 0.0f32;
                        for k in b0..b1 {
                            let mag = (re[k] * re[k] + im[k] * im[k]).sqrt() / (FFT_SIZE as f32 * 0.5);
                            if mag > energy {
                                energy = mag;
                            }
                        }
                        let val = (energy * gain).powf(0.68);
                        raw_bands[bi] = val;
                        if val > frame_max {
                            frame_max = val;
                        }
                    }

                    // Adaptive AGC peak tracker (fast rise, gentle fall)
                    if frame_max > peak_agc {
                        peak_agc = peak_agc * 0.65 + frame_max * 0.35;
                    } else {
                        peak_agc = (peak_agc * 0.992).max(0.08);
                    }

                    for i in 0..4 {
                        let norm = (raw_bands[i] / peak_agc).clamp(0.0, 1.0);
                        // Fast attack, silky decay
                        if norm > smooth[i] {
                            smooth[i] = smooth[i] * 0.38 + norm * 0.62;
                        } else {
                            smooth[i] = smooth[i] * 0.78 + norm * 0.22;
                        }
                        bands_out[i].store(smooth[i].to_bits(), Ordering::Relaxed);
                    }
                } else {
                    // Silence decay
                    for i in 0..4 {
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
            thread::sleep(Duration::from_millis(250));
        } else {
            // ~12ms capture cadence (~83Hz real-time FFT updates -> <0.1% CPU!)
            thread::sleep(Duration::from_millis(12));
        }
    }

    drop(session);
    unsafe {
        CoUninitialize();
    }
}

/// Zero-allocation in-place Radix-2 Cooley-Tukey FFT (`FFT_SIZE` must be power of 2).
fn fft_radix2(re: &mut [f32; FFT_SIZE], im: &mut [f32; FFT_SIZE]) {
    // Bit-reversal permutation
    let mut j = 0usize;
    for i in 1..FFT_SIZE {
        let mut bit = FFT_SIZE >> 1;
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
    while len <= FFT_SIZE {
        let half = len >> 1;
        let ang = -2.0 * PI / (len as f32);
        let wlen_r = ang.cos();
        let wlen_i = ang.sin();

        let mut i = 0usize;
        while i < FFT_SIZE {
            let mut wr = 1.0f32;
            let mut wi = 0.0f32;
            for k in 0..half {
                let u_r = re[i + k];
                let u_i = im[i + k];
                let v_r = re[i + k + half] * wr - im[i + k + half] * wi;
                let v_i = re[i + k + half] * wi + im[i + k + half] * wr;

                re[i + k] = u_r + v_r;
                im[i + k] = u_i + v_i;
                re[i + k + half] = u_r - v_r;
                im[i + k + half] = u_i - v_i;

                let next_wr = wr * wlen_r - wi * wlen_i;
                wi = wr * wlen_i + wi * wlen_r;
                wr = next_wr;
            }
            i += len;
        }
        len <<= 1;
    }
}
