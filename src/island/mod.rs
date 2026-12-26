pub(crate) mod bridge;
mod region;
pub mod renderer;
pub(crate) mod side;

use std::sync::Arc;
use std::time::{Duration, Instant};
use windows::core::{w, Result};
use windows::Win32::Foundation::{BOOL, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Direct2D::{ID2D1Bitmap1, ID2D1DeviceContext5, ID2D1Geometry};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_UNKNOWN;
use windows::Win32::Graphics::Dxgi::{
    IDXGISwapChain1, DXGI_ERROR_DEVICE_REMOVED, DXGI_ERROR_DEVICE_RESET, DXGI_PRESENT,
};
use windows::Win32::Graphics::Gdi::{CreateRectRgn, DeleteObject, SetWindowRgn};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::SystemInformation::GetLocalTime;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, ReleaseCapture, SetCapture, VK_LBUTTON, VK_RBUTTON,
};
use windows::Win32::UI::WindowsAndMessaging::{
    DestroyWindow, GetCursorPos, GetWindowLongW, GetWindowRect, LoadCursorW, RegisterClassExW,
    SetCursor, SetTimer, SetWindowLongW, SetWindowPos, ShowWindow, SystemParametersInfoW,
    GWL_EXSTYLE, HCURSOR, HWND_TOPMOST, IDC_ARROW, IDC_HAND, SPI_GETCLIENTAREAANIMATION,
    SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOCOPYBITS, SWP_NOMOVE, SWP_NOOWNERZORDER,
    SWP_NOREDRAW, SWP_NOSIZE,
    SWP_NOZORDER, SW_HIDE, SW_SHOWNOACTIVATE, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, WNDCLASSEXW,
    WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_NOREDIRECTIONBITMAP, WS_EX_TOOLWINDOW, WS_EX_TOPMOST,
    WS_EX_TRANSPARENT, WS_POPUP,
};

use crate::audio::SPECTRUM_BANDS;
use crate::display::{resolve_target_monitor, DisplayInfo};
use crate::config::{
    AppConfig, CollapseTrigger, ExpandTrigger, GlassMaterial, IdleContent, IslandPosition,
    LyricTransition,
};
use crate::gfx::backdrop::{CompositionHost, IslandCompositionSurface};
use crate::gfx::liquid_glass::{BackdropUpdate, LiquidGlassEngine, LiquidGlassStyle};
use crate::gfx::toast_comet::{ToastCometRenderer, COMET_OUTER_MARGIN_DIP};
use crate::weather_vfx::gpu::WeatherVfxEngine;
use crate::gfx::GpuContext;
use crate::island::renderer::{
    current_xiaoyu_subline, side_content_reserve, side_media_width, wave_transition_duration_secs,
    AttachedContent, AttachedSurface, HitTarget, IslandRenderer, LyricContent, LyricRenderState,
    Rect, CANVAS_H_DIP, LYRIC_COUNTDOWN_CONTENT_W, LYRIC_GAP_LEFT, LYRIC_GAP_RIGHT_PLAIN,
    LYRIC_GAP_RIGHT_VIZ, MAX_LYRIC_CANVAS_W_DIP, MIN_CANVAS_W_DIP,
};
use crate::logger;
use crate::lyrics::{track_key_matches, LyricDisplayCue, LyricTimeline, LyricTrack};
use crate::physics::{clamp01, Spring};
use crate::xiaoyu::{
    XiaoyuController, XIAOYU_COMPACT_H, XIAOYU_COMPACT_REST_W, XIAOYU_EXPANDED_H,
};
use crate::smtc::{MediaCommand, MediaSnapshot};
use crate::power::PowerBanner;
use crate::system_events::{Banner, SystemNotice};
use crate::toast::ToastNotification;
use bridge::{attached_final_x, place_attached, BridgeShape, ATTACH_GAP_DIP};
use region::PillRegion;
use side::{
    Side, SideShape, MINI_BLANK_EXPANDED_W, MINI_RADIUS, MINI_SIZE, SEAM_FILLET, SIDE_CANVAS_H,
    SIDE_CANVAS_W,
};

pub const TIMER_CURSOR_POLL_ID: usize = 2;
pub const TIMER_PERF_FRAME_ID: usize = 3;
pub(crate) const COMPACT_PILL_H: f32 = 28.0;
const LYRIC_TRANSITION_MIN_SECS: f32 = 0.44;
const CANVAS_SHRINK_COOLDOWN_SECS: u64 = 15;
const PASSTHROUGH_FADE_OUT_SECS: f32 = 0.16;
const PASSTHROUGH_FADE_IN_SECS: f32 = 0.22;

#[derive(Debug, Clone, PartialEq, Eq)]
enum LyricSlotOwned {
    Empty,
    Text(String),
    Countdown,
}

impl LyricSlotOwned {
    fn matches_cue(&self, cue: &LyricDisplayCue<'_>) -> bool {
        match (self, cue) {
            (Self::Text(current), LyricDisplayCue::Line { text: next, .. }) => current == next,
            (Self::Empty, LyricDisplayCue::None)
            | (Self::Countdown, LyricDisplayCue::Countdown { .. }) => true,
            _ => false,
        }
    }

    fn as_content(&self) -> LyricContent<'_> {
        match self {
            Self::Empty => LyricContent::Empty,
            Self::Text(s) => LyricContent::Text(s.as_str()),
            Self::Countdown => LyricContent::Countdown,
        }
    }

    fn is_empty(&self) -> bool {
        matches!(self, Self::Empty)
    }

    fn char_count(&self) -> usize {
        match self {
            Self::Empty => 0,
            Self::Text(s) => s.chars().count(),
            Self::Countdown => 3,
        }
    }
}

#[derive(Debug, Clone)]
pub enum IslandEvent {
    None,
    OpenSettings,
    ShowContextMenu(i32, i32),
    MediaCmd(MediaCommand),
    SelectSession(String),
    SaveClipboardPinned(Vec<String>),
    ToggleCalendarDone { id: u64, date_key: String },
    SaveClockAlarms(Vec<crate::clock::AlarmItem>),
    SaveClockWorldCities(Vec<String>),
    SaveClockDefaultCity(String),
    SetAiExpandedStyle(crate::ai_monitor::AiExpandedStyle),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum ExpandedPage {
    MediaSession(String),
    Idle,
    Widget(crate::widgets::WidgetKind),
}

pub(super) fn build_expanded_pages(
    cfg: &AppConfig,
    media: &MediaSnapshot,
    side_mode: bool,
    standalone_widgets: bool,
    current_target: crate::widgets::ExpandedTarget,
) -> Vec<ExpandedPage> {
    let mut pages = Vec::with_capacity(media.available_sessions.len().max(1) + crate::widgets::WidgetKind::COUNT);
    if media.has_session {
        if !media.available_sessions.is_empty() {
            for entry in &media.available_sessions {
                pages.push(ExpandedPage::MediaSession(entry.source_id.clone()));
            }
        } else {
            pages.push(ExpandedPage::MediaSession(media.app_id.clone()));
        }
    } else if !standalone_widgets || current_target == crate::widgets::ExpandedTarget::Base {
        pages.push(ExpandedPage::Idle);
    }

    if !side_mode {
        for kind in crate::widgets::visible_widgets(cfg).into_iter().flatten() {
            if cfg.can_page_widget(kind) {
                pages.push(ExpandedPage::Widget(kind));
            }
        }
    }

    if pages.is_empty() {
        pages.push(ExpandedPage::Idle);
    }
    pages
}

pub(super) fn current_expanded_page_index(
    pages: &[ExpandedPage],
    current_target: crate::widgets::ExpandedTarget,
    media: &MediaSnapshot,
) -> usize {
    match current_target {
        crate::widgets::ExpandedTarget::Widget(k) => pages
            .iter()
            .position(|p| *p == ExpandedPage::Widget(k))
            .unwrap_or(0),
        crate::widgets::ExpandedTarget::Base => {
            if media.has_session {
                pages
                    .iter()
                    .position(|p| match p {
                        ExpandedPage::MediaSession(id) => id.eq_ignore_ascii_case(&media.app_id),
                        _ => false,
                    })
                    .unwrap_or(0)
            } else {
                pages
                    .iter()
                    .position(|p| *p == ExpandedPage::Idle)
                    .unwrap_or(0)
            }
        }
    }
}

pub(super) fn expanded_page_nav(
    cfg: &AppConfig,
    media: &MediaSnapshot,
    side_mode: bool,
    standalone_widgets: bool,
    current_target: crate::widgets::ExpandedTarget,
) -> (bool, bool) {
    let pages = build_expanded_pages(cfg, media, side_mode, standalone_widgets, current_target);
    let total = pages.len();
    if total <= 1 {
        return (false, false);
    }
    let cur = current_expanded_page_index(&pages, current_target, media);
    if total == 2 {
        (cur > 0, cur == 0)
    } else {
        (true, true)
    }
}

pub(super) fn step_expanded_page(
    pages: &[ExpandedPage],
    cur_idx: usize,
    dir: i32,
) -> Option<&ExpandedPage> {
    let total = pages.len();
    if total <= 1 {
        return None;
    }
    if total == 2 {
        if dir < 0 && cur_idx > 0 {
            return Some(&pages[0]);
        }
        if dir > 0 && cur_idx == 0 {
            return Some(&pages[1]);
        }
        return None;
    }
    let step = if dir >= 0 { 1 } else { total - 1 };
    Some(&pages[(cur_idx + step) % total])
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PagePhase {
    Idle,
    WindUp,
    Exit,
    WaitSwap,
    Enter,
}

struct SessionPager {
    phase: PagePhase,
    dir: i32,
    elapsed: f32,
    outgoing: Option<Arc<MediaSnapshot>>,
    outgoing_target: Option<crate::widgets::ExpandedTarget>,
    pending_target: Option<crate::widgets::ExpandedTarget>,
    committed_target: Option<crate::widgets::ExpandedTarget>,
    wait_for_media_swap: bool,
    slide_spring: Spring,
    opacity: f32,
    blur_pulse: f32,
}

impl SessionPager {
    const WINDUP_SECS: f32 = 0.048;
    const WINDUP_PX: f32 = 3.2;
    const EXIT_SECS: f32 = 0.100;
    const EXIT_PX: f32 = 42.0;
    const MAX_WAIT_SWAP_SECS: f32 = 0.085;
    const ENTER_FADE_SECS: f32 = 0.085;

    fn new(stiffness: f32, bounce: f32) -> Self {
        Self {
            phase: PagePhase::Idle,
            dir: 0,
            elapsed: 0.0,
            outgoing: None,
            outgoing_target: None,
            pending_target: None,
            committed_target: None,
            wait_for_media_swap: true,
            slide_spring: Spring::new(0.0, stiffness, bounce * 0.7),
            opacity: 1.0,
            blur_pulse: 0.0,
        }
    }

    fn set_tuning(&mut self, stiffness: f32, bounce: f32) {
        self.slide_spring.set_tuning(stiffness, bounce * 0.7);
    }

    fn is_active(&self) -> bool {
        self.phase != PagePhase::Idle
    }

    #[cfg(test)]
    fn start(&mut self, dir: i32, current: &MediaSnapshot) {
        self.start_transition(
            dir,
            current,
            crate::widgets::ExpandedTarget::Base,
            crate::widgets::ExpandedTarget::Base,
            true,
        );
    }

    fn start_transition(
        &mut self,
        dir: i32,
        current: &MediaSnapshot,
        current_target: crate::widgets::ExpandedTarget,
        next_target: crate::widgets::ExpandedTarget,
        wait_for_media_swap: bool,
    ) {
        let norm_dir = if dir >= 0 { 1 } else { -1 };
        if self.outgoing.is_none() {
            self.outgoing = Some(Arc::new(current.clone()));
        }
        if self.outgoing_target.is_none() {
            self.outgoing_target = Some(current_target);
        }
        self.pending_target = Some(next_target);
        self.committed_target = None;
        self.wait_for_media_swap = wait_for_media_swap;
        self.phase = PagePhase::WindUp;
        self.dir = norm_dir;
        self.elapsed = 0.0;
        self.slide_spring.value = 0.0;
        self.slide_spring.velocity = 0.0;
        self.slide_spring.set_target(0.0);
        self.opacity = 1.0;
        self.blur_pulse = 0.0;
    }

    fn cancel(&mut self) {
        self.phase = PagePhase::Idle;
        self.dir = 0;
        self.elapsed = 0.0;
        self.outgoing = None;
        self.outgoing_target = None;
        self.pending_target = None;
        self.committed_target = None;
        self.wait_for_media_swap = true;
        self.slide_spring.value = 0.0;
        self.slide_spring.velocity = 0.0;
        self.slide_spring.set_target(0.0);
        self.opacity = 1.0;
        self.blur_pulse = 0.0;
    }

    fn take_committed_target(&mut self) -> Option<crate::widgets::ExpandedTarget> {
        self.committed_target.take()
    }

    fn displayed_target(
        &self,
        live_target: crate::widgets::ExpandedTarget,
    ) -> crate::widgets::ExpandedTarget {
        match self.phase {
            PagePhase::WindUp | PagePhase::Exit | PagePhase::WaitSwap => {
                self.outgoing_target.unwrap_or(live_target)
            }
            PagePhase::Idle | PagePhase::Enter => live_target,
        }
    }

    fn update(&mut self, dt: f32, live: &MediaSnapshot, allow_blur: bool) -> bool {
        if self.phase == PagePhase::Idle {
            return false;
        }
        let sign = self.dir as f32;
        match self.phase {
            PagePhase::Idle => return false,
            PagePhase::WindUp => {
                self.elapsed += dt;
                if self.elapsed < Self::WINDUP_SECS {
                    let u = (self.elapsed / Self::WINDUP_SECS).clamp(0.0, 1.0);
                    self.slide_spring.value = sign * Self::WINDUP_PX * (u * std::f32::consts::FRAC_PI_2).sin();
                    self.opacity = 1.0;
                    self.blur_pulse = 0.0;
                } else {
                    self.phase = PagePhase::Exit;
                    self.elapsed = 0.0;
                    self.slide_spring.value = sign * Self::WINDUP_PX;
                }
            }
            PagePhase::Exit => {
                self.elapsed += dt;
                let u = (self.elapsed / Self::EXIT_SECS).clamp(0.0, 1.0);
                let ease_in = u * u;
                self.slide_spring.value =
                    sign * (Self::WINDUP_PX + (-Self::EXIT_PX - Self::WINDUP_PX) * ease_in);
                self.opacity = (1.0 - u).clamp(0.0, 1.0);
                self.blur_pulse = if allow_blur { u } else { 0.0 };
                if self.elapsed >= Self::EXIT_SECS {
                    self.opacity = 0.0;
                    self.phase = PagePhase::WaitSwap;
                    self.elapsed = 0.0;
                }
            }
            PagePhase::WaitSwap => {
                self.opacity = 0.0;
                self.blur_pulse = if allow_blur { 1.0 } else { 0.0 };
                let swapped = !self.wait_for_media_swap
                    || self
                        .outgoing
                        .as_ref()
                        .is_none_or(|old| !live.app_id.eq_ignore_ascii_case(&old.app_id));
                self.elapsed += dt;
                if swapped || self.elapsed >= Self::MAX_WAIT_SWAP_SECS {
                    self.committed_target = self.pending_target.take();
                    self.outgoing = None;
                    self.outgoing_target = None;
                    self.phase = PagePhase::Enter;
                    self.elapsed = 0.0;
                    self.slide_spring.value = sign * Self::EXIT_PX;
                    self.slide_spring.velocity = -sign * 150.0;
                    self.slide_spring.set_target(0.0);
                }
            }
            PagePhase::Enter => {
                self.elapsed += dt;
                let spring_active = self.slide_spring.update(dt, 0.08);
                let fade_u = (self.elapsed / Self::ENTER_FADE_SECS).clamp(0.0, 1.0);
                self.opacity = fade_u * (2.0 - fade_u); // smooth ease-out fade in
                self.blur_pulse = if allow_blur {
                    (self.blur_pulse - dt * 4.5).max(0.0)
                } else {
                    0.0
                };
                if !spring_active && fade_u >= 1.0 && self.blur_pulse <= 0.001 {
                    self.cancel();
                    return false;
                }
            }
        }
        true
    }

    fn outgoing_clone(&self) -> Option<Arc<MediaSnapshot>> {
        match self.phase {
            PagePhase::WindUp | PagePhase::Exit | PagePhase::WaitSwap => self.outgoing.clone(),
            PagePhase::Idle | PagePhase::Enter => None,
        }
    }

    #[cfg(test)]
    fn displayed_media<'a>(&'a self, live: &'a MediaSnapshot) -> &'a MediaSnapshot {
        match self.phase {
            PagePhase::WindUp | PagePhase::Exit | PagePhase::WaitSwap => {
                self.outgoing.as_deref().unwrap_or(live)
            }
            PagePhase::Idle | PagePhase::Enter => live,
        }
    }
}

pub struct IslandWindow {
    pub hwnd: HWND,
    system_dpi: f32,
    dpi: f32,
    canvas_w_dip: f32,
    canvas_h_dip: f32,
    active_monitor: DisplayInfo,
    primary_refresh_hz: u32,
    monitor_fallback_active: bool,
    last_target_monitor_id: String,
    monitor_w_px: i32,
    max_bitmap_px: u32,
    cursor_arrow: HCURSOR,
    cursor_hand: HCURSOR,
    swap_chain: IDXGISwapChain1,
    dc: ID2D1DeviceContext5,
    target_bitmap: ID2D1Bitmap1,
    composition: IslandCompositionSurface,
    renderer: IslandRenderer,
    font_gen: u32,
    liquid_glass: LiquidGlassEngine,
    liquid_glass_tick_cache: Option<(Instant, RECT, Rect, f32, f32)>,
    toast_comet: ToastCometRenderer,
    weather_vfx: WeatherVfxEngine,
    capture_excluded: bool,

    width_spring: Spring,
    width_approaching_from_above: bool,
    height_spring: Spring,
    radius_spring: Spring,
    morph_spring: Spring,
    pager: SessionPager,
    cover_transition: f32,
    track_blur_pulse: f32,
    last_track_revision: Option<u64>,
    motion_enabled: bool,

    pub expanded: bool,
    pub is_visible: bool,
    fullscreen_blocked: bool,
    fullscreen_last_checked: Option<Instant>,
    game_mode_active: bool,
    game_mode_detector: crate::desktop::GameModeDetector,
    topmost_last_checked: Option<Instant>,
    passthrough_ex_style_active: bool,
    passthrough_hovered: bool,
    passthrough_fade: f32,
    passthrough_target: f32,
    hover_target: HitTarget,
    pressed_target: HitTarget,
    pointer_inside_pill: bool,
    hover_enter_at: Option<Instant>,
    hover_leave_at: Option<Instant>,
    expand_hover_bridge: Option<RECT>,
    collapse_cursor_anchor: Option<(i32, i32)>,
    last_cursor_screen: Option<(i32, i32)>,
    outside_mouse_down: bool,
    last_idle_clock_stamp: u32,
    dragging_seek: bool,
    seek_preview: Option<f32>,
    last_region: Option<PillRegion>,
    region_buffer: Vec<RECT>,
    side_outline: Option<(SideShape, ID2D1Geometry)>,
    bridge_outline: Option<(BridgeShape, ID2D1Geometry)>,
    aux_progress: Spring,
    aux_width: Spring,
    aux_height: Spring,
    aux_radius: Spring,
    aux_anchor_dx: Spring,
    aux_anchor_w: f32,
    base_anchor_dx: Option<f32>,
    closing_toast: Option<ToastNotification>,
    closing_banner: Option<Banner>,
    closing_expanded: bool,
    attached_switch_fade: f32,
    anim_rgn_bounds: Option<RECT>,
    anim_capture_bounds: Option<Rect>,
    last_capture_bounds: Option<Rect>,
    toast_hover_paused_rem: Option<Duration>,
    hover_switch_target: Option<(crate::widgets::ExpandedTarget, Instant)>,
    pending_hover_switch: Option<(crate::widgets::ExpandedTarget, Option<f32>)>,
    last_standalone_widgets: bool,

    last_frame_at: Instant,
    trim_after: Option<Instant>,
    frame_timer_ms: u32,
    dirty: bool,
    created_at: Instant,
    fps_window_start: Instant,
    fps_frames: u32,
    fps_logged: bool,
    pub current_fps: f32,
    pub needs_gpu_recovery: bool,
    last_position: IslandPosition,
    active_toast: Option<ToastNotification>,
    toast_started_at: Option<Instant>,
    toast_expires_at: Option<Instant>,
    active_banner: Option<Banner>,
    banner_width:f32,
    banner_min_width:f32,
    pending_banner_min_width:f32,
    pending_banner: Option<Banner>,
    banner_phase: u8,
    banner_phase_at: Instant,
    banner_opacity: f32,
    banner_fade_from: f32,
    banner_expires_at: Option<Instant>,

    lyric_timeline: LyricTimeline,
    lyric_track_rev: u64,
    lyric_track_key: String,
    lyric_current: LyricSlotOwned,
    lyric_outgoing: LyricSlotOwned,
    lyric_secondary: Option<String>,
    lyric_outgoing_secondary: Option<String>,
    side_lyric_scroll_since: Option<Instant>,
    lyric_slide_spring: Spring,
    lyric_elapsed: f32,
    lyric_transition_min_secs: f32,
    lyric_transitioning: bool,
    lyric_countdown_remaining: f32,
    lyric_karaoke_scan: Option<(usize, usize, f32)>,
    canvas_shrink_eligible_at: Option<Instant>,
    last_screen_pill: Option<(f32, f32, f32, f32)>,
    last_flicker_log_at: Option<Instant>,
    xiaoyu: XiaoyuController,
    widget_monitor: crate::widgets::WidgetMonitor,
    widget_anim: crate::widgets::WidgetAnimator,
    clipboard_store: crate::clipboard::ClipboardStore,
    clipboard_resync_at: Option<Instant>,
    clipboard_filter: crate::clipboard::ClipboardFilter,
    clipboard_cat_pos: Spring,
    clipboard_cat_alpha: Spring,
    clipboard_scroll: usize,
    battery_scroll: usize,
    calendar_view_mode: crate::calendar::CalendarViewMode,
    calendar_view_ym: (i32, u8),
    calendar_selected_ymd: (i32, u8, u8),
    calendar_scroll: usize,
    clock_tab: crate::clock::ClockTab,
    clock_scroll: usize,
    clock_city_picker: bool,
    clock_alarm_editor: Option<crate::widgets::ClockAlarmEditor>,
    clipboard_was_expanded: bool,
    clipboard_was_enabled: bool,
    expanded_target: crate::widgets::ExpandedTarget,
    pending_expand_target: crate::widgets::ExpandedTarget,
    drop_target: Option<crate::drop::DropTargetGuard>,
    drop_queue: crate::drop::DropQueue,
    drop_router: crate::drop::DropRouter,
    file_relay_store: crate::file_relay::FileRelayStore,
    file_relay_scroll: usize,
    file_relay_drag_press: Option<(i32, i32, Vec<std::path::PathBuf>)>,
    file_relay_was_expanded: bool,
}

impl IslandWindow {
    pub fn create(
        gpu: &GpuContext,
        comp_host: &CompositionHost,
        cfg: &AppConfig,
        wndproc: unsafe extern "system" fn(HWND, u32, WPARAM, LPARAM) -> LRESULT,
    ) -> Result<Self> {
        unsafe {
            let hinst = GetModuleHandleW(None)?;
            let class_name = w!("Wacisland_MainPill_Class");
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

            let resolved = resolve_target_monitor(&cfg.target_monitor_id);
            let monitor = resolved.active;
            let (canvas_w_dip, canvas_h_dip) = canvas_dimensions(cfg.island_position);
            let mut ex_style =
                WS_EX_NOREDIRECTIONBITMAP | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE;
            if cfg.mouse_passthrough {
                ex_style |= WS_EX_LAYERED | WS_EX_TRANSPARENT;
            }

            let (hwnd, window_band) = crate::desktop::create_island_window_with_band(
                ex_style,
                class_name,
                w!("Wacisland"),
                WS_POPUP,
                monitor.screen.left,
                monitor.screen.top,
                canvas_w_dip as i32,
                canvas_h_dip as i32,
                hinst.into(),
            )?;

            let system_dpi = if monitor.hmon_raw != 0 {
                monitor.dpi.max(96.0)
            } else {
                (GetDpiForWindow(hwnd) as f32).max(96.0)
            };
            let dpi = effective_dpi(system_dpi, cfg);
            let scale = dpi / 96.0;
            let w_px = (canvas_w_dip * scale).round() as i32;
            let h_px = (canvas_h_dip * scale).round() as i32;
            let (win_x, win_y) = monitor.anchor(cfg.island_position, w_px, h_px);

            SetWindowPos(
                hwnd,
                HWND_TOPMOST,
                win_x,
                win_y,
                w_px,
                h_px,
                SWP_NOACTIVATE | SWP_NOCOPYBITS | SWP_NOOWNERZORDER,
            )?;

            let (init_w, init_h, init_r) = idle_pill_dimensions(cfg);
            let swap_chain = gpu.create_composition_swap_chain(w_px as u32, h_px as u32)?;
            let dc = gpu.create_device_context(dpi)?;
            let max_bitmap_px = dc.GetMaximumBitmapSize();
            let target_bitmap = gpu.bind_swap_chain_target(&dc, &swap_chain, dpi)?;
            let composition = IslandCompositionSurface::new(
                comp_host,
                hwnd,
                &swap_chain,
                w_px as f32,
                h_px as f32,
            )?;
            let renderer = IslandRenderer::new(gpu, &dc, dpi)?;
            let initial = place_pill(
                cfg,
                (w_px as f32 / scale, h_px as f32 / scale),
                init_w,
                init_h,
            );
            let side = Side::from_position(cfg.island_position);
            let edge_padding = if side.is_some() { 0.0 } else { region_padding(&composition, cfg.material) };
            let region = pixel_region(
                initial,
                init_r,
                scale,
                edge_padding,
                side,
            );
            let mut region_buffer = Vec::new();
            let last_region = apply_window_region(
                hwnd,
                region,
                &mut region_buffer,
                composition.uses_active_hwnd_acrylic(cfg.material),
            )
            .then_some(region);

            let want_capture_exclude =
                cfg.hide_from_capture || cfg.material == GlassMaterial::LiquidGlass;
            let mut capture_excluded = false;
            if want_capture_exclude {
                match crate::desktop::exclude_from_capture(hwnd, true) {
                    Ok(()) => capture_excluded = true,
                    Err(err) => {
                        logger::warn("CAPTURE", &format!("Could not apply capture exclusion: {err}"));
                    }
                }
            }

            SetTimer(hwnd, TIMER_CURSOR_POLL_ID, 20, None);

            let (drop_target, drop_queue) = match crate::drop::DropTargetGuard::register(hwnd) {
                Ok((guard, queue)) => {
                    logger::info("DROP", "Island OLE IDropTarget registered");
                    (Some(guard), queue)
                }
                Err(err) => {
                    logger::warn("DROP", &format!("Could not register OLE IDropTarget: {err}"));
                    (None, crate::drop::DropQueue::default())
                }
            };

            logger::info(
                "ISLAND",
                &format!(
                    "Main island window created: {}x{}px @ {:.0} DPI (sys={:.0}, auto_scale={}, display='{}' {}Hz, fallback={}, band={} [{}])",
                    w_px,
                    h_px,
                    dpi,
                    system_dpi,
                    cfg.auto_scale,
                    monitor.label,
                    monitor.refresh_hz,
                    resolved.fell_back_to_primary,
                    window_band,
                    crate::desktop::window_band_name(window_band)
                ),
            );

            let k = cfg.spring_stiffness;
            let bounce = cfg.spring_bounce as f32 / 100.0;
            let now = Instant::now();
            let seed = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos() as u64)
                .unwrap_or(0x5EED_CAFE_u64);
            let mut xiaoyu = XiaoyuController::new(seed);
            if cfg.shows_xiaoyu() {
                xiaoyu.start_enter(XIAOYU_COMPACT_REST_W);
            }
            let mut widget_monitor = crate::widgets::WidgetMonitor::new(&gpu.dxgi_factory);
            let mut clipboard_store = crate::clipboard::ClipboardStore::new(&cfg.clipboard_pinned);
            clipboard_store.sync_listener(hwnd, cfg.clipboard_widget_enabled);
            widget_monitor.set_clipboard_snapshot(clipboard_store.snapshot().clone());

            Ok(Self {
                hwnd,
                system_dpi,
                dpi,
                canvas_w_dip,
                canvas_h_dip,
                monitor_w_px: monitor.width(),
                active_monitor: monitor,
                primary_refresh_hz: resolved.primary_refresh_hz,
                monitor_fallback_active: resolved.fell_back_to_primary,
                last_target_monitor_id: cfg.target_monitor_id.clone(),
                max_bitmap_px,
                cursor_arrow,
                cursor_hand,
                swap_chain,
                dc,
                target_bitmap,
                composition,
                renderer,
                font_gen: crate::gfx::ui_font_generation(),
                liquid_glass: LiquidGlassEngine::new(),
                liquid_glass_tick_cache: None,
                toast_comet: ToastCometRenderer::new(),
                weather_vfx: WeatherVfxEngine::new(),
                capture_excluded,
                width_spring: Spring::new(init_w, k, bounce),
                width_approaching_from_above: false,
                height_spring: Spring::new(init_h, k, bounce),
                radius_spring: Spring::new(init_r, k, bounce),
                morph_spring: Spring::new(0.0, k * 1.05, 0.0),
                pager: SessionPager::new(k, bounce),
                cover_transition: 0.0,
                track_blur_pulse: 0.0,
                last_track_revision: None,
                motion_enabled: system_animation_enabled(),
                expanded: false,
                is_visible: false,
                fullscreen_blocked: false,
                fullscreen_last_checked: None,
                game_mode_active: false,
                game_mode_detector: crate::desktop::GameModeDetector::default(),
                topmost_last_checked: None,
                passthrough_ex_style_active: cfg.mouse_passthrough,
                passthrough_hovered: false,
                passthrough_fade: 1.0,
                passthrough_target: 1.0,
                hover_target: HitTarget::None,
                pressed_target: HitTarget::None,
                pointer_inside_pill: false,
                hover_enter_at: None,
                hover_leave_at: None,
                expand_hover_bridge: None,
                collapse_cursor_anchor: None,
                last_cursor_screen: None,
                outside_mouse_down: false,
                last_idle_clock_stamp: current_clock_stamp(false),
                dragging_seek: false,
                seek_preview: None,
                last_region,
                region_buffer,
                side_outline: None,
                bridge_outline: None,
                aux_progress: Spring::new(0.0, 300.0, 0.20),
                aux_width: Spring::new(260.0, attached_retarget_tuning(k, bounce).0, attached_retarget_tuning(k, bounce).1),
                aux_height: Spring::new(54.0, attached_retarget_tuning(k, bounce).0, attached_retarget_tuning(k, bounce).1),
                aux_radius: Spring::new(27.0, attached_retarget_tuning(k, bounce).0, attached_retarget_tuning(k, bounce).1),
                aux_anchor_dx: Spring::new(0.0, attached_retarget_tuning(k, bounce).0, attached_retarget_tuning(k, bounce).1),
                aux_anchor_w: 260.0,
                base_anchor_dx: None,
                closing_toast: None,
                closing_banner: None,
                closing_expanded: false,
                attached_switch_fade: 1.0,
                anim_rgn_bounds: None,
                anim_capture_bounds: None,
                last_capture_bounds: None,
                toast_hover_paused_rem: None,
                hover_switch_target: None,
                pending_hover_switch: None,
                last_standalone_widgets: false,
                last_frame_at: now,
                trim_after: None,
                frame_timer_ms: 0,
                dirty: true,
                created_at: now,
                fps_window_start: now,
                fps_frames: 0,
                fps_logged: false,
                current_fps: 0.0,
                needs_gpu_recovery: false,
                last_position: cfg.island_position,
                active_toast: None,
                toast_started_at: None,
                toast_expires_at: None,
                active_banner: None,
                banner_width:0.0,
                banner_min_width:0.0,
                pending_banner_min_width:0.0,
                pending_banner:None,
                banner_phase:0,
                banner_phase_at:Instant::now(),
                banner_opacity:1.0,
                banner_fade_from:1.0,
                banner_expires_at: None,
                lyric_timeline: LyricTimeline::new(),
                lyric_track_rev: 0,
                lyric_track_key: String::new(),
                lyric_current: LyricSlotOwned::Empty,
                lyric_outgoing: LyricSlotOwned::Empty,
                lyric_secondary: None,
                lyric_outgoing_secondary: None,
                side_lyric_scroll_since: None,
                lyric_slide_spring: Spring::new(1.0, 210.0, 0.0),
                lyric_elapsed: 1.0,
                lyric_transition_min_secs: LYRIC_TRANSITION_MIN_SECS,
                lyric_transitioning: false,
                lyric_countdown_remaining: 0.0,
                lyric_karaoke_scan: None,
                canvas_shrink_eligible_at: None,
                last_screen_pill: None,
                last_flicker_log_at: None,
                xiaoyu,
                widget_monitor,
                widget_anim: crate::widgets::WidgetAnimator::new(cfg, k, bounce),
                clipboard_store,
                clipboard_resync_at: None,
                clipboard_filter: crate::clipboard::ClipboardFilter::All,
                clipboard_cat_pos: Spring::new(0.0, 340.0, 0.08),
                clipboard_cat_alpha: Spring::new(0.0, 320.0, 0.0),
                clipboard_scroll: 0,
                battery_scroll: 0,
                calendar_view_mode: crate::calendar::CalendarViewMode::Day,
                calendar_view_ym: {
                    let (y, m, _, _) = crate::calendar::local_now();
                    (y, m)
                },
                calendar_selected_ymd: {
                    let (y, m, d, _) = crate::calendar::local_now();
                    (y, m, d)
                },
                calendar_scroll: 0,
                clock_tab: crate::clock::ClockTab::WorldClock,
                clock_scroll: 0,
                clock_city_picker: false,
                clock_alarm_editor: None,
                clipboard_was_expanded: false,
                clipboard_was_enabled: cfg.clipboard_widget_enabled,
                expanded_target: crate::widgets::ExpandedTarget::Base,
                pending_expand_target: crate::widgets::ExpandedTarget::Base,
                drop_target,
                drop_queue,
                drop_router: crate::drop::DropRouter::default(),
                file_relay_store: crate::file_relay::FileRelayStore::default(),
                file_relay_scroll: 0,
                file_relay_drag_press: None,
                file_relay_was_expanded: false,
            })
        }
    }

    pub fn refresh_system_animation(&mut self) {
        self.motion_enabled = system_animation_enabled();
        self.dirty = true;
    }

    pub fn show_toast(&mut self, notif: ToastNotification) {
        if self.dragging_seek {
            unsafe {
                let _ = ReleaseCapture();
            }
            self.dragging_seek = false;
        }
        self.seek_preview = None;
        self.pressed_target = HitTarget::None;
        self.file_relay_drag_press = None;
        let now = Instant::now();
        self.active_toast = Some(notif);
        self.clear_closing_attached();
        self.toast_hover_paused_rem = None;
        self.toast_started_at = Some(now);
        self.toast_expires_at = Some(now + Duration::from_secs(5));
        if self.last_position.is_side() {
            self.expanded = false;
            self.expand_hover_bridge = None;
        }
        self.dirty = true;
    }

    fn dispatch_due_calendar_reminders(&mut self, cfg: &AppConfig) {
        if !cfg.calendar_widget_enabled {
            return;
        }
        let reminders = self.widget_monitor.take_calendar_reminders();
        if let Some((title, time_label)) = reminders.into_iter().next() {
            if cfg.toast_enabled {
                crate::toast::play_toast_sound(cfg.toast_sound, cfg.toast_volume_percent);
            }
            let id = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos() as u64)
                .unwrap_or(1);
            self.show_toast(ToastNotification {
                id,
                aumid: String::new(),
                launch: String::new(),
                activation_type: String::new(),
                app_name: "日历日程".to_string(),
                title,
                body: format!("日程时间已到（{}）", time_label),
                time_label,
                avatar: None,
                avatar_circle: false,
                app_icon: None,
            });
        }
    }

