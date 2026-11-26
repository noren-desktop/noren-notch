mod anim;
mod render;

use std::collections::HashMap;
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use noren_sdk::protocol::{CAP_LAYOUT_RESERVED_AREA, CAP_OSD_WORKSPACE};
use noren_sdk::schema::FieldValue;
use noren_sdk::theme::{load_theme, ResolvedTheme};
use noren_sdk::NipEvent;
use serde_json::json;
use windows::core::{w, BOOL};
use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, WAIT_OBJECT_0, WPARAM};
use windows::Win32::Graphics::Dwm::{
    DwmGetWindowAttribute, DwmSetWindowAttribute, DWMWA_CLOAKED, DWMWA_TRANSITIONS_FORCEDISABLED,
};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MonitorFromPoint, ScreenToClient, MONITORINFO, MONITOR_DEFAULTTOPRIMARY,
};
use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress, LoadLibraryW};
use windows::Win32::System::Threading::INFINITE;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, RegisterHotKey, UnregisterHotKey, VK_ESCAPE, VK_LBUTTON,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DispatchMessageW, EnumWindows, GetClassNameW, GetCursorPos,
    GetWindowLongW, GetWindowRect, IsIconic, IsWindowVisible, KillTimer, LoadCursorW,
    MsgWaitForMultipleObjectsEx, PeekMessageW, PostMessageW, PostQuitMessage, RegisterClassW,
    SetTimer, SetWindowPos, ShowWindow, TranslateMessage, GWL_EXSTYLE, HTCLIENT, HTTRANSPARENT,
    HWND_TOPMOST, IDC_ARROW, MSG, MWMO_INPUTAVAILABLE, PM_REMOVE, QS_ALLINPUT, SWP_NOACTIVATE,
    SW_HIDE, SW_SHOWNOACTIVATE, WM_APP, WM_DESTROY, WM_ERASEBKGND, WM_HOTKEY, WM_KEYDOWN,
    WM_LBUTTONDOWN, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_NCHITTEST, WM_PAINT, WM_QUIT,
    WM_SETTINGCHANGE, WM_TIMER, WNDCLASSW, WS_EX_APPWINDOW, WS_EX_LAYERED, WS_EX_NOACTIVATE,
    WS_EX_NOREDIRECTIONBITMAP, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
};

use crate::config::{build_notch_manifest, parse_hotkey_chord, set_autostart, NotchConfig};
use crate::lyrics::{active_lyric_index, LyricsResult, LyricsService, LyricsSnapshot, WM_APP_LYRICS_UPDATED};
use crate::media::{MediaCommand, MediaInfo, MediaService, WM_APP_MEDIA_UPDATED};
use crate::nip::{
    NotchNipRuntime, WorkspaceOsdPayload, TRAY_ACT_AUTOSTART, TRAY_ACT_DASHBOARD, TRAY_ACT_MEDIA,
    TRAY_ACT_STATS, WM_APP_NIP_EVENT, WM_APP_QUIT, WM_APP_TRAY_ACTION,
};
use crate::stats::{StatsBundle, StatsMode, StatsService, WM_APP_STATS_UPDATED};
use crate::visualizer::{AudioVizFrame, VisualizerService, WM_APP_VIZ_FRAME};
use crate::weather::{WeatherInfo, WeatherService, WM_APP_WEATHER_UPDATED};

use anim::{approach, clamp01, Spring};
use render::{
    notch_rect_dip, DcompRenderer, DisplayMode, HitAction, HitTarget, NotchTab, RenderInput,
    FILLET_DIP, FLOAT_MARGIN_DIP,
};

pub const WM_APP_EDGE_OPEN: u32 = WM_APP + 30;
pub const WM_APP_EDGE_CLOSE: u32 = WM_APP + 31;
pub const WM_APP_SHOW_DASHBOARD: u32 = WM_APP + 32;

const HOTKEY_TOGGLE_ID: i32 = 1;
const TIMER_CLOCK: usize = 2;
const TIMER_OSD_HIDE: usize = 3;

const PANEL_W: f32 = 740.0;
const PANEL_H: f32 = 344.0;
const COMPACT_IDLE_W: f32 = 248.0;
const COMPACT_MEDIA_W: f32 = 276.0;
const COMPACT_H: f32 = 38.0;
const OSD_W: f32 = 252.0;
const OSD_H: f32 = 46.0;
const LYRICS_PILL_W: f32 = 430.0;
const LYRICS_PILL_H: f32 = 38.0;

const CANVAS_W_DIP: f32 = PANEL_W + 2.0 * FILLET_DIP + 24.0;
const CANVAS_H_DIP: f32 = PANEL_H + FLOAT_MARGIN_DIP + 44.0;
const PIN_GRACE: Duration = Duration::from_secs(6);

#[derive(Clone, Copy, Debug)]
struct EdgeShared {
    hot_edge_width_pct: u32,
    edge_dwell_ms: u32,
    hide_delay_ms: u32,
    reserved_top_px: i32,
    panel_open: bool,
    pinned_open: bool,
    win_rect: RECT,
}

impl Default for EdgeShared {
    fn default() -> Self {
        Self {
            hot_edge_width_pct: 35,
            edge_dwell_ms: 180,
            hide_delay_ms: 380,
            reserved_top_px: 0,
            panel_open: false,
            pinned_open: false,
            win_rect: RECT::default(),
        }
    }
}

struct EdgeMonitor {
    shared: Arc<Mutex<EdgeShared>>,
    stop: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
}

