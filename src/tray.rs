use windows::core::{w, Result, PCWSTR};
use windows::Win32::Foundation::{GetLastError, BOOL, HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::Graphics::Direct2D::{
    ID2D1Bitmap1, ID2D1DeviceContext5, D2D1_ANTIALIAS_MODE_PER_PRIMITIVE,
    D2D1_TEXT_ANTIALIAS_MODE_DEFAULT,
};
use windows::Win32::Graphics::DirectWrite::{
    IDWriteTextFormat, DWRITE_FONT_WEIGHT_MEDIUM, DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
    DWRITE_TEXT_ALIGNMENT_LEADING,
};
use windows::Win32::Graphics::Dwm::{
    DwmSetWindowAttribute, DWMWA_USE_IMMERSIVE_DARK_MODE, DWMWA_WINDOW_CORNER_PREFERENCE,
    DWMWCP_ROUND, DWMWINDOWATTRIBUTE,
};
use windows::Win32::Graphics::Dxgi::{IDXGISwapChain1, DXGI_PRESENT};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MonitorFromPoint, MONITORINFO, MONITOR_DEFAULTTONEAREST,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Shell::{
    Shell_NotifyIconW, NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NIM_MODIFY,
    NOTIFYICONDATAW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DestroyWindow, GetCursorPos, LoadCursorW, LoadIconW, PostMessageW,
    RegisterClassExW, SetCursor, SetForegroundWindow, SetWindowPos, ShowWindow, HCURSOR,
    HWND_TOPMOST, IDC_ARROW, IDC_HAND, SWP_SHOWWINDOW, SW_SHOW, WM_COMMAND, WNDCLASSEXW,
    WS_EX_NOREDIRECTIONBITMAP, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};

use crate::config::{AppConfig, GlassMaterial};
use crate::gfx::backdrop::{
    set_win10_swca_acrylic, CompositionHost, WindowSwapChainComposition,
};
use crate::gfx::svg::{IconKind, SvgIconCache};
use crate::gfx::{rgba, windows_version, GpuContext};
use crate::island::renderer::Rect;
use crate::logger;
use crate::settings::components::{draw_text_s, fill_rr, stroke_rr, Theme};

pub const WM_APP_TRAY: u32 = 0x8000 + 201;

pub const MENU_OPEN_SETTINGS: usize = 1001;
pub const MENU_MAT_SOLID: usize = 1010;
pub const MENU_MAT_ACRYLIC: usize = 1011;
pub const MENU_MAT_LIQUID_GLASS: usize = 1012;
pub const MENU_TOGGLE_PERF: usize = 1015;
pub const MENU_TOGGLE_PASSTHROUGH: usize = 1016;
pub const MENU_TOGGLE_HIDE: usize = 1020;
pub const MENU_OPEN_LOG: usize = 1025;
pub const MENU_EXIT: usize = 1099;

const MENU_W_DIP: f32 = 212.0;
const MENU_PAD_DIP: f32 = 6.0;
const ITEM_H_DIP: f32 = 31.0;
const SEP_H_DIP: f32 = 9.0;

pub struct TrayIcon {
    hwnd: HWND,
    added: bool,
}

impl TrayIcon {
    fn build_nid(hwnd: HWND) -> NOTIFYICONDATAW {
        unsafe {
            let hinst = GetModuleHandleW(None).unwrap_or_default();
            let hicon = LoadIconW(hinst, PCWSTR(1 as *const u16)).unwrap_or_default();

            let mut nid = NOTIFYICONDATAW {
                cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
                hWnd: hwnd,
                uID: 1,
                uFlags: NIF_ICON | NIF_MESSAGE | NIF_TIP,
                uCallbackMessage: WM_APP_TRAY,
                hIcon: hicon,
                ..Default::default()
            };
            let tip = concat!("Wacisland v", env!("CARGO_PKG_VERSION"));
            let max_len = nid.szTip.len() - 1;
            for (slot, ch) in nid.szTip[..max_len].iter_mut().zip(tip.encode_utf16()) {
                *slot = ch;
            }
            nid
        }
    }

    pub fn new(hwnd: HWND) -> Self {
        let mut added = false;
        unsafe {
            let nid = Self::build_nid(hwnd);
            if Shell_NotifyIconW(NIM_ADD, &nid).as_bool() {
                added = true;
                logger::info(
                    "TRAY",
                    &format!("Tray icon added (hwnd=0x{:X}, id=1)", hwnd.0 as usize),
                );
            } else {
                let err = GetLastError().0;
                logger::warn(
                    "TRAY",
                    &format!(
                        "Shell_NotifyIconW(NIM_ADD) failed (hwnd=0x{:X}, id=1, err=0x{:08X})",
                        hwnd.0 as usize, err
                    ),
                );
            }
        }
        Self { hwnd, added }
    }

    /// Re-registers the tray icon in-place after Explorer `TaskbarCreated`,
    /// avoiding replacing `Self` (whose `Drop` would immediately `NIM_DELETE` the newly added icon).
    pub fn restore(&mut self) {
        unsafe {
            let nid = Self::build_nid(self.hwnd);
            if Shell_NotifyIconW(NIM_ADD, &nid).as_bool() {
                self.added = true;
                logger::info(
                    "TRAY",
                    &format!(
                        "Tray icon restored after TaskbarCreated (hwnd=0x{:X}, id=1)",
                        self.hwnd.0 as usize
                    ),
                );
            } else if Shell_NotifyIconW(NIM_MODIFY, &nid).as_bool() {
                self.added = true;
                logger::info(
                    "TRAY",
                    &format!(
                        "Tray icon already present after TaskbarCreated; refreshed via NIM_MODIFY (hwnd=0x{:X}, id=1)",
                        self.hwnd.0 as usize
                    ),
                );
            } else {
                self.added = false;
                let err = GetLastError().0;
                logger::warn(
                    "TRAY",
                    &format!(
                        "Tray icon restore failed (hwnd=0x{:X}, id=1, err=0x{:08X})",
                        self.hwnd.0 as usize, err
                    ),
                );
            }
        }
    }
}

impl Drop for TrayIcon {
    fn drop(&mut self) {
        if self.added {
            unsafe {
                let nid = NOTIFYICONDATAW {
                    cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
                    hWnd: self.hwnd,
                    uID: 1,
                    ..Default::default()
                };
                if Shell_NotifyIconW(NIM_DELETE, &nid).as_bool() {
                    logger::info(
                        "TRAY",
                        &format!("Tray icon removed (hwnd=0x{:X}, id=1)", self.hwnd.0 as usize),
                    );
                } else {
                    let err = GetLastError().0;
                    logger::warn(
                        "TRAY",
                        &format!(
                            "Shell_NotifyIconW(NIM_DELETE) failed (hwnd=0x{:X}, id=1, err=0x{:08X})",
                            self.hwnd.0 as usize, err
                        ),
                    );
                }
            }
        }
    }
}

enum MenuEntry {
    Item {
        cmd_id: usize,
        icon: IconKind,
        label: &'static str,
        checked: bool,
        danger: bool,
    },
    Separator,
}

/// Custom GPU-rendered, theme-synced (Dark / Light / Acrylic) popup menu replacing the native Win32 menu.
/// Non-blocking and destroyed immediately upon dismissal (0 resident RAM when closed).
pub struct TrayMenuWindow {
    pub hwnd: HWND,
    owner_hwnd: HWND,
    dpi: f32,
    cursor_arrow: HCURSOR,
    cursor_hand: HCURSOR,
    swap_chain: IDXGISwapChain1,
    dc: ID2D1DeviceContext5,
    target_bitmap: ID2D1Bitmap1,
    _comp: WindowSwapChainComposition,
    svg: SvgIconCache,
    fmt_item: IDWriteTextFormat,
    items: Vec<MenuEntry>,
    item_rects: Vec<(usize, Rect)>,
    hovered_idx: Option<usize>,
    width_dip: f32,
    height_dip: f32,
    is_dark: bool,
}

impl TrayMenuWindow {
    #[allow(clippy::too_many_arguments)]
    pub fn create(
        gpu: &GpuContext,
        comp_host: &CompositionHost,
        owner_hwnd: HWND,
        cfg: &AppConfig,
        anchor: Option<(i32, i32)>,
        wndproc: unsafe extern "system" fn(HWND, u32, WPARAM, LPARAM) -> LRESULT,
    ) -> Result<Self> {
        let items = vec![
            MenuEntry::Item {
                cmd_id: MENU_OPEN_SETTINGS,
                icon: IconKind::Settings,
                label: "打开设置",
                checked: false,
                danger: false,
            },
            MenuEntry::Separator,
            MenuEntry::Item {
                cmd_id: MENU_MAT_SOLID,
                icon: IconKind::Solid,
                label: "材质：实体纯色",
                checked: cfg.material == GlassMaterial::Solid,
                danger: false,
            },
            MenuEntry::Item {
                cmd_id: MENU_MAT_ACRYLIC,
                icon: IconKind::Acrylic,
                label: "材质：亚克力磨砂",
                checked: cfg.material == GlassMaterial::Acrylic,
                danger: false,
            },
            MenuEntry::Item {
                cmd_id: MENU_MAT_LIQUID_GLASS,
                icon: IconKind::Glass,
                label: "材质：液态玻璃",
                checked: cfg.material == GlassMaterial::LiquidGlass,
                danger: false,
            },
            MenuEntry::Separator,
            MenuEntry::Item {
                cmd_id: MENU_TOGGLE_PERF,
                icon: IconKind::Gauge,
                label: "性能模式（节能降帧）",
                checked: cfg.performance_mode,
                danger: false,
            },
            MenuEntry::Item {
                cmd_id: MENU_TOGGLE_PASSTHROUGH,
                icon: IconKind::Pointer,
                label: "鼠标穿透模式",
                checked: cfg.mouse_passthrough,
                danger: false,
            },
            MenuEntry::Item {
                cmd_id: MENU_TOGGLE_HIDE,
                icon: IconKind::Eye,
                label: "暂时隐藏灵动岛",
                checked: cfg.hidden,
                danger: false,
            },
            MenuEntry::Item {
                cmd_id: MENU_OPEN_LOG,
                icon: IconKind::Log,
                label: "打开运行日志",
                checked: false,
                danger: false,
            },
            MenuEntry::Separator,
            MenuEntry::Item {
                cmd_id: MENU_EXIT,
                icon: IconKind::Quit,
                label: "退出 Wacisland",
                checked: false,
                danger: true,
            },
        ];

        let mut y_cursor = MENU_PAD_DIP;
        let mut item_rects = Vec::with_capacity(items.len());
        for (idx, entry) in items.iter().enumerate() {
            match entry {
                MenuEntry::Item { .. } => {
                    item_rects.push((
                        idx,
                        Rect {
                            x: MENU_PAD_DIP,
                            y: y_cursor,
                            w: MENU_W_DIP - MENU_PAD_DIP * 2.0,
                            h: ITEM_H_DIP,
                        },
                    ));
                    y_cursor += ITEM_H_DIP;
                }
                MenuEntry::Separator => {
                    y_cursor += SEP_H_DIP;
                }
            }
        }
        let width_dip = MENU_W_DIP;
        let height_dip = y_cursor + MENU_PAD_DIP;
        let is_dark = cfg.is_dark_effective();

        unsafe {
            let hinst = GetModuleHandleW(None)?;
            let class_name = w!("Wacisland_TrayMenu_Class");
            let cursor_arrow = LoadCursorW(None, IDC_ARROW)?;
            let cursor_hand = LoadCursorW(None, IDC_HAND)?;
            let wc = WNDCLASSEXW {
                cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
                lpfnWndProc: Some(wndproc),
                hInstance: hinst.into(),
                hCursor: cursor_arrow,
                lpszClassName: class_name,
                ..Default::default()
            };
            RegisterClassExW(&wc);

            let (px, py) = match anchor {
                Some((ax, ay)) => (ax, ay),
                None => {
                    let mut pt = POINT::default();
                    let _ = GetCursorPos(&mut pt);
                    (pt.x, pt.y)
                }
            };

            let hwnd = CreateWindowExW(
                WS_EX_NOREDIRECTIONBITMAP | WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
                class_name,
                w!("Wacisland Menu"),
                WS_POPUP,
                px,
                py,
                width_dip as i32,
                height_dip as i32,
                None,
                None,
                hinst,
                None,
            )?;

            let dpi = (GetDpiForWindow(hwnd) as f32).max(96.0);
            let scale = dpi / 96.0;
            let w_px = (width_dip * scale).round() as i32;
            let h_px = (height_dip * scale).round() as i32;

            // Clamp menu position cleanly inside the active monitor's work area
            let hmon = MonitorFromPoint(POINT { x: px, y: py }, MONITOR_DEFAULTTONEAREST);
            let mut mi = MONITORINFO {
                cbSize: std::mem::size_of::<MONITORINFO>() as u32,
                ..Default::default()
            };
            let (win_x, win_y) = if GetMonitorInfoW(hmon, &mut mi).as_bool() {
                let work = mi.rcWork;
                let margin = (6.0 * scale).round() as i32;
                let mut x = px;
                if x + w_px > work.right - margin {
                    x = px - w_px;
                }
                x = x.clamp(work.left + margin, (work.right - w_px - margin).max(work.left));

                // Open upward when clicked near bottom taskbar, downward when clicked near top island
                let mut y = if py - h_px >= work.top + margin && py > (work.top + work.bottom) / 2 {
                    py - h_px - (4.0 * scale).round() as i32
                } else {
                    py + (4.0 * scale).round() as i32
                };
                y = y.clamp(work.top + margin, (work.bottom - h_px - margin).max(work.top));
                (x, y)
            } else {
                (px, (py - h_px).max(8))
            };

            let _ = SetWindowPos(
                hwnd,
                HWND_TOPMOST,
                win_x,
                win_y,
                w_px,
                h_px,
                SWP_SHOWWINDOW,
            );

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

            // Apply rounded corners & dark/light DWM frame on Win11 / SWCA fallback on Win10
            let os = windows_version();
            let dark_val = BOOL(if is_dark { 1 } else { 0 });
            if DwmSetWindowAttribute(
                hwnd,
                DWMWA_USE_IMMERSIVE_DARK_MODE,
                &dark_val as *const _ as *const _,
                std::mem::size_of::<BOOL>() as u32,
            )
            .is_err()
            {
                let _ = DwmSetWindowAttribute(
                    hwnd,
                    DWMWINDOWATTRIBUTE(19),
                    &dark_val as *const _ as *const _,
                    std::mem::size_of::<BOOL>() as u32,
                );
            }
            if os.is_win11() {
                let corner = DWMWCP_ROUND;
                let _ = DwmSetWindowAttribute(
                    hwnd,
                    DWMWA_WINDOW_CORNER_PREFERENCE,
                    &corner as *const _ as *const _,
                    std::mem::size_of::<u32>() as u32,
                );
            } else if !comp.has_host_backdrop {
                let tint = if is_dark { 0xD814_1418 } else { 0xE6F6_F6F8 };
                set_win10_swca_acrylic(hwnd, true, tint);
            }

            let fmt_item = gpu.create_text_format(
                "Microsoft YaHei UI",
                12.5,
                DWRITE_FONT_WEIGHT_MEDIUM,
                DWRITE_TEXT_ALIGNMENT_LEADING,
                DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
                true,
            )?;

            let mut menu = Self {
                hwnd,
                owner_hwnd,
                dpi,
                cursor_arrow,
                cursor_hand,
                swap_chain,
                dc,
                target_bitmap,
                _comp: comp,
                svg: SvgIconCache::new(),
                fmt_item,
                items,
                item_rects,
                hovered_idx: None,
                width_dip,
                height_dip,
                is_dark,
            };

            menu.render();
            let _ = ShowWindow(hwnd, SW_SHOW);
            let _ = SetForegroundWindow(hwnd);
            Ok(menu)
        }
    }

    pub fn on_mouse_move(&mut self, x_px: i32, y_px: i32) {
        let scale = self.dpi / 96.0;
        let lx = x_px as f32 / scale;
        let ly = y_px as f32 / scale;
        let mut next_hover = None;
        for &(idx, rect) in &self.item_rects {
            if rect.contains(lx, ly) {
                next_hover = Some(idx);
                break;
            }
        }
        if next_hover != self.hovered_idx {
            self.hovered_idx = next_hover;
            self.render();
        }
    }

    pub fn apply_cursor(&self) {
        unsafe {
            SetCursor(if self.hovered_idx.is_some() {
                self.cursor_hand
            } else {
                self.cursor_arrow
            });
        }
    }

    pub fn on_lbutton_up(&self, x_px: i32, y_px: i32) -> bool {
        let scale = self.dpi / 96.0;
        let lx = x_px as f32 / scale;
        let ly = y_px as f32 / scale;
        for &(idx, rect) in &self.item_rects {
            if rect.contains(lx, ly) {
                if let MenuEntry::Item { cmd_id, .. } = self.items[idx] {
                    unsafe {
                        let _ = PostMessageW(self.owner_hwnd, WM_COMMAND, WPARAM(cmd_id), LPARAM(0));
                    }
                    return true;
                }
            }
        }
        false
    }

    pub fn render(&mut self) {
        let _paint = crate::settings::components::PaintScope::begin(&self.dc);
        let theme = Theme::from_dark(self.is_dark);
        let bg = if self.is_dark {
            rgba(0.095, 0.095, 0.105, 0.90)
        } else {
            rgba(0.975, 0.975, 0.982, 0.93)
        };
        let border = if self.is_dark {
            rgba(1.0, 1.0, 1.0, 0.12)
        } else {
            rgba(0.0, 0.0, 0.0, 0.11)
        };

        unsafe {
            self.dc.SetTarget(&self.target_bitmap);
            self.dc.BeginDraw();
            self.dc.SetAntialiasMode(D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
            self.dc.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_DEFAULT);
            self.dc.Clear(Some(&rgba(0.0, 0.0, 0.0, 0.0)));

            let full = Rect {
                x: 0.0,
                y: 0.0,
                w: self.width_dip,
                h: self.height_dip,
            };
            fill_rr(&self.dc, full, 8.0, bg);
            stroke_rr(
                &self.dc,
                Rect {
                    x: 0.5,
                    y: 0.5,
                    w: self.width_dip - 1.0,
                    h: self.height_dip - 1.0,
                },
                8.0,
                1.0,
                border,
            );

            let mut y = MENU_PAD_DIP;
            for (idx, entry) in self.items.iter().enumerate() {
                match entry {
                    MenuEntry::Item {
                        icon,
                        label,
                        checked,
                        danger,
                        ..
                    } => {
                        let r = Rect {
                            x: MENU_PAD_DIP,
                            y,
                            w: self.width_dip - MENU_PAD_DIP * 2.0,
                            h: ITEM_H_DIP,
                        };
                        let hovered = self.hovered_idx == Some(idx);
                        if hovered {
                            let hbg = if *danger {
                                if self.is_dark {
                                    rgba(0.92, 0.22, 0.22, 0.22)
                                } else {
                                    rgba(0.86, 0.16, 0.16, 0.12)
                                }
                            } else {
                                theme.hover_bg
                            };
                            fill_rr(&self.dc, r, 5.0, hbg);
                        }

                        let (text_col, icon_hex) = if *danger {
                            if self.is_dark {
                                (rgba(0.98, 0.42, 0.42, 0.98), 0xFA6B6Bu32)
                            } else {
                                (rgba(0.80, 0.14, 0.14, 0.98), 0xCC2424u32)
                            }
                        } else {
                            (theme.text_primary, theme.icon_primary)
                        };

                        self.svg.draw(
                            &self.dc,
                            *icon,
                            r.x + 16.0,
                            r.y + r.h * 0.5,
                            14.0,
                            icon_hex,
                            if hovered || *checked { 0.96 } else { 0.78 },
                        );

                        draw_text_s(
                            &self.dc,
                            label,
                            &self.fmt_item,
                            Rect {
                                x: r.x + 32.0,
                                y: r.y,
                                w: r.w - 54.0,
                                h: r.h,
                            },
                            text_col,
                        );

                        if *checked {
                            self.svg.draw(
                                &self.dc,
                                IconKind::Check,
                                r.x + r.w - 14.0,
                                r.y + r.h * 0.5,
                                13.0,
                                theme.accent_hex,
                                0.96,
                            );
                        }
                        y += ITEM_H_DIP;
                    }
                    MenuEntry::Separator => {
                        fill_rr(
                            &self.dc,
                            Rect {
                                x: MENU_PAD_DIP + 8.0,
                                y: y + (SEP_H_DIP - 1.0) * 0.5,
                                w: self.width_dip - (MENU_PAD_DIP + 8.0) * 2.0,
                                h: 1.0,
                            },
                            0.0,
                            theme.divider,
                        );
                        y += SEP_H_DIP;
                    }
                }
            }

            let _ = self.dc.EndDraw(None, None);
            let _ = self.swap_chain.Present(0, DXGI_PRESENT(0));
        }
    }
}

impl Drop for TrayMenuWindow {
    fn drop(&mut self) {
        self.svg.clear();
        unsafe {
            let _ = DestroyWindow(self.hwnd);
        }
    }
}
