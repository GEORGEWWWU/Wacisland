use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{HWND, POINT};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Shell::{
    Shell_NotifyIconW, NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NOTIFYICONDATAW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, DestroyMenu, GetCursorPos, LoadIconW, SetForegroundWindow,
    TrackPopupMenu, MF_CHECKED, MF_SEPARATOR, MF_STRING, TPM_BOTTOMALIGN, TPM_LEFTALIGN,
    TPM_RIGHTBUTTON,
};

use crate::config::{AppConfig, GlassMaterial};

pub const WM_APP_TRAY: u32 = 0x8000 + 201;

pub const MENU_OPEN_SETTINGS: usize = 1001;
pub const MENU_TOGGLE_EXPAND: usize = 1002;
pub const MENU_MAT_SOLID: usize = 1010;
pub const MENU_MAT_ACRYLIC: usize = 1011;
pub const MENU_TOGGLE_PERF: usize = 1015;
pub const MENU_TOGGLE_HIDE: usize = 1020;
pub const MENU_OPEN_LOG: usize = 1025;
pub const MENU_EXIT: usize = 1099;

pub struct TrayIcon {
    hwnd: HWND,
    added: bool,
}

impl TrayIcon {
    pub fn new(hwnd: HWND) -> Self {
        let mut added = false;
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
            let tip: Vec<u16> = "Wacisland · GPU 灵动岛\0".encode_utf16().collect();
            let len = tip.len().min(nid.szTip.len());
            nid.szTip[..len].copy_from_slice(&tip[..len]);

            if Shell_NotifyIconW(NIM_ADD, &nid).as_bool() {
                added = true;
            }
        }
        Self { hwnd, added }
    }

    pub fn show_menu(hwnd: HWND, cfg: &AppConfig, expanded: bool, x: Option<i32>, y: Option<i32>) {
        unsafe {
            let Ok(menu) = CreatePopupMenu() else {
                return;
            };
            let _ = AppendMenuW(menu, MF_STRING, MENU_OPEN_SETTINGS, w!("打开设置 (Wacisland)"));
            let _ = AppendMenuW(
                menu,
                MF_STRING,
                MENU_TOGGLE_EXPAND,
                if expanded {
                    w!("收起灵动岛")
                } else {
                    w!("展开灵动岛")
                },
            );
            let _ = AppendMenuW(menu, MF_SEPARATOR, 0, None);

            let check = |cond: bool| {
                if cond {
                    MF_STRING | MF_CHECKED
                } else {
                    MF_STRING
                }
            };
            let _ = AppendMenuW(
                menu,
                check(cfg.material == GlassMaterial::Solid),
                MENU_MAT_SOLID,
                w!("材质：实体纯色 (Solid)"),
            );
            let _ = AppendMenuW(
                menu,
                check(cfg.material == GlassMaterial::Acrylic),
                MENU_MAT_ACRYLIC,
                w!("材质：亚克力磨砂 (Acrylic)"),
            );

            let _ = AppendMenuW(menu, MF_SEPARATOR, 0, None);
            let _ = AppendMenuW(
                menu,
                check(cfg.performance_mode),
                MENU_TOGGLE_PERF,
                w!("性能模式（节能降帧）"),
            );
            let _ = AppendMenuW(
                menu,
                check(cfg.hidden),
                MENU_TOGGLE_HIDE,
                w!("暂时隐藏灵动岛"),
            );
            let _ = AppendMenuW(menu, MF_STRING, MENU_OPEN_LOG, w!("打开运行日志"));
            let _ = AppendMenuW(menu, MF_SEPARATOR, 0, None);
            let _ = AppendMenuW(menu, MF_STRING, MENU_EXIT, w!("退出 Wacisland"));

            let (px, py) = match (x, y) {
                (Some(px), Some(py)) => (px, py),
                _ => {
                    let mut pt = POINT::default();
                    let _ = GetCursorPos(&mut pt);
                    (pt.x, pt.y)
                }
            };

            let _ = SetForegroundWindow(hwnd);
            let _ = TrackPopupMenu(
                menu,
                TPM_LEFTALIGN | TPM_BOTTOMALIGN | TPM_RIGHTBUTTON,
                px,
                py,
                0,
                hwnd,
                None,
            );
            let _ = DestroyMenu(menu);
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
                let _ = Shell_NotifyIconW(NIM_DELETE, &nid);
            }
        }
    }
}