impl EdgeMonitor {
    fn start(hwnd_raw: isize, cfg: &NotchConfig) -> Self {
        let shared = Arc::new(Mutex::new(EdgeShared {
            hot_edge_width_pct: cfg.hot_edge_width_pct,
            edge_dwell_ms: cfg.edge_dwell_ms,
            hide_delay_ms: cfg.hide_delay_ms,
            ..Default::default()
        }));
        let stop = Arc::new(AtomicBool::new(false));
        let shared_bg = Arc::clone(&shared);
        let stop_bg = Arc::clone(&stop);

        let worker = thread::spawn(move || {
            let mut dwell_since: Option<Instant> = None;
            let mut leave_since: Option<Instant> = None;
            let mut entered_open = false;
            let mut prev_lmb = false;
            let mut open_posted = false;
            let mut cooldown_until: Option<Instant> = None;

            while !stop_bg.load(Ordering::Acquire) {
                let st = shared_bg.lock().map(|g| *g).unwrap_or_default();
                let mut pt = POINT::default();
                let got_pt = unsafe { GetCursorPos(&mut pt).is_ok() };
                let lmb_down =
                    unsafe { (GetAsyncKeyState(VK_LBUTTON.0 as i32) as u16) & 0x8000 != 0 };
                let lmb_just_pressed = lmb_down && !prev_lmb;
                prev_lmb = lmb_down;

                let mon = primary_monitor_rect();
                let mon_w = (mon.right - mon.left).max(320);

                if got_pt {
                    if st.panel_open {
                        open_posted = false;
                        dwell_since = None;

                        let pad = 12;
                        let inside = pt.x >= st.win_rect.left - pad
                            && pt.x <= st.win_rect.right + pad
                            && pt.y >= st.win_rect.top - pad
                            && pt.y <= st.win_rect.bottom + pad;

                        if inside {
                            entered_open = true;
                            leave_since = None;
                        } else if st.pinned_open && lmb_just_pressed {
                            cooldown_until = Some(Instant::now() + Duration::from_millis(250));
                            unsafe {
                                let _ = PostMessageW(
                                    Some(HWND(hwnd_raw as *mut c_void)),
                                    WM_APP_EDGE_CLOSE,
                                    WPARAM(0),
                                    LPARAM(0),
                                );
                            }
                        } else if !st.pinned_open || entered_open {
                            let since = leave_since.get_or_insert_with(Instant::now);
                            if since.elapsed() >= Duration::from_millis(st.hide_delay_ms as u64) {
                                leave_since = None;
                                entered_open = false;
                                cooldown_until = Some(Instant::now() + Duration::from_millis(250));
                                unsafe {
                                    let _ = PostMessageW(
                                        Some(HWND(hwnd_raw as *mut c_void)),
                                        WM_APP_EDGE_CLOSE,
                                        WPARAM(0),
                                        LPARAM(0),
                                    );
                                }
                            }
                        }
                    } else {
                        entered_open = false;
                        leave_since = None;
                        let in_cooldown = cooldown_until.is_some_and(|t| Instant::now() < t);
                        if lmb_down || in_cooldown {
                            dwell_since = None;
                            open_posted = false;
                        } else {
                            let half_w = (mon_w as f64 * (st.hot_edge_width_pct as f64 / 200.0))
                                .round() as i32;
                            let center_x = mon.left + mon_w / 2;
                            let zone_top = mon.top + st.reserved_top_px;
                            let in_hot_edge = pt.x >= center_x - half_w
                                && pt.x <= center_x + half_w
                                && pt.y >= zone_top
                                && pt.y <= zone_top + 2;

                            if in_hot_edge {
                                let since = dwell_since.get_or_insert_with(Instant::now);
                                if !open_posted
                                    && since.elapsed()
                                        >= Duration::from_millis(st.edge_dwell_ms as u64)
                                {
                                    open_posted = true;
                                    unsafe {
                                        let _ = PostMessageW(
                                            Some(HWND(hwnd_raw as *mut c_void)),
                                            WM_APP_EDGE_OPEN,
                                            WPARAM(0),
                                            LPARAM(0),
                                        );
                                    }
                                }
                            } else {
                                dwell_since = None;
                                open_posted = false;
                            }
                        }
                    }

                    let near_top = pt.y <= mon.top + st.reserved_top_px + 96;
                    let sleep_dur = if st.panel_open || near_top {
                        Duration::from_millis(25)
                    } else {
                        Duration::from_millis(140)
                    };
                    thread::sleep(sleep_dur);
                } else {
                    thread::sleep(Duration::from_millis(120));
                }
            }
        });

        Self {
            shared,
            stop,
            worker: Some(worker),
        }
    }

    fn update(&self, f: impl FnOnce(&mut EdgeShared)) {
        if let Ok(mut g) = self.shared.lock() {
            f(&mut g);
        }
    }

    fn shutdown(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(h) = self.worker.take() {
            let _ = h.join();
        }
    }
}

impl Drop for EdgeMonitor {
    fn drop(&mut self) {
        self.shutdown();
    }
}

struct NearNotchProbe {
    self_hwnd: isize,
    zx0: i32,
    zx1: i32,
    zy0: i32,
    zy1: i32,
    found: bool,
}

fn is_shell_class(class: &str) -> bool {
    matches!(
        class,
        "Shell_TrayWnd"
            | "Shell_SecondaryTrayWnd"
            | "Progman"
            | "WorkerW"
            | "NotifyIconOverflowWindow"
            | "TopLevelWindowForOverflowXamlIsland"
            | "Xaml_WindowedPopupClass"
            | "ForegroundStaging"
    )
}

unsafe extern "system" fn enum_near_notch_cb(hwnd: HWND, lparam: LPARAM) -> BOOL {
    let probe = &mut *(lparam.0 as *mut NearNotchProbe);
    if hwnd.0 as isize == probe.self_hwnd {
        return BOOL(1);
    }
    if !IsWindowVisible(hwnd).as_bool() || IsIconic(hwnd).as_bool() {
        return BOOL(1);
    }
    let mut cloaked: u32 = 0;
    if DwmGetWindowAttribute(
        hwnd,
        DWMWA_CLOAKED,
        (&mut cloaked as *mut u32).cast::<c_void>(),
        std::mem::size_of::<u32>() as u32,
    )
    .is_ok()
        && cloaked != 0
    {
        return BOOL(1);
    }
    let ex_style = GetWindowLongW(hwnd, GWL_EXSTYLE) as u32;
    if (ex_style & WS_EX_TOOLWINDOW.0) != 0 && (ex_style & WS_EX_APPWINDOW.0) == 0 {
        return BOOL(1);
    }
    if (ex_style & (WS_EX_LAYERED.0 | WS_EX_TRANSPARENT.0))
        == (WS_EX_LAYERED.0 | WS_EX_TRANSPARENT.0)
    {
        return BOOL(1);
    }
    let mut cls_buf = [0u16; 128];
    let len = GetClassNameW(hwnd, &mut cls_buf) as usize;
    if len > 0 {
        let cls = String::from_utf16_lossy(&cls_buf[..len]);
        if is_shell_class(&cls) {
            return BOOL(1);
        }
    }
    let mut rc = RECT::default();
    if GetWindowRect(hwnd, &mut rc).is_err() {
        return BOOL(1);
    }
    if rc.right - rc.left < 80 || rc.bottom - rc.top < 80 {
        return BOOL(1);
    }
    if rc.right > probe.zx0
        && rc.left < probe.zx1
        && rc.bottom > probe.zy0
        && rc.top < probe.zy1
    {
        probe.found = true;
        return BOOL(0);
    }
    BOOL(1)
}