    fn dispatch_due_clock_alerts(&mut self, cfg: &AppConfig) {
        if !cfg.clock_widget_enabled {
            return;
        }
        if self.widget_monitor.take_clock_chime() && cfg.clock_alarm_sound {
            let snd = if cfg.toast_sound == crate::config::ToastSound::Mute {
                crate::config::ToastSound::Crisp
            } else {
                cfg.toast_sound
            };
            let vol = cfg.toast_volume_percent.max(55);
            crate::toast::play_toast_sound(snd, vol);
        }
        if let Some((title, detail)) = self.widget_monitor.take_clock_toast() {
            let id = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos() as u64)
                .unwrap_or(2);
            let ck = &self.widget_monitor.snapshot().clock;
            self.show_toast(ToastNotification {
                id,
                aumid: String::new(),
                launch: String::new(),
                activation_type: String::new(),
                app_name: "时钟计时".to_string(),
                title,
                body: detail,
                time_label: format!("{:02}:{:02}", ck.local_hour, ck.local_minute),
                avatar: None,
                avatar_circle: false,
                app_icon: None,
            });
            self.dirty = true;
        }
    }

    pub fn take_clock_disable_alarm_ids(&mut self) -> Vec<u64> {
        self.widget_monitor.take_clock_disable_alarm_ids()
    }

    pub fn show_power_banner(&mut self, banner: PowerBanner) {
        self.show_banner(Banner::Power(banner),228.0);
    }

    pub fn show_system_notice(&mut self, notice: SystemNotice, gpu: &GpuContext) {
        let minimum=self.renderer.system_notice_min_width(gpu,&notice);
        self.show_banner(Banner::System(notice),minimum);
    }

    fn show_banner(&mut self, banner: Banner, minimum:f32) {
        if self.dragging_seek {
            unsafe { let _ = ReleaseCapture(); }
            self.dragging_seek = false;
            self.seek_preview = None;
        }
        self.hover_target = HitTarget::None;
        self.pressed_target = HitTarget::None;
        self.hover_enter_at = None;
        self.hover_leave_at = None;
        if !self.last_position.is_side() {
            // 非侧边模式改为下方附着悬挂，主横幅与已展开状态均不强行破坏，播完自动恢复。
            self.banner_min_width = minimum;
            self.banner_expires_at = Some(Instant::now() + Duration::from_millis(banner.duration_ms()));
            self.active_banner = Some(banner);
            self.clear_closing_attached();
            self.pending_banner = None;
            self.banner_phase = 0;
            self.banner_opacity = 1.0;
            self.dirty = true;
            return;
        }
        if self.active_banner.is_none() { self.banner_width=self.width_spring.value; }
        let volume_update = matches!((&self.active_banner, &banner),
            (Some(Banner::System(old)), Banner::System(new)) if matches!(old.kind, crate::system_events::NoticeKind::Volume | crate::system_events::NoticeKind::Brightness) && new.kind == old.kind);
        if volume_update && self.banner_phase != 1 {
            self.banner_expires_at=Some(Instant::now()+Duration::from_millis(banner.duration_ms()));
            self.banner_min_width=minimum;
            self.active_banner=Some(banner);
        } else {
            self.pending_banner_min_width=minimum;
            self.pending_banner=Some(banner);
            self.banner_expires_at=None;
            if self.banner_phase != 1 {
                self.banner_fade_from=self.banner_opacity;
                self.banner_phase=if self.is_visible { 1 } else { 2 };
                self.banner_phase_at=Instant::now();
                if !self.is_visible {
                    self.banner_min_width=self.pending_banner_min_width;
                    self.active_banner=self.pending_banner.take();
                    self.banner_expires_at=self.active_banner.as_ref().map(|b| Instant::now()+Duration::from_millis(b.duration_ms()));
                    self.banner_opacity=0.0;
                }
            }
        }
        self.expanded = false;
        self.expand_hover_bridge = None;
        self.dirty = true;
    }

    pub fn has_active_toast(&self) -> bool {
        self.active_toast.is_some()
    }

    fn has_live_attached(&self) -> bool {
        !self.last_position.is_side()
            && (self.active_toast.is_some() || self.active_banner.is_some() || self.expanded)
    }

    fn clear_closing_attached(&mut self) {
        self.closing_toast = None;
        self.closing_banner = None;
        self.closing_expanded = false;
    }

    pub fn dismiss_toast(&mut self) -> Option<ToastNotification> {
        let taken = self.active_toast.take();
        if let Some(ref notif) = taken {
            if !self.last_position.is_side()
                && self.aux_progress.value > 0.04
                && !self.has_live_attached()
            {
                self.clear_closing_attached();
                self.closing_toast = Some(notif.clone());
            } else {
                self.clear_closing_attached();
                if !self.last_position.is_side() && self.expanded && !self.has_attached_alert() {
                    self.attached_switch_fade = 0.0;
                }
            }
            self.toast_hover_paused_rem = None;
            self.toast_started_at = None;
            self.toast_expires_at = None;
            self.dirty = true;
        }
        taken
    }

    fn dismiss_attached_banner(&mut self) {
        if let Some(banner) = self.active_banner.take() {
            if !self.last_position.is_side()
                && self.aux_progress.value > 0.04
                && !self.has_live_attached()
            {
                self.clear_closing_attached();
                self.closing_banner = Some(banner);
            } else {
                self.clear_closing_attached();
                if !self.last_position.is_side() && self.expanded && !self.has_attached_alert() {
                    self.attached_switch_fade = 0.0;
                }
            }
            self.banner_expires_at = None;
            self.dirty = true;
        }
    }

    fn has_attached_surface(&self) -> bool {
        self.has_live_attached()
            || (!self.last_position.is_side() && self.aux_progress.value > 0.008)
    }

    fn has_attached_alert(&self) -> bool {
        !self.last_position.is_side()
            && (self.active_toast.is_some() || self.active_banner.is_some())
    }

    fn switch_attached_expanded_target(
        &mut self,
        next: crate::widgets::ExpandedTarget,
        cfg: &AppConfig,
        media: &MediaSnapshot,
    ) {
        if let Some(pending) = self.pager.pending_target.take() {
            let was_base = self.expanded_target == crate::widgets::ExpandedTarget::Base;
            let now_base = pending == crate::widgets::ExpandedTarget::Base;
            self.expanded_target = pending;
            if self.expanded && was_base != now_base {
                self.xiaoyu.on_expanded_changed(now_base);
            }
        }
        if self.expanded_target == next {
            return;
        }
        let side_mode = cfg.island_position.is_side();
        if !side_mode {
            // 桌面附着展开态下跨组件切换：取消旧式蓄力空白翻页，当帧即切换目标并由弹簧平滑滑移交接。
            self.pager.cancel();
            let was_base = self.expanded_target == crate::widgets::ExpandedTarget::Base;
            let now_base = next == crate::widgets::ExpandedTarget::Base;
            self.expanded_target = next;
            if self.expanded && was_base != now_base {
                self.xiaoyu.on_expanded_changed(now_base);
            }
            if self.expanded && !self.has_attached_alert() && self.motion_enabled {
                self.attached_switch_fade = 0.0;
            } else {
                self.attached_switch_fade = 1.0;
            }
            self.dirty = true;
            return;
        }
        let widgets_visible = !side_mode && crate::widgets::has_any_visible_widget(cfg);
        let standalone_widgets = widgets_visible
            && !media.has_session
            && !self.xiaoyu.is_visible()
            && cfg.idle_content == IdleContent::Blank;
        let pages = build_expanded_pages(cfg, media, side_mode, standalone_widgets, self.expanded_target);
        let cur_idx = current_expanded_page_index(&pages, self.expanded_target, media);
        let next_idx = current_expanded_page_index(&pages, next, media);
        let dir = if next_idx >= cur_idx { 1 } else { -1 };
        self.pager.start_transition(dir, media, self.expanded_target, next, false);
        self.dirty = true;
    }

    pub fn on_clipboard_update(&mut self, cfg: &AppConfig) -> bool {
        if !cfg.clipboard_widget_enabled {
            return false;
        }
        self.clipboard_resync_at = Some(Instant::now() + Duration::from_millis(350));
        if self
            .clipboard_store
            .on_clipboard_update(cfg.clipboard_max_items as usize)
        {
            self.widget_monitor
                .set_clipboard_snapshot(self.clipboard_store.snapshot().clone());
            self.dirty = true;
            true
        } else {
            false
        }
    }

    pub fn on_battery_device_change(&mut self, cfg: &AppConfig) {
        if cfg.battery_widget_enabled {
            self.widget_monitor.trigger_battery_refresh();
            self.dirty = true;
        }
    }

    #[allow(dead_code)]
    pub fn register_drop_handler(&mut self, handler: Box<dyn crate::drop::DropHandler>) {
        self.drop_router.register(handler);
    }

    #[allow(dead_code)]
    pub fn is_drag_hovering(&self) -> bool {
        self.drop_router.is_hovering()
    }

    pub fn on_file_drop_message(&mut self, cfg: &AppConfig) {
        let was_hovering = self.drop_router.is_hovering();
        let unhandled = self.drop_router.dispatch(&self.drop_queue);
        let now_hovering = self.drop_router.is_hovering();
        if self.file_relay_store.set_drag_hovering(now_hovering) {
            self.widget_monitor
                .set_file_relay_snapshot(self.file_relay_store.snapshot());
            self.dirty = true;
        }
        if now_hovering && !was_hovering && cfg.file_relay_widget_enabled && !cfg.island_position.is_side() {
            self.focus_attached_file_relay();
        }
        let mut dropped_any = false;
        for payload in unhandled {
            if cfg.file_relay_widget_enabled {
                let added = self.file_relay_store.add_paths(&payload.paths);
                if added > 0 || !self.file_relay_store.is_empty() {
                    dropped_any = true;
                }
                logger::info(
                    "DROP",
                    &format!(
                        "FileRelay staged {} new path(s) (total={})",
                        added,
                        self.file_relay_store.len()
                    ),
                );
            } else {
                logger::info(
                    "DROP",
                    &format!(
                        "Dropped {} path(s) onto island (FileRelay disabled)",
                        payload.paths.len()
                    ),
                );
            }
        }
        if dropped_any {
            self.file_relay_scroll = 0;
            self.widget_monitor
                .set_file_relay_snapshot(self.file_relay_store.snapshot());
            if !cfg.island_position.is_side() {
                self.focus_attached_file_relay();
            }
            self.dirty = true;
        } else if now_hovering != was_hovering {
            self.dirty = true;
        }
    }

    fn focus_attached_file_relay(&mut self) {
        let target = crate::widgets::ExpandedTarget::Widget(crate::widgets::WidgetKind::FileRelay);
        let _ = self.dismiss_toast();
        self.dismiss_attached_banner();
        self.base_anchor_dx = None;
        self.pager.cancel();
        if self.expanded && self.expanded_target != target {
            if self.expanded_target == crate::widgets::ExpandedTarget::Base {
                self.xiaoyu.on_expanded_changed(false);
            }
            self.attached_switch_fade = 0.0;
        }
        self.expanded_target = target;
        self.set_expanded(true);
        self.dirty = true;
    }

    pub fn on_file_drag_out_finished(
        &mut self,
        paths: &[std::path::PathBuf],
        action: crate::drop::DropAction,
    ) {
        self.file_relay_drag_press = None;
        self.pressed_target = HitTarget::None;
        let mut changed = false;
        if action == crate::drop::DropAction::Move {
            if self.file_relay_store.remove_paths(paths) > 0 {
                changed = true;
            }
        }
        if self.file_relay_store.prune_missing() {
            changed = true;
        }
        if changed {
            let rows = (self.file_relay_store.len() + 3) / 4;
            let max_scroll = rows.saturating_sub(2);
            self.file_relay_scroll = self.file_relay_scroll.min(max_scroll);
            if self.file_relay_store.is_empty() {
                self.renderer.release_file_relay_icons();
            }
            self.widget_monitor
                .set_file_relay_snapshot(self.file_relay_store.snapshot());
            self.dirty = true;
        }
    }

    fn is_file_relay_sticky_expanded(&self, cfg: &AppConfig) -> bool {
        self.expanded
            && cfg.file_relay_widget_enabled
            && !cfg.island_position.is_side()
            && self.expanded_target
                == crate::widgets::ExpandedTarget::Widget(crate::widgets::WidgetKind::FileRelay)
            && (!self.file_relay_store.is_empty() || self.drop_router.is_hovering())
    }

    pub fn on_mouse_wheel(&mut self, delta: i16) {
        if self.expanded
            && self.expanded_target
                == crate::widgets::ExpandedTarget::Widget(crate::widgets::WidgetKind::FileRelay)
        {
            let max_s = self.renderer.layout.file_relay_layout.max_scroll;
            let next = if delta < 0 {
                (self.file_relay_scroll + 1).min(max_s)
            } else {
                self.file_relay_scroll.saturating_sub(1)
            };
            if next != self.file_relay_scroll {
                self.file_relay_scroll = next;
                self.dirty = true;
            }
            return;
        }
        if self.expanded
            && self.expanded_target
                == crate::widgets::ExpandedTarget::Widget(crate::widgets::WidgetKind::Clipboard)
        {
            let max_s = self.renderer.layout.clipboard_layout.max_scroll;
            let next = if delta < 0 {
                (self.clipboard_scroll + 1).min(max_s)
            } else {
                self.clipboard_scroll.saturating_sub(1)
            };
            if next != self.clipboard_scroll {
                self.clipboard_scroll = next;
                self.dirty = true;
            }
        } else if self.expanded
            && self.expanded_target
                == crate::widgets::ExpandedTarget::Widget(crate::widgets::WidgetKind::Battery)
        {
            let max_s = self.renderer.battery_max_scroll();
            let cur = self.battery_scroll.min(max_s);
            let next = if delta < 0 {
                (cur + 1).min(max_s)
            } else {
                cur.saturating_sub(1)
            };
            if next != self.battery_scroll {
                self.battery_scroll = next;
                self.dirty = true;
            }
        } else if self.expanded
            && self.expanded_target
                == crate::widgets::ExpandedTarget::Widget(crate::widgets::WidgetKind::Calendar)
        {
            let max_s = self.renderer.layout.calendar_layout.max_scroll;
            let step = if max_s > 16 { 3 } else { 1 };
            let next = if delta < 0 {
                (self.calendar_scroll + step).min(max_s)
            } else {
                self.calendar_scroll.saturating_sub(step)
            };
            if next != self.calendar_scroll {
                self.calendar_scroll = next;
                self.dirty = true;
            }
        } else if self.expanded
            && self.expanded_target
                == crate::widgets::ExpandedTarget::Widget(crate::widgets::WidgetKind::Clock)
        {
            let mut cursor_dip = None;
            let mut pt = POINT::default();
            let mut wr = RECT::default();
            unsafe {
                if GetCursorPos(&mut pt).is_ok() && GetWindowRect(self.hwnd, &mut wr).is_ok() {
                    let s = self.dpi / 96.0;
                    cursor_dip = Some(((pt.x - wr.left) as f32 / s, (pt.y - wr.top) as f32 / s));
                }
            }
            let dir: i64 = if delta > 0 { 1 } else { -1 };
            let mut handled = false;
            if let Some((cx, cy)) = cursor_dip {
                if self.clock_tab == crate::clock::ClockTab::Alarm {
                    if let Some(ed) = &mut self.clock_alarm_editor {
                        if self.renderer.layout.clock_layout.editor_hour_rect.contains(cx, cy) {
                            ed.hour = ((i32::from(ed.hour) + dir as i32).rem_euclid(24)) as u8;
                            self.dirty = true;
                            handled = true;
                        } else if self.renderer.layout.clock_layout.editor_min_rect.contains(cx, cy) {
                            ed.minute = ((i32::from(ed.minute) + dir as i32).rem_euclid(60)) as u8;
                            self.dirty = true;
                            handled = true;
                        }
                    }
                } else if self.clock_tab == crate::clock::ClockTab::Timer
                    && self.renderer.layout.clock_layout.timer_ring_rect.contains(cx, cy)
                    && self.widget_monitor.snapshot().clock.timer_mode == crate::clock::TimerMode::Countdown
                {
                    self.widget_monitor.clock_service_mut().adjust_countdown_seconds(dir * 60);
                    self.dirty = true;
                    handled = true;
                }
            }
            if !handled {
                let max_s = self.renderer.layout.clock_layout.max_scroll;
                let next = if delta < 0 {
                    (self.clock_scroll + 1).min(max_s)
                } else {
                    self.clock_scroll.saturating_sub(1)
                };
                if next != self.clock_scroll {
                    self.clock_scroll = next;
                    self.dirty = true;
                }
            }
        } else if self.expanded
            && self.expanded_target
                == crate::widgets::ExpandedTarget::Widget(crate::widgets::WidgetKind::AiQuota)
        {
            let step = if delta < 0 { 1 } else { -1 };
            let _ = self.widget_monitor.ai_service_mut().scroll_list(step);
            self.widget_monitor.sync_ai_snapshot_now();
            self.dirty = true;
        }
    }

    pub fn mark_dirty(&mut self) {
        self.dirty = true;
    }

    fn current_pill_screen_rect(&self) -> Option<RECT> {
        let mut wr = RECT::default();
        unsafe {
            GetWindowRect(self.hwnd, &mut wr).ok()?;
        }
        let scale = self.dpi / 96.0;
        let p = self.renderer.layout.outline_bounds();
        if p.w <= 1.0 || p.h <= 1.0 {
            return None;
        }
        Some(RECT {
            left: wr.left + (p.x * scale).round() as i32,
            top: wr.top + (p.y * scale).round() as i32,
            right: wr.left + ((p.x + p.w) * scale).round() as i32,
            bottom: wr.top + ((p.y + p.h) * scale).round() as i32,
        })
    }

    fn active_expanded_widget(&self) -> Option<crate::widgets::WidgetKind> {
        if self.expanded {
            match self.expanded_target {
                crate::widgets::ExpandedTarget::Widget(k) => Some(k),
                crate::widgets::ExpandedTarget::Base => None,
            }
        } else {
            None
        }
    }

    pub fn set_expanded(&mut self, exp: bool) {
        self.set_expanded_with_reason(exp, "");
    }

    pub fn set_expanded_with_reason(&mut self, exp: bool, reason: &str) {
        if self.expanded != exp {
            self.expanded = exp;
            if !exp || self.expanded_target == crate::widgets::ExpandedTarget::Base {
                self.xiaoyu.on_expanded_changed(exp);
            }
            self.hover_enter_at = None;
            self.hover_leave_at = None;
            self.hover_switch_target = None;
            self.pending_hover_switch = None;
            if exp {
                self.clear_closing_attached();
                if !self.last_position.is_side() {
                    let _ = self.dismiss_toast();
                    self.dismiss_attached_banner();
                }
                self.expand_hover_bridge = self.current_pill_screen_rect();
                self.collapse_cursor_anchor = None;
            } else {
                if !self.last_position.is_side()
                    && self.aux_progress.value > 0.04
                    && !self.has_live_attached()
                {
                    self.clear_closing_attached();
                    self.closing_expanded = true;
                } else {
                    self.closing_expanded = false;
                }
                self.expand_hover_bridge = None;
                let mut pt = POINT::default();
                if unsafe { GetCursorPos(&mut pt).is_ok() } {
                    self.collapse_cursor_anchor = Some((pt.x, pt.y));
                }
            }
            self.dirty = true;
            if reason.is_empty() {
                logger::info(
                    "ISLAND",
                    &format!(
                        "{} ({:?})",
                        if exp { "Expanded" } else { "Collapsed" },
                        self.expanded_target
                    ),
                );
            } else {
                logger::info(
                    "ISLAND",
                    &format!(
                        "{} ({:?}) [reason={}]",
                        if exp { "Expanded" } else { "Collapsed" },
                        self.expanded_target,
                        reason
                    ),
                );
            }
        }
    }

    fn effective_mouse_passthrough(&self, cfg: &AppConfig) -> bool { cfg.mouse_passthrough || self.game_mode_active }
    pub fn refresh_fullscreen_immediate(&mut self, cfg: &AppConfig) { self.fullscreen_last_checked = None; self.refresh_fullscreen(cfg); }

    fn reset_pointer_interaction(&mut self) {
        if self.dragging_seek {
            unsafe { let _ = ReleaseCapture(); }
            self.dragging_seek = false;
        }
        self.seek_preview = None;
        self.hover_target = HitTarget::None;
        self.pressed_target = HitTarget::None;
        self.pointer_inside_pill = false;
        self.hover_enter_at = None;
        self.hover_leave_at = None;
        self.expand_hover_bridge = None;
        self.collapse_cursor_anchor = None;
        self.set_expanded(false);
    }

    pub fn refresh_fullscreen(&mut self, cfg: &AppConfig) {
        use crate::config::FullscreenBehavior as FB;
        let now = Instant::now();
        let (blocked, game_active) = if cfg.fullscreen_behavior == FB::Off {
            self.fullscreen_last_checked = None; self.game_mode_detector.clear_cache(); (false, false)
        } else if self.fullscreen_last_checked.is_none_or(|last| now - last >= Duration::from_millis(200)) {
            self.fullscreen_last_checked = Some(now);
            match cfg.fullscreen_behavior {
                FB::HideAll => { self.game_mode_detector.clear_cache(); (crate::desktop::fullscreen_on_island_monitor(self.hwnd), false) }
                FB::GameMode => (false, self.game_mode_detector.is_game_active(self.hwnd, &cfg.game_mode_processes)),
                FB::Off => (false, false),
            }
        } else { return; };
        if blocked != self.fullscreen_blocked { self.fullscreen_blocked = blocked; self.dirty = true; }
        if game_active != self.game_mode_active {
            self.game_mode_active = game_active;
            if game_active {
                self.reset_pointer_interaction();
            }
            let (exe, reason) = self.game_mode_detector.last_match();
            logger::info("ISLAND", &if game_active { format!("Game mode passthrough activated (exe={exe}, reason={reason})") } else { "Game mode passthrough deactivated".into() });
            self.dirty = true;
        }
        self.sync_mouse_passthrough_style(self.effective_mouse_passthrough(cfg));
    }

    pub fn wants_audio(&self, cfg: &AppConfig, media: &MediaSnapshot) -> bool {
        self.is_visible && media.has_session && media.is_playing && cfg.show_visualizer
    }

    pub fn release_hidden_surfaces_if_hidden(&mut self) {
        if !self.is_visible {
            self.renderer.release_hidden_surfaces();
            self.liquid_glass.release_resources();
            self.toast_comet.release_swap_chain_target();
            self.weather_vfx.release_resources();
        }
    }

    fn sync_capture_exclusion(&mut self, cfg: &AppConfig) {
        let want = self.is_visible
            && (cfg.hide_from_capture || cfg.material == GlassMaterial::LiquidGlass);
        if want != self.capture_excluded {
            match crate::desktop::exclude_from_capture(self.hwnd, want) {
                Ok(()) => {
                    self.capture_excluded = want;
                    if want && cfg.material == GlassMaterial::LiquidGlass {
                        self.liquid_glass.invalidate_backdrop();
                        self.dirty = true;
                    }
                }
                Err(err) => {
                    logger::warn("CAPTURE", &format!("Could not sync capture exclusion: {err}"));
                }
            }
        }
    }

    fn sync_mouse_passthrough_style(&mut self, enabled: bool) {
        if self.passthrough_ex_style_active == enabled {
            return;
        }
        unsafe {
            let cur = GetWindowLongW(self.hwnd, GWL_EXSTYLE) as u32;
            let mask = WS_EX_LAYERED.0 | WS_EX_TRANSPARENT.0;
            let next = if enabled { cur | mask } else { cur & !mask };
            SetWindowLongW(self.hwnd, GWL_EXSTYLE, next as i32);
            let _ = SetWindowPos(
                self.hwnd,
                HWND(std::ptr::null_mut()),
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED,
            );
        }
        self.passthrough_ex_style_active = enabled;
        if enabled {
            self.reset_pointer_interaction();
        } else {
            self.passthrough_hovered = false;
            self.passthrough_target = 1.0;
        }
        self.dirty = true;
        logger::info(
            "ISLAND",
            if enabled {
                "Mouse passthrough enabled (WS_EX_LAYERED | WS_EX_TRANSPARENT)"
            } else {
                "Mouse passthrough disabled"
            },
        );
    }

    pub fn poll_liquid_glass(&mut self, gpu: &GpuContext, cfg: &AppConfig) {
        self.sync_capture_exclusion(cfg);
        if cfg.material != GlassMaterial::LiquidGlass || !self.is_visible {
            self.liquid_glass_tick_cache = None;
            if self.liquid_glass.is_active() {
                self.liquid_glass.release_resources();
                gpu.trim_gpu_memory();
            }
            return;
        }
        if self.passthrough_fade <= 0.001 && self.passthrough_target <= 0.001 {
            self.liquid_glass_tick_cache = None;
            return;
        }
        // 高刷动画循环激活时由 tick_and_render 统一采集桌面背景，避免 20ms 定时器与主循环互换捕获框引发纹理重建震荡。
        if !cfg.performance_mode && self.needs_continuous_render() {
            return;
        }
        let mut win_rect = RECT::default();
        if unsafe { GetWindowRect(self.hwnd, &mut win_rect) }.is_err() {
            self.liquid_glass_tick_cache = None;
            return;
        }
        let style = LiquidGlassStyle::from_config(cfg);
        let capture_bounds = self
            .last_capture_bounds
            .unwrap_or_else(|| self.renderer.layout.outline_bounds());
        if self.liquid_glass.poll_desktop_backdrop(
            gpu,
            win_rect,
            self.dpi,
            capture_bounds,
            style.refraction_strength,
        ) == BackdropUpdate::Updated
        {
            self.dirty = true;
        }
        self.liquid_glass_tick_cache = Some((
            Instant::now(),
            win_rect,
            capture_bounds,
            style.refraction_strength,
            self.dpi,
        ));
    }

    fn apply_config_visibility(&mut self, cfg: &AppConfig, media: &MediaSnapshot) {
        let should_show = !cfg.hidden
            && !self.fullscreen_blocked
            && (cfg.auto_hide_action.allows_media_visibility(media.has_session, media.is_playing)
                || self.active_toast.is_some()
                || self.active_banner.is_some()
                || self.banner_phase != 0
                || self.has_attached_surface());
        if should_show != self.is_visible {
            self.is_visible = should_show;
            self.dirty = true;
            if !should_show {
                self.reset_pointer_interaction();
                self.passthrough_hovered = false;
                self.passthrough_target = 1.0;
                self.passthrough_fade = 1.0;
                self.composition.set_root_opacity(1.0);
                self.last_cursor_screen = None;
                self.renderer.release_hidden_surfaces();
                self.liquid_glass.release_resources();
                self.toast_comet.release_swap_chain_target();
                self.weather_vfx.release_resources();
            }
            unsafe {
                let _ = ShowWindow(
                    self.hwnd,
                    if should_show {
                        SW_SHOWNOACTIVATE
                    } else {
                        SW_HIDE
                    },
                );
            }
            if should_show {
                self.ensure_topmost_if_needed(None);
            }
            self.sync_capture_exclusion(cfg);
            logger::info(
                "ISLAND",
                if should_show {
                    "Island shown"
                } else {
                    "Island hidden"
                },
            );
        }
        let k = cfg.spring_stiffness;
        let bounce = cfg.spring_bounce as f32 / 100.0;
        self.width_spring.set_tuning(k, bounce);
        self.height_spring.set_tuning(k, bounce);
        self.radius_spring.set_tuning(k, bounce);
        self.morph_spring.set_tuning(k * 1.05, 0.0);
        let (aux_k, aux_b) = attached_retarget_tuning(k, bounce);
        self.aux_width.set_tuning(aux_k, aux_b);
        self.aux_height.set_tuning(aux_k, aux_b);
        self.aux_radius.set_tuning(aux_k, aux_b);
        self.aux_anchor_dx.set_tuning(aux_k, aux_b);
        self.pager.set_tuning(k, bounce);
        self.widget_anim.set_tuning(k, bounce);
    }

    pub fn refresh_pacing_info(&self) -> (bool, u32, u32) {
        (
            self.active_monitor.is_primary,
            self.active_monitor.refresh_hz,
            self.primary_refresh_hz,
        )
    }

    pub fn on_display_change(&mut self, gpu: &GpuContext, cfg: &AppConfig) {
        self.liquid_glass_tick_cache = None;
        self.anim_rgn_bounds = None;
        self.anim_capture_bounds = None;
        self.last_capture_bounds = None;
        self.liquid_glass.reset_duplicator(gpu);
        self.widget_monitor.on_display_change();
        self.sync_target_monitor(gpu, cfg, true);
    }

    pub fn sync_target_monitor(
        &mut self,
        gpu: &GpuContext,
        cfg: &AppConfig,
        force_reposition: bool,
    ) {
        let resolved = resolve_target_monitor(&cfg.target_monitor_id);
        let new_mon = resolved.active;
        let monitor_changed = self.active_monitor.id != new_mon.id
            || self.active_monitor.screen != new_mon.screen
            || self.active_monitor.work != new_mon.work
            || self.active_monitor.is_primary != new_mon.is_primary
            || self.active_monitor.refresh_hz != new_mon.refresh_hz
            || self.monitor_fallback_active != resolved.fell_back_to_primary;

        self.last_target_monitor_id = cfg.target_monitor_id.clone();
        self.primary_refresh_hz = resolved.primary_refresh_hz;
        self.monitor_fallback_active = resolved.fell_back_to_primary;
        self.active_monitor = new_mon;
        self.monitor_w_px = self.active_monitor.width();

        let mon_dpi = self.active_monitor.dpi.max(96.0);
        self.system_dpi = mon_dpi;
        let target_dpi = effective_dpi(self.system_dpi, cfg);
        let dpi_changed = (target_dpi - self.dpi).abs() >= 0.5;

        if dpi_changed {
            self.resize_surface(gpu, target_dpi, self.canvas_w_dip, self.canvas_h_dip);
        } else if monitor_changed || force_reposition {
            self.reposition_on_active_monitor();
        }

        if monitor_changed || dpi_changed || force_reposition {
            self.liquid_glass.invalidate_backdrop();
            self.fullscreen_last_checked = None;
            self.dirty = true;
            logger::info(
                "ISLAND",
                &format!(
                    "Target display synced: '{}' ({}x{}, {}Hz, sys_dpi={:.0}, fallback={})",
                    self.active_monitor.label,
                    self.active_monitor.width(),
                    self.active_monitor.height(),
                    self.active_monitor.refresh_hz,
                    self.system_dpi,
                    self.monitor_fallback_active
                ),
            );
        }
    }

    fn reposition_on_active_monitor(&mut self) {
        self.liquid_glass_tick_cache = None;
        self.liquid_glass.reset_retry_backoff();
        self.monitor_w_px = self.active_monitor.width();
        self.dirty = true;
        let scale = self.dpi / 96.0;
        let w_px = (self.canvas_w_dip * scale).round() as i32;
        let h_px = (self.canvas_h_dip * scale).round() as i32;
        let (win_x, win_y) = self.active_monitor.anchor(self.last_position, w_px, h_px);
        unsafe {
            let _ = SetWindowPos(
                self.hwnd,
                HWND_TOPMOST,
                win_x,
                win_y,
                0,
                0,
                SWP_NOACTIVATE | SWP_NOSIZE | SWP_NOZORDER,
            );
        }
        self.ensure_topmost_if_needed(None);
    }

    pub fn poll_topmost(&mut self, own_overlay: Option<HWND>) {
        if !self.is_visible || self.fullscreen_blocked || own_overlay.is_some() {
            return;
        }
        let now = Instant::now();
        if self
            .topmost_last_checked
            .is_some_and(|last| now.duration_since(last) < Duration::from_millis(250))
        {
            return;
        }
        self.topmost_last_checked = Some(now);
        self.ensure_topmost_if_needed(own_overlay);
    }

    pub fn ensure_topmost_if_needed(&self, own_overlay: Option<HWND>) {
        if !self.is_visible || self.fullscreen_blocked {
            return;
        }
        match crate::desktop::ensure_window_topmost_if_needed(self.hwnd, own_overlay) {
            crate::desktop::TopmostCheckResult::Restored => {
                logger::info("ZORDER", "Restored island topmost Z-order after shell/window transition");
            }
            crate::desktop::TopmostCheckResult::ResetStuckBit => {
                logger::info("ZORDER", "Reset stuck WS_EX_TOPMOST bit and restored island above desktop/window");
            }
            _ => {}
        }
    }

    pub fn raise_topmost(&self) {
        unsafe {
            let _ = SetWindowPos(
                self.hwnd,
                HWND_TOPMOST,
                0,
                0,
                0,
                0,
                SWP_NOACTIVATE | SWP_NOSIZE | windows::Win32::UI::WindowsAndMessaging::SWP_NOMOVE,
            );
            if self.is_visible {
                let _ = ShowWindow(self.hwnd, SW_SHOWNOACTIVATE);
            }
        }
    }

    fn set_frame_timer(&mut self, interval_ms: u32) {
        if self.frame_timer_ms == interval_ms {
            return;
        }
        unsafe {
            if interval_ms != 0 {
                if SetTimer(self.hwnd, TIMER_PERF_FRAME_ID, interval_ms, None) == 0 {
                    return;
                }
            } else {
                let _ = windows::Win32::UI::WindowsAndMessaging::KillTimer(
                    self.hwnd,
                    TIMER_PERF_FRAME_ID,
                );
            }
        }
        self.frame_timer_ms = interval_ms;
    }

    pub fn needs_continuous_render(&self) -> bool {
        self.is_visible && !self.needs_gpu_recovery
            && (self.dirty || self.is_morph_active() || self.dragging_seek)
    }

    pub fn should_render_on_cursor_timer(&self, cfg: &AppConfig) -> bool {
        if !cfg.performance_mode && self.needs_continuous_render() {
            return false;
        }
        self.dirty || self.frame_timer_ms == 0
    }

    pub fn is_busy_for_trim(&self) -> bool {
        self.dragging_seek
            || self.active_toast.is_some()
            || self.has_attached_surface()
            || self.width_spring.is_active(0.05)
            || self.height_spring.is_active(0.05)
            || self.radius_spring.is_active(0.05)
            || self.morph_spring.is_active(0.001)
            || self.aux_progress.is_active(0.002)
            || self.aux_width.is_active(0.05)
            || self.aux_height.is_active(0.05)
            || self.aux_radius.is_active(0.05)
            || self.aux_anchor_dx.is_active(0.05)
            || self.attached_switch_fade < 0.999
            || self.pager.is_active()
            || self.widget_anim.is_active()
            || self.cover_transition > 0.0
            || self.banner_phase != 0
            || self.track_blur_pulse > 0.0
            || self.lyric_transitioning
    }

    pub fn release_cold_caches(&mut self) {
        self.renderer.release_cold_caches();
        self.weather_vfx.release_resources();
    }
    fn is_morph_active(&self) -> bool {
        self.width_spring.is_active(0.05)
            || self.height_spring.is_active(0.05)
            || self.radius_spring.is_active(0.05)
            || self.morph_spring.is_active(0.001)
            || self.aux_progress.is_active(0.002)
            || self.aux_width.is_active(0.05)
            || self.aux_height.is_active(0.05)
            || self.aux_radius.is_active(0.05)
            || self.aux_anchor_dx.is_active(0.05)
            || self.attached_switch_fade < 0.999
            || self.clipboard_cat_pos.is_active(0.002)
            || self.clipboard_cat_alpha.is_active(0.002)
            || self.pager.is_active()
            || self.widget_anim.is_active()
            || self.cover_transition > 0.0
            || self.banner_phase != 0
            || self.track_blur_pulse > 0.0
            || self.lyric_transitioning
            || self.lyric_countdown_visible()
            || (self.active_toast.is_some()
                && self.motion_enabled
                && self
                    .toast_started_at
                    .is_some_and(|s| s.elapsed().as_secs_f32() < 4.95))
            || (self.passthrough_fade - self.passthrough_target).abs() > 0.001
            || self
                .xiaoyu
                .wants_high_refresh(!self.last_position.is_side())
    }

    fn lyric_countdown_visible(&self) -> bool {
        let side = self.last_position.is_side();
        (!side || (self.expanded && self.active_toast.is_none() && self.active_banner.is_none()))
            && matches!(self.lyric_current, LyricSlotOwned::Countdown)
    }

    fn xiaoyu_headline(xiaoyu: &crate::xiaoyu::XiaoyuController) -> &str {
        xiaoyu
            .expanded_greeting()
            .or_else(|| xiaoyu.active_greeting())
            .unwrap_or_else(|| xiaoyu.current_expression().expanded_title_zh())
    }

    pub fn apply_scale(&mut self, gpu: &GpuContext, cfg: &AppConfig) {
        let live_dpi = if self.active_monitor.hmon_raw != 0 {
            self.active_monitor.query_live_dpi().round() as u32
        } else {
            unsafe { GetDpiForWindow(self.hwnd) }
        };
        self.apply_system_dpi(gpu, cfg, live_dpi);
    }

    pub fn apply_system_dpi(&mut self, gpu: &GpuContext, cfg: &AppConfig, dpi: u32) {
        if dpi > 0 {
            self.system_dpi = dpi as f32;
        }
        let target_dpi = effective_dpi(self.system_dpi, cfg);
        if (target_dpi - self.dpi).abs() >= 0.5 {
            self.resize_surface(gpu, target_dpi, self.canvas_w_dip, self.canvas_h_dip);
        }
    }

    fn resize_surface(
        &mut self,
        gpu: &GpuContext,
        target_dpi: f32,
        target_canvas_w_dip: f32,
        target_canvas_h_dip: f32,
    ) {
        let scale = target_dpi / 96.0;
        let w_px = (target_canvas_w_dip * scale).round().max(1.0) as i32;
        let h_px = (target_canvas_h_dip * scale).round().max(1.0) as i32;
        let (win_x, win_y) = self.active_monitor.anchor(self.last_position, w_px, h_px);

        unsafe {
            let Ok(dummy) = gpu.create_offscreen_bitmap(&self.dc, 1, 1, target_dpi) else {
                return;
            };
            self.renderer.release_transient_blur_surfaces();
            self.liquid_glass_tick_cache = None;
            self.liquid_glass.release_swap_chain_target();
            self.toast_comet.release_swap_chain_target();
            self.weather_vfx.release_swap_chain_target();
            self.dc.SetTarget(None);
            self.target_bitmap = dummy;
            let resized = self
                .swap_chain
                .ResizeBuffers(
                    0,
                    w_px as u32,
                    h_px as u32,
                    DXGI_FORMAT_UNKNOWN,
                    windows::Win32::Graphics::Dxgi::DXGI_SWAP_CHAIN_FLAG(0),
                )
                .is_ok();

            let bound_dpi = if resized { target_dpi } else { self.dpi };
            let Ok(bitmap) = gpu.bind_swap_chain_target(&self.dc, &self.swap_chain, bound_dpi)
            else {
                self.needs_gpu_recovery = true;
                return;
            };
            self.target_bitmap = bitmap;
            if !resized {
                return;
            }

            self.dc.SetDpi(target_dpi, target_dpi);
            self.dpi = target_dpi;
            self.canvas_w_dip = target_canvas_w_dip;
            self.canvas_h_dip = target_canvas_h_dip;
            let _ = SetWindowPos(
                self.hwnd,
                HWND_TOPMOST,
                win_x,
                win_y,
                w_px,
                h_px,
                SWP_NOACTIVATE | SWP_NOZORDER | SWP_NOREDRAW,
            );
            self.composition.resize(w_px as f32, h_px as f32);
            self.renderer.set_canvas_dpi(target_dpi);
            self.last_region = None;
            self.anim_rgn_bounds = None;
            self.anim_capture_bounds = None;
            self.last_capture_bounds = None;
            self.side_outline = None;
            self.bridge_outline = None;
            self.last_screen_pill = None;
            self.dirty = true;
            logger::info(
                "ISLAND",
                &format!("Surface resized: {w_px}x{h_px}px (canvas_w={target_canvas_w_dip:.0}dp @ {target_dpi:.0} DPI)"),
            );
        }
    }

    pub fn point_inside_pill(&self, x_scr: i32, y_scr: i32) -> bool {
        let mut wr = RECT::default();
        if unsafe { GetWindowRect(self.hwnd, &mut wr).is_err() } {
            return true;
        }
        let scale = (self.dpi / 96.0).max(0.5);
        let lx = (x_scr - wr.left) as f32 / scale;
        let ly = (y_scr - wr.top) as f32 / scale;
        self.renderer.layout.contains(lx, ly, 0.0)
    }

    fn sync_window_rgn(
        &mut self,
        pill: Rect,
        radius: f32,
        bridge: Option<BridgeShape>,
        aux_corner_n: f32,
        material: GlassMaterial,
        side: Option<Side>,
        comet_margin_dip: f32,
    ) {
        let scale = self.dpi / 96.0;
        let base_pad = if side.is_some() {
            0.0
        } else {
            region_padding(&self.composition, material)
        };
        let region = if let Some(b) = bridge {
            let main_px = Rect {
                x: b.main.x * scale,
                y: b.main.y * scale,
                w: b.main.w * scale,
                h: b.main.h * scale,
            };
            let aux_px = Rect {
                x: b.aux.x * scale,
                y: b.aux.y * scale,
                w: b.aux.w * scale,
                h: b.aux.h * scale,
            };
            // LiquidGlass 超椭圆圆角 (n>2) 比 L2 更饱满，HRGN 取精确解析外切半径防裁切抗锯齿圆角。
            let r_scale = if material == GlassMaterial::LiquidGlass && aux_corner_n > 2.01 {
                ((1.0 - 2.0_f32.powf(-1.0 / aux_corner_n)) / (1.0 - 2.0_f32.powf(-0.5)))
                    .clamp(0.5, 1.0)
            } else {
                1.0
            };
            PillRegion::new(main_px, b.main_r * scale, base_pad).with_attached(
                aux_px,
                b.aux_r * r_scale * scale,
                b.bridge_k * scale,
                base_pad,
                comet_margin_dip * scale,
            )
        } else {
            let padding = base_pad + if side.is_some() { 0.0 } else { comet_margin_dip * scale };
            pixel_region(pill, radius, scale, padding, side)
        };
        let redraw = self.composition.uses_active_hwnd_acrylic(material);
        if self.last_region != Some(region)
            && apply_window_region(self.hwnd, region, &mut self.region_buffer, redraw)
        {
            self.last_region = Some(region);
        }
    }

    pub fn poll_cursor(&mut self, cfg: &AppConfig) {
        self.sync_mouse_passthrough_style(self.effective_mouse_passthrough(cfg));
        if !self.is_visible {
            return;
        }
        let show_secs = !cfg.island_position.is_side()
            && cfg.idle_content == IdleContent::Time
            && cfg.idle_time_style.shows_seconds();
        let clock_stamp = current_clock_stamp(show_secs);
        if clock_stamp != self.last_idle_clock_stamp {
            self.last_idle_clock_stamp = clock_stamp;
            if (!cfg.island_position.is_side() && cfg.idle_content == IdleContent::Time)
                || self.expanded
            {
                self.dirty = true;
            }
        }
        if cfg.clipboard_widget_enabled {
            let resync_due = self
                .clipboard_resync_at
                .is_some_and(|at| Instant::now() >= at);
            if resync_due {
                self.clipboard_resync_at = None;
                if self
                    .clipboard_store
                    .sync_from_system(cfg.clipboard_max_items as usize)
                {
                    self.widget_monitor
                        .set_clipboard_snapshot(self.clipboard_store.snapshot().clone());
                    self.dirty = true;
                }
            } else if self.clipboard_store.has_sequence_changed() {
                self.clipboard_resync_at = Some(Instant::now() + Duration::from_millis(350));
                if self
                    .clipboard_store
                    .on_clipboard_update(cfg.clipboard_max_items as usize)
                {
                    self.widget_monitor
                        .set_clipboard_snapshot(self.clipboard_store.snapshot().clone());
                    self.dirty = true;
                }
            }
        }
        if !cfg.island_position.is_side()
            && self.widget_monitor.poll(cfg, self.active_expanded_widget())
        {
            self.dirty = true;
        }
        self.dispatch_due_calendar_reminders(cfg);
        self.dispatch_due_clock_alerts(cfg);

        let mut pt = POINT::default();
        let mut wr = RECT::default();
        unsafe {
            if GetCursorPos(&mut pt).is_err() || GetWindowRect(self.hwnd, &mut wr).is_err() {
                return;
            }
        }
        let prev_cursor = self.last_cursor_screen;
        self.last_cursor_screen = Some((pt.x, pt.y));

        if let Some(anchor) = self.collapse_cursor_anchor {
            if cursor_moved_beyond(anchor, (pt.x, pt.y), 4) {
                self.collapse_cursor_anchor = None;
            }
        }

        let scale = self.dpi / 96.0;
        let lx = (pt.x - wr.left) as f32 / scale;
        let ly = (pt.y - wr.top) as f32 / scale;

        let layout = &self.renderer.layout;
        if cfg.mouse_passthrough {
            let inside = layout.contains(lx, ly, if self.passthrough_hovered { 3.0 } else { 0.0 });
            if inside != self.passthrough_hovered {
                self.passthrough_hovered = inside;
                self.passthrough_target = if inside { 0.0 } else { 1.0 };
                self.dirty = true;
            }
            return;
        }
        if self.passthrough_hovered || self.passthrough_target < 1.0 {
            self.passthrough_hovered = false;
            self.passthrough_target = 1.0;
            self.dirty = true;
        }
        if self.game_mode_active { return; }

        if cfg.island_position.is_side() && self.active_banner.is_some() {
            self.hover_enter_at = None;
            self.hover_leave_at = None;
            return;
        }

        let inside = layout.contains(lx, ly, if self.pointer_inside_pill { 3.0 } else { 0.0 });
        let over_attached = layout.bridge_shape.is_some_and(|b| {
            b.aux_contains(lx, ly, if self.pointer_inside_pill { 3.0 } else { 0.0 })
        });

        let target_attached_x_span = || -> (f32, f32) {
            let anchor_cx =
                layout.pill.x + layout.pill.w * 0.5 + self.aux_anchor_dx.target;
            let aw = self.aux_width.target.clamp(32.0, (self.canvas_w_dip - 8.0).max(32.0));
            let ax = attached_final_x(layout.pill, aw, anchor_cx, self.canvas_w_dip);
            (layout.pill.x.min(ax), (layout.pill.x + layout.pill.w).max(ax + aw))
        };

        if self.expanded && inside && !self.pager.is_active() {
            let in_final_shape = if cfg.island_position.is_side() {
                self.morph_spring.target > 0.5
                    && (ly - (layout.pill.y + layout.pill.h * 0.5)).abs()
                        <= (self.height_spring.target * 0.5 - 2.0).max(0.0)
            } else {
                let (ux0, ux1) = target_attached_x_span();
                let total_h = layout.pill.h + ATTACH_GAP_DIP + self.aux_height.target;
                let in_x = lx >= ux0 + 2.0 && lx <= ux1 - 2.0;
                let in_y = match cfg.island_position {
                    IslandPosition::Bottom => {
                        let bottom = layout.pill.y + layout.pill.h;
                        ly >= bottom - total_h + 2.0 && ly <= bottom
                    }
                    _ => ly >= layout.pill.y && ly <= layout.pill.y + total_h - 2.0,
                };
                self.aux_progress.target > 0.5 && in_x && in_y
            };
            if in_final_shape {
                self.expand_hover_bridge = None;
            }
        }

        let in_expand_bridge = if self.expanded && cfg.collapse_trigger == CollapseTrigger::Leave {
            if let Some(bridge) = self.expand_hover_bridge {
                let pad = (3.0 * scale).round() as i32;
                let expanded_rect = if !cfg.island_position.is_side()
                    && layout.pill.w > 1.0
                    && layout.pill.h > 1.0
                {
                    let (ux0, ux1) = target_attached_x_span();
                    let eh = layout.pill.h + ATTACH_GAP_DIP + self.aux_height.target.max(1.0);
                    let ey = match cfg.island_position {
                        IslandPosition::Bottom => layout.pill.y + layout.pill.h - eh,
                        _ => layout.pill.y,
                    };
                    Some(RECT {
                        left: wr.left + (ux0 * scale).round() as i32,
                        top: wr.top + (ey * scale).round() as i32,
                        right: wr.left + (ux1 * scale).round() as i32,
                        bottom: wr.top + ((ey + eh) * scale).round() as i32,
                    })
                } else {
                    None
                };
                let is_bottom = cfg.island_position == IslandPosition::Bottom;
                let hit = point_in_expand_bridge(
                    pt.x,
                    pt.y,
                    bridge,
                    expanded_rect,
                    is_bottom,
                    pad,
                );
                if !hit {
                    self.expand_hover_bridge = None;
                }
                hit
            } else {
                false
            }
        } else {
            false
        };
        let in_pager_keep_zone = self.expanded
            && cfg.collapse_trigger == CollapseTrigger::Leave
            && !cfg.island_position.is_side()
            && point_in_pager_keep_margin(layout, lx, ly, PAGER_OUTER_KEEP_MARGIN_DIP);
        let in_keep_alive = in_expand_bridge || in_pager_keep_zone;

        if inside || self.dragging_seek {
            let pill_cx = layout.pill.x + layout.pill.w * 0.5;
            self.outside_mouse_down = false;
            // 仅当指针真正落在主横幅内时才计算锚点目标，避免停留于 smin 液桥凹肩 60ms 误切回 Base。
            let over_main_pill = layout.pill.contains_rounded(lx, ly, layout.corner_radius, 0.0);
            let anchor_target = if !cfg.island_position.is_side() && !over_attached && over_main_pill {
                let widget = layout
                    .widget_at(lx, ly)
                    .filter(|&wk| cfg.can_direct_expand_widget(wk))
                    .map(crate::widgets::ExpandedTarget::Widget);
                if widget.is_some() {
                    widget
                } else if self.last_standalone_widgets {
                    None
                } else {
                    Some(crate::widgets::ExpandedTarget::Base)
                }
            } else {
                None
            };
            let hovered_target = if !self.expanded {
                anchor_target.unwrap_or(crate::widgets::ExpandedTarget::Base)
            } else {
                self.pending_expand_target
            };
            if !self.pointer_inside_pill {
                self.pointer_inside_pill = true;
                self.xiaoyu.notify_user_activity();
                self.hover_leave_at = None;
                self.pending_expand_target = hovered_target;
                if cfg.expand_trigger == ExpandTrigger::Hover && !self.expanded && !over_attached {
                    let pill_growing_into_cursor = (self.width_spring.value
                        < self.width_spring.target - 0.5
                        || self.width_spring.velocity > 2.0)
                        && prev_cursor
                            .is_some_and(|prev| !cursor_moved_beyond(prev, (pt.x, pt.y), 3));
                    let suppressed = self.collapse_cursor_anchor.is_some()
                        || pill_growing_into_cursor
                        || self.has_attached_alert();
                    if !suppressed {
                        self.hover_enter_at = Some(Instant::now());
                    }
                }
            } else if !self.expanded {
                self.pending_expand_target = hovered_target;
                if over_attached || self.has_attached_alert() {
                    self.hover_enter_at = None;
                }
            }
            if cfg.expand_trigger == ExpandTrigger::Hover && !self.expanded {
                if let Some(t0) = self.hover_enter_at {
                    if t0.elapsed().as_millis() >= cfg.expand_delay_ms as u128 {
                        if !self.last_standalone_widgets
                            || matches!(
                                self.pending_expand_target,
                                crate::widgets::ExpandedTarget::Widget(_)
                            )
                        {
                            self.base_anchor_dx = matches!(
                                self.pending_expand_target,
                                crate::widgets::ExpandedTarget::Base
                            )
                            .then_some(lx - pill_cx);
                            self.expanded_target = self.pending_expand_target;
                            self.set_expanded(true);
                        }
                    }
                }
            }
            // 已展开态在主横幅指向另一组件单元停稳 60ms 后排队交由 tick 平滑滑移切换。
            if cfg.expand_trigger == ExpandTrigger::Hover
                && self.expanded
                && !self.has_attached_alert()
                && !self.is_file_relay_sticky_expanded(cfg)
            {
                if let Some(next_target) = anchor_target.filter(|&t| t != self.expanded_target) {
                    let started = match self.hover_switch_target {
                        Some((prev, t0)) if prev == next_target => t0,
                        _ => {
                            let now_s = Instant::now();
                            self.hover_switch_target = Some((next_target, now_s));
                            now_s
                        }
                    };
                    if started.elapsed().as_millis() >= 60 {
                        self.hover_switch_target = None;
                        let base_dx = matches!(
                            next_target,
                            crate::widgets::ExpandedTarget::Base
                        )
                        .then_some(lx - pill_cx);
                        self.pending_hover_switch = Some((next_target, base_dx));
                        self.dirty = true;
                    }
                } else {
                    self.hover_switch_target = None;
                }
            } else {
                self.hover_switch_target = None;
            }
            let new_hit = self.renderer.hit_test(lx, ly);
            if new_hit != self.hover_target {
                self.hover_target = new_hit;
                self.dirty = true;
            }
        } else {
            self.hover_switch_target = None;
            if self.pointer_inside_pill {
                self.pointer_inside_pill = false;
                self.hover_target = HitTarget::None;
                self.pressed_target = HitTarget::None;
                self.hover_enter_at = None;
                self.hover_leave_at = if in_keep_alive {
                    None
                } else {
                    Some(Instant::now())
                };
                self.dirty = true;
            }
            if self.expanded {
                let relay_sticky = self.is_file_relay_sticky_expanded(cfg);
                match cfg.collapse_trigger {
                    CollapseTrigger::Leave => {
                        if in_keep_alive || relay_sticky {
                            self.hover_leave_at = None;
                        } else {
                            let t_leave = *self.hover_leave_at.get_or_insert_with(Instant::now);
                            if t_leave.elapsed().as_millis() >= cfg.collapse_delay_ms as u128 {
                                self.set_expanded_with_reason(false, "leave_delay");
                            }
                        }
                    }
                    CollapseTrigger::ClickOutside => {
                        let btn_down = unsafe {
                            ((GetAsyncKeyState(VK_LBUTTON.0 as i32) as u16) & 0x8000) != 0
                                || ((GetAsyncKeyState(VK_RBUTTON.0 as i32) as u16) & 0x8000) != 0
                        };
                        if !relay_sticky && btn_down && !self.outside_mouse_down {
                            self.set_expanded_with_reason(false, "click_outside");
                        }
                        self.outside_mouse_down = btn_down;
                    }
                }
            } else {
                self.outside_mouse_down = false;
            }
        }
    }

    pub fn apply_cursor(&self, cfg: &AppConfig) {
        let pointer = match self.hover_target {
            HitTarget::AttachedToast
            | HitTarget::AttachedBanner
            | HitTarget::AnchorWidget(_)
            | HitTarget::BtnPrev
            | HitTarget::BtnPlayPause
            | HitTarget::BtnNext
            | HitTarget::BtnSettings
            | HitTarget::ProgressBar
            | HitTarget::PrevSession
            | HitTarget::NextSession
            | HitTarget::AlbumArt
            | HitTarget::Clipboard(_)
            | HitTarget::Calendar(_)
            | HitTarget::Clock(_)
            | HitTarget::AiQuota(_)
            | HitTarget::FileRelay(_) => true,
            HitTarget::PillBody => {
                (self.last_position.is_side() && self.active_toast.is_some())
                    || (!self.expanded && cfg.expand_trigger == ExpandTrigger::Click)
                    || self.expanded
            }
            HitTarget::AttachedPanelBody | HitTarget::None => false,
        };
        unsafe {
            SetCursor(if pointer {
                self.cursor_hand
            } else {
                self.cursor_arrow
            });
        }
    }

    pub fn on_mouse_move(&mut self, x_px: i32, y_px: i32) -> Option<Vec<std::path::PathBuf>> {
        if self.last_position.is_side() && self.active_banner.is_some() {
            self.hover_target = HitTarget::None;
            return None;
        }
        if let Some((sx, sy, _)) = &self.file_relay_drag_press {
            let dx = x_px - *sx;
            let dy = y_px - *sy;
            if dx * dx + dy * dy >= 25 {
                let (_, _, paths) = self.file_relay_drag_press.take().unwrap();
                self.pressed_target = HitTarget::None;
                return Some(paths);
            }
        }
        let scale = self.dpi / 96.0;
        let lx = x_px as f32 / scale;
        let ly = y_px as f32 / scale;

        if self.dragging_seek {
            let pb = self.renderer.layout.progress_bar;
            if pb.w > 1.0 {
                self.seek_preview = Some(clamp01((lx - pb.x) / pb.w));
                self.dirty = true;
            }
            return None;
        }

        let new_hit = self.renderer.hit_test(lx, ly);
        if new_hit != self.hover_target {
            self.hover_target = new_hit;
            self.dirty = true;
        }
        None
    }

    pub fn on_lbutton_down(&mut self, x_px: i32, y_px: i32) {
        if self.last_position.is_side() && self.active_banner.is_some() { return; }
        self.ensure_topmost_if_needed(None);
        self.xiaoyu.notify_user_activity();
        let scale = self.dpi / 96.0;
        let lx = x_px as f32 / scale;
        let ly = y_px as f32 / scale;
        let hit = self.renderer.hit_test(lx, ly);
        self.pressed_target = hit;
        self.file_relay_drag_press = match hit {
            HitTarget::FileRelay(crate::widgets::FileRelayHit::DragItem(idx)) => self
                .file_relay_store
                .path_by_index(idx)
                .map(|p| (x_px, y_px, vec![p])),
            HitTarget::FileRelay(crate::widgets::FileRelayHit::DragAll) => {
                let all = self.file_relay_store.all_paths();
                (!all.is_empty()).then_some((x_px, y_px, all))
            }
            _ => None,
        };

        if hit == HitTarget::ProgressBar {
            self.dragging_seek = true;
            unsafe {
                SetCapture(self.hwnd);
            }
            let pb = self.renderer.layout.progress_bar;
            if pb.w > 1.0 {
                self.seek_preview = Some(clamp01((lx - pb.x) / pb.w));
            }
        }
        self.dirty = true;
    }

    pub fn on_lbutton_up(
        &mut self,
        x_px: i32,
        y_px: i32,
        cfg: &AppConfig,
        media: &MediaSnapshot,
    ) -> IslandEvent {
        if cfg.island_position.is_side() && (self.active_banner.is_some() || self.pending_banner.is_some()) {
            self.pending_banner=None;
            self.banner_fade_from=self.banner_opacity;
            self.banner_phase=1;
            self.banner_phase_at=Instant::now();
            self.banner_expires_at = None;
            self.dirty = true;
            return IslandEvent::None;
        }
        let scale = self.dpi / 96.0;
        let lx = x_px as f32 / scale;
        let ly = y_px as f32 / scale;
        let was_pressed = self.pressed_target;
        self.pressed_target = HitTarget::None;
        self.file_relay_drag_press = None;
        if cfg.island_position.is_side() {
            if let Some(notif) = self.dismiss_toast() {
                crate::toast::activate_toast(&notif);
                return IslandEvent::None;
            }
        }

        if self.dragging_seek {
            self.dragging_seek = false;
            unsafe {
                let _ = ReleaseCapture();
            }
            let ratio = self.seek_preview.take();
            self.dirty = true;
            if let Some(r) = ratio {
                if media.can_seek && media.has_timeline() {
                    let target_s = (r as f64) * media.duration_secs;
                    self.lyric_timeline.notify_user_seek(target_s);
                    logger::info("UI", &format!("Seek bar dragged to {:.1}s", target_s));
                    return IslandEvent::MediaCmd(MediaCommand::SeekSeconds(target_s));
                }
            }
            return IslandEvent::None;
        }

        let hit = self.renderer.hit_test(lx, ly);
        self.dirty = true;

        if hit != was_pressed {
            return IslandEvent::None;
        }

        match hit {
            HitTarget::AttachedToast => {
                if self.active_toast.is_some() && self.expanded {
                    // 先关闭背景展开态再 dismiss 通知，使收回动画直接以通知卡片融回，不闪现底层面板。
                    self.set_expanded_with_reason(false, "toast_activate");
                }
                if let Some(notif) = self.dismiss_toast() {
                    crate::toast::activate_toast(&notif);
                }
                IslandEvent::None
            }
            HitTarget::AttachedBanner => {
                self.dismiss_attached_banner();
                IslandEvent::None
            }
            HitTarget::AttachedPanelBody => IslandEvent::None,
            HitTarget::AnchorWidget(wk) => {
                let target = if cfg.can_direct_expand_widget(wk) {
                    crate::widgets::ExpandedTarget::Widget(wk)
                } else if self.last_standalone_widgets {
                    return IslandEvent::None;
                } else {
                    crate::widgets::ExpandedTarget::Base
                };
                // 用户主动点主条组件时，直接清除临时覆盖的通知/横幅并立即响应切换。
                if self.has_attached_alert() {
                    let _ = self.dismiss_toast();
                    self.dismiss_attached_banner();
                }
                if !self.expanded {
                    self.base_anchor_dx = matches!(
                        target,
                        crate::widgets::ExpandedTarget::Base
                    )
                    .then_some(lx - (self.renderer.layout.pill.x + self.renderer.layout.pill.w * 0.5));
                    self.expanded_target = target;
                    self.set_expanded(true);
                } else if self.expanded_target == target {
                    if !self.is_file_relay_sticky_expanded(cfg) {
                        self.set_expanded(false);
                    }
                } else {
                    self.base_anchor_dx = matches!(
                        target,
                        crate::widgets::ExpandedTarget::Base
                    )
                    .then_some(lx - (self.renderer.layout.pill.x + self.renderer.layout.pill.w * 0.5));
                    self.switch_attached_expanded_target(target, cfg, media);
                }
                IslandEvent::None
            }
            HitTarget::BtnPlayPause => {
                logger::info("UI", "Clicked Play/Pause");
                IslandEvent::MediaCmd(MediaCommand::TogglePlayPause)
            }
            HitTarget::BtnPrev => {
                logger::info("UI", "Clicked Previous");
                IslandEvent::MediaCmd(MediaCommand::Previous)
            }
            HitTarget::BtnNext => {
                logger::info("UI", "Clicked Next");
                IslandEvent::MediaCmd(MediaCommand::Next)
            }
            HitTarget::BtnSettings => {
                logger::info("UI", "Clicked Settings button on island");
                IslandEvent::OpenSettings
            }
            HitTarget::PrevSession | HitTarget::NextSession => {
                let dir = if hit == HitTarget::PrevSession { -1 } else { 1 };
                if let Some(pending) = self.pager.pending_target.take() {
                    let was_base = self.expanded_target == crate::widgets::ExpandedTarget::Base;
                    let now_base = pending == crate::widgets::ExpandedTarget::Base;
                    self.expanded_target = pending;
                    if self.expanded && was_base != now_base {
                        self.xiaoyu.on_expanded_changed(now_base);
                    }
                }
                let side_mode = cfg.island_position.is_side();
                let widgets_visible = !side_mode && crate::widgets::has_any_visible_widget(cfg);
                let standalone_widgets = widgets_visible
                    && !media.has_session
                    && !self.xiaoyu.is_visible()
                    && cfg.idle_content == IdleContent::Blank;
                let pages = build_expanded_pages(
                    cfg,
                    media,
                    side_mode,
                    standalone_widgets,
                    self.expanded_target,
                );
                let cur_idx =
                    current_expanded_page_index(&pages, self.expanded_target, media);
                let Some(next_page) = step_expanded_page(&pages, cur_idx, dir) else {
                    return IslandEvent::None;
                };
                if let Some(cur_rect) = self.current_pill_screen_rect() {
                    self.expand_hover_bridge = Some(match self.expand_hover_bridge {
                        Some(prev) => RECT {
                            left: prev.left.min(cur_rect.left),
                            top: prev.top.min(cur_rect.top),
                            right: prev.right.max(cur_rect.right),
                            bottom: prev.bottom.max(cur_rect.bottom),
                        },
                        None => cur_rect,
                    });
                }
                self.dirty = true;
                match next_page {
                    ExpandedPage::MediaSession(source_id) => {
                        if self.expanded_target != crate::widgets::ExpandedTarget::Base {
                            self.base_anchor_dx = None;
                        }
                        let need_smtc = !source_id.is_empty()
                            && !source_id.eq_ignore_ascii_case(&media.app_id);
                        self.pager.start_transition(
                            dir,
                            media,
                            self.expanded_target,
                            crate::widgets::ExpandedTarget::Base,
                            need_smtc,
                        );
                        if need_smtc {
                            IslandEvent::SelectSession(source_id.clone())
                        } else {
                            IslandEvent::None
                        }
                    }
                    ExpandedPage::Idle => {
                        if self.expanded_target != crate::widgets::ExpandedTarget::Base {
                            self.base_anchor_dx = None;
                        }
                        self.pager.start_transition(
                            dir,
                            media,
                            self.expanded_target,
                            crate::widgets::ExpandedTarget::Base,
                            false,
                        );
                        IslandEvent::None
                    }
                    ExpandedPage::Widget(wk) => {
                        self.base_anchor_dx = None;
                        self.pager.start_transition(
                            dir,
                            media,
                            self.expanded_target,
                            crate::widgets::ExpandedTarget::Widget(*wk),
                            false,
                        );
                        IslandEvent::None
                    }
                }
            }
            HitTarget::AlbumArt => {
                if media.has_session && !media.app_id.trim().is_empty() {
                    logger::info(
                        "UI",
                        &format!("Clicked album art -> activating '{}' ({})", media.source_app, media.app_id),
                    );
                    crate::toast::activate_media_source(
                        &media.app_id,
                        &media.source_app,
                        &media.title,
                        &media.artist,
                    );
                }
                IslandEvent::None
            }
            HitTarget::Clipboard(clip_hit) => {
                use crate::clipboard::ClipboardFilter;
                use crate::widgets::ClipboardHit;
                let set_filter = |this: &mut Self, next: ClipboardFilter| {
                    let prev_cat = this.clipboard_filter.category_tab_index();
                    let next_cat = next.category_tab_index();
                    this.clipboard_filter = next;
                    this.clipboard_scroll = 0;
                    if let Some(target_idx) = next_cat {
                        this.clipboard_cat_pos.set_target(target_idx);
                        if prev_cat.is_none() || !this.motion_enabled {
                            this.clipboard_cat_pos.snap_to_target();
                        }
                        this.clipboard_cat_alpha.set_target(1.0);
                        if !this.motion_enabled {
                            this.clipboard_cat_alpha.snap_to_target();
                        }
                    } else {
                        this.clipboard_cat_alpha.set_target(0.0);
                        if !this.motion_enabled {
                            this.clipboard_cat_alpha.snap_to_target();
                        }
                    }
                    this.dirty = true;
                };
                match clip_hit {
                    ClipboardHit::FilterAll => {
                        set_filter(self, ClipboardFilter::All);
                        IslandEvent::None
                    }
                    ClipboardHit::FilterPinned => {
                        set_filter(self, ClipboardFilter::Pinned);
                        IslandEvent::None
                    }
                    ClipboardHit::FilterImage => {
                        set_filter(self, ClipboardFilter::Image);
                        IslandEvent::None
                    }
                    ClipboardHit::FilterLink => {
                        set_filter(self, ClipboardFilter::Link);
                        IslandEvent::None
                    }
                    ClipboardHit::FilterPassword => {
                        set_filter(self, ClipboardFilter::Password);
                        IslandEvent::None
                    }
                    ClipboardHit::ClearUnpinned => {
                        if self.clipboard_store.clear_unpinned() {
                            self.clipboard_scroll = 0;
                            self.widget_monitor
                                .set_clipboard_snapshot(self.clipboard_store.snapshot().clone());
                        }
                        IslandEvent::None
                    }
                    ClipboardHit::CopyItem(id) => {
                        if self.clipboard_store.copy_entry_by_id(id) {
                            self.widget_monitor
                                .set_clipboard_snapshot(self.clipboard_store.snapshot().clone());
                            if cfg.clipboard_auto_paste {
                                crate::clipboard::send_ctrl_v();
                            }
                        }
                        IslandEvent::None
                    }
                    ClipboardHit::PinItem(id) => {
                        if self.clipboard_store.toggle_pin_by_id(id) {
                            self.widget_monitor
                                .set_clipboard_snapshot(self.clipboard_store.snapshot().clone());
                            return IslandEvent::SaveClipboardPinned(
                                self.clipboard_store.export_pinned(),
                            );
                        }
                        IslandEvent::None
                    }
                    ClipboardHit::DeleteItem(id) => {
                        if let Some(was_pinned) = self.clipboard_store.delete_by_id(id) {
                            self.widget_monitor
                                .set_clipboard_snapshot(self.clipboard_store.snapshot().clone());
                            if was_pinned {
                                return IslandEvent::SaveClipboardPinned(
                                    self.clipboard_store.export_pinned(),
                                );
                            }
                        }
                        IslandEvent::None
                    }
                    ClipboardHit::None => IslandEvent::None,
                }
            }
            HitTarget::Calendar(cal_hit) => {
                use crate::calendar::CalendarViewMode;
                use crate::widgets::CalendarHit;
                match cal_hit {
                    CalendarHit::DrillUp => {
                        self.calendar_view_mode = match self.calendar_view_mode {
                            CalendarViewMode::Day => CalendarViewMode::Month,
                            CalendarViewMode::Month => CalendarViewMode::Year,
                            CalendarViewMode::Year => CalendarViewMode::Year,
                        };
                        self.dirty = true;
                        IslandEvent::None
                    }
                    CalendarHit::PrevPage => {
                        match self.calendar_view_mode {
                            CalendarViewMode::Day => {
                                self.calendar_view_ym = crate::calendar::shift_month(
                                    self.calendar_view_ym.0,
                                    self.calendar_view_ym.1,
                                    -1,
                                );
                            }
                            CalendarViewMode::Month => {
                                self.calendar_view_ym.0 = (self.calendar_view_ym.0 - 1).clamp(1900, 2200);
                            }
                            CalendarViewMode::Year => {
                                self.calendar_view_ym.0 = (self.calendar_view_ym.0 - 12).clamp(1900, 2200);
                            }
                        }
                        self.calendar_scroll = 0;
                        self.dirty = true;
                        IslandEvent::None
                    }
                    CalendarHit::NextPage => {
                        match self.calendar_view_mode {
                            CalendarViewMode::Day => {
                                self.calendar_view_ym = crate::calendar::shift_month(
                                    self.calendar_view_ym.0,
                                    self.calendar_view_ym.1,
                                    1,
                                );
                            }
                            CalendarViewMode::Month => {
                                self.calendar_view_ym.0 = (self.calendar_view_ym.0 + 1).clamp(1900, 2200);
                            }
                            CalendarViewMode::Year => {
                                self.calendar_view_ym.0 = (self.calendar_view_ym.0 + 12).clamp(1900, 2200);
                            }
                        }
                        self.calendar_scroll = 0;
                        self.dirty = true;
                        IslandEvent::None
                    }
                    CalendarHit::Today => {
                        let (y, m, d, _) = crate::calendar::local_now();
                        self.calendar_view_mode = CalendarViewMode::Day;
                        self.calendar_view_ym = (y, m);
                        self.calendar_selected_ymd = (y, m, d);
                        self.calendar_scroll = 0;
                        self.dirty = true;
                        IslandEvent::None
                    }
                    CalendarHit::SelectYear(year) => {
                        self.calendar_view_ym.0 = year.clamp(1900, 2200);
                        self.calendar_view_mode = CalendarViewMode::Month;
                        self.dirty = true;
                        IslandEvent::None
                    }
                    CalendarHit::SelectMonth(month) => {
                        self.calendar_view_ym.1 = month.clamp(1, 12);
                        self.calendar_view_mode = CalendarViewMode::Day;
                        self.dirty = true;
                        IslandEvent::None
                    }
                    CalendarHit::SelectDay(day) => {
                        self.calendar_selected_ymd =
                            (self.calendar_view_ym.0, self.calendar_view_ym.1, day);
                        self.calendar_scroll = 0;
                        self.dirty = true;
                        IslandEvent::None
                    }
                    CalendarHit::ToggleDone(id) => {
                        let (y, m, d) = self.calendar_selected_ymd;
                        IslandEvent::ToggleCalendarDone {
                            id,
                            date_key: crate::calendar::format_ymd(y, m, d),
                        }
                    }
                    CalendarHit::None => IslandEvent::None,
                }
            }
            HitTarget::Clock(clock_hit) => {
                use crate::clock::{AlarmItem, ClockTab, ALARM_LABEL_PRESETS};
                use crate::widgets::{ClockAlarmEditor, ClockHit};
                match clock_hit {
                    ClockHit::SelectTab(tab) => {
                        self.clock_tab = tab;
                        self.clock_scroll = 0;
                        self.clock_city_picker = false;
                        self.clock_alarm_editor = None;
                        self.widget_monitor.set_clock_active_tab(tab);
                        self.dirty = true;
                        IslandEvent::None
                    }
                    ClockHit::StopRinging => {
                        self.widget_monitor.clock_service_mut().stop_ringing();
                        self.dirty = true;
                        IslandEvent::None
                    }
                    ClockHit::SnoozeRinging => {
                        self.widget_monitor.clock_service_mut().snooze_ringing();
                        self.dirty = true;
                        IslandEvent::None
                    }
                    ClockHit::ToggleCityPicker => {
                        self.clock_city_picker = !self.clock_city_picker;
                        self.clock_scroll = 0;
                        self.dirty = true;
                        IslandEvent::None
                    }
                    ClockHit::AddCity(cid) => {
                        let mut cities = cfg.clock_world_cities.clone();
                        if let Some(pos) = cities.iter().position(|c| c == cid) {
                            cities.remove(pos);
                        } else {
                            cities.push(cid.to_string());
                        }
                        self.dirty = true;
                        IslandEvent::SaveClockWorldCities(cities)
                    }
                    ClockHit::RemoveCity(idx) => {
                        let mut cities = cfg.clock_world_cities.clone();
                        if idx < cities.len() {
                            cities.remove(idx);
                            self.clock_scroll = self.clock_scroll.min(cities.len().saturating_sub(3));
                            self.dirty = true;
                            IslandEvent::SaveClockWorldCities(cities)
                        } else {
                            IslandEvent::None
                        }
                    }
                    ClockHit::SetDefaultCity(cid) => {
                        let next = if cfg.clock_default_city == cid {
                            String::new()
                        } else {
                            cid.to_string()
                        };
                        self.dirty = true;
                        IslandEvent::SaveClockDefaultCity(next)
                    }
                    ClockHit::AlarmNew => {
                        let ck = &self.widget_monitor.snapshot().clock;
                        let next_min = (ck.local_minute + 5) % 60;
                        let next_hr = if ck.local_minute + 5 >= 60 { (ck.local_hour + 1) % 24 } else { ck.local_hour };
                        self.clock_alarm_editor = Some(ClockAlarmEditor {
                            editing_id: None,
                            hour: next_hr,
                            minute: next_min,
                            repeat_mask: 0,
                            label: "闹钟".to_string(),
                        });
                        self.dirty = true;
                        IslandEvent::None
                    }
                    ClockHit::AlarmToggle(id) => {
                        let mut alarms = cfg.clock_alarms.clone();
                        if let Some(a) = alarms.iter_mut().find(|a| a.id == id) {
                            a.enabled = !a.enabled;
                            self.dirty = true;
                            IslandEvent::SaveClockAlarms(alarms)
                        } else {
                            IslandEvent::None
                        }
                    }
                    ClockHit::AlarmEdit(id) => {
                        if let Some(a) = cfg.clock_alarms.iter().find(|a| a.id == id) {
                            self.clock_alarm_editor = Some(ClockAlarmEditor {
                                editing_id: Some(a.id),
                                hour: a.hour,
                                minute: a.minute,
                                repeat_mask: a.repeat_mask,
                                label: a.label.clone(),
                            });
                            self.dirty = true;
                        }
                        IslandEvent::None
                    }
                    ClockHit::AlarmEdHourUp => {
                        if let Some(ed) = &mut self.clock_alarm_editor {
                            ed.hour = (ed.hour + 1) % 24;
                            self.dirty = true;
                        }
                        IslandEvent::None
                    }
                    ClockHit::AlarmEdHourDown => {
                        if let Some(ed) = &mut self.clock_alarm_editor {
                            ed.hour = (ed.hour + 23) % 24;
                            self.dirty = true;
                        }
                        IslandEvent::None
                    }
                    ClockHit::AlarmEdMinUp => {
                        if let Some(ed) = &mut self.clock_alarm_editor {
                            ed.minute = (ed.minute + 1) % 60;
                            self.dirty = true;
                        }
                        IslandEvent::None
                    }
                    ClockHit::AlarmEdMinDown => {
                        if let Some(ed) = &mut self.clock_alarm_editor {
                            ed.minute = (ed.minute + 59) % 60;
                            self.dirty = true;
                        }
                        IslandEvent::None
                    }
                    ClockHit::AlarmEdWeekday(bit) => {
                        if let Some(ed) = &mut self.clock_alarm_editor {
                            if bit < 7 {
                                ed.repeat_mask ^= 1u8 << bit;
                                self.dirty = true;
                            }
                        }
                        IslandEvent::None
                    }
                    ClockHit::AlarmEdNextLabel => {
                        if let Some(ed) = &mut self.clock_alarm_editor {
                            let cur_idx = ALARM_LABEL_PRESETS.iter().position(|&p| p == ed.label).unwrap_or(0);
                            let next = ALARM_LABEL_PRESETS[(cur_idx + 1) % ALARM_LABEL_PRESETS.len()];
                            ed.label = next.to_string();
                            self.dirty = true;
                        }
                        IslandEvent::None
                    }
                    ClockHit::AlarmEdSave => {
                        if let Some(ed) = self.clock_alarm_editor.take() {
                            let mut alarms = cfg.clock_alarms.clone();
                            if let Some(eid) = ed.editing_id {
                                if let Some(a) = alarms.iter_mut().find(|a| a.id == eid) {
                                    a.hour = ed.hour;
                                    a.minute = ed.minute;
                                    a.repeat_mask = ed.repeat_mask;
                                    a.label = ed.label;
                                    a.enabled = true;
                                }
                            } else {
                                let new_id = alarms.iter().map(|a| a.id).max().unwrap_or(0) + 1;
                                alarms.push(AlarmItem {
                                    id: new_id,
                                    hour: ed.hour,
                                    minute: ed.minute,
                                    enabled: true,
                                    repeat_mask: ed.repeat_mask,
                                    label: ed.label,
                                });
                            }
                            alarms.sort_by_key(|a| (a.hour, a.minute, a.id));
                            self.dirty = true;
                            IslandEvent::SaveClockAlarms(alarms)
                        } else {
                            IslandEvent::None
                        }
                    }
                    ClockHit::AlarmEdCancel => {
                        self.clock_alarm_editor = None;
                        self.dirty = true;
                        IslandEvent::None
                    }
                    ClockHit::AlarmEdDelete => {
                        if let Some(ed) = self.clock_alarm_editor.take() {
                            if let Some(eid) = ed.editing_id {
                                let mut alarms = cfg.clock_alarms.clone();
                                alarms.retain(|a| a.id != eid);
                                self.dirty = true;
                                IslandEvent::SaveClockAlarms(alarms)
                            } else {
                                IslandEvent::None
                            }
                        } else {
                            IslandEvent::None
                        }
                    }
                    ClockHit::StopwatchToggle => {
                        self.widget_monitor.clock_service_mut().stopwatch_toggle();
                        self.clock_tab = ClockTab::Stopwatch;
                        self.dirty = true;
                        IslandEvent::None
                    }
                    ClockHit::StopwatchLapReset => {
                        self.widget_monitor.clock_service_mut().stopwatch_lap_or_reset();
                        self.clock_scroll = 0;
                        self.dirty = true;
                        IslandEvent::None
                    }
                    ClockHit::TimerSelectMode(mode) => {
                        self.widget_monitor.clock_service_mut().set_timer_mode(
                            mode,
                            cfg.clock_pomo_focus_min,
                            cfg.clock_pomo_short_break_min,
                            cfg.clock_pomo_long_break_min,
                        );
                        self.dirty = true;
                        IslandEvent::None
                    }
                    ClockHit::TimerPresetSecs(secs) => {
                        self.widget_monitor.clock_service_mut().set_countdown_seconds(secs);
                        self.dirty = true;
                        IslandEvent::None
                    }
                    ClockHit::TimerAdjustSecs(delta) => {
                        self.widget_monitor.clock_service_mut().adjust_countdown_seconds(delta);
                        self.dirty = true;
                        IslandEvent::None
                    }
                    ClockHit::TimerToggle => {
                        self.widget_monitor.clock_service_mut().timer_toggle(
                            cfg.clock_pomo_focus_min,
                            cfg.clock_pomo_short_break_min,
                            cfg.clock_pomo_long_break_min,
                        );
                        self.dirty = true;
                        IslandEvent::None
                    }
                    ClockHit::TimerReset => {
                        self.widget_monitor.clock_service_mut().timer_reset(
                            cfg.clock_pomo_focus_min,
                            cfg.clock_pomo_short_break_min,
                            cfg.clock_pomo_long_break_min,
                        );
                        self.dirty = true;
                        IslandEvent::None
                    }
                    ClockHit::PomoSelectPhase(phase) => {
                        self.widget_monitor.clock_service_mut().set_pomo_phase(
                            phase,
                            cfg.clock_pomo_focus_min,
                            cfg.clock_pomo_short_break_min,
                            cfg.clock_pomo_long_break_min,
                        );
                        self.dirty = true;
                        IslandEvent::None
                    }
                    ClockHit::PomoSkipPhase => {
                        self.widget_monitor.clock_service_mut().skip_pomo_phase(
                            cfg.clock_pomo_focus_min,
                            cfg.clock_pomo_short_break_min,
                            cfg.clock_pomo_long_break_min,
                        );
                        self.dirty = true;
                        IslandEvent::None
                    }
                    ClockHit::None => IslandEvent::None,
                }
            }
            HitTarget::AiQuota(ai_hit) => {
                use crate::ai_monitor::AiExpandedStyle;
                use crate::widgets::AiQuotaHit;
                match ai_hit {
                    AiQuotaHit::SelectPlatform(idx) => {
                        let _ = self.widget_monitor.ai_service_mut().select_platform(idx);
                        self.widget_monitor.sync_ai_snapshot_now();
                        self.dirty = true;
                        if cfg.ai_quota_expanded_style == AiExpandedStyle::OverviewList {
                            IslandEvent::SetAiExpandedStyle(AiExpandedStyle::DetailCards)
                        } else {
                            IslandEvent::None
                        }
                    }
                    AiQuotaHit::SelectGroup(idx) => {
                        let _ = self.widget_monitor.ai_service_mut().select_group(idx);
                        self.widget_monitor.sync_ai_snapshot_now();
                        self.dirty = true;
                        IslandEvent::None
                    }
                    AiQuotaHit::ToggleLayout => {
                        let next = match cfg.ai_quota_expanded_style {
                            AiExpandedStyle::DetailCards => AiExpandedStyle::OverviewList,
                            AiExpandedStyle::OverviewList => AiExpandedStyle::DetailCards,
                        };
                        self.dirty = true;
                        IslandEvent::SetAiExpandedStyle(next)
                    }
                    AiQuotaHit::Refresh => {
                        self.widget_monitor
                            .trigger_ai_refresh(cfg.ai_quota_refresh_secs as u64);
                        self.dirty = true;
                        IslandEvent::None
                    }
                    AiQuotaHit::None => IslandEvent::None,
                }
            }
            HitTarget::FileRelay(fh) => {
                use crate::widgets::FileRelayHit;
                match fh {
                    FileRelayHit::Collapse => {
                        let mut pt = POINT::default();
                        unsafe {
                            if GetCursorPos(&mut pt).is_ok() {
                                self.collapse_cursor_anchor = Some((pt.x, pt.y));
                            }
                        }
                        self.set_expanded_with_reason(false, "file_relay_manual_collapse");
                        self.dirty = true;
                        IslandEvent::None
                    }
                    FileRelayHit::ClearAll => {
                        if self.file_relay_store.clear() {
                            self.file_relay_scroll = 0;
                            self.renderer.release_file_relay_icons();
                            self.widget_monitor
                                .set_file_relay_snapshot(self.file_relay_store.snapshot());
                            self.dirty = true;
                        }
                        IslandEvent::None
                    }
                    FileRelayHit::RemoveItem(id) => {
                        if self.file_relay_store.remove_id(id) {
                            let rows = (self.file_relay_store.len() + 3) / 4;
                            let max_s = rows.saturating_sub(2);
                            self.file_relay_scroll = self.file_relay_scroll.min(max_s);
                            if self.file_relay_store.is_empty() {
                                self.renderer.release_file_relay_icons();
                            }
                            self.widget_monitor
                                .set_file_relay_snapshot(self.file_relay_store.snapshot());
                            self.dirty = true;
                        }
                        IslandEvent::None
                    }
                    FileRelayHit::DragItem(_) | FileRelayHit::DragAll | FileRelayHit::None => {
                        IslandEvent::None
                    }
                }
            }
            HitTarget::PillBody => {
                let pill_cx = self.renderer.layout.pill.x + self.renderer.layout.pill.w * 0.5;
                if !self.expanded {
                    let widget = (!cfg.island_position.is_side())
                        .then(|| {
                            self.renderer
                                .layout
                                .widget_at(lx, ly)
                                .filter(|&wk| cfg.can_direct_expand_widget(wk))
                        })
                        .flatten();
                    if let Some(wk) = widget {
                        self.base_anchor_dx = None;
                        self.expanded_target = crate::widgets::ExpandedTarget::Widget(wk);
                        self.set_expanded(true);
                    } else if !self.last_standalone_widgets {
                        self.base_anchor_dx = Some(lx - pill_cx);
                        self.expanded_target = crate::widgets::ExpandedTarget::Base;
                        self.set_expanded(true);
                    }
                } else if !cfg.island_position.is_side() && self.has_attached_alert() {
                    let _ = self.dismiss_toast();
                    self.dismiss_attached_banner();
                    if !self.last_standalone_widgets
                        && self.expanded_target != crate::widgets::ExpandedTarget::Base
                    {
                        self.base_anchor_dx = Some(lx - pill_cx);
                        self.switch_attached_expanded_target(
                            crate::widgets::ExpandedTarget::Base,
                            cfg,
                            media,
                        );
                    }
                } else if !cfg.island_position.is_side()
                    && !self.last_standalone_widgets
                    && self.expanded_target != crate::widgets::ExpandedTarget::Base
                {
                    self.base_anchor_dx = Some(lx - pill_cx);
                    self.switch_attached_expanded_target(
                        crate::widgets::ExpandedTarget::Base,
                        cfg,
                        media,
                    );
                } else if !self.is_file_relay_sticky_expanded(cfg) {
                    self.set_expanded(false);
                }
                IslandEvent::None
            }
            _ => IslandEvent::None,
        }
    }

    pub fn on_rbutton_up(&mut self) -> IslandEvent {
        let mut pt = POINT::default();
        unsafe {
            let _ = GetCursorPos(&mut pt);
        }
        IslandEvent::ShowContextMenu(pt.x, pt.y)
    }

    pub fn tick_and_render(
        &mut self,
        gpu: &GpuContext,
        cfg: &AppConfig,
        media: &MediaSnapshot,
        spectrum_levels: [f32; SPECTRUM_BANDS],
        lyric_track: Option<&LyricTrack>,
    ) {
        let font_gen = crate::gfx::ui_font_generation();
        if self.font_gen != font_gen {
            let rebuilt = IslandRenderer::new(gpu, &self.dc, self.dpi);
            if let Ok(renderer) = rebuilt {
                self.font_gen = font_gen;
                self.renderer = renderer;
                self.dirty = true;
            }
        }
        let side = Side::from_position(cfg.island_position);
        let side_mode = side.is_some();
        if self.last_target_monitor_id != cfg.target_monitor_id {
            self.sync_target_monitor(gpu, cfg, true);
        }
        if self.last_position != cfg.island_position {
            let changed_layout = self.last_position.is_side() != side_mode;
            self.last_position = cfg.island_position;
            self.hover_enter_at = None;
            self.hover_leave_at = None;
            self.expand_hover_bridge = None;
            self.collapse_cursor_anchor = None;
            self.pointer_inside_pill = false;
            self.hover_target = HitTarget::None;
            self.side_lyric_scroll_since = None;
            self.bridge_outline = None;
            self.anim_rgn_bounds = None;
            self.anim_capture_bounds = None;
            self.last_capture_bounds = None;
            self.clear_closing_attached();
            self.toast_hover_paused_rem = None;
            self.hover_switch_target = None;
            self.pending_hover_switch = None;
            self.base_anchor_dx = None;
            if changed_layout {
                let (w, h) = canvas_dimensions(cfg.island_position);
                self.resize_surface(gpu, self.dpi, w, h);
                self.lyric_outgoing = LyricSlotOwned::Empty;
                self.lyric_transitioning = false;
            }
            self.reposition_on_active_monitor();
            self.dirty = true;
        }
        self.refresh_fullscreen(cfg);
        self.sync_mouse_passthrough_style(self.effective_mouse_passthrough(cfg));
        self.apply_scale(gpu, cfg);
        if self.needs_gpu_recovery {
            return;
        }
        // 悬停在附着通知上时暂停倒计时，移出后至少保留 800ms 宽限。
        let now_check = Instant::now();
        if !side_mode && self.active_toast.is_some() {
            if self.hover_target == HitTarget::AttachedToast {
                if self.toast_hover_paused_rem.is_none() {
                    let rem = self
                        .toast_expires_at
                        .map(|exp| exp.saturating_duration_since(now_check))
                        .unwrap_or(Duration::from_millis(800))
                        .max(Duration::from_millis(800));
                    self.toast_hover_paused_rem = Some(rem);
                }
                self.toast_expires_at = None;
            } else if let Some(rem) = self.toast_hover_paused_rem.take() {
                self.toast_expires_at = Some(now_check + rem);
            }
        } else {
            self.toast_hover_paused_rem = None;
        }
        if let Some(exp) = self.toast_expires_at {
            if now_check >= exp {
                let _ = self.dismiss_toast();
            }
        }
        if let Some(exp) = self.banner_expires_at {
            if now_check >= exp {
                if !side_mode {
                    self.dismiss_attached_banner();
                } else {
                    self.pending_banner=None;
                    self.banner_fade_from=self.banner_opacity;
                    self.banner_phase=1;
                    self.banner_phase_at=Instant::now();
                    self.banner_expires_at = None;
                    self.dirty = true;
                }
            }
        }
        if self.banner_phase != 0 {
            let duration=if self.motion_enabled { 0.16 } else { 0.001 };
            let u=(self.banner_phase_at.elapsed().as_secs_f32()/duration).clamp(0.0,1.0);
            let eased=u*u*(3.0-2.0*u);
            self.banner_opacity=if self.banner_phase==1 { self.banner_fade_from*(1.0-eased) } else { eased };
            if u>=1.0 {
                if self.banner_phase==1 {
                    self.banner_min_width=self.pending_banner_min_width;
                    self.active_banner=self.pending_banner.take();
                    self.banner_expires_at=self.active_banner.as_ref().map(|b| Instant::now()+Duration::from_millis(b.duration_ms()));
                    if self.active_banner.is_none() && self.active_toast.is_none()
                        && !cfg.auto_hide_action.allows_media_visibility(media.has_session,media.is_playing) {
                        self.banner_phase=0;
                        self.banner_opacity=1.0;
                    } else { self.banner_phase=2; }
                    self.banner_phase_at=Instant::now();
                } else { self.banner_phase=0; self.banner_opacity=1.0; }
            }
            self.dirty=true;
        }
        self.apply_config_visibility(cfg, media);
        self.renderer.expire_blur_surface();
        if !self.is_visible {
            self.set_frame_timer(0);
            self.current_fps = 0.0;
            self.trim_if_idle(gpu);
            return;
        }

        let now = Instant::now();
        let dt = (now - self.last_frame_at).as_secs_f32().clamp(0.0005, 0.05);
        self.last_frame_at = now;

        if let Some((next_hover, base_dx)) = self.pending_hover_switch.take() {
            if self.expanded && !side_mode && !self.has_attached_alert() {
                self.base_anchor_dx = base_dx;
                self.switch_attached_expanded_target(next_hover, cfg, media);
            }
        }
        let allow_blur = self.motion_enabled && cfg.transition_blur && !cfg.performance_mode;
        if !self.expanded
            || self.active_toast.is_some()
            || self.active_banner.is_some()
        {
            self.pager.cancel();
        }
        let pager_active = self.pager.update(dt, media, allow_blur);
        if let Some(new_target) = self.pager.take_committed_target() {
            let was_base = self.expanded_target == crate::widgets::ExpandedTarget::Base;
            let now_base = new_target == crate::widgets::ExpandedTarget::Base;
            self.expanded_target = new_target;
            if self.expanded && was_base != now_base {
                self.xiaoyu.on_expanded_changed(now_base);
            }
            self.dirty = true;
        }
        let frozen_outgoing = self.pager.outgoing_clone();
        let displayed_media = frozen_outgoing.as_deref().unwrap_or(media);
        let displayed_target = self.pager.displayed_target(self.expanded_target);

        let revision = displayed_media.has_session.then_some(displayed_media.track_revision);
        let previous_pulse = self.track_blur_pulse;
        self.track_blur_pulse = if !allow_blur || revision.is_none() || pager_active {
            0.0
        } else if self.last_track_revision.is_some() && self.last_track_revision != revision {
            1.0
        } else {
            (previous_pulse - dt * 3.6).max(0.0)
        };
        self.last_track_revision = revision;
        self.dirty |= previous_pulse != self.track_blur_pulse;

        let art_changed = self.renderer.sync_album_art(&self.dc, displayed_media);
        let previous_transition = self.cover_transition;
        self.cover_transition = if !allow_blur || !displayed_media.has_session || pager_active {
            0.0
        } else if art_changed {
            1.0
        } else {
            (previous_transition - dt * 6.0).max(0.0)
        };
        self.dirty |= art_changed || previous_transition != self.cover_transition;

        let live_matched_lyric = lyric_track.filter(|t| {
            cfg.lyrics_enabled
                && media.has_session
                && t.track_revision == media.track_revision
                && track_key_matches(&t.track_key, media)
        });
        let lyric_pos_secs = self.lyric_timeline.advance(media, live_matched_lyric);
        let matched_lyric_track = live_matched_lyric.filter(|t| {
            displayed_media.has_session
                && t.track_revision == displayed_media.track_revision
                && (frozen_outgoing.is_none() || track_key_matches(&t.track_key, displayed_media))
        });
        let next_cue = matched_lyric_track.map_or(LyricDisplayCue::None, |t| {
            t.display_cue_at_with_options(
                lyric_pos_secs,
                cfg.lyrics_offset_secs as f64,
                cfg.word_by_word_lyrics,
                cfg.dual_line_lyrics && !side_mode,
            )
        });

        let mut lyric_just_started = false;
        let effective_transition = cfg.effective_lyric_transition();
        let lyric_lane_visible = !side_mode
            || (self.expanded && self.active_toast.is_none() && self.active_banner.is_none());

        if let Some(track) = matched_lyric_track {
            self.lyric_countdown_remaining = match next_cue {
                LyricDisplayCue::Countdown { remaining_secs } => remaining_secs,
                _ => 0.0,
            };
            self.lyric_karaoke_scan = match next_cue {
                LyricDisplayCue::Line { karaoke_scan, .. } => karaoke_scan,
                _ => None,
            };
            let next_secondary = match next_cue {
                LyricDisplayCue::Line { secondary, .. } => secondary,
                _ => None,
            };
            let changed_track = displayed_media.track_revision != self.lyric_track_rev
                || self.lyric_track_key != track.track_key;
            let secondary_changed = self.lyric_secondary.as_deref() != next_secondary;
            if changed_track || !self.lyric_current.matches_cue(&next_cue) || secondary_changed {
                let line_changed = changed_track || !self.lyric_current.matches_cue(&next_cue);
                let prev_secondary = std::mem::replace(
                    &mut self.lyric_secondary,
                    next_secondary.map(str::to_owned),
                );
                if line_changed {
                    self.side_lyric_scroll_since = None;
                    let next_slot = match next_cue {
                        LyricDisplayCue::None => LyricSlotOwned::Empty,
                        LyricDisplayCue::Line { text, .. } => LyricSlotOwned::Text(text.to_owned()),
                        LyricDisplayCue::Countdown { .. } => LyricSlotOwned::Countdown,
                    };
                    let prev = std::mem::replace(&mut self.lyric_current, next_slot);
                    if changed_track {
                        self.lyric_track_rev = displayed_media.track_revision;
                        self.lyric_track_key.clone_from(&track.track_key);
                    }
                    if !changed_track
                        && lyric_lane_visible
                        && self.motion_enabled
                        && (!prev.is_empty() || !self.lyric_current.is_empty())
                    {
                        self.lyric_outgoing = prev;
                        self.lyric_outgoing_secondary = prev_secondary;
                        let stiffness = if effective_transition == LyricTransition::Blur {
                            180.0
                        } else {
                            210.0
                        };
                        self.lyric_transition_min_secs = if matches!(
                            effective_transition,
                            LyricTransition::SlideWave | LyricTransition::SlideWaveBlur
                        ) {
                            wave_transition_duration_secs(
                                self.lyric_outgoing.char_count(),
                                self.lyric_current.char_count(),
                            )
                        } else {
                            LYRIC_TRANSITION_MIN_SECS
                        };
                        self.lyric_slide_spring = Spring::new(0.0, stiffness, 0.0);
                        self.lyric_slide_spring.set_target(1.0);
                        self.lyric_elapsed = 0.0;
                        self.lyric_transitioning = true;
                        lyric_just_started = true;
                    } else {
                        self.lyric_outgoing = LyricSlotOwned::Empty;
                        self.lyric_outgoing_secondary = None;
                        self.lyric_transitioning = false;
                        self.lyric_slide_spring.snap_to_target();
                        self.lyric_elapsed = 1.0;
                    }
                }
                self.dirty |= lyric_lane_visible;
            }
        } else {
            if !self.lyric_current.is_empty()
                || !self.lyric_outgoing.is_empty()
                || self.lyric_secondary.is_some()
                || self.lyric_transitioning
            {
                self.lyric_current = LyricSlotOwned::Empty;
                self.lyric_outgoing = LyricSlotOwned::Empty;
                self.lyric_secondary = None;
                self.lyric_outgoing_secondary = None;
                self.lyric_transitioning = false;
                self.lyric_slide_spring.snap_to_target();
                self.lyric_elapsed = 1.0;
                self.lyric_countdown_remaining = 0.0;
                self.lyric_karaoke_scan = None;
                self.dirty |= lyric_lane_visible;
            }
            self.lyric_track_rev = displayed_media.track_revision;
            self.lyric_track_key.clear();
        }

        if side_mode && !self.expanded && self.lyric_transitioning {
            self.lyric_transitioning = false;
            self.lyric_outgoing = LyricSlotOwned::Empty;
        }

        if self.lyric_transitioning {
            let step_dt = if lyric_just_started { dt.min(0.008) } else { dt };
            let spring_active = self.lyric_slide_spring.update(step_dt, 0.0015);
            self.lyric_elapsed += step_dt;
            if !spring_active && self.lyric_elapsed >= self.lyric_transition_min_secs {
                self.lyric_transitioning = false;
                self.lyric_outgoing = LyricSlotOwned::Empty;
                self.lyric_slide_spring.snap_to_target();
            }
            self.dirty = true;
        }

        let monitor_width = self.monitor_w_px as f32 / (self.dpi / 96.0);
        let mon_w_dip = monitor_width.max(MIN_CANVAS_W_DIP);
        let has_active_lyric_slot = cfg.lyrics_enabled && !self.lyric_current.is_empty();
        if !side_mode && media.has_session && !media.title.trim().is_empty() {
            let _ = self.renderer.measure_compact_title_width(gpu, &media.title);
        }
        let was_xiaoyu_visible = self.xiaoyu.is_visible();
        if media.has_session || (side_mode && self.active_toast.is_some()) {
            if self.xiaoyu.is_visible() {
                self.xiaoyu.hide_immediately();
                self.renderer.release_xiaoyu_resources();
                self.dirty = true;
            }
        } else if cfg.shows_xiaoyu() {
            if !self.xiaoyu.is_visible() || self.xiaoyu.is_exiting() {
                self.xiaoyu.start_enter(XIAOYU_COMPACT_REST_W);
                self.dirty = true;
            }
        } else if self.xiaoyu.is_visible() && !self.xiaoyu.is_exiting() {
            self.xiaoyu.start_exit();
            self.dirty = true;
        }

        if self.xiaoyu.is_visible() {
            let st = unsafe { GetLocalTime() };
            if (!side_mode || self.active_banner.is_none()) && !self.xiaoyu.is_exiting() {
                self.xiaoyu.offer_context(&crate::xiaoyu::agent::AgentContext {
                    now, day: u32::from(st.wYear)*10000+u32::from(st.wMonth)*100+u32::from(st.wDay),
                    hour:st.wHour, minute:st.wMinute, config:cfg,
                    widgets:self.widget_monitor.snapshot(),media,
                });
            }
            let compact_stage_w = if !side_mode && !self.xiaoyu.is_exiting() {
                if let Some(greeting) = self.xiaoyu.compact_width_greeting() {
                    let gw = self.renderer.measure_xiaoyu_greeting_width(gpu, greeting);
                    (42.0 + gw + 14.0).clamp(XIAOYU_COMPACT_REST_W, 480.0)
                } else {
                    XIAOYU_COMPACT_REST_W
                }
            } else {
                XIAOYU_COMPACT_REST_W
            };
            self.xiaoyu
                .tick(dt, compact_stage_w, st.wHour, st.wMinute, self.expanded);
            if !self.xiaoyu.is_visible() && was_xiaoyu_visible {
                self.renderer.release_xiaoyu_resources();
            }
            self.dirty = true;
        }

        let (base_compact_width, compact_height, compact_radius) = if side_mode {
            (
                MINI_SIZE,
                side::compact_height(media.has_session && cfg.show_visualizer),
                MINI_RADIUS,
            )
        } else if media.has_session {
            let right_block = if cfg.show_visualizer { 32.0 } else { 8.0 };
            let lyric_right_edge = if cfg.show_visualizer {
                27.0 + LYRIC_GAP_RIGHT_VIZ
            } else {
                LYRIC_GAP_RIGHT_PLAIN
            };
            let dual_active = cfg.lyrics_enabled
                && cfg.dual_line_lyrics
                && matches!(self.lyric_current, LyricSlotOwned::Text(_))
                && self.lyric_secondary.is_some();
            let track_supports_dual = matched_lyric_track.is_some_and(|t| {
                t.lines.len() >= 2 || t.lines.iter().any(|l| l.translation.is_some())
            });
            let dual_height_active = dual_active
                || (cfg.lyrics_enabled
                    && cfg.dual_line_lyrics
                    && matches!(self.lyric_current, LyricSlotOwned::Countdown)
                    && track_supports_dual);
            let art_right = if dual_height_active { 32.0 } else { 24.0 };
            let width = match (&self.lyric_current, cfg.lyrics_enabled) {
                (LyricSlotOwned::Text(text), true) => {
                    let mut lyric_w = self.renderer.measure_compact_lyric_width(gpu, text);
                    if dual_active {
                        lyric_w *= 11.2 / 11.5;
                        if let Some(ref sec) = self.lyric_secondary {
                            let sec_w =
                                self.renderer.measure_compact_lyric_width(gpu, sec) * (8.6 / 11.5);
                            lyric_w = lyric_w.max(sec_w);
                        }
                    }
                    let natural_width = art_right + LYRIC_GAP_LEFT + lyric_w + lyric_right_edge;
                    natural_width.clamp(100.0, MAX_LYRIC_CANVAS_W_DIP - 32.0)
                }
                (LyricSlotOwned::Countdown, true) => {
                    let natural_width =
                        art_right + LYRIC_GAP_LEFT + LYRIC_COUNTDOWN_CONTENT_W + lyric_right_edge;
                    natural_width.max(100.0)
                }
                _ if cfg.show_compact_title && !media.title.trim().is_empty() => {
                    let title_w = self.renderer.measure_compact_title_width(gpu, &media.title);
                    let natural_width = 6.0 + 18.0 + 7.0 + title_w + 6.0 + right_block;
                    natural_width.clamp(100.0, (mon_w_dip - 24.0).max(200.0))
                }
                _ if cfg.show_visualizer => 96.0,
                _ => 72.0,
            };
            let h = if dual_height_active {
                crate::island::renderer::DUAL_LYRIC_COMPACT_H
            } else {
                COMPACT_PILL_H
            };
            (width, h, h * 0.5)
        } else if self.xiaoyu.is_visible() {
            let w = if !self.xiaoyu.is_exiting() {
                if let Some(greeting) = self.xiaoyu.compact_width_greeting() {
                    let gw = self.renderer.measure_xiaoyu_greeting_width(gpu, greeting);
                    (42.0 + gw + 14.0).clamp(XIAOYU_COMPACT_REST_W, 480.0)
                } else {
                    XIAOYU_COMPACT_REST_W
                }
            } else {
                XIAOYU_COMPACT_REST_W
            };
            (w, XIAOYU_COMPACT_H, XIAOYU_COMPACT_H * 0.5)
        } else if !side_mode && cfg.idle_content == IdleContent::Time {
            let w = self.renderer.measure_idle_clock_width(gpu, cfg);
            (w, 26.0, 13.0)
        } else {
            idle_pill_dimensions(cfg)
        };
        self.clipboard_store
            .sync_listener(self.hwnd, cfg.clipboard_widget_enabled);
        let clip_expanded_now = (self.expanded || self.closing_expanded)
            && self.expanded_target
                == crate::widgets::ExpandedTarget::Widget(crate::widgets::WidgetKind::Clipboard);
        if cfg.clipboard_widget_enabled && (!self.clipboard_was_enabled || (clip_expanded_now && !self.clipboard_was_expanded)) {
            if self
                .clipboard_store
                .sync_from_system(cfg.clipboard_max_items as usize)
            {
                self.widget_monitor
                    .set_clipboard_snapshot(self.clipboard_store.snapshot().clone());
                self.dirty = true;
            }
        } else if cfg.clipboard_widget_enabled
            && self
                .clipboard_store
                .enforce_limit(cfg.clipboard_max_items as usize)
        {
            self.widget_monitor
                .set_clipboard_snapshot(self.clipboard_store.snapshot().clone());
            self.dirty = true;
        }
        if !clip_expanded_now && self.clipboard_was_expanded {
            self.renderer.release_clipboard_thumbs();
        }
        self.clipboard_was_expanded = clip_expanded_now;
        self.clipboard_was_enabled = cfg.clipboard_widget_enabled;
        let relay_expanded_now = (self.expanded || self.closing_expanded)
            && self.expanded_target
                == crate::widgets::ExpandedTarget::Widget(crate::widgets::WidgetKind::FileRelay);
        if !relay_expanded_now && self.file_relay_was_expanded {
            self.renderer.release_file_relay_icons();
        }
        self.file_relay_was_expanded = relay_expanded_now;
        let widgets_visible = !side_mode && crate::widgets::has_any_visible_widget(cfg);
        if !self.expanded && self.morph_spring.value <= 0.01 && !self.closing_expanded {
            self.expanded_target = crate::widgets::ExpandedTarget::Base;
        } else if let crate::widgets::ExpandedTarget::Widget(wk) = self.expanded_target {
            let enabled = match wk {
                crate::widgets::WidgetKind::Resource => cfg.resource_widget_enabled,
                crate::widgets::WidgetKind::Network => cfg.network_widget_enabled,
                crate::widgets::WidgetKind::Weather => cfg.weather_widget_enabled,
                crate::widgets::WidgetKind::Clipboard => cfg.clipboard_widget_enabled,
                crate::widgets::WidgetKind::Battery => cfg.battery_widget_enabled,
                crate::widgets::WidgetKind::Calendar => cfg.calendar_widget_enabled,
                crate::widgets::WidgetKind::Clock => cfg.clock_widget_enabled,
                crate::widgets::WidgetKind::AiQuota => cfg.ai_quota_widget_enabled,
                crate::widgets::WidgetKind::FileRelay => cfg.file_relay_widget_enabled,
            };
            if side_mode || !enabled || !cfg.can_page_widget(wk) {
                self.expanded_target = crate::widgets::ExpandedTarget::Base;
            }
        }
        if widgets_visible && self.widget_monitor.poll(cfg, self.active_expanded_widget()) {
            self.dirty = true;
        }
        self.dispatch_due_calendar_reminders(cfg);
        self.dispatch_due_clock_alerts(cfg);
        let standalone_widgets = widgets_visible
            && !media.has_session
            && !self.xiaoyu.is_visible()
            && cfg.idle_content == IdleContent::Blank;
        self.last_standalone_widgets = standalone_widgets;
        let widget_widths = if widgets_visible {
            self.renderer
                .measure_compact_widget_widths(cfg, self.widget_monitor.snapshot())
        } else {
            [0.0; crate::widgets::WidgetKind::COUNT]
        };
        let (compact_width, widget_base_w) = if widgets_visible {
            if standalone_widgets {
                (
                    crate::widgets::measure_widgets_standalone_width_from(cfg, &widget_widths),
                    0.0,
                )
            } else {
                let ext =
                    crate::widgets::measure_widgets_extension_width_from(cfg, &widget_widths);
                let base = base_compact_width - if media.has_session { 0.0 } else { renderer::IDLE_WIDGET_RIGHT_TRIM };
                (
                    (base + ext).min(MAX_LYRIC_CANVAS_W_DIP - 16.0),
                    base,
                )
            }
        } else {
            (base_compact_width, base_compact_width)
        };
        let side_media_expanded =
            side_mode && self.expanded && media.has_session && self.active_toast.is_none();
        let side_canvas_limit = if side_mode {
            let render_limit = self.max_bitmap_px as f32 / (self.dpi / 96.0);
            monitor_width.min(render_limit)
        } else {
            0.0
        };
        let mut side_lyric_overflow = 0.0;
        let (expanded_width, expanded_h, expanded_r) = if side_mode {
            let width = if side_media_expanded {
                let content_w = match &self.lyric_current {
                    LyricSlotOwned::Text(text) => {
                        let w = self.renderer.measure_compact_lyric_width(gpu, text);
                        let visible_width =
                            side_canvas_limit - side_content_reserve(cfg.show_visualizer) - 4.0;
                        side_lyric_overflow = (w - visible_width).max(0.0);
                        w
                    }
                    LyricSlotOwned::Countdown => LYRIC_COUNTDOWN_CONTENT_W,
                    LyricSlotOwned::Empty => {
                        self.renderer.measure_compact_title_width(gpu, &media.title)
                    }
                };
                side_media_width(content_w, cfg.show_visualizer)
                    .min((side_canvas_limit - 2.0).max(MINI_SIZE))
            } else if let Some(headline) = self.xiaoyu.is_visible().then(|| Self::xiaoyu_headline(&self.xiaoyu))
            {
                82.0 + self.renderer.measure_xiaoyu_greeting_width(gpu, headline)
            } else {
                MINI_BLANK_EXPANDED_W
            };
            let height = if side_media_expanded {
                side::MINI_MEDIA_H
            } else {
                MINI_SIZE
            };
            (width, height, MINI_SIZE * 0.5)
        } else if self.expanded_target
            == crate::widgets::ExpandedTarget::Widget(crate::widgets::WidgetKind::Calendar)
        {
            let cw = (cfg.expanded_width * 1.18 * 1.5).clamp(520.0, (mon_w_dip - 32.0).max(520.0));
            (cw, 261.0, 28.0)
        } else if self.expanded_target
            == crate::widgets::ExpandedTarget::Widget(crate::widgets::WidgetKind::Clipboard)
            || self.expanded_target
                == crate::widgets::ExpandedTarget::Widget(crate::widgets::WidgetKind::Clock)
            || self.expanded_target
                == crate::widgets::ExpandedTarget::Widget(crate::widgets::WidgetKind::AiQuota)
            || self.expanded_target
                == crate::widgets::ExpandedTarget::Widget(crate::widgets::WidgetKind::FileRelay)
        {
            let cw = (cfg.expanded_width * 1.18).clamp(360.0, (mon_w_dip - 32.0).max(360.0));
            (cw, 174.0, 28.0)
        } else if matches!(self.expanded_target, crate::widgets::ExpandedTarget::Widget(_)) {
            (cfg.expanded_width, 142.0, 28.0)
        } else if media.has_session {
            (cfg.expanded_width, 142.0, 28.0)
        } else if self.xiaoyu.is_visible() {
            let headline = Self::xiaoyu_headline(&self.xiaoyu);
            let subline = current_xiaoyu_subline(cfg.use_24h_time);
            let ew = self
                .renderer
                .measure_xiaoyu_expanded_width(gpu, headline, &subline);
            (ew, XIAOYU_EXPANDED_H, 24.0)
        } else {
            (264.0, 66.0, 22.0)
        };
        let (side_lyric_offset, side_scroll_active) = if side_lyric_overflow > 0.0 {
            let start = *self.side_lyric_scroll_since.get_or_insert(now);
            let travel = ((now - start).as_secs_f32() - 0.65).max(0.0) * 56.0;
            (
                side_lyric_overflow * 0.5 - travel.min(side_lyric_overflow),
                travel <= side_lyric_overflow + 2.0,
            )
        } else {
            self.side_lyric_scroll_since = None;
            (0.0, false)
        };
        // 非侧边模式下主横幅始终保持紧凑态，展开卡片改为下方液态附着面板。
        let (mut target_w, target_h, target_r, target_morph) = if side_mode && self.active_banner.is_some() {
            (self.banner_width.max(self.banner_min_width), 36.0, 18.0, 0.0)
        } else if side_mode {
            if let Some(ref notif) = self.active_toast {
                let max_toast_w = SIDE_CANVAS_W - 28.0;
                let tw = self.renderer.measure_toast_width(gpu, notif).clamp(230.0, max_toast_w);
                (tw, 54.0, 27.0, 0.0)
            } else if self.expanded {
                (expanded_width, expanded_h, expanded_r, 1.0)
            } else {
                (compact_width, compact_height, compact_radius, 0.0)
            }
        } else {
            (compact_width, compact_height, compact_radius, 0.0)
        };
        if side_media_expanded && self.dragging_seek {
            target_w = self.width_spring.target;
        }

        let (widget_anim_frame, widget_anim_active) = self.widget_anim.update_with_widths(
            cfg,
            &widget_widths,
            side_mode,
            standalone_widgets,
            dt,
            self.motion_enabled,
        );

        // 附着槽位三态仲裁：系统横幅 > 通知 > 展开面板（均不改变上方主横幅）。
        let attached_has_live =
            !side_mode && (self.active_banner.is_some() || self.active_toast.is_some() || self.expanded);
        let (aux_target_w, aux_target_h, aux_target_r) = if !side_mode {
            let max_aux_w = (mon_w_dip * 0.80).max(260.0);
            if self.active_banner.is_some() {
                (self.banner_min_width.clamp(228.0, max_aux_w), 36.0, 18.0)
            } else if let Some(ref notif) = self.active_toast {
                let tw = self.renderer.measure_toast_width(gpu, notif).clamp(230.0, max_aux_w);
                (tw, 54.0, 27.0)
            } else if self.expanded {
                (expanded_width, expanded_h, expanded_r)
            } else {
                (self.aux_width.target, self.aux_height.target, self.aux_radius.target)
            }
        } else {
            (260.0, 54.0, 27.0)
        };
        let (aux_target_anchor_dx, aux_target_anchor_w) = if !side_mode {
            if self.active_banner.is_some() || self.active_toast.is_some() {
                (0.0, target_w)
            } else if self.expanded {
                resolve_attached_anchor(
                    target_w,
                    widget_anim_frame,
                    standalone_widgets,
                    self.expanded_target,
                    self.base_anchor_dx,
                )
            } else {
                (self.aux_anchor_dx.target, self.aux_anchor_w)
            }
        } else {
            (0.0, target_w)
        };
        if side_mode {
            self.aux_progress.set_target(0.0);
            self.aux_progress.snap_to_target();
            self.aux_anchor_dx.set_target(0.0);
            self.aux_anchor_dx.snap_to_target();
            self.base_anchor_dx = None;
            self.attached_switch_fade = 1.0;
            self.clear_closing_attached();
        } else {
            let was_closed = self.aux_progress.value <= 0.008 && self.aux_progress.target <= 0.5;
            if attached_has_live {
                self.clear_closing_attached();
                // 清脆流淌展开（~300ms 柔弹到位），与参考视频连体液膜节拍一致。
                self.aux_progress.set_tuning(300.0, 0.20);
                self.aux_progress.set_target(1.0);
                self.aux_width.set_target(aux_target_w);
                self.aux_height.set_target(aux_target_h);
                self.aux_radius.set_target(aux_target_r);
                self.aux_anchor_dx.set_target(aux_target_anchor_dx);
                self.aux_anchor_w = aux_target_anchor_w;
                if was_closed || !self.motion_enabled {
                    self.aux_width.snap_to_target();
                    self.aux_height.snap_to_target();
                    self.aux_radius.snap_to_target();
                    self.aux_anchor_dx.snap_to_target();
                    self.attached_switch_fade = 1.0;
                }
                if !self.motion_enabled {
                    self.aux_progress.snap_to_target();
                }
            } else {
                // 清脆表面张力吸平收回（~230ms 一气呵成融回主条底线，绝不慢速拖成“卡片插回”）。
                self.aux_progress.set_tuning(420.0, 0.0);
                self.aux_progress.set_target(0.0);
                if !self.motion_enabled {
                    self.aux_progress.snap_to_target();
                }
            }
        }

        if (self.width_spring.target - target_w).abs() > 0.25 {
            self.width_approaching_from_above = self.width_spring.value > target_w;
        }
        self.width_spring.set_target(target_w);
        self.height_spring.set_target(target_h);
        self.radius_spring.set_target(target_r);
        self.morph_spring.set_target(target_morph);

        self.passthrough_target = if cfg.mouse_passthrough && self.passthrough_hovered {
            0.0
        } else {
            1.0
        };
        let (next_fade, passthrough_opacity, passthrough_animating) = step_passthrough_fade(
            self.passthrough_fade,
            self.passthrough_target,
            dt,
            self.motion_enabled,
        );
        self.passthrough_fade = next_fade;
        self.composition.set_root_opacity(passthrough_opacity);

        let was_morph_active = self.is_morph_active();
        let a1 = self.width_spring.update(dt, 0.05);
        let a2 = self.height_spring.update(dt, 0.05);
        let a3 = self.radius_spring.update(dt, 0.05);
        let a4 = self.morph_spring.update(dt, 0.001);
        let a_aux_p = self.aux_progress.update(dt, 0.002);
        let a_aux_w = self.aux_width.update(dt, 0.05);
        let a_aux_h = self.aux_height.update(dt, 0.05);
        let a_aux_r = self.aux_radius.update(dt, 0.05);
        let a_aux_x = self.aux_anchor_dx.update(dt, 0.05);
        let a_switch_fade = if self.attached_switch_fade < 0.999 {
            if self.motion_enabled {
                self.attached_switch_fade = (self.attached_switch_fade + dt / 0.14).min(1.0);
            } else {
                self.attached_switch_fade = 1.0;
            }
            self.attached_switch_fade < 0.999
        } else {
            false
        };
        if !attached_has_live && self.aux_progress.value <= 0.008 {
            self.aux_progress.snap_to_target();
            self.clear_closing_attached();
            self.base_anchor_dx = None;
            self.attached_switch_fade = 1.0;
        }
        let a_clip_pos = self.clipboard_cat_pos.update(dt, 0.002);
        let a_clip_alpha = self.clipboard_cat_alpha.update(dt, 0.002);
        let morph_active = a1
            || a2
            || a3
            || a4
            || a_aux_p
            || a_aux_w
            || a_aux_h
            || a_aux_r
            || a_aux_x
            || a_switch_fade
            || a_clip_pos
            || a_clip_alpha
            || pager_active
            || passthrough_animating
            || widget_anim_active;
        self.dirty |= was_morph_active && !morph_active;
        let toast_comet_progress = if self.active_toast.is_some()
            && self.motion_enabled
            && cfg.toast_comet_border
            && !cfg.performance_mode
        {
            self.toast_started_at.map(|started| {
                let anim_dur = 5.0 - 0.050;
                (started.elapsed().as_secs_f32() / anim_dur).clamp(0.0, 1.0)
            })
        } else {
            None
        };
        let toast_comet_active = toast_comet_progress.is_some_and(|p| p < 1.0);
        let clock_realtime_active = !side_mode
            && cfg.clock_widget_enabled
            && self.widget_monitor.is_clock_realtime_active(
                self.expanded
                    && self.expanded_target
                        == crate::widgets::ExpandedTarget::Widget(crate::widgets::WidgetKind::Clock),
            );
        let fast_animating = morph_active
            || self.cover_transition > 0.0
            || self.banner_phase != 0
            || self.track_blur_pulse > 0.0
            || self.lyric_transitioning
            || self.lyric_countdown_visible()
            || self.xiaoyu.wants_high_refresh(!side_mode)
            || self.dragging_seek
            || toast_comet_active
            || clock_realtime_active;
        let weather_ready = {
            let ws = &self.widget_monitor.snapshot().weather;
            ws.valid && !ws.needs_key
        };
        let weather_vfx_active = !side_mode
            && self.expanded
            && self.expanded_target
                == crate::widgets::ExpandedTarget::Widget(crate::widgets::WidgetKind::Weather)
            && weather_ready
            && self.motion_enabled
            && self.active_toast.is_none()
            && self.active_banner.is_none()
            && !(self.passthrough_fade <= 0.01 && self.passthrough_target <= 0.01);
        let on_battery_card = !side_mode
            && self.expanded
            && self.expanded_target
                == crate::widgets::ExpandedTarget::Widget(crate::widgets::WidgetKind::Battery)
            && self.active_toast.is_none()
            && self.active_banner.is_none()
            && passthrough_opacity > 0.01;
        self.renderer
            .sync_battery_card_marquee(on_battery_card, self.motion_enabled);
        let battery_marquee_active = on_battery_card
            && self.motion_enabled
            && self.renderer.battery_marquee_needed();
        let non_weather_ambient = (media.has_session
            && media.is_playing
            && (cfg.show_visualizer
                || (lyric_lane_visible && self.lyric_karaoke_scan.is_some())
                || (self.expanded && media.has_timeline())))
            || self.xiaoyu.is_visible()
            || side_scroll_active
            || battery_marquee_active;
        let ambient_playing = non_weather_ambient || weather_vfx_active;

        let canvas_shrink_due = self
            .canvas_shrink_eligible_at
            .is_some_and(|when| now >= when);
        if !self.dirty && !fast_animating && !ambient_playing && !canvas_shrink_due {
            self.set_frame_timer(0);
            self.current_fps = 0.0;
            self.trim_if_idle(gpu);
            return;
        }
        self.dirty = false;

        let max_canvas_w = if side_mode {
            side_canvas_limit.max(SIDE_CANVAS_W)
        } else if has_active_lyric_slot {
            MAX_LYRIC_CANVAS_W_DIP
        } else {
            mon_w_dip
        };
        let aux_visible = !side_mode
            && self.aux_progress.value > 0.008
            && (self.active_banner.is_some()
                || self.active_toast.is_some()
                || self.expanded
                || self.closing_banner.is_some()
                || self.closing_toast.is_some()
                || self.closing_expanded);
        let aux_comet_pad = if toast_comet_active || self.active_toast.is_some() {
            COMET_OUTER_MARGIN_DIP
        } else {
            0.0
        };
        let aux_extra_h = if aux_visible || attached_has_live {
            ATTACH_GAP_DIP + aux_target_h.max(self.aux_height.value) + aux_comet_pad
        } else {
            0.0
        };
        let aux_need_w = if aux_visible || attached_has_live {
            let aw = aux_target_w.max(self.aux_width.value);
            let main_w_est = target_w.max(self.width_spring.value);
            let half_canvas = max_canvas_w * 0.5;
            let v_main = Rect {
                x: half_canvas - main_w_est * 0.5,
                y: 0.0,
                w: main_w_est,
                h: 34.0,
            };
            let reach_for = |dx: f32| {
                let fx = attached_final_x(v_main, aw, half_canvas + dx, max_canvas_w);
                (half_canvas - fx).abs().max((fx + aw - half_canvas).abs())
            };
            let half_reach = reach_for(aux_target_anchor_dx).max(reach_for(self.aux_anchor_dx.value));
            half_reach * 2.0 + aux_comet_pad * 2.0
        } else {
            0.0
        };
        let edge_offset = match cfg.island_position {
            IslandPosition::Bottom => cfg.bottom_offset.max(4.0),
            _ => cfg.top_offset.max(4.0),
        };
        let mut trim_delay = Duration::from_secs(8);
        let base_w_pad = 28.0;
        let needed_w = (target_w.max(self.width_spring.value) + base_w_pad)
            .max(if aux_need_w > 0.0 { aux_need_w + 16.0 } else { 0.0 });
        let needed_h = target_h.max(self.height_spring.value) + aux_extra_h + edge_offset + 8.0;
        let base_w = if side_mode {
            SIDE_CANVAS_W
        } else {
            MIN_CANVAS_W_DIP
        };
        let base_h = if side_mode {
            self.canvas_h_dip
        } else {
            CANVAS_H_DIP
        };
        let mon_h_dip = (self.active_monitor.height() as f32 / (self.dpi / 96.0).max(0.5)).max(base_h);
        let max_canvas_h = if side_mode {
            base_h
        } else {
            (edge_offset + 360.0).max(420.0).min(mon_h_dip)
        };
        if (needed_w > self.canvas_w_dip && self.canvas_w_dip < max_canvas_w)
            || (!side_mode && needed_h > self.canvas_h_dip && self.canvas_h_dip < max_canvas_h)
        {
            let next_cw = if needed_w > self.canvas_w_dip {
                (needed_w + 120.0).min(max_canvas_w)
            } else {
                self.canvas_w_dip
            };
            let next_ch = if !side_mode && needed_h > self.canvas_h_dip {
                (needed_h + 16.0).min(max_canvas_h)
            } else {
                self.canvas_h_dip
            };
            self.canvas_shrink_eligible_at = None;
            logger::info(
                "FLICKER",
                &format!(
                    "Canvas grow {:.0}x{:.0} -> {:.0}x{:.0} (target={:.0}x{:.0} morph={} xiaoyu={})",
                    self.canvas_w_dip,
                    self.canvas_h_dip,
                    next_cw,
                    next_ch,
                    target_w,
                    target_h,
                    morph_active,
                    self.xiaoyu.is_visible()
                ),
            );
            self.resize_surface(gpu, self.dpi, next_cw, next_ch);
        } else if !morph_active
            && !self.lyric_transitioning
            && !self.dragging_seek
            && !self.expanded
            && self.active_toast.is_none()
            && self.active_banner.is_none()
            && !aux_visible
            && (self.canvas_w_dip > base_w || (!side_mode && self.canvas_h_dip > base_h))
            && (!self.xiaoyu.is_visible() || (!side_mode && self.canvas_h_dip > base_h))
            && needed_w <= base_w - 40.0
            && (side_mode || (target_h <= base_h - 28.0 && self.height_spring.value <= base_h - 28.0))
        {
            match self.canvas_shrink_eligible_at {
                None => {
                    self.canvas_shrink_eligible_at =
                        Some(now + Duration::from_secs(CANVAS_SHRINK_COOLDOWN_SECS));
                }
                Some(deadline) if now >= deadline => {
                    self.canvas_shrink_eligible_at = None;
                    logger::info(
                        "FLICKER",
                        &format!(
                            "Canvas cooldown shrink {:.0}x{:.0} -> {:.0}x{:.0}",
                            self.canvas_w_dip, self.canvas_h_dip, base_w, base_h
                        ),
                    );
                    self.resize_surface(gpu, self.dpi, base_w, base_h);
                    trim_delay = trim_delay.min(Duration::from_secs(1));
                }
                _ => {}
            }
        } else {
            self.canvas_shrink_eligible_at = None;
        }

        if self.needs_gpu_recovery {
            return;
        }
        let w = if self.width_approaching_from_above {
            soften_undershoot(
                self.width_spring.value,
                target_w,
                if side_media_expanded { 1.5 } else { 5.0 },
            )
        } else {
            self.width_spring.value
        }
        .clamp(
            if side_mode { MINI_SIZE } else { 72.0 },
            if side_mode {
                (self.canvas_w_dip - 2.0).min((side_canvas_limit - 2.0).max(MINI_SIZE))
            } else {
                self.canvas_w_dip - 8.0
            },
        );
        let h = if side_mode {
            self.height_spring.value.max(MINI_SIZE)
        } else if media.has_session {
            soften_undershoot(self.height_spring.value, compact_height, 3.0)
        } else {
            self.height_spring.value
        }
        .clamp(18.0, self.canvas_h_dip - 18.0);
        let corner_r = self.radius_spring.value.clamp(
            if side_mode { MINI_RADIUS } else { 9.0 },
            (w * 0.5).min(h * 0.5),
        );
        let morph_t = clamp01(self.morph_spring.value);
        let scale = self.dpi / 96.0;
        let canvas = if side_mode {
            (
                (self.canvas_w_dip * scale).round() / scale,
                (self.canvas_h_dip * scale).round() / scale,
            )
        } else {
            (self.canvas_w_dip, self.canvas_h_dip)
        };
        let pill = place_pill(cfg, canvas, w, h);
        let is_expanded_aux = self.active_banner.is_none()
            && self.active_toast.is_none()
            && (self.expanded
                || (self.closing_expanded
                    && self.closing_banner.is_none()
                    && self.closing_toast.is_none()));
        let aux_corner_n = if is_expanded_aux {
            // 中低进度段保持纯圆 L2 水滴 (n=2.0)，展开后半段再舒展至超椭圆卡片 (n=3.6)。
            let u = ((self.aux_progress.value - 0.45) / 0.50).clamp(0.0, 1.0);
            2.0 + 1.6 * (u * u * (3.0 - 2.0 * u))
        } else {
            2.0
        };
        let shape_aux_n = if cfg.material == GlassMaterial::LiquidGlass {
            aux_corner_n
        } else {
            2.0
        };
        let bridge_shape = if aux_visible {
            let bottom_anchor = cfg.island_position == IslandPosition::Bottom;
            let anchor_cx = pill.x + pill.w * 0.5 + self.aux_anchor_dx.value;
            let (aux_rect, aux_r, bridge_k) = place_attached(
                pill,
                self.aux_width.value,
                self.aux_height.value,
                self.aux_radius.value,
                self.aux_progress.value,
                anchor_cx,
                self.aux_anchor_w,
                canvas.0,
                canvas.1,
                bottom_anchor,
            );
            Some(BridgeShape {
                main: pill,
                main_r: corner_r,
                aux: aux_rect,
                aux_r,
                bridge_k,
                aux_corner_n: shape_aux_n,
            })
        } else {
            None
        };
        let pixels = Rect {
            x: pill.x * scale,
            y: pill.y * scale,
            w: w * scale,
            h: h * scale,
        };
        let side_shape = side.map(|side| SideShape {
            rect: pill,
            radius: corner_r,
            side,
        });
        let comet_on_attached =
            bridge_shape.is_some() && self.active_banner.is_none() && self.active_toast.is_some();
        // LiquidGlass 由 GPU 着色器直接渲染精确 smin 抗锯齿外框，跳过逐帧 CPU 轮廓追踪与 DComp 路径重建；
        // Solid 不启用 backdrop_visual，同样跳过 DComp 折线裁切提交，仅保留 D2D 填色轮廓。
        let skip_cpu_bridge =
            cfg.material == GlassMaterial::LiquidGlass && bridge_shape.is_some();
        let need_dcomp_bridge_clip =
            cfg.material == GlassMaterial::Acrylic && bridge_shape.is_some();
        let allow_outer_overflow = !side_mode
            && (toast_comet_active || (bridge_shape.is_some() && !need_dcomp_bridge_clip));
        if let Some(shape) = side_shape {
            self.bridge_outline = None;
            if self
                .side_outline
                .as_ref()
                .is_none_or(|(previous, _)| *previous != shape)
            {
                self.side_outline = unsafe { self.dc.GetFactory() }
                    .and_then(|factory| shape.geometry(&factory))
                    .ok()
                    .map(|geometry| {
                        self.composition.set_side_outline(shape, &geometry, scale);
                        (shape, geometry)
                    });
            }
        } else if let Some(bshape) = bridge_shape {
            self.side_outline = None;
            self.composition.set_outer_overflow(allow_outer_overflow);
            if skip_cpu_bridge {
                self.bridge_outline = None;
                self.composition.clear_side_outline();
            } else {
                let geo_changed = self
                    .bridge_outline
                    .as_ref()
                    .is_none_or(|(previous, _)| *previous != bshape);
                if geo_changed {
                    self.bridge_outline = unsafe { self.dc.GetFactory() }
                        .and_then(|factory| bshape.geometry(&factory))
                        .ok()
                        .map(|geometry| (bshape, geometry));
                }
                if need_dcomp_bridge_clip {
                    if let Some((_, geometry)) = &self.bridge_outline {
                        if geo_changed || !self.composition.has_custom_backdrop_clip() {
                            self.composition.set_bridge_outline(bshape, geometry, scale);
                        }
                    }
                } else {
                    self.composition.clear_side_outline();
                }
            }
        } else {
            self.side_outline = None;
            self.bridge_outline = None;
            self.composition.clear_side_outline();
            self.composition.set_outer_overflow(allow_outer_overflow);
        }
        self.composition.update_pill_backdrop(
            cfg.material,
            cfg.blur_strength,
            pixels.x,
            pixels.y,
            pixels.w,
            pixels.h,
            corner_r * scale,
        );
        let comet_margin_dip = if !side_mode && toast_comet_active && comet_on_attached {
            COMET_OUTER_MARGIN_DIP
        } else {
            0.0
        };
        let aux_animating = bridge_shape.is_some()
            && (a_aux_p || a_aux_w || a_aux_h || a_aux_r || a_aux_x);
        let bridge_target_union = bridge_shape.map(|b| {
            let ub = b.union_bounds();
            if attached_has_live {
                let target_acx = pill.x + pill.w * 0.5 + aux_target_anchor_dx;
                let (target_aux, _, _) = place_attached(
                    pill,
                    aux_target_w,
                    aux_target_h,
                    aux_target_r,
                    1.05,
                    target_acx,
                    aux_target_anchor_w,
                    canvas.0,
                    canvas.1,
                    cfg.island_position == IslandPosition::Bottom,
                );
                union_rect(ub, target_aux)
            } else {
                ub
            }
        });
        let allow_anim_rect_rgn = aux_animating
            && !self.composition.uses_active_hwnd_acrylic(cfg.material)
            && (cfg.material != GlassMaterial::Acrylic
                || self.composition.has_custom_backdrop_clip());
        if allow_anim_rect_rgn {
            if let (Some(b), Some(env_dip)) = (bridge_shape, bridge_target_union) {
                // 动画期仅设置一次覆盖起止路径的宽裕矩形 HRGN，由 GPU/DComp 负责透明圆角、WM_NCHITTEST 负责穿透，
                // 彻底消除旧版 48ms 节流裁切抽帧与逐帧 SetWindowRgn 阻塞。
                let pad_dip = b.bridge_k * 0.4 + comet_margin_dip + 8.0;
                let max_x_px = (canvas.0 * scale).ceil().max(1.0) as i32;
                let max_y_px = (canvas.1 * scale).ceil().max(1.0) as i32;
                let req_px = RECT {
                    left: ((env_dip.x - pad_dip) * scale).floor().max(0.0) as i32,
                    top: ((env_dip.y - pad_dip) * scale).floor().max(0.0) as i32,
                    right: (((env_dip.x + env_dip.w + pad_dip) * scale).ceil() as i32).min(max_x_px),
                    bottom: (((env_dip.y + env_dip.h + pad_dip) * scale).ceil() as i32).min(max_y_px),
                };
                if !self
                    .anim_rgn_bounds
                    .is_some_and(|cur| rect_contains_rect(cur, req_px))
                {
                    let next_env = match self.anim_rgn_bounds {
                        Some(cur) => RECT {
                            left: cur.left.min(req_px.left),
                            top: cur.top.min(req_px.top),
                            right: cur.right.max(req_px.right),
                            bottom: cur.bottom.max(req_px.bottom),
                        },
                        None => req_px,
                    };
                    if apply_rect_window_region(self.hwnd, next_env) {
                        self.anim_rgn_bounds = Some(next_env);
                        self.last_region = None;
                    }
                }
            }
        } else {
            self.anim_rgn_bounds = None;
            self.sync_window_rgn(
                pill,
                corner_r,
                bridge_shape,
                aux_corner_n,
                cfg.material,
                side,
                comet_margin_dip,
            );
        }
        self.sync_capture_exclusion(cfg);
        let capture_bounds = if let Some(ub) = bridge_target_union {
            // 单次展开/切换动画期间单调保底采集框防中途抖动；停稳后切回当前紧致外框，
            // 避免连续跨多组件横扫将 bg_tex 无限撑大至整幅画布（HDR 峰值超红线）。
            let bounds = if aux_animating {
                match self.anim_capture_bounds {
                    Some(prev) => union_rect(prev, ub),
                    None => ub,
                }
            } else {
                ub
            };
            let clamped = clamp_rect_to_canvas(bounds, canvas.0, canvas.1);
            self.anim_capture_bounds = Some(clamped);
            clamped
        } else {
            self.anim_capture_bounds = None;
            pill
        };
        self.last_capture_bounds = Some(capture_bounds);
        let liquid_glass_prepass = if cfg.material == GlassMaterial::LiquidGlass {
            if passthrough_opacity <= 0.001 {
                self.liquid_glass_tick_cache = None;
                false
            } else {
                let style = LiquidGlassStyle::from_config(cfg);
                let cached = self
                    .liquid_glass_tick_cache
                    .take()
                    .filter(|(at, _, _, _, _)| at.elapsed() < Duration::from_millis(2));
                let (win_rect, need_poll) =
                    if let Some((_, wr, cached_bounds, cached_refract, cached_dpi)) = cached {
                        let same_pill = (cached_bounds.x - capture_bounds.x).abs() < 0.01
                            && (cached_bounds.y - capture_bounds.y).abs() < 0.01
                            && (cached_bounds.w - capture_bounds.w).abs() < 0.01
                            && (cached_bounds.h - capture_bounds.h).abs() < 0.01;
                        let same_refract =
                            (cached_refract - style.refraction_strength).abs() < 1e-4;
                        let same_dpi = (cached_dpi - self.dpi).abs() < 0.01;
                        (Some(wr), !same_pill || !same_refract || !same_dpi)
                    } else {
                        let mut wr = RECT::default();
                        if unsafe { GetWindowRect(self.hwnd, &mut wr) }.is_ok() {
                            (Some(wr), true)
                        } else {
                            (None, false)
                        }
                    };
                if need_poll {
                    if let Some(wr) = win_rect {
                        let _ = self.liquid_glass.poll_desktop_backdrop(
                            gpu,
                            wr,
                            self.dpi,
                            capture_bounds,
                            style.refraction_strength,
                        );
                    }
                }
                let win_origin = win_rect.map(|r| (r.left, r.top)).unwrap_or((0, 0));
                let target_px = unsafe { self.target_bitmap.GetPixelSize() };
                unsafe { self.dc.SetTarget(None) };
                let attached_glass =
                    bridge_shape.map(|b| (b.aux, b.aux_r, b.bridge_k, b.aux_corner_n));
                let drew = self.liquid_glass.render_to_swap_chain(
                    gpu,
                    &self.swap_chain,
                    win_origin,
                    target_px.width,
                    target_px.height,
                    self.dpi,
                    pill,
                    corner_r,
                    attached_glass,
                    style,
                );
                unsafe { self.dc.SetTarget(&self.target_bitmap) };
                drew
            }
        } else {
            self.liquid_glass_tick_cache = None;
            if self.liquid_glass.is_active() {
                self.liquid_glass.release_resources();
                gpu.trim_gpu_memory();
            }
            false
        };

        let lyric_render = LyricRenderState {
            current: self.lyric_current.as_content(),
            outgoing: self.lyric_outgoing.as_content(),
            transitioning: self.lyric_transitioning,
            spring_value: self.lyric_slide_spring.value,
            elapsed_secs: self.lyric_elapsed,
            transition_mode: effective_transition,
            countdown_remaining: self.lyric_countdown_remaining,
            horizontal_offset: side_lyric_offset,
            karaoke_scan: self.lyric_karaoke_scan,
            secondary: self.lyric_secondary.as_deref(),
            outgoing_secondary: self.lyric_outgoing_secondary.as_deref(),
            dual_active: !side_mode
                && cfg.lyrics_enabled
                && cfg.dual_line_lyrics
                && matches!(self.lyric_current, LyricSlotOwned::Text(_))
                && self.lyric_secondary.is_some(),
        };

        let attached_showing_expanded = !side_mode
            && bridge_shape.is_some()
            && self.active_banner.is_none()
            && self.active_toast.is_none()
            && (self.expanded
                || (self.closing_expanded
                    && self.closing_banner.is_none()
                    && self.closing_toast.is_none()));
        let effective_expand_t = if side_mode {
            morph_t
        } else if attached_showing_expanded {
            self.aux_progress.value.clamp(0.0, 1.0)
        } else {
            0.0
        };
        let xiaoyu_frame = if !media.has_session
            && (!side_mode || (self.active_toast.is_none() && self.active_banner.is_none()))
            && self.xiaoyu.is_visible()
        {
            let xy_pill_w = if widget_anim_frame.ext_width > 0.1 {
                let compact_w = (pill.w - widget_anim_frame.ext_width + renderer::IDLE_WIDGET_RIGHT_TRIM).max(XIAOYU_COMPACT_REST_W * 0.5);
                compact_w + (pill.w - compact_w) * morph_t
            } else {
                pill.w
            };
            let xy_morph = if !side_mode || matches!(self.expanded_target, crate::widgets::ExpandedTarget::Widget(_)) {
                0.0
            } else {
                morph_t
            };
            Some(
                self.xiaoyu
                    .frame_for_unified_morph(pill.x, pill.y, xy_pill_w, pill.h, xy_morph, side.map(|s| (MINI_SIZE, s == Side::Right))),
            )
        } else {
            None
        };
        let bottom_anchor = cfg.island_position == IslandPosition::Bottom;
        let attached_panel_rect = bridge_shape.map(|b| {
            attached_panel_layout_rect(
                b.aux,
                self.aux_width.value,
                self.aux_height.value,
                bottom_anchor,
            )
        });
        let xiaoyu_expanded_frame = if attached_showing_expanded
            && !media.has_session
            && displayed_target == crate::widgets::ExpandedTarget::Base
            && self.xiaoyu.is_visible()
        {
            attached_panel_rect.map(|pr| {
                self.xiaoyu
                    .frame_for_unified_morph(pr.x, pr.y, pr.w, pr.h, 1.0, None)
            })
        } else {
            None
        };

        let expanded_switch_alpha = {
            let sf = self.attached_switch_fade.clamp(0.0, 1.0);
            0.45 + 0.55 * (sf * sf * (3.0 - 2.0 * sf))
        };
        let on_weather_card = !side_mode && self.active_toast.is_none() && self.active_banner.is_none()
            && effective_expand_t > 0.42
            && displayed_target == crate::widgets::ExpandedTarget::Widget(crate::widgets::WidgetKind::Weather)
            && weather_ready;
        let weather_card_visible = on_weather_card && passthrough_opacity > 0.01;
        let weather_vfx_intensity = if weather_card_visible && self.motion_enabled {
            let mf = if attached_has_live {
                ((effective_expand_t - 0.42) / 0.48).clamp(0.0, 1.0)
            } else {
                // 收回前 55ms 随卡片内容瞬间清退，让中后段保留纯净通透液膜吸平效果。
                ((effective_expand_t - 0.72) / 0.25).clamp(0.0, 1.0)
            };
            let sw = if attached_showing_expanded { expanded_switch_alpha } else { 1.0 };
            (mf * mf * (3.0 - 2.0 * mf) * sw * self.pager.opacity * self.banner_opacity).clamp(0.0, 1.0)
        } else { 0.0 };
        let anim_time = self.created_at.elapsed().as_secs_f32();
        let weather_vfx_state = (weather_card_visible && self.motion_enabled)
            .then(|| self.renderer.step_weather_vfx(&self.widget_monitor.snapshot().weather, dt));
        let use_weather_gpu_bg = weather_vfx_intensity > 0.01 && !cfg.performance_mode;
        let is_dark_eff = cfg.is_dark_effective();
        let (weather_rect, weather_r, weather_bridge) =
            if let Some(b) = bridge_shape.filter(|_| attached_showing_expanded) {
                let seam = if b.main.y <= b.aux.y {
                    crate::weather_vfx::WeatherSeam::Top
                } else {
                    crate::weather_vfx::WeatherSeam::Bottom
                };
                (
                    b.aux,
                    b.aux_r,
                    Some(crate::weather_vfx::gpu::WeatherBridge {
                        main_dip: b.main,
                        main_r_dip: b.main_r,
                        bridge_k_dip: b.bridge_k,
                        aux_corner_n: b.aux_corner_n,
                        seam,
                    }),
                )
            } else {
                (pill, corner_r, None)
            };
        let weather_pass_params = use_weather_gpu_bg
            .then(|| {
                let (f, to, b, s, env) = weather_vfx_state?;
                let ws = &self.widget_monitor.snapshot().weather;
                let target_px = unsafe { self.target_bitmap.GetPixelSize() };
                Some(crate::weather_vfx::gpu::WeatherPassParams {
                    canvas_w: target_px.width,
                    canvas_h: target_px.height,
                    dpi: self.dpi,
                    pill_dip: weather_rect,
                    corner_r_dip: weather_r,
                    bridge: weather_bridge,
                    anim_time,
                    intensity: weather_vfx_intensity,
                    is_dark: is_dark_eff,
                    from: f,
                    to,
                    blend: b,
                    surface: s,
                    env,
                    sunrise_mins: ws.sunrise_mins.unwrap_or(360.0),
                    sunset_mins: ws.sunset_mins.unwrap_or(1080.0),
                    utc_offset_secs: ws.utc_offset_secs,
                })
            })
            .flatten();
        {
            let (swap_chain, weather_vfx) = (&self.swap_chain, &mut self.weather_vfx);
            let mut bg_fn = |bg_pill: Rect| -> bool {
                weather_pass_params.is_some_and(|mut params| {
                    params.pill_dip = bg_pill;
                    weather_vfx.render_background_to_swap_chain(gpu, swap_chain, &params)
                })
            };
            let weather_bg_hook: Option<&mut dyn FnMut(Rect) -> bool> = if use_weather_gpu_bg { Some(&mut bg_fn) } else { None };

            let attached_surface = bridge_shape.and_then(|shape| {
                let content = if let Some(ref b) = self.active_banner {
                    AttachedContent::Banner(b)
                } else if let Some(ref n) = self.active_toast {
                    AttachedContent::Toast(n)
                } else if self.expanded {
                    AttachedContent::ExpandedPanel
                } else if let Some(ref b) = self.closing_banner {
                    AttachedContent::Banner(b)
                } else if let Some(ref n) = self.closing_toast {
                    AttachedContent::Toast(n)
                } else if self.closing_expanded {
                    AttachedContent::ExpandedPanel
                } else {
                    return None;
                };
                // 展开时液膜先流出再柔和浮现内容；收回时前 ~55ms 瞬间清退内容，留下纯净液膜吸平回主条。
                let t = if attached_has_live {
                    ((self.aux_progress.value - 0.26) / 0.58).clamp(0.0, 1.0)
                } else {
                    ((self.aux_progress.value - 0.72) / 0.25).clamp(0.0, 1.0)
                };
                let base_opacity = t * t * (3.0 - 2.0 * t);
                let switch_alpha = if matches!(content, AttachedContent::ExpandedPanel) {
                    expanded_switch_alpha
                } else {
                    1.0
                };
                let content_opacity = (base_opacity * switch_alpha).clamp(0.0, 1.0);
                let content_scale = if matches!(content, AttachedContent::ExpandedPanel) {
                    if attached_has_live {
                        let s_t = ((self.aux_progress.value - 0.12) / 0.82).clamp(0.0, 1.0);
                        0.92 + 0.08 * (s_t * s_t * (3.0 - 2.0 * s_t))
                    } else {
                        let s_t = ((self.aux_progress.value - 0.70) / 0.30).clamp(0.0, 1.0);
                        0.88 + 0.12 * (s_t * s_t * (3.0 - 2.0 * s_t))
                    }
                } else {
                    1.0
                };
                Some(AttachedSurface {
                    shape,
                    panel_rect: attached_panel_rect.unwrap_or(shape.aux),
                    geometry: self.bridge_outline.as_ref().map(|(_, g)| g),
                    content,
                    content_opacity,
                    content_scale,
                })
            });
            let active_expanded_target = (attached_showing_expanded && self.expanded).then_some(displayed_target);
            let (inline_toast, inline_banner) = if side_mode {
                (self.active_toast.as_ref(), self.active_banner.as_ref())
            } else {
                (None, None)
            };
            let compositor_clips = if side_mode || bridge_shape.is_some() {
                self.composition.clips_side_outline()
            } else {
                self.composition.clips_pill()
            };

            self.renderer.render(
                gpu,
                &self.dc,
                &self.target_bitmap,
                compositor_clips,
                self.composition.acrylic_available(),
                cfg,
                displayed_media,
                spectrum_levels,
                pill,
                corner_r,
                morph_t,
                widget_base_w,
                self.widget_monitor.snapshot(),
                widget_anim_frame,
                standalone_widgets,
                displayed_target,
                if inline_toast.is_none() && inline_banner.is_none() {
                    expanded_page_nav(
                        cfg,
                        displayed_media,
                        side_mode,
                        standalone_widgets,
                        displayed_target,
                    )
                } else {
                    (false, false)
                },
                self.clipboard_filter,
                self.clipboard_cat_pos.value,
                self.clipboard_cat_alpha.value,
                self.clipboard_scroll,
                self.battery_scroll,
                self.calendar_view_mode,
                self.calendar_view_ym,
                self.calendar_selected_ymd,
                self.calendar_scroll,
                self.clock_tab,
                self.clock_scroll,
                self.clock_city_picker,
                self.clock_alarm_editor.as_ref(),
                self.file_relay_scroll,
                anim_time,
                self.cover_transition,
                self.track_blur_pulse,
                allow_blur,
                self.hover_target,
                self.pressed_target,
                self.seek_preview,
                inline_toast,
                inline_banner,
                self.pager.slide_spring.value,
                self.pager.opacity * self.banner_opacity,
                self.pager.blur_pulse.max(if self.banner_phase != 0 { 1.0 - self.banner_opacity } else { 0.0 }),
                lyric_render,
                xiaoyu_frame.as_ref(),
                xiaoyu_expanded_frame.as_ref(),
                active_expanded_target,
                expanded_width,
                side_shape,
                self.side_outline.as_ref().map(|(_, geometry)| geometry),
                attached_surface,
                liquid_glass_prepass,
                self.motion_enabled,
                weather_bg_hook,
            );
        }

        if !side_mode && passthrough_opacity > 0.001 {
            if let Some(progress) = toast_comet_progress {
                if progress < 1.0 && comet_on_attached {
                    if let Some(b) = bridge_shape {
                        let target_px = unsafe { self.target_bitmap.GetPixelSize() };
                        unsafe { self.dc.SetTarget(None) };
                        self.toast_comet.render_to_swap_chain(
                            gpu,
                            &self.swap_chain,
                            target_px.width,
                            target_px.height,
                            self.dpi,
                            b.aux,
                            b.aux_r,
                            Some(b.main),
                            progress,
                            is_dark_eff,
                            anim_time,
                        );
                        unsafe { self.dc.SetTarget(&self.target_bitmap) };
                    }
                }
            }
        }

        if let Some(params) = weather_pass_params.as_ref() {
            if crate::weather_vfx::needs_refraction_postpass(params.from, params.to, params.blend, params.surface) {
                unsafe { self.dc.SetTarget(None) };
                let _ = self.weather_vfx.render_foreground_refraction_to_swap_chain(gpu, &self.swap_chain, params);
                unsafe { self.dc.SetTarget(&self.target_bitmap) };
            } else if !self.expanded && !aux_visible && self.weather_vfx.release_refraction_copy() {
                trim_delay = trim_delay.min(Duration::from_secs(4));
            }
        } else if !use_weather_gpu_bg {
            // 连续展开横扫切离天气卡片时不在此处同步调用 IDXGIDevice3::Trim，待收起后释放瞬态纹理并由空闲回收统一修剪。
            if !self.expanded && !aux_visible && self.weather_vfx.has_transient_targets() {
                self.weather_vfx.release_transient_targets();
            }
            if !on_weather_card { self.renderer.reset_weather_vfx_transition(); }
        }
        if let Some(wr) = {
            let mut r = RECT::default();
            unsafe { GetWindowRect(self.hwnd, &mut r).ok().map(|_| r) }
        } {
            let cur = (
                wr.left as f32 + pixels.x + pixels.w * 0.5,
                wr.top as f32 + pixels.y,
                pixels.w,
                pixels.h,
            );
            if let Some((pcx, py, pw, ph)) = self.last_screen_pill {
                let dcx = (cur.0 - pcx).abs();
                let dy = (cur.1 - py).abs();
                if (dcx > 12.0 || dy > 12.0)
                    && self
                        .last_flicker_log_at
                        .is_none_or(|t| t.elapsed() >= Duration::from_millis(500))
                {
                    self.last_flicker_log_at = Some(now);
                    logger::warn(
                        "FLICKER",
                        &format!(
                            "Screen pill jump dcx={:.1}px dy={:.1}px dw={:.1}px dh={:.1}px canvas={:.0}x{:.0} morph_t={:.2} track_blur={:.2} xiaoyu={}",
                            dcx,
                            dy,
                            cur.2 - pw,
                            cur.3 - ph,
                            self.canvas_w_dip,
                            self.canvas_h_dip,
                            morph_t,
                            self.track_blur_pulse,
                            self.xiaoyu.is_visible()
                        ),
                    );
                }
            }
            self.last_screen_pill = Some(cur);
        }

        let present_hr = unsafe { self.swap_chain.Present(0, DXGI_PRESENT(0)) };
        if present_hr.is_err()
            && present_hr != DXGI_ERROR_DEVICE_REMOVED
            && present_hr != DXGI_ERROR_DEVICE_RESET
            && self
                .last_flicker_log_at
                .is_none_or(|t| t.elapsed() >= Duration::from_secs(2))
        {
            self.last_flicker_log_at = Some(now);
            logger::warn(
                "FLICKER",
                &format!("SwapChain Present abnormal HRESULT=0x{:08X}", present_hr.0 as u32),
            );
        }
        self.trim_after = Some(now + trim_delay);

        if present_hr == DXGI_ERROR_DEVICE_REMOVED || present_hr == DXGI_ERROR_DEVICE_RESET {
            logger::error(
                "GFX",
                &format!(
                    "DXGI device lost in Present: 0x{:08X}; scheduling GPU recovery",
                    present_hr.0 as u32
                ),
            );
            self.needs_gpu_recovery = true;
            self.set_frame_timer(0);
            return;
        }

        let win_elapsed = self.fps_window_start.elapsed().as_secs_f32();
        if self.fps_frames == 0 && win_elapsed > 0.15 {
            self.fps_window_start = Instant::now();
            self.fps_frames = 1;
        } else {
            self.fps_frames += 1;
            if win_elapsed >= 0.25 {
                self.current_fps = (self.fps_frames as f32) / win_elapsed;
                self.fps_frames = 0;
                self.fps_window_start = Instant::now();
                if !self.fps_logged && self.created_at.elapsed().as_secs() >= 3 {
                    self.fps_logged = true;
                    logger::info(
                        "PERF",
                        &format!(
                            "Live render={:.1} FPS (perf_mode={}) | WASAPI 5-bands=[{:.2}, {:.2}, {:.2}, {:.2}, {:.2}]",
                            self.current_fps,
                            cfg.performance_mode,
                            spectrum_levels[0],
                            spectrum_levels[1],
                            spectrum_levels[2],
                            spectrum_levels[3],
                            spectrum_levels[4]
                        ),
                    );
                }
            }
        }

        // 绘制结束后重读跑马灯需求，避免静态卡片新连长名设备/切样式/翻页时用旧值错误休眠。
        let post_battery_marquee_active = on_battery_card
            && self.motion_enabled
            && self.renderer.battery_marquee_needed();
        let keep_ambient = ambient_playing || post_battery_marquee_active;
        let weather_high_fps = weather_vfx_active && !cfg.performance_mode
            && self.renderer.weather_vfx_needs_high_fps(&self.widget_monitor.snapshot().weather);
        let weather_only_steady = weather_vfx_active
            && !fast_animating
            && !non_weather_ambient
            && !post_battery_marquee_active
            && !weather_high_fps;
        let ambient_ms = (1000 / self.active_monitor.refresh_hz.clamp(24, 60)).max(16);
        let timer_ms = match (cfg.performance_mode, fast_animating, keep_ambient) {
            (true, false, true) if weather_only_steady => 50,
            (true, true, _) | (true, _, true) => 33,
            (false, false, true) if weather_only_steady => 40,
            (false, false, true) => ambient_ms,
            _ => 0,
        };
        self.set_frame_timer(timer_ms);
    }

    fn trim_if_idle(&mut self, gpu: &GpuContext) {
        let mut need_trim = false;
        if self.trim_after.is_some_and(|deadline| Instant::now() >= deadline) {
            self.trim_after = None;
            need_trim = true;
        }
        let on_weather = self.expanded
            && self.expanded_target
                == crate::widgets::ExpandedTarget::Widget(crate::widgets::WidgetKind::Weather);
        if !on_weather
            && !self.expanded
            && !self.has_attached_surface()
            && self.weather_vfx.is_active()
        {
            self.weather_vfx.release_resources();
            need_trim = true;
        }
        if need_trim {
            gpu.trim_gpu_memory();
        }
    }
}

