use std::cell::RefCell;
use windows::core::{implement, s, IInspectable, Interface, Result, GUID, HSTRING, PCWSTR};
use windows::Foundation::Numerics::{Matrix3x2, Vector2};
use windows::Foundation::{IPropertyValue, PropertyValue};
use windows::Graphics::Effects::{
    IGraphicsEffect, IGraphicsEffectSource, IGraphicsEffectSource_Impl, IGraphicsEffect_Impl,
};
use windows::Graphics::{IGeometrySource2D, IGeometrySource2D_Impl};
use windows::System::DispatcherQueueController;
use windows::Win32::Foundation::{BOOL, E_NOTIMPL, HWND};
use windows::Win32::Graphics::Direct2D::Common::D2D1_BORDER_MODE_HARD;
use windows::Win32::Graphics::Direct2D::{
    CLSID_D2D1GaussianBlur, CLSID_D2D1Saturation, ID2D1Factory, ID2D1Geometry,
    D2D1_GAUSSIANBLUR_OPTIMIZATION_BALANCED,
    D2D1_GAUSSIANBLUR_PROP_BORDER_MODE, D2D1_GAUSSIANBLUR_PROP_OPTIMIZATION,
    D2D1_GAUSSIANBLUR_PROP_STANDARD_DEVIATION, D2D1_SATURATION_PROP_SATURATION,
};
use windows::Win32::Graphics::Dwm::{
    DwmExtendFrameIntoClientArea, DwmSetWindowAttribute, DWMWA_USE_HOSTBACKDROPBRUSH,
    DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_DONOTROUND,
};
use windows::Win32::Graphics::Dxgi::IDXGISwapChain1;
use windows::Win32::System::LibraryLoader::{GetModuleHandleA, GetProcAddress};
use windows::Win32::System::WinRT::Composition::{ICompositorDesktopInterop, ICompositorInterop};
use windows::Win32::System::WinRT::Graphics::Direct2D::{
    IGeometrySource2DInterop, IGeometrySource2DInterop_Impl,
    IGraphicsEffectD2D1Interop, IGraphicsEffectD2D1Interop_Impl, GRAPHICS_EFFECT_PROPERTY_MAPPING,
    GRAPHICS_EFFECT_PROPERTY_MAPPING_DIRECT,
};
use windows::Win32::System::WinRT::{
    CreateDispatcherQueueController, DispatcherQueueOptions, DQTAT_COM_NONE, DQTYPE_THREAD_CURRENT,
};
use windows::Win32::UI::Controls::MARGINS;
use windows::UI::Composition::Desktop::DesktopWindowTarget;
use windows::UI::Composition::{
    CompositionBorderMode, CompositionEffectBrush, CompositionEffectSourceParameter,
    CompositionGeometricClip, CompositionPath, CompositionPathGeometry,
    CompositionRoundedRectangleGeometry, Compositor, ContainerVisual,
    SpriteVisual,
};

#[implement(IGeometrySource2D, IGeometrySource2DInterop)]
struct GeometrySource(ID2D1Geometry);

impl IGeometrySource2D_Impl for GeometrySource_Impl {}

impl IGeometrySource2DInterop_Impl for GeometrySource_Impl {
    fn GetGeometry(&self) -> Result<ID2D1Geometry> {
        Ok(self.0.clone())
    }

    fn TryGetGeometryUsingFactory(&self, _: Option<&ID2D1Factory>) -> Result<ID2D1Geometry> {
        Err(E_NOTIMPL.into())
    }
}

use crate::config::{GlassMaterial, ACRYLIC_BLUR_MAX, ACRYLIC_BLUR_MIN};
use crate::gfx::windows_version;
use crate::logger;

// --- Windows 10 SetWindowCompositionAttribute Acrylic Fallback ---

#[repr(C)]
struct AccentPolicy {
    accent_state: u32,
    accent_flags: u32,
    gradient_color: u32, // AABBGGRR
    animation_id: u32,
}

#[repr(C)]
struct WindowCompositionAttribData {
    attrib: u32,
    pv_data: *mut core::ffi::c_void,
    cb_data: usize,
}

const WCA_ACCENT_POLICY: u32 = 19;
const ACCENT_DISABLED: u32 = 0;
const ACCENT_ENABLE_ACRYLICBLURBEHIND: u32 = 4;
const ACCENT_ENABLE_HOSTBACKDROP: u32 = 5;