fn has_window_near_notch(mon: RECT, scale: f32, self_hwnd: HWND) -> bool {
    let half_w = (260.0 * scale).round() as i32;
    let near_h = (96.0 * scale).round() as i32;
    let center_x = mon.left + (mon.right - mon.left) / 2;
    let mut probe = NearNotchProbe {
        self_hwnd: self_hwnd.0 as isize,
        zx0: center_x - half_w,
        zx1: center_x + half_w,
        zy0: mon.top,
        zy1: mon.top + near_h,
        found: false,
    };
    unsafe {
        let _ = EnumWindows(
            Some(enum_near_notch_cb),
            LPARAM((&mut probe as *mut NearNotchProbe) as isize),
        );
    }
    probe.found
}

fn primary_monitor_rect() -> RECT {
    unsafe {
        let hmon = MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY);
        let mut mi = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if GetMonitorInfoW(hmon, &mut mi).as_bool() {
            return mi.rcMonitor;
        }
    }
    RECT {
        left: 0,
        top: 0,
        right: 1920,
        bottom: 1080,
    }
}

fn enable_native_dark_menus() {
    unsafe {
        let Ok(ux) = LoadLibraryW(w!("uxtheme.dll")) else {
            return;
        };
        type SetPreferredAppModeFn = unsafe extern "system" fn(i32) -> i32;
        type FlushMenuThemesFn = unsafe extern "system" fn();
        if let Some(f) = GetProcAddress(ux, windows::core::PCSTR(135usize as *const u8)) {
            let set_mode: SetPreferredAppModeFn = std::mem::transmute(f);
            let _ = set_mode(1);
        }
        if let Some(f) = GetProcAddress(ux, windows::core::PCSTR(136usize as *const u8)) {
            let flush: FlushMenuThemesFn = std::mem::transmute(f);
            flush();
        }
    }
}

static STATE_PTR: Mutex<usize> = Mutex::new(0);

fn tab_index(tab: NotchTab) -> f32 {
    match tab {
        NotchTab::Dashboard => 0.0,
        NotchTab::Media => 1.0,
        NotchTab::System => 2.0,
    }
}

struct AppState {
    hwnd: HWND,
    cfg: NotchConfig,
    theme: ResolvedTheme,
    renderer: DcompRenderer,
    mode: DisplayMode,
    render_mode: DisplayMode,
    active_tab: NotchTab,
    // Spring & smooth animation states
    spring_w: Spring,
    spring_h: Spring,
    content_alpha: f32,
    tab_indicator_x: f32,
    smooth_lyrics_idx: f32,
    smooth_ram: f32,
    smooth_cpu: f32,
    smooth_gpu: f32,
    last_frame: Instant,
    needs_frame: bool,
    window_visible: bool,
    canvas_origin: (i32, i32),
    // Interaction state
    pinned_open: bool,
    opened_at: Instant,
    cursor_entered: bool,
    pending_osd: Option<WorkspaceOsdPayload>,
    current_osd: Option<WorkspaceOsdPayload>,
    cal_month_offset: i32,
    show_lyrics: bool,
    pin_lyrics: bool,
    lyrics_scroll: i32,
    hover_pos: Option<(f32, f32)>,
    hits: Vec<HitTarget>,
    media_seek_rect: Option<windows::Win32::Graphics::Direct2D::Common::D2D_RECT_F>,
    lyrics_rect: Option<windows::Win32::Graphics::Direct2D::Common::D2D_RECT_F>,
    hotkey_registered: bool,
    reserved_top_px: i32,
    // Caches & services
    weather_cache: Option<WeatherInfo>,
    media_cache: Option<MediaInfo>,
    lyrics_cache: LyricsSnapshot,
    viz_cache: AudioVizFrame,
    stats_cache: StatsBundle,
    weather_svc: WeatherService,
    media_svc: MediaService,
    lyrics_svc: LyricsService,
    viz_svc: VisualizerService,
    stats_svc: StatsService,
    edge_mon: EdgeMonitor,
    nip: Option<NotchNipRuntime>,
}

impl AppState {
    fn dpi_scale(&self) -> f32 {
        let dpi = unsafe { GetDpiForWindow(self.hwnd) };
        if dpi == 0 {
            1.0
        } else {
            dpi as f32 / 96.0
        }
    }

    fn floating(&self) -> bool {
        self.reserved_top_px > 0
    }

    fn target_dims_for(&self, mode: DisplayMode) -> (f32, f32) {
        match mode {
            DisplayMode::Hidden => (self.spring_w.target.max(COMPACT_IDLE_W), 0.0),
            DisplayMode::Compact => {
                let cw = if self.media_cache.as_ref().is_some_and(|m| m.playing) {
                    COMPACT_MEDIA_W
                } else {
                    COMPACT_IDLE_W
                };
                (cw, COMPACT_H)
            }
            DisplayMode::Panel(_) => (PANEL_W, PANEL_H),
            DisplayMode::WorkspaceOsd => (OSD_W, OSD_H),
            DisplayMode::PinnedLyrics => (LYRICS_PILL_W, LYRICS_PILL_H),
        }
    }

    /// Positions the fixed-size transparent DirectComposition canvas at top-center of monitor.
    fn place_canvas(&mut self) {
        let mon = primary_monitor_rect();
        let mon_w = (mon.right - mon.left).max(320);
        let s = self.dpi_scale();
        let cw_px = (CANVAS_W_DIP * s).round().min((mon_w - 8) as f32) as i32;
        let ch_px = (CANVAS_H_DIP * s).round() as i32;
        let x = mon.left + (mon_w - cw_px) / 2;
        let y = mon.top + self.reserved_top_px;
        self.canvas_origin = (x, y);
        unsafe {
            let _ = SetWindowPos(
                self.hwnd,
                Some(HWND_TOPMOST),
                x,
                y,
                cw_px,
                ch_px,
                SWP_NOACTIVATE,
            );
        }
        self.sync_edge_rect();
    }

