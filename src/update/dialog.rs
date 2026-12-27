use std::cell::{Cell, RefCell};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::sync::Arc;
use std::time::{Duration, Instant};

use windows::core::{w, HSTRING, PCWSTR};
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM};
use windows::Win32::Graphics::Dwm::{
    DwmSetWindowAttribute, DWMNCRP_DISABLED, DWMWA_NCRENDERING_POLICY,
};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::SystemServices::SS_NOPREFIX;
use windows::Win32::UI::Controls::{
    DRAWITEMSTRUCT, ODS_DISABLED, ODS_FOCUS, ODS_NOFOCUSRECT, ODS_SELECTED,
};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::{EnableWindow, SetFocus};
use windows::Win32::UI::WindowsAndMessaging::*;

use super::{download, ignore, ignored_version, latest, Error, Release, Result, Transfer, VERSION};
use crate::{config::ThemeMode, gfx, logger};

const CLASS: PCWSTR = w!("Wacisland_UpdateDialog");
const WIDTH: i32 = 344;
const HEIGHT: i32 = 132;
const TIMER: usize = 1;
const FIRST: usize = 101;
const SECOND: usize = 102;
const THIRD: usize = 103;
const STYLE: WINDOW_STYLE = WINDOW_STYLE(WS_POPUP.0 | WS_CLIPCHILDREN.0);
const EX_STYLE: WINDOW_EX_STYLE =
    WINDOW_EX_STYLE(WS_EX_APPWINDOW.0 | WS_EX_CONTROLPARENT.0 | WS_EX_LAYERED.0);

thread_local! {
    static DIALOG: RefCell<Option<Dialog>> = const { RefCell::new(None) };
    static STATIC_STYLE: Cell<Option<StaticStyle>> = const { Cell::new(None) };
}

enum Phase {
    Checking {
        worker: Receiver<Result<Option<Release>>>,
        cancelled: Arc<AtomicBool>,
        manual: bool,
    },
    Offer(Release),
    Downloading {
        worker: Receiver<Result<super::install::Prepared>>,
        transfer: Arc<Transfer>,
        release: Release,
        sample: (Instant, u32),
        speed: f64,
    },
    Notice {
        title: &'static str,
        detail: String,
        retry: Option<Release>,
    },
}

#[derive(Clone, Copy)]
struct Colors {
    background: COLORREF,
    text: COLORREF,
    secondary: COLORREF,
    border: COLORREF,
    track: COLORREF,
    pressed: COLORREF,
    primary: COLORREF,
    primary_active: COLORREF,
    primary_ink: COLORREF,
}

#[derive(Clone, Copy)]
struct StaticStyle {
    parent: HWND,
    title: HWND,
    background: HBRUSH,
    colors: Colors,
}

fn rgb(hex: u32) -> COLORREF {
    COLORREF(((hex & 0xff0000) >> 16) | (hex & 0xff00) | ((hex & 0xff) << 16))
}

impl Colors {
    fn new(dark: bool) -> Self {
        if dark {
            Self {
                background: rgb(0x191919),
                text: rgb(0xf3f3f3),
                secondary: rgb(0xa8a8a8),
                border: rgb(0x323232),
                track: rgb(0x282828),
                pressed: rgb(0x333333),
                primary: rgb(0x1a73c8),
                primary_active: rgb(0x145ea3),
                primary_ink: rgb(0xffffff),
            }
        } else {
            Self {
                background: rgb(0xf9f9f9),
                text: rgb(0x1a1a1a),
                secondary: rgb(0x5a5a5a),
                border: rgb(0xdadada),
                track: rgb(0xebebeb),
                pressed: rgb(0xe0e0e0),
                primary: rgb(0x005a9e),
                primary_active: rgb(0x004982),
                primary_ink: rgb(0xffffff),
            }
        }
    }
}

struct Dialog {
    hwnd: HWND,
    title: HWND,
    detail: HWND,
    buttons: [HWND; 3],
    dpi: u32,
    height_dip: i32,
    fonts: [HFONT; 3],
    colors: Colors,
    background: HBRUSH,
    theme: ThemeMode,
    phase: Phase,
}

fn launch_worker<T: Send + 'static>(
    name: &str,
    work: impl FnOnce() -> Result<T> + Send + 'static,
) -> Result<Receiver<Result<T>>> {
    let (send, receive) = mpsc::channel();
    std::thread::Builder::new()
        .name(name.into())
        .spawn(move || {
            crate::logger::ensure_thread_stack_guarantee();
            let _ = send.send(work());
        })?;
    Ok(receive)
}