impl Drop for IslandWindow {
    fn drop(&mut self) {
        self.drop_target.take();
        self.clipboard_store.detach_listener(self.hwnd);
        unsafe {
            let _ = DestroyWindow(self.hwnd);
        }
    }
}

pub(super) fn soften_undershoot(value: f32, rest: f32, room: f32) -> f32 {
    let distance = (rest - value).max(0.0);
    if distance == 0.0 {
        return value;
    }
    rest - distance / (1.0 + distance / room)
}

fn region_padding(composition: &IslandCompositionSurface, material: GlassMaterial) -> f32 {
    if composition.uses_active_hwnd_acrylic(material) {
        0.0
    } else {
        0.5
    }
}

fn pixel_region(
    pill: Rect,
    radius: f32,
    scale: f32,
    padding: f32,
    side: Option<Side>,
) -> PillRegion {
    let pixels = Rect {
        x: pill.x * scale,
        y: pill.y * scale,
        w: pill.w * scale,
        h: pill.h * scale,
    };
    let region = PillRegion::new(pixels, radius * scale, padding);
    if let Some(side) = side {
        let seam = if side == Side::Left {
            pixels.x
        } else {
            pixels.x + pixels.w
        };
        region.with_side(side, SEAM_FILLET * scale, seam)
    } else {
        region
    }
}