    /// Updates `EdgeMonitor`'s hit rect to match the live animated visible notch silhouette.
    fn sync_edge_rect(&self) {
        let s = self.dpi_scale();
        let r = notch_rect_dip(
            CANVAS_W_DIP,
            self.spring_w.value.max(1.0),
            self.spring_h.value.max(1.0),
            self.floating(),
        );
        let screen_rect = RECT {
            left: self.canvas_origin.0 + (r.left * s).round() as i32,
            top: self.canvas_origin.1 + (r.top * s).round() as i32,
            right: self.canvas_origin.0 + (r.right * s).round() as i32,
            bottom: self.canvas_origin.1 + (r.bottom * s).round() as i32,
        };
        let open = matches!(self.mode, DisplayMode::Panel(_) | DisplayMode::Compact);
        let pinned = self.pinned_open;
        self.edge_mon.update(|st| {
            st.panel_open = open;
            st.pinned_open = pinned;
            st.win_rect = screen_rect;
            st.reserved_top_px = self.reserved_top_px;
        });
    }

    fn request_frame(&mut self) {
        self.needs_frame = true;
    }

    fn ensure_shown(&mut self) {
        if !self.window_visible {
            self.window_visible = true;
            self.last_frame = Instant::now();
            unsafe {
                let _ = ShowWindow(self.hwnd, SW_SHOWNOACTIVATE);
            }
        }
    }

    fn register_configured_hotkey(&mut self) {
        if self.hotkey_registered {
            unsafe {
                let _ = UnregisterHotKey(Some(self.hwnd), HOTKEY_TOGGLE_ID);
            }
            self.hotkey_registered = false;
        }
        if let Some((mods, vk)) = parse_hotkey_chord(&self.cfg.hotkey) {
            unsafe {
                if RegisterHotKey(Some(self.hwnd), HOTKEY_TOGGLE_ID, mods, vk).is_ok() {
                    self.hotkey_registered = true;
                }
            }
        }
    }

    fn sync_background_modes(&self) {
        match self.mode {
            DisplayMode::Hidden | DisplayMode::WorkspaceOsd => {
                self.stats_svc.set_mode(StatsMode::Idle);
                self.media_svc.set_active(false);
                self.viz_svc.set_active(false);
            }
            DisplayMode::PinnedLyrics => {
                self.stats_svc.set_mode(StatsMode::Idle);
                self.media_svc.set_active(true);
                self.viz_svc.set_active(false);
            }
            DisplayMode::Compact => {
                self.stats_svc.set_mode(StatsMode::Idle);
                self.media_svc.set_active(true);
                let playing = self.media_cache.as_ref().is_some_and(|m| m.playing);
                self.viz_svc
                    .set_active(self.cfg.visualizer_enabled && playing);
            }
            DisplayMode::Panel(tab) => {
                match tab {
                    NotchTab::Dashboard => self.stats_svc.set_mode(StatsMode::Dashboard),
                    NotchTab::System => self.stats_svc.set_mode(StatsMode::System),
                    NotchTab::Media => self.stats_svc.set_mode(StatsMode::Idle),
                }
                self.media_svc.set_active(true);
                let playing = self.media_cache.as_ref().is_some_and(|m| m.playing);
                self.viz_svc.set_active(
                    tab == NotchTab::Dashboard && self.cfg.visualizer_enabled && playing,
                );
            }
        }
    }

    fn transition_to(&mut self, next: DisplayMode, stiff: f32, damp: f32) {
        let was_hidden = self.spring_h.value < 2.0;
        let mode_changed = self.render_mode != next && next != DisplayMode::Hidden;
        self.mode = next;
        if next != DisplayMode::Hidden {
            self.render_mode = next;
        }

        let (tw, th) = self.target_dims_for(next);
        if was_hidden && next != DisplayMode::Hidden {
            self.spring_w.snap(tw);
            self.content_alpha = 0.0;
        } else {
            self.spring_w.set_target(tw, stiff, damp);
            if mode_changed {
                self.content_alpha = 0.25;
            }
        }
        self.spring_h.set_target(th, stiff, damp);

        if next != DisplayMode::Hidden {
            self.ensure_shown();
            unsafe {
                let _ = SetTimer(Some(self.hwnd), TIMER_CLOCK, 1000, None);
            }
        }
        self.sync_background_modes();
        self.sync_edge_rect();
        self.request_frame();
    }

    fn open_compact(&mut self) {
        unsafe {
            let _ = KillTimer(Some(self.hwnd), TIMER_OSD_HIDE);
        }
        self.pinned_open = false;
        self.opened_at = Instant::now();
        self.cursor_entered = false;
        // Critically damped Windows 11 motion: smooth deceleration, zero rubbery bounce.
        self.transition_to(DisplayMode::Compact, 420.0, 0.95);
    }

    fn open_panel(&mut self, tab: NotchTab, pinned: bool) {
        unsafe {
            let _ = KillTimer(Some(self.hwnd), TIMER_OSD_HIDE);
        }
        self.active_tab = tab;
        self.pinned_open = pinned;
        self.opened_at = Instant::now();
        self.cursor_entered = false;
        self.cal_month_offset = 0;
        self.lyrics_scroll = 0;
        self.transition_to(DisplayMode::Panel(tab), 380.0, 0.95);
    }

    fn close_panel(&mut self) {
        self.pinned_open = false;
        if let Some(osd) = self.pending_osd.take() {
            self.show_workspace_osd(osd);
            return;
        }
        if self.pin_lyrics
            && self.cfg.lyrics_enabled
            && self.media_cache.is_some()
            && !matches!(self.mode, DisplayMode::PinnedLyrics)
        {
            self.transition_to(DisplayMode::PinnedLyrics, 420.0, 0.95);
            return;
        }
        self.transition_to(DisplayMode::Hidden, 480.0, 0.98);
    }

    fn show_workspace_osd(&mut self, osd: WorkspaceOsdPayload) {
        if matches!(self.mode, DisplayMode::Panel(_)) {
            return;
        }
        self.current_osd = Some(osd);
        self.transition_to(DisplayMode::WorkspaceOsd, 440.0, 0.95);
        unsafe {
            let _ = SetTimer(
                Some(self.hwnd),
                TIMER_OSD_HIDE,
                self.cfg.osd_duration_ms.max(400),
                None,
            );
        }
    }