pub fn check(manual: bool, anchor: HWND, theme: ThemeMode) {
    let existing = DIALOG.with(|slot| {
        let mut slot = slot.borrow_mut();
        let dialog = slot.as_mut()?;
        if manual {
            if let Phase::Checking { manual, .. } = &mut dialog.phase {
                *manual = true;
            }
            dialog.show();
        }
        Some(())
    });
    if existing.is_some() {
        return;
    }
    match Dialog::create(anchor, theme, HEIGHT) {
        Ok(mut dialog) => match dialog.begin_check(manual) {
            Ok(()) => present(dialog, manual),
            Err(error) => {
                logger::warn("UPDATE", &format!("Could not start update check: {error}"));
                if manual {
                    dialog.error("无法检查更新", error, None);
                    present(dialog, true);
                }
            }
        },
        Err(error) => {
            logger::warn("UPDATE", &format!("Could not open update window: {error}"));
            if manual {
                unsafe {
                    MessageBoxW(
                        anchor,
                        &HSTRING::from(error.to_string()),
                        if crate::i18n::is_english() { w!("Wacisland Update") } else { w!("Wacisland 更新") },
                        MB_ICONERROR,
                    );
                }
            }
        }
    }
}

fn present(dialog: Dialog, show: bool) {
    DIALOG.with(|slot| {
        let mut slot = slot.borrow_mut();
        let dialog = slot.insert(dialog);
        dialog.refresh();
        if show {
            dialog.show();
        }
    });
}

pub(super) fn show_failure(text: &str, theme: ThemeMode) {
    let Ok(mut dialog) = Dialog::create(HWND::default(), theme, HEIGHT + 52) else {
        unsafe {
            MessageBoxW(
                None,
                &HSTRING::from(text),
                if crate::i18n::is_english() { w!("Wacisland Update") } else { w!("Wacisland 更新") },
                MB_ICONERROR | MB_SETFOREGROUND,
            );
        }
        return;
    };
    dialog.phase = Phase::Notice {
        title: "更新未完成",
        detail: text.to_owned(),
        retry: None,
    };
    present(dialog, true);
    unsafe {
        let mut message = MSG::default();
        while DIALOG.with(|slot| slot.borrow().is_some())
            && GetMessageW(&mut message, None, 0, 0).0 > 0
        {
            if !translate_dialog_message(&message) {
                let _ = TranslateMessage(&message);
                DispatchMessageW(&message);
            }
        }
    }
    close();
}

pub fn translate_dialog_message(message: &MSG) -> bool {
    let hwnd = DIALOG.with(|slot| slot.borrow().as_ref().map(|dialog| dialog.hwnd));
    hwnd.is_some_and(|hwnd| unsafe {
        IsWindowVisible(hwnd).as_bool()
            && (message.hwnd == hwnd || IsChild(hwnd, message.hwnd).as_bool())
            && IsDialogMessageW(hwnd, message).as_bool()
    })
}

pub fn close() {
    let dialog = DIALOG.with(|slot| slot.borrow_mut().take());
    drop(dialog);
}

