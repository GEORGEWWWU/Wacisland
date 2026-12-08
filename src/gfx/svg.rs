use std::borrow::Cow;
use std::collections::HashMap;
use windows::core::w;
use windows::Foundation::Numerics::Matrix3x2;
use windows::Win32::Graphics::Direct2D::Common::D2D_SIZE_F;
use windows::Win32::Graphics::Direct2D::{
    ID2D1DeviceContext5, ID2D1SvgDocument, ID2D1SvgElement, D2D1_SVG_ATTRIBUTE_POD_TYPE_FLOAT,
};
use windows::Win32::UI::Shell::SHCreateMemStream;

#[allow(dead_code)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum IconKind {
    Play,
    Pause,
    SkipPrev,
    SkipNext,
    Music,
    Settings,
    Sliders,
    Sparkles,
    Layers,
    Info,
    Close,
    Minimize,
    Reset,
    Check,
    Cpu,
    Clock,
    Folder,
    Eye,
    Brand,
    ChevronDown,
    Monitor,
    Gauge,
    Network,
    Weather,
    ChevronLeft,
    ChevronRight,
    Pointer,
    Keyboard,
    Volume,
    VolumeMuted,
    Usb,
    NetworkOff,
    Sunny, Moon, PartlyCloudy, Cloudy, Rain, Snow, Storm, Fog,
}

/// GPU-native SVG icon cache backed by Direct2D 1.3 `ID2D1SvgDocument`.
/// Zero external SVG rasterizer bloat, razor-sharp at every DPI.
pub struct SvgIconCache {
    docs: HashMap<(IconKind, u32), (ID2D1SvgDocument, ID2D1SvgElement, u8)>,
}

impl SvgIconCache {
    pub fn new() -> Self {
        Self {
            docs: HashMap::new(),
        }
    }

    pub fn clear(&mut self) {
        self.docs.clear();
    }

    /// Draws a crisp GPU vector SVG icon centered at `(x, y)` with logical size `size` (dp).
    pub fn draw(
        &mut self,
        dc: &ID2D1DeviceContext5,
        icon: IconKind,
        x: f32,
        y: f32,
        size: f32,
        rgb_hex: u32,
        opacity: f32,
    ) {
        let alpha_q = (opacity.clamp(0.0, 1.0) * 20.0).round() as u8;
        if alpha_q == 0 {
            return;
        }
        let is_brand = icon == IconKind::Brand;
        let viewport_size = if is_brand { 256.0 } else { 24.0 };
        let color = if is_brand { 0 } else { rgb_hex & 0x00FF_FFFF };
        let key = (icon, color);

        if let std::collections::hash_map::Entry::Vacant(entry) = self.docs.entry(key) {
            let xml = build_svg_xml(icon, key.1);
            if let Some(stream) = unsafe { SHCreateMemStream(Some(xml.as_bytes())) } {
                let vp = D2D_SIZE_F {
                    width: viewport_size,
                    height: viewport_size,
                };
                if let Ok(doc) = unsafe { dc.CreateSvgDocument(&stream, vp) } {
                    if let Ok(root) = unsafe { doc.GetRoot() } {
                        entry.insert((doc, root, 20));
                    }
                }
            }
        }

        if let Some((doc, root, previous_alpha)) = self.docs.get_mut(&key) {
            unsafe {
                if *previous_alpha != alpha_q {
                    let alpha = f32::from(alpha_q) / 20.0;
                    for name in [w!("fill-opacity"), w!("stroke-opacity")] {
                        let _ = root.SetAttributeValue2(
                            name,
                            D2D1_SVG_ATTRIBUTE_POD_TYPE_FLOAT,
                            (&alpha as *const f32).cast(),
                            std::mem::size_of::<f32>() as u32,
                        );
                    }
                    *previous_alpha = alpha_q;
                }
                let mut prev = Matrix3x2::default();
                dc.GetTransform(&mut prev);
                let scale = size / viewport_size;
                let tx = x - size * 0.5;
                let ty = y - size * 0.5;
                let mat = Matrix3x2 {
                    M11: scale,
                    M12: 0.0,
                    M21: 0.0,
                    M22: scale,
                    M31: tx,
                    M32: ty,
                };
                let combined = mat * prev;
                dc.SetTransform(&combined);
                dc.DrawSvgDocument(&*doc);
                dc.SetTransform(&prev);
            }
        }
    }
}

