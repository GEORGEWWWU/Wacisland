#![windows_subsystem = "windows"]

mod ai_monitor;
mod alarm_audio;
mod audio;
mod config;
mod desktop;
mod display;
mod drop;
mod file_relay;
mod gfx;
mod hotkey;
mod i18n;
mod island;
mod logger;
mod lyrics;
mod physics;
mod power;
mod settings;
mod smtc;
mod system_events;
mod toast;
mod tray;
mod update;
mod weather;
mod weather_vfx;
mod clipboard;
mod battery;
mod calendar;
mod clock;
mod widgets;
mod xiaoyu;

use std::cell::RefCell;
use std::time::{Duration, Instant};

use windows::core::w;
use windows::Win32::Foundation::{
    CloseHandle, GetLastError, ERROR_ACCESS_DENIED, ERROR_ALREADY_EXISTS, HWND, LPARAM, LRESULT,
    RECT, WPARAM,
};
use windows::Win32::Graphics::Dwm::DwmFlush;
use windows::Win32::System::Ole::{OleInitialize, OleUninitialize};
use windows::Win32::System::Threading::{
    CreateMutexW, OpenProcess, TerminateProcess, WaitForSingleObject,
    PROCESS_SYNCHRONIZE, PROCESS_TERMINATE,
};
use windows::Win32::UI::HiDpi::{
    SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::{
    ChangeWindowMessageFilterEx, DefWindowProcW, DispatchMessageW, FindWindowW, GetMessageW,
    GetWindowThreadProcessId, MsgWaitForMultipleObjectsEx, PeekMessageW, PostQuitMessage,
    RegisterShellHookWindow, RegisterWindowMessageW, SendMessageTimeoutW, TranslateMessage,
    HTCLIENT, HTTRANSPARENT,
    HWND_TOPMOST, MA_NOACTIVATE, MSG, MSGFLT_ALLOW, MWMO_INPUTAVAILABLE, PM_REMOVE, QS_ALLINPUT,
    SMTO_ABORTIFHUNG, SMTO_NORMAL, SWP_NOZORDER, SW_SHOW, WINDOWPOS, WM_ACTIVATE, WM_CLOSE,
    WM_COMMAND, WM_DISPLAYCHANGE, WM_DPICHANGED, WM_HOTKEY, WM_KEYDOWN, WM_KILLFOCUS,
    WM_LBUTTONDBLCLK, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEACTIVATE, WM_MOUSEMOVE,
    WM_MOUSEWHEEL, WM_NCHITTEST, WM_QUIT, WM_RBUTTONUP, WM_SETCURSOR, WM_SETTINGCHANGE,
    WM_SYSKEYDOWN, WM_TIMER, WM_WINDOWPOSCHANGING,
};

use crate::audio::AudioSpectrum;
use crate::config::{AppConfig, GlassMaterial};
use crate::desktop::{TopmostEventGuard, WM_APP_ZORDER_SYNC};
use crate::drop::WM_APP_FILE_DROP;
use crate::gfx::backdrop::CompositionHost;
use crate::gfx::GpuContext;
use crate::island::{IslandEvent, IslandWindow, TIMER_CURSOR_POLL_ID, TIMER_PERF_FRAME_ID};
use crate::lyrics::{LyricController, LyricTrack, WM_APP_LYRICS_UPDATED};
use crate::power::{
    parse_preview_args, PowerBanner, PowerBannerKind, PowerMonitor, PBT_APMPOWERSTATUSCHANGE,
    WM_APP_POWER_PREVIEW, WM_POWERBROADCAST,
};
use crate::settings::{SettingsAction, SettingsWindow, SETTINGS_TELEMETRY_TIMER_ID, SETTINGS_SIDEBAR_TIMER_ID};
use crate::smtc::{SmtcController, WM_APP_SMTC_UPDATED};
use crate::toast::{ToastController, WM_APP_TOAST_RECEIVED};
use crate::tray::{
    TrayIcon, TrayMenuWindow, MENU_EXIT, MENU_MAT_ACRYLIC, MENU_MAT_LIQUID_GLASS, MENU_MAT_SOLID,
    MENU_OPEN_LOG, MENU_OPEN_SETTINGS, MENU_TOGGLE_HIDE, MENU_TOGGLE_PASSTHROUGH, MENU_TOGGLE_PERF,
    WM_APP_TRAY,
};

struct AppState {
    gpu: GpuContext,
    comp_host: CompositionHost,
    cfg: AppConfig,
    smtc: SmtcController,
    lyrics: LyricController,
    active_lyric: Option<std::sync::Arc<LyricTrack>>,
    toast: ToastController,
    power: PowerMonitor,
    system_events: system_events::SystemMonitor,
    audio: AudioSpectrum,
    island: IslandWindow,
    settings: Option<SettingsWindow>,
    settings_splash_shown: bool,
    tray_menu: Option<TrayMenuWindow>,
    hotkeys: hotkey::GlobalHotkeyManager,
    _tray: TrayIcon,
    _zorder_guard: TopmostEventGuard,
    activate_msg: u32,
    taskbar_created_msg: u32,
    shellhook_msg: u32,
    release_cold_pages_at: Option<Instant>,
    last_memory_trim_at: Instant,
    was_expanded: bool,
    was_toast_active: bool,
}

impl AppState {
    fn schedule_memory_trim(&mut self, delay_secs: u64) {
        let target = Instant::now() + Duration::from_secs(delay_secs);
        self.release_cold_pages_at = Some(match self.release_cold_pages_at {
            Some(existing) if existing > target => existing,
            _ => target,
        });
    }

    fn maybe_trim_memory(&mut self, is_playing: bool) {
        let expanded = self.island.expanded;
        if self.was_expanded && !expanded {
            self.schedule_memory_trim(2);
        }
        self.was_expanded = expanded;

        let toast_active = self.island.has_active_toast();
        if self.was_toast_active && !toast_active {
            self.schedule_memory_trim(2);
        }
        self.was_toast_active = toast_active;

        let settings_busy = self
            .settings
            .as_ref()
            .is_some_and(|sw| !sw.is_idle_for_trim());
        if settings_busy
            || self.tray_menu.is_some()
            || expanded
            || self.island.is_busy_for_trim()
        {
            return;
        }

        let now = Instant::now();
        let since_last = now.saturating_duration_since(self.last_memory_trim_at);
        if since_last < Duration::from_secs(5) {
            return;
        }

        let scheduled_due = self
            .release_cold_pages_at
            .is_some_and(|deadline| now >= deadline);
        let periodic_interval = if is_playing {
            Duration::from_secs(15)
        } else {
            Duration::from_secs(20)
        };
        let periodic_due = since_last >= periodic_interval && {
            let (ws_mb, _) = crate::gfx::get_process_memory_mb();
            ws_mb > 7.5
        };

        if scheduled_due || periodic_due {
            self.release_cold_pages_at = None;
            self.last_memory_trim_at = now;
            self.island.release_cold_caches();
            self.gpu.trim_process_memory();
        }
    }
}

thread_local! {
    static APP: RefCell<Option<AppState>> = const { RefCell::new(None) };
}

fn main() {
    if alarm_audio::try_run_cli_helper() {
        return;
    }
    let Some(update_startup) = update::Startup::from_args() else {
        return;
    };
    if let Some(preview) = system_events::preview_args(std::env::args()) {
        system_events::send_preview(&preview);
        return;
    }
    if let Some(preview) = parse_preview_args(std::env::args()) {
        unsafe {
            if let Ok(existing_hwnd) = FindWindowW(w!("Wacisland_MainPill_Class"), None) {
                let mut _res: usize = 0;
                let _ = SendMessageTimeoutW(
                    existing_hwnd,
                    WM_APP_POWER_PREVIEW,
                    WPARAM(preview.kind.to_wparam()),
                    LPARAM(preview.percent as isize),
                    SMTO_ABORTIFHUNG | SMTO_NORMAL,
                    2000,
                    Some(&mut _res),
                );
            }
        }
        return;
    }
    logger::init();
    let started_at_sign_in = std::env::args_os().any(|arg| arg == "--autostart");

    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let _ = OleInitialize(None);
    }

    let activate_msg = unsafe { RegisterWindowMessageW(w!("Wacisland_Activate_Settings_v1")) };

    let _mutex = unsafe {
        let mut m = CreateMutexW(None, false, w!("Local\\Wacisland_SingleInstance_v1"));
        let last_err = GetLastError();
        let already_running =
            m.is_err() || last_err == ERROR_ALREADY_EXISTS || last_err == ERROR_ACCESS_DENIED;
        if already_running {
            if started_at_sign_in {
                OleUninitialize();
                return;
            }
            logger::info(
                "BOOT",
                &format!(
                    "Secondary instance detected (err={:?}); activating existing Wacisland",
                    last_err
                ),
            );
            let mut took_over = false;
            if let Ok(existing_hwnd) = FindWindowW(w!("Wacisland_MainPill_Class"), None) {
                let mut _res: usize = 0;
                let ok = SendMessageTimeoutW(
                    existing_hwnd,
                    activate_msg,
                    WPARAM(0),
                    LPARAM(0),
                    SMTO_ABORTIFHUNG | SMTO_NORMAL,
                    2000,
                    Some(&mut _res),
                );
                if ok.0 != 0 {
                    logger::info("BOOT", "Existing instance responded and activated Settings");
                    OleUninitialize();
                    return;
                }
                let mut pid: u32 = 0;
                GetWindowThreadProcessId(existing_hwnd, Some(&mut pid));
                if pid != 0 {
                    if let Ok(proc_h) = OpenProcess(
                        PROCESS_TERMINATE | PROCESS_SYNCHRONIZE,
                        false,
                        pid,
                    ) {
                        if TerminateProcess(proc_h, 1).is_ok() {
                            let _ = WaitForSingleObject(proc_h, 1500);
                            took_over = true;
                            logger::warn(
                                "BOOT",
                                &format!("Terminated unresponsive zombie PID={}; taking over", pid),
                            );
                        }
                        let _ = CloseHandle(proc_h);
                    }
                }
            }
            if !took_over {
                logger::info("BOOT", "Exiting secondary instance to guarantee single process");
                OleUninitialize();
                return;
            }
            if let Ok(h) = m {
                let _ = CloseHandle(h);
            }
            m = CreateMutexW(None, false, w!("Local\\Wacisland_SingleInstance_v1"));
        }
        m.ok()
    };

    if let Err(err) = run_app(activate_msg, &update_startup) {
        logger::error("BOOT", &format!("Fatal initialization error: {:?}", err));
        if update_startup.validating() {
            unsafe { OleUninitialize(); }
            return;
        }
        let msg = format!("{}\n{:?}", crate::i18n::tr("Wacisland 初始化失败："), err);
        let wmsg = windows::core::HSTRING::from(msg);
        unsafe {
            windows::Win32::UI::WindowsAndMessaging::MessageBoxW(
                None,
                &wmsg,
                w!("Wacisland"),
                windows::Win32::UI::WindowsAndMessaging::MB_ICONERROR,
            );
        }
    }

    alarm_audio::stop_alarm_sound();
    alarm_audio::cancel_audio_picker();
    logger::info("BOOT", "========== Wacisland clean shutdown ==========");
    unsafe {
        OleUninitialize();
    }
}

