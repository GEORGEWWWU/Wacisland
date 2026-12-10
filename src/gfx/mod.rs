pub mod album_art;
pub mod backdrop;
pub mod liquid_glass;
pub mod svg;

use std::mem::size_of;
use std::sync::OnceLock;
use std::sync::RwLock;
use std::sync::atomic::{AtomicU8, AtomicU32, Ordering};
use windows::core::{s, w, Interface, Result, HSTRING};
use windows::Win32::Graphics::Direct2D::Common::{
    D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_COLOR_F, D2D1_PIXEL_FORMAT,
};
use windows::Win32::Graphics::Direct2D::{
    CLSID_D2D1GaussianBlur, D2D1CreateFactory, ID2D1Bitmap1, ID2D1Device5, ID2D1DeviceContext5,
    ID2D1Effect, ID2D1Factory6, D2D1_BITMAP_OPTIONS_CANNOT_DRAW, D2D1_BITMAP_OPTIONS_TARGET,
    D2D1_BITMAP_PROPERTIES1, D2D1_DEVICE_CONTEXT_OPTIONS_NONE, D2D1_FACTORY_OPTIONS,
    D2D1_FACTORY_TYPE_SINGLE_THREADED, D2D1_UNIT_MODE_DIPS,
};
use windows::Win32::Graphics::Direct3D::{
    D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP, D3D_FEATURE_LEVEL, D3D_FEATURE_LEVEL_10_0,
    D3D_FEATURE_LEVEL_10_1, D3D_FEATURE_LEVEL_11_0, D3D_FEATURE_LEVEL_11_1,
};
use windows::Win32::Graphics::Direct3D11::{
    D3D11CreateDevice, ID3D11Device, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_SDK_VERSION,
};
use windows::Win32::Foundation::BOOL;
use windows::Win32::Graphics::DirectWrite::{
    DWriteCreateFactory, IDWriteFactory, IDWriteFontCollection, IDWriteTextFormat,
    DWRITE_FACTORY_TYPE_SHARED,
    DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_WEIGHT,
    DWRITE_PARAGRAPH_ALIGNMENT, DWRITE_PIXEL_GEOMETRY_FLAT,
    DWRITE_RENDERING_MODE_NATURAL_SYMMETRIC,
    DWRITE_TEXT_ALIGNMENT, DWRITE_TRIMMING, DWRITE_TRIMMING_GRANULARITY_CHARACTER,
    DWRITE_WORD_WRAPPING_NO_WRAP, DWRITE_LINE_SPACING_METHOD_UNIFORM, DWRITE_LINE_METRICS, DWRITE_TEXT_RANGE,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_ALPHA_MODE_PREMULTIPLIED, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::{
    IDXGIDevice, IDXGIDevice3, IDXGIFactory2, IDXGISurface, IDXGISwapChain1, DXGI_SCALING_STRETCH,
    DXGI_SWAP_CHAIN_DESC1, DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL, DXGI_USAGE_RENDER_TARGET_OUTPUT,
};
use windows::Win32::System::ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS_EX};
use windows::Win32::System::Threading::GetCurrentProcess;

use crate::config::{
    UI_FONT_SIZE_PX_DEFAULT, UI_FONT_SIZE_PX_MAX, UI_FONT_SIZE_PX_MIN,
};

static UI_FONT_FAMILY: RwLock<String> = RwLock::new(String::new());
static UI_FONT_SIZE_PX: AtomicU32 = AtomicU32::new(UI_FONT_SIZE_PX_DEFAULT);
/// Bumped whenever the shared font actually changes; windows rebuild cached formats on change.
static UI_FONT_GENERATION: AtomicU32 = AtomicU32::new(0);

/// Current font generation (monotonic). Cached DirectWrite formats must be rebuilt on change.
pub fn ui_font_generation() -> u32 {
    UI_FONT_GENERATION.load(Ordering::Relaxed)
}

