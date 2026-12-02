use std::cell::RefCell;
use windows::core::{implement, s, IInspectable, Interface, Result, GUID, HSTRING, PCWSTR};
use windows::Foundation::Numerics::Vector2;
use windows::Foundation::{IPropertyValue, PropertyValue};
use windows::Graphics::Effects::{
    IGraphicsEffect, IGraphicsEffectSource, IGraphicsEffectSource_Impl, IGraphicsEffect_Impl,
};
use windows::System::DispatcherQueueController;
use windows::Win32::Foundation::{BOOL, HWND};
use windows::Win32::Graphics::Direct2D::Common::D2D1_BORDER_MODE_HARD;
use windows::Win32::Graphics::Direct2D::{
    CLSID_D2D1GaussianBlur, CLSID_D2D1Saturation, D2D1_GAUSSIANBLUR_OPTIMIZATION_BALANCED,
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
    CompositionGeometricClip, CompositionRoundedRectangleGeometry, Compositor, ContainerVisual,
    SpriteVisual,
};

use crate::config::GlassMaterial;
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

/// Enables or disables Windows 10 native Acrylic blur via `user32!SetWindowCompositionAttribute`.
pub fn set_win10_swca_acrylic(hwnd: HWND, enable: bool, tint_abgr: u32) -> bool {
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
            accent_state: if enable {
                ACCENT_ENABLE_ACRYLICBLURBEHIND
            } else {
                ACCENT_DISABLED
            },
            accent_flags: if enable { 2 } else { 0 },
            gradient_color: if enable { tint_abgr } else { 0 },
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
    _pill_clip: CompositionGeometricClip,
    clips_pill: bool,
    _content_visual: SpriteVisual,
    backdrop_brush: Option<CompositionEffectBrush>,
    compositor: Compositor,
    last_blur: f32,
    last_sat: f32,
    last_rect: (f32, f32, f32, f32, f32),
    last_visible: Option<bool>,
    backdrop_available: bool,
    use_win10_swca_fallback: bool,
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

        // Ask DWM to supply live host backdrop behind this Win32 HWND on both Win11 & Win10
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
                // On Windows 10 (1809–22H2), extending DWM frame into client area enables
                // live desktop backdrop behind WS_EX_NOREDIRECTIONBITMAP Composition HWNDs.
                let margins = MARGINS {
                    cxLeftWidth: -1,
                    cxRightWidth: -1,
                    cyTopHeight: -1,
                    cyBottomHeight: -1,
                };
                let _ = DwmExtendFrameIntoClientArea(hwnd, &margins);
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

        let mut backdrop_brush = None;
        let mut backdrop_available = false;
        let mut use_win10_swca_fallback = false;
        match build_host_backdrop_brush(&compositor, 22.0, 1.35) {
            Ok(brush) => {
                let _ = backdrop_visual.SetBrush(&brush);
                backdrop_brush = Some(brush);
                backdrop_available = true;
                logger::info(
                    "GFX",
                    &format!(
                        "HostBackdropBrush acrylic pipeline initialized on {}",
                        os.os_label()
                    ),
                );
            }
            Err(err) => {
                logger::warn(
                    "GFX",
                    &format!(
                        "HostBackdropBrush unavailable on {} ({:?}); enabling Win10 SWCA Acrylic fallback",
                        os.os_label(),
                        err
                    ),
                );
                if !os.is_win11() {
                    use_win10_swca_fallback = true;
                    backdrop_available = true;
                }
            }
        }

        let pill_clip_geom = compositor.CreateRoundedRectangleGeometry()?;
        pill_clip_geom.SetSize(Vector2::new(1.0, 1.0))?;
        let pill_clip = compositor.CreateGeometricClipWithGeometry(&pill_clip_geom)?;
        // Composite the background and foreground first, then apply one soft edge.
        // The SWCA compatibility material is outside the visual tree.
        let clips_pill = !use_win10_swca_fallback
            && root.SetBorderMode(CompositionBorderMode::Soft).is_ok()
            && root.SetClip(&pill_clip).is_ok();
        if !clips_pill {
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
            _pill_clip: pill_clip,
            clips_pill,
            _content_visual: content_visual,
            backdrop_brush,
            compositor,
            last_blur: 22.0,
            last_sat: 1.35,
            last_rect: (-1.0, -1.0, -1.0, -1.0, -1.0),
            last_visible: None,
            backdrop_available,
            use_win10_swca_fallback,
        })
    }

    pub fn clips_pill(&self) -> bool {
        self.clips_pill
    }

    pub fn uses_hwnd_acrylic(&self) -> bool {
        self.use_win10_swca_fallback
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
        if self.clips_pill || (self.backdrop_available && !self.use_win10_swca_fallback) {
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
        if !self.backdrop_available {
            return;
        }

        let (visible, target_blur, target_sat) = match material {
            GlassMaterial::Solid => (false, 0.0, 1.0),
            GlassMaterial::Acrylic => (true, blur_strength.clamp(4.0, 36.0), 1.35),
        };

        if self.use_win10_swca_fallback {
            if !visible {
                if self.last_visible != Some(false) {
                    set_win10_swca_acrylic(self.hwnd, false, 0);
                    self.last_visible = Some(false);
                }
                return;
            }
            if self.last_visible != Some(true) {
                // Subtle translucent dark tint (AABBGGRR) for Win10 SWCA Acrylic
                set_win10_swca_acrylic(self.hwnd, true, 0x5518_110E);
                self.last_visible = Some(true);
            }
            return;
        }

        if !visible {
            if self.last_visible != Some(false) {
                let _ = self.backdrop_visual.SetOpacity(0.0);
                self.last_visible = Some(false);
            }
            return;
        }

        if self.last_visible != Some(true) {
            let _ = self.backdrop_visual.SetOpacity(1.0);
            self.last_visible = Some(true);
        }

        // Rebuild effect brush only when user changes blur/material significantly (zero per-frame cost!)
        if (target_blur - self.last_blur).abs() > 0.75 || (target_sat - self.last_sat).abs() > 0.05
        {
            if let Ok(new_brush) =
                build_host_backdrop_brush(&self.compositor, target_blur, target_sat)
            {
                let _ = self.backdrop_visual.SetBrush(&new_brush);
                self.backdrop_brush = Some(new_brush);
                self.last_blur = target_blur;
                self.last_sat = target_sat;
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
        if let Ok(brush) = build_host_backdrop_brush(compositor, 26.0, 1.35) {
            let bv = compositor.CreateSpriteVisual()?;
            bv.SetSize(Vector2::new(width_px, height_px))?;
            bv.SetBrush(&brush)?;
            let _ = root.Children()?.InsertAtBottom(&bv);
            backdrop = Some(bv);
            has_host_backdrop = true;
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