fn run_app(activate_msg: u32, update_startup: &update::Startup) -> windows::core::Result<()> {
    let cfg = AppConfig::load();
    crate::i18n::set_language(cfg.language);
    crate::gfx::set_ui_font(&cfg.ui_font_family, cfg.ui_font_size_px);
    let gpu = GpuContext::new()?;
    logger::info(
        "GFX",
        &format!(
            "GPU initialized: '{}' (hardware={})",
            gpu.gpu_name, gpu.is_hardware
        ),
    );
    let comp_host = CompositionHost::new()?;
    let smtc = SmtcController::start(cfg.smtc_auto_select, cfg.smtc_manual_source_ids.clone());
    let lyrics = LyricController::start();
    let toast = ToastController::start(cfg.toast_enabled);
    let power = PowerMonitor::new();
    let audio = AudioSpectrum::start();
    let island = IslandWindow::create(&gpu, &comp_host, &cfg, island_wndproc)?;
    unsafe {
        let _ = ChangeWindowMessageFilterEx(island.hwnd, activate_msg, MSGFLT_ALLOW, None);
        let _ = ChangeWindowMessageFilterEx(island.hwnd, WM_APP_POWER_PREVIEW, MSGFLT_ALLOW, None);
        let _ = ChangeWindowMessageFilterEx(island.hwnd, windows::Win32::UI::WindowsAndMessaging::WM_COPYDATA, MSGFLT_ALLOW, None);
    }
    let system_events = system_events::SystemMonitor::new(island.hwnd);
    smtc.set_notify_hwnd(island.hwnd);
    lyrics.set_notify_hwnd(island.hwnd);
    toast.set_notify_hwnd(island.hwnd);
    let mut hotkeys = hotkey::GlobalHotkeyManager::new(island.hwnd);
    hotkeys.sync(&cfg);
    let tray = TrayIcon::new(island.hwnd);
    let zorder_guard = TopmostEventGuard::install(island.hwnd);
    let taskbar_created_msg = unsafe { RegisterWindowMessageW(w!("TaskbarCreated")) };
    let shellhook_msg = unsafe { RegisterWindowMessageW(w!("SHELLHOOK")) };
    let _ = unsafe { RegisterShellHookWindow(island.hwnd) };

    let open_settings_on_start = std::env::args().any(|a| a == "--settings");

    let mut state = AppState {
        gpu,
        comp_host,
        cfg,
        smtc,
        lyrics,
        active_lyric: None,
        toast,
        power,
        system_events,
        audio,
        island,
        settings: None,
        settings_splash_shown: false,
        tray_menu: None,
        hotkeys,
        _tray: tray,
        _zorder_guard: zorder_guard,
        activate_msg,
        taskbar_created_msg,
        shellhook_msg,
        release_cold_pages_at: Some(Instant::now() + Duration::from_secs(5)),
        last_memory_trim_at: Instant::now() - Duration::from_secs(30),
        was_expanded: false,
        was_toast_active: false,
    };

    let snap = state.smtc.snapshot();
    state.lyrics.sync_media(&snap, &state.cfg);
    state.active_lyric = state.lyrics.current_track();
    render_island(
        &mut state.island,
        &state.gpu,
        &state.cfg,
        &snap,
        &state.audio,
        state.active_lyric.as_deref(),
    );

    if open_settings_on_start {
        open_or_focus_settings(&mut state);
    }

    let theme = state.cfg.theme_mode;
    let update_channel = state.cfg.update_channel;
    let startup_check = (state.cfg.auto_check_updates && !update_startup.recovered()).then(|| {
        state.settings.as_ref().map_or(HWND::default(), |settings| settings.hwnd)
    });
    APP.with(|cell| {
        *cell.borrow_mut() = Some(state);
    });
    update_startup.started(theme);
    if let Some(anchor) = startup_check {
        update::check(false, anchor, theme, update_channel);
    }

    unsafe {
        use windows::Win32::Foundation::CloseHandle;
        use windows::Win32::System::Threading::{
            CreateWaitableTimerExW, SetWaitableTimer, CREATE_WAITABLE_TIMER_HIGH_RESOLUTION,
            TIMER_ALL_ACCESS,
        };
        let high_res_timer = CreateWaitableTimerExW(
            None,
            None,
            CREATE_WAITABLE_TIMER_HIGH_RESOLUTION,
            TIMER_ALL_ACCESS.0,
        )
        .ok();
        let mut fast_flush_streak: u8 = 0;
        let mut msg = MSG::default();
        loop {
            let (continuous_uncapped, island_cont, settings_cont, needs_recovery) = APP.with(|cell| {
                if let Ok(opt) = cell.try_borrow() {
                    if let Some(app) = opt.as_ref() {
                        let rec = app.island.needs_gpu_recovery;
                        let ic = !rec
                            && !app.cfg.performance_mode
                            && app.island.needs_continuous_render();
                        let sc = !rec
                            && !app.cfg.performance_mode
                            && app
                                .settings
                                .as_ref()
                                .is_some_and(|sw| sw.needs_continuous_render());
                        return (ic || sc, ic, sc, rec);
                    }
                }
                (false, false, false, false)
            });

            if needs_recovery {
                fast_flush_streak = 0;
                APP.with(|cell| {
                    if let Ok(mut opt) = cell.try_borrow_mut() {
                        if let Some(app) = opt.as_mut() {
                            recover_gpu_pipeline(app);
                        }
                    }
                });
                std::thread::sleep(std::time::Duration::from_millis(250));
                continue;
            }

            if continuous_uncapped {
                let mut quit = false;
                while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                    if msg.message == WM_QUIT {
                        quit = true;
                        break;
                    }
                    if !update::translate_dialog_message(&msg) {
                        let _ = TranslateMessage(&msg);
                        DispatchMessageW(&msg);
                    }
                }
                if quit {
                    break;
                }

                let frame_t0 = std::time::Instant::now();
                let mut pacing = (true, 60u32, 60u32);
                APP.with(|cell| {
                    if let Ok(mut opt) = cell.try_borrow_mut() {
                        if let Some(app) = opt.as_mut() {
                            let snap = app.smtc.snapshot();
                            if island_cont {
                                render_island(
                                    &mut app.island,
                                    &app.gpu,
                                    &app.cfg,
                                    &snap,
                                    &app.audio,
                                    app.active_lyric.as_deref(),
                                );
                            }
                            if settings_cont {
                                if let Some(ref mut sw) = app.settings {
                                    sw.render(&app.gpu, &app.cfg, &snap, app.island.current_fps);
                                }
                            }
                            pacing = app.island.refresh_pacing_info();
                        }
                    }
                });

                let (target_is_primary, target_hz, primary_hz) = pacing;
                let target_frame_us = (1_000_000u128 / u128::from(target_hz.clamp(24, 540))).max(1000);
                if target_is_primary || target_hz <= primary_hz {
                    let flush_t0 = std::time::Instant::now();
                    let flush_ok = DwmFlush().is_ok();
                    let flush_us = flush_t0.elapsed().as_micros();
                    let elapsed_us = frame_t0.elapsed().as_micros();
                    if !flush_ok {
                        fast_flush_streak = 0;
                        let wait_ms = ((target_frame_us / 1000) as u32).clamp(2, 33);
                        let _ = MsgWaitForMultipleObjectsEx(
                            None,
                            wait_ms,
                            QS_ALLINPUT,
                            MWMO_INPUTAVAILABLE,
                        );
                    } else if !target_is_primary && elapsed_us + 500 < target_frame_us {
                        fast_flush_streak = 0;
                        let rem_us = (target_frame_us - elapsed_us) as i64;
                        if let Some(timer) = high_res_timer {
                            let due = -(rem_us * 10);
                            if SetWaitableTimer(timer, &due, 0, None, None, false).is_ok() {
                                let _ = MsgWaitForMultipleObjectsEx(
                                    Some(&[timer]),
                                    33,
                                    QS_ALLINPUT,
                                    MWMO_INPUTAVAILABLE,
                                );
                            }
                        } else {
                            let rem_ms = ((rem_us / 1000) as u32).clamp(1, 33);
                            let _ = MsgWaitForMultipleObjectsEx(
                                None,
                                rem_ms,
                                QS_ALLINPUT,
                                MWMO_INPUTAVAILABLE,
                            );
                        }
                    } else if flush_us < 250 {
                        fast_flush_streak = fast_flush_streak.saturating_add(1);
                        if fast_flush_streak >= 4 {
                            let rem_us = target_frame_us.saturating_sub(elapsed_us) as i64;
                            if rem_us > 250 {
                                if let Some(timer) = high_res_timer {
                                    let due = -(rem_us * 10);
                                    if SetWaitableTimer(timer, &due, 0, None, None, false).is_ok() {
                                        let _ = MsgWaitForMultipleObjectsEx(
                                            Some(&[timer]),
                                            16,
                                            QS_ALLINPUT,
                                            MWMO_INPUTAVAILABLE,
                                        );
                                    }
                                } else {
                                    let wait_ms = ((rem_us / 1000) as u32).clamp(1, 16);
                                    let _ = MsgWaitForMultipleObjectsEx(
                                        None,
                                        wait_ms,
                                        QS_ALLINPUT,
                                        MWMO_INPUTAVAILABLE,
                                    );
                                }
                            }
                        }
                    } else {
                        fast_flush_streak = 0;
                    }
                } else {
                    fast_flush_streak = 0;
                    let elapsed_us = frame_t0.elapsed().as_micros();
                    if elapsed_us + 200 < target_frame_us {
                        let rem_us = (target_frame_us - elapsed_us) as i64;
                        if let Some(timer) = high_res_timer {
                            let due = -(rem_us * 10);
                            if SetWaitableTimer(timer, &due, 0, None, None, false).is_ok() {
                                let _ = MsgWaitForMultipleObjectsEx(
                                    Some(&[timer]),
                                    33,
                                    QS_ALLINPUT,
                                    MWMO_INPUTAVAILABLE,
                                );
                            }
                        } else {
                            let rem_ms = ((rem_us / 1000) as u32).clamp(1, 33);
                            let _ = MsgWaitForMultipleObjectsEx(
                                None,
                                rem_ms,
                                QS_ALLINPUT,
                                MWMO_INPUTAVAILABLE,
                            );
                        }
                    }
                }
            } else {
                fast_flush_streak = 0;
                let res = GetMessageW(&mut msg, None, 0, 0);
                if !res.as_bool() || res.0 == -1 {
                    break;
                }
                if !update::translate_dialog_message(&msg) {
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            }
        }
        if let Some(timer) = high_res_timer {
            let _ = CloseHandle(timer);
        }
    }

    update::close();
    APP.with(|cell| {
        *cell.borrow_mut() = None;
    });
    Ok(())
}

