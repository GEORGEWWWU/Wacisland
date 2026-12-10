use windows::core::{Interface, Result};
use windows::Win32::Graphics::Direct2D::Common::{
    D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_PIXEL_FORMAT, D2D_SIZE_U,
};
use windows::Win32::Graphics::Direct2D::{
    ID2D1Bitmap1, ID2D1DeviceContext5, D2D1_BITMAP_PROPERTIES1,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Gdi::{
    CreateCompatibleDC, DeleteDC, DeleteObject, GetDIBits, GetObjectW, BITMAP, BITMAPINFO,
    BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS, HBITMAP,
};
use windows::Win32::UI::WindowsAndMessaging::{GetIconInfo, HICON, ICONINFO};
use windows::Win32::Graphics::Imaging::{
    CLSID_WICImagingFactory, GUID_WICPixelFormat32bppPBGRA, IWICBitmapSource, IWICImagingFactory,
    WICBitmapDitherTypeNone, WICBitmapInterpolationModeFant, WICBitmapPaletteTypeCustom,
    WICDecodeMetadataCacheOnDemand, WICRect,
};
use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_INPROC_SERVER};
use windows::Win32::UI::Shell::SHCreateMemStream;

#[derive(Debug)]
pub struct AlbumArt {
    edge: u32,
    pixels: Box<[u8]>,
    pub accent: [f32; 3],
}

impl AlbumArt {
    pub fn decode(bytes: &[u8]) -> Result<Self> {
        Self::decode_with_max_edge(bytes, 160)
    }

    pub fn decode_toast_icon(bytes: &[u8]) -> Result<Self> {
        Self::decode_with_max_edge(bytes, 128)
    }