fn set_window_accent_policy(
    hwnd: HWND,
    accent_state: u32,
    accent_flags: u32,
    gradient_color: u32,
) -> bool {
    unsafe {
        let Ok(user32) = GetModuleHandleA(s!("user32.dll")) else {
            return false;
        };
        let Some(proc_fn) = GetProcAddress(user32, s!("SetWindowCompositionAttribute")) else {
            return false;
        };
        let set_wca: extern "system" fn(HWND, *mut WindowCompositionAttribData) -> i32 =
            std::mem::transmute(proc_fn);
        let mut policy = AccentPolicy {
            accent_state,
            accent_flags,
            gradient_color,
            animation_id: 0,
        };
        let mut data = WindowCompositionAttribData {
            attrib: WCA_ACCENT_POLICY,
            pv_data: &mut policy as *mut _ as *mut core::ffi::c_void,
            cb_data: std::mem::size_of::<AccentPolicy>(),
        };
        set_wca(hwnd, &mut data) != 0
    }
}

/// Enables or disables Windows 10 HostBackdrop sampling (`ACCENT_ENABLE_HOSTBACKDROP`)
/// so `Compositor::CreateHostBackdropBrush` receives live desktop pixels on Win32 HWNDs
/// (Windows 10 1809–22H2 / Build 17763–19045, where `DWMWA_USE_HOSTBACKDROPBRUSH` does not exist).
pub fn set_win10_host_backdrop(hwnd: HWND, enable: bool) -> bool {
    set_window_accent_policy(
        hwnd,
        if enable {
            ACCENT_ENABLE_HOSTBACKDROP
        } else {
            ACCENT_DISABLED
        },
        0,
        0,
    )
}

/// Enables or disables Windows 10 native Acrylic blur via `user32!SetWindowCompositionAttribute`.
pub fn set_win10_swca_acrylic(hwnd: HWND, enable: bool, tint_abgr: u32) -> bool {
    // Win10 DWM ignores ACCENT_ENABLE_ACRYLICBLURBEHIND when the alpha byte is 0x00.
    let safe_tint = if enable && (tint_abgr & 0xFF00_0000) == 0 {
        tint_abgr | 0x0100_0000
    } else {
        tint_abgr
    };
    set_window_accent_policy(
        hwnd,
        if enable {
            ACCENT_ENABLE_ACRYLICBLURBEHIND
        } else {
            ACCENT_DISABLED
        },
        if enable { 2 } else { 0 },
        if enable { safe_tint } else { 0 },
    )
}

/// Checks whether Windows "Transparency effects" (`EnableTransparency`) is enabled.
fn system_transparency_enabled() -> bool {
    use windows::core::w;
    use windows::Win32::System::Registry::{RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_DWORD};
    unsafe {
        let mut val: u32 = 1;
        let mut cb: u32 = std::mem::size_of::<u32>() as u32;
        let err = RegGetValueW(
            HKEY_CURRENT_USER,
            w!("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize"),
            w!("EnableTransparency"),
            RRF_RT_REG_DWORD,
            None,
            Some(&mut val as *mut _ as *mut _),
            Some(&mut cb),
        );
        !err.is_ok() || val != 0
    }
}

// --- Custom Zero-Win2D Direct2D Effect Graph Nodes for Windows.UI.Composition ---

#[implement(IGraphicsEffect, IGraphicsEffectSource, IGraphicsEffectD2D1Interop)]
struct BlurEffectNode {
    name: RefCell<HSTRING>,
    source: IGraphicsEffectSource,
    blur_amount: f32,
}

impl IGraphicsEffectSource_Impl for BlurEffectNode_Impl {}

impl IGraphicsEffect_Impl for BlurEffectNode_Impl {
    fn Name(&self) -> Result<HSTRING> {
        Ok(self.name.borrow().clone())
    }
    fn SetName(&self, name: &HSTRING) -> Result<()> {
        *self.name.borrow_mut() = name.clone();
        Ok(())
    }
}

impl IGraphicsEffectD2D1Interop_Impl for BlurEffectNode_Impl {
    fn GetEffectId(&self) -> Result<GUID> {
        Ok(CLSID_D2D1GaussianBlur)
    }

    fn GetNamedPropertyMapping(
        &self,
        name: &PCWSTR,
        index: *mut u32,
        mapping: *mut GRAPHICS_EFFECT_PROPERTY_MAPPING,
    ) -> Result<()> {
        let s = unsafe { name.to_string().unwrap_or_default() };
        unsafe {
            match s.as_str() {
                "BlurAmount" => {
                    *index = D2D1_GAUSSIANBLUR_PROP_STANDARD_DEVIATION.0 as u32;
                    *mapping = GRAPHICS_EFFECT_PROPERTY_MAPPING_DIRECT;
                    Ok(())
                }
                "Optimization" => {
                    *index = D2D1_GAUSSIANBLUR_PROP_OPTIMIZATION.0 as u32;
                    *mapping = GRAPHICS_EFFECT_PROPERTY_MAPPING_DIRECT;
                    Ok(())
                }
                "BorderMode" => {
                    *index = D2D1_GAUSSIANBLUR_PROP_BORDER_MODE.0 as u32;
                    *mapping = GRAPHICS_EFFECT_PROPERTY_MAPPING_DIRECT;
                    Ok(())
                }
                _ => Err(windows::core::Error::from(
                    windows::Win32::Foundation::E_INVALIDARG,
                )),
            }
        }
    }