fn render_island(
    island: &mut IslandWindow,
    gpu: &GpuContext,
    cfg: &AppConfig,
    snap: &crate::smtc::MediaSnapshot,
    audio: &AudioSpectrum,
    lyric_track: Option<&LyricTrack>,
) {
    island.tick_and_render(gpu, cfg, snap, audio.levels(), lyric_track);
    audio.set_active(island.wants_audio(cfg, snap));
}

fn recover_gpu_pipeline(app: &mut AppState) {
    logger::warn("GFX", "Attempting automatic GPU / SwapChain recovery after device loss...");
    app.tray_menu = None;
    app.settings = None;
    match GpuContext::new() {
        Ok(new_gpu) => {
            match IslandWindow::create(&new_gpu, &app.comp_host, &app.cfg, island_wndproc) {
                Ok(new_island) => {
                    app.smtc.set_notify_hwnd(new_island.hwnd);
                    app.lyrics.set_notify_hwnd(new_island.hwnd);
                    app.toast.set_notify_hwnd(new_island.hwnd);
                    app._tray = TrayIcon::new(new_island.hwnd);
                    app._zorder_guard.update_target(new_island.hwnd);
                    app.gpu = new_gpu;
                    app.island = new_island;
                    let snap = app.smtc.snapshot();
                    render_island(
                        &mut app.island,
                        &app.gpu,
                        &app.cfg,
                        &snap,
                        &app.audio,
                        app.active_lyric.as_deref(),
                    );
                    logger::info("GFX", "GPU / SwapChain recovery succeeded");
                }
                Err(err) => {
                    logger::error("GFX", &format!("GPU recovery IslandWindow::create failed: {:?}", err));
                }
            }
        }
        Err(err) => {
            logger::error("GFX", &format!("GPU recovery GpuContext::new failed: {:?}", err));
        }
    }
}