    fn render_frame(&mut self) {
        let now = Instant::now();
        let dt = now.duration_since(self.last_frame).as_secs_f32().clamp(0.001, 0.05);
        self.last_frame = now;

        let mut moving = false;
        moving |= self.spring_w.step(dt);
        moving |= self.spring_h.step(dt);

        // Smooth content fade
        let target_alpha = if self.mode == DisplayMode::Hidden {
            0.0
        } else {
            1.0
        };
        moving |= approach(&mut self.content_alpha, target_alpha, 16.0, dt, 0.005);

        // Smooth sliding tab pill
        moving |= approach(
            &mut self.tab_indicator_x,
            tab_index(self.active_tab),
            18.0,
            dt,
            0.003,
        );

        // Smooth synced lyrics scroll
        if let (Some(ref m), LyricsResult::Synced(ref lines)) =
            (&self.media_cache, &self.lyrics_cache.data)
        {
            if let Some(idx) = active_lyric_index(lines, m.position_ms) {
                moving |= approach(&mut self.smooth_lyrics_idx, idx as f32, 10.0, dt, 0.01);
            }
        }

        // Smooth dashboard gauges
        let ram_target = if self.stats_cache.stats.mem_total > 0 {
            (self.stats_cache.stats.mem_used as f64 / self.stats_cache.stats.mem_total as f64
                * 100.0) as f32
        } else {
            0.0
        };
        moving |= approach(&mut self.smooth_ram, ram_target, 8.0, dt, 0.1);
        moving |= approach(
            &mut self.smooth_cpu,
            self.stats_cache.stats.cpu_pct,
            8.0,
            dt,
            0.1,
        );
        if let Some(g) = self.stats_cache.stats.gpu_pct {
            moving |= approach(&mut self.smooth_gpu, g, 8.0, dt, 0.1);
        }

        let cur_w = self.spring_w.value.max(0.0);
        let cur_h = self.spring_h.value.max(0.0);
        let scale = self.dpi_scale();
        let floating = self.floating();

        let out = render::render(
            &mut self.renderer,
            &RenderInput {
                hwnd: self.hwnd,
                canvas_w_dip: CANVAS_W_DIP,
                canvas_h_dip: CANVAS_H_DIP,
                scale,
                floating,
                mode: self.render_mode,
                cur_w,
                cur_h,
                content_alpha: clamp01(self.content_alpha),
                tab_indicator_x: self.tab_indicator_x,
                smooth_lyrics_idx: self.smooth_lyrics_idx,
                smooth_ram: self.smooth_ram,
                smooth_cpu: self.smooth_cpu,
                smooth_gpu: self.stats_cache.stats.gpu_pct.map(|_| self.smooth_gpu),
                theme: self.theme,
                cfg: &self.cfg,
                weather: self.weather_cache.as_ref(),
                media: self.media_cache.as_ref(),
                lyrics: &self.lyrics_cache,
                show_lyrics: self.show_lyrics,
                pin_lyrics: self.pin_lyrics,
                lyrics_scroll: self.lyrics_scroll,
                viz: self.viz_cache,
                stats: &self.stats_cache,
                osd: self.current_osd,
                cal_month_offset: self.cal_month_offset,
                hover_pos: self.hover_pos,
            },
        );
        self.hits = out.hits;
        self.media_seek_rect = out.media_seek_rect;
        self.lyrics_rect = out.lyrics_rect;
        self.sync_edge_rect();

        if self.mode == DisplayMode::Hidden && !moving && cur_h <= 0.5 {
            self.render_mode = DisplayMode::Hidden;
            self.window_visible = false;
            unsafe {
                let _ = KillTimer(Some(self.hwnd), TIMER_CLOCK);
                let _ = ShowWindow(self.hwnd, SW_HIDE);
            }
            self.needs_frame = false;
        } else {
            self.needs_frame = moving;
        }
    }

    fn handle_click(&mut self, x: f32, y: f32) {
        let mut clicked = None;
        for h in &self.hits {
            if x >= h.rect.left && x <= h.rect.right && y >= h.rect.top && y <= h.rect.bottom {
                clicked = Some(h.action);
                break;
            }
        }
        let Some(action) = clicked else {
            return;
        };

        match action {
            HitAction::Tab(t) => {
                self.active_tab = t;
                self.mode = DisplayMode::Panel(t);
                self.render_mode = DisplayMode::Panel(t);
                self.sync_background_modes();
                self.request_frame();
            }
            HitAction::OpenSettings => {
                self.close_panel();
                let _ = noren_sdk::control_center::open_control_center(Some("notch"));
            }
            HitAction::CalPrev => {
                self.cal_month_offset -= 1;
                self.request_frame();
            }
            HitAction::CalReset => {
                self.cal_month_offset = 0;
                self.request_frame();
            }
            HitAction::CalNext => {
                self.cal_month_offset += 1;
                self.request_frame();
            }
            HitAction::MiniOpenMedia => {
                self.active_tab = NotchTab::Media;
                self.mode = DisplayMode::Panel(NotchTab::Media);
                self.render_mode = DisplayMode::Panel(NotchTab::Media);
                self.sync_background_modes();
                self.request_frame();
            }
            HitAction::MediaPrev => self.media_svc.send_cmd(MediaCommand::Prev),
            HitAction::MediaToggle => self.media_svc.send_cmd(MediaCommand::Toggle),
            HitAction::MediaNext => self.media_svc.send_cmd(MediaCommand::Next),
            HitAction::MediaShuffle => self.media_svc.send_cmd(MediaCommand::Shuffle),
            HitAction::MediaRepeat => self.media_svc.send_cmd(MediaCommand::Repeat),
            HitAction::MediaSeek => {
                if let (Some(rect), Some(ref m)) = (self.media_seek_rect, &self.media_cache) {
                    if m.duration_ms > 0 {
                        let frac =
                            ((x - rect.left) / (rect.right - rect.left).max(1.0)).clamp(0.0, 1.0);
                        let pos = (frac as f64 * m.duration_ms as f64) as u64;
                        self.media_svc.send_cmd(MediaCommand::Seek(pos));
                    }
                }
            }
            HitAction::LyricsToggle => {
                self.show_lyrics = !self.show_lyrics;
                self.request_frame();
            }
            HitAction::LyricsPinToggle => {
                self.pin_lyrics = !self.pin_lyrics;
                self.request_frame();
            }
            HitAction::LyricsRetry => {
                if let Some(ref m) = self.media_cache {
                    self.lyrics_svc
                        .request(&m.title, &m.artist, &m.album, m.duration_ms, true);
                }
            }
            HitAction::UnpinLyrics => {
                self.pin_lyrics = false;
                self.transition_to(DisplayMode::Hidden, 440.0, 0.94);
            }
            HitAction::CompactExpandLast => {
                self.open_panel(self.active_tab, false);
            }
            HitAction::CompactExpandMedia => {
                self.open_panel(NotchTab::Media, false);
            }
            HitAction::CompactOpenLyrics => {
                if self.cfg.lyrics_enabled && self.media_cache.is_some() {
                    self.pin_lyrics = true;
                    self.transition_to(DisplayMode::PinnedLyrics, 360.0, 0.82);
                } else {
                    self.open_panel(NotchTab::Media, false);
                }
            }
        }
    }