    fn GetPropertyCount(&self) -> Result<u32> {
        Ok(3)
    }

    fn GetProperty(&self, index: u32) -> Result<IPropertyValue> {
        let val: IInspectable = match index {
            0 => PropertyValue::CreateSingle(self.blur_amount)?,
            1 => PropertyValue::CreateUInt32(D2D1_GAUSSIANBLUR_OPTIMIZATION_BALANCED.0 as u32)?,
            2 => PropertyValue::CreateUInt32(D2D1_BORDER_MODE_HARD.0 as u32)?,
            _ => {
                return Err(windows::core::Error::from(
                    windows::Win32::Foundation::E_INVALIDARG,
                ))
            }
        };
        val.cast()
    }

    fn GetSource(&self, index: u32) -> Result<IGraphicsEffectSource> {
        if index == 0 {
            Ok(self.source.clone())
        } else {
            Err(windows::core::Error::from(
                windows::Win32::Foundation::E_INVALIDARG,
            ))
        }
    }

    fn GetSourceCount(&self) -> Result<u32> {
        Ok(1)
    }
}

#[implement(IGraphicsEffect, IGraphicsEffectSource, IGraphicsEffectD2D1Interop)]
struct SaturationEffectNode {
    name: RefCell<HSTRING>,
    source: IGraphicsEffectSource,
    saturation: f32,
}

impl IGraphicsEffectSource_Impl for SaturationEffectNode_Impl {}

impl IGraphicsEffect_Impl for SaturationEffectNode_Impl {
    fn Name(&self) -> Result<HSTRING> {
        Ok(self.name.borrow().clone())
    }
    fn SetName(&self, name: &HSTRING) -> Result<()> {
        *self.name.borrow_mut() = name.clone();
        Ok(())
    }
}

impl IGraphicsEffectD2D1Interop_Impl for SaturationEffectNode_Impl {
    fn GetEffectId(&self) -> Result<GUID> {
        Ok(CLSID_D2D1Saturation)
    }

    fn GetNamedPropertyMapping(
        &self,
        name: &PCWSTR,
        index: *mut u32,
        mapping: *mut GRAPHICS_EFFECT_PROPERTY_MAPPING,
    ) -> Result<()> {
        let s = unsafe { name.to_string().unwrap_or_default() };
        unsafe {
            if s == "Saturation" {
                *index = D2D1_SATURATION_PROP_SATURATION.0 as u32;
                *mapping = GRAPHICS_EFFECT_PROPERTY_MAPPING_DIRECT;
                Ok(())
            } else {
                Err(windows::core::Error::from(
                    windows::Win32::Foundation::E_INVALIDARG,
                ))
            }
        }
    }

    fn GetPropertyCount(&self) -> Result<u32> {
        Ok(1)
    }

    fn GetProperty(&self, index: u32) -> Result<IPropertyValue> {
        if index == 0 {
            let val = PropertyValue::CreateSingle(self.saturation)?;
            val.cast()
        } else {
            Err(windows::core::Error::from(
                windows::Win32::Foundation::E_INVALIDARG,
            ))
        }
    }

    fn GetSource(&self, index: u32) -> Result<IGraphicsEffectSource> {
        if index == 0 {
            Ok(self.source.clone())
        } else {
            Err(windows::core::Error::from(
                windows::Win32::Foundation::E_INVALIDARG,
            ))
        }
    }

    fn GetSourceCount(&self) -> Result<u32> {
        Ok(1)
    }
}

/// Manages Windows.UI.Composition visual tree for real-time shaped Desktop Backdrop Blur + D2D SwapChain.
pub struct CompositionHost {
    _dispatcher: DispatcherQueueController,
    pub compositor: Compositor,
}

impl CompositionHost {
    pub fn new() -> Result<Self> {
        let options = DispatcherQueueOptions {
            dwSize: std::mem::size_of::<DispatcherQueueOptions>() as u32,
            threadType: DQTYPE_THREAD_CURRENT,
            apartmentType: DQTAT_COM_NONE,
        };
        let dispatcher = unsafe { CreateDispatcherQueueController(options)? };
        let compositor = Compositor::new()?;
        Ok(Self {
            _dispatcher: dispatcher,
            compositor,
        })
    }
}