fn open_or_focus_settings(app: &mut AppState) {
    if let Some(ref mut sw) = app.settings {
        sw.focus();
        app.schedule_memory_trim(4);
        return;
    }
    let play_splash = !app.settings_splash_shown;
    match SettingsWindow::create(&app.gpu, &app.comp_host, &app.cfg, settings_wndproc, play_splash) {
        Ok(mut sw) => {
            app.settings_splash_shown = true;
            sw.set_hotkey_conflicts(app.hotkeys.conflict_visible, app.hotkeys.conflict_expand);
            logger::info("SETTINGS", "Settings window opened");
            let snap = app.smtc.snapshot();
            sw.render(&app.gpu, &app.cfg, &snap, app.island.current_fps);
            app.settings = Some(sw);
            app.schedule_memory_trim(4);
        }
        Err(err) => {
            logger::error("SETTINGS", &format!("Failed to open Settings: {:?}", err));
        }
    }
}

fn close_settings(app: &mut AppState) {
    if app.settings.take().is_some() {
        app.hotkeys.set_suspended(false, &app.cfg);
        app.island.release_hidden_surfaces_if_hidden();
        app.island.release_cold_caches();
        app.gpu.trim_process_memory();
        app.last_memory_trim_at = Instant::now();
        app.schedule_memory_trim(2);
        let (ws, priv_mb) = crate::gfx::get_process_memory_mb();
        logger::info(
            "SETTINGS",
            &format!(
                "Settings window destroyed & trimmed (WS={:.2} MB, PrivateCommit={:.2} MB)",
                ws, priv_mb
            ),
        );
    }
}

fn open_log_file() {
    let path = logger::log_path();
    let wide = windows::core::HSTRING::from(path.as_os_str());
    unsafe {
        ShellExecuteW(None, w!("open"), &wide, None, None, SW_SHOW);
    }
}

fn handle_island_event(
    app: &mut AppState,
    ev: IslandEvent,
    pending_menu: &mut Option<Option<(i32, i32)>>,
) {
    match ev {
        IslandEvent::None => {}
        IslandEvent::OpenSettings => open_or_focus_settings(app),
        IslandEvent::ShowContextMenu(x, y) => {
            *pending_menu = Some(Some((x, y)));
        }
        IslandEvent::MediaCmd(cmd) => {
            app.smtc.send(cmd);
        }
        IslandEvent::SelectSession(source_id) => {
            app.smtc.select_session(&source_id);
        }
        IslandEvent::SaveClipboardPinned(pinned) => {
            app.cfg.clipboard_pinned = pinned;
            app.cfg.save();
        }
        IslandEvent::ToggleCalendarDone { id, date_key } => {
            if let Some(item) = app.cfg.calendar_schedules.iter_mut().find(|s| s.id == id) {
                if let Some(pos) = item.done_dates.iter().position(|d| d == &date_key) {
                    item.done_dates.remove(pos);
                } else {
                    item.done_dates.push(date_key);
                    if item.done_dates.len() > 32 {
                        let drop_n = item.done_dates.len() - 32;
                        item.done_dates.drain(0..drop_n);
                    }
                }
                app.cfg.save();
                app.island.mark_dirty();
            }
        }
        IslandEvent::SaveClockAlarms(alarms) => {
            app.cfg.clock_alarms = alarms;
            app.cfg.save();
            app.island.mark_dirty();
        }
        IslandEvent::SaveClockWorldCities(cities) => {
            if !app.cfg.clock_default_city.is_empty()
                && !cities.iter().any(|c| c == &app.cfg.clock_default_city)
            {
                app.cfg.clock_default_city.clear();
            }
            app.cfg.clock_world_cities = cities;
            app.cfg.save();
            app.island.mark_dirty();
        }
        IslandEvent::SaveClockDefaultCity(city) => {
            app.cfg.clock_default_city = city;
            app.cfg.save();
            app.island.mark_dirty();
        }
        IslandEvent::SetAiExpandedStyle(style) => {
            app.cfg.ai_quota_expanded_style = style;
            app.cfg.save();
            app.island.mark_dirty();
        }
    }
}

fn present_system_notices(app: &mut AppState, mut notices: Vec<system_events::SystemNotice>) {
    if notices.is_empty() { return; }
    let mut notice = notices.remove(0);
    for next in notices { notice.text.push_str(" · "); notice.text.push_str(&next.text); notice.kind = next.kind; }
    present_system_notice(app, notice);
}

fn present_system_notice(app: &mut AppState, notice: system_events::SystemNotice) {
    logger::info("SYSTEM", &format!("{:?}: {} {}% muted={}", notice.kind, notice.text, notice.percent, notice.muted));
    app.island.show_system_notice(notice, &app.gpu);
    let snap = app.smtc.snapshot();
    render_island(&mut app.island, &app.gpu, &app.cfg, &snap, &app.audio, app.active_lyric.as_deref());
    app.schedule_memory_trim(5);
}

fn loword_i32(lp: LPARAM) -> i32 {
    (lp.0 & 0xFFFF) as i16 as i32
}

fn hiword_i32(lp: LPARAM) -> i32 {
    ((lp.0 >> 16) & 0xFFFF) as i16 as i32
}