fn apply_window_region(
    hwnd: HWND,
    outline: PillRegion,
    buffer: &mut Vec<RECT>,
    redraw: bool,
) -> bool {
    let region = outline.create(buffer);
    if region.is_invalid() {
        return false;
    }
    unsafe {
        if SetWindowRgn(hwnd, region, redraw) != 0 {
            return true;
        }
        let _ = DeleteObject(region);
    }
    false
}

fn apply_rect_window_region(hwnd: HWND, rect: RECT) -> bool {
    if rect.right <= rect.left || rect.bottom <= rect.top {
        return false;
    }
    unsafe {
        let region = CreateRectRgn(rect.left, rect.top, rect.right, rect.bottom);
        if region.is_invalid() {
            return false;
        }
        if SetWindowRgn(hwnd, region, false) != 0 {
            return true;
        }
        let _ = DeleteObject(region);
    }
    false
}

#[inline]
fn union_rect(a: Rect, b: Rect) -> Rect {
    let x0 = a.x.min(b.x);
    let y0 = a.y.min(b.y);
    let x1 = (a.x + a.w).max(b.x + b.w);
    let y1 = (a.y + a.h).max(b.y + b.h);
    Rect {
        x: x0,
        y: y0,
        w: (x1 - x0).max(0.0),
        h: (y1 - y0).max(0.0),
    }
}