/// A window's composed visual stack:
///   [0] backdrop_visual (HostBackdropBrush -> GaussianBlur -> Saturation, clipped to animated rounded pill)
///   [1] content_visual  (Direct3D 11 / Direct2D premultiplied SwapChain on top)
pub struct IslandCompositionSurface {
    hwnd: HWND,
    _target: DesktopWindowTarget,
    _root: ContainerVisual,
    backdrop_visual: SpriteVisual,
    pill_clip_geom: CompositionRoundedRectangleGeometry,
    pill_clip: CompositionGeometricClip,
    side_clip: Option<(CompositionGeometricClip, CompositionPathGeometry, f32)>,
    side_clip_failed: bool,
    clips_pill: bool,
    outer_overflow: bool,
    _content_visual: SpriteVisual,
    backdrop_brush: Option<CompositionEffectBrush>,
    compositor: Compositor,
    last_blur: f32,
    last_rect: (f32, f32, f32, f32, f32),
    last_visible: Option<bool>,
    last_root_opacity: f32,
    backdrop_unavailable: bool,
    use_win10_swca_fallback: bool,
    win10_host_backdrop_active: bool,
}

impl IslandCompositionSurface {
    pub fn new(
        host: &CompositionHost,
        hwnd: HWND,
        swap_chain: &IDXGISwapChain1,
        width_px: f32,
        height_px: f32,
    ) -> Result<Self> {
        let compositor = host.compositor.clone();
        let os = windows_version();
        let mut backdrop_unavailable = false;
        let mut use_win10_swca_fallback = false;
        let mut win10_host_backdrop_active = false;

        // Ask DWM to supply live host backdrop behind this Win32 HWND on both Win11 & Win10.
        unsafe {
            if os.is_win11() {
                let enable = BOOL(1);
                let _ = DwmSetWindowAttribute(
                    hwnd,
                    DWMWA_USE_HOSTBACKDROPBRUSH,
                    &enable as *const _ as *const _,
                    std::mem::size_of::<BOOL>() as u32,
                );
                let preference = DWMWCP_DONOTROUND;
                let _ = DwmSetWindowAttribute(
                    hwnd,
                    DWMWA_WINDOW_CORNER_PREFERENCE,
                    (&preference as *const _ as *const core::ffi::c_void).cast(),
                    std::mem::size_of_val(&preference) as u32,
                );
            } else {
                // On Windows 10 (1809–22H2, e.g. Build 19045), DWMWA_USE_HOSTBACKDROPBRUSH does
                // not exist. Without ACCENT_ENABLE_HOSTBACKDROP, CreateHostBackdropBrush() returns
                // S_OK but samples an empty/transparent surface on Win32 HWNDs.
                let margins = MARGINS {
                    cxLeftWidth: -1,
                    cxRightWidth: -1,
                    cyTopHeight: -1,
                    cyBottomHeight: -1,
                };
                let _ = DwmExtendFrameIntoClientArea(hwnd, &margins);
                if set_win10_host_backdrop(hwnd, true) {
                    win10_host_backdrop_active = true;
                    logger::info(
                        "GFX",
                        &format!("Win10 ACCENT_ENABLE_HOSTBACKDROP enabled on {}", os.os_label()),
                    );
                } else {
                    backdrop_unavailable = true;
                    use_win10_swca_fallback = true;
                    logger::warn(
                        "GFX",
                        &format!(
                            "Win10 ACCENT_ENABLE_HOSTBACKDROP failed on {}; falling back to SWCA Acrylic",
                            os.os_label()
                        ),
                    );
                }
            }
        }

        let desktop_interop: ICompositorDesktopInterop = compositor.cast()?;
        let target = unsafe { desktop_interop.CreateDesktopWindowTarget(hwnd, true)? };

        let root = compositor.CreateContainerVisual()?;
        root.SetSize(Vector2::new(width_px, height_px))?;
        target.SetRoot(&root)?;

        // Layer 0: Live desktop backdrop under the swap chain.
        let backdrop_visual = compositor.CreateSpriteVisual()?;
        backdrop_visual.SetSize(Vector2::new(width_px, height_px))?;
        backdrop_visual.SetOpacity(0.0)?;

        let pill_clip_geom = compositor.CreateRoundedRectangleGeometry()?;
        pill_clip_geom.SetSize(Vector2::new(1.0, 1.0))?;
        let pill_clip = compositor.CreateGeometricClipWithGeometry(&pill_clip_geom)?;
        // Composite the background and foreground first, then apply one soft edge.
        // The SWCA compatibility material is outside the visual tree.
        let clips_pill = !use_win10_swca_fallback
            && root.SetBorderMode(CompositionBorderMode::Soft).is_ok()
            && root.SetClip(&pill_clip).is_ok();
        if !clips_pill && !use_win10_swca_fallback {
            let _ = backdrop_visual.SetBorderMode(CompositionBorderMode::Soft);
            backdrop_visual.SetClip(&pill_clip)?;
        }

        // Layer 1: Hardware D3D11/Direct2D SwapChain Visual
        let comp_interop: ICompositorInterop = compositor.cast()?;
        let swap_unknown: windows::core::IUnknown = swap_chain.cast()?;
        let comp_surface =
            unsafe { comp_interop.CreateCompositionSurfaceForSwapChain(&swap_unknown)? };
        let surface_brush = compositor.CreateSurfaceBrushWithSurface(&comp_surface)?;

        let content_visual = compositor.CreateSpriteVisual()?;
        content_visual.SetSize(Vector2::new(width_px, height_px))?;
        content_visual.SetBrush(&surface_brush)?;

        let children = root.Children()?;
        children.InsertAtBottom(&backdrop_visual)?;
        children.InsertAtTop(&content_visual)?;

        Ok(Self {
            hwnd,
            _target: target,
            _root: root,
            backdrop_visual,
            pill_clip_geom,
            pill_clip,
            side_clip: None,
            side_clip_failed: false,
            clips_pill,
            outer_overflow: false,
            _content_visual: content_visual,
            backdrop_brush: None,
            compositor,
            last_blur: 22.0,
            last_rect: (-1.0, -1.0, -1.0, -1.0, -1.0),
            last_visible: None,
            last_root_opacity: 1.0,
            backdrop_unavailable,
            use_win10_swca_fallback,
            win10_host_backdrop_active,
        })
    }

