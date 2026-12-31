use anyhow::{anyhow, Result};
use zdive_agent::{AgentHarness, harness::Activity};
use zdive_core::{AppConfig, NotchMode, SteeringHub};
use zdive_voice::VoiceEngine;
use fontdue::Font;
use zdive_cursor::typography::{inter, advance, draw_text};
use keyframe::ease;
use keyframe::functions::{EaseInOutCubic, EaseInOutQuart, EaseInOutQuad, EaseOutCubic};
use parking_lot::RwLock;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};
use tiny_skia::{
    Color, FillRule, FilterQuality, LineCap, LineJoin, Paint, PathBuilder, Pixmap, PixmapPaint,
    Stroke, Transform,
};
use windows::core::w;
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, SIZE, WPARAM};
use windows::Win32::Graphics::Gdi::{
    CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, ScreenToClient, SelectObject,
    AC_SRC_ALPHA, AC_SRC_OVER, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, BLENDFUNCTION, DIB_RGB_COLORS,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, RegisterHotKey, TrackMouseEvent, UnregisterHotKey, HOT_KEY_MODIFIERS,
    MOD_ALT, MOD_CONTROL, MOD_NOREPEAT, MOD_SHIFT, TME_LEAVE, TRACKMOUSEEVENT, VK_ESCAPE, VK_SPACE,
};
use windows::Win32::UI::Shell::{
    Shell_NotifyIconW, NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NOTIFYICONDATAW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetCursorPos, GetMessageW,
    GetSystemMetrics, IsWindowVisible, KillTimer, LoadCursorW, LoadIconW, PostQuitMessage,
    RegisterClassW, SetCursor, SetTimer, SetWindowPos, ShowWindow, TranslateMessage,
    UpdateLayeredWindow, CS_HREDRAW, CS_VREDRAW, HTCLIENT, HWND_TOPMOST, IDC_ARROW, IDC_HAND,
    IDI_APPLICATION, MA_NOACTIVATE, MSG, SM_CXSCREEN, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE,
    SWP_SHOWWINDOW, SW_SHOWNOACTIVATE, ULW_ALPHA, WM_APP, WM_DESTROY, WM_DISPLAYCHANGE,
    WM_HOTKEY, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEACTIVATE, WM_MOUSEMOVE, WM_NCHITTEST,
    WM_RBUTTONUP, WM_SETCURSOR, WM_TIMER, WNDCLASSW, WS_EX_LAYERED, WS_EX_NOACTIVATE,
    WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};

const HOTKEY_TOGGLE_ID: i32 = 0xBD01;
const HOTKEY_LENS_ID: i32 = 0xBD03;
const HOTKEY_DICTATE_ID: i32 = 0xBD04;
const TIMER_ANIM_ID: usize = 1;
const TIMER_KEEPALIVE_ID: usize = 2;
const TRAY_ICON_ID: u32 = 0xBD02;
const WM_TRAY_ICON: u32 = WM_APP + 17;
const WM_MOUSELEAVE_MSG: u32 = 0x02A3;

/// Sleek, compact MacBook-Pro–style Dynamic Notch dimensions (logical px, DPI-scaled cleanly).
/// Space between the capsule and the top of the screen.
const TOP_GAP: i32 = 8;
const IDLE_W: i32 = 166;
const IDLE_H: i32 = 26;
const COMPACT_W: i32 = 342;
const COMPACT_H: i32 = 36;
const COMPACT_OUT_PAD_TOP: f32 = 8.0;
const COMPACT_OUT_LINE_H: f32 = 16.0;
const COMPACT_OUT_PAD_BOT: f32 = 11.0;
const COMPACT_OUT_MAX_LINES: usize = 5;
const EXP_W: i32 = 492;
const EXP_BASE_H: i32 = 114;
const ROW1_Y0: f32 = 6.0;
const ROW1_H: f32 = 28.0;
const ROW_H: f32 = 24.0;
const EXPAND_PAD_TOP: f32 = 4.0;
const EXPAND_LINE_H: f32 = 15.5;
const EXPAND_PAD_BOT: f32 = 10.0;
const MAX_EXPAND_LINES: usize = 7;

/// Keep notch gently visible for 14s after Zdive finishes answering so the user can read Output!
const OUTPUT_HOLD_SECS: u64 = 14;

const RELEASE_HOTKEY: u32 = WM_APP + 20;
const REBIND: u32 = WM_APP + 19;
const WAKE: u32 = WM_APP + 18;
static ACTIVE_KEY: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(0);
static LENS_KEY_ACTIVE: AtomicBool = AtomicBool::new(false);
static DICTATE_KEY_ACTIVE: AtomicBool = AtomicBool::new(false);
static LENS_REV: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
static NOTCH_HWND: std::sync::atomic::AtomicIsize = std::sync::atomic::AtomicIsize::new(0);

pub fn release_shortcut() {
    let raw = NOTCH_HWND.load(Ordering::Acquire);
    if raw != 0 {
        unsafe {
            windows::Win32::UI::WindowsAndMessaging::SendMessageW(
                HWND(raw as *mut _),
                RELEASE_HOTKEY,
                WPARAM(0),
                LPARAM(0),
            );
        }
    }
}

pub fn wake() {
    let raw = NOTCH_HWND.load(Ordering::Acquire);
    if raw != 0 {
        unsafe {
            let _ = windows::Win32::UI::WindowsAndMessaging::PostMessageW(
                HWND(raw as *mut _),
                WAKE,
                WPARAM(0),
                LPARAM(0),
            );
        }
    }
}

pub struct NotchShared {
    pub harness: AgentHarness,
    pub voice: VoiceEngine,
    pub hub: SteeringHub,
    pub config: Arc<RwLock<AppConfig>>,
    pub open_companion: Arc<AtomicBool>,
}

struct NotchRows<'a> {
    flash: Option<(&'a str, f32)>,
    activity: Activity,
    clock: &'a str,
    seconds: f32,
    speech: &'a str,
    partial: &'a str,
    thinking: &'a str,
    tools: &'a str,
    tool_history: &'a [String],
    output: &'a str,
    show_compact_output: bool,
    network_badge: Option<&'a str>,
    cli_startup: Option<&'a str>,
    speaking: bool,
    compact: bool,
    running: bool,
    listening: bool,
    dictating: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum NotchHit {
    None,
    Stop,
    HideOutput,
    ToggleMode,
}

#[derive(Clone, Copy, Default)]
struct RowGeometry {
    row_y: [(f32, f32); 4],
    detail_y: (f32, f32),
    total_h: f32,
}

struct NotchWindowState {
    shared: Arc<NotchShared>,
    font_bold: Option<&'static Font>,
    font_reg: Option<&'static Font>,
    expanded: bool,
    anim_progress: f32,
    extra_h: f32,
    extra_vel: f32,
    expanded_row: Option<usize>,
    hovered_row: Option<usize>,
    hovered_stop: bool,
    hovered_hide: bool,
    tracking_mouse: bool,
    dismissed_output_at: Option<Instant>,
    animation_origin: Instant,
    mic_until: Option<Instant>,
    last_tick: Instant,
    velocity: f32,
    scale: f32,
    last_screen_w: i32,
    wave: [f32; 16],
    timer_running: bool,
    stop_flash_until: Option<Instant>,
}

static NOTCH_STATE: OnceLock<Arc<parking_lot::Mutex<Option<NotchWindowState>>>> = OnceLock::new();

fn state_slot() -> &'static Arc<parking_lot::Mutex<Option<NotchWindowState>>> {
    NOTCH_STATE.get_or_init(|| Arc::new(parking_lot::Mutex::new(None)))
}

fn zdive_logo_pixmap() -> &'static Pixmap {
    static LOGO: OnceLock<Pixmap> = OnceLock::new();
    LOGO.get_or_init(|| {
        let raw = include_bytes!(concat!(env!("OUT_DIR"), "/logo.rgba"));
        let mut pix = Pixmap::new(256, 256).expect("256x256 logo pixmap");
        let dst = pix.data_mut();
        // Convert straight RGBA (from build.rs) -> premultiplied RGBA (required by tiny_skia!)
        for (s, d) in raw.chunks_exact(4).zip(dst.chunks_exact_mut(4)) {
            let a = s[3] as u16;
            d[0] = ((s[0] as u16 * a + 127) / 255) as u8;
            d[1] = ((s[1] as u16 * a + 127) / 255) as u8;
            d[2] = ((s[2] as u16 * a + 127) / 255) as u8;
            d[3] = s[3];
        }
        pix
    })
}

/// Spawns the native Win32 MacBook Pro–style Dynamic Notch overlay on a dedicated UI thread.
/// Uses zero idle CPU/GPU when collapsed and idle.
pub fn spawn_dynamic_notch(shared: Arc<NotchShared>) -> Result<()> {
    *state_slot().lock() = Some(NotchWindowState {
        shared: Arc::clone(&shared),
        font_bold: inter(true),
        font_reg: inter(false),
        expanded: false,
        anim_progress: 0.0,
        extra_h: 0.0,
        extra_vel: 0.0,
        expanded_row: None,
        hovered_row: None,
        hovered_stop: false,
        hovered_hide: false,
        tracking_mouse: false,
        dismissed_output_at: None,
        animation_origin: Instant::now(),
        mic_until: None,
        last_tick: Instant::now(),
        velocity: 0.0,
        scale: 1.0,
        last_screen_w: 0,
        wave: [0.0; 16],
        timer_running: false,
        stop_flash_until: None,
    });

    std::thread::Builder::new()
        .name("zdive-dynamic-notch".into())
        .spawn(move || {
            if let Err(e) = run_notch_window(shared) {
                tracing::warn!("Dynamic Notch thread exited: {e:#}");
            }
        })?;
    Ok(())
}

fn run_notch_window(shared: Arc<NotchShared>) -> Result<()> {
    let screen_w = unsafe { GetSystemMetrics(SM_CXSCREEN) }.max(800);
    let init_x = (screen_w - IDLE_W) / 2;

    let hwnd = unsafe {
        let hinstance = GetModuleHandleW(None)?;
        let class_name = w!("ZdiveDynamicNotchClass");
        let wc = WNDCLASSW {
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(notch_wnd_proc),
            hInstance: hinstance.into(),
            lpszClassName: class_name,
            ..Default::default()
        };
        let _ = RegisterClassW(&wc);

        let hwnd = CreateWindowExW(
            WS_EX_LAYERED | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
            class_name,
            w!("Zdive Dynamic Notch"),
            WS_POPUP,
            init_x,
            0,
            IDLE_W,
            IDLE_H,
            None,
            None,
            hinstance,
            None,
        )?;
        if hwnd.0.is_null() {
            return Err(anyhow!("CreateWindowExW for Dynamic Notch returned null"));
        }

        let (hotkey_str, lens_hotkey_str, dictate_hotkey_str) = {
            let c = shared.config.read();
            (c.hotkeys.toggle_notch.clone(), c.hotkeys.dive_lens.clone(), c.hotkeys.dictation.clone())
        };
        if let Ok((mods, vk)) = parse_hotkey(&hotkey_str) {
            if RegisterHotKey(hwnd, HOTKEY_TOGGLE_ID, mods | MOD_NOREPEAT, vk).is_ok() {
                ACTIVE_KEY.store(HOTKEY_TOGGLE_ID, Ordering::Release);
            } else {
                tracing::warn!(
                    "Shortcut {hotkey_str} unavailable. Click the notch or change it in Controls."
                );
            }
        }
        if let Ok((mods, vk)) = parse_hotkey(&lens_hotkey_str) {
            if RegisterHotKey(hwnd, HOTKEY_LENS_ID, mods | MOD_NOREPEAT, vk).is_ok() {
                LENS_KEY_ACTIVE.store(true, Ordering::Release);
            } else {
                tracing::debug!("Dive Lens shortcut {lens_hotkey_str} unavailable.");
            }
        }

        if let Ok((mods, vk)) = parse_hotkey(&dictate_hotkey_str) {
            if RegisterHotKey(hwnd, HOTKEY_DICTATE_ID, mods | MOD_NOREPEAT, vk).is_ok() {
                DICTATE_KEY_ACTIVE.store(true, Ordering::Release);
            } else {
                tracing::warn!("Dictation shortcut {dictate_hotkey_str} unavailable.");
            }
        }

        let _ = SetWindowPos(hwnd, HWND_TOPMOST, init_x, 0, 0, 0, SWP_NOSIZE | SWP_NOACTIVATE);
        let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        add_tray_icon(hwnd);
        hwnd
    };

    NOTCH_HWND.store(hwnd.0 as isize, Ordering::Release);
    if let Some(st) = state_slot().lock().as_mut() {
        let scale = unsafe { windows::Win32::UI::HiDpi::GetDpiForWindow(hwnd) } as f32 / 96.0;
        st.scale = scale.clamp(1.0, 2.5).min((screen_w - 32) as f32 / EXP_W as f32);
        st.last_screen_w = screen_w;
    }
    // Always-on low-frequency keepalive (1.5s, ~0% CPU) keeps the notch pinned HWND_TOPMOST
    // and recovers instantly after Win+D, Snipping Tool, UWP overlays, or fullscreen exits!
    unsafe {
        let _ = SetTimer(hwnd, TIMER_KEEPALIVE_ID, 1500, None);
    }
    wake();
    render_and_present(hwnd);

    let mut msg = MSG::default();
    unsafe {
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        let _ = KillTimer(hwnd, TIMER_KEEPALIVE_ID);
        remove_tray_icon(hwnd);
        let _ = UnregisterHotKey(hwnd, ACTIVE_KEY.swap(0, Ordering::AcqRel));
        if LENS_KEY_ACTIVE.swap(false, Ordering::AcqRel) {
            let _ = UnregisterHotKey(hwnd, HOTKEY_LENS_ID);
        }
        if DICTATE_KEY_ACTIVE.swap(false, Ordering::AcqRel) {
            let _ = UnregisterHotKey(hwnd, HOTKEY_DICTATE_ID);
        }
        let _ = DestroyWindow(hwnd);
    }
    Ok(())
}

