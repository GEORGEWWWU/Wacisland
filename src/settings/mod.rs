pub mod components;

use windows::core::{w, Result};
use windows::Win32::Foundation::{BOOL, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::Graphics::Direct2D::{
    ID2D1Bitmap1, ID2D1DeviceContext5, D2D1_ANTIALIAS_MODE_PER_PRIMITIVE,
    D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE,
};
use windows::Win32::Graphics::DirectWrite::{
    IDWriteTextFormat, DWRITE_FONT_WEIGHT_BOLD, DWRITE_FONT_WEIGHT_MEDIUM,
    DWRITE_FONT_WEIGHT_NORMAL, DWRITE_FONT_WEIGHT_SEMI_BOLD,
    DWRITE_PARAGRAPH_ALIGNMENT_CENTER, DWRITE_TEXT_ALIGNMENT_CENTER,
    DWRITE_TEXT_ALIGNMENT_LEADING,
};
use windows::Win32::Graphics::Dwm::{
    DwmExtendFrameIntoClientArea, DwmSetWindowAttribute, DWMSBT_TRANSIENTWINDOW,
    DWMWA_SYSTEMBACKDROP_TYPE, DWMWA_USE_IMMERSIVE_DARK_MODE, DWMWA_WINDOW_CORNER_PREFERENCE,
    DWMWCP_ROUND, DWMWINDOWATTRIBUTE,
};
use windows::Win32::Graphics::Dxgi::{IDXGISwapChain1, DXGI_PRESENT};
use windows::Win32::UI::Controls::MARGINS;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::{ReleaseCapture, SetCapture};
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DestroyWindow, GetSystemMetrics, IsIconic, LoadCursorW, LoadIconW,
    RegisterClassExW, SendMessageW, SetForegroundWindow, SetTimer, ShowWindow, HTCAPTION,
    IDC_ARROW, SM_CXSCREEN, SM_CYSCREEN, SW_MINIMIZE, SW_RESTORE, SW_SHOW, WM_NCLBUTTONDOWN,
    WNDCLASSEXW, WS_EX_NOREDIRECTIONBITMAP, WS_POPUP, WS_VISIBLE,
};

use crate::config::{AppConfig, CollapseTrigger, ExpandTrigger, GlassMaterial, IdleContent};
use crate::gfx::backdrop::{
    set_win10_swca_acrylic, CompositionHost, WindowSwapChainComposition,
};
use crate::gfx::svg::{IconKind, SvgIconCache};
use crate::gfx::{get_process_memory_mb, rgba, windows_version, GpuContext};
use crate::island::renderer::Rect;
use crate::logger;
use crate::physics::clamp01;
use crate::settings::components::{
    draw_action_button, draw_card, draw_dropdown, draw_dropdown_popup, draw_material_card,
    draw_segmented, draw_setting_row_header, draw_slider, draw_text_s, draw_toggle, fill_rr,
    stroke_rr, Theme,
};
use crate::smtc::{MediaCommand, MediaSnapshot};