    pub fn clips_pill(&self) -> bool {
        self.clips_pill && !self.outer_overflow
    }

    /// Allows SwapChain foreground effects (e.g. the outer Toast comet border) to draw
    /// strictly outside the pill silhouette while keeping the Acrylic backdrop clipped to `pill`.
    pub fn set_outer_overflow(&mut self, allow: bool) {
        if !self.clips_pill || self.use_win10_swca_fallback || self.side_clip.is_some() || self.side_clip_failed {
            self.outer_overflow = false;
            return;
        }
        if allow == self.outer_overflow {
            return;
        }
        if allow {
            let _ = self._root.SetClip(None);
            let _ = self.backdrop_visual.SetBorderMode(CompositionBorderMode::Soft);
            let _ = self.backdrop_visual.SetClip(&self.pill_clip);
            self.outer_overflow = true;
        } else {
            let _ = self.backdrop_visual.SetClip(None);
            let _ = self._root.SetClip(&self.pill_clip);
            self.outer_overflow = false;
        }
    }

    pub fn acrylic_available(&self) -> bool {
        self.backdrop_brush.is_some()
            || (self.use_win10_swca_fallback && self.last_visible == Some(true))
    }

    pub fn uses_hwnd_acrylic(&self) -> bool {
        self.use_win10_swca_fallback
    }

    /// Sets the unified opacity of the root composition container (both backdrop and foreground).
    pub fn set_root_opacity(&mut self, opacity: f32) {
        let clamped = opacity.clamp(0.0, 1.0);
        if (clamped - self.last_root_opacity).abs() < 0.001 {
            return;
        }
        if self._root.SetOpacity(clamped).is_ok() {
            self.last_root_opacity = clamped;
        }
        if self.use_win10_swca_fallback {
            let want_swca = self.last_visible == Some(true) && clamped > 0.01;
            let _ = set_win10_swca_acrylic(self.hwnd, want_swca, 0x0110_1012);
        }
    }