fn add_tray_icon(hwnd: HWND) {
    unsafe {
        let mut nid = NOTIFYICONDATAW {
            cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: hwnd,
            uID: TRAY_ICON_ID,
            uFlags: NIF_MESSAGE | NIF_ICON | NIF_TIP,
            uCallbackMessage: WM_TRAY_ICON,
            hIcon: LoadIconW(
                GetModuleHandleW(None).unwrap_or_default(),
                windows::core::PCWSTR(1usize as _),
            )
            .or_else(|_| LoadIconW(None, IDI_APPLICATION))
            .unwrap_or_default(),
            ..Default::default()
        };
        let tip = "Zdive · Click to toggle the mic · Right-click for the app";
        for (dst, src) in nid.szTip.iter_mut().zip(tip.encode_utf16()) {
            *dst = src;
        }
        let _ = Shell_NotifyIconW(NIM_ADD, &nid);
    }
}

fn remove_tray_icon(hwnd: HWND) {
    unsafe {
        let nid = NOTIFYICONDATAW {
            cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: hwnd,
            uID: TRAY_ICON_ID,
            ..Default::default()
        };
        let _ = Shell_NotifyIconW(NIM_DELETE, &nid);
    }
}

unsafe extern "system" fn notch_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        RELEASE_HOTKEY => {
            let old = ACTIVE_KEY.swap(0, Ordering::AcqRel);
            if old != 0 {
                let _ = unsafe { UnregisterHotKey(hwnd, old) };
            }
            if LENS_KEY_ACTIVE.swap(false, Ordering::AcqRel) {
                let _ = unsafe { UnregisterHotKey(hwnd, HOTKEY_LENS_ID) };
            }
            if DICTATE_KEY_ACTIVE.swap(false, Ordering::AcqRel) {
                let _ = unsafe { UnregisterHotKey(hwnd, HOTKEY_DICTATE_ID) };
            }
            remove_tray_icon(hwnd);
            LRESULT(0)
        }
        REBIND => {
            let previous = ACTIVE_KEY.load(Ordering::Acquire);
            let new = if previous == HOTKEY_TOGGLE_ID {
                HOTKEY_TOGGLE_ID + 1
            } else {
                HOTKEY_TOGGLE_ID
            };
            let mods = HOT_KEY_MODIFIERS(wparam.0 as u32);
            if unsafe { RegisterHotKey(hwnd, new, mods | MOD_NOREPEAT, lparam.0 as u32) }.is_err() {
                return LRESULT(0);
            }
            ACTIVE_KEY.store(new, Ordering::Release);
            if previous != 0 {
                let _ = unsafe { UnregisterHotKey(hwnd, previous) };
            }
            LRESULT(1)
        }
        WM_HOTKEY => {
            let id = wparam.0 as i32;
            if id == ACTIVE_KEY.load(Ordering::Acquire) {
                toggle_mic(hwnd);
            } else if id == HOTKEY_LENS_ID {
                trigger_dive_lens_point(hwnd);
            } else if id == HOTKEY_DICTATE_ID {
                toggle_dictation(hwnd);
            }
            LRESULT(0)
        }
        WM_TRAY_ICON => {
            let ev = (lparam.0 & 0xFFFF) as u32;
            if ev == WM_LBUTTONUP {
                toggle_mic(hwnd);
            } else if ev == WM_RBUTTONUP {
                if let Some(st) = state_slot().lock().as_ref() {
                    st.shared.open_companion.store(true, Ordering::SeqCst);
                }
            }
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            let x = (lparam.0 & 0xFFFF) as i16 as i32;
            let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
            let changed = {
                let mut guard = state_slot().lock();
                if let Some(st) = guard.as_mut() {
                    if !st.tracking_mouse {
                        let mut tme = TRACKMOUSEEVENT {
                            cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                            dwFlags: TME_LEAVE,
                            hwndTrack: hwnd,
                            dwHoverTime: 0,
                        };
                        unsafe {
                            let _ = TrackMouseEvent(&mut tme);
                        }
                        st.tracking_mouse = true;
                    }
                    let prev_row = st.hovered_row;
                    let prev_stop = st.hovered_stop;
                    let prev_hide = st.hovered_hide;
                    update_hover(st, x, y);
                    prev_row != st.hovered_row
                        || prev_stop != st.hovered_stop
                        || prev_hide != st.hovered_hide
                } else {
                    false
                }
            };
            if changed {
                render_and_present(hwnd);
            }
            LRESULT(0)
        }
        WM_MOUSELEAVE_MSG => {
            let changed = {
                let mut guard = state_slot().lock();
                if let Some(st) = guard.as_mut() {
                    st.tracking_mouse = false;
                    let had = st.hovered_row.is_some() || st.hovered_stop || st.hovered_hide;
                    st.hovered_row = None;
                    st.hovered_stop = false;
                    st.hovered_hide = false;
                    had
                } else {
                    false
                }
            };
            if changed {
                render_and_present(hwnd);
            }
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            let x = (lparam.0 & 0xFFFF) as i16 as i32;
            let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
            handle_notch_click(hwnd, x, y);
            LRESULT(0)
        }
        WM_RBUTTONUP => {
            toggle_notch_mode(hwnd);
            LRESULT(0)
        }
        WM_NCHITTEST => LRESULT(HTCLIENT as isize),
        WM_SETCURSOR => {
            let hand = is_cursor_over_interactive(hwnd);
            if let Ok(cur) = unsafe { LoadCursorW(None, if hand { IDC_HAND } else { IDC_ARROW }) } {
                unsafe { SetCursor(cur) };
                return LRESULT(1);
            }
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        WAKE => {
            if let Some(st) = state_slot().lock().as_mut() {
                st.last_tick = Instant::now();
                ensure_timer(hwnd, st, true);
            }
            LRESULT(0)
        }
        WM_DISPLAYCHANGE => {
            keep_notch_always_on_top(hwnd, true);
            LRESULT(0)
        }
        WM_TIMER => {
            if wparam.0 == TIMER_ANIM_ID {
                tick_notch_animation(hwnd);
            } else if wparam.0 == TIMER_KEEPALIVE_ID {
                keep_notch_always_on_top(hwnd, false);
            }
            LRESULT(0)
        }
        WM_DESTROY => {
            unsafe { PostQuitMessage(0) };
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

fn keep_notch_always_on_top(hwnd: HWND, force_redraw: bool) {
    let screen_w = unsafe { GetSystemMetrics(SM_CXSCREEN) }.max(800);
    let mut needs_redraw = force_redraw;
    if let Some(st) = state_slot().lock().as_mut() {
        let dpi_scale = unsafe { windows::Win32::UI::HiDpi::GetDpiForWindow(hwnd) } as f32 / 96.0;
        let clamped = dpi_scale
            .clamp(1.0, 2.5)
            .min((screen_w - 32) as f32 / EXP_W as f32);
        if st.last_screen_w != screen_w || (st.scale - clamped).abs() > 0.01 {
            st.last_screen_w = screen_w;
            st.scale = clamped;
            needs_redraw = true;
        }
    }
    unsafe {
        if !IsWindowVisible(hwnd).as_bool() {
            let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
            needs_redraw = true;
        }
        let _ = SetWindowPos(
            hwnd,
            HWND_TOPMOST,
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW,
        );
    }
    if needs_redraw {
        render_and_present(hwnd);
    }
}

fn ensure_timer(hwnd: HWND, st: &mut NotchWindowState, run: bool) {
    if run && !st.timer_running {
        unsafe {
            let _ = SetTimer(hwnd, TIMER_ANIM_ID, 16, None);
        }
        st.timer_running = true;
    } else if !run && st.timer_running {
        unsafe {
            let _ = KillTimer(hwnd, TIMER_ANIM_ID);
        }
        st.timer_running = false;
    }
}

fn toggle_mic(hwnd: HWND) {
    if let Some(st) = state_slot().lock().as_mut() {
        let on = st.shared.voice.toggle_listening();
        st.mic_until = Some(Instant::now() + Duration::from_millis(1400));
        if on {
            // Trigger concurrent UIA, readiness, and network preparation on mic activation!
            st.shared.hub.send(zdive_core::SteerEvent::prepare_session(""));
        } else {
            st.expanded_row = None;
        }
        st.last_tick = Instant::now();
        ensure_timer(hwnd, st, true);
    }
}

/// Types speech into the focused app. Not while a task runs: both would use the keyboard.
fn toggle_dictation(hwnd: HWND) {
    if let Some(st) = state_slot().lock().as_mut() {
        if st.shared.harness.status().running && !st.shared.voice.is_dictating() { return; }
        st.shared.voice.toggle_dictation();
        st.mic_until = Some(Instant::now() + Duration::from_millis(1400));
        st.last_tick = Instant::now();
        ensure_timer(hwnd, st, true);
    }
}

/// Waits until the shortcut's keys are up: letters typed while Alt is held would act as menu shortcuts.
pub fn wait_for_modifiers() {
    const KEYS: [i32; 5] = [0x10, 0x11, 0x12, 0x5B, 0x5C]; // Shift, Ctrl, Alt, both Windows keys
    let end = Instant::now() + Duration::from_secs(2);
    while Instant::now() < end && KEYS.iter().any(|k| unsafe { GetAsyncKeyState(*k) } < 0) {
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn trigger_dive_lens_point(hwnd: HWND) {
    let mut pt = POINT::default();
    if unsafe { GetCursorPos(&mut pt) }.is_err() {
        return;
    }
    if let Some(st) = state_slot().lock().as_mut() {
        let rev = LENS_REV.fetch_add(1, Ordering::Relaxed);
        let sel = st.shared.harness.lens.append_gesture(
            zdive_cursor::LensGesture::Point { x: pt.x, y: pt.y },
            zdive_cursor::LensMode::ShowMe,
            rev,
        );
        let _ = sel.show_preview();
        st.shared
            .harness
            .set_status_text("Dive Lens pinned · ask or act (Esc to clear)");
        st.shared
            .hub
            .send(zdive_core::SteerEvent::prepare_session(""));
        if !st.shared.voice.is_listening() && st.shared.voice.ui_state().ready {
            st.shared.voice.start_listening();
        }
        st.last_tick = Instant::now();
        ensure_timer(hwnd, st, true);
    }
}

fn toggle_notch_mode(hwnd: HWND) {
    let mut guard = state_slot().lock();
    let Some(st) = guard.as_mut() else { return };
    let next_mode = {
        let mut cfg = st.shared.config.write();
        cfg.notch_mode = cfg.notch_mode.toggled();
        let _ = cfg.save();
        cfg.notch_mode
    };
    if next_mode == NotchMode::Compact {
        st.expanded_row = None;
    }
    st.last_tick = Instant::now();
    ensure_timer(hwnd, st, true);
    drop(guard);
    render_and_present(hwnd);
}

fn is_effective_compact(st: &NotchWindowState, running: bool, listening: bool, output_fresh: bool, cli_booting: bool) -> bool {
    let pref_compact = st.shared.config.read().notch_mode == NotchMode::Compact;
    // Always use the sleek compact pill for passive background CLI cold-starts when idle!
    pref_compact || (cli_booting && !running && !listening && !output_fresh)
}

/// Returns whether the agent's latest output should be shown in the compact output drawer.
/// Stays visible once emitted until the user clicks Hide (or Stop); any newer output automatically
/// replaces an unhidden one or re-expands the notch height when previously hidden.
/// Never pops open for user-triggered cancel notices (`"Cancelled by user."`).
fn is_compact_output_visible(
    output_text: &str,
    output_updated_at: Option<Instant>,
    dismissed_output_at: Option<Instant>,
) -> bool {
    let trimmed = output_text.trim();
    if trimmed.is_empty()
        || trimmed.eq_ignore_ascii_case("Cancelled by user.")
        || trimmed.eq_ignore_ascii_case("Stopped by user.")
    {
        return false;
    }
    output_updated_at.is_some_and(|at| dismissed_output_at != Some(at))
}

fn compact_output_lines(output: &str, font: Option<&Font>, scale: f32) -> Vec<String> {
    let trimmed = output.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }
    let max_w = (COMPACT_W as f32 - 74.0) * scale;
    let px = 11.8 * scale;
    wrap_text_lines(trimmed, font, px, max_w, COMPACT_OUT_MAX_LINES)
}

fn compact_output_target_h(output: &str, show: bool, font: Option<&Font>, scale: f32) -> f32 {
    if !show {
        return 0.0;
    }
    let lines = compact_output_lines(output, font, scale);
    if lines.is_empty() {
        return 0.0;
    }
    let n = lines.len().clamp(1, COMPACT_OUT_MAX_LINES) as f32;
    (COMPACT_OUT_PAD_TOP + n * COMPACT_OUT_LINE_H + COMPACT_OUT_PAD_BOT).max(34.0)
}

fn compact_hide_button_bounds(lw: f32) -> (f32, f32, f32, f32) {
    // Clean subtle monochrome "Hide" pill tucked on top-right of the compact output drawer
    let x1 = lw - 10.0;
    let x0 = x1 - 42.0;
    let y0 = COMPACT_H as f32 + 5.0;
    let y1 = y0 + 20.0;
    (x0, y0, x1, y1)
}

fn stop_icon_bounds(anim_progress: f32, compact: bool) -> (f32, f32, f32, f32) {
    if compact {
        let w = IDLE_W as f32 + (COMPACT_W - IDLE_W) as f32 * anim_progress;
        let cx = w - 20.0;
        let cy = (IDLE_H as f32 + (COMPACT_H - IDLE_H) as f32 * anim_progress) * 0.5;
        return (cx - 17.0, cy - 17.0, cx + 17.0, cy + 17.0);
    }
    let w = IDLE_W as f32 + (EXP_W - IDLE_W) as f32 * anim_progress;
    // Compact 24x24 circular stop icon button on top-right (Row 1), with generous click target
    let cx = w - 22.0;
    let cy = ROW1_Y0 + ROW1_H * 0.5;
    (cx - 20.0, cy - 17.0, cx + 20.0, cy + 17.0)
}

fn compute_row_geometry(expanded_row: Option<usize>, extra_h: f32) -> RowGeometry {
    let mut g = RowGeometry::default();
    let mut y = ROW1_Y0;
    for r in 0..4 {
        let rh = if r == 0 { ROW1_H } else { ROW_H };
        g.row_y[r] = (y, y + rh);
        y += rh;
        if expanded_row == Some(r) && extra_h > 1.0 {
            g.detail_y = (y, y + extra_h);
            y += extra_h;
        }
    }
    g.total_h = (EXP_BASE_H as f32) + extra_h;
    g
}

fn hit_test_expanded(st: &NotchWindowState, client_x: i32, client_y: i32) -> NotchHit {
    if st.anim_progress < 0.75 {
        return NotchHit::None;
    }
    let live = st.shared.harness.status();
    let listening = st.shared.voice.is_listening();
    let active_provider = st.shared.config.read().provider.clone();
    let cli_booting = st
        .shared
        .harness
        .providers
        .startup_status_for(&active_provider)
        .is_some()
        || live.activity == Activity::StartingCli;
    let compact_out = is_compact_output_visible(
        &live.output_text,
        live.output_updated_at,
        st.dismissed_output_at,
    );
    let detailed_out = live.output_updated_at.is_some_and(|at| {
        st.dismissed_output_at != Some(at)
            && !live.output_text.trim().is_empty()
            && at.elapsed() < Duration::from_secs(OUTPUT_HOLD_SECS)
    });
    let compact = is_effective_compact(
        st,
        live.running,
        listening,
        compact_out || detailed_out,
        cli_booting,
    );
    let lx = client_x as f32 / st.scale.max(0.5);
    let ly = client_y as f32 / st.scale.max(0.5);
    // Only show / hit-test the Stop button while a task is actively running!
    if live.running {
        let (sx0, sy0, sx1, sy1) = stop_icon_bounds(st.anim_progress, compact);
        if lx >= sx0 && lx <= sx1 && ly >= sy0 && ly <= sy1 {
            return NotchHit::Stop;
        }
    }
    if compact {
        let lw = IDLE_W as f32 + (COMPACT_W - IDLE_W) as f32 * st.anim_progress;
        let total_h = COMPACT_H as f32 + st.extra_h;
        if compact_out && st.extra_h > 12.0 {
            let (hx0, hy0, hx1, hy1) = compact_hide_button_bounds(lw);
            if lx >= hx0 - 4.0 && lx <= hx1 + 4.0 && ly >= hy0 - 3.0 && ly <= hy1 + 4.0 {
                return NotchHit::HideOutput;
            }
        }
        if lx >= 0.0 && lx <= lw && ly >= 0.0 && ly <= total_h {
            return NotchHit::ToggleMode;
        }
        return NotchHit::None;
    }
    let g = compute_row_geometry(st.expanded_row, st.extra_h);
    if lx >= 0.0 && lx <= EXP_W as f32 && ly >= 0.0 && ly <= g.total_h {
        return NotchHit::ToggleMode;
    }
    NotchHit::None
}

fn update_hover(st: &mut NotchWindowState, client_x: i32, client_y: i32) {
    if !st.expanded {
        st.hovered_row = None;
        st.hovered_stop = false;
        st.hovered_hide = false;
        return;
    }
    let hit = hit_test_expanded(st, client_x, client_y);
    st.hovered_stop = hit == NotchHit::Stop;
    st.hovered_hide = hit == NotchHit::HideOutput;
    st.hovered_row = (hit == NotchHit::ToggleMode).then_some(0);
}

fn is_cursor_over_interactive(hwnd: HWND) -> bool {
    let guard = state_slot().lock();
    let Some(st) = guard.as_ref() else { return false };
    if !st.expanded {
        return true;
    }
    let mut pt = POINT::default();
    unsafe {
        if GetCursorPos(&mut pt).is_err() || !ScreenToClient(hwnd, &mut pt).as_bool() {
            return false;
        }
    }
    hit_test_expanded(st, pt.x, pt.y) != NotchHit::None
}

fn handle_notch_click(hwnd: HWND, x: i32, y: i32) {
    let mut guard = state_slot().lock();
    let Some(st) = guard.as_mut() else { return };
    if st.expanded {
        match hit_test_expanded(st, x, y) {
            NotchHit::Stop => {
                let live = st.shared.harness.status();
                let _ = zdive_cursor::emergency_release_all_inputs();
                st.shared.hub.request_cancel();
                st.shared.harness.lens.clear();
                st.expanded_row = None;
                st.hovered_stop = false;
                st.dismissed_output_at = live.output_updated_at;
                if live.running {
                    st.shared.harness.set_status_text("Stopping…");
                }
                st.stop_flash_until = Some(Instant::now() + Duration::from_millis(240));
                st.last_tick = Instant::now();
                ensure_timer(hwnd, st, true);
                drop(guard);
                render_and_present(hwnd);
            }
            NotchHit::HideOutput => {
                let live = st.shared.harness.status();
                st.dismissed_output_at = live.output_updated_at;
                st.hovered_hide = false;
                st.last_tick = Instant::now();
                ensure_timer(hwnd, st, true);
                drop(guard);
                render_and_present(hwnd);
            }
            NotchHit::ToggleMode => {
                let live = st.shared.harness.status();
                let listening = st.shared.voice.is_listening();
                let has_out = is_compact_output_visible(
                    &live.output_text,
                    live.output_updated_at,
                    st.dismissed_output_at,
                );
                // If only passively showing first-time CLI boot while idle, clicking starts mic
                if !live.running && !listening && !has_out {
                    drop(guard);
                    toggle_mic(hwnd);
                    return;
                }
                // Click toggles cleanly between Compact and Full Original Detailed Notch!
                {
                    let mut cfg = st.shared.config.write();
                    cfg.notch_mode = cfg.notch_mode.toggled();
                    let _ = cfg.save();
                }
                st.expanded_row = None;
                st.hovered_hide = false;
                st.last_tick = Instant::now();
                ensure_timer(hwnd, st, true);
                drop(guard);
                render_and_present(hwnd);
            }
            NotchHit::None => {}
        }
    } else {
        drop(guard);
        toggle_mic(hwnd);
    }
}

fn expanded_detail_lines(
    row_idx: usize,
    rows: &NotchRows<'_>,
    font: Option<&Font>,
    scale: f32,
) -> Vec<String> {
    let max_w = (EXP_W as f32 - 36.0) * scale;
    let font_px = 11.5 * scale;
    let source = match row_idx {
        0 => rows.speech.to_string(),
        1 => rows.thinking.to_string(),
        2 => {
            if rows.tool_history.is_empty() {
                rows.tools.to_string()
            } else {
                rows.tool_history
                    .iter()
                    .rev()
                    .take(MAX_EXPAND_LINES)
                    .rev()
                    .map(|item| format!("· {}", item))
                    .collect::<Vec<_>>()
                    .join("\n")
            }
        }
        _ => rows.output.to_string(),
    };
    let trimmed = source.trim();
    if trimmed.is_empty() {
        return vec!["(empty)".to_string()];
    }
    wrap_text_lines(trimmed, font, font_px, max_w, MAX_EXPAND_LINES)
}

fn target_extra_height(
    expanded_row: Option<usize>,
    rows: &NotchRows<'_>,
    font: Option<&Font>,
    scale: f32,
) -> f32 {
    let Some(r) = expanded_row else {
        return 0.0;
    };
    let lines = expanded_detail_lines(r, rows, font, scale);
    let n = lines.len().clamp(1, MAX_EXPAND_LINES) as f32;
    EXPAND_PAD_TOP + n * EXPAND_LINE_H + EXPAND_PAD_BOT
}

fn tick_notch_animation(hwnd: HWND) {
    {
        let mut guard = state_slot().lock();
        let Some(st) = guard.as_mut() else { return };
        let dt = st.last_tick.elapsed().as_secs_f32().min(0.05);
        st.last_tick = Instant::now();
        let voice = st.shared.voice.ui_state();
        let live = st.shared.harness.status();
        if live.running
            && !zdive_cursor::is_synthetic_escape_active()
            && unsafe { GetAsyncKeyState(VK_ESCAPE.0 as i32) } < 0
        {
            let _ = zdive_cursor::emergency_release_all_inputs();
            st.shared.harness.lens.clear();
            st.shared.hub.request_cancel();
        }
        let listening = st.shared.voice.is_listening();
        let active_provider = st.shared.config.read().provider.clone();
        let cli_startup = st
            .shared
            .harness
            .providers
            .startup_status_for(&active_provider);
        let cli_booting = cli_startup.is_some() || live.activity == Activity::StartingCli;
        let compact_output_visible = is_compact_output_visible(
            &live.output_text,
            live.output_updated_at,
            st.dismissed_output_at,
        );
        let detailed_output_fresh = live.output_updated_at.is_some_and(|at| {
            st.dismissed_output_at != Some(at)
                && !live.output_text.trim().is_empty()
                && at.elapsed() < Duration::from_secs(OUTPUT_HOLD_SECS)
        });
        let pref_compact = st.shared.config.read().notch_mode == NotchMode::Compact;
        let output_active = if pref_compact {
            compact_output_visible
        } else {
            detailed_output_fresh
        };
        let compact = is_effective_compact(st, live.running, listening, output_active, cli_booting);
        let speaking = listening
            && (!voice.partial_transcript.trim().is_empty()
                || voice.rms_level > 0.014
                || st.wave.iter().any(|&v| v > 0.18));
        let mic_feedback = st.mic_until.is_some_and(|end| Instant::now() < end);
        st.expanded = mic_feedback || listening || live.running || output_active || cli_booting || st.expanded_row.is_some();
        let target = if st.expanded { 1.0 } else { 0.0 };

        // Critically damped spring for width/base expansion
        let diff = st.anim_progress - target;
        let rate = 24.0;
        let decay = (-rate * dt).exp();
        let v = st.velocity + rate * diff;
        st.anim_progress = target + (diff + v * dt) * decay;
        st.velocity = (st.velocity - rate * v * dt) * decay;

        // Smooth spring for vertical expansion (compact output drawer OR detailed row drawer)
        let speech_str = resolve_speech_text(&voice, &live, st.stop_flash_until);
        let rows = NotchRows {
            speech: &speech_str,
            flash: None,
            activity: live.activity,
            clock: &live.output_clock,
            seconds: st.animation_origin.elapsed().as_secs_f32() % 60.0,
            thinking: &live.thinking_text,
            tools: &live.tool_text,
            tool_history: &live.tool_history,
            output: &live.output_text,
            show_compact_output: compact && compact_output_visible,
            partial: voice.partial_transcript.trim(),
            network_badge: live.offline_retry.as_deref().or(live.network_badge.as_deref()),
            cli_startup: cli_startup.as_deref(),
            speaking,
            compact,
            running: live.running,
            listening,
            dictating: voice.dictating,
        };
        let target_extra = if !st.expanded {
            0.0
        } else if compact {
            compact_output_target_h(&live.output_text, compact_output_visible, st.font_reg, st.scale)
        } else {
            target_extra_height(st.expanded_row, &rows, st.font_reg, st.scale)
        };
        let ediff = st.extra_h - target_extra;
        let ev = st.extra_vel + rate * ediff;
        st.extra_h = (target_extra + (ediff + ev * dt) * decay).max(0.0);
        st.extra_vel = (st.extra_vel - rate * ev * dt) * decay;

        for (bar, level) in st.wave.iter_mut().zip(voice.waveform) {
            *bar += (level - *bar) * (1.0 - (-22.0 * dt).exp());
        }

        let base_settled = (target - st.anim_progress).abs() < 0.001 && st.velocity.abs() < 0.04;
        let extra_settled = (target_extra - st.extra_h).abs() < 0.2 && st.extra_vel.abs() < 0.5;
        if base_settled && extra_settled {
            st.anim_progress = target;
            st.velocity = 0.0;
            st.extra_h = target_extra;
            st.extra_vel = 0.0;
            let keep_ticking = mic_feedback || live.running
                || listening
                || cli_booting
                || st.stop_flash_until.is_some_and(|u| Instant::now() < u)
                || (!pref_compact && detailed_output_fresh);
            if !st.expanded || !keep_ticking {
                ensure_timer(hwnd, st, false);
            }
        }
    }
    render_and_present(hwnd);
}

fn resolve_speech_text(
    voice: &zdive_voice::VoiceUiState,
    live: &zdive_agent::LiveStatus,
    stop_flash_until: Option<Instant>,
) -> String {
    if stop_flash_until.is_some_and(|until| Instant::now() < until) {
        return "Stopped".to_string();
    }
    if !voice.partial_transcript.is_empty() {
        voice.partial_transcript.clone()
    } else if live.running && !live.goal.is_empty() {
        live.goal.clone()
    } else if !voice.last_heard.is_empty() {
        voice.last_heard.clone()
    } else if !live.goal.is_empty() {
        live.goal.clone()
    } else if voice.listening {
        "Listening…".to_string()
    } else {
        String::new()
    }
}

fn flash_strength(since_start: f32, since_last: f32) -> f32 {
    let t = (since_start / 0.18).min((1.95 - since_last) / 0.33).clamp(0., 1.);
    t * t * (3. - 2. * t)
}

fn render_and_present(hwnd: HWND) {
    let guard = state_slot().lock();
    let Some(st) = guard.as_ref() else { return };
    let voice = st.shared.voice.ui_state();
    let live = st.shared.harness.status();
    let listening = st.shared.voice.is_listening();
    let active_provider = st.shared.config.read().provider.clone();
    let cli_startup = st
        .shared
        .harness
        .providers
        .startup_status_for(&active_provider);
    let cli_booting = cli_startup.is_some() || live.activity == Activity::StartingCli;
    let compact_output_visible = is_compact_output_visible(
        &live.output_text,
        live.output_updated_at,
        st.dismissed_output_at,
    );
    let detailed_output_fresh = live.output_updated_at.is_some_and(|at| {
        st.dismissed_output_at != Some(at)
            && !live.output_text.trim().is_empty()
            && at.elapsed() < Duration::from_secs(OUTPUT_HOLD_SECS)
    });
    let pref_compact = st.shared.config.read().notch_mode == NotchMode::Compact;
    let output_active = if pref_compact {
        compact_output_visible
    } else {
        detailed_output_fresh
    };
    let compact = is_effective_compact(st, live.running, listening, output_active, cli_booting);
    let speaking = listening
        && (!voice.partial_transcript.trim().is_empty()
            || voice.rms_level > 0.014
            || st.wave.iter().any(|&v| v > 0.18));
    let speech = resolve_speech_text(&voice, &live, st.stop_flash_until);
    let rows = NotchRows {
        speech: &speech,
        flash: live.action_flash.as_ref().and_then(|(start, last, label)| {
            let strength = flash_strength(start.elapsed().as_secs_f32(), last.elapsed().as_secs_f32());
            (strength > 0. && matches!(live.activity, Activity::Acting | Activity::Idle)
                && !st.tracking_mouse && st.expanded_row.is_none()
                && !st.shared.hub.is_cancelled()).then_some((label.as_str(), strength))
        }),
        activity: live.activity,
        clock: &live.output_clock,
        seconds: st.animation_origin.elapsed().as_secs_f32() % 60.0,
        thinking: &live.thinking_text,
        tools: &live.tool_text,
        tool_history: &live.tool_history,
        output: &live.output_text,
        show_compact_output: compact && compact_output_visible,
        partial: voice.partial_transcript.trim(),
        network_badge: live.offline_retry.as_deref().or(live.network_badge.as_deref()),
        cli_startup: cli_startup.as_deref(),
        speaking,
        compact,
        running: live.running,
        listening,
        dictating: voice.dictating,
    };
    let flashing = st.stop_flash_until.is_some_and(|until| Instant::now() < until);
    if let Some(frame) = paint_notch(
        st.anim_progress,
        st.extra_h,
        st.scale,
        &st.wave,
        &rows,
        st.expanded_row,
        st.hovered_row,
        st.hovered_stop,
        st.hovered_hide,
        flashing,
        st.font_reg,
        st.font_bold,
    ) {
        let x = (unsafe { GetSystemMetrics(SM_CXSCREEN) } - frame.width() as i32) / 2;
        present_layered(hwnd, x, TOP_GAP, &frame);
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum CompactPhase {
    StartingCli,
    NetworkAlert,
    Speaking,
    Listening,
    Thinking,
    Verifying,
    Acting,
    Reading,
    Watching,
    Done,
}

fn resolve_compact_phase<'a>(rows: &'a NotchRows<'a>) -> (CompactPhase, &'a str, String) {
    // Active execution (Thinking / Acting / Reading / Verifying / Watching) always takes priority
    // over any background warm-up so the user sees live progress immediately.
    if let Some(net) = rows.network_badge.filter(|s| s.starts_with("Offline - retrying")) {
        return (CompactPhase::NetworkAlert, net, String::new());
    }
    if rows.running {
        return match rows.activity {
            Activity::StartingCli => {
                let lbl = rows.cli_startup.unwrap_or_else(|| {
                    if rows.thinking.contains("agy") {
                        "Starting agy acp…"
                    } else if rows.thinking.contains("Codex") {
                        "Starting Codex CLI…"
                    } else if rows.thinking.contains("Claude") {
                        "Starting Claude CLI…"
                    } else {
                        "Starting CLI…"
                    }
                });
                (CompactPhase::StartingCli, lbl, "First start".into())
            }
            Activity::Thinking => (CompactPhase::Thinking, "Thinking", String::new()),
            Activity::Verifying => (CompactPhase::Verifying, "Verifying", String::new()),
            Activity::Acting => {
                let sub = rows
                    .flash
                    .map(|(lbl, _)| lbl.to_string())
                    .or_else(|| {
                        let t = rows.tools.trim().trim_end_matches('…');
                        (!t.is_empty()).then(|| t.to_string())
                    })
                    .unwrap_or_default();
                (CompactPhase::Acting, "Acting", sub)
            }
            Activity::Reading => (CompactPhase::Reading, "Reading", String::new()),
            Activity::Watching => (CompactPhase::Watching, "Watching", String::new()),
            Activity::Idle => (CompactPhase::Thinking, "Working", String::new()),
        };
    }
    if rows.speaking {
        let sub = if !rows.speech.is_empty() && rows.speech != "Listening…" && rows.speech != "Stopped" {
            rows.speech.to_string()
        } else {
            String::new()
        };
        return (CompactPhase::Speaking, "Speaking", sub);
    }
    if let Some(cli) = rows.cli_startup {
        return (CompactPhase::StartingCli, cli, "First start".into());
    }
    if let Some(net) = rows.network_badge {
        return (CompactPhase::NetworkAlert, net, String::new());
    }
    if rows.listening {
        return (CompactPhase::Listening, if rows.dictating { "Dictating" } else { "Listening" }, String::new());
    }
    if !rows.output.trim().is_empty() {
        return (CompactPhase::Done, "Done", rows.output.trim().replace('\n', " "));
    }
    (CompactPhase::Listening, "Muted", String::new())
}

/// Smooth ping-pong cycle in `[0.0, 1.0]` driven by `keyframe::ease`.
fn kf_ping_pong(t: f32) -> f32 {
    let p = t.rem_euclid(1.0);
    if p < 0.5 {
        p * 2.0
    } else {
        (1.0 - p) * 2.0
    }
}

/// Builds a smooth circular vector arc path centered at `(cx, cy)` with radius `r`.
fn arc_path(cx: f32, cy: f32, r: f32, start_rad: f32, sweep_rad: f32, segments: usize) -> Option<tiny_skia::Path> {
    let n = segments.max(4);
    let mut pb = PathBuilder::new();
    for i in 0..=n {
        let a = start_rad + sweep_rad * (i as f32 / n as f32);
        let x = cx + r * a.cos();
        let y = cy + r * a.sin();
        if i == 0 {
            pb.move_to(x, y);
        } else {
            pb.line_to(x, y);
        }
    }
    pb.finish()
}

fn draw_mic(frame: &mut Pixmap, x: f32, y: f32, scale: f32, alpha: u8, on: bool) {
    let mut paint = Paint::default();
    let shade = if on { 222 } else { 155 };
    paint.set_color(Color::from_rgba8(shade, shade, shade, alpha));
    let tr = Transform::from_scale(scale, scale);
    if let Some(body) = rounded_rect(x - 2.3, y - 7., 4.6, 8.5, 2.3) {
        frame.fill_path(&body, &paint, FillRule::Winding, tr, None);
    }
    let mut path = PathBuilder::new();
    path.move_to(x - 4.7, y - 1.);
    path.cubic_to(x - 4.7, y + 6., x + 4.7, y + 6., x + 4.7, y - 1.);
    path.move_to(x, y + 4.3);
    path.line_to(x, y + 7.);
    if !on {
        path.move_to(x - 6., y - 6.);
        path.line_to(x + 6., y + 6.);
    }
    if let Some(p) = path.finish() {
        let stroke = Stroke { width: 1.45, line_cap: LineCap::Round, ..Stroke::default() };
        frame.stroke_path(&p, &paint, &stroke, tr, None);
    }
}

#[allow(clippy::too_many_arguments)]
fn paint_compact_notch(
    t: f32,
    extra_h: f32,
    scale: f32,
    wave: &[f32; 16],
    rows: &NotchRows<'_>,
    hovered_stop: bool,
    hovered_hide: bool,
    stop_flashing: bool,
    regular: Option<&Font>,
    bold: Option<&Font>,
) -> Option<Pixmap> {
    let lw = IDLE_W as f32 + (COMPACT_W - IDLE_W) as f32 * t;
    let base_h = IDLE_H as f32 + (COMPACT_H - IDLE_H) as f32 * t;
    let lh = base_h + extra_h * t;
    let w = (lw * scale).round().max(1.0);
    let h = (lh * scale).round().max(1.0);
    let mut frame = Pixmap::new(w as u32, h as u32)?;

    // Pure borderless obsidian notch — zero glow underneath, zero outline!
    let bottom_r = (13.0 + t * 5.0 + (extra_h / 40.0).min(1.0) * 4.0) * scale;
    let body = notch_path(w, h, bottom_r)?;
    let mut paint = Paint::default();
    paint.set_color(Color::from_rgba8(5, 17, 13, 250));
    paint.anti_alias = true;
    frame.fill_path(&body, &paint, FillRule::Winding, Transform::identity(), None);

    let transform = Transform::from_scale(scale, scale);
    let cy = base_h * 0.5;
    let (phase, primary_label, sub_label) = resolve_compact_phase(rows);
    let translated = crate::i18n::tr(primary_label);
    let primary_label = translated.as_ref();
    // Yellow is the user's voice, coral is trouble, mint is Zdive.
    let ink = match phase {
        CompactPhase::Speaking | CompactPhase::Listening => (255, 201, 74),
        CompactPhase::NetworkAlert => (255, 122, 92),
        _ => (43, 221, 169),
    };
    let glow = |level: u8, alpha: u8| {
        let k = level as f32 / 255.;
        let mix = |c: i32, dark: f32| (dark + (c as f32 - dark) * k) as u8;
        Color::from_rgba8(mix(ink.0, 20.), mix(ink.1, 43.), mix(ink.2, 35.), alpha)
    };
    if let Some(edge) = notch_path(w, h, bottom_r) {
        paint.set_color(glow(150, (150. * t) as u8));
        frame.stroke_path(&edge, &paint, &Stroke { width: 1.1 * scale, ..Stroke::default() }, Transform::identity(), None);
    }
    let sec = rows.seconds;

    // Crisp Zdive logo on left — zero glow or ring behind logo!
    let logo_size = (15.0 + t * 3.0) * scale;
    let logo_cx = 20.0 + t * 2.0;
    let logo_scale = logo_size / 256.0;
    frame.draw_pixmap(
        0,
        0,
        zdive_logo_pixmap().as_ref(),
        &PixmapPaint {
            quality: FilterQuality::Bicubic,
            ..Default::default()
        },
        Transform::from_row(
            logo_scale,
            0.0,
            0.0,
            logo_scale,
            logo_cx * scale - logo_size * 0.5,
            cy * scale - logo_size * 0.5,
        ),
        None,
    );

    if t <= 0.68 {
        // Idle collapsed pill monochrome resting wave
        let bars = 16usize;
        let wave_x0 = (IDLE_W as f32 * 0.5 - 12.0) * (1.0 - t) + 40.0 * t;
        for i in 0..bars {
            let u = i as f32 / (bars - 1) as f32;
            let a = wave[i];
            let ease_w = (u * std::f32::consts::PI).sin();
            let active_amp = if rows.listening { a } else { a * 0.25 };
            let height = 2.2 + t * (2.0 + active_amp * 10.5) * ease_w;
            let bx = wave_x0 + i as f32 * 2.8;
            let by = cy - height * 0.5;
            let level = (108.0 + t * 78.0) as u8;
            paint.set_color(glow(level, 240));
            if let Some(bar) = rounded_rect(bx, by, 1.5, height, 0.75) {
                frame.fill_path(&bar, &paint, FillRule::Winding, transform, None);
            }
        }
        return Some(frame);
    }

    let alpha_f = ((t - 0.68) / 0.32).clamp(0.0, 1.0);
    let alpha = (alpha_f * 255.0) as u8;

    // Clean modern 100% monotone vector animations driven by the open-source `keyframe` crate!
    let gx0 = 38.0;
    let gcx = 52.0;
    let round_stroke = |width: f32| Stroke {
        width,
        line_cap: LineCap::Round,
        line_join: LineJoin::Round,
        ..Stroke::default()
    };

    match phase {
        CompactPhase::StartingCli => {
            // Modern macOS/Linear variable-arc monochrome boot ring (`keyframe::EaseInOutCubic`)
            paint.set_color(glow(54, (180.0 * alpha_f) as u8));
            if let Some(track) = PathBuilder::from_circle(gcx, cy, 6.2) {
                frame.stroke_path(&track, &paint, &round_stroke(1.6), transform, None);
            }
            let cycle = (sec * 0.78).rem_euclid(1.0);
            let rot = sec * 1.15 * std::f32::consts::TAU;
            let sweep = ease(EaseInOutCubic, 0.75, 4.1, kf_ping_pong(cycle));
            paint.set_color(glow(244, alpha));
            if let Some(arc) = arc_path(gcx, cy, 6.2, rot, sweep, 18) {
                frame.stroke_path(&arc, &paint, &round_stroke(1.8), transform, None);
            }
        }
        CompactPhase::Speaking => {
            // Minimalist 7-bar monochrome symmetric acoustic equalizer (`keyframe::EaseInOutQuad`)
            let n = 7usize;
            for i in 0..n {
                let u = i as f32 / (n - 1) as f32;
                let bell = (u * std::f32::consts::PI).sin().powf(0.85);
                let sample = wave[(i * 15) / (n - 1)];
                let kf_p = kf_ping_pong(sec * 1.45 + i as f32 * 0.14);
                let organic = ease(EaseInOutQuad, 0.18, 0.56, kf_p);
                let level = (sample * 1.15).max(organic).min(1.0);
                let bh = 3.0 + bell * level * 14.0;
                let bx = gx0 + 2.0 + i as f32 * 3.6;
                let by = cy - bh * 0.5;
                let shade = (165.0 + 88.0 * (level * bell).clamp(0.0, 1.0)) as u8;
                paint.set_color(glow(shade, alpha));
                if let Some(bar) = rounded_rect(bx, by, 1.9, bh, 0.95) {
                    frame.fill_path(&bar, &paint, FillRule::Winding, transform, None);
                }
            }
        }
        CompactPhase::Listening => {
            // Minimalist monochrome breathing aperture (`keyframe::EaseOutCubic` hairline ring + sharp dot)
            let p = (sec * 0.65).rem_euclid(1.0);
            let ring_r = ease(EaseOutCubic, 3.0, 8.6, p);
            let ring_a = (ease(EaseOutCubic, 190.0, 0.0, p) * alpha_f) as u8;
            if ring_a > 4 {
                paint.set_color(glow(228, ring_a));
                if let Some(ring) = PathBuilder::from_circle(gcx, cy, ring_r) {
                    frame.stroke_path(&ring, &paint, &round_stroke(1.2), transform, None);
                }
            }
            let core_r = ease(EaseInOutQuad, 2.3, 3.0, kf_ping_pong(sec * 0.65));
            paint.set_color(glow(244, alpha));
            if let Some(core) = PathBuilder::from_circle(gcx, cy, core_r) {
                frame.fill_path(&core, &paint, FillRule::Winding, transform, None);
            }
        }
        CompactPhase::Thinking => {
            // Ultra-clean 3-dot monochrome staggered breathing wave (`keyframe::EaseInOutQuart`)
            for i in 0..3 {
                let p = kf_ping_pong(sec * 0.95 - i as f32 * 0.16);
                let r = ease(EaseInOutQuart, 1.45, 2.55, p);
                let dy = ease(EaseInOutQuart, 1.2, -1.6, p);
                let shade = ease(EaseInOutQuart, 108.0, 248.0, p) as u8;
                let ox = gcx - 7.5 + i as f32 * 7.5;
                paint.set_color(glow(shade, alpha));
                if let Some(dot) = PathBuilder::from_circle(ox, cy + dy, r) {
                    frame.fill_path(&dot, &paint, FillRule::Winding, transform, None);
                }
            }
        }
        CompactPhase::Verifying => {
            // Crisp monochrome dual-arc opposing verification ring (`keyframe::EaseInOutCubic`)
            let base = sec * 0.95 * std::f32::consts::TAU;
            let sweep = ease(EaseInOutCubic, 1.1, 2.2, kf_ping_pong(sec * 0.6));
            paint.set_color(glow(242, alpha));
            if let Some(a1) = arc_path(gcx, cy, 5.8, base, sweep, 14) {
                frame.stroke_path(&a1, &paint, &round_stroke(1.6), transform, None);
            }
            paint.set_color(glow(120, alpha));
            if let Some(a2) = arc_path(gcx, cy, 5.8, base + std::f32::consts::PI, sweep, 14) {
                frame.stroke_path(&a2, &paint, &round_stroke(1.5), transform, None);
            }
        }
        CompactPhase::Acting => {
            // Sleek monochrome 3-chevron kinetic glide (`keyframe::EaseInOutCubic`)
            for i in 0..3 {
                let p = kf_ping_pong(sec * 1.35 - i as f32 * 0.18);
                let shade = ease(EaseInOutCubic, 74.0, 248.0, p) as u8;
                let shift = ease(EaseInOutCubic, -0.8, 1.2, p);
                let cx = gx0 + 5.5 + i as f32 * 6.8 + shift;
                paint.set_color(glow(shade, alpha));
                let mut pb = PathBuilder::new();
                pb.move_to(cx - 2.2, cy - 3.8);
                pb.line_to(cx + 1.8, cy);
                pb.line_to(cx - 2.2, cy + 3.8);
                if let Some(chev) = pb.finish() {
                    frame.stroke_path(&chev, &paint, &round_stroke(1.55), transform, None);
                }
            }
        }
        CompactPhase::Reading | CompactPhase::Watching => {
            // Minimalist monochrome viewport outline + smooth eased horizontal scanner bar
            paint.set_color(glow(78, (195.0 * alpha_f) as u8));
            if let Some(vp) = rounded_rect(gx0 + 3.0, cy - 5.5, 22.0, 11.0, 3.0) {
                frame.stroke_path(&vp, &paint, &round_stroke(1.15), transform, None);
            }
            let scan_x = ease(EaseInOutCubic, gx0 + 5.6, gx0 + 20.6, kf_ping_pong(sec * 0.72));
            paint.set_color(glow(242, alpha));
            if let Some(beam) = rounded_rect(scan_x, cy - 3.8, 1.8, 7.6, 0.9) {
                frame.fill_path(&beam, &paint, FillRule::Winding, transform, None);
            }
        }
        CompactPhase::NetworkAlert => {
            // Clean monochrome 3-bar signal pulse
            for i in 0..3 {
                let bh = 4.2 + i as f32 * 3.0;
                let p = kf_ping_pong(sec * 0.9 - i as f32 * 0.18);
                let shade = ease(EaseInOutQuad, 92.0, 238.0, p) as u8;
                paint.set_color(glow(shade, alpha));
                if let Some(bar) = rounded_rect(gx0 + 6.5 + i as f32 * 4.8, cy + 5.2 - bh, 2.6, bh, 1.1) {
                    frame.fill_path(&bar, &paint, FillRule::Winding, transform, None);
                }
            }
        }
        CompactPhase::Done => {
            // Minimalist crisp monochrome checkmark inside subtle zinc circle
            paint.set_color(glow(44, alpha));
            if let Some(c) = PathBuilder::from_circle(gcx, cy, 7.0) {
                frame.fill_path(&c, &paint, FillRule::Winding, transform, None);
            }
            paint.set_color(glow(244, alpha));
            let mut pb = PathBuilder::new();
            pb.move_to(gcx - 3.1, cy + 0.1);
            pb.line_to(gcx - 0.8, cy + 2.5);
            pb.line_to(gcx + 3.4, cy - 2.3);
            if let Some(chk) = pb.finish() {
                frame.stroke_path(&chk, &paint, &round_stroke(1.55), transform, None);
            }
        }
    }

    // Show Stop button ONLY while a task is actively running — disappears immediately on cancel!
    let text_right = if rows.running {
        let stop_cx = lw - 20.0;
        let stop_cy = cy;
        if let Some(circle) = PathBuilder::from_circle(stop_cx, stop_cy, 10.0) {
            let circle_color = if stop_flashing {
                Color::from_rgba8(240, 240, 244, alpha)
            } else if hovered_stop {
                Color::from_rgba8(255, 150, 124, alpha)
            } else {
                Color::from_rgba8(255, 122, 92, alpha)
            };
            paint.set_color(circle_color);
            frame.fill_path(&circle, &paint, FillRule::Winding, transform, None);
        }
        let sq_color = if stop_flashing {
            Color::from_rgba8(16, 16, 18, alpha)
        } else if hovered_stop || rows.running {
            Color::from_rgba8(42, 10, 5, alpha)
        } else {
            Color::from_rgba8(212, 212, 218, alpha)
        };
        paint.set_color(sq_color);
        if let Some(sq) = rounded_rect(stop_cx - 3.3, stop_cy - 3.3, 6.6, 6.6, 1.6) {
            frame.fill_path(&sq, &paint, FillRule::Winding, transform, None);
        }
        lw - 38.0
    } else {
        lw - 14.0
    };

    // Primary bold monochrome label + subtle inline context (suppressed for Done when output drawer is open)
    draw_mic(&mut frame, text_right - 8., cy, scale, alpha, rows.listening);
    let text_right = text_right - 22.;
    let text_x = 74.0;
    let max_text_w = (text_right - text_x).max(40.0) * scale;
    let face_bold = bold.or(regular);
    let face_reg = regular.or(bold);
    let primary_px = 12.6 * scale;
    let sub_px = 11.2 * scale;
    let baseline = ((cy + 4.3) * scale) as i32;

    if let Some(fb) = face_bold {
        let shown_primary = truncate_head(primary_label, fb, primary_px, max_text_w);
        draw_text(
            &mut frame,
            fb,
            &shown_primary,
            primary_px,
            (text_x * scale) as i32,
            baseline,
            scale_rgb((248, 248, 252), alpha_f),
        );

        let primary_w = zdive_cursor::typography::measure_text(&shown_primary, primary_px, Some(fb));
        let rem_w = max_text_w - primary_w - 8.0 * scale;
        let transcribing = rows.listening && !rows.partial.is_empty();
        let inline_sub = if transcribing {
            rows.partial
        } else if phase == CompactPhase::Done && rows.show_compact_output {
            rows.clock
        } else {
            sub_label.trim()
        };
        if !inline_sub.is_empty() && rem_w > 34.0 * scale {
            if let Some(fr) = face_reg {
                let dot_prefix = "· ";
                let dot_w = zdive_cursor::typography::measure_text(dot_prefix, sub_px, Some(fr));
                let body_max = (rem_w - dot_w).max(20.0 * scale);
                let shown_body = if transcribing || phase == CompactPhase::Speaking {
                    truncate_tail(inline_sub, fr, sub_px, body_max)
                } else {
                    truncate_head(inline_sub, fr, sub_px, body_max)
                };
                let shown_sub = format!("{dot_prefix}{shown_body}");
                draw_text(
                    &mut frame,
                    fr,
                    &shown_sub,
                    sub_px,
                    (text_x * scale + primary_w + 6.0 * scale) as i32,
                    baseline,
                    scale_rgb(if transcribing { (255,216,128) } else { (160,190,178) }, alpha_f),
                );
            }
        }
    }

    // Expandable & Hideable Agent Output Drawer right below the compact bar!
    if extra_h > 10.0 && rows.show_compact_output && !rows.output.trim().is_empty() {
        let out_alpha = ((extra_h - 10.0) / 18.0).clamp(0.0, 1.0) * alpha_f;
        let out_a_u8 = (out_alpha * 255.0) as u8;
        let top_y = COMPACT_H as f32;

        // Subtle monochrome hairline separating header bar and output drawer
        paint.set_color(Color::from_rgba8(255, 255, 255, (24.0 * out_alpha) as u8));
        if let Some(sep) = rounded_rect(14.0, top_y, lw - 28.0, 1.0, 0.5) {
            frame.fill_path(&sep, &paint, FillRule::Winding, transform, None);
        }

        // Subtle monochrome "Hide" button tucked top-right of the output drawer
        let (hx0, hy0, hx1, hy1) = compact_hide_button_bounds(lw);
        paint.set_color(Color::from_rgba8(
            if hovered_hide { 29 } else { 20 },
            if hovered_hide { 59 } else { 43 },
            if hovered_hide { 48 } else { 35 },
            out_a_u8,
        ));
        if let Some(pill) = rounded_rect(hx0, hy0, hx1 - hx0, hy1 - hy0, 6.0) {
            frame.fill_path(&pill, &paint, FillRule::Winding, transform, None);
        }
        if let Some(fb) = face_bold {
            let hide_px = 10.2 * scale;
            let hw = zdive_cursor::typography::measure_text(&crate::i18n::tr("Hide"), hide_px, Some(fb));
            let hx = ((hx0 + hx1) * 0.5 * scale - hw * 0.5) as i32;
            let hy = (((hy0 + hy1) * 0.5 + 3.4) * scale) as i32;
            let col = if hovered_hide {
                scale_rgb((250, 250, 252), out_alpha)
            } else {
                scale_rgb((186, 186, 194), out_alpha)
            };
            draw_text(&mut frame, fb, &crate::i18n::tr("Hide"), hide_px, hx, hy, col);
        }

        // Wrapped monochrome agent reply text
        if let Some(fr) = face_reg {
            let lines = compact_output_lines(rows.output, Some(fr), scale);
            let px = 11.8 * scale;
            for (i, line) in lines.iter().enumerate() {
                let ly = top_y + COMPACT_OUT_PAD_TOP + 11.5 + (i as f32) * COMPACT_OUT_LINE_H;
                if ly + 4.0 > lh {
                    break;
                }
                draw_text(
                    &mut frame,
                    fr,
                    line,
                    px,
                    (16.0 * scale) as i32,
                    (ly * scale) as i32,
                    scale_rgb((236, 236, 240), out_alpha),
                );
            }
        }
    }

    Some(frame)
}

#[allow(clippy::too_many_arguments)]
fn paint_notch(
    t: f32,
    extra_h: f32,
    scale: f32,
    wave: &[f32; 16],
    rows: &NotchRows<'_>,
    expanded_row: Option<usize>,
    hovered_row: Option<usize>,
    hovered_stop: bool,
    hovered_hide: bool,
    stop_flashing: bool,
    regular: Option<&Font>,
    bold: Option<&Font>,
) -> Option<Pixmap> {
    if rows.compact {
        return paint_compact_notch(
            t,
            extra_h,
            scale,
            wave,
            rows,
            hovered_stop,
            hovered_hide,
            stop_flashing,
            regular,
            bold,
        );
    }
    let lw = IDLE_W as f32 + (EXP_W - IDLE_W) as f32 * t;
    let lh = IDLE_H as f32 + (EXP_BASE_H - IDLE_H) as f32 * t + extra_h * t;
    let w = (lw * scale).round().max(1.0);
    let h = (lh * scale).round().max(1.0);
    let mut frame = Pixmap::new(w as u32, h as u32)?;

    // Pure borderless obsidian MacBook notch — ZERO white outline!
    let body = notch_path(w, h, (13.0 + t * 9.0) * scale)?;
    let mut paint = Paint::default();
    paint.set_color(Color::from_rgba8(5, 17, 13, 250));
    paint.anti_alias = true;
    frame.fill_path(&body, &paint, FillRule::Winding, Transform::identity(), None);

    let transform = Transform::from_scale(scale, scale);

    // Crisp Zdive PNG logo on the left (present in both idle pill and Row 1 of expanded notch!)
    let logo_size = (15.0 + t * 3.0) * scale;
    let logo_x = (14.0 + t * 1.0) * scale;
    let logo_y = ((IDLE_H as f32 * 0.5) * (1.0 - t) + (ROW1_Y0 + ROW1_H * 0.5) * t) * scale
        - logo_size * 0.5;
    let logo_scale = logo_size / 256.0;
    frame.draw_pixmap(
        0,
        0,
        zdive_logo_pixmap().as_ref(),
        &PixmapPaint {
            quality: FilterQuality::Bicubic,
            ..Default::default()
        },
        Transform::from_row(logo_scale, 0.0, 0.0, logo_scale, logo_x, logo_y),
        None,
    );

    // Monochrome level meter.
    let bars = 16usize;
    let wave_x0 = (IDLE_W as f32 * 0.5 - 12.0) * (1.0 - t) + 40.0 * t;
    let wave_cy = (IDLE_H as f32 * 0.5) * (1.0 - t) + (ROW1_Y0 + ROW1_H * 0.5) * t;
    for i in 0..bars {
        let u = i as f32 / (bars - 1) as f32;
        let a = wave[i];
        let ease = (u * std::f32::consts::PI).sin();
        let active_amp = if rows.listening { a } else { a * 0.25 };
        let height = 2.2 + t * (2.2 + active_amp * 13.5) * ease;
        let bx = wave_x0 + i as f32 * (2.8 + t * 0.35);
        let by = wave_cy - height * 0.5;
        let level = (101. + t * (67. + 72. * active_amp.min(1.))) as u8;
        paint.set_color(Color::from_rgba8((level as f32 * 0.55) as u8, level, (level as f32 * 0.86) as u8, 245));
        let bar = rounded_rect(bx, by, 1.5, height, 0.75)?;
        frame.fill_path(&bar, &paint, FillRule::Winding, transform, None);
    }

    if t <= 0.72 {
        return Some(frame);
    }

    let alpha_f = ((t - 0.72) / 0.28).clamp(0.0, 1.0);
    let alpha = (alpha_f * 255.0) as u8;
    let g = compute_row_geometry(expanded_row, extra_h);

    // Subtle hover/expanded row pill background (NO hard borders or divider lines!)
    for r in 0..4 {
        let is_exp = expanded_row == Some(r);
        let is_hov = hovered_row == Some(r);
        if is_exp || is_hov {
            let (y0, y1) = g.row_y[r];
            let rx0 = if r == 0 { 92.0 } else { 10.0 };
            let rx1 = if r == 0 { lw - 42.0 } else { lw - 10.0 };
            let bg_a = ((if is_exp { 36.0 } else { 22.0 }) * alpha_f) as u8;
            paint.set_color(Color::from_rgba8(255, 255, 255, bg_a));
            if let Some(bg) = rounded_rect(rx0, y0 + 1.0, (rx1 - rx0).max(20.0), (y1 - y0 - 2.0).max(12.0), 7.0) {
                frame.fill_path(&bg, &paint, FillRule::Winding, transform, None);
            }
        }
    }

    // Show monochrome Stop button ONLY while a task is actively running — disappears on cancel!
    if rows.running {
        let stop_cx = lw - 22.0;
        let stop_cy = ROW1_Y0 + ROW1_H * 0.5;
        let stop_r = 10.5;
        if let Some(circle) = PathBuilder::from_circle(stop_cx, stop_cy, stop_r) {
            let circle_color = if stop_flashing {
                Color::from_rgba8(240, 240, 244, alpha)
            } else if hovered_stop {
                Color::from_rgba8(62, 62, 68, alpha)
            } else {
                Color::from_rgba8(32, 32, 36, alpha)
            };
            paint.set_color(circle_color);
            frame.fill_path(&circle, &paint, FillRule::Winding, transform, None);
        }
        let sq_color = if stop_flashing {
            Color::from_rgba8(16, 16, 18, alpha)
        } else {
            Color::from_rgba8(250, 250, 252, alpha)
        };
        paint.set_color(sq_color);
        if let Some(sq) = rounded_rect(stop_cx - 3.6, stop_cy - 3.6, 7.2, 7.2, 1.8) {
            frame.fill_path(&sq, &paint, FillRule::Winding, transform, None);
        }
    }

    // A steady monochrome label and motion signature remain visible even before the first token.
    // Surface first-time CLI cold-start status and degraded/offline internet distinctly!
    let (phase_owned, active_row) = if let Some(net) = rows.network_badge.filter(|s| s.starts_with("Offline - retrying")) {
        (net.to_string(), 1usize)
    } else if rows.running {
        match rows.activity {
            Activity::StartingCli => (
                rows.cli_startup.unwrap_or("Starting CLI…").to_string(),
                1usize,
            ),
            Activity::Thinking => ("Thinking".to_string(), 1),
            Activity::Verifying => ("Verifying".to_string(), 1),
            Activity::Reading => ("Reading".to_string(), 2),
            Activity::Acting => ("Acting".to_string(), 2),
            Activity::Watching => ("Watching".to_string(), 2),
            Activity::Idle => ("Working".to_string(), 1),
        }
    } else if rows.speaking {
        ("Speaking".to_string(), 0)
    } else if let Some(cli) = rows.cli_startup {
        (cli.to_string(), 1usize)
    } else if let Some(net_badge) = rows.network_badge {
        (net_badge.to_string(), 1usize)
    } else if rows.listening {
        (if rows.dictating { "Dictating" } else { "Listening" }.to_string(), 0)
    } else {
        (String::new(), 0)
    };
    let phase = phase_owned.as_str();
    let face = bold.or(regular);
    let badge_w = 34. + zdive_cursor::typography::measure_text(phase, 11. * scale, face) / scale;
    let badge_x = if rows.running { lw - 43. - badge_w } else { lw - 14. - badge_w };
    if !phase.is_empty() {
        paint.set_color(Color::from_rgba8(239, 239, 241, alpha));
        let badge = rounded_rect(badge_x, 9.5, badge_w, 21., 7.)?;
        frame.fill_path(&badge, &paint, FillRule::Winding, transform, None);
        // One restrained progress glyph, with a different cadence for action and thought.
        let turns = if rows.activity == Activity::Acting { 1.5 } else { 1. };
        let angle = rows.seconds * turns * std::f32::consts::TAU;
        for i in 0..10 {
            let a = angle + i as f32 * std::f32::consts::TAU / 10.;
            let x = badge_x + 12.5 + 4.2 * a.cos();
            let y = 20. + 4.2 * a.sin();
            let tick = PathBuilder::from_circle(x, y, 0.96)?;
            paint.set_color(Color::from_rgba8(19, 19, 21, ((50 + 22 * i) as f32 * alpha_f) as u8));
            frame.fill_path(&tick, &paint, FillRule::Winding, transform, None);
        }
        if let Some(f) = face {
            draw_text(&mut frame, f, phase, 11. * scale, ((badge_x + 23.) * scale) as i32,
                (24. * scale) as i32, scale_rgb((18, 18, 20), alpha_f));
        }
    }

    // Row 1: User spoken transcript / active goal (tail-truncated so newest spoken words stay in view)
    if let Some(f) = regular {
        draw_mic(&mut frame, 103., g.row_y[0].0 + 14., scale, alpha, rows.listening);
        let text_x = 116.0;
        let right = if phase.is_empty() { lw - 46. } else { badge_x - 10. };
        let max_w = (right - text_x - 14.).max(30.) * scale;
        let size = 13.0 * scale;
        let shown = if !rows.listening && !rows.running {
            "Muted".to_string()
        } else if rows.speech.is_empty() {
            "Listening…".to_string()
        } else {
            truncate_tail(rows.speech, f, size, max_w)
        };
        let col = if rows.listening && !rows.partial.is_empty() {
            scale_rgb((195,195,201), alpha_f)
        } else if rows.speech.is_empty() {
            scale_rgb((138, 138, 146), alpha_f)
        } else {
            scale_rgb((246, 246, 249), alpha_f)
        };
        let baseline = (g.row_y[0].0 + 18.5) * scale;
        draw_text(&mut frame, f, &shown, size, (text_x * scale) as i32, baseline as i32, col);
    }

    let row_specs = [
        (1, "Plan", rows.thinking, (215, 215, 220)),
        (2, "Tools", rows.tools, (184, 184, 192)),
        (3, "Reply", rows.output, (238, 238, 244)),
    ];
    for (r_idx, label, content, text_rgb) in row_specs {
        let (y0, y1) = g.row_y[r_idx];
        let cy = (y0 + y1) * 0.5;
        let active = r_idx == active_row;
        if active {
            let rail = rounded_rect(9., cy - 5., 2., 10., 1.)?;
            paint.set_color(Color::from_rgba8(222, 222, 226, alpha));
            frame.fill_path(&rail, &paint, FillRule::Winding, transform, None);
        }

        // Subtle micro tag ("Think", "Tools", "Reply")
        if let Some(fb) = bold.or(regular) {
            let tag_size = 10.2 * scale;
            draw_text(
                &mut frame,
                fb,
                label,
                tag_size,
                (17.0 * scale) as i32,
                ((cy + 3.6) * scale) as i32,
                scale_rgb(if active { (239, 239, 241) } else { (148, 148, 154) }, alpha_f),
            );
        }

        // Single-line compact content (head-truncated cleanly so replies & thoughts read left-to-right!)
        if let Some(f) = regular {
            let content_x = 59.0;
            let has_time = r_idx == 3 && !content.is_empty() && !rows.clock.is_empty();
            let inset = if has_time { 78. } else { 18. };
            if has_time {
                draw_text(&mut frame, f, rows.clock, 10.8 * scale, ((lw - 62.) * scale) as i32,
                    ((cy + 3.8) * scale) as i32, scale_rgb((155, 165, 173), alpha_f));
            }
            let max_w = (lw - inset - content_x).max(60.0) * scale;
            let size = if r_idx == 3 { 12.2 * scale } else { 11.6 * scale };
            let flat = content.trim().replace('\n', "  ");
            let display = if flat.is_empty() {
                if active { format!("{phase}…") } else { "—".into() }
            } else {
                truncate_head(&flat, f, size, max_w)
            };
            let col = if active {
                scale_rgb((233, 237, 245), alpha_f)
            } else if flat.is_empty() {
                scale_rgb((90, 90, 98), alpha_f)
            } else {
                scale_rgb(text_rgb, alpha_f)
            };
            draw_text(
                &mut frame,
                f,
                &display,
                size,
                (content_x * scale) as i32,
                ((cy + 4.0) * scale) as i32,
                col,
            );
        }
    }

    // Individually expanded row drawer (rendered softly inline right beneath the clicked row!)
    if let Some(er) = expanded_row {
        if extra_h > 6.0 {
            let (dy0, dy1) = g.detail_y;
            let drawer_h = (dy1 - dy0 - 4.0).max(8.0);
            paint.set_color(Color::from_rgba8(255, 255, 255, (14.0 * alpha_f) as u8));
            if let Some(box_p) = rounded_rect(12.0, dy0 + 1.0, lw - 24.0, drawer_h, 8.0) {
                frame.fill_path(&box_p, &paint, FillRule::Winding, transform, None);
            }
            if let Some(f) = regular {
                let lines = expanded_detail_lines(er, rows, Some(f), scale);
                let px = 11.5 * scale;
                let col = match er {
                    1 => scale_rgb((186, 186, 196), alpha_f),
                    2 => scale_rgb((196, 224, 220), alpha_f),
                    _ => scale_rgb((240, 240, 246), alpha_f),
                };
                for (i, line) in lines.iter().enumerate() {
                    let ly = dy0 + EXPAND_PAD_TOP + 12.0 + (i as f32) * EXPAND_LINE_H;
                    if ly + 3.0 > dy1 {
                        break;
                    }
                    draw_text(
                        &mut frame,
                        f,
                        line,
                        px,
                        (18.0 * scale) as i32,
                        (ly * scale) as i32,
                        col,
                    );
                }
            }
        }
    }

    // Keep the transcript, Stop and the timestamped reply available throughout the transition.
    let strength = rows.flash.map_or(0., |(_, a)| a) * alpha_f;
    if let Some((text, _)) = rows.flash {
        if let Some(f) = bold.or(regular) {
            let top = g.row_y[1].0;
            let bottom = if rows.output.is_empty() { g.row_y[3].1 } else { g.row_y[2].1 };
            let cover = rounded_rect(6., top, lw - 12., bottom - top, 10.)?;
            paint.set_color(Color::from_rgba8(0, 0, 0, (strength * 255.) as u8));
            frame.fill_path(&cover, &paint, FillRule::Winding, transform, None);
            let size = 19. * scale;
            let title = truncate_head(text, f, size, (lw - 50.) * scale);
            let width: f32 = title.chars().map(|c| advance(f.metrics(c, size).advance_width, size)).sum();
            let mut layer = Pixmap::new(w as u32, (36. * scale).ceil() as u32)?;
            draw_text(&mut layer, f, &title, size, ((w - width) * 0.5) as i32,
                (24. * scale) as i32, (246, 246, 248));
            let y = ((top + bottom) * 0.5 - 18. + (1. - strength) * 4.) * scale;
            let blur = (1. - strength) * 4. * scale;
            // A small, separable blur on the title only, never on the live controls.
            if blur >= 0.6 {
                for horizontal in [true, false] {
                    let src = layer.clone();
                    layer.fill(Color::TRANSPARENT);
                    for (k, weight) in [0.06, 0.24, 0.40, 0.24, 0.06].into_iter().enumerate() {
                        let delta = ((k as f32 - 2.) * blur * 0.65).round() as i32;
                        let (dx, dy) = if horizontal { (delta, 0) } else { (0, delta) };
                        layer.draw_pixmap(dx, dy, src.as_ref(), &PixmapPaint {
                            opacity: weight, blend_mode: tiny_skia::BlendMode::Plus, ..Default::default()
                        }, Transform::identity(), None);
                    }
                }
            }
            frame.draw_pixmap(0, y.round() as i32, layer.as_ref(), &PixmapPaint {
                opacity: strength, ..Default::default()
            }, Transform::identity(), None);
        }
    }
    Some(frame)
}

#[test]
fn action_flash_holds_through_a_burst_and_fades_out() {
    assert_eq!(flash_strength(0., 0.), 0.);
    assert_eq!(flash_strength(0.5, 0.5), 1.);
    assert_eq!(flash_strength(4., 0.01), 1.);
    assert_eq!(flash_strength(4., 2.), 0.);
}

#[test]
fn compact_notch_prioritizes_cli_startup_speaking_and_active_phases() {
    let base = NotchRows {
        flash: None,
        activity: Activity::Idle,
        clock: "",
        seconds: 0.25,
        speech: "",
        thinking: "",
        tools: "",
        tool_history: &[],
        output: "",
        show_compact_output: false,
        partial: "",
        network_badge: None,
        cli_startup: None,
        speaking: false,
        compact: true,
        running: false,
        listening: true,
        dictating: false,
    };
    let (p, lbl, _) = resolve_compact_phase(&base);
    assert!(p == CompactPhase::Listening && lbl == "Listening");

    assert_eq!(resolve_compact_phase(&NotchRows { listening: false, ..base }).1, "Muted");
    assert_eq!(resolve_compact_phase(&NotchRows { dictating: true, ..base }).1, "Dictating");
    let retry = NotchRows {
        running: true,
        activity: Activity::Thinking,
        network_badge: Some("Offline - retrying 1/3"),
        ..base
    };
    assert_eq!(resolve_compact_phase(&retry).1, "Offline - retrying 1/3");

    let speaking = NotchRows {
        speaking: true,
        speech: "open youtube",
        ..base
    };
    let (p, lbl, sub) = resolve_compact_phase(&speaking);
    assert!(p == CompactPhase::Speaking && lbl == "Speaking" && sub == "open youtube");

    let cli_boot = NotchRows {
        cli_startup: Some("Starting agy acp…"),
        activity: Activity::StartingCli,
        ..base
    };
    let (p, lbl, sub) = resolve_compact_phase(&cli_boot);
    assert!(p == CompactPhase::StartingCli && lbl == "Starting agy acp…" && sub == "First start");

    let acting = NotchRows {
        running: true,
        activity: Activity::Acting,
        flash: Some(("Clicking Search", 1.0)),
        ..base
    };
    let (p, lbl, sub) = resolve_compact_phase(&acting);
    assert!(p == CompactPhase::Acting && lbl == "Acting" && sub == "Clicking Search");
}

#[test]
fn compact_output_drawer_expands_hides_and_reappears_on_new_output() {
    let t1 = Instant::now();
    // 1. Agent publishes first reply -> drawer expands
    assert!(is_compact_output_visible("Calculator shows 100.", Some(t1), None));
    assert!(compact_output_target_h("Calculator shows 100.", true, None, 1.0) >= 34.0);

    // 2. User reads and clicks Hide -> that output stays hidden
    assert!(!is_compact_output_visible("Calculator shows 100.", Some(t1), Some(t1)));
    assert_eq!(compact_output_target_h("Calculator shows 100.", false, None, 1.0), 0.0);

    // 3. Agent publishes a brand-new output -> drawer automatically re-expands with new output!
    let t2 = t1 + Duration::from_millis(50);
    assert!(is_compact_output_visible("Opened YouTube and navigated to MrBeast.", Some(t2), Some(t1)));
    // 4. Replacing an unhidden output stays visible immediately
    assert!(is_compact_output_visible("New replacement output.", Some(t2), None));
    // 5. Cancellation notices never pop open a sticky output drawer
    assert!(!is_compact_output_visible("Cancelled by user.", Some(t2), None));
}

fn scale_rgb(rgb: (u8, u8, u8), a: f32) -> (u8, u8, u8) {
    (
        (rgb.0 as f32 * a) as u8,
        (rgb.1 as f32 * a) as u8,
        (rgb.2 as f32 * a) as u8,
    )
}

fn truncate_tail(text: &str, f: &Font, size: f32, max_w: f32) -> String {
    let mut width = 0.0;
    let mut start = 0usize;
    for (idx, ch) in text.char_indices().rev() {
        width += advance(f.metrics(ch, size).advance_width, size);
        if width > max_w {
            start = idx + ch.len_utf8();
            if let Some(boundary) = text[start..].find(char::is_whitespace) {
                if boundary < 16 {
                    start += boundary + 1;
                }
            }
            break;
        }
    }
    if start == 0 {
        text.to_string()
    } else {
        format!("…{}", text[start..].trim_start())
    }
}

fn truncate_head(text: &str, f: &Font, size: f32, max_w: f32) -> String {
    let ellipsis_w = advance(f.metrics('…', size).advance_width, size);
    let mut width = 0.0;
    let mut cut = None;
    for (idx, ch) in text.char_indices() {
        let cw = advance(f.metrics(ch, size).advance_width, size);
        if width + cw + ellipsis_w > max_w {
            cut = Some(idx);
            break;
        }
        width += cw;
    }
    match cut {
        None => text.to_string(),
        Some(idx) => format!("{}…", text[..idx].trim_end()),
    }
}

fn wrap_text_lines(
    text: &str,
    font: Option<&Font>,
    size: f32,
    max_w: f32,
    max_lines: usize,
) -> Vec<String> {
    let measure = |s: &str| -> f32 {
        match font {
            Some(f) => s.chars().map(|c| advance(f.metrics(c, size).advance_width, size)).sum(),
            None => s.chars().count() as f32 * (size * 0.55),
        }
    };
    let mut out: Vec<String> = Vec::new();
    for para in text.lines() {
        let words: Vec<&str> = para.split_whitespace().collect();
        if words.is_empty() {
            continue;
        }
        let mut line = String::new();
        for word in words {
            let candidate = if line.is_empty() {
                word.to_string()
            } else {
                format!("{} {}", line, word)
            };
            if measure(&candidate) <= max_w || line.is_empty() {
                line = candidate;
            } else {
                out.push(line);
                if out.len() >= max_lines {
                    if let Some(last) = out.last_mut() {
                        if !last.ends_with('…') {
                            last.push('…');
                        }
                    }
                    return out;
                }
                line = word.to_string();
            }
        }
        if !line.is_empty() {
            out.push(line);
            if out.len() >= max_lines {
                return out;
            }
        }
    }
    out
}

/// A free-floating capsule. The window sits a little below the screen edge.
fn notch_path(w: f32, h: f32, radius: f32) -> Option<tiny_skia::Path> {
    // Half a point of margin keeps the edge line inside the window.
    rounded_rect(1., 1., w - 2., h - 2., radius)
}

fn rounded_rect(x: f32, y: f32, w: f32, h: f32, r: f32) -> Option<tiny_skia::Path> {
    let r = r.min(w * 0.5).min(h * 0.5);
    let mut pb = PathBuilder::new();
    pb.move_to(x + r, y);
    pb.line_to(x + w - r, y);
    pb.quad_to(x + w, y, x + w, y + r);
    pb.line_to(x + w, y + h - r);
    pb.quad_to(x + w, y + h, x + w - r, y + h);
    pb.line_to(x + r, y + h);
    pb.quad_to(x, y + h, x, y + h - r);
    pb.line_to(x, y + r);
    pb.quad_to(x, y, x + r, y);
    pb.close();
    pb.finish()
}

fn present_layered(hwnd: HWND, screen_x: i32, screen_y: i32, pixmap: &Pixmap) {
    let w = pixmap.width() as i32;
    let h = pixmap.height() as i32;
    unsafe {
        let mem_dc = CreateCompatibleDC(None);
        if mem_dc.is_invalid() {
            return;
        }
        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w,
                biHeight: -h,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits_ptr: *mut core::ffi::c_void = std::ptr::null_mut();
        let Ok(hbmp) = CreateDIBSection(mem_dc, &bmi, DIB_RGB_COLORS, &mut bits_ptr, None, 0)
        else {
            let _ = DeleteDC(mem_dc);
            return;
        };
        let src = pixmap.data();
        let dst = std::slice::from_raw_parts_mut(bits_ptr as *mut u8, (w * h * 4) as usize);
        for (s, d) in src.chunks_exact(4).zip(dst.chunks_exact_mut(4)) {
            d[0] = s[2];
            d[1] = s[1];
            d[2] = s[0];
            d[3] = s[3];
        }
        let old = SelectObject(mem_dc, hbmp);
        let dst_pt = POINT { x: screen_x, y: screen_y };
        let size = SIZE { cx: w, cy: h };
        let src_pt = POINT { x: 0, y: 0 };
        let blend = BLENDFUNCTION {
            BlendOp: AC_SRC_OVER as u8,
            BlendFlags: 0,
            SourceConstantAlpha: 255,
            AlphaFormat: AC_SRC_ALPHA as u8,
        };
        let _ = UpdateLayeredWindow(
            hwnd,
            None,
            Some(&dst_pt),
            Some(&size),
            mem_dc,
            Some(&src_pt),
            COLORREF(0),
            Some(&blend),
            ULW_ALPHA,
        );
        let _ = SetWindowPos(
            hwnd,
            HWND_TOPMOST,
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW,
        );
        let _ = SelectObject(mem_dc, old);
        let _ = DeleteObject(hbmp);
        let _ = DeleteDC(mem_dc);
    }
}

fn parse_hotkey(spec: &str) -> Result<(HOT_KEY_MODIFIERS, u32)> {
    let mut mods = HOT_KEY_MODIFIERS(0);
    let mut key = None;
    for part in spec.split('+').map(|s| s.trim().to_ascii_uppercase()) {
        let modifier = match part.as_str() {
            "ALT" => MOD_ALT,
            "CTRL" | "CONTROL" => MOD_CONTROL,
            "SHIFT" => MOD_SHIFT,
            s => {
                anyhow::ensure!(key.is_none(), "Use only one key with the modifiers");
                key = Some(match s {
                    "SPACE" => VK_SPACE.0 as u32,
                    s if s.len() == 1 && s.as_bytes()[0].is_ascii_alphanumeric() => {
                        s.as_bytes()[0] as u32
                    }
                    s if s.starts_with('F') => {
                        let f = s[1..].parse::<u32>().unwrap_or_default();
                        anyhow::ensure!(
                            (1..=24).contains(&f) && f != 12,
                            "Choose F1–F11 or F13–F24"
                        );
                        0x70 + f - 1
                    }
                    _ => {
                        return Err(anyhow!(
                            "Use Ctrl, Shift or Alt with Space, a letter, number or function key"
                        ))
                    }
                });
                continue;
            }
        };
        anyhow::ensure!(mods.0 & modifier.0 == 0, "Remove the duplicate modifier");
        mods |= modifier;
    }
    anyhow::ensure!(mods.0 != 0, "Include Ctrl, Alt or Shift");
    Ok((mods, key.ok_or_else(|| anyhow!("Add a key such as Space"))?))
}

pub fn registered() -> bool {
    ACTIVE_KEY.load(Ordering::Acquire) != 0
}

pub fn rebind(previous: &str, requested: &str) -> Result<()> {
    let (mods, key) = parse_hotkey(requested)?;
    if registered() && parse_hotkey(previous).ok() == Some((mods, key)) {
        return Ok(());
    }
    let raw = NOTCH_HWND.load(Ordering::Acquire);
    anyhow::ensure!(raw != 0, "The notch is still starting");
    let result = unsafe {
        windows::Win32::UI::WindowsAndMessaging::SendMessageW(
            HWND(raw as *mut _),
            REBIND,
            WPARAM(mods.0 as usize),
            LPARAM(key as isize),
        )
    };
    anyhow::ensure!(
        result.0 == 1,
        "Shortcut unavailable. Try a different combination."
    );
    Ok(())
}

#[test]
fn validate_shortcuts_without_silent_fallbacks() {
    assert_eq!(parse_hotkey(" Ctrl + alt + k ").unwrap(), (MOD_ALT | MOD_CONTROL, 75));
    assert_eq!(parse_hotkey("Shift+F9").unwrap().1, 0x78);
    for invalid in ["", "Alt", "A", "Alt+Shift+X+Y", "Ctrl+Ctrl+K", "Ctrl+F12", "Alt+Unknown"] {
        assert!(parse_hotkey(invalid).is_err());
    }
}

pub fn preview(path: &str) -> Result<()> {
    let regular = inter(false);
    let bold = inter(true);
    let levels = [
        0.1, 0.2, 0.45, 0.32, 0.9, 0.62, 0.25, 0.15, 0.72, 0.9, 0.52, 0.2, 0.16, 0.36, 0.21, 0.1,
    ];
    let history = vec![
        "Opening Paint".to_string(),
        "Drawing the roof and windows".to_string(),
    ];
    let rows = NotchRows {
        flash: None,
        activity: Activity::Idle,
        clock: "14:08:37",
        seconds: 0.35,
        speech: "Draw a house with a red roof",
        thinking: "Checking the roof and windows against the canvas.",
        tools: "Drawing the roof and windows",
        tool_history: &history,
        output: "Drew the house in Paint with a red roof and two windows.",
        show_compact_output: false,
        partial: "",
        network_badge: None,
        cli_startup: None,
        speaking: false,
        compact: false,
        running: false,
        listening: true,
        dictating: false,
    };
    // Render detailed 4-row preview
    paint_notch(
        1.0,
        0.0,
        1.5,
        &levels,
        &rows,
        None,
        None,
        false,
        false,
        false,
        regular,
        bold,
    )
    .ok_or_else(|| anyhow!("Could not paint notch"))?
    .save_png(path)?;

    for (activity, name) in [(Activity::Thinking, "thinking"), (Activity::Acting, "acting"),
        (Activity::Verifying, "verifying"), (Activity::Watching, "watching")] {
        let sample = NotchRows {
            flash: (activity == Activity::Acting).then_some(("Drawing the house", 1.)),
            activity, running: true, output: "", clock: "", thinking: "",
            tools: if activity == Activity::Watching { "Watching for changes…" } else { "Drawing the house…" },
            ..rows
        };
        paint_notch(1., 0., 1.5, &levels, &sample, None, None, false, false, false,
            regular, bold).ok_or_else(|| anyhow!("Could not paint activity"))?
            .save_png(format!("{}-{name}.png", path.trim_end_matches(".png")))?;
    }

    // Render sleek monotone Compact Notch previews (including expandable/hideable output drawer!)
    let stem = path.trim_end_matches(".png");
    let compact_samples = [
        (
            "compact-speaking",
            NotchRows {
                compact: true,
                speaking: true,
                listening: true,
                dictating: false,
                running: false,
                speech: "open youtube and go to mrbeast",
                output: "",
                ..rows
            },
            0.0,
        ),
        (
            "compact-listening",
            NotchRows {
                compact: true,
                speaking: false,
                listening: true,
                dictating: false,
                running: false,
                speech: "Listening…",
                output: "",
                ..rows
            },
            0.0,
        ),
        (
            "compact-starting-cli",
            NotchRows {
                compact: true,
                activity: Activity::StartingCli,
                cli_startup: Some("Starting agy acp…"),
                listening: false,
                dictating: false,
                running: false,
                output: "",
                ..rows
            },
            0.0,
        ),
        (
            "compact-offline",
            NotchRows {
                compact: true,
                running: true,
                listening: false,
                dictating: false,
                network_badge: Some("Offline - retrying 2/3"),
                ..rows
            },
            0.0,
        ),
        (
            "compact-thinking",
            NotchRows {
                partial: "actually, go back to the first tab",
                compact: true,
                activity: Activity::Thinking,
                running: true,
                output: "",
                ..rows
            },
            0.0,
        ),
        (
            "compact-acting",
            NotchRows {
                compact: true,
                activity: Activity::Acting,
                running: true,
                flash: Some(("Clicking Search", 1.0)),
                tools: "Clicking Search…",
                output: "",
                ..rows
            },
            0.0,
        ),
        (
            "compact-watching",
            NotchRows {
                compact: true,
                activity: Activity::Watching,
                running: true,
                tools: "Watching for changes…",
                output: "",
                ..rows
            },
            0.0,
        ),
        (
            "compact-output",
            NotchRows {
                compact: true,
                activity: Activity::Idle,
                running: false,
                listening: false,
                dictating: false,
                show_compact_output: true,
                output: "Calculator shows 25 × 4 = 100. Ready for your next command whenever you want.",
                ..rows
            },
            compact_output_target_h(
                "Calculator shows 25 × 4 = 100. Ready for your next command whenever you want.",
                true,
                regular,
                1.5,
            ),
        ),
    ];
    for (suffix, sample, eh) in compact_samples {
        paint_notch(1.0, eh, 1.5, &levels, &sample, None, None, false, false, false, regular, bold)
            .ok_or_else(|| anyhow!("Could not paint {suffix}"))?
            .save_png(format!("{stem}-{suffix}.png"))?;
    }

    // Also render expanded Row 4 (Output) preview alongside for visual verification!
    let extra = target_extra_height(Some(3), &rows, regular, 1.5);
    let exp_path = if let Some(stem) = path.strip_suffix(".png") {
        format!("{}-expanded.png", stem)
    } else {
        format!("{}-expanded.png", path)
    };
    paint_notch(
        1.0,
        extra,
        1.5,
        &levels,
        &rows,
        Some(3),
        Some(3),
        false,
        false,
        false,
        regular,
        bold,
    )
    .ok_or_else(|| anyhow!("Could not paint expanded notch"))?
    .save_png(&exp_path)?;
    Ok(())
}