/// Sets the shared UI font used by newly created DirectWrite formats (island + settings).
/// Empty family keeps each caller's native default; size scales the WacDesign type scale.
pub fn set_ui_font(family: &str, size_px: u32) {
    let size = size_px.clamp(UI_FONT_SIZE_PX_MIN, UI_FONT_SIZE_PX_MAX);
    let trimmed = family.trim();
    // Cheap no-op path: render entry points call this every frame.
    let unchanged = UI_FONT_SIZE_PX.load(Ordering::Relaxed) == size
        && UI_FONT_FAMILY
            .read()
            .map(|guard| guard.as_str() == trimmed)
            .unwrap_or(true);
    if unchanged {
        return;
    }
    let mut changed = UI_FONT_SIZE_PX.swap(size, Ordering::Relaxed) != size;
    if let Ok(mut guard) = UI_FONT_FAMILY.write() {
        if guard.as_str() != trimmed {
            guard.clear();
            guard.push_str(trimmed);
            changed = true;
        }
    }
    if changed {
        UI_FONT_GENERATION.fetch_add(1, Ordering::Relaxed);
    }
}

/// Enumerates installed font families (en-US name preferred) for the settings dropdown.
pub fn installed_font_families() -> Vec<String> {
    let mut names = Vec::new();
    unsafe {
        let factory: IDWriteFactory = match DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED) {
            Ok(factory) => factory,
            Err(_) => return names,
        };
        let mut collection: Option<IDWriteFontCollection> = None;
        if factory.GetSystemFontCollection(&mut collection, false).is_err() {
            return names;
        }
        let Some(collection) = collection else {
            return names;
        };
        for i in 0..collection.GetFontFamilyCount() {
            let Ok(family) = collection.GetFontFamily(i) else {
                continue;
            };
            let Ok(strings) = family.GetFamilyNames() else {
                continue;
            };
            let mut idx = 0u32;
            let mut exists = BOOL(0);
            let _ = strings.FindLocaleName(w!("en-US"), &mut idx, &mut exists);
            if !exists.as_bool() {
                idx = 0;
            }
            let Ok(len) = strings.GetStringLength(idx) else {
                continue;
            };
            if len == 0 || len > 256 {
                continue;
            }
            let mut buf = vec![0u16; len as usize + 1];
            if strings.GetString(idx, &mut buf).is_err() {
                continue;
            }
            let name = String::from_utf16_lossy(&buf[..len as usize]);
            if !name.trim().is_empty() {
                names.push(name);
            }
        }
    }
    names.sort_by_key(|name| name.to_ascii_lowercase());
    names.dedup_by(|a, b| a.eq_ignore_ascii_case(b));
    names
}

/// DrawText APIs consume a UTF-16 slice, not an owned Windows string.
/// The common path stays on the stack; arbitrarily long strings retain full content.
pub fn with_utf16<R>(text: &str, use_text: impl FnOnce(&[u16]) -> R) -> R {
    let mut inline = [0u16; 128];
    let mut len = 0;
    let mut long = Vec::new();
    for unit in text.encode_utf16() {
        if len < inline.len() { inline[len] = unit; }
        else {
            if long.is_empty() {
                long.reserve(text.encode_utf16().count());
                long.extend_from_slice(&inline);
            }
            long.push(unit);
        }
        len += 1;
    }
    if len <= inline.len() { use_text(&inline[..len]) } else { use_text(&long) }
}

/// Shared hardware-accelerated GPU engine (D3D11 + DXGI + Direct2D 1.3 + DirectWrite).
pub struct GpuContext {
    pub d3d_device: ID3D11Device,
    pub dxgi_factory: IDXGIFactory2,
    _d2d_factory: ID2D1Factory6,
    pub d2d_device: ID2D1Device5,
    pub dwrite_factory: IDWriteFactory,
    pub gpu_name: String,
    pub is_hardware: bool,
}