    pub fn set_side_outline(&mut self, outline: &ID2D1Geometry, scale: f32) {
        if self.outer_overflow {
            self.set_outer_overflow(false);
        }
        if self.use_win10_swca_fallback || self.side_clip_failed {
            return;
        }
        let mut update = || -> Result<()> {
            let source: IGeometrySource2D = GeometrySource(outline.clone()).into();
            let path = CompositionPath::Create(&source)?;
            let transform = Matrix3x2 {
                M11: scale,
                M22: scale,
                ..Matrix3x2::identity()
            };
            if let Some((clip, geometry, previous_scale)) = &mut self.side_clip {
                geometry.SetPath(&path)?;
                if *previous_scale != scale {
                    clip.SetTransformMatrix(transform)?;
                    *previous_scale = scale;
                }
            } else {
                let geometry = self.compositor.CreatePathGeometryWithPath(&path)?;
                let clip = self.compositor.CreateGeometricClipWithGeometry(&geometry)?;
                clip.SetTransformMatrix(transform)?;
                if self.clips_pill {
                    self._root.SetClip(&clip)?;
                } else {
                    self.backdrop_visual.SetClip(&clip)?;
                }
                self.side_clip = Some((clip, geometry, scale));
            }
            Ok(())
        };
        if let Err(err) = update() {
            self.side_clip = None;
            self.side_clip_failed = true;
            let _ = self._root.SetClip(None);
            let _ = self.backdrop_visual.SetClip(None);
            logger::warn(
                "GFX",
                &format!("Side backdrop clip unavailable, using window region: {err}"),
            );
        }
    }

    pub fn clips_side_outline(&self) -> bool {
        self.clips_pill && self.side_clip.is_some()
    }

    pub fn clear_side_outline(&mut self) {
        if (self.side_clip.take().is_some() || self.side_clip_failed)
            && !self.use_win10_swca_fallback
        {
            if self.clips_pill {
                let _ = self._root.SetClip(&self.pill_clip);
            } else {
                let _ = self.backdrop_visual.SetClip(&self.pill_clip);
            }
        }
        self.side_clip_failed = false;
    }

    /// Resizes the composition visual tree when the island DPI scale changes.
    pub fn resize(&mut self, width_px: f32, height_px: f32) {
        let sz = Vector2::new(width_px.max(1.0), height_px.max(1.0));
        let _ = self._root.SetSize(sz);
        let _ = self.backdrop_visual.SetSize(sz);
        let _ = self._content_visual.SetSize(sz);
        self.last_rect = (-1.0, -1.0, -1.0, -1.0, -1.0);
    }

    /// Synchronizes the GPU-clipped desktop backdrop shape & optical blur/saturation with the current pill frame.
    pub fn update_pill_backdrop(
        &mut self,
        material: GlassMaterial,
        blur_strength: f32,
        pill_x_px: f32,
        pill_y_px: f32,
        pill_w_px: f32,
        pill_h_px: f32,
        corner_r_px: f32,
    ) {
        if !self.use_win10_swca_fallback && self.side_clip.is_none() && !self.side_clip_failed {
            let r = corner_r_px.min(pill_w_px * 0.5).min(pill_h_px * 0.5);
            let rect = (pill_x_px, pill_y_px, pill_w_px, pill_h_px, r);
            if self.last_rect != rect
                && self
                    .pill_clip_geom
                    .SetOffset(Vector2::new(pill_x_px, pill_y_px))
                    .is_ok()
                && self
                    .pill_clip_geom
                    .SetSize(Vector2::new(pill_w_px, pill_h_px))
                    .is_ok()
                && self
                    .pill_clip_geom
                    .SetCornerRadius(Vector2::new(r, r))
                    .is_ok()
            {
                self.last_rect = rect;
            }
        }
        let visible = material == GlassMaterial::Acrylic;
        let os = windows_version();
        if !visible {
            if self.use_win10_swca_fallback && self.last_visible == Some(true) {
                if set_win10_swca_acrylic(self.hwnd, false, 0) {
                    self.last_visible = Some(false);
                }
            }
            if self.backdrop_brush.is_some() {
                let _ = self.backdrop_visual.SetOpacity(0.0);
                if self.backdrop_visual.SetBrush(None).is_ok() {
                    self.backdrop_brush = None;
                    self.last_visible = Some(false);
                }
            }
            if !os.is_win11() && self.win10_host_backdrop_active {
                if set_win10_host_backdrop(self.hwnd, false) {
                    self.win10_host_backdrop_active = false;
                }
            }
            return;
        }

        if !os.is_win11() && !self.backdrop_unavailable && !self.win10_host_backdrop_active {
            if set_win10_host_backdrop(self.hwnd, true) {
                self.win10_host_backdrop_active = true;
            } else {
                self.backdrop_unavailable = true;
                self.use_win10_swca_fallback = true;
                if self.clips_pill {
                    let _ = self._root.SetClip(None);
                    let _ = self.backdrop_visual.SetClip(None);
                    self.clips_pill = false;
                    self.outer_overflow = false;
                }
                logger::warn(
                    "GFX",
                    &format!(
                        "Win10 ACCENT_ENABLE_HOSTBACKDROP failed on {}; switching to SWCA Acrylic",
                        os.os_label()
                    ),
                );
            }
        }

        let blur = blur_strength.clamp(ACRYLIC_BLUR_MIN, ACRYLIC_BLUR_MAX);
        let blur_changed = (blur - self.last_blur).abs() > 0.75
            || (blur == ACRYLIC_BLUR_MIN && blur != self.last_blur);
        if !self.backdrop_unavailable && (self.backdrop_brush.is_none() || blur_changed) {
            match build_host_backdrop_brush(&self.compositor, blur, 1.35)
                .and_then(|brush| {
                    self.backdrop_visual.SetOpacity(1.0)?;
                    self.backdrop_visual.SetBrush(&brush)?;
                    Ok(brush)
                }) {
                Ok(brush) => {
                    if self.backdrop_brush.is_none() {
                        let transparency_on = system_transparency_enabled();
                        logger::info(
                            "GFX",
                            &format!(
                                "Host backdrop attached on {} (blur={:.1}, transparency={})",
                                os.os_label(),
                                blur,
                                transparency_on
                            ),
                        );
                        if !transparency_on {
                            logger::warn(
                                "GFX",
                                "Windows transparency effects are disabled in system settings; Acrylic may appear solid",
                            );
                        }
                    }
                    self.backdrop_brush = Some(brush);
                    self.last_blur = blur;
                    self.last_visible = Some(true);
                }
                Err(err) if self.backdrop_brush.is_none() => {
                    self.backdrop_unavailable = true;
                    if !os.is_win11() {
                        self.use_win10_swca_fallback = true;
                        self.win10_host_backdrop_active = false;
                        // The HWND material is outside this tree. The foreground
                        // supplies its own antialiased clip on this path.
                        if self.clips_pill {
                            let _ = self._root.SetClip(None);
                            let _ = self.backdrop_visual.SetClip(None);
                            self.clips_pill = false;
                            self.outer_overflow = false;
                        }
                    }
                    logger::warn("GFX", &format!("Host backdrop unavailable on {}: {err}", os.os_label()));
                }
                Err(_) => {}
            }
        }
        if self.use_win10_swca_fallback && self.last_visible != Some(true) {
            if self.last_root_opacity > 0.01 {
                if set_win10_swca_acrylic(self.hwnd, true, 0x0110_1012) {
                    self.last_visible = Some(true);
                    logger::info(
                        "GFX",
                        &format!("Win10 SWCA Acrylic fallback attached on {}", os.os_label()),
                    );
                } else {
                    logger::warn(
                        "GFX",
                        &format!("Win10 SWCA Acrylic fallback failed on {}", os.os_label()),
                    );
                }
            } else {
                self.last_visible = Some(true);
            }
        }
    }
}