#[inline]
fn clamp_rect_to_canvas(r: Rect, canvas_w: f32, canvas_h: f32) -> Rect {
    let x0 = r.x.clamp(0.0, canvas_w.max(0.0));
    let y0 = r.y.clamp(0.0, canvas_h.max(0.0));
    let x1 = (r.x + r.w).clamp(x0, canvas_w.max(x0));
    let y1 = (r.y + r.h).clamp(y0, canvas_h.max(y0));
    Rect {
        x: x0,
        y: y0,
        w: (x1 - x0).max(0.0),
        h: (y1 - y0).max(0.0),
    }
}

#[inline]
fn rect_contains_rect(outer: RECT, inner: RECT) -> bool {
    outer.left <= inner.left
        && outer.top <= inner.top
        && outer.right >= inner.right
        && outer.bottom >= inner.bottom
}

fn system_animation_enabled() -> bool {
    let mut enabled = BOOL(1);
    unsafe {
        let _ = SystemParametersInfoW(
            SPI_GETCLIENTAREAANIMATION,
            0,
            Some((&mut enabled as *mut BOOL).cast()),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        );
    }
    enabled.as_bool()
}

fn effective_dpi(system_dpi: f32, cfg: &AppConfig) -> f32 {
    if cfg.auto_scale {
        system_dpi.max(96.0)
    } else {
        96.0 * (cfg.manual_scale_percent as f32 / 100.0)
    }
}