impl GpuContext {
    pub fn new() -> Result<Self> {
        unsafe {
            let feature_levels = [
                D3D_FEATURE_LEVEL_11_1,
                D3D_FEATURE_LEVEL_11_0,
                D3D_FEATURE_LEVEL_10_1,
                D3D_FEATURE_LEVEL_10_0,
            ];
            let mut d3d_device: Option<ID3D11Device> = None;
            let mut actual_level = D3D_FEATURE_LEVEL(0);

            let mut is_hardware = true;
            let hr = D3D11CreateDevice(
                None,
                D3D_DRIVER_TYPE_HARDWARE,
                None,
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                Some(&feature_levels),
                D3D11_SDK_VERSION,
                Some(&mut d3d_device),
                Some(&mut actual_level),
                None,
            );
            if hr.is_err() {
                is_hardware = false;
                D3D11CreateDevice(
                    None,
                    D3D_DRIVER_TYPE_WARP,
                    None,
                    D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                    Some(&feature_levels),
                    D3D11_SDK_VERSION,
                    Some(&mut d3d_device),
                    Some(&mut actual_level),
                    None,
                )?;
            }
            let d3d_device = d3d_device.unwrap();
            let dxgi_device: IDXGIDevice = d3d_device.cast()?;
            let adapter = dxgi_device.GetAdapter()?;
            let desc = adapter.GetDesc()?;
            let gpu_name = utf16_z_to_string(&desc.Description);
            let dxgi_factory: IDXGIFactory2 = adapter.GetParent()?;

            let options = D2D1_FACTORY_OPTIONS::default();
            let d2d_factory: ID2D1Factory6 =
                D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, Some(&options))?;
            let d2d_device = d2d_factory.CreateDevice(&dxgi_device)?;

            let dwrite_factory: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?;

            Ok(Self {
                d3d_device,
                dxgi_factory,
                _d2d_factory: d2d_factory,
                d2d_device,
                dwrite_factory,
                gpu_name,
                is_hardware,
            })
        }
    }

    pub fn trim_gpu_memory(&self) {
        unsafe {
            self.d2d_device.ClearResources(0);
            if let Ok(dxgi3) = self.d3d_device.cast::<IDXGIDevice3>() {
                dxgi3.Trim();
            }
        }
    }

    /// Deeply reclaims GPU transient caches, unused COM DLL pages, fragmented heap blocks,
    /// and cold working-set pages without disturbing active rendering state.
    pub fn trim_process_memory(&self) {
        #[link(name = "kernel32")]
        extern "system" {
            fn GetProcessHeap() -> *mut std::ffi::c_void;
            fn HeapCompact(hheap: *mut std::ffi::c_void, dwflags: u32) -> usize;
        }
        self.trim_gpu_memory();
        unsafe {
            windows::Win32::System::Com::CoFreeUnusedLibraries();
            let heap = GetProcessHeap();
            if !heap.is_null() {
                let _ = HeapCompact(heap, 0);
            }
            let _ = windows::Win32::System::ProcessStatus::EmptyWorkingSet(
                windows::Win32::System::Threading::GetCurrentProcess(),
            );
        }
    }

    /// Creates a premultiplied alpha DXGI SwapChain for DirectComposition / Windows.UI.Composition.
    pub fn create_composition_swap_chain(
        &self,
        width: u32,
        height: u32,
    ) -> Result<IDXGISwapChain1> {
        let desc = DXGI_SWAP_CHAIN_DESC1 {
            Width: width.max(1),
            Height: height.max(1),
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            Stereo: false.into(),
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
            BufferCount: 2,
            Scaling: DXGI_SCALING_STRETCH,
            SwapEffect: DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL,
            AlphaMode: DXGI_ALPHA_MODE_PREMULTIPLIED,
            Flags: 0,
        };
        unsafe {
            self.dxgi_factory
                .CreateSwapChainForComposition(&self.d3d_device, &desc, None)
        }
    }

    pub fn create_device_context(&self, dpi: f32) -> Result<ID2D1DeviceContext5> {
        unsafe {
            let dc = self
                .d2d_device
                .CreateDeviceContext(D2D1_DEVICE_CONTEXT_OPTIONS_NONE)?;
            dc.SetDpi(dpi, dpi);
            dc.SetUnitMode(D2D1_UNIT_MODE_DIPS);
            // The swap chain is premultiplied-alpha, so D2D cannot use ClearType here and
            // every glyph is rasterized with grayscale AA (1x horizontal resolution).
            // Hinting stems to whole pixels (RENDERING_MODE_NATURAL) plus high enhanced
            // contrast turns small CJK glyph edges into hard stair-steps under grayscale AA.
            // RENDERING_MODE_NATURAL_SYMMETRIC antialiases outlines on both axes, and a
            // lower contrast keeps those soft edges from being sharpened back into jaggies.
            if let Ok(params) = self.dwrite_factory.CreateCustomRenderingParams(
                1.8,
                0.45,
                0.0,
                DWRITE_PIXEL_GEOMETRY_FLAT,
                DWRITE_RENDERING_MODE_NATURAL_SYMMETRIC,
            ) {
                dc.SetTextRenderingParams(&params);
            }
            Ok(dc)
        }
    }

    pub fn bind_swap_chain_target(
        &self,
        dc: &ID2D1DeviceContext5,
        swap_chain: &IDXGISwapChain1,
        dpi: f32,
    ) -> Result<ID2D1Bitmap1> {
        unsafe {
            let surface: IDXGISurface = swap_chain.GetBuffer(0)?;
            let props = D2D1_BITMAP_PROPERTIES1 {
                pixelFormat: D2D1_PIXEL_FORMAT {
                    format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
                },
                dpiX: dpi,
                dpiY: dpi,
                bitmapOptions: D2D1_BITMAP_OPTIONS_TARGET | D2D1_BITMAP_OPTIONS_CANNOT_DRAW,
                ..Default::default()
            };
            let bitmap = dc.CreateBitmapFromDxgiSurface(&surface, Some(&props))?;
            dc.SetTarget(&bitmap);
            Ok(bitmap)
        }
    }

    /// Creates an offscreen GPU render target bitmap for real-time D2D1GaussianBlur transitions.
    pub fn create_offscreen_bitmap(
        &self,
        dc: &ID2D1DeviceContext5,
        width_px: u32,
        height_px: u32,
        dpi: f32,
    ) -> Result<ID2D1Bitmap1> {
        unsafe {
            let props = D2D1_BITMAP_PROPERTIES1 {
                pixelFormat: D2D1_PIXEL_FORMAT {
                    format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
                },
                dpiX: dpi,
                dpiY: dpi,
                bitmapOptions: D2D1_BITMAP_OPTIONS_TARGET,
                ..Default::default()
            };
            dc.CreateBitmap(
                windows::Win32::Graphics::Direct2D::Common::D2D_SIZE_U {
                    width: width_px.max(1),
                    height: height_px.max(1),
                },
                None,
                0,
                &props,
            )
        }
    }

    pub fn create_gaussian_blur_effect(&self, dc: &ID2D1DeviceContext5) -> Result<ID2D1Effect> {
        unsafe { dc.CreateEffect(&CLSID_D2D1GaussianBlur) }
    }

    /// Creates a DirectWrite text format using native Windows CJK-ready typography (zero RAM bloat).
    pub fn create_text_format(
        &self,
        family: &str,
        size: f32,
        weight: DWRITE_FONT_WEIGHT,
        h_align: DWRITE_TEXT_ALIGNMENT,
        v_align: DWRITE_PARAGRAPH_ALIGNMENT,
        ellipsis: bool,
    ) -> Result<IDWriteTextFormat> {
        let font_override = UI_FONT_FAMILY
            .read()
            .ok()
            .map(|guard| guard.clone())
            .unwrap_or_default();
        let family = if font_override.is_empty() {
            family
        } else {
            font_override.as_str()
        };
        let scale = UI_FONT_SIZE_PX.load(Ordering::Relaxed) as f32
            / UI_FONT_SIZE_PX_DEFAULT as f32;
        let design_size = size;
        let mut size = size * scale;
        unsafe {
            let mut fmt = self.dwrite_factory.CreateTextFormat(
                &HSTRING::from(family),
                None,
                weight,
                DWRITE_FONT_STYLE_NORMAL,
                DWRITE_FONT_STRETCH_NORMAL,
                size,
                &HSTRING::from("zh-CN"),
            )?;
            // Only font changes pay for measuring. Keep the native default exactly as before.
            if !font_override.is_empty() || scale != 1.0 {
                let height = design_size * 1.35;
                let sample_text = w!("ÀÉÂÜAgjpqy 0123456789 字体说明测试");
                let sample = sample_text.as_wide();
                let probe = self.dwrite_factory.CreateTextLayout(&sample, &fmt, 4096.0, height)?;
                probe.SetParagraphAlignment(windows::Win32::Graphics::DirectWrite::DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
                for _ in 0..3 {
                    let ink = probe.GetOverhangMetrics()?;
                    let ink_height = height + ink.top + ink.bottom;
                    if ink_height <= height - 1.0 { break; }
                    size *= (height - 1.0) / ink_height;
                    probe.SetFontSize(size, DWRITE_TEXT_RANGE { startPosition: 0, length: sample.len() as u32 })?;
                }
                let ink = probe.GetOverhangMetrics()?;
                let mut lines = [DWRITE_LINE_METRICS::default(); 1];
                let mut count = 0;
                probe.GetLineMetrics(Some(&mut lines), &mut count)?;
                let baseline = (height - lines[0].height) * 0.5 + lines[0].baseline
                    + (ink.top - ink.bottom) * 0.5;
                fmt = self.dwrite_factory.CreateTextFormat(&HSTRING::from(family), None, weight,
                    DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_STRETCH_NORMAL, size, &HSTRING::from("zh-CN"))?;
                fmt.SetLineSpacing(DWRITE_LINE_SPACING_METHOD_UNIFORM, height, baseline)?;
            }
            fmt.SetTextAlignment(h_align)?;
            fmt.SetParagraphAlignment(v_align)?;
            fmt.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;
            if ellipsis {
                let sign = self.dwrite_factory.CreateEllipsisTrimmingSign(&fmt)?;
                let trimming = DWRITE_TRIMMING {
                    granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER,
                    delimiter: 0,
                    delimiterCount: 0,
                };
                fmt.SetTrimming(&trimming, &sign)?;
            }
            Ok(fmt)
        }
    }

}