fn build_svg_xml(icon: IconKind, rgb_hex: u32) -> Cow<'static, str> {
    let color = format!("#{:06X}", rgb_hex & 0x00FF_FFFF);
    let body = match icon {
        IconKind::Sunny => String::from(r##"<defs><linearGradient id="cloud" x2="0" y2="1"><stop stop-color="#FFFFFF"/><stop offset="1" stop-color="#B8D0E5"/></linearGradient></defs><g stroke="#FFB52D" stroke-width="2" stroke-linecap="round"><path d="M12 2v2m0 16v2M2 12h2m16 0h2M5 5l1.5 1.5m11 11L19 19M5 19l1.5-1.5m11-11L19 5"/></g><circle cx="12" cy="12" r="6" fill="#FFC83D"/><circle cx="10.5" cy="10.5" r="3.5" fill="#FFE075"/>"##),
        IconKind::Moon => String::from(r##"<defs><linearGradient id="cloud" x2="0" y2="1"><stop stop-color="#FFFFFF"/><stop offset="1" stop-color="#B8D0E5"/></linearGradient></defs><path d="M18 3A9.5 9.5 0 1 0 21 17 10 10 0 0 1 18 3Z" fill="#F7D96B"/><path d="m5 3 .7 1.3L7 5l-1.3.7L5 7l-.7-1.3L3 5l1.3-.7Z" fill="#DCEBFF"/>"##),
        IconKind::PartlyCloudy => String::from(r##"<defs><linearGradient id="cloud" x2="0" y2="1"><stop stop-color="#FFFFFF"/><stop offset="1" stop-color="#B8D0E5"/></linearGradient></defs><circle cx="7" cy="7" r="5.5" fill="#FFC83D"/><path d="M6 18h12a4 4 0 0 0 .4-8 6 6 0 0 0-11-1A4.6 4.6 0 0 0 6 18Z" fill="url(#cloud)" stroke="#8FA9C1" stroke-width=".6"/>"##),
        IconKind::Cloudy => String::from(r##"<defs><linearGradient id="cloud" x2="0" y2="1"><stop stop-color="#FFFFFF"/><stop offset="1" stop-color="#B8D0E5"/></linearGradient></defs><path d="M3 12h13a4 4 0 0 0-1-7 6 6 0 0 0-10 0 4 4 0 0 0-2 7" fill="#8FA9C1"/><path d="M6 18h12a4 4 0 0 0 .4-8 6 6 0 0 0-11-1A4.6 4.6 0 0 0 6 18Z" fill="url(#cloud)" stroke="#8FA9C1" stroke-width=".6"/>"##),
        IconKind::Rain => String::from(r##"<defs><linearGradient id="cloud" x2="0" y2="1"><stop stop-color="#FFFFFF"/><stop offset="1" stop-color="#B8D0E5"/></linearGradient></defs><path d="M6 18h12a4 4 0 0 0 .4-8 6 6 0 0 0-11-1A4.6 4.6 0 0 0 6 18Z" fill="url(#cloud)" stroke="#8FA9C1" stroke-width=".6"/><path d="m7 19-1 3m6-3-1 3m6-3-1 3" stroke="#36AFFF" stroke-width="2" stroke-linecap="round"/>"##),
        IconKind::Snow => String::from(r##"<defs><linearGradient id="cloud" x2="0" y2="1"><stop stop-color="#FFFFFF"/><stop offset="1" stop-color="#B8D0E5"/></linearGradient></defs><path d="M6 18h12a4 4 0 0 0 .4-8 6 6 0 0 0-11-1A4.6 4.6 0 0 0 6 18Z" fill="url(#cloud)" stroke="#8FA9C1" stroke-width=".6"/><g fill="#64C8F7"><circle cx="6" cy="21" r="1.5"/><circle cx="12" cy="21" r="1.5"/><circle cx="18" cy="21" r="1.5"/></g>"##),
        IconKind::Storm => String::from(r##"<defs><linearGradient id="cloud" x2="0" y2="1"><stop stop-color="#FFFFFF"/><stop offset="1" stop-color="#B8D0E5"/></linearGradient></defs><path d="M6 18h12a4 4 0 0 0 .4-8 6 6 0 0 0-11-1A4.6 4.6 0 0 0 6 18Z" fill="url(#cloud)" stroke="#8FA9C1" stroke-width=".6"/><path d="m13 12-6 8h5l-1 4 7-9h-5l2-3Z" fill="#FFD43B" stroke="#EFA12B" stroke-width=".5"/>"##),
        IconKind::Fog => String::from(r##"<defs><linearGradient id="cloud" x2="0" y2="1"><stop stop-color="#FFFFFF"/><stop offset="1" stop-color="#B8D0E5"/></linearGradient></defs><path d="M6 18h12a4 4 0 0 0 .4-8 6 6 0 0 0-11-1A4.6 4.6 0 0 0 6 18Z" fill="url(#cloud)" stroke="#8FA9C1" stroke-width=".6"/><path d="M3 19h14M7 22h14" stroke="#AFC2CF" stroke-width="2" stroke-linecap="round"/>"##),
        IconKind::Play => format!(
            r#"<path d="M7.5 5.25C7.5 4.35 8.48 3.8 9.25 4.27L19.1 10.27C19.83 10.72 19.83 11.78 19.1 12.23L9.25 18.23C8.48 18.7 7.5 18.15 7.5 17.25Z" fill="{c}"/>"#,
            c = color
        ),
        IconKind::Pause => format!(
            r#"<rect x="6.5" y="4.5" width="4" height="15" rx="1.6" fill="{c}"/><rect x="13.5" y="4.5" width="4" height="15" rx="1.6" fill="{c}"/>"#,
            c = color
        ),
        IconKind::SkipPrev | IconKind::SkipNext => {
            let transform = if icon == IconKind::SkipPrev {
                "matrix(-1 0 0 1 24 0)"
            } else {
                "matrix(1 0 0 1 0 0)"
            };
            format!(
                r#"<path transform="{transform}" d="M1.5 6.8Q1.5 5.4 2.8 6.1L11.5 11.1Q12.8 12 11.5 12.9L2.8 17.9Q1.5 18.6 1.5 17.2ZM12 6.8Q12 5.4 13.3 6.1L22 11.1Q23.3 12 22 12.9L13.3 17.9Q12 18.6 12 17.2Z" fill="{color}"/>"#
            )
        }
        IconKind::Music => format!(
            r#"<path d="M9 18V6.5L19 4.5V16" fill="none" stroke="{c}" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"/><circle cx="6.5" cy="18" r="2.5" fill="none" stroke="{c}" stroke-width="2"/><circle cx="16.5" cy="16" r="2.5" fill="none" stroke="{c}" stroke-width="2"/>"#,
            c = color
        ),
        IconKind::Settings => format!(
            r#"<circle cx="12" cy="12" r="3.2" fill="none" stroke="{c}" stroke-width="1.9"/><path d="M19.4 15a1.65 1.65 0 0 0 .33 1.82l.06.06a2 2 0 1 1-2.83 2.83l-.06-.06a1.65 1.65 0 0 0-1.82-.33 1.65 1.65 0 0 0-1 1.51V21a2 2 0 1 1-4 0v-.09A1.65 1.65 0 0 0 9 19.4a1.65 1.65 0 0 0-1.82.33l-.06.06a2 2 0 1 1-2.83-2.83l.06-.06a1.65 1.65 0 0 0 .33-1.82 1.65 1.65 0 0 0-1.51-1H3a2 2 0 1 1 0-4h.09A1.65 1.65 0 0 0 4.6 9a1.65 1.65 0 0 0-.33-1.82l-.06-.06a2 2 0 1 1 2.83-2.83l.06.06a1.65 1.65 0 0 0 1.82.33H9a1.65 1.65 0 0 0 1-1.51V3a2 2 0 1 1 4 0v.09a1.65 1.65 0 0 0 1 1.51 1.65 1.65 0 0 0 1.82-.33l.06-.06a2 2 0 1 1 2.83 2.83l-.06.06a1.65 1.65 0 0 0-.33 1.82V9a1.65 1.65 0 0 0 1.51 1H21a2 2 0 1 1 0 4h-.09a1.65 1.65 0 0 0-1.51 1z" fill="none" stroke="{c}" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"/>"#,
            c = color
        ),
        IconKind::Sliders => format!(
            r#"<line x1="4" y1="6" x2="20" y2="6" stroke="{c}" stroke-width="1.9" stroke-linecap="round"/><circle cx="9" cy="6" r="2.2" fill="{c}"/><line x1="4" y1="12" x2="20" y2="12" stroke="{c}" stroke-width="1.9" stroke-linecap="round"/><circle cx="15.5" cy="12" r="2.2" fill="{c}"/><line x1="4" y1="18" x2="20" y2="18" stroke="{c}" stroke-width="1.9" stroke-linecap="round"/><circle cx="10.5" cy="18" r="2.2" fill="{c}"/>"#,
            c = color
        ),
        IconKind::Sparkles => format!(
            r#"<path d="M12 3L13.9 8.8L19.7 10.7L13.9 12.6L12 18.4L10.1 12.6L4.3 10.7L10.1 8.8Z" fill="none" stroke="{c}" stroke-width="1.85" stroke-linejoin="round"/><path d="M19 16L19.8 18.2L22 19L19.8 19.8L19 22L18.2 19.8L16 19L18.2 18.2Z" fill="{c}"/>"#,
            c = color
        ),
        IconKind::Layers => format!(
            r#"<polygon points="12,3 21,7.8 12,12.6 3,7.8" fill="none" stroke="{c}" stroke-width="1.9" stroke-linejoin="round"/><polyline points="3,12.5 12,17.2 21,12.5" fill="none" stroke="{c}" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round"/><polyline points="3,16.8 12,21.5 21,16.8" fill="none" stroke="{c}" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round"/>"#,
            c = color
        ),
        IconKind::Info => format!(
            r#"<circle cx="12" cy="12" r="9" fill="none" stroke="{c}" stroke-width="1.9"/><line x1="12" y1="11" x2="12" y2="16.2" stroke="{c}" stroke-width="2" stroke-linecap="round"/><circle cx="12" cy="7.8" r="1.15" fill="{c}"/>"#,
            c = color
        ),
        IconKind::Close => format!(
            r#"<line x1="6.5" y1="6.5" x2="17.5" y2="17.5" stroke="{c}" stroke-width="2" stroke-linecap="round"/><line x1="17.5" y1="6.5" x2="6.5" y2="17.5" stroke="{c}" stroke-width="2" stroke-linecap="round"/>"#,
            c = color
        ),
        IconKind::Minimize => format!(
            r#"<line x1="6" y1="12.5" x2="18" y2="12.5" stroke="{c}" stroke-width="2" stroke-linecap="round"/>"#,
            c = color
        ),
        IconKind::Reset => format!(
            r#"<path d="M4.5 12a7.5 7.5 0 1 0 2.1-5.2L4.5 8.9" fill="none" stroke="{c}" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round"/><polyline points="4.5,4.2 4.5,8.9 9.2,8.9" fill="none" stroke="{c}" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round"/>"#,
            c = color
        ),
        IconKind::Check => format!(
            r#"<polyline points="5.5,12.5 10,17 18.8,7.5" fill="none" stroke="{c}" stroke-width="2.3" stroke-linecap="round" stroke-linejoin="round"/>"#,
            c = color
        ),
        IconKind::Cpu => format!(
            r#"<rect x="6" y="6" width="12" height="12" rx="2.2" fill="none" stroke="{c}" stroke-width="1.85"/><rect x="9.5" y="9.5" width="5" height="5" rx="0.8" fill="{c}"/><line x1="9" y1="3" x2="9" y2="6" stroke="{c}" stroke-width="1.8" stroke-linecap="round"/><line x1="15" y1="3" x2="15" y2="6" stroke="{c}" stroke-width="1.8" stroke-linecap="round"/><line x1="9" y1="18" x2="9" y2="21" stroke="{c}" stroke-width="1.8" stroke-linecap="round"/><line x1="15" y1="18" x2="15" y2="21" stroke="{c}" stroke-width="1.8" stroke-linecap="round"/><line x1="3" y1="9" x2="6" y2="9" stroke="{c}" stroke-width="1.8" stroke-linecap="round"/><line x1="3" y1="15" x2="6" y2="15" stroke="{c}" stroke-width="1.8" stroke-linecap="round"/><line x1="18" y1="9" x2="21" y2="9" stroke="{c}" stroke-width="1.8" stroke-linecap="round"/><line x1="18" y1="15" x2="21" y2="15" stroke="{c}" stroke-width="1.8" stroke-linecap="round"/>"#,
            c = color
        ),
        IconKind::Clock => format!(
            r#"<circle cx="12" cy="12" r="8.8" fill="none" stroke="{c}" stroke-width="1.9"/><polyline points="12,7.2 12,12 15.6,14.2" fill="none" stroke="{c}" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round"/>"#,
            c = color
        ),
        IconKind::Folder => format!(
            r#"<path d="M3.5 7.5A2 2 0 0 1 5.5 5.5H9.6L11.5 7.6H18.5A2 2 0 0 1 20.5 9.6V17A2 2 0 0 1 18.5 19H5.5A2 2 0 0 1 3.5 17Z" fill="none" stroke="{c}" stroke-width="1.9" stroke-linejoin="round"/>"#,
            c = color
        ),
        IconKind::Eye => format!(
            r#"<path d="M2.5 12C4.6 7.8 8 5.8 12 5.8C16 5.8 19.4 7.8 21.5 12C19.4 16.2 16 18.2 12 18.2C8 18.2 4.6 16.2 2.5 12Z" fill="none" stroke="{c}" stroke-width="1.9" stroke-linejoin="round"/><circle cx="12" cy="12" r="2.8" fill="none" stroke="{c}" stroke-width="1.9"/>"#,
            c = color
        ),
        IconKind::Brand => return Cow::Borrowed(include_str!("../../assets/wacisland.svg")),
        IconKind::ChevronDown => format!(
            r#"<polyline points="6,9 12,15 18,9" fill="none" stroke="{c}" stroke-width="2.1" stroke-linecap="round" stroke-linejoin="round"/>"#,
            c = color
        ),
        IconKind::Monitor => format!(
            r#"<rect x="3" y="4.5" width="18" height="12" rx="2" fill="none" stroke="{c}" stroke-width="1.9"/><line x1="8.5" y1="20" x2="15.5" y2="20" stroke="{c}" stroke-width="1.9" stroke-linecap="round"/><line x1="12" y1="16.5" x2="12" y2="20" stroke="{c}" stroke-width="1.9" stroke-linecap="round"/>"#,
            c = color
        ),
        IconKind::Gauge => format!(
            r#"<rect x="3" y="3" width="18" height="18" rx="4" fill="none" stroke="{c}" stroke-width="1.9"/><path d="M7 16v-4m5 4V7m5 9v-6" fill="none" stroke="{c}" stroke-width="1.9" stroke-linecap="round"/>"#,
            c = color
        ),
        IconKind::Network => format!(
            r#"<path d="M3 8a14 14 0 0 1 18 0M6 12a9 9 0 0 1 12 0M9 16a4.5 4.5 0 0 1 6 0" fill="none" stroke="{c}" stroke-width="1.9" stroke-linecap="round"/><circle cx="12" cy="20" r="1" fill="{c}"/>"#,
            c = color
        ),
        IconKind::Weather => format!(
            r#"<path d="M8 3v1M3 8h1M4.4 4.4l.8.8M12 4l-.7.8" fill="none" stroke="{c}" stroke-width="1.9" stroke-linecap="round"/><circle cx="8" cy="8" r="3" fill="none" stroke="{c}" stroke-width="1.9"/><path d="M7 20h10a4 4 0 0 0 .5-8 5.5 5.5 0 0 0-10-1A4.5 4.5 0 0 0 7 20Z" fill="none" stroke="{c}" stroke-width="1.9" stroke-linejoin="round"/>"#,
            c = color
        ),
        IconKind::Keyboard => format!(r#"<g fill="none" stroke="{color}" stroke-width="1.9" stroke-linecap="round"><rect x="2.5" y="5" width="19" height="14" rx="3"/><path d="M6 9h.1M10 9h.1M14 9h.1M18 9h.1M6 12h.1M10 12h.1M14 12h.1M18 12h.1M7 15.5h10"/></g>"#),
        IconKind::Volume | IconKind::VolumeMuted => format!(r#"<g fill="none" stroke="{color}" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round"><path d="M3 9h4l5-5v16l-5-5H3Z"/>{}</g>"#, if icon == IconKind::VolumeMuted { r#"<path d="m16 9 5 6m0-6-5 6"/>"# } else { r#"<path d="M16 8a6 6 0 0 1 0 8m3-11a10 10 0 0 1 0 14"/>"# }),
        IconKind::Usb => format!(r#"<g fill="none" stroke="{color}" stroke-width="1.9" stroke-linejoin="round"><path d="M8 9V3h8v6"/><rect x="6" y="9" width="12" height="12" rx="3"/><path d="M11 5v2m2-2v2"/></g>"#),
        IconKind::NetworkOff => format!(r#"<g fill="none" stroke="{color}" stroke-width="1.9" stroke-linecap="round"><path d="m3 3 18 18M4 8a14 14 0 0 1 3-1.7m4-1a14 14 0 0 1 10 2.7M6 12a9 9 0 0 1 4-1.8m5.5.5 2.5 1.3M9 16a4.5 4.5 0 0 1 6 0"/><circle cx="12" cy="20" r=".6"/></g>"#),
        IconKind::ChevronLeft => format!(
            r#"<polyline points="14.5,6.5 9,12 14.5,17.5" fill="none" stroke="{c}" stroke-width="2.1" stroke-linecap="round" stroke-linejoin="round"/>"#,
            c = color
        ),
        IconKind::ChevronRight => format!(
            r#"<polyline points="9.5,6.5 15,12 9.5,17.5" fill="none" stroke="{c}" stroke-width="2.1" stroke-linecap="round" stroke-linejoin="round"/>"#,
            c = color
        ),
        IconKind::Pointer => format!(
            r#"<path d="M5.5 3.8L18.6 10.6L12.7 12.6L10.3 18.6Z" fill="none" stroke="{c}" stroke-width="1.9" stroke-linejoin="round"/><line x1="13" y1="13" x2="18.2" y2="18.2" stroke="{c}" stroke-width="1.9" stroke-linecap="round"/>"#,
            c = color
        ),
    };
    Cow::Owned(format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" width="24" height="24">{}</svg>"#,
        body
    ))
}