pub const SETTINGS_W_DIP: f32 = 820.0;
pub const SETTINGS_H_DIP: f32 = 556.0;
pub const SETTINGS_TELEMETRY_TIMER_ID: usize = 10;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettingsTab {
    Appearance = 0,
    Media = 1,
    Layout = 2,
    About = 3,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DropdownKind {
    ExpandTrigger,
    CollapseTrigger,
    IdleContent,
    TimeFormat,
}

impl DropdownKind {
    fn options(self) -> &'static [&'static str] {
        match self {
            Self::ExpandTrigger => &["悬停展开", "点击展开"],
            Self::CollapseTrigger => &["离开后收缩", "点击岛外收缩"],
            Self::IdleContent => &["日期与时间", "纯空白胶囊"],
            Self::TimeFormat => &["24 小时制", "12 小时制"],
        }
    }

    fn selected_index(self, cfg: &AppConfig) -> usize {
        match self {
            Self::ExpandTrigger => {
                if cfg.expand_trigger == ExpandTrigger::Hover { 0 } else { 1 }
            }
            Self::CollapseTrigger => {
                if cfg.collapse_trigger == CollapseTrigger::Leave { 0 } else { 1 }
            }
            Self::IdleContent => {
                if cfg.idle_content == IdleContent::Time { 0 } else { 1 }
            }
            Self::TimeFormat => {
                if cfg.use_24h_time { 0 } else { 1 }
            }
        }
    }

    fn apply_index(self, idx: usize, cfg: &mut AppConfig) -> bool {
        match self {
            Self::ExpandTrigger => {
                let v = if idx == 0 { ExpandTrigger::Hover } else { ExpandTrigger::Click };
                if cfg.expand_trigger != v {
                    cfg.expand_trigger = v;
                    return true;
                }
            }
            Self::CollapseTrigger => {
                let v = if idx == 0 { CollapseTrigger::Leave } else { CollapseTrigger::ClickOutside };
                if cfg.collapse_trigger != v {
                    cfg.collapse_trigger = v;
                    return true;
                }
            }
            Self::IdleContent => {
                let v = if idx == 0 { IdleContent::Time } else { IdleContent::Blank };
                if cfg.idle_content != v {
                    cfg.idle_content = v;
                    return true;
                }
            }
            Self::TimeFormat => {
                let v = idx == 0;
                if cfg.use_24h_time != v {
                    cfg.use_24h_time = v;
                    return true;
                }
            }
        }
        false
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ControlId {
    TitleBar,
    BtnMinimize,
    BtnClose,
    Nav(SettingsTab),
    MaterialCard(GlassMaterial),
    TogglePerformanceMode,
    SliderBlur,
    SliderOpacity,
    ToggleTransitionBlur,
    ToggleCoverAccent,
    SegmentedTheme(usize),
    ToggleCompactTitle,
    ToggleVisualizer,
    ToggleShowIdle,
    BtnTestPlayPause,
    BtnTestNext,
    Dropdown(DropdownKind),
    DropdownOption(DropdownKind, usize),
    SliderExpandDelay,
    SliderCollapseDelay,
    SliderTopOffset,
    SliderCompactWidth,
    SliderExpandedWidth,
    SliderStiffness,
    BtnOpenConfigDir,
    BtnOpenLogFile,
    BtnResetDefaults,
}

#[derive(Debug, Clone, Copy)]
struct HitZone {
    id: ControlId,
    rect: Rect,
}

#[derive(Debug, Clone, Copy)]
pub enum SettingsAction {
    None,
    ConfigChanged,
    MediaCmd(MediaCommand),
    CloseRequested,
}

/// On-demand modern Fluent 2 / Glass Settings Window.
/// Completely destroyed when closed -> 0 bytes resident RAM when idle!
pub struct SettingsWindow {
    pub hwnd: HWND,
    dpi: f32,
    swap_chain: IDXGISwapChain1,
    dc: ID2D1DeviceContext5,
    target_bitmap: ID2D1Bitmap1,
    _comp: WindowSwapChainComposition,
    svg: SvgIconCache,

    fmt_brand: IDWriteTextFormat,
    fmt_page_title: IDWriteTextFormat,
    fmt_section: IDWriteTextFormat,
    fmt_row_title: IDWriteTextFormat,
    fmt_row_sub: IDWriteTextFormat,
    fmt_nav: IDWriteTextFormat,
    fmt_badge: IDWriteTextFormat,
    fmt_stat_val: IDWriteTextFormat,
    fmt_btn: IDWriteTextFormat,

    active_tab: SettingsTab,
    zones: Vec<HitZone>,
    hovered: Option<ControlId>,
    dragging_slider: Option<ControlId>,
    open_dropdown: Option<(DropdownKind, Rect)>,
    last_dark_applied: bool,
}

impl SettingsWindow {
    pub fn create(
        gpu: &GpuContext,
        comp_host: &CompositionHost,
        cfg: &AppConfig,
        wndproc: unsafe extern "system" fn(HWND, u32, WPARAM, LPARAM) -> LRESULT,
    ) -> Result<Self> {
        unsafe {
            let hinst = windows::Win32::System::LibraryLoader::GetModuleHandleW(None)?;
            let class_name = w!("Wacisland_Settings_Class");
            let hicon = LoadIconW(hinst, windows::core::PCWSTR(1 as *const u16)).unwrap_or_default();
            let wc = WNDCLASSEXW {
                cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
                lpfnWndProc: Some(wndproc),
                hInstance: hinst.into(),
                hIcon: hicon,
                hIconSm: hicon,
                hCursor: LoadCursorW(None, IDC_ARROW)?,
                lpszClassName: class_name,
                ..Default::default()
            };
            RegisterClassExW(&wc);

            let scr_w = GetSystemMetrics(SM_CXSCREEN);
            let scr_h = GetSystemMetrics(SM_CYSCREEN);

            let hwnd = CreateWindowExW(
                WS_EX_NOREDIRECTIONBITMAP,
                class_name,
                w!("Wacisland 设置"),
                WS_POPUP | WS_VISIBLE,
                (scr_w - SETTINGS_W_DIP as i32) / 2,
                (scr_h - SETTINGS_H_DIP as i32) / 2,
                SETTINGS_W_DIP as i32,
                SETTINGS_H_DIP as i32,
                None,
                None,
                hinst,
                None,
            )?;

            let dpi = (GetDpiForWindow(hwnd) as f32).max(96.0);
            let scale = dpi / 96.0;
            let w_px = (SETTINGS_W_DIP * scale).round() as i32;
            let h_px = (SETTINGS_H_DIP * scale).round() as i32;
            let x = (scr_w - w_px) / 2;
            let y = (scr_h - h_px) / 2;

            windows::Win32::UI::WindowsAndMessaging::SetWindowPos(
                hwnd,
                None,
                x,
                y,
                w_px,
                h_px,
                windows::Win32::UI::WindowsAndMessaging::SWP_NOZORDER,
            )?;

            let swap_chain = gpu.create_composition_swap_chain(w_px as u32, h_px as u32)?;
            let dc = gpu.create_device_context(dpi)?;
            let target_bitmap = gpu.bind_swap_chain_target(&dc, &swap_chain, dpi)?;
            let comp = WindowSwapChainComposition::new(
                comp_host,
                hwnd,
                &swap_chain,
                w_px as f32,
                h_px as f32,
                dpi,
            )?;
            apply_window_glass_frame(hwnd, cfg.dark_settings_theme, comp.has_host_backdrop);

            let font = "Microsoft YaHei UI";
            let display_font = windows_version().ui_display_font();
            let text_font = windows_version().ui_text_font();
            let fmt_brand = gpu.create_text_format(
                display_font,
                16.5,
                DWRITE_FONT_WEIGHT_BOLD,
                DWRITE_TEXT_ALIGNMENT_LEADING,
                DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
                false,
            )?;
            let fmt_page_title = gpu.create_text_format(
                font,
                21.0,
                DWRITE_FONT_WEIGHT_BOLD,
                DWRITE_TEXT_ALIGNMENT_LEADING,
                DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
                false,
            )?;
            let fmt_section = gpu.create_text_format(
                font,
                12.5,
                DWRITE_FONT_WEIGHT_SEMI_BOLD,
                DWRITE_TEXT_ALIGNMENT_LEADING,
                DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
                false,
            )?;
            let fmt_row_title = gpu.create_text_format(
                font,
                13.5,
                DWRITE_FONT_WEIGHT_SEMI_BOLD,
                DWRITE_TEXT_ALIGNMENT_LEADING,
                DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
                true,
            )?;
            let fmt_row_sub = gpu.create_text_format(
                font,
                11.8,
                DWRITE_FONT_WEIGHT_NORMAL,
                DWRITE_TEXT_ALIGNMENT_LEADING,
                DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
                true,
            )?;
            let fmt_nav = gpu.create_text_format(
                font,
                13.2,
                DWRITE_FONT_WEIGHT_MEDIUM,
                DWRITE_TEXT_ALIGNMENT_LEADING,
                DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
                false,
            )?;
            let fmt_badge = gpu.create_text_format(
                text_font,
                11.2,
                DWRITE_FONT_WEIGHT_SEMI_BOLD,
                DWRITE_TEXT_ALIGNMENT_CENTER,
                DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
                false,
            )?;
            let fmt_stat_val = gpu.create_text_format(
                display_font,
                20.0,
                DWRITE_FONT_WEIGHT_BOLD,
                DWRITE_TEXT_ALIGNMENT_LEADING,
                DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
                true,
            )?;
            let fmt_btn = gpu.create_text_format(
                font,
                12.6,
                DWRITE_FONT_WEIGHT_SEMI_BOLD,
                DWRITE_TEXT_ALIGNMENT_CENTER,
                DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
                false,
            )?;

            let _ = ShowWindow(hwnd, SW_SHOW);
            let _ = SetForegroundWindow(hwnd);
            // Refresh live RAM / SMTC telemetry every 1s while settings window is open
            SetTimer(hwnd, SETTINGS_TELEMETRY_TIMER_ID, 1000, None);

            Ok(Self {
                hwnd,
                dpi,
                swap_chain,
                dc,
                target_bitmap,
                _comp: comp,
                svg: SvgIconCache::new(),
                fmt_brand,
                fmt_page_title,
                fmt_section,
                fmt_row_title,
                fmt_row_sub,
                fmt_nav,
                fmt_badge,
                fmt_stat_val,
                fmt_btn,
                active_tab: SettingsTab::Appearance,
                zones: Vec::with_capacity(40),
                hovered: None,
                dragging_slider: None,
                open_dropdown: None,
                last_dark_applied: cfg.dark_settings_theme,
            })
        }
    }

    pub fn focus(&self) {
        unsafe {
            if IsIconic(self.hwnd).as_bool() {
                let _ = ShowWindow(self.hwnd, SW_RESTORE);
            } else {
                let _ = ShowWindow(self.hwnd, SW_SHOW);
            }
            let _ = SetForegroundWindow(self.hwnd);
        }
    }

    fn hit_test(&self, lx: f32, ly: f32) -> Option<ControlId> {
        for z in self.zones.iter().rev() {
            if z.rect.contains(lx, ly) {
                return Some(z.id);
            }
        }
        None
    }

    fn slider_rect(&self, id: ControlId) -> Option<Rect> {
        self.zones
            .iter()
            .find(|z| z.id == id)
            .map(|z| z.rect)
    }

    pub fn on_mouse_move(&mut self, x_px: i32, y_px: i32, cfg: &mut AppConfig) -> SettingsAction {
        let scale = self.dpi / 96.0;
        let lx = x_px as f32 / scale;
        let ly = y_px as f32 / scale;

        if let Some(sid) = self.dragging_slider {
            if let Some(r) = self.slider_rect(sid) {
                let ratio = clamp01((lx - r.x) / r.w.max(1.0));
                if apply_slider_ratio(sid, ratio, cfg) {
                    return SettingsAction::ConfigChanged;
                }
            }
            return SettingsAction::None;
        }

        let new_h = self.hit_test(lx, ly);
        if new_h != self.hovered {
            self.hovered = new_h;
        }
        SettingsAction::None
    }

    pub fn on_lbutton_down(&mut self, x_px: i32, y_px: i32, cfg: &mut AppConfig) -> SettingsAction {
        let scale = self.dpi / 96.0;
        let lx = x_px as f32 / scale;
        let ly = y_px as f32 / scale;
        let Some(hit) = self.hit_test(lx, ly) else {
            self.open_dropdown = None;
            return SettingsAction::None;
        };

        // If a dropdown popup is open, handle option selection or dismiss first
        if let ControlId::DropdownOption(kind, idx) = hit {
            self.open_dropdown = None;
            if kind.apply_index(idx, cfg) {
                cfg.save();
                logger::info(
                    "SETTINGS",
                    &format!("Dropdown {:?} -> {}", kind, kind.options()[idx]),
                );
                return SettingsAction::ConfigChanged;
            }
            return SettingsAction::None;
        }
        if let ControlId::Dropdown(kind) = hit {
            if matches!(self.open_dropdown, Some((k, _)) if k == kind) {
                self.open_dropdown = None;
            } else if let Some(anchor) = self.slider_rect(hit) {
                self.open_dropdown = Some((kind, anchor));
            }
            return SettingsAction::None;
        }
        if self.open_dropdown.is_some() {
            self.open_dropdown = None;
            return SettingsAction::None;
        }

        match hit {
            ControlId::TitleBar => {
                unsafe {
                    let _ = ReleaseCapture();
                    SendMessageW(
                        self.hwnd,
                        WM_NCLBUTTONDOWN,
                        WPARAM(HTCAPTION as usize),
                        LPARAM(0),
                    );
                }
                SettingsAction::None
            }
            ControlId::BtnMinimize => {
                unsafe {
                    let _ = ShowWindow(self.hwnd, SW_MINIMIZE);
                }
                SettingsAction::None
            }
            ControlId::BtnClose => SettingsAction::CloseRequested,
            ControlId::Nav(tab) => {
                self.open_dropdown = None;
                self.active_tab = tab;
                SettingsAction::None
            }
            ControlId::MaterialCard(mat) => {
                if cfg.material != mat {
                    cfg.material = mat;
                    cfg.save();
                    logger::info("SETTINGS", &format!("Material changed -> {:?}", mat));
                    return SettingsAction::ConfigChanged;
                }
                SettingsAction::None
            }
            ControlId::TogglePerformanceMode => {
                cfg.performance_mode = !cfg.performance_mode;
                cfg.save();
                logger::info(
                    "SETTINGS",
                    &format!("Performance mode -> {}", cfg.performance_mode),
                );
                SettingsAction::ConfigChanged
            }
            ControlId::SliderBlur
            | ControlId::SliderOpacity
            | ControlId::SliderExpandDelay
            | ControlId::SliderCollapseDelay
            | ControlId::SliderTopOffset
            | ControlId::SliderCompactWidth
            | ControlId::SliderExpandedWidth
            | ControlId::SliderStiffness => {
                self.dragging_slider = Some(hit);
                unsafe {
                    SetCapture(self.hwnd);
                }
                if let Some(r) = self.slider_rect(hit) {
                    let ratio = clamp01((lx - r.x) / r.w.max(1.0));
                    if apply_slider_ratio(hit, ratio, cfg) {
                        return SettingsAction::ConfigChanged;
                    }
                }
                SettingsAction::None
            }
            ControlId::ToggleTransitionBlur => {
                cfg.transition_blur = !cfg.transition_blur;
                cfg.save();
                SettingsAction::ConfigChanged
            }
            ControlId::ToggleCoverAccent => {
                cfg.accent_from_cover = !cfg.accent_from_cover;
                cfg.save();
                SettingsAction::ConfigChanged
            }
            ControlId::SegmentedTheme(idx) => {
                let dark = idx == 0;
                if cfg.dark_settings_theme != dark {
                    cfg.dark_settings_theme = dark;
                    cfg.save();
                    apply_window_glass_frame(self.hwnd, dark, self._comp.has_host_backdrop);
                    self.last_dark_applied = dark;
                    return SettingsAction::ConfigChanged;
                }
                SettingsAction::None
            }
            ControlId::ToggleCompactTitle => {
                cfg.show_compact_title = !cfg.show_compact_title;
                cfg.save();
                SettingsAction::ConfigChanged
            }
            ControlId::ToggleVisualizer => {
                cfg.show_visualizer = !cfg.show_visualizer;
                cfg.save();
                SettingsAction::ConfigChanged
            }
            ControlId::ToggleShowIdle => {
                cfg.show_when_idle = !cfg.show_when_idle;
                cfg.save();
                SettingsAction::ConfigChanged
            }
            ControlId::BtnTestPlayPause => SettingsAction::MediaCmd(MediaCommand::TogglePlayPause),
            ControlId::BtnTestNext => SettingsAction::MediaCmd(MediaCommand::Next),
            ControlId::Dropdown(_) | ControlId::DropdownOption(_, _) => SettingsAction::None,
            ControlId::BtnOpenConfigDir => {
                if let Some(dir) = AppConfig::config_path().parent() {
                    let wide = windows::core::HSTRING::from(dir.as_os_str());
                    unsafe {
                        ShellExecuteW(None, w!("open"), &wide, None, None, SW_SHOW);
                    }
                }
                SettingsAction::None
            }
            ControlId::BtnOpenLogFile => {
                let path = logger::log_path();
                let wide = windows::core::HSTRING::from(path.as_os_str());
                unsafe {
                    ShellExecuteW(None, w!("open"), &wide, None, None, SW_SHOW);
                }
                SettingsAction::None
            }
            ControlId::BtnResetDefaults => {
                let dark_keep = cfg.dark_settings_theme;
                *cfg = AppConfig::default();
                cfg.dark_settings_theme = dark_keep;
                cfg.save();
                logger::info("SETTINGS", "Reset settings to defaults");
                SettingsAction::ConfigChanged
            }
        }
    }

    pub fn on_lbutton_up(&mut self, cfg: &AppConfig) {
        if self.dragging_slider.take().is_some() {
            unsafe {
                let _ = ReleaseCapture();
            }
            cfg.save();
        }
    }

    pub fn render(
        &mut self,
        gpu: &GpuContext,
        cfg: &AppConfig,
        media: &MediaSnapshot,
        current_fps: f32,
    ) {
        if cfg.dark_settings_theme != self.last_dark_applied {
            apply_window_glass_frame(
                self.hwnd,
                cfg.dark_settings_theme,
                self._comp.has_host_backdrop,
            );
            self.last_dark_applied = cfg.dark_settings_theme;
        }

        let theme = Theme::from_dark(cfg.dark_settings_theme);
        self.zones.clear();

        let (ws_mb, priv_mb) = get_process_memory_mb();

        unsafe {
            self.dc.SetTarget(&self.target_bitmap);
            self.dc.BeginDraw();
            self.dc.SetAntialiasMode(D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
            self.dc.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);
            self.dc.Clear(Some(&rgba(0.0, 0.0, 0.0, 0.0)));

            // Translucent Acrylic glass overlay tint (rounded on Win10)
            let win_r = if windows_version().is_win11() { 0.0 } else { 12.0 };
            fill_rr(
                &self.dc,
                Rect {
                    x: 0.0,
                    y: 0.0,
                    w: SETTINGS_W_DIP,
                    h: SETTINGS_H_DIP,
                },
                win_r,
                theme.window_tint,
            );

            // --- Left Navigation Rail (208 dp) ---
            let rail_w = 208.0;
            fill_rr(
                &self.dc,
                Rect {
                    x: 0.0,
                    y: 0.0,
                    w: rail_w,
                    h: SETTINGS_H_DIP,
                },
                0.0,
                theme.rail_bg,
            );
            // Vertical hairline separator
            fill_rr(
                &self.dc,
                Rect {
                    x: rail_w,
                    y: 0.0,
                    w: 1.0,
                    h: SETTINGS_H_DIP,
                },
                0.0,
                theme.divider,
            );

            // Draggable top titlebar hit zone
            self.zones.push(HitZone {
                id: ControlId::TitleBar,
                rect: Rect {
                    x: 0.0,
                    y: 0.0,
                    w: SETTINGS_W_DIP - 92.0,
                    h: 46.0,
                },
            });

            // Brand header inside rail
            let brand_box = Rect {
                x: 18.0,
                y: 22.0,
                w: 36.0,
                h: 36.0,
            };
            fill_rr(&self.dc, brand_box, 10.0, theme.active_bg);
            stroke_rr(&self.dc, brand_box, 10.0, 1.0, theme.card_border);
            self.svg.draw(
                &self.dc,
                IconKind::Brand,
                brand_box.x + 18.0,
                brand_box.y + 18.0,
                21.0,
                theme.accent_hex,
                1.0,
            );
            draw_text_s(
                &self.dc,
                "Wacisland",
                &self.fmt_brand,
                Rect {
                    x: 64.0,
                    y: 20.0,
                    w: 130.0,
                    h: 22.0,
                },
                theme.text_primary,
            );
            draw_text_s(
                &self.dc,
                "v0.1.0 · GPU Native",
                &self.fmt_row_sub,
                Rect {
                    x: 64.0,
                    y: 41.0,
                    w: 130.0,
                    h: 16.0,
                },
                theme.text_muted,
            );

            // Nav items
            let nav_items = [
                (SettingsTab::Appearance, IconKind::Sparkles, "外观与材质"),
                (SettingsTab::Media, IconKind::Music, "媒体与待机"),
                (SettingsTab::Layout, IconKind::Sliders, "布局与交互"),
                (SettingsTab::About, IconKind::Cpu, "性能与关于"),
            ];
            for (i, (tab, icon, label)) in nav_items.iter().enumerate() {
                let nr = Rect {
                    x: 12.0,
                    y: 84.0 + (i as f32) * 44.0,
                    w: rail_w - 24.0,
                    h: 38.0,
                };
                self.zones.push(HitZone {
                    id: ControlId::Nav(*tab),
                    rect: nr,
                });
                let active = self.active_tab == *tab;
                let hovered = self.hovered == Some(ControlId::Nav(*tab));
                if active {
                    fill_rr(&self.dc, nr, 9.0, theme.active_bg);
                    // Left Fluent accent indicator pill
                    fill_rr(
                        &self.dc,
                        Rect {
                            x: nr.x + 2.0,
                            y: nr.y + 9.0,
                            w: 3.5,
                            h: 20.0,
                        },
                        1.75,
                        theme.accent,
                    );
                } else if hovered {
                    fill_rr(&self.dc, nr, 9.0, theme.hover_bg);
                }
                self.svg.draw(
                    &self.dc,
                    *icon,
                    nr.x + 22.0,
                    nr.y + nr.h * 0.5,
                    16.5,
                    if active {
                        theme.accent_hex
                    } else {
                        theme.icon_muted
                    },
                    if active { 1.0 } else { 0.85 },
                );
                draw_text_s(
                    &self.dc,
                    label,
                    &self.fmt_nav,
                    Rect {
                        x: nr.x + 40.0,
                        y: nr.y,
                        w: nr.w - 46.0,
                        h: nr.h,
                    },
                    if active {
                        theme.text_primary
                    } else {
                        theme.text_secondary
                    },
                );
            }

            // Bottom Mini Telemetry Pill on Rail
            let tele = Rect {
                x: 14.0,
                y: SETTINGS_H_DIP - 68.0,
                w: rail_w - 28.0,
                h: 52.0,
            };
            draw_card(&self.dc, tele, &theme);
            // Green live GPU dot
            fill_rr(
                &self.dc,
                Rect {
                    x: tele.x + 12.0,
                    y: tele.y + 13.0,
                    w: 7.0,
                    h: 7.0,
                },
                3.5,
                rgba(0.20, 0.85, 0.54, 0.96),
            );
            draw_text_s(
                &self.dc,
                &format!("内存 {:.1} MB", ws_mb),
                &self.fmt_section,
                Rect {
                    x: tele.x + 25.0,
                    y: tele.y + 8.0,
                    w: tele.w - 32.0,
                    h: 17.0,
                },
                theme.text_primary,
            );
            draw_text_s(
                &self.dc,
                if gpu.is_hardware {
                    "GPU 硬件加速运行中"
                } else {
                    "WARP 回退渲染"
                },
                &self.fmt_row_sub,
                Rect {
                    x: tele.x + 12.0,
                    y: tele.y + 28.0,
                    w: tele.w - 20.0,
                    h: 16.0,
                },
                theme.text_muted,
            );

            // --- Window Caption Buttons (Top-Right) ---
            let min_r = Rect {
                x: SETTINGS_W_DIP - 84.0,
                y: 8.0,
                w: 36.0,
                h: 30.0,
            };
            let close_r = Rect {
                x: SETTINGS_W_DIP - 44.0,
                y: 8.0,
                w: 36.0,
                h: 30.0,
            };
            self.zones.push(HitZone {
                id: ControlId::BtnMinimize,
                rect: min_r,
            });
            self.zones.push(HitZone {
                id: ControlId::BtnClose,
                rect: close_r,
            });

            if self.hovered == Some(ControlId::BtnMinimize) {
                fill_rr(&self.dc, min_r, 7.0, theme.hover_bg);
            }
            self.svg.draw(
                &self.dc,
                IconKind::Minimize,
                min_r.x + 18.0,
                min_r.y + 15.0,
                14.0,
                theme.icon_primary,
                0.85,
            );

            let close_hov = self.hovered == Some(ControlId::BtnClose);
            if close_hov {
                fill_rr(&self.dc, close_r, 7.0, rgba(0.90, 0.22, 0.28, 0.90));
            }
            self.svg.draw(
                &self.dc,
                IconKind::Close,
                close_r.x + 18.0,
                close_r.y + 15.0,
                14.0,
                if close_hov { 0xFFFFFF } else { theme.icon_primary },
                0.92,
            );

            // --- Right Content Area ---
            let content_x = rail_w + 26.0;
            let content_w = SETTINGS_W_DIP - content_x - 26.0;

            match self.active_tab {
                SettingsTab::Appearance => {
                    self.render_appearance_tab(content_x, content_w, cfg, &theme);
                }
                SettingsTab::Media => {
                    self.render_media_tab(content_x, content_w, cfg, media, &theme);
                }
                SettingsTab::Layout => {
                    self.render_layout_tab(content_x, content_w, cfg, &theme);
                }
                SettingsTab::About => {
                    self.render_about_tab(
                        content_x,
                        content_w,
                        gpu,
                        cfg,
                        ws_mb,
                        priv_mb,
                        current_fps,
                        &theme,
                    );
                }
            }

            // Render active floating dropdown popup LAST so it layers above all cards & intercepts clicks
            if let Some((kind, anchor)) = self.open_dropdown {
                let options = kind.options();
                let item_h = 32.0;
                let popup_h = options.len() as f32 * item_h + 8.0;
                let py = if anchor.y + anchor.h + 4.0 + popup_h <= SETTINGS_H_DIP - 10.0 {
                    anchor.y + anchor.h + 4.0
                } else {
                    (anchor.y - popup_h - 4.0).max(10.0)
                };
                let popup_rect = Rect {
                    x: anchor.x,
                    y: py,
                    w: anchor.w,
                    h: popup_h,
                };
                let hov_idx = match self.hovered {
                    Some(ControlId::DropdownOption(k, idx)) if k == kind => Some(idx),
                    _ => None,
                };
                draw_dropdown_popup(
                    &self.dc,
                    &mut self.svg,
                    popup_rect,
                    options,
                    kind.selected_index(cfg),
                    hov_idx,
                    &theme,
                    &self.fmt_nav,
                );
                for i in 0..options.len() {
                    self.zones.push(HitZone {
                        id: ControlId::DropdownOption(kind, i),
                        rect: Rect {
                            x: popup_rect.x + 4.0,
                            y: popup_rect.y + 4.0 + (i as f32) * item_h,
                            w: popup_rect.w - 8.0,
                            h: item_h,
                        },
                    });
                }
            }

            let _ = self.dc.EndDraw(None, None);
            let _ = self.swap_chain.Present(1, DXGI_PRESENT(0));
        }
    }

    fn render_appearance_tab(&mut self, cx: f32, cw: f32, cfg: &AppConfig, theme: &Theme) {
        draw_text_s(
            &self.dc,
            "外观与材质",
            &self.fmt_page_title,
            Rect {
                x: cx,
                y: 26.0,
                w: cw,
                h: 30.0,
            },
            theme.text_primary,
        );
        draw_text_s(
            &self.dc,
            "基于 Windows.UI.Composition 与 Direct2D 1.3 的实时 GPU 玻璃合成管线",
            &self.fmt_row_sub,
            Rect {
                x: cx,
                y: 57.0,
                w: cw,
                h: 18.0,
            },
            theme.text_secondary,
        );

        // 2 Material Preview Cards (Solid & Acrylic)
        let gap = 14.0;
        let card_w = (cw - gap) / 2.0;
        let mats = [GlassMaterial::Solid, GlassMaterial::Acrylic];
        for (i, mat) in mats.iter().enumerate() {
            let r = Rect {
                x: cx + (i as f32) * (card_w + gap),
                y: 88.0,
                w: card_w,
                h: 130.0,
            };
            self.zones.push(HitZone {
                id: ControlId::MaterialCard(*mat),
                rect: r,
            });
            draw_material_card(
                &self.dc,
                &mut self.svg,
                r,
                *mat,
                cfg.material == *mat,
                self.hovered == Some(ControlId::MaterialCard(*mat)),
                theme,
                &self.fmt_row_title,
                &self.fmt_row_sub,
            );
        }

        // Optical Sliders, Performance Mode & Toggles Card
        let card = Rect {
            x: cx,
            y: 230.0,
            w: cw,
            h: 306.0,
        };
        draw_card(&self.dc, card, theme);

        let row_h = 51.0;

        // Row 1: Performance Mode (Uncapped native refresh vs low-power)
        let r0 = Rect {
            x: card.x,
            y: card.y,
            w: card.w,
            h: row_h,
        };
        draw_setting_row_header(
            &self.dc,
            &mut self.svg,
            r0,
            IconKind::Cpu,
            "性能模式（节能降帧）",
            "关闭时跟随显示器原生刷新率无上限；开启后节能降帧并跳过离屏模糊",
            theme,
            &self.fmt_row_title,
            &self.fmt_row_sub,
            74.0,
        );
        let t0 = Rect {
            x: r0.x + r0.w - 60.0,
            y: r0.y + 13.5,
            w: 44.0,
            h: 24.0,
        };
        self.zones.push(HitZone {
            id: ControlId::TogglePerformanceMode,
            rect: t0,
        });
        draw_toggle(
            &self.dc,
            t0,
            cfg.performance_mode,
            self.hovered == Some(ControlId::TogglePerformanceMode),
            theme,
        );

        self.draw_divider(card.x + 14.0, card.y + row_h, card.w - 28.0, theme);

        // Row 2: Blur Strength
        let r1 = Rect {
            x: card.x,
            y: card.y + row_h,
            w: card.w,
            h: row_h,
        };
        draw_setting_row_header(
            &self.dc,
            &mut self.svg,
            r1,
            IconKind::Layers,
            "亚克力模糊强度",
            "调节桌面实时高斯模糊半径（仅亚克力材质生效）",
            theme,
            &self.fmt_row_title,
            &self.fmt_row_sub,
            230.0,
        );
        let s1 = Rect {
            x: r1.x + r1.w - 220.0,
            y: r1.y + 13.5,
            w: 140.0,
            h: 24.0,
        };
        self.zones.push(HitZone {
            id: ControlId::SliderBlur,
            rect: s1,
        });
        draw_slider(
            &self.dc,
            s1,
            (cfg.blur_strength - 4.0) / 32.0,
            &format!("{:.0} px", cfg.blur_strength),
            self.hovered == Some(ControlId::SliderBlur),
            self.dragging_slider == Some(ControlId::SliderBlur),
            theme,
            &self.fmt_badge,
        );

        self.draw_divider(card.x + 14.0, card.y + row_h * 2.0, card.w - 28.0, theme);

        // Row 3: Glass Opacity
        let r2 = Rect {
            x: card.x,
            y: card.y + row_h * 2.0,
            w: card.w,
            h: row_h,
        };
        draw_setting_row_header(
            &self.dc,
            &mut self.svg,
            r2,
            IconKind::Eye,
            "亚克力着墨浓度",
            "平衡背景通透度与前景文字的清晰对比度",
            theme,
            &self.fmt_row_title,
            &self.fmt_row_sub,
            230.0,
        );
        let s2 = Rect {
            x: r2.x + r2.w - 220.0,
            y: r2.y + 13.5,
            w: 140.0,
            h: 24.0,
        };
        self.zones.push(HitZone {
            id: ControlId::SliderOpacity,
            rect: s2,
        });
        draw_slider(
            &self.dc,
            s2,
            (cfg.glass_opacity - 0.35) / 0.61,
            &format!("{:.0}%", cfg.glass_opacity * 100.0),
            self.hovered == Some(ControlId::SliderOpacity),
            self.dragging_slider == Some(ControlId::SliderOpacity),
            theme,
            &self.fmt_badge,
        );

        self.draw_divider(card.x + 14.0, card.y + row_h * 3.0, card.w - 28.0, theme);

        // Row 4: Transition Gaussian Blur
        let r3 = Rect {
            x: card.x,
            y: card.y + row_h * 3.0,
            w: card.w,
            h: row_h,
        };
        draw_setting_row_header(
            &self.dc,
            &mut self.svg,
            r3,
            IconKind::Sparkles,
            "展开与切歌模糊过渡",
            "形态切换时启用 GPU Direct2D 高斯模糊淡入淡出效果",
            theme,
            &self.fmt_row_title,
            &self.fmt_row_sub,
            74.0,
        );
        let t3 = Rect {
            x: r3.x + r3.w - 60.0,
            y: r3.y + 13.5,
            w: 44.0,
            h: 24.0,
        };
        self.zones.push(HitZone {
            id: ControlId::ToggleTransitionBlur,
            rect: t3,
        });
        draw_toggle(
            &self.dc,
            t3,
            cfg.transition_blur,
            self.hovered == Some(ControlId::ToggleTransitionBlur),
            theme,
        );

        self.draw_divider(card.x + 14.0, card.y + row_h * 4.0, card.w - 28.0, theme);

        // Row 5: Album Cover Accent Glow
        let r4 = Rect {
            x: card.x,
            y: card.y + row_h * 4.0,
            w: card.w,
            h: row_h,
        };
        draw_setting_row_header(
            &self.dc,
            &mut self.svg,
            r4,
            IconKind::Music,
            "封面流光取色",
            "自动提取专辑封面主色，同步渲染频谱、进度条与内部氛围光",
            theme,
            &self.fmt_row_title,
            &self.fmt_row_sub,
            74.0,
        );
        let t4 = Rect {
            x: r4.x + r4.w - 60.0,
            y: r4.y + 13.5,
            w: 44.0,
            h: 24.0,
        };
        self.zones.push(HitZone {
            id: ControlId::ToggleCoverAccent,
            rect: t4,
        });
        draw_toggle(
            &self.dc,
            t4,
            cfg.accent_from_cover,
            self.hovered == Some(ControlId::ToggleCoverAccent),
            theme,
        );

        self.draw_divider(card.x + 14.0, card.y + row_h * 5.0, card.w - 28.0, theme);

        // Row 6: Settings Window Theme
        let r5 = Rect {
            x: card.x,
            y: card.y + row_h * 5.0,
            w: card.w,
            h: row_h,
        };
        draw_setting_row_header(
            &self.dc,
            &mut self.svg,
            r5,
            IconKind::Settings,
            "设置窗口主题",
            "切换设置界面的深色 / 浅色 Win11 亚克力主题",
            theme,
            &self.fmt_row_title,
            &self.fmt_row_sub,
            174.0,
        );
        let seg = Rect {
            x: r5.x + r5.w - 166.0,
            y: r5.y + 9.5,
            w: 150.0,
            h: 32.0,
        };
        self.zones.push(HitZone {
            id: ControlId::SegmentedTheme(0),
            rect: Rect {
                x: seg.x,
                y: seg.y,
                w: seg.w * 0.5,
                h: seg.h,
            },
        });
        self.zones.push(HitZone {
            id: ControlId::SegmentedTheme(1),
            rect: Rect {
                x: seg.x + seg.w * 0.5,
                y: seg.y,
                w: seg.w * 0.5,
                h: seg.h,
            },
        });
        let hov_seg = match self.hovered {
            Some(ControlId::SegmentedTheme(i)) => Some(i),
            _ => None,
        };
        draw_segmented(
            &self.dc,
            seg,
            ["深色", "浅色"],
            if cfg.dark_settings_theme { 0 } else { 1 },
            hov_seg,
            theme,
            &self.fmt_badge,
        );
    }

    fn render_media_tab(
        &mut self,
        cx: f32,
        cw: f32,
        cfg: &AppConfig,
        media: &MediaSnapshot,
        theme: &Theme,
    ) {
        draw_text_s(
            &self.dc,
            "媒体控制 (SMTC)",
            &self.fmt_page_title,
            Rect {
                x: cx,
                y: 26.0,
                w: cw,
                h: 30.0,
            },
            theme.text_primary,
        );
        draw_text_s(
            &self.dc,
            "零依赖原生 WinRT SMTC 监听，兼容网易云音乐、Spotify、QQ 音乐及浏览器媒体",
            &self.fmt_row_sub,
            Rect {
                x: cx,
                y: 57.0,
                w: cw,
                h: 18.0,
            },
            theme.text_secondary,
        );

        // Live SMTC Connection Card
        let live = Rect {
            x: cx,
            y: 88.0,
            w: cw,
            h: 112.0,
        };
        draw_card(&self.dc, live, theme);
        let icon_box = Rect {
            x: live.x + 18.0,
            y: live.y + 24.0,
            w: 62.0,
            h: 62.0,
        };
        fill_rr(&self.dc, icon_box, 14.0, theme.active_bg);
        stroke_rr(&self.dc, icon_box, 14.0, 1.0, theme.card_border);
        self.svg.draw(
            &self.dc,
            IconKind::Music,
            icon_box.x + 31.0,
            icon_box.y + 31.0,
            28.0,
            theme.accent_hex,
            1.0,
        );

        let status_dot = if media.has_session && media.is_playing {
            rgba(0.20, 0.85, 0.54, 0.96)
        } else if media.has_session {
            rgba(0.96, 0.72, 0.22, 0.96)
        } else {
            rgba(0.55, 0.62, 0.74, 0.70)
        };
        fill_rr(
            &self.dc,
            Rect {
                x: live.x + 96.0,
                y: live.y + 24.0,
                w: 8.0,
                h: 8.0,
            },
            4.0,
            status_dot,
        );

        let status_label = if media.has_session {
            format!(
                "{} · {}",
                media.source_app,
                if media.is_playing { "正在播放" } else { "已暂停" }
            )
        } else {
            "未检测到活跃媒体会话（播放网易云音乐等应用即可自动接入）".to_string()
        };
        draw_text_s(
            &self.dc,
            &status_label,
            &self.fmt_section,
            Rect {
                x: live.x + 110.0,
                y: live.y + 19.0,
                w: live.w - 280.0,
                h: 18.0,
            },
            theme.text_secondary,
        );
        draw_text_s(
            &self.dc,
            if media.has_session {
                &media.title
            } else {
                "等待媒体播放..."
            },
            &self.fmt_brand,
            Rect {
                x: live.x + 96.0,
                y: live.y + 42.0,
                w: live.w - 270.0,
                h: 24.0,
            },
            theme.text_primary,
        );
        draw_text_s(
            &self.dc,
            if media.has_session {
                &media.artist
            } else {
                "SMTC 实时监听线程运行中（0% 空载 CPU）"
            },
            &self.fmt_row_sub,
            Rect {
                x: live.x + 96.0,
                y: live.y + 68.0,
                w: live.w - 270.0,
                h: 18.0,
            },
            theme.text_muted,
        );

        // Quick Test Controls on right of live card
        let btn_pp = Rect {
            x: live.x + live.w - 156.0,
            y: live.y + 20.0,
            w: 138.0,
            h: 34.0,
        };
        let btn_next = Rect {
            x: live.x + live.w - 156.0,
            y: live.y + 60.0,
            w: 138.0,
            h: 34.0,
        };
        self.zones.push(HitZone {
            id: ControlId::BtnTestPlayPause,
            rect: btn_pp,
        });
        self.zones.push(HitZone {
            id: ControlId::BtnTestNext,
            rect: btn_next,
        });
        draw_action_button(
            &self.dc,
            &mut self.svg,
            btn_pp,
            if media.is_playing {
                IconKind::Pause
            } else {
                IconKind::Play
            },
            if media.is_playing { "暂停播放" } else { "继续播放" },
            true,
            self.hovered == Some(ControlId::BtnTestPlayPause),
            theme,
            &self.fmt_btn,
        );
        draw_action_button(
            &self.dc,
            &mut self.svg,
            btn_next,
            IconKind::SkipNext,
            "切换下一首",
            false,
            self.hovered == Some(ControlId::BtnTestNext),
            theme,
            &self.fmt_btn,
        );

        // Media & Idle Preferences Card (5 rows x 56dp = 280dp)
        let card = Rect {
            x: cx,
            y: 212.0,
            w: cw,
            h: 280.0,
        };
        draw_card(&self.dc, card, theme);
        let row_h = 56.0;

        let r1 = Rect {
            x: card.x,
            y: card.y,
            w: card.w,
            h: row_h,
        };
        draw_setting_row_header(
            &self.dc,
            &mut self.svg,
            r1,
            IconKind::Music,
            "胶囊态显示歌曲标题",
            "关闭后将呈现更紧凑的 iOS 风格纯封面 + 律动频谱胶囊",
            theme,
            &self.fmt_row_title,
            &self.fmt_row_sub,
            74.0,
        );
        let t1 = Rect {
            x: r1.x + r1.w - 60.0,
            y: r1.y + 16.0,
            w: 44.0,
            h: 24.0,
        };
        self.zones.push(HitZone {
            id: ControlId::ToggleCompactTitle,
            rect: t1,
        });
        draw_toggle(
            &self.dc,
            t1,
            cfg.show_compact_title,
            self.hovered == Some(ControlId::ToggleCompactTitle),
            theme,
        );

        self.draw_divider(card.x + 14.0, card.y + row_h, card.w - 28.0, theme);

        let r2 = Rect {
            x: card.x,
            y: card.y + row_h,
            w: card.w,
            h: row_h,
        };
        draw_setting_row_header(
            &self.dc,
            &mut self.svg,
            r2,
            IconKind::Sparkles,
            "WASAPI 实时音频频谱",
            "通过系统音频回环零分配 FFT 实时采样 4 频段律动（暂停自动休眠）",
            theme,
            &self.fmt_row_title,
            &self.fmt_row_sub,
            74.0,
        );
        let t2 = Rect {
            x: r2.x + r2.w - 60.0,
            y: r2.y + 16.0,
            w: 44.0,
            h: 24.0,
        };
        self.zones.push(HitZone {
            id: ControlId::ToggleVisualizer,
            rect: t2,
        });
        draw_toggle(
            &self.dc,
            t2,
            cfg.show_visualizer,
            self.hovered == Some(ControlId::ToggleVisualizer),
            theme,
        );

        self.draw_divider(card.x + 14.0, card.y + row_h * 2.0, card.w - 28.0, theme);

        let r3 = Rect {
            x: card.x,
            y: card.y + row_h * 2.0,
            w: card.w,
            h: row_h,
        };
        draw_setting_row_header(
            &self.dc,
            &mut self.svg,
            r3,
            IconKind::Eye,
            "无媒体时保留待机胶囊",
            "关闭后在无音频播放时自动完全隐藏灵动岛",
            theme,
            &self.fmt_row_title,
            &self.fmt_row_sub,
            74.0,
        );
        let t3 = Rect {
            x: r3.x + r3.w - 60.0,
            y: r3.y + 16.0,
            w: 44.0,
            h: 24.0,
        };
        self.zones.push(HitZone {
            id: ControlId::ToggleShowIdle,
            rect: t3,
        });
        draw_toggle(
            &self.dc,
            t3,
            cfg.show_when_idle,
            self.hovered == Some(ControlId::ToggleShowIdle),
            theme,
        );

        self.draw_divider(card.x + 14.0, card.y + row_h * 3.0, card.w - 28.0, theme);

        // Row 4: Idle Content Dropdown (日期与时间 / 纯空白胶囊)
        let r4 = Rect {
            x: card.x,
            y: card.y + row_h * 3.0,
            w: card.w,
            h: row_h,
        };
        draw_setting_row_header(
            &self.dc,
            &mut self.svg,
            r4,
            IconKind::Clock,
            "待机显示内容",
            "选择无媒体时显示日期时间（X月X日 00:00）或纯空白 iOS 胶囊",
            theme,
            &self.fmt_row_title,
            &self.fmt_row_sub,
            162.0,
        );
        let dd_idle = Rect {
            x: r4.x + r4.w - 152.0,
            y: r4.y + 13.0,
            w: 138.0,
            h: 30.0,
        };
        self.zones.push(HitZone {
            id: ControlId::Dropdown(DropdownKind::IdleContent),
            rect: dd_idle,
        });
        draw_dropdown(
            &self.dc,
            &mut self.svg,
            dd_idle,
            DropdownKind::IdleContent.options()[DropdownKind::IdleContent.selected_index(cfg)],
            matches!(self.open_dropdown, Some((DropdownKind::IdleContent, _))),
            self.hovered == Some(ControlId::Dropdown(DropdownKind::IdleContent)),
            theme,
            &self.fmt_nav,
        );

        self.draw_divider(card.x + 14.0, card.y + row_h * 4.0, card.w - 28.0, theme);

        // Row 5: Time Format Dropdown (24 小时制 / 12 小时制)
        let r5 = Rect {
            x: card.x,
            y: card.y + row_h * 4.0,
            w: card.w,
            h: row_h,
        };
        draw_setting_row_header(
            &self.dc,
            &mut self.svg,
            r5,
            IconKind::Clock,
            "待机时间制式",
            "切换待机胶囊日期时间的 24 小时制或 12 小时制（AM/PM）",
            theme,
            &self.fmt_row_title,
            &self.fmt_row_sub,
            162.0,
        );
        let dd_time = Rect {
            x: r5.x + r5.w - 152.0,
            y: r5.y + 13.0,
            w: 138.0,
            h: 30.0,
        };
        self.zones.push(HitZone {
            id: ControlId::Dropdown(DropdownKind::TimeFormat),
            rect: dd_time,
        });
        draw_dropdown(
            &self.dc,
            &mut self.svg,
            dd_time,
            DropdownKind::TimeFormat.options()[DropdownKind::TimeFormat.selected_index(cfg)],
            matches!(self.open_dropdown, Some((DropdownKind::TimeFormat, _))),
            self.hovered == Some(ControlId::Dropdown(DropdownKind::TimeFormat)),
            theme,
            &self.fmt_nav,
        );
    }

    fn render_layout_tab(&mut self, cx: f32, cw: f32, cfg: &AppConfig, theme: &Theme) {
        draw_text_s(
            &self.dc,
            "布局与交互",
            &self.fmt_page_title,
            Rect {
                x: cx,
                y: 22.0,
                w: cw,
                h: 28.0,
            },
            theme.text_primary,
        );
        draw_text_s(
            &self.dc,
            "自由组合展开/收缩方式与延迟时间，精细调节尺寸与弹簧动效",
            &self.fmt_row_sub,
            Rect {
                x: cx,
                y: 52.0,
                w: cw,
                h: 18.0,
            },
            theme.text_secondary,
        );

        // --- Card 1: Interaction (Expand / Collapse / Delays) ---
        let row_h = 54.0;
        let card1 = Rect {
            x: cx,
            y: 80.0,
            w: cw,
            h: row_h * 4.0,
        };
        draw_card(&self.dc, card1, theme);

        // Row 1: Expand Trigger Dropdown
        let r1 = Rect {
            x: card1.x,
            y: card1.y,
            w: card1.w,
            h: row_h,
        };
        draw_setting_row_header(
            &self.dc,
            &mut self.svg,
            r1,
            IconKind::Sparkles,
            "展开方式",
            "选择鼠标悬停自动展开，或点击灵动岛胶囊展开",
            theme,
            &self.fmt_row_title,
            &self.fmt_row_sub,
            166.0,
        );
        let dd_exp = Rect {
            x: r1.x + r1.w - 156.0,
            y: r1.y + 12.0,
            w: 142.0,
            h: 30.0,
        };
        self.zones.push(HitZone {
            id: ControlId::Dropdown(DropdownKind::ExpandTrigger),
            rect: dd_exp,
        });
        draw_dropdown(
            &self.dc,
            &mut self.svg,
            dd_exp,
            DropdownKind::ExpandTrigger.options()[DropdownKind::ExpandTrigger.selected_index(cfg)],
            matches!(self.open_dropdown, Some((DropdownKind::ExpandTrigger, _))),
            self.hovered == Some(ControlId::Dropdown(DropdownKind::ExpandTrigger)),
            theme,
            &self.fmt_nav,
        );

        self.draw_divider(card1.x + 14.0, card1.y + row_h, card1.w - 28.0, theme);

        // Row 2: Collapse Trigger Dropdown
        let r2 = Rect {
            x: card1.x,
            y: card1.y + row_h,
            w: card1.w,
            h: row_h,
        };
        draw_setting_row_header(
            &self.dc,
            &mut self.svg,
            r2,
            IconKind::Sliders,
            "收缩方式",
            "选择鼠标离开灵动岛自动收缩，或点击岛外任意区域收缩",
            theme,
            &self.fmt_row_title,
            &self.fmt_row_sub,
            166.0,
        );
        let dd_col = Rect {
            x: r2.x + r2.w - 156.0,
            y: r2.y + 12.0,
            w: 142.0,
            h: 30.0,
        };
        self.zones.push(HitZone {
            id: ControlId::Dropdown(DropdownKind::CollapseTrigger),
            rect: dd_col,
        });
        draw_dropdown(
            &self.dc,
            &mut self.svg,
            dd_col,
            DropdownKind::CollapseTrigger.options()
                [DropdownKind::CollapseTrigger.selected_index(cfg)],
            matches!(self.open_dropdown, Some((DropdownKind::CollapseTrigger, _))),
            self.hovered == Some(ControlId::Dropdown(DropdownKind::CollapseTrigger)),
            theme,
            &self.fmt_nav,
        );

        self.draw_divider(card1.x + 14.0, card1.y + row_h * 2.0, card1.w - 28.0, theme);

        // Row 3: Expand Delay Slider (0..800 ms)
        let r3 = Rect {
            x: card1.x,
            y: card1.y + row_h * 2.0,
            w: card1.w,
            h: row_h,
        };
        draw_setting_row_header(
            &self.dc,
            &mut self.svg,
            r3,
            IconKind::Clock,
            "悬停展开延迟",
            "鼠标移入胶囊后等待多久触发展开（0 ms 即刻响应）",
            theme,
            &self.fmt_row_title,
            &self.fmt_row_sub,
            230.0,
        );
        let sd1 = Rect {
            x: r3.x + r3.w - 220.0,
            y: r3.y + 15.0,
            w: 140.0,
            h: 24.0,
        };
        self.zones.push(HitZone {
            id: ControlId::SliderExpandDelay,
            rect: sd1,
        });
        draw_slider(
            &self.dc,
            sd1,
            (cfg.expand_delay_ms as f32) / 800.0,
            &format!("{} ms", cfg.expand_delay_ms),
            self.hovered == Some(ControlId::SliderExpandDelay),
            self.dragging_slider == Some(ControlId::SliderExpandDelay),
            theme,
            &self.fmt_badge,
        );

        self.draw_divider(card1.x + 14.0, card1.y + row_h * 3.0, card1.w - 28.0, theme);

        // Row 4: Collapse Delay Slider (0..1500 ms)
        let r4 = Rect {
            x: card1.x,
            y: card1.y + row_h * 3.0,
            w: card1.w,
            h: row_h,
        };
        draw_setting_row_header(
            &self.dc,
            &mut self.svg,
            r4,
            IconKind::Clock,
            "离开收缩延迟",
            "鼠标离开灵动岛后等待多久自动收缩（仅离开收缩模式生效）",
            theme,
            &self.fmt_row_title,
            &self.fmt_row_sub,
            230.0,
        );
        let sd2 = Rect {
            x: r4.x + r4.w - 220.0,
            y: r4.y + 15.0,
            w: 140.0,
            h: 24.0,
        };
        self.zones.push(HitZone {
            id: ControlId::SliderCollapseDelay,
            rect: sd2,
        });
        draw_slider(
            &self.dc,
            sd2,
            (cfg.collapse_delay_ms as f32) / 1500.0,
            &format!("{} ms", cfg.collapse_delay_ms),
            self.hovered == Some(ControlId::SliderCollapseDelay),
            self.dragging_slider == Some(ControlId::SliderCollapseDelay),
            theme,
            &self.fmt_badge,
        );

        // --- Card 2: Geometry & Spring Physics ---
        let card2 = Rect {
            x: cx,
            y: card1.y + card1.h + 12.0,
            w: cw,
            h: row_h * 4.0,
        };
        draw_card(&self.dc, card2, theme);

        // Row 1: Top Offset
        let g1 = Rect {
            x: card2.x,
            y: card2.y,
            w: card2.w,
            h: row_h,
        };
        draw_setting_row_header(
            &self.dc,
            &mut self.svg,
            g1,
            IconKind::Sliders,
            "屏幕顶部距离",
            "控制灵动岛胶囊与屏幕最上边缘的悬浮间距",
            theme,
            &self.fmt_row_title,
            &self.fmt_row_sub,
            230.0,
        );
        let s2 = Rect {
            x: g1.x + g1.w - 220.0,
            y: g1.y + 15.0,
            w: 140.0,
            h: 24.0,
        };
        self.zones.push(HitZone {
            id: ControlId::SliderTopOffset,
            rect: s2,
        });
        draw_slider(
            &self.dc,
            s2,
            cfg.top_offset / 48.0,
            &format!("{:.0} px", cfg.top_offset),
            self.hovered == Some(ControlId::SliderTopOffset),
            self.dragging_slider == Some(ControlId::SliderTopOffset),
            theme,
            &self.fmt_badge,
        );

        self.draw_divider(card2.x + 14.0, card2.y + row_h, card2.w - 28.0, theme);

        // Row 2: Compact Width
        let g2 = Rect {
            x: card2.x,
            y: card2.y + row_h,
            w: card2.w,
            h: row_h,
        };
        draw_setting_row_header(
            &self.dc,
            &mut self.svg,
            g2,
            IconKind::Layers,
            "媒体胶囊宽度",
            "调整媒体播放时收起态胶囊的横向宽度",
            theme,
            &self.fmt_row_title,
            &self.fmt_row_sub,
            230.0,
        );
        let s3 = Rect {
            x: g2.x + g2.w - 220.0,
            y: g2.y + 15.0,
            w: 140.0,
            h: 24.0,
        };
        self.zones.push(HitZone {
            id: ControlId::SliderCompactWidth,
            rect: s3,
        });
        draw_slider(
            &self.dc,
            s3,
            (cfg.compact_width - 200.0) / 140.0,
            &format!("{:.0} px", cfg.compact_width),
            self.hovered == Some(ControlId::SliderCompactWidth),
            self.dragging_slider == Some(ControlId::SliderCompactWidth),
            theme,
            &self.fmt_badge,
        );

        self.draw_divider(card2.x + 14.0, card2.y + row_h * 2.0, card2.w - 28.0, theme);

        // Row 3: Expanded Width
        let g3 = Rect {
            x: card2.x,
            y: card2.y + row_h * 2.0,
            w: card2.w,
            h: row_h,
        };
        draw_setting_row_header(
            &self.dc,
            &mut self.svg,
            g3,
            IconKind::Layers,
            "展开面板宽度",
            "调整完整媒体控制卡片的展开宽度",
            theme,
            &self.fmt_row_title,
            &self.fmt_row_sub,
            230.0,
        );
        let s4 = Rect {
            x: g3.x + g3.w - 220.0,
            y: g3.y + 15.0,
            w: 140.0,
            h: 24.0,
        };
        self.zones.push(HitZone {
            id: ControlId::SliderExpandedWidth,
            rect: s4,
        });
        draw_slider(
            &self.dc,
            s4,
            (cfg.expanded_width - 368.0) / 132.0,
            &format!("{:.0} px", cfg.expanded_width),
            self.hovered == Some(ControlId::SliderExpandedWidth),
            self.dragging_slider == Some(ControlId::SliderExpandedWidth),
            theme,
            &self.fmt_badge,
        );

        self.draw_divider(card2.x + 14.0, card2.y + row_h * 3.0, card2.w - 28.0, theme);

        // Row 4: Spring Stiffness
        let g4 = Rect {
            x: card2.x,
            y: card2.y + row_h * 3.0,
            w: card2.w,
            h: row_h,
        };
        draw_setting_row_header(
            &self.dc,
            &mut self.svg,
            g4,
            IconKind::Sparkles,
            "弹簧动画劲度",
            "数值越高展开回弹越干脆敏捷，数值越低越柔和优雅",
            theme,
            &self.fmt_row_title,
            &self.fmt_row_sub,
            230.0,
        );
        let s5 = Rect {
            x: g4.x + g4.w - 220.0,
            y: g4.y + 15.0,
            w: 140.0,
            h: 24.0,
        };
        self.zones.push(HitZone {
            id: ControlId::SliderStiffness,
            rect: s5,
        });
        draw_slider(
            &self.dc,
            s5,
            (cfg.spring_stiffness - 160.0) / 300.0,
            &format!("{:.0}", cfg.spring_stiffness),
            self.hovered == Some(ControlId::SliderStiffness),
            self.dragging_slider == Some(ControlId::SliderStiffness),
            theme,
            &self.fmt_badge,
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn render_about_tab(
        &mut self,
        cx: f32,
        cw: f32,
        gpu: &GpuContext,
        cfg: &AppConfig,
        ws_mb: f32,
        priv_mb: f32,
        current_fps: f32,
        theme: &Theme,
    ) {
        draw_text_s(
            &self.dc,
            "性能监控与关于",
            &self.fmt_page_title,
            Rect {
                x: cx,
                y: 26.0,
                w: cw,
                h: 30.0,
            },
            theme.text_primary,
        );
        draw_text_s(
            &self.dc,
            "极致性能 · 极低内存占用 · 关闭本设置窗口后将彻底释放设置页 GPU 与内存资源",
            &self.fmt_row_sub,
            Rect {
                x: cx,
                y: 57.0,
                w: cw,
                h: 18.0,
            },
            theme.text_secondary,
        );

        // 3 Live Telemetry Stat Cards
        let gap = 12.0;
        let sw = (cw - gap * 2.0) / 3.0;
        let fps_val = if current_fps > 0.5 {
            format!("{:.0} FPS", current_fps)
        } else {
            "0 FPS (休眠)".to_string()
        };
        let fps_sub = if cfg.performance_mode {
            "性能模式已开启（节能）".to_string()
        } else {
            "原生 VSync 无帧率上限".to_string()
        };
        let stats = [
            (
                "工作集内存 (含设置页)",
                format!("{:.1} MB", ws_mb),
                format!("私有提交 {:.1} MB", priv_mb),
            ),
            (
                "硬件加速渲染器",
                if gpu.is_hardware {
                    "D3D11 + D2D 1.3".to_string()
                } else {
                    "WARP 软件回退".to_string()
                },
                gpu.gpu_name.clone(),
            ),
            ("实时刷新率 / 帧控", fps_val, fps_sub),
        ];

        for (i, (label, val, sub)) in stats.iter().enumerate() {
            let sr = Rect {
                x: cx + (i as f32) * (sw + gap),
                y: 88.0,
                w: sw,
                h: 102.0,
            };
            draw_card(&self.dc, sr, theme);
            draw_text_s(
                &self.dc,
                label,
                &self.fmt_row_sub,
                Rect {
                    x: sr.x + 14.0,
                    y: sr.y + 14.0,
                    w: sr.w - 28.0,
                    h: 16.0,
                },
                theme.text_muted,
            );
            draw_text_s(
                &self.dc,
                val,
                &self.fmt_stat_val,
                Rect {
                    x: sr.x + 14.0,
                    y: sr.y + 36.0,
                    w: sr.w - 28.0,
                    h: 28.0,
                },
                theme.text_primary,
            );
            draw_text_s(
                &self.dc,
                sub,
                &self.fmt_row_sub,
                Rect {
                    x: sr.x + 14.0,
                    y: sr.y + 70.0,
                    w: sr.w - 28.0,
                    h: 18.0,
                },
                theme.text_secondary,
            );
        }

        // Architecture Overview Card
        let info = Rect {
            x: cx,
            y: 206.0,
            w: cw,
            h: 210.0,
        };
        draw_card(&self.dc, info, theme);
        draw_text_s(
            &self.dc,
            "Wacisland 原生 Rust GPU 架构说明",
            &self.fmt_row_title,
            Rect {
                x: info.x + 18.0,
                y: info.y + 16.0,
                w: info.w - 36.0,
                h: 22.0,
            },
            theme.text_primary,
        );
        let bullets = [
            "• 零 WebView / 零 .NET / 零 Skia CPU 软件渲染，直接调用 Direct3D 11 + Direct2D 1.3 硬件渲染。",
            "• 默认不限制帧率上限，通过 DXGI 硬件 VSync 贴合显示器原生刷新率；另提供「性能模式」一键节能。",
            "• 律动频谱基于 WASAPI 系统音频回环 + 零分配 256 点 FFT 实时采样，暂停时自动停采 0% CPU。",
            "• 内置实体纯色与 Win11 实时亚克力两种无阴影无边框纯净材质，配合 GPU 高斯模糊展开过渡。",
            "• 全链路日志与崩溃捕获（Rust Panic + Win32 SEH）实时写入同目录 logs/wacisland.log。",
        ];
        for (i, line) in bullets.iter().enumerate() {
            draw_text_s(
                &self.dc,
                line,
                &self.fmt_row_sub,
                Rect {
                    x: info.x + 18.0,
                    y: info.y + 48.0 + (i as f32) * 30.0,
                    w: info.w - 36.0,
                    h: 24.0,
                },
                theme.text_secondary,
            );
        }

        // Action Buttons Row
        let btn_dir = Rect {
            x: cx,
            y: 436.0,
            w: 152.0,
            h: 38.0,
        };
        let btn_log = Rect {
            x: cx + 164.0,
            y: 436.0,
            w: 152.0,
            h: 38.0,
        };
        let btn_reset = Rect {
            x: cx + 328.0,
            y: 436.0,
            w: 152.0,
            h: 38.0,
        };
        self.zones.push(HitZone {
            id: ControlId::BtnOpenConfigDir,
            rect: btn_dir,
        });
        self.zones.push(HitZone {
            id: ControlId::BtnOpenLogFile,
            rect: btn_log,
        });
        self.zones.push(HitZone {
            id: ControlId::BtnResetDefaults,
            rect: btn_reset,
        });
        draw_action_button(
            &self.dc,
            &mut self.svg,
            btn_dir,
            IconKind::Folder,
            "打开配置目录",
            true,
            self.hovered == Some(ControlId::BtnOpenConfigDir),
            theme,
            &self.fmt_btn,
        );
        draw_action_button(
            &self.dc,
            &mut self.svg,
            btn_log,
            IconKind::Info,
            "打开运行日志",
            false,
            self.hovered == Some(ControlId::BtnOpenLogFile),
            theme,
            &self.fmt_btn,
        );
        draw_action_button(
            &self.dc,
            &mut self.svg,
            btn_reset,
            IconKind::Reset,
            "恢复默认设置",
            false,
            self.hovered == Some(ControlId::BtnResetDefaults),
            theme,
            &self.fmt_btn,
        );
    }

    fn draw_divider(&self, x: f32, y: f32, w: f32, theme: &Theme) {
        fill_rr(
            &self.dc,
            Rect { x, y, w, h: 1.0 },
            0.0,
            theme.divider,
        );
    }
}

impl Drop for SettingsWindow {
    fn drop(&mut self) {
        self.svg.clear();
        unsafe {
            let _ = DestroyWindow(self.hwnd);
        }
    }
}

fn apply_slider_ratio(id: ControlId, ratio: f32, cfg: &mut AppConfig) -> bool {
    let r = clamp01(ratio);
    match id {
        ControlId::SliderBlur => {
            let v = (4.0 + r * 32.0).round();
            if (cfg.blur_strength - v).abs() > 0.1 {
                cfg.blur_strength = v;
                return true;
            }
        }
        ControlId::SliderOpacity => {
            let v = ((0.35 + r * 0.61) * 100.0).round() / 100.0;
            if (cfg.glass_opacity - v).abs() > 0.005 {
                cfg.glass_opacity = v;
                return true;
            }
        }
        ControlId::SliderExpandDelay => {
            let v = ((r * 800.0) / 10.0).round() as u32 * 10;
            if cfg.expand_delay_ms != v {
                cfg.expand_delay_ms = v;
                return true;
            }
        }
        ControlId::SliderCollapseDelay => {
            let v = ((r * 1500.0) / 25.0).round() as u32 * 25;
            if cfg.collapse_delay_ms != v {
                cfg.collapse_delay_ms = v;
                return true;
            }
        }
        ControlId::SliderTopOffset => {
            let v = (r * 48.0).round();
            if (cfg.top_offset - v).abs() > 0.1 {
                cfg.top_offset = v;
                return true;
            }
        }
        ControlId::SliderCompactWidth => {
            let v = (200.0 + r * 140.0).round();
            if (cfg.compact_width - v).abs() > 0.1 {
                cfg.compact_width = v;
                return true;
            }
        }
        ControlId::SliderExpandedWidth => {
            let v = (368.0 + r * 132.0).round();
            if (cfg.expanded_width - v).abs() > 0.1 {
                cfg.expanded_width = v;
                return true;
            }
        }
        ControlId::SliderStiffness => {
            let v = (160.0 + r * 300.0).round();
            if (cfg.spring_stiffness - v).abs() > 0.1 {
                cfg.spring_stiffness = v;
                return true;
            }
        }
        _ => {}
    }
    false
}

fn apply_window_glass_frame(hwnd: HWND, dark: bool, has_host_backdrop: bool) {
    let os = windows_version();
    unsafe {
        let margins = MARGINS {
            cxLeftWidth: -1,
            cxRightWidth: -1,
            cyTopHeight: -1,
            cyBottomHeight: -1,
        };
        let _ = DwmExtendFrameIntoClientArea(hwnd, &margins);

        // Dark mode attribute (Win10 2004+ / Win11 uses 20; Win10 1809–1909 used 19)
        let use_dark = BOOL(if dark { 1 } else { 0 });
        if DwmSetWindowAttribute(
            hwnd,
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            &use_dark as *const _ as *const _,
            std::mem::size_of::<BOOL>() as u32,
        )
        .is_err()
        {
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWINDOWATTRIBUTE(19),
                &use_dark as *const _ as *const _,
                std::mem::size_of::<BOOL>() as u32,
            );
        }

        if os.is_win11() {
            let corner = DWMWCP_ROUND.0;
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWA_WINDOW_CORNER_PREFERENCE,
                &corner as *const _ as *const _,
                std::mem::size_of::<i32>() as u32,
            );
        }

        if os.is_win11_22h2_or_newer() {
            // Windows 11 22H2+ Desktop Acrylic system backdrop
            let backdrop = DWMSBT_TRANSIENTWINDOW.0;
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWA_SYSTEMBACKDROP_TYPE,
                &backdrop as *const _ as *const _,
                std::mem::size_of::<i32>() as u32,
            );
        } else if !has_host_backdrop {
            // Windows 10 (or Win11 21H2) fallback: native SWCA Acrylic blur
            let tint = if dark { 0x6616_1210 } else { 0x66F4_F2F0 };
            set_win10_swca_acrylic(hwnd, true, tint);
        }
    }
}