    pub fn decode_with_max_edge(bytes: &[u8], max_edge: u32) -> Result<Self> {
        unsafe {
            let factory: IWICImagingFactory =
                CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)?;
            let stream =
                SHCreateMemStream(Some(bytes)).ok_or_else(|| windows::core::Error::from_win32())?;
            let decoder = factory.CreateDecoderFromStream(
                &stream,
                std::ptr::null(),
                WICDecodeMetadataCacheOnDemand,
            )?;
            let frame = decoder.GetFrame(0)?;
            let mut width = 0;
            let mut height = 0;
            frame.GetSize(&mut width, &mut height)?;
            let side = width.min(height);
            if side == 0 || u64::from(width) * u64::from(height) > 24_000_000 {
                return Err(windows::core::Error::from_hresult(
                    windows::Win32::Foundation::E_INVALIDARG,
                ));
            }
            let source: IWICBitmapSource = if width != height {
                let clip = factory.CreateBitmapClipper()?;
                clip.Initialize(
                    &frame,
                    &WICRect {
                        X: ((width - side) / 2) as i32,
                        Y: ((height - side) / 2) as i32,
                        Width: side as i32,
                        Height: side as i32,
                    },
                )?;
                clip.cast()?
            } else {
                frame.cast()?
            };
            // Cover is at most 48-50 DIP; 160px covers >300% DPI cleanly while cutting RAM/VRAM by 61%.
            let edge = side.min(max_edge.max(32));
            let source: IWICBitmapSource = if edge < side {
                let scaler = factory.CreateBitmapScaler()?;
                scaler.Initialize(&source, edge, edge, WICBitmapInterpolationModeFant)?;
                scaler.cast()?
            } else {
                source
            };
            let converter = factory.CreateFormatConverter()?;
            converter.Initialize(
                &source,
                &GUID_WICPixelFormat32bppPBGRA,
                WICBitmapDitherTypeNone,
                None,
                0.0,
                WICBitmapPaletteTypeCustom,
            )?;

            let stride = edge * 4;
            let mut pixels = vec![0u8; (stride * edge) as usize];
            converter.CopyPixels(std::ptr::null(), stride, &mut pixels)?;
            let accent = super::extract_vibrant_accent(&pixels, edge, edge);

            Ok(Self {
                edge,
                pixels: pixels.into_boxed_slice(),
                accent,
            })
        }
    }

    /// Converts a Win32 `HICON` (e.g. from `PrivateExtractIconsW`) into a premultiplied square `AlbumArt`.
    /// Caller still owns `hicon` and must call `DestroyIcon`.
    pub fn from_hicon(hicon: HICON) -> Option<Self> {
        unsafe {
            let mut info = ICONINFO::default();
            if GetIconInfo(hicon, &mut info).is_err() {
                return None;
            }
            let art = if !info.hbmColor.is_invalid() {
                Self::from_hbitmap(info.hbmColor)
            } else {
                None
            };
            if !info.hbmColor.is_invalid() {
                let _ = DeleteObject(info.hbmColor);
            }
            if !info.hbmMask.is_invalid() {
                let _ = DeleteObject(info.hbmMask);
            }
            art
        }
    }

    /// Converts a Windows `HBITMAP` (32-bit BGRA icon)
    /// into a premultiplied square `AlbumArt` GPU-ready buffer. Caller still owns `hbitmap`.
    pub fn from_hbitmap(hbitmap: HBITMAP) -> Option<Self> {
        unsafe {
            let mut bm = BITMAP::default();
            if GetObjectW(
                hbitmap,
                std::mem::size_of::<BITMAP>() as i32,
                Some((&mut bm as *mut BITMAP).cast()),
            ) == 0
            {
                return None;
            }
            let w = bm.bmWidth.max(0) as u32;
            let h = bm.bmHeight.max(0) as u32;
            if w == 0 || h == 0 || w > 512 || h > 512 {
                return None;
            }
            let mut bmi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: w as i32,
                    biHeight: -(h as i32), // top-down DIB
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut raw = vec![0u8; (w * h * 4) as usize];
            let hdc = CreateCompatibleDC(None);
            if hdc.is_invalid() {
                return None;
            }
            let lines = GetDIBits(
                hdc,
                hbitmap,
                0,
                h,
                Some(raw.as_mut_ptr().cast()),
                &mut bmi,
                DIB_RGB_COLORS,
            );
            let _ = DeleteDC(hdc);
            if lines == 0 {
                return None;
            }

            // Detect whether alpha channel is populated; premultiply for Direct2D
            let has_alpha = raw.chunks_exact(4).any(|px| px[3] != 0);
            if !has_alpha {
                // Legacy opaque icon without alpha
                for px in raw.chunks_exact_mut(4) {
                    px[3] = 255;
                }
            } else {
                for px in raw.chunks_exact_mut(4) {
                    let a = px[3] as u16;
                    px[0] = ((px[0] as u16 * a + 127) / 255) as u8;
                    px[1] = ((px[1] as u16 * a + 127) / 255) as u8;
                    px[2] = ((px[2] as u16 * a + 127) / 255) as u8;
                }
            }

            // Reject completely blank/transparent icons
            if !raw.chunks_exact(4).any(|px| px[3] > 8) {
                return None;
            }

            let edge = w.min(h);
            let pixels = if w == h {
                raw
            } else {
                let ox = (w - edge) / 2;
                let oy = (h - edge) / 2;
                let mut sq = vec![0u8; (edge * edge * 4) as usize];
                for y in 0..edge {
                    let src_start = (((oy + y) * w + ox) * 4) as usize;
                    let dst_start = (y * edge * 4) as usize;
                    let row_bytes = (edge * 4) as usize;
                    sq[dst_start..dst_start + row_bytes]
                        .copy_from_slice(&raw[src_start..src_start + row_bytes]);
                }
                sq
            };
            let accent = super::extract_vibrant_accent(&pixels, edge, edge);
            Some(Self {
                edge,
                pixels: pixels.into_boxed_slice(),
                accent,
            })
        }
    }

    pub fn upload(&self, dc: &ID2D1DeviceContext5) -> Result<ID2D1Bitmap1> {
        let props = D2D1_BITMAP_PROPERTIES1 {
            pixelFormat: D2D1_PIXEL_FORMAT {
                format: DXGI_FORMAT_B8G8R8A8_UNORM,
                alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
            },
            dpiX: 96.0,
            dpiY: 96.0,
            ..Default::default()
        };
        unsafe {
            dc.CreateBitmap(
                D2D_SIZE_U {
                    width: self.edge,
                    height: self.edge,
                },
                Some(self.pixels.as_ptr().cast()),
                self.edge * 4,
                &props,
            )
        }
    }
}