impl Dialog {
    fn create(anchor: HWND, theme: ThemeMode, height_dip: i32) -> Result<Self> {
        unsafe {
            let instance = GetModuleHandleW(None)?;
            let class = WNDCLASSW {
                hInstance: instance.into(),
                lpszClassName: CLASS,
                lpfnWndProc: Some(wndproc),
                hCursor: LoadCursorW(None, IDC_ARROW)?,
                hIcon: LoadIconW(instance, PCWSTR(1 as _)).unwrap_or_default(),
                ..Default::default()
            };
            RegisterClassW(&class);
            let anchor = if anchor.0.is_null() {
                GetForegroundWindow()
            } else {
                anchor
            };
            let monitor = MonitorFromWindow(anchor, MONITOR_DEFAULTTOPRIMARY);
            let mut info = MONITORINFO {
                cbSize: size_of::<MONITORINFO>() as u32,
                ..Default::default()
            };
            let _ = GetMonitorInfoW(monitor, &mut info);
            let work = info.rcWork;
            let hwnd = CreateWindowExW(
                EX_STYLE,
                CLASS,
                w!("Wacisland 更新"),
                STYLE,
                work.left + 16,
                work.top + 16,
                WIDTH,
                height_dip,
                None,
                None,
                instance,
                None,
            )?;
            let dpi = GetDpiForWindow(hwnd).max(96);
            let colors = Colors::new(is_dark(theme));

            let mut dialog = Self {
                hwnd,
                title: HWND::default(),
                detail: HWND::default(),
                buttons: [HWND::default(); 3],
                dpi,
                height_dip,
                fonts: [HFONT::default(); 3],
                colors,
                background: CreateSolidBrush(colors.background),
                theme,
                phase: Phase::Notice {
                    title: "",
                    detail: String::new(),
                    retry: None,
                },
            };
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWA_NCRENDERING_POLICY,
                std::ptr::from_ref(&DWMNCRP_DISABLED).cast(),
                size_of_val(&DWMNCRP_DISABLED) as u32,
            );
            dialog.title =
                dialog.control(w!("STATIC"), WS_VISIBLE | WINDOW_STYLE(SS_NOPREFIX.0), 0)?;
            dialog.detail =
                dialog.control(w!("STATIC"), WS_VISIBLE | WINDOW_STYLE(SS_NOPREFIX.0), 0)?;
            for index in 0..dialog.buttons.len() {
                dialog.buttons[index] = dialog.control(
                    w!("BUTTON"),
                    WS_TABSTOP | WINDOW_STYLE(BS_OWNERDRAW as u32),
                    FIRST + index,
                )?;
            }
            dialog.apply_theme();
            let (width, height) = dialog.size();
            let _ = SetWindowPos(
                hwnd,
                None,
                work.left + (work.right - work.left - width) / 2,
                work.top + (work.bottom - work.top - height) / 2,
                width,
                height,
                SWP_NOZORDER | SWP_NOACTIVATE,
            );
            dialog.update_fonts();
            Ok(dialog)
        }
    }

    fn begin_check(&mut self, manual: bool) -> Result<()> {
        let cancelled = Arc::new(AtomicBool::new(false));
        let worker = launch_worker("update-check", {
            let cancelled = cancelled.clone();
            move || latest(&cancelled)
        })?;
        if unsafe { SetTimer(self.hwnd, TIMER, 100, None) } == 0 {
            cancelled.store(true, Ordering::Relaxed);
            return Err(windows::core::Error::from_win32().into());
        }
        self.phase = Phase::Checking {
            worker,
            cancelled,
            manual,
        };
        Ok(())
    }

    unsafe fn control(&self, class: PCWSTR, style: WINDOW_STYLE, id: usize) -> Result<HWND> {
        Ok(CreateWindowExW(
            WINDOW_EX_STYLE(0),
            class,
            None,
            WS_CHILD | style,
            0,
            0,
            0,
            0,
            self.hwnd,
            HMENU(id as _),
            GetModuleHandleW(None)?,
            None,
        )?)
    }

    fn px(&self, dip: i32) -> i32 {
        (dip * self.dpi as i32 + 48) / 96
    }

    fn size(&self) -> (i32, i32) {
        (self.px(WIDTH), self.px(self.height_dip))
    }

    fn update_fonts(&mut self) {
        let face = HSTRING::from("Microsoft YaHei UI");
        for (index, (height, weight)) in [(23, FW_SEMIBOLD), (13, FW_NORMAL), (13, FW_MEDIUM)]
            .into_iter()
            .enumerate()
        {
            unsafe {
                let font = CreateFontW(
                    -self.px(height),
                    0,
                    0,
                    0,
                    weight.0 as i32,
                    0,
                    0,
                    0,
                    DEFAULT_CHARSET.0 as u32,
                    OUT_DEFAULT_PRECIS.0 as u32,
                    CLIP_DEFAULT_PRECIS.0 as u32,
                    CLEARTYPE_QUALITY.0 as u32,
                    0,
                    &face,
                );
                let old = std::mem::replace(&mut self.fonts[index], font);
                if index == 0 || index == 1 {
                    let field = if index == 0 { self.title } else { self.detail };
                    SendMessageW(field, WM_SETFONT, WPARAM(font.0 as _), LPARAM(1));
                }
                if !old.0.is_null() {
                    let _ = DeleteObject(old);
                }
            }
        }
    }

    fn apply_theme(&mut self) {
        unsafe {
            self.colors = Colors::new(is_dark(self.theme));
            let _ = DeleteObject(self.background);
            self.background = CreateSolidBrush(self.colors.background);
            STATIC_STYLE.set(Some(StaticStyle {
                parent: self.hwnd,
                title: self.title,
                background: self.background,
                colors: self.colors,
            }));
            let _ = InvalidateRect(self.hwnd, None, true);
            for control in [self.title, self.detail].into_iter().chain(self.buttons) {
                let _ = InvalidateRect(control, None, true);
            }
        }
    }

    fn place(&self, control: HWND, x: i32, y: i32, width: i32, height: i32) {
        unsafe {
            let _ = MoveWindow(
                control,
                self.px(x),
                self.px(y),
                self.px(width),
                self.px(height),
                true,
            );
        }
    }

    fn layout(&self) {
        self.place(self.title, 20, 14, WIDTH - 40, 33);
        let detail_height = if matches!(self.phase, Phase::Downloading { .. }) {
            22
        } else {
            self.height_dip - 91
        };
        self.place(self.detail, 20, 49, WIDTH - 40, detail_height);
        for (index, button) in self.buttons.into_iter().enumerate() {
            self.place(
                button,
                [12, 168, 232][index],
                self.height_dip - 42,
                [94, 56, 92][index],
                30,
            );
        }
    }

    fn refresh(&self) {
        let (title, detail, labels, focus) = match &self.phase {
            Phase::Checking { .. } => (
                "正在检查更新".to_owned(),
                String::new(),
                ["", "", "取消"],
                2,
            ),
            Phase::Offer(release) => (
                format!(
                    "v{}.{}.{}",
                    release.version[0], release.version[1], release.version[2]
                ),
                release.published.clone(),
                ["忽略此版本", "跳过", "一键更新"],
                1,
            ),
            Phase::Downloading { release, .. } => (
                if crate::i18n::is_english() {
                    format!("Downloading {}", release.tag)
                } else {
                    format!("正在下载 {}", release.tag)
                },
                "0%    ·    0 KB/s".to_owned(),
                ["", "", "取消更新"],
                2,
            ),
            Phase::Notice {
                title,
                detail,
                retry,
            } => (
                (*title).to_owned(),
                detail.clone(),
                [
                    "",
                    if retry.is_some() { "关闭" } else { "" },
                    if retry.is_some() { "返回" } else { "关闭" },
                ],
                2,
            ),
        };
        self.layout();
        unsafe {
            let _ = SetWindowTextW(self.title, &HSTRING::from(crate::i18n::tr(&title).as_ref()));
            let _ = SetWindowTextW(self.detail, &HSTRING::from(crate::i18n::tr(&detail).as_ref()));
            for (index, label) in labels.into_iter().enumerate() {
                let button = self.buttons[index];
                let _ = SetWindowTextW(button, &HSTRING::from(crate::i18n::tr(label).as_ref()));
                let _ = EnableWindow(button, true);
                let _ = ShowWindow(button, if label.is_empty() { SW_HIDE } else { SW_SHOWNA });
                let _ = InvalidateRect(button, None, true);
            }
            self.focus(focus);
            let _ = InvalidateRect(self.hwnd, None, true);
        }
    }

    fn focus(&self, index: usize) {
        unsafe {
            if IsWindowVisible(self.hwnd).as_bool() {
                let _ = SetFocus(self.buttons[index]);
            }
        }
    }

    fn show(&self) {
        unsafe {
            let _ = ShowWindow(self.hwnd, SW_RESTORE);
            if SetForegroundWindow(self.hwnd).as_bool() {
                self.focus(if matches!(self.phase, Phase::Offer(_)) {
                    1
                } else {
                    2
                });
            } else {
                let _ = FlashWindow(self.hwnd, true);
            }
            self.render_surface();
        }
    }

    fn can_close(&self) -> bool {
        !matches!(self.phase, Phase::Offer(_) | Phase::Downloading { .. })
    }

    fn command(&mut self, id: usize) -> bool {
        match (&self.phase, id) {
            (Phase::Offer(release), FIRST) => {
                if let Err(error) = ignore(release) {
                    self.error("无法忽略此版本", error, Some(release.clone()));
                } else {
                    return true;
                }
            }
            (Phase::Offer(_), SECOND) => return true,
            (Phase::Offer(release), THIRD) => {
                let release = release.clone();
                let transfer = Arc::new(Transfer::default());
                let worker = launch_worker("update-download", {
                    let transfer = transfer.clone();
                    let release = release.clone();
                    move || download(&release, &transfer)
                });
                match worker {
                    Ok(worker) => {
                        self.phase = Phase::Downloading {
                            worker,
                            transfer,
                            release,
                            sample: (Instant::now(), 0),
                            speed: 0.0,
                        };
                        unsafe {
                            SetTimer(self.hwnd, TIMER, 100, None);
                        }
                        self.refresh();
                    }
                    Err(error) => self.error("无法下载更新", error, Some(release)),
                }
            }
            (Phase::Downloading { transfer, .. }, THIRD) => {
                transfer.cancel.store(true, Ordering::Relaxed);
                unsafe {
                    let _ = SetWindowTextW(self.detail, if crate::i18n::is_english() { w!("Canceling…") } else { w!("正在取消…") });
                    let _ = EnableWindow(self.buttons[2], false);
                }
            }
            (
                Phase::Notice {
                    retry: Some(release),
                    ..
                },
                THIRD,
            ) => {
                self.phase = Phase::Offer(release.clone());
                self.refresh();
            }
            (Phase::Notice { .. }, SECOND | THIRD) | (Phase::Checking { .. }, THIRD) => {
                return true
            }
            _ => {}
        }
        false
    }

    fn error(&mut self, title: &'static str, error: Error, retry: Option<Release>) {
        logger::warn("UPDATE", &format!("{title}: {error:?}"));
        self.phase = Phase::Notice {
            title,
            detail: error.to_string(),
            retry,
        };
        self.refresh();
    }

    fn tick(&mut self) -> bool {
        match &mut self.phase {
            Phase::Checking { worker, manual, .. } => {
                let manual = *manual;
                let Some(result) = poll(worker) else {
                    return false;
                };
                unsafe {
                    let _ = KillTimer(self.hwnd, TIMER);
                }
                match result {
                    Ok(Some(release)) if manual || ignored_version() != Some(release.version) => {
                        logger::info("UPDATE", &format!("New release {}", release.tag));
                        self.phase = Phase::Offer(release);
                        self.refresh();
                        self.show();
                    }
                    Ok(_) if manual => {
                        self.phase = Phase::Notice {
                            title: "已是最新版本",
                            detail: if crate::i18n::is_english() {
                                format!("Current version v{VERSION}")
                            } else {
                                format!("当前版本 v{VERSION}")
                            },
                            retry: None,
                        };
                        self.refresh();
                    }
                    Ok(_) => return true,
                    Err(error) if manual => self.error("无法检查更新", error, None),
                    Err(error) => {
                        logger::warn("UPDATE", &format!("Startup check failed: {error:?}"));
                        return true;
                    }
                }
            }
            Phase::Downloading {
                worker,
                transfer,
                release,
                sample,
                speed,
            } => {
                let cancelled = transfer.cancel.load(Ordering::Relaxed);
                if let Some(result) = poll(worker) {
                    unsafe {
                        let _ = KillTimer(self.hwnd, TIMER);
                    }
                    if cancelled {
                        return true;
                    }
                    let release = release.clone();
                    match result.and_then(|prepared| prepared.commit()) {
                        Ok(()) => {
                            logger::info("UPDATE", &format!("Installing {}", release.tag));
                            unsafe {
                                PostQuitMessage(0);
                            }
                            return true;
                        }
                        Err(Error::Cancelled) => return true,
                        Err(error) => self.error("更新未完成", error, Some(release)),
                    }
                } else if !cancelled {
                    let bytes = transfer.downloaded.load(Ordering::Relaxed);
                    let elapsed = sample.0.elapsed();
                    if elapsed >= Duration::from_millis(400) {
                        *speed = (bytes - sample.1) as f64 / elapsed.as_secs_f64();
                        *sample = (Instant::now(), bytes);
                    }
                    let percent = (100 * bytes as u64 / release.size as u64).min(100);
                    let speed = if *speed >= 1024.0 * 1024.0 {
                        format!("{:.1} MB/s", *speed / (1024.0 * 1024.0))
                    } else {
                        format!("{:.0} KB/s", *speed / 1024.0)
                    };
                    let label = if percent == 100 {
                        "100%    ·    正在验证并准备更新".to_owned()
                    } else {
                        format!("{percent}%    ·    {speed}")
                    };
                    unsafe {
                        let _ = SetWindowTextW(self.detail, &HSTRING::from(crate::i18n::tr(&label).as_ref()));
                        let _ = InvalidateRect(self.hwnd, None, false);
                    }
                }
            }
            _ => {}
        }
        false
    }

    unsafe fn paint(&self) {
        let mut paint = PAINTSTRUCT::default();
        BeginPaint(self.hwnd, &mut paint);
        let _ = EndPaint(self.hwnd, &paint);
        self.render_surface();
    }

    unsafe fn render_surface(&self) {
        let (width, height) = self.size();
        let dc = CreateCompatibleDC(None);
        if dc.0.is_null() {
            return;
        }
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: width,
                biHeight: -height,
                biPlanes: 1,
                biBitCount: 32,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits = std::ptr::null_mut();
        let Ok(bitmap) = CreateDIBSection(dc, &info, DIB_RGB_COLORS, &mut bits, None, 0) else {
            let _ = DeleteDC(dc);
            return;
        };
        let previous = SelectObject(dc, bitmap);
        let bounds = RECT {
            right: width,
            bottom: height,
            ..Default::default()
        };
        FillRect(dc, &bounds, self.background);
        if let Phase::Downloading {
            transfer, release, ..
        } = &self.phase
        {
            let x = self.px(20);
            let width = self.px(WIDTH - 40);
            let y = self.px(76);
            let height = self.px(4);
            let filled = (transfer.downloaded.load(Ordering::Relaxed) as i64 * width as i64
                / release.size as i64) as i32;
            fill_color(
                dc,
                RECT {
                    left: x,
                    right: x + width,
                    top: y,
                    bottom: y + height,
                },
                self.colors.track,
                self.colors.background,
                height as f32 / 2.0,
            );
            if filled > 0 {
                fill_color(
                    dc,
                    RECT {
                        left: x,
                        right: x + filled,
                        top: y,
                        bottom: y + height,
                    },
                    self.colors.text,
                    self.colors.track,
                    height as f32 / 2.0,
                );
            }
        }
        for (index, control) in [self.title, self.detail].into_iter().enumerate() {
            let mut rect = self.control_rect(control);
            let mut text = [0u16; 512];
            let len = GetWindowTextW(control, &mut text).max(0) as usize;
            let old = SelectObject(dc, self.fonts[index]);
            SetTextColor(
                dc,
                if index == 0 {
                    self.colors.text
                } else {
                    self.colors.secondary
                },
            );
            SetBkMode(dc, TRANSPARENT);
            DrawTextW(dc, &mut text[..len], &mut rect, DT_NOPREFIX | DT_WORDBREAK);
            SelectObject(dc, old);
        }
        for (index, control) in self.buttons.into_iter().enumerate() {
            if IsWindowVisible(control).as_bool() {
                let state = SendMessageW(control, BM_GETSTATE, WPARAM(0), LPARAM(0)).0 as u32;
                let mut item = DRAWITEMSTRUCT {
                    CtlID: (FIRST + index) as u32,
                    hwndItem: control,
                    hDC: dc,
                    rcItem: self.control_rect(control),
                    ..Default::default()
                };
                if state & 4 != 0 {
                    item.itemState.0 |= ODS_SELECTED.0;
                }
                if state & 8 != 0 {
                    item.itemState.0 |= ODS_FOCUS.0;
                }
                if !windows::Win32::UI::Input::KeyboardAndMouse::IsWindowEnabled(control).as_bool()
                {
                    item.itemState.0 |= ODS_DISABLED.0;
                }
                self.draw_button(&item);
            }
        }
        let _ = GdiFlush();
        let pixels = std::slice::from_raw_parts_mut(bits.cast::<u32>(), (width * height) as usize);
        let radius = self.px(10) as f32;
        let inner = RECT { left: 1, top: 1, right: width - 1, bottom: height - 1 };
        let bgr = ((self.colors.border.0 & 0xff) << 16)
            | (self.colors.border.0 & 0xff00)
            | ((self.colors.border.0 >> 16) & 0xff);
        for (index, pixel) in pixels.iter_mut().enumerate() {
            let x = index as i32 % width;
            let y = index as i32 / width;
            let alpha = coverage(bounds, x, y, radius);
            let mut color = *pixel & 0x00ffffff;
            if alpha > 0 {
                let in_a = if x >= 1 && x < width - 1 && y >= 1 && y < height - 1 {
                    coverage(inner, x, y, (radius - 1.0).max(0.0))
                } else {
                    0
                };
                if in_a < 255 {
                    color = mix_rgb(bgr, color, 255 - in_a);
                }
            }
            *pixel = (alpha << 24) | mix_rgb(color, 0, alpha);
        }
        let size = SIZE {
            cx: width,
            cy: height,
        };
        let origin = POINT::default();
        let blend = BLENDFUNCTION {
            BlendOp: AC_SRC_OVER as u8,
            SourceConstantAlpha: 255,
            AlphaFormat: AC_SRC_ALPHA as u8,
            BlendFlags: 0,
        };
        let _ = UpdateLayeredWindow(
            self.hwnd,
            None,
            None,
            Some(&size),
            dc,
            Some(&origin),
            COLORREF(0),
            Some(&blend),
            ULW_ALPHA,
        );
        SelectObject(dc, previous);
        let _ = DeleteObject(bitmap);
        let _ = DeleteDC(dc);
    }

    unsafe fn control_rect(&self, control: HWND) -> RECT {
        let mut rect = RECT::default();
        let _ = GetWindowRect(control, &mut rect);
        MapWindowPoints(
            HWND::default(),
            self.hwnd,
            std::slice::from_raw_parts_mut((&mut rect as *mut RECT).cast::<POINT>(), 2),
        );
        rect
    }

    unsafe fn draw_button(&self, item: &DRAWITEMSTRUCT) {
        let dc = item.hDC;
        let mut rect = item.rcItem;
        let primary = item.CtlID as usize == THIRD;
        let pressed = item.itemState.0 & ODS_SELECTED.0 != 0;
        let focused = item.itemState.0 & (ODS_FOCUS.0 | ODS_NOFOCUSRECT.0) == ODS_FOCUS.0;
        let disabled = item.itemState.0 & ODS_DISABLED.0 != 0;
        let (fill, ink) = if primary && disabled {
            (Some(self.colors.track), self.colors.secondary)
        } else if primary {
            let fill = if pressed || focused {
                self.colors.primary_active
            } else {
                self.colors.primary
            };
            (Some(fill), self.colors.primary_ink)
        } else {
            let ink = if focused || pressed {
                self.colors.text
            } else {
                self.colors.secondary
            };
            (Some(if pressed { self.colors.pressed } else { self.colors.track }), ink)
        };
        FillRect(dc, &rect, self.background);
        if let Some(fill) = fill {
            fill_color(dc, rect, fill, self.colors.background, self.px(6) as f32);
        }
        let mut text = [0u16; 32];
        let chars = GetWindowTextW(item.hwndItem, &mut text).max(0) as usize;
        let old_font = SelectObject(dc, self.fonts[2]);
        SetTextColor(dc, ink);
        SetBkMode(dc, TRANSPARENT);
        DrawTextW(
            dc,
            &mut text[..chars],
            &mut rect,
            DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
        );
        SelectObject(dc, old_font);
    }
}