fn idle_pill_dimensions(cfg: &AppConfig) -> (f32, f32, f32) {
    if cfg.island_position.is_side() {
        return (MINI_SIZE, MINI_SIZE, MINI_RADIUS);
    }
    if cfg.idle_content == IdleContent::Xiaoyu {
        return (
            XIAOYU_COMPACT_REST_W,
            XIAOYU_COMPACT_H,
            XIAOYU_COMPACT_H * 0.5,
        );
    }
    let h = 26.0;
    let r = h * 0.5;
    let w = match cfg.idle_content {
        IdleContent::Blank => 90.0, // ~3.46:1 authentic iOS cutout proportion
        IdleContent::Time => match cfg.idle_time_style {
            crate::config::IdleTimeStyle::MonthDayCn => {
                if cfg.use_24h_time {
                    120.0 // e.g. "12月2日 00:42"
                } else {
                    134.0 // e.g. "12月2日 12:42 AM"
                }
            }
            crate::config::IdleTimeStyle::MonthDayCnSeconds => {
                if cfg.use_24h_time {
                    138.0 // e.g. "12月2日 00:42:59"
                } else {
                    156.0 // e.g. "12月2日 12:42:59 AM"
                }
            }
            crate::config::IdleTimeStyle::YearMonthDaySlash
            | crate::config::IdleTimeStyle::YearMonthDayDash => {
                if cfg.use_24h_time {
                    138.0 // e.g. "2026/12/07 00:42"
                } else {
                    156.0 // e.g. "2026/12/07 12:42 AM"
                }
            }
            crate::config::IdleTimeStyle::MonthDaySlash => {
                if cfg.use_24h_time {
                    104.0 // e.g. "12/07 00:42"
                } else {
                    122.0 // e.g. "12/07 12:42 AM"
                }
            }
            crate::config::IdleTimeStyle::MonthDayWeek => {
                if cfg.use_24h_time {
                    150.0 // e.g. "12月7日 周一 00:42"
                } else {
                    168.0 // e.g. "12月7日 周一 12:42 AM"
                }
            }
            crate::config::IdleTimeStyle::TimeOnly => {
                if cfg.use_24h_time {
                    90.0 // e.g. "00:42"
                } else {
                    98.0 // e.g. "12:42 AM"
                }
            }
            crate::config::IdleTimeStyle::TimeSecondsOnly => {
                if cfg.use_24h_time {
                    96.0 // e.g. "00:42:59"
                } else {
                    114.0 // e.g. "12:42:59 AM"
                }
            }
        },
        IdleContent::Xiaoyu => XIAOYU_COMPACT_REST_W,
    };
    (w, h, r)
}