    fn handle_wheel(&mut self, delta: i16) {
        let step = if delta > 0 { -1 } else { 1 };
        match self.mode {
            DisplayMode::Panel(NotchTab::Dashboard) => {
                self.cal_month_offset += step;
                self.request_frame();
            }
            DisplayMode::Panel(NotchTab::Media) => {
                self.lyrics_scroll += step * 2;
                self.request_frame();
            }
            _ => {}
        }
    }

    fn handle_nip_events(&mut self) {
        let Some(ref nip) = self.nip else {
            return;
        };
        let events = nip.drain_events();
        let mut need_tray_refresh = false;
        let mut need_reserved_refresh = false;

        for ev in events {
            match ev {
                NipEvent::PeerConnected(_) | NipEvent::PeerDisconnected { .. } => {
                    need_tray_refresh = true;
                    need_reserved_refresh = true;
                }
                NipEvent::StateReceived { cap, .. } => {
                    if cap == CAP_LAYOUT_RESERVED_AREA {
                        need_reserved_refresh = true;
                    }
                }
                NipEvent::EventReceived {
                    cap, name, data, ..
                } => {
                    if cap.as_deref() == Some(CAP_OSD_WORKSPACE) && name == "workspace.switch" {
                        let osd = WorkspaceOsdPayload::from_json(&data);
                        if !matches!(self.mode, DisplayMode::Panel(_)) {
                            self.show_workspace_osd(osd);
                        }
                    }
                }
                NipEvent::ThemeChanged { .. } => {
                    self.theme = load_theme().resolve();
                    self.request_frame();
                }
                NipEvent::Command {
                    from,
                    name,
                    data,
                    reply,
                    ..
                } => match name.as_str() {
                    "dashboard" => {
                        let _ = reply.ok(json!({ "tab": "dashboard" }));
                        self.open_panel(NotchTab::Dashboard, true);
                    }
                    "media" => {
                        let _ = reply.ok(json!({ "tab": "media" }));
                        self.open_panel(NotchTab::Media, true);
                    }
                    "stats" => {
                        let _ = reply.ok(json!({ "tab": "stats" }));
                        self.open_panel(NotchTab::System, true);
                    }
                    "config.apply" => {
                        let res = serde_json::from_value::<HashMap<String, FieldValue>>(data)
                            .map_err(|e| format!("invalid config payload: {e}"))
                            .and_then(|updates| {
                                let manifest = build_notch_manifest();
                                let path =
                                    noren_sdk::paths::module_config_path("notch", "config.toml");
                                NotchConfig::apply_updates_at(&path, &manifest, updates)
                            });
                        match res {
                            Ok(new_cfg) => {
                                let hotkey_changed = new_cfg.hotkey != self.cfg.hotkey;
                                let city_changed = new_cfg.weather_city != self.cfg.weather_city;
                                self.cfg = new_cfg;
                                if hotkey_changed {
                                    self.register_configured_hotkey();
                                }
                                if city_changed {
                                    self.weather_svc.set_city(&self.cfg.weather_city);
                                }
                                self.edge_mon.update(|st| {
                                    st.hot_edge_width_pct = self.cfg.hot_edge_width_pct;
                                    st.edge_dwell_ms = self.cfg.edge_dwell_ms;
                                    st.hide_delay_ms = self.cfg.hide_delay_ms;
                                });
                                self.sync_background_modes();
                                self.request_frame();
                                let _ = reply.ok(json!({ "saved": true }));
                            }
                            Err(e) => {
                                let _ = reply.err(e);
                            }
                        }
                    }
                    "tray.invoke" => {
                        let id = data.get("id").and_then(|v| v.as_str()).unwrap_or("");
                        match id {
                            "dashboard" => {
                                let _ = reply.ok(json!({ "ok": true }));
                                self.open_panel(NotchTab::Dashboard, true);
                            }
                            "media" => {
                                let _ = reply.ok(json!({ "ok": true }));
                                self.open_panel(NotchTab::Media, true);
                            }
                            "stats" => {
                                let _ = reply.ok(json!({ "ok": true }));
                                self.open_panel(NotchTab::System, true);
                            }
                            "autostart" => {
                                let next = !crate::config::autostart_enabled();
                                let ok = set_autostart(next);
                                if let Some(ref nip) = self.nip {
                                    nip.sync_tray_state();
                                }
                                let _ = reply.ok(json!({ "autostart": next, "ok": ok.is_ok() }));
                            }
                            other => {
                                let _ = reply.err(format!("unsupported tray item '{other}'"));
                            }
                        }
                    }
                    "tray.quit" => {
                        let _ = reply.ok(json!({ "quitting": true }));
                        unsafe {
                            PostQuitMessage(0);
                        }
                    }
                    "tray.yield" => {
                        let yielded = self.nip.as_ref().is_some_and(|n| n.handle_tray_yield(&from));
                        let _ = reply.ok(json!({ "yielded": yielded }));
                    }
                    other => {
                        let _ = reply.err(format!("unsupported notch command '{other}'"));
                    }
                },
            }
        }

        if need_reserved_refresh {
            if let Some(ref nip) = self.nip {
                let top = nip.reserved_top_px();
                if top != self.reserved_top_px {
                    self.reserved_top_px = top;
                    self.place_canvas();
                    self.request_frame();
                }
            }
        }
        if need_tray_refresh {
            if let Some(ref nip) = self.nip {
                nip.notify_tray_topology();
            }
        }
    }
}

