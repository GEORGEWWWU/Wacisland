use windows::core::{Interface, Result};
use windows::Win32::Graphics::Direct2D::Common::{
    D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_PIXEL_FORMAT, D2D_SIZE_U,
};
use windows::Win32::Graphics::Direct2D::{
    ID2D1Bitmap1, ID2D1DeviceContext5, D2D1_BITMAP_PROPERTIES1,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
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
            // The cover is at most 50 DIP. 256 physical pixels are enough
            // even at Windows' 500% scale.
            let edge = side.min(256);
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