fn current_clock_stamp(shows_seconds: bool) -> u32 {
    let st = unsafe { GetLocalTime() };
    let mins = (st.wHour as u32) * 60 + (st.wMinute as u32);
    if shows_seconds {
        mins * 60 + (st.wSecond as u32)
    } else {
        mins
    }
}

fn canvas_dimensions(position: IslandPosition) -> (f32, f32) {
    if position.is_side() {
        (SIDE_CANVAS_W, SIDE_CANVAS_H)
    } else {
        (MIN_CANVAS_W_DIP, CANVAS_H_DIP)
    }
}

/// 附着卡片形变与跨锚点滑移弹簧参数（对齐原版 spring.morph.retarget，清脆跟手不晃动）。
fn attached_retarget_tuning(k: f32, bounce: f32) -> (f32, f32) {
    ((k * 1.25).clamp(260.0, 340.0), (bounce * 0.45).clamp(0.12, 0.20))
}

/// 解析展开目标对应的主条锚点（相对主条中心的水平偏移 dx 与起始锚宽），让卡片从触发源处拉出。
fn resolve_attached_anchor(
    main_w: f32,
    widget_anim: crate::widgets::WidgetAnimFrame,
    standalone_widgets: bool,
    target: crate::widgets::ExpandedTarget,
    base_anchor_dx: Option<f32>,
) -> (f32, f32) {
    let half_w = (main_w * 0.5).max(16.0);
    match target {
        crate::widgets::ExpandedTarget::Widget(wk) => {
            let v_pill = Rect { x: -half_w, y: 0.0, w: main_w, h: 34.0 };
            let rects = crate::widgets::compute_widget_hit_rects(widget_anim, v_pill, standalone_widgets);
            let r = rects[wk.index()].1;
            if r.w > 1.0 {
                (r.x + r.w * 0.5, r.w)
            } else {
                (0.0, main_w)
            }
        }
        crate::widgets::ExpandedTarget::Base => {
            let base_l = -half_w;
            let base_r = if !standalone_widgets && widget_anim.ext_width > 0.1 {
                (half_w - widget_anim.ext_width).max(base_l + 32.0)
            } else {
                half_w
            };
            let base_w = (base_r - base_l).max(32.0);
            let dx = match base_anchor_dx {
                Some(raw) => {
                    let inset = (base_w * 0.5).min(18.0);
                    raw.clamp(base_l + inset, base_r - inset)
                }
                None => 0.5 * (base_l + base_r),
            };
            let anchor_w = base_w.clamp(32.0, 96.0);
            (dx, anchor_w)
        }
    }
}