unsafe extern "system" fn wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let ptr = STATE_PTR.lock().map(|g| *g).unwrap_or(0);
    if ptr != 0 {
        let state = &mut *(ptr as *mut AppState);
        match msg {
            WM_ERASEBKGND => return LRESULT(1),
            WM_PAINT => {
                let mut ps = windows::Win32::Graphics::Gdi::PAINTSTRUCT::default();
                let _ = windows::Win32::Graphics::Gdi::BeginPaint(hwnd, &mut ps);
                let _ = windows::Win32::Graphics::Gdi::EndPaint(hwnd, &ps);
                state.request_frame();
                return LRESULT(0);
            }
            WM_NCHITTEST => {
                let mut pt = POINT {
                    x: (lparam.0 & 0xFFFF) as i16 as i32,
                    y: ((lparam.0 >> 16) & 0xFFFF) as i16 as i32,
                };
                let _ = ScreenToClient(hwnd, &mut pt);
                let s = state.dpi_scale();
                let dx = pt.x as f32 / s;
                let dy = pt.y as f32 / s;
                let r = notch_rect_dip(
                    CANVAS_W_DIP,
                    state.spring_w.value,
                    state.spring_h.value,
                    state.floating(),
                );
                if dx >= r.left && dx <= r.right && dy >= r.top && dy <= r.bottom {
                    return LRESULT(HTCLIENT as isize);
                }
                return LRESULT(HTTRANSPARENT as isize);
            }
            WM_TIMER => {
                match wparam.0 {
                    TIMER_CLOCK => {
                        if state.pinned_open
                            && !state.cursor_entered
                            && state.opened_at.elapsed() >= PIN_GRACE
                        {
                            state.close_panel();
                        } else if state.mode != DisplayMode::Hidden {
                            state.request_frame();
                        }
                    }
                    TIMER_OSD_HIDE => {
                        let _ = KillTimer(Some(hwnd), TIMER_OSD_HIDE);
                        if matches!(state.mode, DisplayMode::WorkspaceOsd) {
                            state.close_panel();
                        }
                    }
                    _ => {}
                }
                return LRESULT(0);
            }
            WM_MOUSEMOVE => {
                let s = state.dpi_scale();
                let x = (lparam.0 & 0xFFFF) as i16 as f32 / s;
                let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32 / s;
                state.hover_pos = Some((x, y));
                state.cursor_entered = true;
                if state.mode != DisplayMode::Hidden {
                    state.request_frame();
                }
                return LRESULT(0);
            }
            WM_LBUTTONDOWN => {
                let s = state.dpi_scale();
                let x = (lparam.0 & 0xFFFF) as i16 as f32 / s;
                let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32 / s;
                state.cursor_entered = true;
                state.handle_click(x, y);
                return LRESULT(0);
            }
            WM_MOUSEWHEEL => {
                let delta = ((wparam.0 >> 16) & 0xFFFF) as i16;
                state.handle_wheel(delta);
                return LRESULT(0);
            }
            WM_KEYDOWN => {
                if wparam.0 as u16 == VK_ESCAPE.0 {
                    state.close_panel();
                }
                return LRESULT(0);
            }
            WM_HOTKEY => {
                if wparam.0 as i32 == HOTKEY_TOGGLE_ID {
                    if matches!(state.mode, DisplayMode::Panel(_) | DisplayMode::Compact) {
                        state.close_panel();
                    } else {
                        state.open_panel(state.active_tab, true);
                    }
                }
                return LRESULT(0);
            }
            WM_SETTINGCHANGE => {
                let fresh = load_theme().resolve();
                if fresh != state.theme {
                    state.theme = fresh;
                    state.request_frame();
                }
                return LRESULT(0);
            }
            WM_APP_EDGE_OPEN => {
                if !matches!(state.mode, DisplayMode::Panel(_) | DisplayMode::Compact) {
                    let compact = state.reserved_top_px == 0
                        && has_window_near_notch(primary_monitor_rect(), state.dpi_scale(), hwnd);
                    if compact {
                        state.open_compact();
                    } else {
                        state.open_panel(state.active_tab, false);
                    }
                }
                return LRESULT(0);
            }
            WM_APP_EDGE_CLOSE => {
                if matches!(state.mode, DisplayMode::Panel(_) | DisplayMode::Compact) {
                    state.close_panel();
                }
                return LRESULT(0);
            }
            WM_APP_SHOW_DASHBOARD => {
                state.open_panel(NotchTab::Dashboard, true);
                return LRESULT(0);
            }
            WM_APP_WEATHER_UPDATED => {
                state.weather_cache = state.weather_svc.snapshot();
                if matches!(state.mode, DisplayMode::Panel(NotchTab::Dashboard)) {
                    state.request_frame();
                }
                return LRESULT(0);
            }
            WM_APP_MEDIA_UPDATED => {
                let next = state.media_svc.snapshot();
                let was_playing = state.media_cache.as_ref().is_some_and(|m| m.playing);
                let is_playing = next.as_ref().is_some_and(|m| m.playing);
                let prev_key = state.media_cache.as_ref().map(|m| m.art_key.clone());
                let next_key = next.as_ref().map(|m| m.art_key.clone());
                state.media_cache = next.clone();

                if state.cfg.lyrics_enabled {
                    if let Some(ref m) = next {
                        if prev_key.as_deref() != next_key.as_deref() {
                            state.lyrics_scroll = 0;
                            state.smooth_lyrics_idx = 0.0;
                            state.lyrics_svc.request(
                                &m.title,
                                &m.artist,
                                &m.album,
                                m.duration_ms,
                                false,
                            );
                        }
                    } else {
                        state.lyrics_svc.clear();
                        state.lyrics_cache = LyricsSnapshot::default();
                        if matches!(state.mode, DisplayMode::PinnedLyrics) {
                            state.transition_to(DisplayMode::Hidden, 440.0, 0.94);
                        }
                    }
                }
                state.sync_background_modes();
                if matches!(state.mode, DisplayMode::Compact) && was_playing != is_playing {
                    let (tw, _) = state.target_dims_for(DisplayMode::Compact);
                    state.spring_w.set_target(tw, 420.0, 0.95);
                }
                if state.mode != DisplayMode::Hidden {
                    state.request_frame();
                }
                return LRESULT(0);
            }
            WM_APP_LYRICS_UPDATED => {
                state.lyrics_cache = state.lyrics_svc.snapshot();
                if matches!(
                    state.mode,
                    DisplayMode::Panel(NotchTab::Media) | DisplayMode::PinnedLyrics
                ) {
                    state.request_frame();
                }
                return LRESULT(0);
            }
            WM_APP_VIZ_FRAME => {
                state.viz_cache = state.viz_svc.snapshot();
                if matches!(
                    state.mode,
                    DisplayMode::Panel(NotchTab::Dashboard) | DisplayMode::Compact
                ) {
                    state.request_frame();
                }
                return LRESULT(0);
            }
            WM_APP_STATS_UPDATED => {
                state.stats_cache = state.stats_svc.snapshot();
                if matches!(
                    state.mode,
                    DisplayMode::Panel(NotchTab::Dashboard) | DisplayMode::Panel(NotchTab::System)
                ) {
                    state.request_frame();
                }
                return LRESULT(0);
            }
            WM_APP_NIP_EVENT => {
                state.handle_nip_events();
                return LRESULT(0);
            }
            WM_APP_TRAY_ACTION => {
                match wparam.0 {
                    TRAY_ACT_DASHBOARD => state.open_panel(NotchTab::Dashboard, true),
                    TRAY_ACT_MEDIA => state.open_panel(NotchTab::Media, true),
                    TRAY_ACT_STATS => state.open_panel(NotchTab::System, true),
                    TRAY_ACT_AUTOSTART => {
                        let next = !crate::config::autostart_enabled();
                        let _ = set_autostart(next);
                        if let Some(ref nip) = state.nip {
                            nip.sync_tray_state();
                        }
                    }
                    _ => {}
                }
                return LRESULT(0);
            }
            WM_APP_QUIT | WM_DESTROY => {
                PostQuitMessage(0);
                return LRESULT(0);
            }
            _ => {}
        }
    }
    DefWindowProcW(hwnd, msg, wparam, lparam)
}