#[inline]
pub fn rgba(r: f32, g: f32, b: f32, a: f32) -> D2D1_COLOR_F {
    D2D1_COLOR_F { r, g, b, a }
}

/// Samples the album art pixels (BGRA premultiplied) and returns a vivid, luminous accent color.
fn extract_vibrant_accent(bgra: &[u8], w: u32, h: u32) -> [f32; 3] {
    if w == 0 || h == 0 || bgra.len() < 4 {
        return [0.38, 0.72, 0.98];
    }
    let step_x = (w / 24).max(1);
    let step_y = (h / 24).max(1);
    let mut sum_r = 0.0f32;
    let mut sum_g = 0.0f32;
    let mut sum_b = 0.0f32;
    let mut sum_w = 0.0f32;

    let mut y = 0;
    while y < h {
        let mut x = 0;
        while x < w {
            let idx = ((y * w + x) * 4) as usize;
            if idx + 3 < bgra.len() {
                let b = bgra[idx] as f32 / 255.0;
                let g = bgra[idx + 1] as f32 / 255.0;
                let r = bgra[idx + 2] as f32 / 255.0;
                let a = bgra[idx + 3] as f32 / 255.0;
                if a > 0.2 {
                    let max_c = r.max(g).max(b);
                    let min_c = r.min(g).min(b);
                    let sat = if max_c > 0.01 {
                        (max_c - min_c) / max_c
                    } else {
                        0.0
                    };
                    let luma = 0.299 * r + 0.587 * g + 0.114 * b;
                    // Favor saturated, mid-to-bright colors
                    let weight = (0.15 + sat * 2.4) * (1.0 - (luma - 0.55).abs()).max(0.15);
                    sum_r += r * weight;
                    sum_g += g * weight;
                    sum_b += b * weight;
                    sum_w += weight;
                }
            }
            x += step_x;
        }
        y += step_y;
    }

    if sum_w <= 1e-4 {
        return [0.38, 0.72, 0.98];
    }

    let mut r = sum_r / sum_w;
    let mut g = sum_g / sum_w;
    let mut b = sum_b / sum_w;

    // Boost brightness & saturation slightly so it pops beautifully on glass/dark surfaces
    let max_c = r.max(g).max(b).max(0.001);
    if max_c < 0.78 {
        let scale = 0.84 / max_c;
        r = (r * scale).min(1.0);
        g = (g * scale).min(1.0);
        b = (b * scale).min(1.0);
    }
    let avg = (r + g + b) / 3.0;
    r = (avg + (r - avg) * 1.25).clamp(0.22, 1.0);
    g = (avg + (g - avg) * 1.25).clamp(0.22, 1.0);
    b = (avg + (b - avg) * 1.25).clamp(0.22, 1.0);
    [r, g, b]
}