/// 附着展开面板锁定目标尺寸的居中排版矩形：避免底边贴齐向上推挤形成“抽屉硬插”感，内部零挤压重排。
fn attached_panel_layout_rect(
    aux: Rect,
    target_w: f32,
    target_h: f32,
    _bottom_anchor: bool,
) -> Rect {
    let w = target_w.max(aux.w);
    let h = target_h.max(aux.h);
    let x = aux.x + (aux.w - w) * 0.5;
    let y = aux.y + (aux.h - h) * 0.5;
    Rect { x, y, w, h }
}

fn place_pill(cfg: &AppConfig, (canvas_w, canvas_h): (f32, f32), w: f32, h: f32) -> Rect {
    let (x, y) = match cfg.island_position {
        IslandPosition::Top => ((canvas_w - w) * 0.5, cfg.top_offset.max(4.0)),
        IslandPosition::Bottom => (
            (canvas_w - w) * 0.5,
            (canvas_h - cfg.bottom_offset.max(4.0) - h).max(4.0),
        ),
        IslandPosition::Left => (0.0, (canvas_h - h) * 0.5),
        IslandPosition::Right => (canvas_w - w, (canvas_h - h) * 0.5),
    };
    Rect { x, y, w, h }
}

#[cfg(test)]
mod pager_tests {
    use super::*;

    fn mock_media(app_id: &str, title: &str) -> MediaSnapshot {
        MediaSnapshot {
            has_session: true,
            is_playing: true,
            title: title.into(),
            app_id: app_id.into(),
            source_app: app_id.into(),
            ..MediaSnapshot::default()
        }
    }

    #[test]
    fn pager_never_flashes_new_session_before_invisible_handoff() {
        let mut pager = SessionPager::new(290.0, 0.34);
        let sess_a = mock_media("cloudmusic.exe", "Song A");
        let sess_b = mock_media("msedge.exe", "Video B");

        pager.start(1, &sess_a);
        assert_eq!(pager.phase, PagePhase::WindUp);

        for _ in 0..3 {
            assert!(pager.update(0.016, &sess_b, true));
            assert_eq!(pager.displayed_media(&sess_b).app_id, "cloudmusic.exe");
            assert!(pager.slide_spring.value >= 0.0); // reverse pull right (+x)
            assert_eq!(pager.opacity, 1.0);
        }

        let mut saw_exit = false;
        let mut saw_zero_handoff = false;
        for _ in 0..20 {
            pager.update(0.010, &sess_b, true);
            match pager.phase {
                PagePhase::Exit => {
                    saw_exit = true;
                    assert_eq!(pager.displayed_media(&sess_b).app_id, "cloudmusic.exe");
                }
                PagePhase::WaitSwap => {
                    saw_zero_handoff = true;
                    assert_eq!(pager.opacity, 0.0);
                }
                PagePhase::Enter => {
                    assert_eq!(pager.displayed_media(&sess_b).app_id, "msedge.exe");
                    break;
                }
                _ => {}
            }
        }
        assert!(saw_exit, "should pass through Exit phase");
        assert!(saw_zero_handoff, "should hand off at opacity == 0.0");

        for _ in 0..120 {
            if !pager.update(0.016, &sess_b, true) {
                break;
            }
        }
        assert_eq!(pager.phase, PagePhase::Idle);
        assert!(pager.outgoing.is_none());
        assert_eq!(pager.opacity, 1.0);
        assert_eq!(pager.slide_spring.value, 0.0);
    }

    #[test]
    fn pager_waits_invisibly_for_slow_smtc_then_enters() {
        let mut pager = SessionPager::new(290.0, 0.34);
        let sess_a = mock_media("cloudmusic.exe", "Song A");
        let sess_b = mock_media("spotify.exe", "Song B");

        pager.start(-1, &sess_a);
        for _ in 0..20 {
            pager.update(0.010, &sess_a, true);
            if pager.phase == PagePhase::WaitSwap {
                break;
            }
        }
        assert_eq!(pager.phase, PagePhase::WaitSwap);
        assert_eq!(pager.opacity, 0.0);

        pager.update(0.030, &sess_a, true);
        assert_eq!(pager.phase, PagePhase::WaitSwap);
        assert_eq!(pager.opacity, 0.0);

        pager.update(0.010, &sess_b, true);
        assert_eq!(pager.phase, PagePhase::Enter);
        assert_eq!(pager.displayed_media(&sess_b).app_id, "spotify.exe");
        assert!(pager.slide_spring.value < 0.0);
    }

    #[test]
    fn pager_disables_blur_in_performance_mode() {
        let mut pager = SessionPager::new(290.0, 0.34);
        let sess_a = mock_media("a.exe", "A");
        let sess_b = mock_media("b.exe", "B");
        pager.start(1, &sess_a);
        for _ in 0..150 {
            let active = pager.update(0.016, &sess_b, false);
            assert_eq!(pager.blur_pulse, 0.0);
            if !active {
                break;
            }
        }
        assert_eq!(pager.phase, PagePhase::Idle);
    }

    #[test]
    fn pager_cancel_clears_frozen_snapshot_immediately() {
        let mut pager = SessionPager::new(290.0, 0.34);
        let sess_a = mock_media("a.exe", "A");
        pager.start(1, &sess_a);
        pager.update(0.020, &sess_a, true);
        pager.cancel();
        assert_eq!(pager.phase, PagePhase::Idle);
        assert!(pager.outgoing.is_none());
        assert_eq!(pager.opacity, 1.0);
        assert_eq!(pager.slide_spring.value, 0.0);
        assert_eq!(pager.blur_pulse, 0.0);
    }

    #[test]
    fn unified_pages_prioritize_media_sessions_then_expandable_widgets_in_island_order() {
        use crate::smtc::SmtcSessionEntry;
        use crate::widgets::{ExpandedTarget, WidgetKind};

        let mut cfg = AppConfig::default();
        cfg.set_widget_enabled(WidgetKind::Weather, true);
        cfg.set_widget_enabled(WidgetKind::Resource, true);
        cfg.set_widget_enabled(WidgetKind::Network, true);
        cfg.resource_expand_mode = crate::config::WidgetExpandMode::Disabled;
        cfg.network_expand_mode = crate::config::WidgetExpandMode::PageOnly;
        assert!(!cfg.can_direct_expand_widget(WidgetKind::Network));
        assert!(cfg.can_page_widget(WidgetKind::Network));

        let mut media = mock_media("a.exe", "Track A");
        media.available_sessions = vec![
            SmtcSessionEntry {
                source_id: "a.exe".into(),
                display_name: "App A".into(),
                is_playing: true,
            },
            SmtcSessionEntry {
                source_id: "b.exe".into(),
                display_name: "App B".into(),
                is_playing: false,
            },
        ];

        let pages = build_expanded_pages(&cfg, &media, false, false, ExpandedTarget::Base);
        assert_eq!(
            pages,
            vec![
                ExpandedPage::MediaSession("a.exe".into()),
                ExpandedPage::MediaSession("b.exe".into()),
                ExpandedPage::Widget(WidgetKind::Weather),
                ExpandedPage::Widget(WidgetKind::Network),
            ]
        );
        assert_eq!(step_expanded_page(&pages, 0, 1), Some(&ExpandedPage::MediaSession("b.exe".into())));
        assert_eq!(step_expanded_page(&pages, 1, 1), Some(&ExpandedPage::Widget(WidgetKind::Weather)));
        assert_eq!(step_expanded_page(&pages, 2, 1), Some(&ExpandedPage::Widget(WidgetKind::Network)));
        assert_eq!(step_expanded_page(&pages, 3, 1), Some(&ExpandedPage::MediaSession("a.exe".into())));
        assert_eq!(step_expanded_page(&pages, 2, -1), Some(&ExpandedPage::MediaSession("b.exe".into())));

        cfg.widget_expand_enabled = false;
        let media_only = build_expanded_pages(&cfg, &media, false, false, ExpandedTarget::Base);
        assert_eq!(
            media_only,
            vec![
                ExpandedPage::MediaSession("a.exe".into()),
                ExpandedPage::MediaSession("b.exe".into()),
            ]
        );
        assert_eq!(
            expanded_page_nav(&cfg, &media, false, false, ExpandedTarget::Base),
            (false, true)
        );
    }

    #[test]
    fn unified_pages_connect_idle_and_widgets_and_commit_target_at_invisible_midpoint() {
        use crate::widgets::{ExpandedTarget, WidgetKind};

        let mut cfg = AppConfig::default();
        cfg.set_widget_enabled(WidgetKind::Weather, true);
        let idle = MediaSnapshot::default();

        let pages = build_expanded_pages(&cfg, &idle, false, false, ExpandedTarget::Base);
        assert_eq!(
            pages,
            vec![ExpandedPage::Idle, ExpandedPage::Widget(WidgetKind::Weather)]
        );
        assert_eq!(
            expanded_page_nav(&cfg, &idle, false, false, ExpandedTarget::Base),
            (false, true)
        );
        assert_eq!(
            expanded_page_nav(
                &cfg,
                &idle,
                false,
                false,
                ExpandedTarget::Widget(WidgetKind::Weather)
            ),
            (true, false)
        );

        let mut pager = SessionPager::new(290.0, 0.34);
        pager.start_transition(
            1,
            &idle,
            ExpandedTarget::Base,
            ExpandedTarget::Widget(WidgetKind::Weather),
            false,
        );
        let mut committed = None;
        for _ in 0..40 {
            pager.update(0.008, &idle, true);
            if let Some(t) = pager.take_committed_target() {
                committed = Some(t);
                assert_eq!(pager.opacity, 0.0, "target must commit while invisible");
                break;
            }
        }
        assert_eq!(committed, Some(ExpandedTarget::Widget(WidgetKind::Weather)));
        assert_eq!(
            pager.displayed_target(ExpandedTarget::Widget(WidgetKind::Weather)),
            ExpandedTarget::Widget(WidgetKind::Weather)
        );
    }

    #[test]
    fn hover_bridge_and_cursor_movement_helpers_prevent_wing_oscillation() {
        let compact_wing = RECT {
            left: 740,
            top: 8,
            right: 1180,
            bottom: 36,
        };
        let expanded_card = RECT {
            left: 860,
            top: 8,
            right: 1060,
            bottom: 150,
        };
        assert!(point_in_screen_rect(1170, 20, compact_wing, 3));
        assert!(point_in_expand_bridge(
            820,
            70,
            compact_wing,
            Some(expanded_card),
            false,
            3
        ));
        assert!(point_in_expand_bridge(
            1100,
            70,
            compact_wing,
            Some(expanded_card),
            false,
            3
        ));
        assert!(!point_in_expand_bridge(
            750,
            120,
            compact_wing,
            Some(expanded_card),
            false,
            3
        ));
        assert!(!point_in_expand_bridge(
            1170,
            120,
            compact_wing,
            Some(expanded_card),
            false,
            3
        ));
        let bottom_compact = RECT {
            left: 740,
            top: 1044,
            right: 1180,
            bottom: 1072,
        };
        let bottom_expanded = RECT {
            left: 860,
            top: 930,
            right: 1060,
            bottom: 1072,
        };
        assert!(point_in_expand_bridge(
            820,
            1000,
            bottom_compact,
            Some(bottom_expanded),
            true,
            3
        ));
        assert!(!point_in_expand_bridge(
            750,
            950,
            bottom_compact,
            Some(bottom_expanded),
            true,
            3
        ));
        let mut layout = renderer::IslandLayout::default();
        layout.pill = renderer::Rect {
            x: 100.0,
            y: 10.0,
            w: 320.0,
            h: 142.0,
        };
        layout.btn_page_prev = renderer::Rect {
            x: 101.0,
            y: 64.0,
            w: 14.0,
            h: 34.0,
        };
        layout.btn_page_next = renderer::Rect {
            x: 405.0,
            y: 64.0,
            w: 14.0,
            h: 34.0,
        };
        assert!(point_in_pager_keep_margin(&layout, 92.0, 80.0, 10.0));
        assert!(point_in_pager_keep_margin(&layout, 428.0, 80.0, 10.0));
        assert!(!point_in_pager_keep_margin(&layout, 88.0, 80.0, 10.0));
        assert!(!point_in_pager_keep_margin(&layout, 432.0, 80.0, 10.0));
        assert!(!point_in_pager_keep_margin(&layout, 95.0, 20.0, 10.0));
        // 附着展开模式：翻页条位于下方 panel_rect 内，保留区应跟踪 panel_rect 而非上方 pill。
        layout.pill = renderer::Rect { x: 160.0, y: 8.0, w: 200.0, h: 34.0 };
        layout.panel_rect = renderer::Rect { x: 100.0, y: 48.0, w: 320.0, h: 142.0 };
        layout.btn_page_prev = renderer::Rect { x: 101.0, y: 102.0, w: 14.0, h: 34.0 };
        layout.btn_page_next = renderer::Rect { x: 405.0, y: 102.0, w: 14.0, h: 34.0 };
        assert!(point_in_pager_keep_margin(&layout, 92.0, 118.0, 10.0));
        assert!(point_in_pager_keep_margin(&layout, 428.0, 118.0, 10.0));
        assert!(!point_in_pager_keep_margin(&layout, 92.0, 24.0, 10.0));
        assert!(!cursor_moved_beyond((1170, 20), (1172, 21), 4));
        assert!(cursor_moved_beyond((1170, 20), (1174, 20), 4));
        // 附着展开面板锁定目标尺寸并居中对齐 aux：进退场不挤压布局且无“抽屉顶推”感，到位后与 aux 完全重合。
        let half_aux = renderer::Rect { x: 240.0, y: 24.0, w: 280.0, h: 72.0 };
        let top_panel = attached_panel_layout_rect(half_aux, 320.0, 142.0, false);
        assert!((top_panel.w - 320.0).abs() < 0.01 && (top_panel.h - 142.0).abs() < 0.01);
        assert!(((top_panel.y + top_panel.h * 0.5) - (half_aux.y + half_aux.h * 0.5)).abs() < 0.01);
        let bot_panel = attached_panel_layout_rect(half_aux, 320.0, 142.0, true);
        assert!(((bot_panel.y + bot_panel.h * 0.5) - (half_aux.y + half_aux.h * 0.5)).abs() < 0.01);
        let full_aux = renderer::Rect { x: 220.0, y: 48.0, w: 320.0, h: 142.0 };
        assert_eq!(attached_panel_layout_rect(full_aux, 320.0, 142.0, false), full_aux);

        // 锚点解析：组件目标精准对齐主条槽位，Base 目标跟随悬停偏移且受限于主内容段。
        let mut anim = crate::widgets::WidgetAnimFrame::default();
        anim.content_width = 160.0;
        anim.ext_width = 176.0;
        let wi = crate::widgets::WidgetKind::Weather.index();
        anim.opacity[wi] = 1.0;
        anim.slot_x[wi] = 110.0;
        anim.slot_w[wi] = 44.0;
        let (w_dx, w_w) = resolve_attached_anchor(
            520.0,
            anim,
            false,
            crate::widgets::ExpandedTarget::Widget(crate::widgets::WidgetKind::Weather),
            None,
        );
        assert!(w_dx > 180.0 && w_w >= 44.0);
        let (b_cursor_dx, _) = resolve_attached_anchor(
            520.0,
            anim,
            false,
            crate::widgets::ExpandedTarget::Base,
            Some(-210.0),
        );
        assert!((b_cursor_dx - (-210.0)).abs() < 0.01);
        let (b_default_dx, _) = resolve_attached_anchor(
            520.0,
            anim,
            false,
            crate::widgets::ExpandedTarget::Base,
            None,
        );
        assert!(b_default_dx < -70.0);
    }

    #[test]
    fn passthrough_fade_smoothly_hides_reverses_and_restores() {
        let mut fade = 1.0;
        let mut vis = 1.0;
        let mut anim = false;
        for _ in 0..8 {
            let (f, v, a) = step_passthrough_fade(fade, 0.0, 0.01, true);
            assert!(f < fade);
            assert!(v < vis);
            assert!(a);
            fade = f;
            vis = v;
            anim = a;
        }
        assert!(anim && fade > 0.0 && fade < 1.0);
        let mid = fade;
        let (f_rev, v_rev, a_rev) = step_passthrough_fade(fade, 1.0, 0.02, true);
        assert!(f_rev > mid);
        assert!(v_rev > vis);
        assert!(a_rev);
        let mut cur = f_rev;
        for _ in 0..30 {
            let (f, _, _) = step_passthrough_fade(cur, 1.0, 0.016, true);
            cur = f;
        }
        let (f_done, v_done, a_done) = step_passthrough_fade(cur, 1.0, 0.016, true);
        assert_eq!(f_done, 1.0);
        assert_eq!(v_done, 1.0);
        assert!(!a_done);
        let (f_snap, v_snap, _) = step_passthrough_fade(1.0, 0.0, 0.016, false);
        assert_eq!(f_snap, 0.0);
        assert_eq!(v_snap, 0.0);
    }

    #[test]
    fn anim_envelope_rect_union_and_containment_are_monotonic() {
        let a = Rect { x: 120.0, y: 8.0, w: 320.0, h: 180.0 };
        let b = Rect { x: 380.0, y: 8.0, w: 420.0, h: 290.0 };
        let u = union_rect(a, b);
        assert_eq!(u, Rect { x: 120.0, y: 8.0, w: 680.0, h: 290.0 });
        let clamped = clamp_rect_to_canvas(
            Rect { x: -10.0, y: -5.0, w: 900.0, h: 400.0 },
            760.0,
            336.0,
        );
        assert_eq!(clamped, Rect { x: 0.0, y: 0.0, w: 760.0, h: 336.0 });
        let env = RECT { left: 100, top: 0, right: 900, bottom: 380 };
        assert!(rect_contains_rect(env, RECT { left: 120, top: 8, right: 860, bottom: 360 }));
        assert!(!rect_contains_rect(env, RECT { left: 95, top: 8, right: 860, bottom: 360 }));
        assert!(!rect_contains_rect(env, RECT { left: 120, top: 8, right: 905, bottom: 360 }));
    }
}

const PAGER_OUTER_KEEP_MARGIN_DIP: f32 = 10.0;

#[inline]
fn point_in_screen_rect(x: i32, y: i32, r: RECT, pad: i32) -> bool {
    x >= r.left - pad && x <= r.right + pad && y >= r.top - pad && y <= r.bottom + pad
}

fn point_in_expand_bridge(
    x: i32,
    y: i32,
    bridge: RECT,
    expanded: Option<RECT>,
    is_bottom: bool,
    pad: i32,
) -> bool {
    if point_in_screen_rect(x, y, bridge, pad) {
        return true;
    }
    let Some(exp) = expanded else {
        return false;
    };
    let b_left = bridge.left - pad;
    let b_right = bridge.right + pad;
    let b_top = bridge.top - pad;
    let b_bottom = bridge.bottom + pad;
    let e_left = exp.left - pad;
    let e_right = exp.right + pad;
    let e_top = exp.top - pad;
    let e_bottom = exp.bottom + pad;

    if !is_bottom {
        let dy = e_bottom - b_bottom;
        if dy > 0 && y >= b_bottom && y <= e_bottom {
            let t = (y - b_bottom) as f32 / dy as f32;
            if b_left < e_left {
                let min_x = b_left as f32 + t * (e_left - b_left) as f32;
                if (x as f32) >= min_x && x <= e_left {
                    return true;
                }
            }
            if b_right > e_right {
                let max_x = b_right as f32 + t * (e_right - b_right) as f32;
                if x >= e_right && (x as f32) <= max_x {
                    return true;
                }
            }
        }
    } else {
        let dy = b_top - e_top;
        if dy > 0 && y >= e_top && y <= b_top {
            let t = (b_top - y) as f32 / dy as f32;
            if b_left < e_left {
                let min_x = b_left as f32 + t * (e_left - b_left) as f32;
                if (x as f32) >= min_x && x <= e_left {
                    return true;
                }
            }
            if b_right > e_right {
                let max_x = b_right as f32 + t * (e_right - b_right) as f32;
                if x >= e_right && (x as f32) <= max_x {
                    return true;
                }
            }
        }
    }
    false
}

#[inline]
fn point_in_pager_keep_margin(
    layout: &renderer::IslandLayout,
    lx: f32,
    ly: f32,
    margin: f32,
) -> bool {
    let host = if layout.panel_rect.w > 0.0 && layout.panel_rect.h > 0.0 {
        layout.panel_rect
    } else {
        layout.pill
    };
    let pill_top = host.y;
    let pill_bottom = host.y + host.h;
    let prev = layout.btn_page_prev;
    if prev.w > 0.0 && prev.h > 0.0 {
        let y0 = (prev.y - 6.0).max(pill_top);
        let y1 = (prev.y + prev.h + 6.0).min(pill_bottom);
        if ly >= y0 && ly <= y1 && lx >= host.x - margin && lx <= host.x + 2.0 {
            return true;
        }
    }
    let next = layout.btn_page_next;
    if next.w > 0.0 && next.h > 0.0 {
        let y0 = (next.y - 6.0).max(pill_top);
        let y1 = (next.y + next.h + 6.0).min(pill_bottom);
        let pill_right = host.x + host.w;
        if ly >= y0 && ly <= y1 && lx >= pill_right - 2.0 && lx <= pill_right + margin {
            return true;
        }
    }
    false
}

fn step_passthrough_fade(current: f32, target: f32, dt: f32, motion_enabled: bool) -> (f32, f32, bool) {
    let cur = clamp01(current);
    let dst = clamp01(target);
    let next = if !motion_enabled {
        dst
    } else if (cur - dst).abs() <= 0.001 {
        dst
    } else if dst < cur {
        (cur - dt / PASSTHROUGH_FADE_OUT_SECS).max(dst)
    } else {
        (cur + dt / PASSTHROUGH_FADE_IN_SECS).min(dst)
    };
    let animating = (next - dst).abs() > 0.001 || (next - cur).abs() > 0.001;
    let visual = next * next * (3.0 - 2.0 * next);
    (next, visual, animating)
}

#[inline]
fn cursor_moved_beyond(a: (i32, i32), b: (i32, i32), threshold_px: i32) -> bool {
    (b.0 - a.0).abs() >= threshold_px || (b.1 - a.1).abs() >= threshold_px
}