fn poll<T>(worker: &Receiver<Result<T>>) -> Option<Result<T>> {
    match worker.try_recv() {
        Ok(result) => Some(result),
        Err(TryRecvError::Empty) => None,
        Err(TryRecvError::Disconnected) => Some(Err(Error::Message("更新任务已中断，请重试。"))),
    }
}

impl Drop for Dialog {
    fn drop(&mut self) {
        match &self.phase {
            Phase::Checking { cancelled, .. } => cancelled.store(true, Ordering::Relaxed),
            Phase::Downloading { transfer, .. } => transfer.cancel.store(true, Ordering::Relaxed),
            _ => {}
        }
        unsafe {
            let _ = DestroyWindow(self.hwnd);
            STATIC_STYLE.set(None);
            for font in self.fonts {
                if !font.0.is_null() {
                    let _ = DeleteObject(font);
                }
            }
            let _ = DeleteObject(self.background);
        }
    }
}

fn is_dark(theme: ThemeMode) -> bool {
    match theme {
        ThemeMode::Auto => gfx::system_uses_dark_theme(),
        ThemeMode::Dark => true,
        ThemeMode::Light => false,
    }
}

fn coverage(rect: RECT, x: i32, y: i32, radius: f32) -> u32 {
    let x = ((x - rect.left).min(rect.right - x - 1) as f32 + 0.5 - radius).min(0.0);
    let y = ((y - rect.top).min(rect.bottom - y - 1) as f32 + 0.5 - radius).min(0.0);
    if x == 0.0 || y == 0.0 {
        return 255;
    }
    ((radius + 0.5 - (x * x + y * y).sqrt()).clamp(0.0, 1.0) * 255.0).round() as u32
}