unsafe extern "system" fn island_wndproc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == WM_MOUSEACTIVATE {
        return LRESULT(MA_NOACTIVATE as isize);
    }

    let mut handled = false;
    let mut custom_result: Option<LRESULT> = None;
    let mut pending_menu: Option<Option<(i32, i32)>> = None;
    let mut pending_drag_out: Option<(Vec<std::path::PathBuf>, bool)> = None;

    APP.with(|cell| {
        let Ok(mut opt) = cell.try_borrow_mut() else {
            return;
        };
        let Some(app) = opt.as_mut() else {
            return;
        };

        if msg == app.activate_msg && app.activate_msg != 0 {
            logger::info("BOOT", "Activated by secondary instance -> raising island & opening Settings");
            if app.cfg.hidden {
                app.cfg.hidden = false;
                app.cfg.save();
            }
            app.island.raise_topmost();
            app.island.mark_dirty();
            let snap = app.smtc.snapshot();
            render_island(
                &mut app.island,
                &app.gpu,
                &app.cfg,
                &snap,
                &app.audio,
                app.active_lyric.as_deref(),
            );
            open_or_focus_settings(app);
            handled = true;
            return;
        }

        if msg == app.shellhook_msg && app.shellhook_msg != 0 {
            if wparam.0 == 0x8006 {
                app.toast.on_shell_flash(HWND(lparam.0 as *mut _));
            }
            handled = true;
            return;
        }

        if msg == app.taskbar_created_msg && app.taskbar_created_msg != 0 {
            logger::info("SHELL", "Explorer TaskbarCreated received -> restoring tray icon & island topmost");
            app._tray.restore();
            let own_overlay = app.tray_menu.as_ref().map(|m| m.hwnd);
            app.island.ensure_topmost_if_needed(own_overlay);
            handled = true;
            return;
        }

        match msg {
            WM_APP_ZORDER_SYNC => {
                app.island.refresh_fullscreen_immediate(&app.cfg);
                let own_overlay = app.tray_menu.as_ref().map(|m| m.hwnd);
                app.island.ensure_topmost_if_needed(own_overlay);
                handled = true;
            }
            WM_APP_FILE_DROP => {
                app.island.on_file_drop_message(&app.cfg);
                let snap = app.smtc.snapshot();
                render_island(
                    &mut app.island,
                    &app.gpu,
                    &app.cfg,
                    &snap,
                    &app.audio,
                    app.active_lyric.as_deref(),
                );
                handled = true;
            }
            WM_WINDOWPOSCHANGING => {
                if lparam.0 != 0 {
                    let wp = &mut *(lparam.0 as *mut WINDOWPOS);
                    if (wp.flags & SWP_NOZORDER).0 == 0
                        && wp.hwndInsertAfter != HWND_TOPMOST
                        && app.island.is_visible
                        && app.tray_menu.is_none()
                        && !crate::desktop::fullscreen_on_island_monitor(hwnd)
                    {
                        wp.hwndInsertAfter = HWND_TOPMOST;
                    }
                }
            }
            WM_TIMER => {
                if wparam.0 == system_events::TIMER_INPUT_SETTLE {
                    let _ = windows::Win32::UI::WindowsAndMessaging::KillTimer(hwnd, system_events::TIMER_INPUT_SETTLE);
                    if let Some(notice) = app.system_events.input_changed() { present_system_notice(app, notice); }
                    handled = true;
                } else if wparam.0 == system_events::TIMER_PERIPHERAL_SETTLE {
                    let _ = windows::Win32::UI::WindowsAndMessaging::KillTimer(hwnd, system_events::TIMER_PERIPHERAL_SETTLE);
                    app.system_events.poll_peripherals_async();
                    handled = true;
                } else if wparam.0 == TIMER_CURSOR_POLL_ID {
                    app.island.refresh_fullscreen(&app.cfg);
                    let own_overlay = app.tray_menu.as_ref().map(|m| m.hwnd);
                    app.island.poll_topmost(own_overlay);
                    app.island.poll_cursor(&app.cfg);
                    let disable_ids = app.island.take_clock_disable_alarm_ids();
                    if !disable_ids.is_empty() {
                        let mut changed = false;
                        for a in &mut app.cfg.clock_alarms {
                            if disable_ids.contains(&a.id) && a.enabled {
                                a.enabled = false;
                                changed = true;
                            }
                        }
                        if changed {
                            app.cfg.save();
                            app.island.mark_dirty();
                        }
                    }
                    app.island.poll_liquid_glass(&app.gpu, &app.cfg);
                    let snap = app.smtc.snapshot();
                    app.maybe_trim_memory(snap.has_session && snap.is_playing);
                    if app.island.should_render_on_cursor_timer(&app.cfg) {
                        render_island(
                            &mut app.island,
                            &app.gpu,
                            &app.cfg,
                            &snap,
                            &app.audio,
                            app.active_lyric.as_deref(),
                        );
                    }
                    handled = true;
                } else if wparam.0 == TIMER_PERF_FRAME_ID {
                    let snap = app.smtc.snapshot();
                    render_island(
                        &mut app.island,
                        &app.gpu,
                        &app.cfg,
                        &snap,
                        &app.audio,
                        app.active_lyric.as_deref(),
                    );
                    handled = true;
                }
            }
            WM_APP_TOAST_RECEIVED => {
                if app.cfg.toast_enabled {
                    if let Some(notif) = app.toast.take_latest() {
                        crate::toast::play_toast_sound(
                            app.cfg.toast_sound,
                            app.cfg.toast_volume_percent,
                        );
                        app.island.show_toast(notif);
                        let snap = app.smtc.snapshot();
                        render_island(
                            &mut app.island,
                            &app.gpu,
                            &app.cfg,
                            &snap,
                            &app.audio,
                            app.active_lyric.as_deref(),
                        );
                        app.schedule_memory_trim(8);
                    }
                }
                handled = true;
            }
            WM_POWERBROADCAST => {
                if wparam.0 == PBT_APMPOWERSTATUSCHANGE {
                    if let Some(banner) = app.power.on_power_broadcast() {
                        app.island.show_power_banner(banner);
                        let snap = app.smtc.snapshot();
                        render_island(
                            &mut app.island,
                            &app.gpu,
                            &app.cfg,
                            &snap,
                            &app.audio,
                            app.active_lyric.as_deref(),
                        );
                    }
                } else if let Some(notice) = app.system_events.brightness_changed(wparam.0, lparam) {
                    present_system_notice(app, notice);
                }
            }
            WM_APP_POWER_PREVIEW => {
                if let Some(kind) = PowerBannerKind::from_wparam(wparam.0) {
                    let percent = (lparam.0 as usize).min(100) as u8;
                    app.island.show_power_banner(PowerBanner { kind, percent });
                    let snap = app.smtc.snapshot();
                    render_island(
                        &mut app.island,
                        &app.gpu,
                        &app.cfg,
                        &snap,
                        &app.audio,
                        app.active_lyric.as_deref(),
                    );
                }
                handled = true;
            }
            system_events::WM_VOLUME_NOTICE => {
                if let Some(notice) = app.system_events.volume_changed(wparam.0) { present_system_notice(app, notice); }
                handled = true;
            }
            system_events::WM_AUDIO_DEVICE => {
                app.system_events.rebind_audio();
                handled = true;
            }
            system_events::WM_NETWORK_NOTICE => {
                let notices = app.system_events.network_changed();
                present_system_notices(app, notices);
                handled = true;
            }
            system_events::WM_CAPSLOCK_NOTICE => {
                if let Some(notice) = app.system_events.capslock_changed() { present_system_notice(app, notice); }
                handled = true;
            }
            system_events::WM_PERIPHERAL_NOTICE => {
                let notices = app.system_events.peripheral_changed();
                present_system_notices(app, notices);
                handled = true;
            }
            windows::Win32::UI::WindowsAndMessaging::WM_DEVICECHANGE => {
                let notices = app.system_events.device_changed(wparam.0, lparam);
                present_system_notices(app, notices);
                app.system_events.schedule_peripheral_check();
                app.island.on_battery_device_change(&app.cfg);
            }
            windows::Win32::UI::WindowsAndMessaging::WM_COPYDATA => {
                if let Some(notice) = system_events::receive_preview(lparam) { present_system_notice(app, notice); }
                handled = true;
            }
            m if m == system_events::WM_INPUT_NOTICE || (m == app.system_events.shell_message && wparam.0 == 8) => {
                app.system_events.schedule_input_check();
                handled = true;
            }
            WM_APP_SMTC_UPDATED => {
                let snap = app.smtc.snapshot();
                app.lyrics.sync_media(&snap, &app.cfg);
                app.active_lyric = app.lyrics.current_track();
                app.island.mark_dirty();
                render_island(
                    &mut app.island,
                    &app.gpu,
                    &app.cfg,
                    &snap,
                    &app.audio,
                    app.active_lyric.as_deref(),
                );
                if let Some(ref mut sw) = app.settings {
                    if sw.needs_media_refresh() {
                        sw.render(&app.gpu, &app.cfg, &snap, app.island.current_fps);
                    }
                }
                app.schedule_memory_trim(6);
                handled = true;
            }
            WM_APP_LYRICS_UPDATED => {
                app.active_lyric = app.lyrics.current_track();
                let snap = app.smtc.snapshot();
                app.island.mark_dirty();
                render_island(
                    &mut app.island,
                    &app.gpu,
                    &app.cfg,
                    &snap,
                    &app.audio,
                    app.active_lyric.as_deref(),
                );
                app.schedule_memory_trim(3);
                handled = true;
            }
            WM_NCHITTEST => {
                let inside = app
                    .island
                    .point_inside_pill(loword_i32(lparam), hiword_i32(lparam));
                custom_result = Some(LRESULT(if inside {
                    HTCLIENT as isize
                } else {
                    HTTRANSPARENT as isize
                }));
                handled = true;
            }
            WM_MOUSEMOVE => {
                if let Some(paths) = app.island.on_mouse_move(loword_i32(lparam), hiword_i32(lparam)) {
                    pending_drag_out = Some((paths, app.cfg.file_relay_move_on_drag));
                }
                app.island.apply_cursor(&app.cfg);
                handled = true;
            }
            WM_SETCURSOR => {
                app.island.apply_cursor(&app.cfg);
                handled = true;
            }
            WM_SETTINGCHANGE => {
                crate::gfx::refresh_system_theme();
                app.island.refresh_system_animation();
                let snap = app.smtc.snapshot();
                render_island(
                    &mut app.island,
                    &app.gpu,
                    &app.cfg,
                    &snap,
                    &app.audio,
                    app.active_lyric.as_deref(),
                );
                if let Some(ref mut sw) = app.settings {
                    sw.render(&app.gpu, &app.cfg, &snap, app.island.current_fps);
                }
                handled = true;
            }
            WM_MOUSEWHEEL => {
                let delta = ((wparam.0 >> 16) as u16) as i16;
                app.island.on_mouse_wheel(delta);
                handled = true;
            }
            crate::clipboard::WM_CLIPBOARDUPDATE => {
                if app.island.on_clipboard_update(&app.cfg) {
                    let snap = app.smtc.snapshot();
                    render_island(
                        &mut app.island,
                        &app.gpu,
                        &app.cfg,
                        &snap,
                        &app.audio,
                        app.active_lyric.as_deref(),
                    );
                }
                handled = true;
            }
            WM_LBUTTONDOWN => {
                app.island.on_lbutton_down(loword_i32(lparam), hiword_i32(lparam));
                handled = true;
            }
            WM_LBUTTONUP => {
                let snap = app.smtc.snapshot();
                let ev = app.island.on_lbutton_up(
                    loword_i32(lparam),
                    hiword_i32(lparam),
                    &app.cfg,
                    &snap,
                );
                handle_island_event(app, ev, &mut pending_menu);
                handled = true;
            }
            WM_RBUTTONUP => {
                let ev = app.island.on_rbutton_up();
                handle_island_event(app, ev, &mut pending_menu);
                handled = true;
            }
            WM_DISPLAYCHANGE => {
                app.island.on_display_change(&app.gpu, &app.cfg);
                if let Some(ref mut sw) = app.settings {
                    sw.refresh_monitors();
                    sw.invalidate_gpus();
                    let snap = app.smtc.snapshot();
                    sw.render(&app.gpu, &app.cfg, &snap, app.island.current_fps);
                }
                handled = true;
            }
            WM_DPICHANGED => {
                app.island.apply_system_dpi(&app.gpu, &app.cfg, (wparam.0 & 0xFFFF) as u32);
                app.island.mark_dirty();
                handled = true;
            }
            WM_HOTKEY => {
                let id = wparam.0 as i32;
                let mut touched = false;
                if id == hotkey::HOTKEY_ID_TOGGLE_VISIBLE {
                    app.cfg.hidden = !app.cfg.hidden;
                    app.cfg.save();
                    logger::info(
                        "HOTKEY",
                        &format!("Toggle visible triggered -> hidden={}", app.cfg.hidden),
                    );
                    touched = true;
                } else if id == hotkey::HOTKEY_ID_TOGGLE_EXPAND {
                    if app.cfg.hidden {
                        app.cfg.hidden = false;
                        app.cfg.save();
                    }
                    app.island.toggle_expand_by_hotkey();
                    logger::info(
                        "HOTKEY",
                        &format!(
                            "Toggle expand triggered -> expanded={}",
                            app.island.is_expanded()
                        ),
                    );
                    touched = true;
                }
                if touched {
                    let snap = app.smtc.snapshot();
                    app.island.mark_dirty();
                    render_island(
                        &mut app.island,
                        &app.gpu,
                        &app.cfg,
                        &snap,
                        &app.audio,
                        app.active_lyric.as_deref(),
                    );
                    if let Some(ref mut sw) = app.settings {
                        sw.render(&app.gpu, &app.cfg, &snap, app.island.current_fps);
                    }
                }
                handled = true;
            }
            WM_APP_TRAY => {
                let ev = (lparam.0 & 0xFFFF) as u32;
                if ev == WM_LBUTTONUP || ev == WM_LBUTTONDBLCLK {
                    app.tray_menu = None;
                    open_or_focus_settings(app);
                } else if ev == WM_RBUTTONUP {
                    pending_menu = Some(None);
                }
                handled = true;
            }
            WM_COMMAND => {
                let cmd_id = wparam.0 & 0xFFFF;
                let mut cfg_dirty = false;
                match cmd_id {
                    MENU_OPEN_SETTINGS => open_or_focus_settings(app),
                    MENU_MAT_SOLID => {
                        app.cfg.material = GlassMaterial::Solid;
                        logger::info("CONFIG", "Material switched to Solid via menu");
                        cfg_dirty = true;
                    }
                    MENU_MAT_ACRYLIC => {
                        app.cfg.material = GlassMaterial::Acrylic;
                        logger::info("CONFIG", "Material switched to Acrylic via menu");
                        cfg_dirty = true;
                    }
                    MENU_MAT_LIQUID_GLASS => {
                        app.cfg.material = GlassMaterial::LiquidGlass;
                        logger::info("CONFIG", "Material switched to LiquidGlass via menu");
                        cfg_dirty = true;
                    }
                    MENU_TOGGLE_PERF => {
                        app.cfg.performance_mode = !app.cfg.performance_mode;
                        logger::info(
                            "CONFIG",
                            &format!("Performance mode -> {}", app.cfg.performance_mode),
                        );
                        cfg_dirty = true;
                    }
                    MENU_TOGGLE_PASSTHROUGH => {
                        app.cfg.mouse_passthrough = !app.cfg.mouse_passthrough;
                        logger::info(
                            "CONFIG",
                            &format!("Mouse passthrough -> {} via menu", app.cfg.mouse_passthrough),
                        );
                        cfg_dirty = true;
                    }
                    MENU_TOGGLE_HIDE => {
                        app.cfg.hidden = !app.cfg.hidden;
                        logger::info("CONFIG", &format!("Hidden -> {}", app.cfg.hidden));
                        cfg_dirty = true;
                    }
                    MENU_OPEN_LOG => open_log_file(),
                    MENU_EXIT => {
                        logger::info("APP", "Exit requested from menu");
                        PostQuitMessage(0);
                    }
                    _ => {}
                }
                if cfg_dirty {
                    app.cfg.save();
                    let snap = app.smtc.snapshot();
                    app.lyrics.sync_media(&snap, &app.cfg);
                    app.active_lyric = app.lyrics.current_track();
                    app.island.mark_dirty();
                    render_island(
                        &mut app.island,
                        &app.gpu,
                        &app.cfg,
                        &snap,
                        &app.audio,
                        app.active_lyric.as_deref(),
                    );
                    if let Some(ref mut sw) = app.settings {
                        sw.render(&app.gpu, &app.cfg, &snap, app.island.current_fps);
                    }
                }
                handled = true;
            }
            WM_CLOSE => {
                PostQuitMessage(0);
                handled = true;
            }
            _ => {}
        }
    });

    if let Some((paths, allow_move)) = pending_drag_out {
        let action = crate::drop::start_file_drag_out(&paths, allow_move)
            .unwrap_or(crate::drop::DropAction::None);
        APP.with(|cell| {
            if let Ok(mut opt) = cell.try_borrow_mut() {
                if let Some(app) = opt.as_mut() {
                    app.island.on_file_drag_out_finished(&paths, action);
                    let snap = app.smtc.snapshot();
                    render_island(
                        &mut app.island,
                        &app.gpu,
                        &app.cfg,
                        &snap,
                        &app.audio,
                        app.active_lyric.as_deref(),
                    );
                }
            }
        });
    }

    if let Some(anchor) = pending_menu {
        APP.with(|cell| {
            if let Ok(mut opt) = cell.try_borrow_mut() {
                if let Some(app) = opt.as_mut() {
                    app.tray_menu = None;
                    match TrayMenuWindow::create(
                        &app.gpu,
                        &app.comp_host,
                        app.island.hwnd,
                        &app.cfg,
                        anchor,
                        tray_menu_wndproc,
                    ) {
                        Ok(menu) => {
                            app.tray_menu = Some(menu);
                        }
                        Err(err) => {
                            logger::error("TRAY", &format!("Failed to open custom tray menu: {:?}", err));
                        }
                    }
                }
            }
        });
    }

    if let Some(res) = custom_result {
        res
    } else if handled {
        LRESULT(0)
    } else {
        DefWindowProcW(hwnd, msg, wparam, lparam)
    }
}