fn utf16_z_to_string(buf: &[u16]) -> String {
    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..end]).trim().to_string()
}

/// Accurate Windows OS version (via `ntdll!RtlGetVersion`, unaffected by manifest lies).
#[derive(Debug, Clone, Copy)]
pub struct WindowsVersion {
    pub major: u32,
    pub minor: u32,
    pub build: u32,
}

impl WindowsVersion {
    pub fn is_win11(self) -> bool {
        self.major > 10 || (self.major == 10 && self.build >= 22000)
    }

    pub fn is_win11_22h2_or_newer(self) -> bool {
        self.major > 10 || (self.major == 10 && self.build >= 22621)
    }

    pub fn ui_display_font(self) -> &'static str {
        if self.is_win11() {
            "Segoe UI Variable Display"
        } else {
            "Segoe UI"
        }
    }

    pub fn ui_text_font(self) -> &'static str {
        if self.is_win11() {
            "Segoe UI Variable Text"
        } else {
            "Segoe UI"
        }
    }

    pub fn os_label(self) -> String {
        if self.is_win11() {
            format!("Windows 11 (Build {})", self.build)
        } else if self.major == 10 {
            format!("Windows 10 (Build {})", self.build)
        } else {
            format!("Windows {}.{} (Build {})", self.major, self.minor, self.build)
        }
    }
}