fn mix_rgb(color: u32, background: u32, alpha: u32) -> u32 {
    let mix = |shift: u32| {
        let front = (color >> shift) & 255u32;
        let back = (background >> shift) & 255u32;
        ((front * alpha + back * (255 - alpha) + 127u32) / 255u32) << shift
    };
    mix(0) | mix(8) | mix(16)
}

unsafe fn fill_color(dc: HDC, rect: RECT, color: COLORREF, background: COLORREF, radius: f32) {
    let brush = CreateSolidBrush(color);
    FillRect(dc, &rect, brush);
    let _ = DeleteObject(brush);
    let radius = radius.min((rect.right - rect.left) as f32 / 2.0);
    let corner = radius.ceil() as i32;
    for y in rect.top..rect.bottom {
        for x in (rect.left..rect.left + corner).chain(rect.right - corner..rect.right) {
            let alpha = coverage(rect, x, y, radius);
            if alpha != 255 {
                let _ = SetPixelV(dc, x, y, COLORREF(mix_rgb(color.0, background.0, alpha)));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rounded_corners_have_transparent_opaque_and_partially_covered_pixels() {
        for scale in [1.0, 1.25, 1.5, 2.0] {
            let radius = 6.0 * scale;
            let bounds = RECT {
                right: 344,
                bottom: 132,
                ..Default::default()
            };
            assert_eq!(coverage(bounds, 0, 0, radius), 0);
            assert_eq!(coverage(bounds, 172, 0, radius), 255);
            assert!((0..radius.ceil() as i32)
                .any(|x| (1..255).contains(&coverage(bounds, x, 0, radius))));
            assert_eq!(
                coverage(bounds, 2, 1, radius),
                coverage(bounds, 341, 130, radius)
            );
        }
        assert_eq!(mix_rgb(0x00ffffff, 0, 128), 0x00808080);
    }
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if msg == WM_CTLCOLORSTATIC {
        if let Some(style) = STATIC_STYLE.get().filter(|style| style.parent == hwnd) {
            let dc = HDC(wparam.0 as _);
            let color = if HWND(lparam.0 as _) == style.title {
                style.colors.text
            } else {
                style.colors.secondary
            };
            SetTextColor(dc, color);
            SetBkColor(dc, style.colors.background);
            SetBkMode(dc, OPAQUE);
            return LRESULT(style.background.0 as _);
        }
    }
    let mut dismiss = false;
    let handled = DIALOG.with(|slot| {
        let mut slot = slot.try_borrow_mut().ok()?;
        let dialog = slot.as_mut().filter(|dialog| dialog.hwnd == hwnd)?;
        Some(match msg {
            WM_TIMER if wparam.0 == TIMER => {
                dismiss = dialog.tick();
                LRESULT(0)
            }
            WM_COMMAND => {
                let id = wparam.0 & 0xffff;
                dismiss = if id == IDCANCEL.0 as usize {
                    if matches!(dialog.phase, Phase::Downloading { .. }) {
                        dialog.command(THIRD)
                    } else {
                        dialog.can_close()
                    }
                } else {
                    dialog.command(id)
                };
                LRESULT(0)
            }
            WM_CLOSE => {
                dismiss = dialog.can_close();
                LRESULT(0)
            }
            WM_SYSCOMMAND if wparam.0 & 0xfff0 == SC_CLOSE as usize => {
                dismiss = dialog.can_close();
                LRESULT(0)
            }
            WM_NCHITTEST => {
                let mut point = POINT {
                    x: lparam.0 as i16 as i32,
                    y: (lparam.0 >> 16) as i16 as i32,
                };
                if ScreenToClient(hwnd, &mut point).as_bool()
                    && (0..dialog.px(72)).contains(&point.y)
                {
                    LRESULT(HTCAPTION as isize)
                } else {
                    return None;
                }
            }
            WM_DPICHANGED => {
                dialog.dpi = (wparam.0 & 0xffff) as u32;
                let rect = &*(lparam.0 as *const RECT);
                let (width, height) = dialog.size();
                let _ = SetWindowPos(
                    hwnd,
                    None,
                    rect.left,
                    rect.top,
                    width,
                    height,
                    SWP_NOZORDER | SWP_NOACTIVATE,
                );
                dialog.update_fonts();
                dialog.layout();
                let _ = InvalidateRect(hwnd, None, false);
                LRESULT(0)
            }
            WM_SETTINGCHANGE | WM_THEMECHANGED => {
                dialog.apply_theme();
                LRESULT(0)
            }
            WM_PAINT => {
                dialog.paint();
                LRESULT(0)
            }
            WM_DRAWITEM => {
                let _ = InvalidateRect(hwnd, None, false);
                LRESULT(1)
            }
            _ => return None,
        })
    });
    if dismiss {
        close();
    }
    handled.unwrap_or_else(|| DefWindowProcW(hwnd, msg, wparam, lparam))
}