unsafe extern "system" fn tray_menu_wndproc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let mut handled = false;
    let mut should_close = false;

    APP.with(|cell| {
        let Ok(mut opt) = cell.try_borrow_mut() else {
            return;
        };
        let Some(app) = opt.as_mut() else {
            return;
        };
        let Some(ref mut menu) = app.tray_menu else {
            return;
        };
        if menu.hwnd != hwnd {
            return;
        }

        match msg {
            WM_MOUSEMOVE => {
                menu.on_mouse_move(loword_i32(lparam), hiword_i32(lparam));
                menu.apply_cursor();
                handled = true;
            }
            WM_SETCURSOR => {
                menu.apply_cursor();
                handled = true;
            }
            WM_LBUTTONUP => {
                let _ = menu.on_lbutton_up(loword_i32(lparam), hiword_i32(lparam));
                should_close = true;
                handled = true;
            }
            WM_ACTIVATE => {
                if (wparam.0 & 0xFFFF) == 0 {
                    should_close = true;
                }
                handled = true;
            }
            WM_KILLFOCUS => {
                should_close = true;
                handled = true;
            }
            WM_KEYDOWN => {
                if wparam.0 == 0x1B {
                    should_close = true;
                    handled = true;
                }
            }
            WM_CLOSE => {
                should_close = true;
                handled = true;
            }
            _ => {}
        }
    });

    if should_close {
        APP.with(|cell| {
            if let Ok(mut opt) = cell.try_borrow_mut() {
                if let Some(app) = opt.as_mut() {
                    if app.tray_menu.as_ref().is_some_and(|m| m.hwnd == hwnd) {
                        app.tray_menu = None;
                        app.schedule_memory_trim(3);
                    }
                }
            }
        });
        return LRESULT(0);
    }

    if handled {
        LRESULT(0)
    } else {
        DefWindowProcW(hwnd, msg, wparam, lparam)
    }
}