#[repr(C)]
struct RtlOsVersionInfoW {
    dw_os_version_info_size: u32,
    dw_major_version: u32,
    dw_minor_version: u32,
    dw_build_number: u32,
    dw_platform_id: u32,
    sz_csd_version: [u16; 128],
}

pub fn windows_version() -> WindowsVersion {
    static VER: OnceLock<WindowsVersion> = OnceLock::new();
    *VER.get_or_init(|| {
        unsafe {
            if let Ok(ntdll) = windows::Win32::System::LibraryLoader::GetModuleHandleA(s!("ntdll.dll")) {
                if let Some(proc_fn) = windows::Win32::System::LibraryLoader::GetProcAddress(ntdll, s!("RtlGetVersion")) {
                    let rtl_get_version: extern "system" fn(*mut RtlOsVersionInfoW) -> i32 =
                        std::mem::transmute(proc_fn);
                    let mut info = RtlOsVersionInfoW {
                        dw_os_version_info_size: size_of::<RtlOsVersionInfoW>() as u32,
                        dw_major_version: 0,
                        dw_minor_version: 0,
                        dw_build_number: 0,
                        dw_platform_id: 0,
                        sz_csd_version: [0; 128],
                    };
                    if rtl_get_version(&mut info) == 0 && info.dw_major_version > 0 {
                        return WindowsVersion {
                            major: info.dw_major_version,
                            minor: info.dw_minor_version,
                            build: info.dw_build_number,
                        };
                    }
                }
            }
        }
        WindowsVersion {
            major: 10,
            minor: 0,
            build: 19045,
        }
    })
}

static SYSTEM_THEME: AtomicU8 = AtomicU8::new(0);

pub fn system_uses_dark_theme() -> bool {
    match SYSTEM_THEME.load(Ordering::Relaxed) {
        0 => refresh_system_theme(),
        value => value == 2,
    }
}

pub fn refresh_system_theme() -> bool {
    use windows::core::w;
    use windows::Win32::System::Registry::{RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_DWORD};
    let dark = unsafe {
        let mut val: u32 = 0;
        let mut cb: u32 = size_of::<u32>() as u32;
        let err = RegGetValueW(
            HKEY_CURRENT_USER,
            w!("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize"),
            w!("AppsUseLightTheme"),
            RRF_RT_REG_DWORD,
            None,
            Some(&mut val as *mut _ as *mut _),
            Some(&mut cb),
        );
        !err.is_ok() || val == 0
    };
    SYSTEM_THEME.store(if dark { 2 } else { 1 }, Ordering::Relaxed);
    dark
}

/// Returns (working_set_mb, private_mb) for live performance telemetry in Settings.
pub fn get_process_memory_mb() -> (f32, f32) {
    unsafe {
        let mut pmc = PROCESS_MEMORY_COUNTERS_EX::default();
        pmc.cb = size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32;
        if GetProcessMemoryInfo(
            GetCurrentProcess(),
            &mut pmc as *mut _ as *mut _,
            pmc.cb,
        )
        .is_ok()
        {
            let ws = pmc.WorkingSetSize as f32 / (1024.0 * 1024.0);
            let priv_b = pmc.PrivateUsage as f32 / (1024.0 * 1024.0);
            return (ws, priv_b);
        }
    }
    (0.0, 0.0)
}

