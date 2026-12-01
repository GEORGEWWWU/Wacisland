pub mod backdrop;
pub mod svg;

use std::mem::size_of;
use std::sync::OnceLock;
use windows::core::{s, Interface, Result, HSTRING};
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
use windows::Win32::Graphics::DirectWrite::{
    DWriteCreateFactory, IDWriteFactory, IDWriteTextFormat, DWRITE_FACTORY_TYPE_SHARED,
    DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_WEIGHT,
    DWRITE_PARAGRAPH_ALIGNMENT, DWRITE_TEXT_ALIGNMENT, DWRITE_TRIMMING,
    DWRITE_TRIMMING_GRANULARITY_CHARACTER, DWRITE_WORD_WRAPPING_NO_WRAP,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_ALPHA_MODE_PREMULTIPLIED, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::{
    IDXGIDevice, IDXGIDevice3, IDXGIFactory2, IDXGISurface, IDXGISwapChain1, DXGI_SCALING_STRETCH,
    DXGI_SWAP_CHAIN_DESC1, DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL, DXGI_USAGE_RENDER_TARGET_OUTPUT,
};
use windows::Win32::Graphics::Imaging::{
    CLSID_WICImagingFactory, GUID_WICPixelFormat32bppPBGRA, IWICImagingFactory,
    WICBitmapDitherTypeNone, WICBitmapPaletteTypeCustom, WICDecodeMetadataCacheOnDemand,
};
use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_INPROC_SERVER};
use windows::Win32::System::ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS_EX};
use windows::Win32::System::Threading::GetCurrentProcess;
use windows::Win32::UI::Shell::SHCreateMemStream;

/// Shared hardware-accelerated GPU engine (D3D11 + DXGI + Direct2D 1.3 + DirectWrite + WIC).
pub struct GpuContext {
    pub d3d_device: ID3D11Device,
    pub dxgi_factory: IDXGIFactory2,
    _d2d_factory: ID2D1Factory6,
    pub d2d_device: ID2D1Device5,
    pub dwrite_factory: IDWriteFactory,
    pub wic_factory: IWICImagingFactory,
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
            let wic_factory: IWICImagingFactory =
                CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)?;

            Ok(Self {
                d3d_device,
                dxgi_factory,
                _d2d_factory: d2d_factory,
                d2d_device,
                dwrite_factory,
                wic_factory,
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
        unsafe {
            let fmt = self.dwrite_factory.CreateTextFormat(
                &HSTRING::from(family),
                None,
                weight,
                DWRITE_FONT_STYLE_NORMAL,
                DWRITE_FONT_STRETCH_NORMAL,
                size,
                &HSTRING::from("zh-CN"),
            )?;
            fmt.SetTextAlignment(h_align)?;
            fmt.SetParagraphAlignment(v_align)?;
            if ellipsis {
                fmt.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;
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

    /// Decodes encoded image bytes (PNG/JPEG/BMP from SMTC thumbnail) directly via WIC into a GPU bitmap
    /// AND extracts a vibrant accent color `[r, g, b]` in 0..=1 range.
    pub fn decode_album_art(
        &self,
        dc: &ID2D1DeviceContext5,
        bytes: &[u8],
    ) -> Result<(ID2D1Bitmap1, [f32; 3])> {
        unsafe {
            let stream = SHCreateMemStream(Some(bytes))
                .ok_or_else(|| windows::core::Error::from_win32())?;
            let decoder = self.wic_factory.CreateDecoderFromStream(
                &stream,
                std::ptr::null(),
                WICDecodeMetadataCacheOnDemand,
            )?;
            let frame = decoder.GetFrame(0)?;
            let converter = self.wic_factory.CreateFormatConverter()?;
            converter.Initialize(
                &frame,
                &GUID_WICPixelFormat32bppPBGRA,
                WICBitmapDitherTypeNone,
                None,
                0.0,
                WICBitmapPaletteTypeCustom,
            )?;

            let mut w = 0u32;
            let mut h = 0u32;
            converter.GetSize(&mut w, &mut h)?;

            // Copy pixels once to extract dominant vibrant accent color + upload to GPU
            let stride = w * 4;
            let mut pixels = vec![0u8; (stride * h) as usize];
            converter.CopyPixels(std::ptr::null(), stride, &mut pixels)?;
            let accent = extract_vibrant_accent(&pixels, w, h);

            let props = D2D1_BITMAP_PROPERTIES1 {
                pixelFormat: D2D1_PIXEL_FORMAT {
                    format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
                },
                dpiX: 96.0,
                dpiY: 96.0,
                ..Default::default()
            };
            let bitmap = dc.CreateBitmap(
                windows::Win32::Graphics::Direct2D::Common::D2D_SIZE_U {
                    width: w.max(1),
                    height: h.max(1),
                },
                Some(pixels.as_ptr() as *const _),
                stride,
                &props,
            )?;
            Ok((bitmap, accent))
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

/// Queries Windows HKCU `AppsUseLightTheme` to detect live system Dark/Light mode (Win10 & Win11).
pub fn system_uses_dark_theme() -> bool {
    use windows::core::w;
    use windows::Win32::System::Registry::{RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_DWORD};
    unsafe {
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
        if err.is_ok() {
            return val == 0;
        }
    }
    true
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
