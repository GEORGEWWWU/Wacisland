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
    Search,
    Play,
    Pause,
    SkipPrev,
    SkipNext,
    Music,
    Settings,
    Sparkles,
    Close,
    Minimize,
    Reset,
    Check,
    Cpu,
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
    Power,
    Fullscreen,
    CaptureOff,
    Update,
    Bell,
    BellRing,
    Blur,
    Droplet,
    Border,
    Sun,
    Refraction,
    Magnify,
    Palette,
    Theme,
    Scale,
    Lyrics,
    Karaoke,
    DualLine,
    Delay,
    Source,
    Waveform,
    Session,
    Idle,
    Calendar,
    WidgetExpand,
    Expand,
    Collapse,
    Position,
    Offset,
    PanelWidth,
    Motion,
    Bounce,
    Code,
    Globe,
    User,
    Log,
    Gpu,
    Memory,
    Style,
    Layout,
    Download,
    Upload,
    Locate,
    City,
    Metric,
    Order,
    Solid,
    Acrylic,
    Glass,
    Quit,
    BorderOpacity,
    AutoScale,
    Key,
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
    if let Some(svg) = interface_svg(icon) {
        return Cow::Owned(svg.replace("currentColor", &format!("#{:06X}",rgb_hex & 0x00ff_ffff)));
    }
    // Keep the original filled media controls independently of the interface icon set.
    let color = format!("#{:06X}", rgb_hex & 0x00ff_ffff);
    let body = match icon {
        IconKind::Search => format!(r#"<circle cx="10.5" cy="10.5" r="6.5" fill="none" stroke="{color}" stroke-width="2"/><path d="m15.5 15.5 5 5" stroke="{color}" stroke-width="2" stroke-linecap="round"/>"#),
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

        IconKind::Sunny => String::from(r##"<defs><linearGradient id="cloud" x2="0" y2="1"><stop stop-color="#FFFFFF"/><stop offset="1" stop-color="#B8D0E5"/></linearGradient></defs><g stroke="#FFB52D" stroke-width="2" stroke-linecap="round"><path d="M12 2v2m0 16v2M2 12h2m16 0h2M5 5l1.5 1.5m11 11L19 19M5 19l1.5-1.5m11-11L19 5"/></g><circle cx="12" cy="12" r="6" fill="#FFC83D"/><circle cx="10.5" cy="10.5" r="3.5" fill="#FFE075"/>"##),
        IconKind::Moon => String::from(r##"<defs><linearGradient id="cloud" x2="0" y2="1"><stop stop-color="#FFFFFF"/><stop offset="1" stop-color="#B8D0E5"/></linearGradient></defs><path d="M18 3A9.5 9.5 0 1 0 21 17 10 10 0 0 1 18 3Z" fill="#F7D96B"/><path d="m5 3 .7 1.3L7 5l-1.3.7L5 7l-.7-1.3L3 5l1.3-.7Z" fill="#DCEBFF"/>"##),
        IconKind::PartlyCloudy => String::from(r##"<defs><linearGradient id="cloud" x2="0" y2="1"><stop stop-color="#FFFFFF"/><stop offset="1" stop-color="#B8D0E5"/></linearGradient></defs><circle cx="7" cy="7" r="5.5" fill="#FFC83D"/><path d="M6 18h12a4 4 0 0 0 .4-8 6 6 0 0 0-11-1A4.6 4.6 0 0 0 6 18Z" fill="url(#cloud)" stroke="#8FA9C1" stroke-width=".6"/>"##),
        IconKind::Cloudy => String::from(r##"<defs><linearGradient id="cloud" x2="0" y2="1"><stop stop-color="#FFFFFF"/><stop offset="1" stop-color="#B8D0E5"/></linearGradient></defs><path d="M3 12h13a4 4 0 0 0-1-7 6 6 0 0 0-10 0 4 4 0 0 0-2 7" fill="#8FA9C1"/><path d="M6 18h12a4 4 0 0 0 .4-8 6 6 0 0 0-11-1A4.6 4.6 0 0 0 6 18Z" fill="url(#cloud)" stroke="#8FA9C1" stroke-width=".6"/>"##),
        IconKind::Rain => String::from(r##"<defs><linearGradient id="cloud" x2="0" y2="1"><stop stop-color="#FFFFFF"/><stop offset="1" stop-color="#B8D0E5"/></linearGradient></defs><path d="M6 18h12a4 4 0 0 0 .4-8 6 6 0 0 0-11-1A4.6 4.6 0 0 0 6 18Z" fill="url(#cloud)" stroke="#8FA9C1" stroke-width=".6"/><path d="m7 19-1 3m6-3-1 3m6-3-1 3" stroke="#36AFFF" stroke-width="2" stroke-linecap="round"/>"##),
        IconKind::Snow => String::from(r##"<defs><linearGradient id="cloud" x2="0" y2="1"><stop stop-color="#FFFFFF"/><stop offset="1" stop-color="#B8D0E5"/></linearGradient></defs><path d="M6 18h12a4 4 0 0 0 .4-8 6 6 0 0 0-11-1A4.6 4.6 0 0 0 6 18Z" fill="url(#cloud)" stroke="#8FA9C1" stroke-width=".6"/><g fill="#64C8F7"><circle cx="6" cy="21" r="1.5"/><circle cx="12" cy="21" r="1.5"/><circle cx="18" cy="21" r="1.5"/></g>"##),
        IconKind::Storm => String::from(r##"<defs><linearGradient id="cloud" x2="0" y2="1"><stop stop-color="#FFFFFF"/><stop offset="1" stop-color="#B8D0E5"/></linearGradient></defs><path d="M6 18h12a4 4 0 0 0 .4-8 6 6 0 0 0-11-1A4.6 4.6 0 0 0 6 18Z" fill="url(#cloud)" stroke="#8FA9C1" stroke-width=".6"/><path d="m13 12-6 8h5l-1 4 7-9h-5l2-3Z" fill="#FFD43B" stroke="#EFA12B" stroke-width=".5"/>"##),
        IconKind::Fog => String::from(r##"<defs><linearGradient id="cloud" x2="0" y2="1"><stop stop-color="#FFFFFF"/><stop offset="1" stop-color="#B8D0E5"/></linearGradient></defs><path d="M6 18h12a4 4 0 0 0 .4-8 6 6 0 0 0-11-1A4.6 4.6 0 0 0 6 18Z" fill="url(#cloud)" stroke="#8FA9C1" stroke-width=".6"/><path d="M3 19h14M7 22h14" stroke="#AFC2CF" stroke-width="2" stroke-linecap="round"/>"##),
        IconKind::Brand => return Cow::Borrowed(include_str!("../../assets/wacisland.svg")),
        _ => unreachable!("interface symbol missing"),
    };
    Cow::Owned(format!(r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" width="24" height="24">{body}</svg>"#))
}

fn interface_svg(icon: IconKind) -> Option<&'static str> {
    match icon {
        IconKind::Music => Some(include_str!("../../assets/interface/music-2.svg")),
        IconKind::Settings => Some(include_str!("../../assets/interface/settings.svg")),
        IconKind::Sparkles => Some(include_str!("../../assets/interface/sparkles.svg")),
        IconKind::Close => Some(include_str!("../../assets/interface/x.svg")),
        IconKind::Minimize => Some(include_str!("../../assets/interface/minus.svg")),
        IconKind::Reset => Some(include_str!("../../assets/interface/rotate-ccw.svg")),
        IconKind::Check => Some(include_str!("../../assets/interface/check.svg")),
        IconKind::Cpu => Some(include_str!("../../assets/interface/cpu.svg")),
        IconKind::Folder => Some(include_str!("../../assets/interface/folder-open.svg")),
        IconKind::Eye => Some(include_str!("../../assets/interface/eye.svg")),
        IconKind::ChevronDown => Some(include_str!("../../assets/interface/chevron-down.svg")),
        IconKind::Monitor => Some(include_str!("../../assets/interface/monitor.svg")),
        IconKind::Gauge => Some(include_str!("../../assets/interface/gauge.svg")),
        IconKind::Network => Some(include_str!("../../assets/interface/wifi.svg")),
        IconKind::Weather => Some(include_str!("../../assets/interface/cloud-sun.svg")),
        IconKind::ChevronLeft => Some(include_str!("../../assets/interface/chevron-left.svg")),
        IconKind::ChevronRight => Some(include_str!("../../assets/interface/chevron-right.svg")),
        IconKind::Pointer => Some(include_str!("../../assets/interface/mouse-pointer-2.svg")),
        IconKind::Keyboard => Some(include_str!("../../assets/interface/keyboard.svg")),
        IconKind::Volume => Some(include_str!("../../assets/interface/volume-2.svg")),
        IconKind::VolumeMuted => Some(include_str!("../../assets/interface/volume-x.svg")),
        IconKind::Usb => Some(include_str!("../../assets/interface/usb.svg")),
        IconKind::NetworkOff => Some(include_str!("../../assets/interface/wifi-off.svg")),
        IconKind::Power => Some(include_str!("../../assets/interface/power.svg")),
        IconKind::Fullscreen => Some(include_str!("../../assets/interface/fullscreen.svg")),
        IconKind::CaptureOff => Some(include_str!("../../assets/interface/scan-eye.svg")),
        IconKind::Update => Some(include_str!("../../assets/interface/refresh-cw.svg")),
        IconKind::Bell => Some(include_str!("../../assets/interface/bell.svg")),
        IconKind::BellRing => Some(include_str!("../../assets/interface/bell-ring.svg")),
        IconKind::Blur => Some(include_str!("../../assets/interface/blend.svg")),
        IconKind::Droplet => Some(include_str!("../../assets/interface/droplet.svg")),
        IconKind::Border => Some(include_str!("../../assets/interface/rectangle-horizontal.svg")),
        IconKind::Sun => Some(include_str!("../../assets/interface/sun.svg")),
        IconKind::Refraction => Some(include_str!("../../assets/interface/triangle.svg")),
        IconKind::Magnify => Some(include_str!("../../assets/interface/zoom-in.svg")),
        IconKind::Palette => Some(include_str!("../../assets/interface/palette.svg")),
        IconKind::Theme => Some(include_str!("../../assets/interface/sun-moon.svg")),
        IconKind::Scale => Some(include_str!("../../assets/interface/scan.svg")),
        IconKind::Lyrics => Some(include_str!("../../assets/interface/captions.svg")),
        IconKind::Karaoke => Some(include_str!("../../assets/interface/mic-vocal.svg")),
        IconKind::DualLine => Some(include_str!("../../assets/interface/text-cursor.svg")),
        IconKind::Delay => Some(include_str!("../../assets/interface/timer.svg")),
        IconKind::Source => Some(include_str!("../../assets/interface/list-music.svg")),
        IconKind::Waveform => Some(include_str!("../../assets/interface/audio-lines.svg")),
        IconKind::Session => Some(include_str!("../../assets/interface/app-window.svg")),
        IconKind::Idle => Some(include_str!("../../assets/interface/coffee.svg")),
        IconKind::Calendar => Some(include_str!("../../assets/interface/calendar-days.svg")),
        IconKind::WidgetExpand => Some(include_str!("../../assets/interface/panels-top-left.svg")),
        IconKind::Expand => Some(include_str!("../../assets/interface/maximize-2.svg")),
        IconKind::Collapse => Some(include_str!("../../assets/interface/minimize-2.svg")),
        IconKind::Position => Some(include_str!("../../assets/interface/move.svg")),
        IconKind::Offset => Some(include_str!("../../assets/interface/align-vertical-distribute-center.svg")),
        IconKind::PanelWidth => Some(include_str!("../../assets/interface/columns-2.svg")),
        IconKind::Motion => Some(include_str!("../../assets/interface/activity.svg")),
        IconKind::Bounce => Some(include_str!("../../assets/interface/waypoints.svg")),
        IconKind::Code => Some(include_str!("../../assets/interface/code.svg")),
        IconKind::Globe => Some(include_str!("../../assets/interface/globe.svg")),
        IconKind::User => Some(include_str!("../../assets/interface/user-round.svg")),
        IconKind::Log => Some(include_str!("../../assets/interface/file-text.svg")),
        IconKind::Gpu => Some(include_str!("../../assets/interface/circuit-board.svg")),
        IconKind::Memory => Some(include_str!("../../assets/interface/memory-stick.svg")),
        IconKind::Style => Some(include_str!("../../assets/interface/layout-template.svg")),
        IconKind::Layout => Some(include_str!("../../assets/interface/panels-top-left.svg")),
        IconKind::Download => Some(include_str!("../../assets/interface/arrow-down-to-line.svg")),
        IconKind::Upload => Some(include_str!("../../assets/interface/arrow-up-from-line.svg")),
        IconKind::Locate => Some(include_str!("../../assets/interface/locate-fixed.svg")),
        IconKind::City => Some(include_str!("../../assets/interface/map-pin.svg")),
        IconKind::Metric => Some(include_str!("../../assets/interface/chart-no-axes-combined.svg")),
        IconKind::Order => Some(include_str!("../../assets/interface/list-ordered.svg")),
        IconKind::Solid => Some(include_str!("../../assets/interface/square.svg")),
        IconKind::Acrylic => Some(include_str!("../../assets/interface/gallery-vertical-end.svg")),
        IconKind::Glass => Some(include_str!("../../assets/interface/gem.svg")),
        IconKind::Quit => Some(include_str!("../../assets/interface/log-out.svg")),
        IconKind::Key => Some(include_str!("../../assets/interface/key-round.svg")),
        IconKind::BorderOpacity => Some(include_str!("../../assets/interface/contrast.svg")),
        IconKind::AutoScale => Some(include_str!("../../assets/interface/scan-line.svg")),
        _ => None,
    }
}