#[cfg(test)]
mod ui_font_tests {
    use super::*;
    use std::sync::Mutex;

    // Font settings are process-global; serialize tests that mutate them.
    static FONT_LOCK: Mutex<()> = Mutex::new(());

    #[test]
    fn installed_fonts_fit_the_fixed_ui_rows_at_all_allowed_sizes() {
        use windows::Win32::Graphics::DirectWrite::{DWRITE_FONT_WEIGHT_NORMAL,
            DWRITE_TEXT_ALIGNMENT_LEADING, DWRITE_PARAGRAPH_ALIGNMENT_CENTER};
        let _guard = FONT_LOCK.lock().unwrap();
        let gpu = GpuContext::new().unwrap();
        let sample: Vec<u16> = "ÀÉÂÜAgjpqy 0123456789 字体说明测试".encode_utf16().collect();
        let fonts = installed_font_families();
        assert!(!fonts.is_empty());
        for name in &fonts {
            for size in UI_FONT_SIZE_PX_MIN..=UI_FONT_SIZE_PX_MAX {
                set_ui_font(name, size);
                for (base, height) in [(11.2, 16.0), (12.8, 18.0), (11.5, 17.0)] {
                    let fmt = gpu.create_text_format("Microsoft YaHei UI", base, DWRITE_FONT_WEIGHT_NORMAL,
                        DWRITE_TEXT_ALIGNMENT_LEADING, DWRITE_PARAGRAPH_ALIGNMENT_CENTER, true).unwrap();
                    let ink = unsafe { gpu.dwrite_factory.CreateTextLayout(&sample, &fmt, 4096.0, height)
                        .unwrap().GetOverhangMetrics().unwrap() };
                    assert!(ink.top <= 0.1 && ink.bottom <= 0.1,
                        "{name} size={size} base={base} h={height}: {ink:?}");
                }
            }
        }
        set_ui_font("", UI_FONT_SIZE_PX_DEFAULT);
    }

    #[test]
    fn generation_bumps_only_on_actual_font_change() {
        let _guard = FONT_LOCK.lock().unwrap();
        set_ui_font("", UI_FONT_SIZE_PX_DEFAULT);
        let base = ui_font_generation();

        set_ui_font("", UI_FONT_SIZE_PX_DEFAULT);
        assert_eq!(
            ui_font_generation(),
            base,
            "identical font must not trigger a rebuild"
        );

        set_ui_font("Consolas", UI_FONT_SIZE_PX_DEFAULT);
        assert_eq!(
            ui_font_generation(),
            base + 1,
            "family change must trigger a rebuild"
        );

        set_ui_font("Consolas", UI_FONT_SIZE_PX_DEFAULT + 1);
        assert_eq!(
            ui_font_generation(),
            base + 2,
            "size change must trigger a rebuild"
        );

        set_ui_font("Consolas", UI_FONT_SIZE_PX_DEFAULT + 1);
        assert_eq!(
            ui_font_generation(),
            base + 2,
            "identical values must not trigger a rebuild"
        );

        set_ui_font("", UI_FONT_SIZE_PX_MAX + 10);
        assert_eq!(
            UI_FONT_SIZE_PX.load(Ordering::Relaxed),
            UI_FONT_SIZE_PX_MAX,
            "size is clamped"
        );
        assert_eq!(ui_font_generation(), base + 3);

        // Restore process-global defaults for other tests.
        set_ui_font("", UI_FONT_SIZE_PX_DEFAULT);
    }
}

#[cfg(test)]
mod utf16_regression_tests {
    #[test]
    fn stack_and_overflow_paths_preserve_all_utf16_units() {
        for text in [String::new(), "ASCII\0text".into(), "😀𠀀中文".into(), "中".repeat(80), "😀".repeat(64), "😀".repeat(65), "混合abc😀".repeat(200)] {
            let expected: Vec<_> = text.encode_utf16().collect();
            super::with_utf16(&text, |actual| assert_eq!(actual, expected));
        }
    }
}