unsafe extern "system" fn settings_wndproc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let mut handled = false;
    let mut should_close = false;
    let mut update_check = None;

    APP.with(|cell| {
        let Ok(mut opt) = cell.try_borrow_mut() else {
            return;
        };
        let Some(app) = opt.as_mut() else {
            return;
        };
        let Some(ref mut sw) = app.settings else {
            return;
        };
        if sw.hwnd != hwnd {
            return;
        }

        match msg {
            WM_MOUSEMOVE => {
                sw.track_mouse_leave();
                let (act, needs_redraw) =
                    sw.on_mouse_move(loword_i32(lparam), hiword_i32(lparam), &mut app.cfg);
                sw.apply_cursor();
                if needs_redraw {
                    let snap = app.smtc.snapshot();
                    sw.render(&app.gpu, &app.cfg, &snap, app.island.current_fps);
                    if matches!(act, SettingsAction::ConfigChanged) {
                        app.lyrics.sync_media(&snap, &app.cfg);
                        app.active_lyric = app.lyrics.current_track();
                        app.island.mark_dirty();
                        render_island(
                            &mut app.island,
                            &app.gpu,
                            &app.cfg,
                            &snap,
                            &app.audio,
                            app.active_lyric.as_deref(),
                        );
                    }
                    app.schedule_memory_trim(4);
                }
                handled = true;
            }
            0x02A3 => {
                if sw.on_mouse_leave() {
                    let snap = app.smtc.snapshot();
                    sw.render(&app.gpu, &app.cfg, &snap, app.island.current_fps);
                }
                handled = true;
            }
            WM_SETCURSOR => {
                sw.apply_cursor();
                handled = true;
            }
            WM_LBUTTONDOWN => {
                let act = sw.on_lbutton_down(
                    loword_i32(lparam), hiword_i32(lparam), &mut app.cfg, app.island.hwnd,
                );
                match act {
                    SettingsAction::CloseRequested => {
                        should_close = true;
                    }
                    SettingsAction::CheckUpdates => {
                        update_check = Some((app.cfg.theme_mode, app.cfg.update_channel));
                    }
                    SettingsAction::ConfigChanged => {
                        crate::i18n::set_language(app.cfg.language);
                        crate::gfx::set_ui_font(&app.cfg.ui_font_family, app.cfg.ui_font_size_px);
                        app.toast.set_enabled(app.cfg.toast_enabled);
                        app.smtc.set_selection(
                            app.cfg.smtc_auto_select,
                            app.cfg.smtc_manual_source_ids.clone(),
                        );
                        app.hotkeys.set_suspended(sw.is_recording_hotkey(), &app.cfg);
                        app.hotkeys.sync(&app.cfg);
                        sw.set_hotkey_conflicts(
                            app.hotkeys.conflict_visible,
                            app.hotkeys.conflict_expand,
                        );
                        let snap = app.smtc.snapshot();
                        app.lyrics.sync_media(&snap, &app.cfg);
                        app.active_lyric = app.lyrics.current_track();
                        app.island.mark_dirty();
                        render_island(
                            &mut app.island,
                            &app.gpu,
                            &app.cfg,
                            &snap,
                            &app.audio,
                            app.active_lyric.as_deref(),
                        );
                        sw.render(&app.gpu, &app.cfg, &snap, app.island.current_fps);
                    }
                    SettingsAction::None => {
                        app.hotkeys.set_suspended(sw.is_recording_hotkey(), &app.cfg);
                        sw.set_hotkey_conflicts(
                            app.hotkeys.conflict_visible,
                            app.hotkeys.conflict_expand,
                        );
                        let snap = app.smtc.snapshot();
                        sw.render(&app.gpu, &app.cfg, &snap, app.island.current_fps);
                    }
                }
                if !should_close {
                    app.schedule_memory_trim(4);
                }
                handled = true;
            }
            WM_MOUSEWHEEL => {
                let delta = ((wparam.0 >> 16) & 0xFFFF) as i16;
                if sw.on_mouse_wheel(delta) {
                    let snap = app.smtc.snapshot();
                    sw.render(&app.gpu, &app.cfg, &snap, app.island.current_fps);
                    app.schedule_memory_trim(4);
                }
                handled = true;
            }
            WM_LBUTTONUP => {
                if sw.on_lbutton_up(&mut app.cfg) {
                    let snap = app.smtc.snapshot();
                    sw.render(&app.gpu, &app.cfg, &snap, app.island.current_fps);
                    app.schedule_memory_trim(4);
                }
                handled = true;
            }
            windows::Win32::UI::WindowsAndMessaging::WM_CAPTURECHANGED
            | windows::Win32::UI::WindowsAndMessaging::WM_CANCELMODE => {
                if sw.cancel_sidebar_drag(&app.cfg) {
                    let snap = app.smtc.snapshot();
                    sw.render(&app.gpu, &app.cfg, &snap, app.island.current_fps);
                    handled = true;
                }
            }
            WM_TIMER => {
                if wparam.0 == SETTINGS_SIDEBAR_TIMER_ID {
                    let snap = app.smtc.snapshot();
                    sw.render(&app.gpu, &app.cfg, &snap, app.island.current_fps);
                    handled = true;
                }
                if wparam.0 == SETTINGS_TELEMETRY_TIMER_ID {
                    let (city_ui, city_cfg) = sw.poll_city_search(&mut app.cfg);
                    if city_cfg {
                        crate::i18n::set_language(app.cfg.language);
                        crate::gfx::set_ui_font(&app.cfg.ui_font_family, app.cfg.ui_font_size_px);
                        app.toast.set_enabled(app.cfg.toast_enabled);
                        app.smtc.set_selection(
                            app.cfg.smtc_auto_select,
                            app.cfg.smtc_manual_source_ids.clone(),
                        );
                        app.hotkeys.set_suspended(sw.is_recording_hotkey(), &app.cfg);
                        app.hotkeys.sync(&app.cfg);
                        sw.set_hotkey_conflicts(
                            app.hotkeys.conflict_visible,
                            app.hotkeys.conflict_expand,
                        );
                        let snap = app.smtc.snapshot();
                        app.lyrics.sync_media(&snap, &app.cfg);
                        app.active_lyric = app.lyrics.current_track();
                        app.island.mark_dirty();
                        render_island(
                            &mut app.island,
                            &app.gpu,
                            &app.cfg,
                            &snap,
                            &app.audio,
                            app.active_lyric.as_deref(),
                        );
                    }
                    if city_ui || sw.should_render_telemetry(app.island.current_fps) {
                        let snap = app.smtc.snapshot();
                        sw.render(&app.gpu, &app.cfg, &snap, app.island.current_fps);
                        app.schedule_memory_trim(4);
                    }
                    handled = true;
                }
            }
            windows::Win32::UI::WindowsAndMessaging::WM_IME_STARTCOMPOSITION
            | windows::Win32::UI::WindowsAndMessaging::WM_IME_COMPOSITION => {
                sw.update_ime_position();
            }
            windows::Win32::UI::WindowsAndMessaging::WM_CHAR => {
                if let Some(ch) = char::from_u32(wparam.0 as u32) {
                    let (ui_changed, cfg_changed) = sw.on_char(ch, &mut app.cfg);
                    if cfg_changed {
                        let snap = app.smtc.snapshot();
                        app.island.mark_dirty();
                        render_island(
                            &mut app.island,
                            &app.gpu,
                            &app.cfg,
                            &snap,
                            &app.audio,
                            app.active_lyric.as_deref(),
                        );
                    }
                    if ui_changed {
                        let snap = app.smtc.snapshot();
                        sw.render(&app.gpu, &app.cfg, &snap, app.island.current_fps);
                    }
                    handled = ui_changed;
                }
            }
            WM_KEYDOWN | WM_SYSKEYDOWN => {
                use windows::Win32::UI::Input::KeyboardAndMouse::{
                    GetKeyState, VK_CONTROL, VK_LWIN, VK_MENU, VK_RWIN, VK_SHIFT,
                };
                let ctrl = (GetKeyState(VK_CONTROL.0 as i32) as u16 & 0x8000) != 0;
                let alt = (GetKeyState(VK_MENU.0 as i32) as u16 & 0x8000) != 0;
                let shift = (GetKeyState(VK_SHIFT.0 as i32) as u16 & 0x8000) != 0;
                let win = ((GetKeyState(VK_LWIN.0 as i32) as u16
                    | GetKeyState(VK_RWIN.0 as i32) as u16)
                    & 0x8000)
                    != 0;
                let was_recording = sw.is_recording_hotkey();
                let (ui_changed, cfg_changed) =
                    sw.on_keydown(wparam.0 as u32, ctrl, alt, shift, win, &mut app.cfg);
                if cfg_changed {
                    app.cfg.save();
                    app.hotkeys.set_suspended(sw.is_recording_hotkey(), &app.cfg);
                    app.hotkeys.sync(&app.cfg);
                    sw.set_hotkey_conflicts(
                        app.hotkeys.conflict_visible,
                        app.hotkeys.conflict_expand,
                    );
                    let snap = app.smtc.snapshot();
                    app.island.mark_dirty();
                    render_island(
                        &mut app.island,
                        &app.gpu,
                        &app.cfg,
                        &snap,
                        &app.audio,
                        app.active_lyric.as_deref(),
                    );
                } else if was_recording && !sw.is_recording_hotkey() {
                    app.hotkeys.set_suspended(false, &app.cfg);
                    sw.set_hotkey_conflicts(
                        app.hotkeys.conflict_visible,
                        app.hotkeys.conflict_expand,
                    );
                }
                if ui_changed {
                    let snap = app.smtc.snapshot();
                    sw.render(&app.gpu, &app.cfg, &snap, app.island.current_fps);
                }
                handled = ui_changed || was_recording;
            }
            WM_DPICHANGED => {
                let suggested = (lparam.0 as *const RECT).as_ref().copied();
                sw.resize_for_dpi(&app.gpu, (wparam.0 & 0xFFFF) as u32, suggested);
                let snap = app.smtc.snapshot();
                sw.render(&app.gpu, &app.cfg, &snap, app.island.current_fps);
                app.schedule_memory_trim(4);
                handled = true;
            }
            WM_CLOSE => {
                should_close = true;
                handled = true;
            }
            _ => {}
        }
    });

    if let Some((theme, channel)) = update_check {
        update::check(true, hwnd, theme, channel);
    }

    if should_close {
        APP.with(|cell| {
            if let Ok(mut opt) = cell.try_borrow_mut() {
                if let Some(app) = opt.as_mut() {
                    close_settings(app);
                }
            }
        });
        return LRESULT(0);
    }

    if handled {
        LRESULT(0)
    } else {
        DefWindowProcW(hwnd, msg, wparam, lparam)
    }
}