pub fn run() -> Result<(), String> {
    enable_native_dark_menus();

    let hinst: HINSTANCE = unsafe {
        GetModuleHandleW(None)
            .map_err(|e| format!("GetModuleHandleW failed: {e}"))?
            .into()
    };
    let class_name = w!("NorenNotchWnd");
    let wc = WNDCLASSW {
        lpfnWndProc: Some(wnd_proc),
        hInstance: hinst,
        lpszClassName: class_name,
        hCursor: unsafe { LoadCursorW(None, IDC_ARROW).unwrap_or_default() },
        ..Default::default()
    };
    unsafe {
        if RegisterClassW(&wc) == 0 {
            return Err("RegisterClassW failed".into());
        }
    }

    let cfg = NotchConfig::load();
    let theme = load_theme().resolve();

    let hwnd = unsafe {
        CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_NOREDIRECTIONBITMAP,
            class_name,
            w!("Noren Notch"),
            WS_POPUP,
            0,
            0,
            1,
            1,
            None,
            None,
            Some(hinst),
            None,
        )
        .map_err(|e| format!("CreateWindowExW failed: {e}"))?
    };

    unsafe {
        let off: u32 = 1;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_TRANSITIONS_FORCEDISABLED,
            (&off as *const u32).cast::<c_void>(),
            4,
        );
    }

    let hwnd_raw = hwnd.0 as isize;
    let renderer = DcompRenderer::new()?;
    let weather_svc = WeatherService::start(hwnd_raw, cfg.weather_city.clone());
    let media_svc = MediaService::start(hwnd_raw);
    let lyrics_svc = LyricsService::start(hwnd_raw);
    let viz_svc = VisualizerService::start(hwnd_raw);
    let stats_svc = StatsService::start(hwnd_raw);
    let edge_mon = EdgeMonitor::start(hwnd_raw, &cfg);
    let nip = NotchNipRuntime::start(hwnd_raw).ok();

    let weather_cache = weather_svc.snapshot();
    let mut state = Box::new(AppState {
        hwnd,
        cfg,
        theme,
        renderer,
        mode: DisplayMode::Hidden,
        render_mode: DisplayMode::Hidden,
        active_tab: NotchTab::Dashboard,
        spring_w: Spring::new(COMPACT_IDLE_W, 340.0, 0.78),
        spring_h: Spring::new(0.0, 340.0, 0.78),
        content_alpha: 0.0,
        tab_indicator_x: 0.0,
        smooth_lyrics_idx: 0.0,
        smooth_ram: 0.0,
        smooth_cpu: 0.0,
        smooth_gpu: 0.0,
        last_frame: Instant::now(),
        needs_frame: false,
        window_visible: false,
        canvas_origin: (0, 0),
        pinned_open: false,
        opened_at: Instant::now(),
        cursor_entered: false,
        pending_osd: None,
        current_osd: None,
        cal_month_offset: 0,
        show_lyrics: true,
        pin_lyrics: false,
        lyrics_scroll: 0,
        hover_pos: None,
        hits: Vec::new(),
        media_seek_rect: None,
        lyrics_rect: None,
        hotkey_registered: false,
        reserved_top_px: nip.as_ref().map_or(0, NotchNipRuntime::reserved_top_px),
        weather_cache,
        media_cache: None,
        lyrics_cache: LyricsSnapshot::default(),
        viz_cache: AudioVizFrame::default(),
        stats_cache: StatsBundle::default(),
        weather_svc,
        media_svc,
        lyrics_svc,
        viz_svc,
        stats_svc,
        edge_mon,
        nip,
    });

    state.register_configured_hotkey();
    state.place_canvas();

    let state_raw = (&mut *state) as *mut AppState as usize;
    *STATE_PTR.lock().unwrap() = state_raw;

    let mut msg = MSG::default();
    'main_loop: loop {
        if state.needs_frame && state.renderer.frame_wait_handle().is_none() {
            state.render_frame();
        }
        let frame_wait = if state.needs_frame {
            state.renderer.frame_wait_handle()
        } else {
            None
        };

        let wait_res = unsafe {
            if let Some(h) = frame_wait {
                MsgWaitForMultipleObjectsEx(Some(&[h]), INFINITE, QS_ALLINPUT, MWMO_INPUTAVAILABLE)
            } else {
                MsgWaitForMultipleObjectsEx(None, INFINITE, QS_ALLINPUT, MWMO_INPUTAVAILABLE)
            }
        };

        if frame_wait.is_some() && wait_res == WAIT_OBJECT_0 {
            state.render_frame();
        }

        while unsafe { PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE) }.as_bool() {
            if msg.message == WM_QUIT {
                break 'main_loop;
            }
            unsafe {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
    }

    *STATE_PTR.lock().unwrap() = 0;
    if state.hotkey_registered {
        unsafe {
            let _ = UnregisterHotKey(Some(hwnd), HOTKEY_TOGGLE_ID);
        }
    }
    if let Some(ref mut nip) = state.nip {
        nip.shutdown();
    }
    state.edge_mon.shutdown();
    state.stats_svc.shutdown();
    state.viz_svc.shutdown();
    state.lyrics_svc.shutdown();
    state.media_svc.shutdown();
    state.weather_svc.shutdown();

    Ok(())
}