/// SwapChain + live HostBackdropBrush Acrylic Composition wrapper for the Settings window.
/// Supports both Windows 11 and Windows 10 (with rounded-corner clip & SWCA fallback on Win10).
pub struct WindowSwapChainComposition {
    _target: DesktopWindowTarget,
    _root: ContainerVisual,
    _root_clip: Option<CompositionGeometricClip>,
    rounded_geometry: Option<CompositionRoundedRectangleGeometry>,
    _backdrop: Option<SpriteVisual>,
    _content: SpriteVisual,
    pub has_host_backdrop: bool,
}

impl WindowSwapChainComposition {
    pub fn new(
        host: &CompositionHost,
        hwnd: HWND,
        swap_chain: &IDXGISwapChain1,
        width_px: f32,
        height_px: f32,
        dpi: f32,
    ) -> Result<Self> {
        let compositor = &host.compositor;
        let os = windows_version();
        let mut host_backdrop_supported = os.is_win11();
        unsafe {
            if os.is_win11() {
                let enable = BOOL(1);
                let _ = DwmSetWindowAttribute(
                    hwnd,
                    DWMWA_USE_HOSTBACKDROPBRUSH,
                    &enable as *const _ as *const _,
                    std::mem::size_of::<BOOL>() as u32,
                );
            } else {
                let margins = MARGINS {
                    cxLeftWidth: -1,
                    cxRightWidth: -1,
                    cyTopHeight: -1,
                    cyBottomHeight: -1,
                };
                let _ = DwmExtendFrameIntoClientArea(hwnd, &margins);
                host_backdrop_supported = set_win10_host_backdrop(hwnd, true);
            }
        }

        let desktop_interop: ICompositorDesktopInterop = compositor.cast()?;
        let target = unsafe { desktop_interop.CreateDesktopWindowTarget(hwnd, true)? };

        let root = compositor.CreateContainerVisual()?;
        root.SetSize(Vector2::new(width_px, height_px))?;

        // On Windows 10 (no DWMWA_WINDOW_CORNER_PREFERENCE), clip root visual to crisp 8dp rounded corners!
        let mut root_clip = None;
        let mut rounded_geometry = None;
        if !os.is_win11() {
            if let Ok(geom) = compositor.CreateRoundedRectangleGeometry() {
                let r = 8.0 * (dpi / 96.0);
                let _ = geom.SetOffset(Vector2::new(0.0, 0.0));
                let _ = geom.SetSize(Vector2::new(width_px, height_px));
                let _ = geom.SetCornerRadius(Vector2::new(r, r));
                if let Ok(clip) = compositor.CreateGeometricClipWithGeometry(&geom) {
                    let _ = root.SetClip(&clip);
                    root_clip = Some(clip);
                    rounded_geometry = Some(geom);
                }
            }
        }
        target.SetRoot(&root)?;

        let mut backdrop = None;
        let mut has_host_backdrop = false;
        if host_backdrop_supported {
            if let Ok(brush) = build_host_backdrop_brush(compositor, 26.0, 1.35) {
                let bv = compositor.CreateSpriteVisual()?;
                bv.SetSize(Vector2::new(width_px, height_px))?;
                bv.SetBrush(&brush)?;
                let _ = root.Children()?.InsertAtBottom(&bv);
                backdrop = Some(bv);
                has_host_backdrop = true;
            }
        }

        let comp_interop: ICompositorInterop = compositor.cast()?;
        let swap_unknown: windows::core::IUnknown = swap_chain.cast()?;
        let comp_surface =
            unsafe { comp_interop.CreateCompositionSurfaceForSwapChain(&swap_unknown)? };
        let surface_brush = compositor.CreateSurfaceBrushWithSurface(&comp_surface)?;

        let content = compositor.CreateSpriteVisual()?;
        content.SetSize(Vector2::new(width_px, height_px))?;
        content.SetBrush(&surface_brush)?;
        root.Children()?.InsertAtTop(&content)?;

        Ok(Self {
            _target: target,
            _root: root,
            _root_clip: root_clip,
            rounded_geometry,
            _backdrop: backdrop,
            _content: content,
            has_host_backdrop,
        })
    }

    pub fn resize(&self, width: f32, height: f32, dpi: f32) {
        let size = Vector2::new(width, height);
        let _ = self._root.SetSize(size);
        let _ = self._content.SetSize(size);
        if let Some(backdrop) = &self._backdrop {
            let _ = backdrop.SetSize(size);
        }
        if let Some(geometry) = &self.rounded_geometry {
            let radius = 8.0 * dpi / 96.0;
            let _ = geometry.SetSize(size);
            let _ = geometry.SetCornerRadius(Vector2::new(radius, radius));
        }
    }
}

impl Drop for WindowSwapChainComposition {
    fn drop(&mut self) {
        let _ = self._target.SetRoot(None);
    }
}

fn build_host_backdrop_brush(
    compositor: &Compositor,
    blur_amount: f32,
    saturation: f32,
) -> Result<CompositionEffectBrush> {
    let source_param = CompositionEffectSourceParameter::Create(&HSTRING::from("Backdrop"))?;
    let source_as_effect: IGraphicsEffectSource = source_param.cast()?;

    let blur_node: IGraphicsEffect = BlurEffectNode {
        name: RefCell::new(HSTRING::from("Blur")),
        source: source_as_effect,
        blur_amount,
    }
    .into();
    let blur_as_source: IGraphicsEffectSource = blur_node.cast()?;

    let sat_node: IGraphicsEffect = SaturationEffectNode {
        name: RefCell::new(HSTRING::from("Saturation")),
        source: blur_as_source,
        saturation,
    }
    .into();

    let factory = compositor.CreateEffectFactory(&sat_node)?;
    let effect_brush = factory.CreateBrush()?;
    let host_backdrop = compositor.CreateHostBackdropBrush()?;
    effect_brush.SetSourceParameter(&HSTRING::from("Backdrop"), &host_backdrop)?;
    Ok(effect_brush)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn swca_structs_match_win32_abi() {
        assert_eq!(std::mem::size_of::<AccentPolicy>(), 16);
        assert_eq!(
            std::mem::size_of::<WindowCompositionAttribData>(),
            if cfg!(target_pointer_width = "64") { 24 } else { 12 }
        );
        assert_eq!(WCA_ACCENT_POLICY, 19);
        assert_eq!(ACCENT_ENABLE_ACRYLICBLURBEHIND, 4);
        assert_eq!(ACCENT_ENABLE_HOSTBACKDROP, 5);
    }
}
