use anyhow::{anyhow, Result};
use parking_lot::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use windows::Win32::Foundation::{HWND, LPARAM, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::ScreenToClient;
use windows::Win32::System::Threading::{AttachThreadInput, GetCurrentThreadId};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    MapVirtualKeyW, SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBDINPUT,
    KEYEVENTF_EXTENDEDKEY, KEYEVENTF_KEYUP, KEYEVENTF_UNICODE, MAPVK_VK_TO_VSC,
    MOUSEEVENTF_ABSOLUTE, MOUSEEVENTF_HWHEEL, MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP,
    MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP, MOUSEEVENTF_MOVE, MOUSEEVENTF_RIGHTDOWN,
    MOUSEEVENTF_RIGHTUP, MOUSEEVENTF_VIRTUALDESK, MOUSEEVENTF_WHEEL, MOUSEINPUT, VIRTUAL_KEY, VK_ADD, VK_BACK, VK_CONTROL, VK_DECIMAL,
    VK_DELETE, VK_DIVIDE, VK_DOWN, VK_END, VK_ESCAPE, VK_F1, VK_F10, VK_F11, VK_F12, VK_F2,
    VK_F3, VK_F4, VK_F5, VK_F6, VK_F7, VK_F8, VK_F9, VK_HOME, VK_INSERT, VK_LEFT, VK_LWIN,
    VK_MENU, VK_MEDIA_NEXT_TRACK, VK_MEDIA_PLAY_PAUSE, VK_MEDIA_PREV_TRACK, VK_MULTIPLY, VK_NEXT,
    VK_NUMPAD0, VK_NUMPAD1, VK_NUMPAD2, VK_NUMPAD3, VK_NUMPAD4, VK_NUMPAD5, VK_NUMPAD6,
    VK_NUMPAD7, VK_NUMPAD8, VK_NUMPAD9, VK_OEM_1, VK_OEM_2, VK_OEM_3, VK_OEM_4, VK_OEM_5,
    VK_OEM_6, VK_OEM_7, VK_OEM_COMMA, VK_OEM_MINUS, VK_OEM_PERIOD, VK_OEM_PLUS, VK_PRIOR,
    VK_RETURN, VK_RIGHT, VK_SHIFT, VK_SPACE, VK_SUBTRACT, VK_TAB, VK_UP, VK_VOLUME_DOWN,
    VK_VOLUME_MUTE, VK_VOLUME_UP,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AllowSetForegroundWindow, BringWindowToTop, GetAncestor, GetClassNameW, GetCursorPos,
    GetForegroundWindow, GetSystemMetrics, GetWindowRect, GetWindowThreadProcessId, IsIconic,
    PostMessageW, SetCursorPos, SetForegroundWindow, SetWindowPos, ShowWindow, WindowFromPoint,
    ASFW_ANY, GA_ROOT, HWND_NOTOPMOST, HWND_TOP, HWND_TOPMOST, SM_CXVIRTUALSCREEN,
    SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN, SWP_NOACTIVATE, SWP_NOMOVE,
    SWP_NOSIZE, SWP_SHOWWINDOW, SW_MAXIMIZE, SW_MINIMIZE, SW_RESTORE, SW_SHOW, SW_SHOWNOACTIVATE,
    WM_CLOSE,
};

static SYNTHETIC_POINTER_ACTIVE: AtomicBool = AtomicBool::new(false);
static SYNTHETIC_ESCAPE_UNTIL_MS: AtomicU64 = AtomicU64::new(0);
static BATCH_CURSOR_STATE: Mutex<Option<(usize, Option<POINT>)>> = Mutex::new(None);
/// Global registry of every key and mouse button currently held by Zdive so emergency Stop,
/// Esc, focus loss, timeout, or errors release ALL physical inputs in <1ms.
static HELD_KEYS: Mutex<Vec<u16>> = Mutex::new(Vec::new());
static HELD_BUTTONS: Mutex<Vec<MouseButton>> = Mutex::new(Vec::new());

fn track_key_down(vk: VIRTUAL_KEY) {
    let mut g = HELD_KEYS.lock();
    if !g.contains(&vk.0) {
        g.push(vk.0);
    }
}

fn untrack_key(vk: VIRTUAL_KEY) {
    HELD_KEYS.lock().retain(|&k| k != vk.0);
}

fn track_button_down(btn: MouseButton) {
    let mut g = HELD_BUTTONS.lock();
    if !g.contains(&btn) {
        g.push(btn);
    }
}

fn untrack_button(btn: MouseButton) {
    HELD_BUTTONS.lock().retain(|&b| b != btn);
}

/// Returns `(held_keys, held_mouse_buttons)` currently tracked as pressed by Dive.
pub fn held_inputs_count() -> (usize, usize) {
    (HELD_KEYS.lock().len(), HELD_BUTTONS.lock().len())
}

/// Immediately releases EVERY key and mouse button Dive currently holds (<1 ms, never blocked
/// by cursor animation). Safe to call from Stop, Esc, focus-loss, timeout, or drop paths.
pub fn emergency_release_all_inputs() -> (usize, usize) {
    let keys: Vec<u16> = HELD_KEYS.lock().drain(..).collect();
    let buttons: Vec<MouseButton> = HELD_BUTTONS.lock().drain(..).collect();

    let mut inputs = Vec::with_capacity(keys.len() + buttons.len());
    for btn in buttons.iter().rev() {
        let (_, up) = btn.down_up_flags();
        inputs.push(mouse_button_input(up));
    }
    for &vk in keys.iter().rev() {
        inputs.push(vk_input(VIRTUAL_KEY(vk), true));
    }
    if !inputs.is_empty() {
        let _ = send_inputs(&inputs);
    }
    (keys.len(), buttons.len())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum EaseCurve {
    #[default]
    Linear,
    EaseInOut,
}

impl EaseCurve {
    pub fn from_str_loose(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "ease_in_out" | "ease-in-out" | "smooth" | "cubic" => Self::EaseInOut,
            _ => Self::Linear,
        }
    }

    pub fn eval(self, t: f64) -> f64 {
        let t = t.clamp(0.0, 1.0);
        match self {
            Self::Linear => t,
            Self::EaseInOut => {
                if t < 0.5 {
                    4.0 * t * t * t
                } else {
                    1.0 - (-2.0 * t + 2.0).powi(3) / 2.0
                }
            }
        }
    }
}

/// Enforces pointer-independent mode cleanly: never silently moves the
/// user's physical OS mouse when `pointer_independent_mode` is enabled.
pub fn ensure_foreground_pointer_allowed(pointer_independent_mode: bool, action: &str) -> Result<()> {
    if pointer_independent_mode {
        return Err(anyhow!(
            "Pointer-independent mode is enabled: '{}' requires moving the real Windows pointer. Enable foreground pointer gestures in Settings to allow it.",
            action
        ));
    }
    Ok(())
}

fn now_epoch_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// Returns `true` while Zdive itself is sending a synthetic `Escape` hotkey (plus a 180ms
/// settle window) so the Notch & Cursor emergency-cancel Escape pollers never self-cancel runs!
pub fn is_synthetic_escape_active() -> bool {
    now_epoch_ms() <= SYNTHETIC_ESCAPE_UNTIL_MS.load(Ordering::Acquire)
}

/// Returns `true` during synthetic save-restore pointer batches so the cursor overlay's
/// human-override detector never misinterprets our own synthetic click as user mouse motion.
pub fn is_synthetic_pointer_active() -> bool {
    SYNTHETIC_POINTER_ACTIVE.load(Ordering::Acquire)
}

/// Scoped cursor preservation across a multi-step batch (e.g. Blender `[click(viewport), hotkey("x"), hotkey("enter")]`).
/// Saves the user's physical OS cursor ONCE when entered, allows clicks inside the batch to keep
/// hover focus for subsequent hover-scoped hotkeys, and restores the user's exact physical cursor on drop!
pub struct BatchCursorScope {
    active: bool,
}

impl BatchCursorScope {
    pub fn enter() -> Self {
        let mut guard = BATCH_CURSOR_STATE.lock();
        match guard.as_mut() {
            Some((depth, _)) => {
                *depth += 1;
            }
            None => {
                let mut saved = POINT::default();
                let pt = unsafe { GetCursorPos(&mut saved).ok().map(|()| saved) };
                SYNTHETIC_POINTER_ACTIVE.store(true, Ordering::Release);
                *guard = Some((1, pt));
            }
        }
        Self { active: true }
    }
}

impl Drop for BatchCursorScope {
    fn drop(&mut self) {
        if !self.active {
            return;
        }
        let restore_pt = {
            let mut guard = BATCH_CURSOR_STATE.lock();
            if let Some((depth, pt)) = guard.as_mut() {
                if *depth > 1 {
                    *depth -= 1;
                    None
                } else {
                    let pt = *pt;
                    *guard = None;
                    SYNTHETIC_POINTER_ACTIVE.store(false, Ordering::Release);
                    pt
                }
            } else {
                None
            }
        };
        if let Some(saved) = restore_pt {
            unsafe {
                let _ = SetCursorPos(saved.x, saved.y);
            }
        }
    }
}

struct SyntheticPointerGuard;

impl SyntheticPointerGuard {
    fn enter() -> Self {
        SYNTHETIC_POINTER_ACTIVE.store(true, Ordering::Release);
        Self
    }
}

impl Drop for SyntheticPointerGuard {
    fn drop(&mut self) {
        if BATCH_CURSOR_STATE.lock().is_none() {
            SYNTHETIC_POINTER_ACTIVE.store(false, Ordering::Release);
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WindowAction {
    Focus,
    Minimize,
    Maximize,
    Restore,
    Close,
}

fn send_inputs(inputs: &[INPUT]) -> Result<()> {
    if inputs.is_empty() {
        return Ok(());
    }
    let sent = unsafe { SendInput(inputs, std::mem::size_of::<INPUT>() as i32) };
    if sent == 0 {
        return Err(anyhow!("SendInput returned 0 (input may be blocked by UIPI/elevated window)"));
    }
    Ok(())
}

/// Resolve a point against the observed application (including same-process Chromium/Win32 popups
/// and Windows shell taskbar/desktop surfaces).
struct PointerTarget {
    hwnd: HWND,
    is_shell_surface: bool,
}

fn is_windows_shell_surface(root: HWND) -> bool {
    if root.0.is_null() {
        return false;
    }
    let mut buf = [0u16; 128];
    let len = unsafe { GetClassNameW(root, &mut buf) };
    if len <= 0 {
        return false;
    }
    let cls = String::from_utf16_lossy(&buf[..len as usize]);
    matches!(
        cls.as_str(),
        "Shell_TrayWnd"
            | "Shell_SecondaryTrayWnd"
            | "NotifyIconOverflowWindow"
            | "TopLevelWindowForOverflowXamlIsland"
            | "Progman"
            | "WorkerW"
    )
}

fn packed(x: i32, y: i32) -> Result<LPARAM> {
    let (x, y) = (i16::try_from(x)?, i16::try_from(y)?);
    Ok(LPARAM((x as u16 as isize) | ((y as u16 as isize) << 16)))
}

fn same_process_hwnd(a: HWND, b: HWND) -> bool {
    if a.0.is_null() || b.0.is_null() {
        return false;
    }
    let mut pid_a = 0u32;
    let mut pid_b = 0u32;
    unsafe {
        GetWindowThreadProcessId(a, Some(&mut pid_a));
        GetWindowThreadProcessId(b, Some(&mut pid_b));
    }
    pid_a != 0 && pid_a == pid_b
}

impl PointerTarget {
    fn at(expected: isize, x: i32, y: i32) -> Result<Self> {
        Self::at_with_shell(expected, x, y, false)
    }

    fn at_with_shell(expected: isize, x: i32, y: i32, allow_shell: bool) -> Result<Self> {
        unsafe {
            let hwnd = WindowFromPoint(POINT { x, y });
            if hwnd.0.is_null() {
                return Err(anyhow!("Point ({x},{y}) is outside any visible window."));
            }
            let root = GetAncestor(hwnd, GA_ROOT);
            let shell = is_windows_shell_surface(root);
            if expected != 0 {
                let expected_hwnd = HWND(expected as *mut core::ffi::c_void);
                if root.0 as isize != expected
                    && !same_process_hwnd(root, expected_hwnd)
                    && !(allow_shell && shell)
                {
                    let mut r = RECT::default();
                    let bounds_hint = if GetWindowRect(expected_hwnd, &mut r).is_ok() {
                        format!(" [{},{}..{},{}]", r.left, r.top, r.right, r.bottom)
                    } else {
                        String::new()
                    };
                    return Err(anyhow!(
                        "Point ({x},{y}) is outside the observed window{bounds_hint} or obscured. Use coordinates strictly inside the window bounds or refresh the UI."
                    ));
                }
            }
            Ok(Self {
                hwnd,
                is_shell_surface: shell,
            })
        }
    }

    #[allow(dead_code)]
    fn client(&self, x: i32, y: i32) -> Result<LPARAM> {
        let mut point = POINT { x, y };
        unsafe {
            ScreenToClient(self.hwnd, &mut point).ok()?;
        }
        packed(point.x, point.y)
    }

    #[allow(dead_code)]
    fn post(&self, msg: u32, keys: usize, point: LPARAM) -> Result<()> {
        unsafe {
            PostMessageW(self.hwnd, msg, WPARAM(keys), point)?;
        }
        Ok(())
    }
}

/// Use a separate touch contact for browser canvases that ignore window messages.
/// Keep the up event synchronous so cancellation cannot strand a contact.
pub fn window_tap(window: isize, x: i32, y: i32) -> Result<()> {
    use windows::Win32::UI::Input::Pointer::*;
    use windows::Win32::UI::WindowsAndMessaging::{PT_TOUCH, TOUCH_MASK_CONTACTAREA};
    static READY: std::sync::OnceLock<windows::core::Result<()>> = std::sync::OnceLock::new();
    READY.get_or_init(|| unsafe { InitializeTouchInjection(1, TOUCH_FEEDBACK_NONE) }).clone().map_err(|e| anyhow!("Touch initialization failed: {e}"))?;
    let target = PointerTarget::at(window, x, y)?;
    unsafe {
        if window == 0 || GetForegroundWindow().0 as isize != window
            || GetAncestor(target.hwnd, GA_ROOT).0 as isize != window
        {
            return Err(anyhow!("Target window changed before tap."));
        }
        let mut contact = POINTER_TOUCH_INFO {
            pointerInfo: POINTER_INFO {
                pointerType: PT_TOUCH,
                pointerId: 0,
                ptPixelLocation: POINT { x, y },
                pointerFlags: POINTER_FLAG_DOWN | POINTER_FLAG_INRANGE | POINTER_FLAG_INCONTACT,
                ..Default::default()
            },
            touchMask: TOUCH_MASK_CONTACTAREA,
            rcContact: RECT { left: x-2, right: x+2, top: y-2, bottom: y+2 },
            ..Default::default()
        };
        // Windows promotes a primary touch to a cursor update. Only undo that
        // promotion while the pointer still belongs to this contact.
        let mut before = POINT::default();
        GetCursorPos(&mut before)?;
        let _guard = SyntheticPointerGuard::enter();
        InjectTouchInput(&[contact]).map_err(|e| anyhow!("Touch down failed: {e}"))?;
        std::thread::sleep(Duration::from_millis(10));
        contact.pointerInfo.pointerFlags = POINTER_FLAG_UP;
        let up = InjectTouchInput(&[contact]);
        // Promotion happens asynchronously on the desktop input thread. Do not
        // overwrite a user movement to any point other than the injected tap.
        let until = std::time::Instant::now() + Duration::from_millis(120);
        loop {
            let mut after = POINT::default();
            GetCursorPos(&mut after)?;
            if (after.x - x).abs() <= 2 && (after.y - y).abs() <= 2 {
                SetCursorPos(before.x, before.y)?;
                break;
            }
            if after != before || std::time::Instant::now() >= until {
                break;
            }
            std::thread::sleep(Duration::from_millis(4));
        }
        up.map_err(|e| anyhow!("Touch up failed: {e}"))?;
    }
    Ok(())
}

/// Maps physical screen coordinates `(x, y)` (including negative multi-monitor coordinates!)
/// into Win32 `SendInput` virtual-desktop normalized `[0..=65535]` units.
fn normalize_virtual_desktop_xy(
    x: i32,
    y: i32,
    vx: i32,
    vy: i32,
    vw: i32,
    vh: i32,
) -> (i32, i32) {
    let denom_w = (vw.max(2) - 1) as f64;
    let denom_h = (vh.max(2) - 1) as f64;
    let nx = (((x - vx) as f64) * 65535.0 / denom_w)
        .round()
        .clamp(0.0, 65535.0) as i32;
    let ny = (((y - vy) as f64) * 65535.0 / denom_h)
        .round()
        .clamp(0.0, 65535.0) as i32;
    (nx, ny)
}

fn mouse_abs_input(x: i32, y: i32, extra_flags: windows::Win32::UI::Input::KeyboardAndMouse::MOUSE_EVENT_FLAGS) -> INPUT {
    let (vx, vy, vw, vh) = unsafe {
        (
            GetSystemMetrics(SM_XVIRTUALSCREEN),
            GetSystemMetrics(SM_YVIRTUALSCREEN),
            GetSystemMetrics(SM_CXVIRTUALSCREEN),
            GetSystemMetrics(SM_CYVIRTUALSCREEN),
        )
    };
    let (nx, ny) = normalize_virtual_desktop_xy(x, y, vx, vy, vw, vh);
    INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 {
            mi: MOUSEINPUT {
                dx: nx,
                dy: ny,
                mouseData: 0,
                dwFlags: MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK | extra_flags,
                time: 0,
                dwExtraInfo: 0,
            },
        },
    }
}

/// Dispatches a genuine Win32 hardware-level click at `(x, y)` so Chromium/Google Docs canvases,
/// Electron apps, Blender 3D viewports, and custom dropdown menus ALWAYS activate cleanly,
/// while atomically restoring the user's physical OS cursor back to its exact position!
/// When called inside a `BatchCursorScope`, restore is deferred until the batch finishes so
/// hover-scoped hotkeys (like Blender `X` / `Shift+A`) target the clicked panel reliably.
pub fn mouse_click(window: isize, x: i32, y: i32, right: bool, double: bool) -> Result<()> {
    let target = PointerTarget::at_with_shell(window, x, y, true)?;
    if window != 0 && !target.is_shell_surface {
        let _ = focus_window_by_hwnd(window);
    }
    let in_batch = BATCH_CURSOR_STATE.lock().is_some();
    let _guard = SyntheticPointerGuard::enter();
    let mut saved = POINT::default();
    let have_saved = !in_batch && unsafe { GetCursorPos(&mut saved).is_ok() };

    let (down, up) = if right {
        (MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP)
    } else {
        (MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP)
    };

    let mut events = Vec::with_capacity(if double { 5 } else { 3 });
    events.push(mouse_abs_input(x, y, Default::default()));
    events.push(mouse_abs_input(x, y, down));
    events.push(mouse_abs_input(x, y, up));
    if double {
        events.push(mouse_abs_input(x, y, down));
        events.push(mouse_abs_input(x, y, up));
    }
    send_inputs(&events)?;

    // Ultra-brief 2ms settle then immediately snap physical pointer back to the user's exact live
    // coordinates so the user can keep using their own mouse independently without feeling hijacked!
    if have_saved {
        std::thread::sleep(Duration::from_millis(2));
        let _ = send_inputs(&[mouse_abs_input(saved.x, saved.y, Default::default())]);
        unsafe {
            let _ = SetCursorPos(saved.x, saved.y);
        }
    }
    Ok(())
}

/// Moves hover focus to `(x, y)` during a hover-scoped hotkey (e.g. Blender `Shift+A` in 3D Viewport).
pub fn hover_point(window: isize, x: i32, y: i32) -> Result<()> {
    let _target = PointerTarget::at(window, x, y)?;
    if window != 0 {
        let _ = focus_window_by_hwnd(window);
    }
    send_inputs(&[mouse_abs_input(x, y, Default::default())])?;
    std::thread::sleep(Duration::from_millis(5));
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MouseButton {
    Left,
    Middle,
    Right,
}

impl MouseButton {
    pub fn from_str_loose(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "middle" | "mid" | "mmb" | "wheel" | "center" => Self::Middle,
            "right" | "rmb" => Self::Right,
            _ => Self::Left,
        }
    }

    pub fn label(&self) -> &'static str {
        match self {
            Self::Left => "left",
            Self::Middle => "middle",
            Self::Right => "right",
        }
    }

    fn down_up_flags(
        self,
    ) -> (
        windows::Win32::UI::Input::KeyboardAndMouse::MOUSE_EVENT_FLAGS,
        windows::Win32::UI::Input::KeyboardAndMouse::MOUSE_EVENT_FLAGS,
    ) {
        match self {
            Self::Left => (MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP),
            Self::Middle => (MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP),
            Self::Right => (MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP),
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct DragOptions<'a> {
    pub button: Option<MouseButton>,
    pub modifiers: Option<&'a str>,
    pub hold_ms: Option<u64>,
    pub step_ms: Option<u64>,
    pub steps: Option<i32>,
    /// Optional total timed duration (ms) for bounded eased drags.
    pub duration_ms: Option<u64>,
    /// Easing curve for timed drags (`Linear` or `EaseInOut`).
    pub easing: EaseCurve,
    /// Use pure relative `MOUSEEVENTF_MOVE` deltas while button is held (essential for
    /// Blender/3D viewport Continuous Grab orbit, pan, zoom, and camera rotation).
    pub relative: bool,
}

fn mouse_button_input(
    flag: windows::Win32::UI::Input::KeyboardAndMouse::MOUSE_EVENT_FLAGS,
) -> INPUT {
    INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 {
            mi: MOUSEINPUT {
                dx: 0,
                dy: 0,
                mouseData: 0,
                dwFlags: flag,
                time: 0,
                dwExtraInfo: 0,
            },
        },
    }
}

fn mouse_rel_move_input(dx: i32, dy: i32) -> INPUT {
    INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 {
            mi: MOUSEINPUT {
                dx,
                dy,
                mouseData: 0,
                dwFlags: MOUSEEVENTF_MOVE,
                time: 0,
                dwExtraInfo: 0,
            },
        },
    }
}

/// Splits a total `(dx, dy)` drag into `steps` integer relative deltas whose exact sum equals `(dx, dy)`.
pub fn compute_relative_drag_steps(total_dx: i32, total_dy: i32, steps: i32) -> Vec<(i32, i32)> {
    compute_eased_relative_steps(total_dx, total_dy, steps, EaseCurve::Linear)
}

/// Splits `(total_dx, total_dy)` along `easing` while preserving the EXACT integer total sum.
pub fn compute_eased_relative_steps(
    total_dx: i32,
    total_dy: i32,
    steps: i32,
    easing: EaseCurve,
) -> Vec<(i32, i32)> {
    let n = steps.max(1);
    let mut out = Vec::with_capacity(n as usize);
    let mut acc_x = 0i32;
    let mut acc_y = 0i32;
    for i in 1..=n {
        let u = easing.eval(i as f64 / n as f64);
        let target_x = if i == n {
            total_dx
        } else {
            ((total_dx as f64) * u).round() as i32
        };
        let target_y = if i == n {
            total_dy
        } else {
            ((total_dy as f64) * u).round() as i32
        };
        out.push((target_x - acc_x, target_y - acc_y));
        acc_x = target_x;
        acc_y = target_y;
    }
    out
}

struct ModifierReleaseGuard(Vec<VIRTUAL_KEY>);

impl Drop for ModifierReleaseGuard {
    fn drop(&mut self) {
        if !self.0.is_empty() {
            let ups: Vec<INPUT> = self.0.iter().rev().map(|&vk| {
                untrack_key(vk);
                vk_input(vk, true)
            }).collect();
            let _ = send_inputs(&ups);
        }
    }
}

struct MouseButtonReleaseGuard(
    Option<(MouseButton, windows::Win32::UI::Input::KeyboardAndMouse::MOUSE_EVENT_FLAGS)>,
);

impl MouseButtonReleaseGuard {
    fn release_now(&mut self) -> Result<()> {
        if let Some((btn, up_flag)) = self.0.take() {
            untrack_button(btn);
            send_inputs(&[mouse_button_input(up_flag)])?;
        }
        Ok(())
    }
}

impl Drop for MouseButtonReleaseGuard {
    fn drop(&mut self) {
        if let Some((btn, up_flag)) = self.0.take() {
            untrack_button(btn);
            let _ = send_inputs(&[mouse_button_input(up_flag)]);
        }
    }
}

pub fn mouse_drag(window: isize, fx: i32, fy: i32, tx: i32, ty: i32) -> Result<()> {
    mouse_drag_ext(window, fx, fy, tx, ty, &DragOptions::default())
}

/// Full-featured Win32 hardware hold-and-drag supporting Left/Middle/Right buttons, modifier
/// keys (`shift`, `ctrl`, `alt`), frame-paced holds, and Continuous-Grab-safe relative motion
/// (critical for Blender 3D Viewport orbit/pan/zoom and gizmo manipulation).
pub fn mouse_drag_ext(
    window: isize,
    fx: i32,
    fy: i32,
    tx: i32,
    ty: i32,
    opts: &DragOptions<'_>,
) -> Result<()> {
    mouse_drag_ext_tracked(window, fx, fy, tx, ty, opts, None)
}

pub fn mouse_drag_ext_tracked(
    window: isize,
    fx: i32,
    fy: i32,
    tx: i32,
    ty: i32,
    opts: &DragOptions<'_>,
    cursor: Option<&crate::CursorAnimator>,
) -> Result<()> {
    mouse_drag_cancellable(window, fx, fy, tx, ty, opts, cursor, || false)
}

/// Bounded, focus-monitored, cancellable drag gesture with tracked input cleanup.
pub fn mouse_drag_cancellable<F: Fn() -> bool>(
    window: isize,
    fx: i32,
    fy: i32,
    tx: i32,
    ty: i32,
    opts: &DragOptions<'_>,
    cursor: Option<&crate::CursorAnimator>,
    cancelled: F,
) -> Result<()> {
    let button = opts.button.unwrap_or(MouseButton::Left);
    let use_relative = opts.relative || button == MouseButton::Middle;
    let _start = PointerTarget::at(window, fx, fy)?;
    if !use_relative && button == MouseButton::Left {
        let _end = PointerTarget::at(window, tx, ty)?;
    }
    if window != 0 {
        let _ = focus_window_by_hwnd(window);
    }

    let mod_vks: Vec<VIRTUAL_KEY> = match opts.modifiers.map(str::trim).filter(|s| !s.is_empty()) {
        Some(m) => parse_hotkey_vks(m)?,
        None => Vec::new(),
    };

    let in_batch = BATCH_CURSOR_STATE.lock().is_some();
    let _guard = SyntheticPointerGuard::enter();
    let mut saved = POINT::default();
    let have_saved = !in_batch && unsafe { GetCursorPos(&mut saved).is_ok() };

    let is_3d_or_mod = use_relative || button != MouseButton::Left || !mod_vks.is_empty();
    let hold_ms = opts
        .hold_ms
        .unwrap_or(if is_3d_or_mod { 36 } else { 14 })
        .clamp(6, 500);
    let dist = (((tx - fx) as f64).hypot((ty - fy) as f64)).max(1.0);
    let default_steps = if is_3d_or_mod {
        ((dist / 10.0).ceil() as i32).clamp(22, 48)
    } else {
        ((dist / 14.0).ceil() as i32).clamp(12, 36)
    };
    let steps = opts.steps.unwrap_or(default_steps).clamp(4, 120);
    let step_ms = if let Some(dur) = opts.duration_ms {
        (dur.clamp(20, 4000) / steps.max(1) as u64).clamp(2, 60)
    } else {
        opts.step_ms
            .unwrap_or(if is_3d_or_mod { 8 } else { 3 })
            .clamp(1, 50)
    };
    let (down_flag, up_flag) = button.down_up_flags();

    // 1. Move to start point & let target window register hover region / gizmo focus
    send_inputs(&[mouse_abs_input(fx, fy, Default::default())])?;
    unsafe {
        let _ = SetCursorPos(fx, fy);
    }
    std::thread::sleep(Duration::from_millis(if is_3d_or_mod { 18 } else { 8 }));

    // 2. Press optional modifiers (tracked + RAII guard guarantees release on error/cancel/focus-loss)
    let _mod_guard = if !mod_vks.is_empty() {
        for &vk in &mod_vks {
            track_key_down(vk);
        }
        let downs: Vec<INPUT> = mod_vks.iter().map(|&vk| vk_input(vk, false)).collect();
        send_inputs(&downs)?;
        std::thread::sleep(Duration::from_millis(16));
        ModifierReleaseGuard(mod_vks)
    } else {
        ModifierReleaseGuard(Vec::new())
    };

    // 3. Send PURE button-down event (not combined with MOVE) and track for emergency release
    track_button_down(button);
    send_inputs(&[mouse_button_input(down_flag)])?;
    let mut btn_guard = MouseButtonReleaseGuard(Some((button, up_flag)));
    std::thread::sleep(Duration::from_millis(hold_ms));

    // 4. Smoothly drag across intermediate steps with easing, cancellation, and focus-loss guard
    if use_relative {
        let deltas = compute_eased_relative_steps(tx - fx, ty - fy, steps, opts.easing);
        let (mut x, mut y) = (fx, fy);
        for (sdx, sdy) in deltas {
            if cancelled() {
                drop(btn_guard);
                drop(_mod_guard);
                return Err(anyhow!("Drag cancelled by user"));
            }
            if window != 0 && unsafe { GetForegroundWindow().0 as isize != window } {
                drop(btn_guard);
                drop(_mod_guard);
                return Err(anyhow!("Target window lost focus mid-drag; released held inputs"));
            }
            if sdx != 0 || sdy != 0 {
                send_inputs(&[mouse_rel_move_input(sdx, sdy)])?;
                x += sdx;
                y += sdy;
                if let Some(c) = cursor { c.follow(x, y); }
            }
            std::thread::sleep(Duration::from_millis(step_ms));
        }
    } else {
        for i in 1..=steps {
            if cancelled() {
                drop(btn_guard);
                drop(_mod_guard);
                return Err(anyhow!("Drag cancelled by user"));
            }
            if window != 0 && unsafe { GetForegroundWindow().0 as isize != window } {
                drop(btn_guard);
                drop(_mod_guard);
                return Err(anyhow!("Target window lost focus mid-drag; released held inputs"));
            }
            let u = opts.easing.eval(i as f64 / steps as f64);
            let ix = (fx as f64 + (tx - fx) as f64 * u).round() as i32;
            let iy = (fy as f64 + (ty - fy) as f64 * u).round() as i32;
            send_inputs(&[mouse_abs_input(ix, iy, Default::default())])?;
            if let Some(c) = cursor { c.follow(ix, iy); }
            std::thread::sleep(Duration::from_millis(step_ms));
        }
    }

    // 5. Dwell briefly so final frame processes, then send PURE button-up event
    std::thread::sleep(Duration::from_millis(if is_3d_or_mod { 24 } else { 10 }));
    btn_guard.release_now()?;
    std::thread::sleep(Duration::from_millis(if is_3d_or_mod { 16 } else { 10 }));
    drop(_mod_guard);

    if have_saved {
        let _ = send_inputs(&[mouse_abs_input(saved.x, saved.y, Default::default())]);
        unsafe {
            let _ = SetCursorPos(saved.x, saved.y);
        }
    }
    Ok(())
}

/// Bounded keyboard hold gesture (`duration_ms` clamped to `20..=5000` ms) with tracked
/// emergency release on completion, cancellation, focus loss, timeout, or error.
pub fn hold_key<F: Fn() -> bool>(
    window: isize,
    combo: &str,
    duration_ms: u64,
    cancelled: F,
) -> Result<u64> {
    let vks = parse_hotkey_vks(combo)?;
    let clamped = duration_ms.clamp(20, 5000);
    if window != 0 {
        let _ = focus_window_by_hwnd(window);
    }

    for &vk in &vks {
        track_key_down(vk);
    }
    let downs: Vec<INPUT> = vks.iter().map(|&vk| vk_input(vk, false)).collect();
    send_inputs(&downs)?;
    let _guard = ModifierReleaseGuard(vks);

    let started = std::time::Instant::now();
    let target = Duration::from_millis(clamped);
    while started.elapsed() < target {
        if cancelled() {
            return Err(anyhow!("hold_key cancelled by user; released held keys"));
        }
        if window != 0 && unsafe { GetForegroundWindow().0 as isize != window } {
            return Err(anyhow!("Target window lost focus during hold_key; released held keys"));
        }
        let rem = target.saturating_sub(started.elapsed());
        std::thread::sleep(rem.min(Duration::from_millis(12)));
    }
    Ok(started.elapsed().as_millis() as u64)
}

/// Smooth bounded relative mouse motion without holding a button (useful for 3D look/hover/camera).
pub fn relative_move<F: Fn() -> bool>(
    window: isize,
    dx: i32,
    dy: i32,
    duration_ms: u64,
    easing: EaseCurve,
    cancelled: F,
) -> Result<()> {
    if dx == 0 && dy == 0 {
        return Ok(());
    }
    if window != 0 {
        let _ = focus_window_by_hwnd(window);
    }
    let _guard = SyntheticPointerGuard::enter();
    let clamped = duration_ms.clamp(16, 4000);
    let steps = ((clamped / 8) as i32).clamp(4, 120);
    let step_ms = (clamped / steps as u64).clamp(2, 40);
    let deltas = compute_eased_relative_steps(dx, dy, steps, easing);
    for (sdx, sdy) in deltas {
        if cancelled() {
            return Err(anyhow!("relative_move cancelled by user"));
        }
        if window != 0 && unsafe { GetForegroundWindow().0 as isize != window } {
            return Err(anyhow!("Target window lost focus during relative_move"));
        }
        if sdx != 0 || sdy != 0 {
            send_inputs(&[mouse_rel_move_input(sdx, sdy)])?;
        }
        std::thread::sleep(Duration::from_millis(step_ms));
    }
    Ok(())
}

/// Full Windows OLE-compatible drag-and-drop across the same window OR two different windows
/// (e.g. grabbing a document from File Explorer and dropping it into Google Drive / Discord in
/// Chrome/Dia — even when both windows are overlapping/maximized!).
///
/// Raises `dst_hwnd` with `SWP_NOACTIVATE` *after* crossing Windows' `SM_CXDRAG` threshold so
/// Explorer keeps OLE `DoDragDrop` capture active while the destination window receives clean
/// `DragEnter`/`DragOver`/`Drop` events!
pub fn mouse_drag_drop(
    src_hwnd: isize,
    fx: i32,
    fy: i32,
    dst_hwnd: Option<isize>,
    tx: i32,
    ty: i32,
) -> Result<()> {
    mouse_drag_drop_tracked(src_hwnd, fx, fy, dst_hwnd, tx, ty, None)
}

pub fn mouse_drag_drop_tracked(
    src_hwnd: isize,
    fx: i32,
    fy: i32,
    dst_hwnd: Option<isize>,
    tx: i32,
    ty: i32,
    cursor: Option<&crate::CursorAnimator>,
) -> Result<()> {
    if src_hwnd != 0 {
        let _ = focus_window_by_hwnd(src_hwnd);
        std::thread::sleep(Duration::from_millis(35));
    }
    let in_batch = BATCH_CURSOR_STATE.lock().is_some();
    let _guard = SyntheticPointerGuard::enter();
    let mut saved = POINT::default();
    let have_saved = !in_batch && unsafe { GetCursorPos(&mut saved).is_ok() };

    // 1. Hover & grab the item cleanly (85ms press hold for Windows 11 Explorer DirectUIHWND)
    send_inputs(&[mouse_abs_input(fx, fy, Default::default())])?;
    std::thread::sleep(Duration::from_millis(18));
    send_inputs(&[mouse_abs_input(fx, fy, MOUSEEVENTF_LEFTDOWN)])?;
    std::thread::sleep(Duration::from_millis(85));

    // 2. Break Windows' SM_CXDRAG / SM_CYDRAG threshold (~24px over 6 steps) so File Explorer
    //    definitively initiates OLE SHDoDragDrop instead of a click or marquee box!
    let dx = (tx - fx) as f64;
    let dy = (ty - fy) as f64;
    let dist = dx.hypot(dy).max(1.0);
    let ux = dx / dist;
    let uy = dy / dist;
    let kick = 24.0f64.min(dist * 0.25).max(12.0);
    let mut cur_x = fx;
    let mut cur_y = fy;
    for i in 1..=6 {
        let step_d = kick * (i as f64 / 6.0);
        cur_x = (fx as f64 + ux * step_d).round() as i32;
        cur_y = (fy as f64 + uy * step_d).round() as i32;
        send_inputs(&[mouse_abs_input(cur_x, cur_y, Default::default())])?;
        if let Some(c) = cursor { c.follow(cur_x, cur_y); }
        std::thread::sleep(Duration::from_millis(10));
    }

    // 3. For cross-window drops, raise destination window to top WITHOUT breaking OLE drag capture!
    if let Some(dh_raw) = dst_hwnd.filter(|&h| h != 0 && h != src_hwnd) {
        let dh = HWND(dh_raw as *mut core::ffi::c_void);
        unsafe {
            if IsIconic(dh).as_bool() {
                let _ = ShowWindow(dh, SW_RESTORE);
            } else {
                let _ = ShowWindow(dh, SW_SHOWNOACTIVATE);
            }
            let _ = SetWindowPos(
                dh,
                HWND_TOPMOST,
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW,
            );
            let _ = SetWindowPos(
                dh,
                HWND_NOTOPMOST,
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW,
            );
            let _ = SetWindowPos(
                dh,
                HWND_TOP,
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW,
            );
        }
        std::thread::sleep(Duration::from_millis(60));
    }

    // 4. Smooth multi-monitor glide into destination (40 steps across large distances so DPI
    //    monitor crossings never skip Chromium's OLE IDropTarget::DragEnter!)
    let glide_steps = ((dist / 30.0).ceil() as i32).clamp(20, 44);
    for i in 1..=glide_steps {
        let t = i as f64 / glide_steps as f64;
        let ix = (cur_x as f64 + (tx - cur_x) as f64 * t).round() as i32;
        let iy = (cur_y as f64 + (ty - cur_y) as f64 * t).round() as i32;
        send_inputs(&[mouse_abs_input(ix, iy, Default::default())])?;
        if let Some(c) = cursor { c.follow(ix, iy); }
        std::thread::sleep(Duration::from_millis(5));
    }

    // 5. Dwell over drop zone + 3px nudge so Chromium/Excalidraw/Drive activates its drop overlay!
    std::thread::sleep(Duration::from_millis(150));
    send_inputs(&[mouse_abs_input(tx + 3, ty, Default::default())])?;
    std::thread::sleep(Duration::from_millis(40));
    send_inputs(&[mouse_abs_input(tx + 3, ty, MOUSEEVENTF_LEFTUP)])?;
    std::thread::sleep(Duration::from_millis(45));

    if have_saved {
        let _ = send_inputs(&[mouse_abs_input(saved.x, saved.y, Default::default())]);
        unsafe {
            let _ = SetCursorPos(saved.x, saved.y);
        }
    }
    Ok(())
}

/// Draws one or more multi-point freehand strokes or smooth Catmull-Rom curves on a canvas
/// (MS Paint, Excalidraw, Krita, Figma, etc.) inside a single atomic cursor-preserving batch.
pub fn mouse_draw_strokes(
    window: isize,
    strokes: &[Vec<(i32, i32)>],
    smooth: bool,
) -> Result<usize> {
    mouse_draw_strokes_tracked(window, strokes, smooth, None)
}

pub fn mouse_draw_strokes_tracked(
    window: isize,
    strokes: &[Vec<(i32, i32)>],
    smooth: bool,
    cursor: Option<&crate::CursorAnimator>,
) -> Result<usize> {
    draw_paced(window, strokes, smooth, cursor, false, || false)
}

pub fn draw_paced(
    window: isize,
    strokes: &[Vec<(i32, i32)>],
    smooth: bool,
    cursor: Option<&crate::CursorAnimator>,
    browser: bool,
    cancelled: impl Fn() -> bool,
) -> Result<usize> {
    if strokes.is_empty() {
        return Err(anyhow!("draw_strokes requires at least one stroke"));
    }
    if window != 0 {
        let _ = focus_window_by_hwnd(window);
    }
    let _batch = BatchCursorScope::enter();
    let mut drawn = 0usize;

    for raw in strokes {
        if cancelled() {return Err(anyhow!("Drawing cancelled"));}
        if raw.len() < 2 {
            continue;
        }
        let dense = if smooth && raw.len() >= 3 {
            catmull_rom_resample(raw, 14.0)
        } else {
            subdivide_polyline(raw, 16.0)
        };
        if dense.len() < 2 {
            continue;
        }
        let first = dense[0];
        let last = dense[dense.len() - 1];
        let _ = PointerTarget::at(window, first.0, first.1)?;

        send_inputs(&[mouse_abs_input(first.0, first.1, Default::default())])?;
        if let Some(c) = cursor { c.follow(first.0, first.1); }
        std::thread::sleep(Duration::from_millis(5));
        send_inputs(&[mouse_abs_input(first.0, first.1, MOUSEEVENTF_LEFTDOWN)])?;
        std::thread::sleep(Duration::from_millis(6));

        // One SendInput packet per stroke prevents physical mouse moves from being
        // interleaved between vertices. Keep each vertex visible to WM_MOUSEMOVE.
        use windows::Win32::UI::Input::KeyboardAndMouse::MOUSEEVENTF_MOVE_NOCOALESCE;
        let mut packet = Vec::with_capacity(dense.len() + 1);
        for &(px, py) in &dense[1..] {
            packet.push(mouse_abs_input(px, py, MOUSEEVENTF_MOVE_NOCOALESCE));
        }
        packet.push(mouse_abs_input(last.0, last.1, MOUSEEVENTF_LEFTUP));
        // Browser canvases coalesce pointer moves into animation frames. Preserve
        // corners and endpoints instead of delivering a whole path in one frame.
        let sent = if browser {
            packet.chunks(1).try_for_each(|sample| {
                if cancelled() {return Err(anyhow!("Drawing cancelled"));}
                send_inputs(sample)?;
                std::thread::sleep(Duration::from_millis(12));
                Ok::<(),anyhow::Error>(())
            })
        } else { send_inputs(&packet) };
        if let Err(err) = sent {
            let _ = send_inputs(&[mouse_abs_input(last.0, last.1, MOUSEEVENTF_LEFTUP)]);
            return Err(err);
        }
        if let Some(c) = cursor { c.follow(last.0, last.1); }
        std::thread::sleep(Duration::from_millis(10));
        drawn += 1;
    }
    if drawn == 0 {
        return Err(anyhow!("no valid strokes (>= 2 points) to draw"));
    }
    Ok(drawn)
}

/// Subdivides a polyline so consecutive points are spaced at most `max_step_px` apart.
pub fn subdivide_polyline(pts: &[(i32, i32)], max_step_px: f64) -> Vec<(i32, i32)> {
    if pts.len() < 2 {
        return pts.to_vec();
    }
    let step_px = max_step_px.max(4.0);
    let mut out = Vec::with_capacity(pts.len() * 2);
    out.push(pts[0]);
    for win in pts.windows(2) {
        let (x0, y0) = win[0];
        let (x1, y1) = win[1];
        let dist = ((x1 - x0) as f64).hypot((y1 - y0) as f64);
        let n = ((dist / step_px).ceil() as usize).clamp(1, 80);
        for i in 1..=n {
            let t = i as f64 / n as f64;
            let ix = (x0 as f64 + (x1 - x0) as f64 * t).round() as i32;
            let iy = (y0 as f64 + (y1 - y0) as f64 * t).round() as i32;
            if out.last().copied() != Some((ix, iy)) {
                out.push((ix, iy));
            }
        }
    }
    out
}

/// Smooth centripetal Catmull-Rom spline resampling for organic Paint/canvas strokes (clouds,
/// birds, hills, trees, waves, handwriting).
pub fn catmull_rom_resample(pts: &[(i32, i32)], spacing_px: f64) -> Vec<(i32, i32)> {
    if pts.len() < 3 {
        return subdivide_polyline(pts, spacing_px);
    }
    let step_px = spacing_px.max(4.0);
    let mut out = Vec::with_capacity(pts.len() * 6);
    out.push(pts[0]);
    let n = pts.len();
    for i in 0..(n - 1) {
        let p0 = if i == 0 { pts[0] } else { pts[i - 1] };
        let p1 = pts[i];
        let p2 = pts[i + 1];
        let p3 = if i + 2 >= n { pts[n - 1] } else { pts[i + 2] };
        let chord = ((p2.0 - p1.0) as f64).hypot((p2.1 - p1.1) as f64);
        let segs = ((chord / step_px).ceil() as usize).clamp(4, 32);
        for s in 1..=segs {
            let t = s as f64 / segs as f64;
            let t2 = t * t;
            let t3 = t2 * t;
            let eval = |a: i32, b: i32, c: i32, d: i32| -> i32 {
                let v = 0.5
                    * ((2.0 * b as f64)
                        + (-a as f64 + c as f64) * t
                        + (2.0 * a as f64 - 5.0 * b as f64 + 4.0 * c as f64 - d as f64) * t2
                        + (-a as f64 + 3.0 * b as f64 - 3.0 * c as f64 + d as f64) * t3);
                v.round() as i32
            };
            let pt = (eval(p0.0, p1.0, p2.0, p3.0), eval(p0.1, p1.1, p2.1, p3.1));
            if out.last().copied() != Some(pt) {
                out.push(pt);
            }
        }
    }
    out
}

/// Generates a closed smooth circle/ellipse polyline around `(cx, cy)`.
pub fn generate_ellipse_points(cx: i32, cy: i32, rx: i32, ry: i32, segments: usize) -> Vec<(i32, i32)> {
    let segs = segments.clamp(12, 96);
    (0..=segs)
        .map(|i| {
            let theta = 2.0 * std::f64::consts::PI * (i as f64) / (segs as f64);
            (
                (cx as f64 + (rx as f64) * theta.cos()).round() as i32,
                (cy as f64 + (ry as f64) * theta.sin()).round() as i32,
            )
        })
        .collect()
}

/// Generates an arc polyline from `start_deg` to `end_deg` (0° = right, 90° = down, -90° = up).
pub fn generate_arc_points(
    cx: i32,
    cy: i32,
    rx: i32,
    ry: i32,
    start_deg: f64,
    end_deg: f64,
    segments: usize,
) -> Vec<(i32, i32)> {
    let segs = segments.clamp(6, 72);
    let a0 = start_deg.to_radians();
    let a1 = end_deg.to_radians();
    (0..=segs)
        .map(|i| {
            let theta = a0 + (a1 - a0) * (i as f64) / (segs as f64);
            (
                (cx as f64 + (rx as f64) * theta.cos()).round() as i32,
                (cy as f64 + (ry as f64) * theta.sin()).round() as i32,
            )
        })
        .collect()
}

/// Generates a closed N-pointed star polyline around `(cx, cy)`.
pub fn generate_star_points(cx: i32, cy: i32, r_outer: i32, r_inner: i32, tips: usize) -> Vec<(i32, i32)> {
    let n = tips.clamp(3, 16);
    let total = n * 2;
    let mut pts = Vec::with_capacity(total + 1);
    for i in 0..=total {
        let r = if i % 2 == 0 { r_outer as f64 } else { r_inner as f64 };
        let theta = -std::f64::consts::FRAC_PI_2 + std::f64::consts::PI * (i as f64) / (n as f64);
        pts.push((
            (cx as f64 + r * theta.cos()).round() as i32,
            (cy as f64 + r * theta.sin()).round() as i32,
        ));
    }
    pts
}

/// Dispatches genuine Win32 hardware mouse-wheel scroll at `(x, y)` so Chromium (LinkedIn,
/// YouTube, Dia, Chrome), Electron, VS Code, and Blender scroll reliably even when the user's
/// physical cursor is on another monitor, while atomically restoring the physical cursor!
pub fn mouse_scroll(window: isize, (x, y): (i32, i32), direction: &str, ticks: i32) -> Result<()> {
    let _target = PointerTarget::at(window, x, y)?;
    if window != 0 {
        let _ = focus_window_by_hwnd(window);
    }
    let (wheel_flag, sign) = match direction {
        "up" => (MOUSEEVENTF_WHEEL, 1i32),
        "down" => (MOUSEEVENTF_WHEEL, -1i32),
        "left" => (MOUSEEVENTF_HWHEEL, -1i32),
        "right" => (MOUSEEVENTF_HWHEEL, 1i32),
        _ => return Err(anyhow!("Invalid scroll direction")),
    };
    let in_batch = BATCH_CURSOR_STATE.lock().is_some();
    let _guard = SyntheticPointerGuard::enter();
    let mut saved = POINT::default();
    let have_saved = !in_batch && unsafe { GetCursorPos(&mut saved).is_ok() };

    let delta = (sign * ticks.clamp(1, 100) * 120) as u32;
    let wheel_input = INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 {
            mi: MOUSEINPUT {
                dx: 0,
                dy: 0,
                mouseData: delta,
                dwFlags: wheel_flag,
                time: 0,
                dwExtraInfo: 0,
            },
        },
    };
    // Atomic single-syscall move -> wheel -> restore in <0.1ms so the user's physical mouse
    // cursor never visibly jumps or gets pulled away while scrolling!
    if have_saved {
        send_inputs(&[
            mouse_abs_input(x, y, Default::default()),
            wheel_input,
            mouse_abs_input(saved.x, saved.y, Default::default()),
        ])?;
        unsafe {
            let _ = SetCursorPos(saved.x, saved.y);
        }
    } else {
        send_inputs(&[mouse_abs_input(x, y, Default::default()), wheel_input])?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn signed_monitor_coordinates_round_trip() {
        let v = packed(-381, -2171).unwrap().0;
        assert_eq!((v as i16, (v >> 16) as i16), (-381, -2171));
        assert!(packed(65536, 0).is_err());
    }

    #[test]
    fn normalizes_negative_upper_monitor_coordinates() {
        // Virtual desktop: [-381, -2160] size 3840 x 4320 (4K monitor stacked above primary)
        let (nx, ny) = normalize_virtual_desktop_xy(1539, -1080, -381, -2160, 3840, 4320);
        assert!((nx - 32768).abs() <= 20, "nx={nx}");
        assert!((ny - 16384).abs() <= 20, "ny={ny}");
        let (nx0, ny0) = normalize_virtual_desktop_xy(-381, -2160, -381, -2160, 3840, 4320);
        assert_eq!((nx0, ny0), (0, 0));
    }

    #[test]
    fn parses_oem_punctuation_and_blender_numpad_hotkeys() {
        assert_eq!(parse_hotkey_vks("ctrl+shift+[").unwrap(), vec![VK_CONTROL, VK_SHIFT, VK_OEM_4]);
        assert_eq!(parse_hotkey_vks("ctrl+shift+]").unwrap(), vec![VK_CONTROL, VK_SHIFT, VK_OEM_6]);
        assert_eq!(parse_hotkey_vks("ctrl++").unwrap(), vec![VK_CONTROL, VK_OEM_PLUS]);
        assert_eq!(parse_hotkey_vks("ctrl+-").unwrap(), vec![VK_CONTROL, VK_OEM_MINUS]);
        assert_eq!(parse_hotkey_vks("numpad7").unwrap(), vec![VK_NUMPAD7]);
        assert_eq!(parse_hotkey_vks("shift+a").unwrap(), vec![VK_SHIFT, VIRTUAL_KEY(b'A' as u16)]);
    }

    #[test]
    fn parses_mouse_buttons_and_exact_relative_drag_deltas() {
        assert_eq!(MouseButton::from_str_loose("middle"), MouseButton::Middle);
        assert_eq!(MouseButton::from_str_loose("MMB"), MouseButton::Middle);
        assert_eq!(MouseButton::from_str_loose("wheel"), MouseButton::Middle);
        assert_eq!(MouseButton::from_str_loose("right"), MouseButton::Right);
        assert_eq!(MouseButton::from_str_loose("left"), MouseButton::Left);

        let steps = compute_relative_drag_steps(247, -113, 30);
        assert_eq!(steps.len(), 30);
        let sum_x: i32 = steps.iter().map(|p| p.0).sum();
        let sum_y: i32 = steps.iter().map(|p| p.1).sum();
        assert_eq!((sum_x, sum_y), (247, -113));
    }

    #[test]
    fn generates_smooth_curves_ellipses_and_stars_for_paint() {
        let curve = catmull_rom_resample(&[(100, 100), (150, 60), (200, 100), (250, 60)], 10.0);
        assert!(curve.len() >= 15);
        assert_eq!(curve.first().copied(), Some((100, 100)));
        assert_eq!(curve.last().copied(), Some((250, 60)));

        let oval = generate_ellipse_points(500, 500, 80, 60, 24);
        assert_eq!(oval.len(), 25);
        assert_eq!(oval.first(), oval.last());

        let star = generate_star_points(500, 500, 60, 25, 5);
        assert_eq!(star.len(), 11);
        assert_eq!(star.first(), star.last());
    }

    #[test]
    fn eased_relative_steps_preserve_exact_total_and_pointer_guard_blocks_independent_mode() {
        let steps = compute_eased_relative_steps(317, -149, 28, EaseCurve::EaseInOut);
        assert_eq!(steps.len(), 28);
        assert_eq!(steps.iter().map(|p| p.0).sum::<i32>(), 317);
        assert_eq!(steps.iter().map(|p| p.1).sum::<i32>(), -149);
        assert_eq!(EaseCurve::from_str_loose("ease_in_out"), EaseCurve::EaseInOut);

        assert!(ensure_foreground_pointer_allowed(true, "drag").is_err());
        assert!(ensure_foreground_pointer_allowed(false, "drag").is_ok());

        // Registry tracking + emergency release leaves zero held inputs
        track_key_down(VK_SHIFT);
        track_button_down(MouseButton::Middle);
        assert_eq!(held_inputs_count(), (1, 1));
        let released = emergency_release_all_inputs();
        assert_eq!(released, (1, 1));
        assert_eq!(held_inputs_count(), (0, 0));
    }
}

/// Fast, reliable Unicode text typing via SendInput (handles newlines & arbitrary Unicode).
/// Dispatches 1 character (down+up) per SendInput with a tiny 2ms pace so Windows 11 WinUI 3
/// editors (Notepad RichEditD2DPT), Electron, and Chromium never drop or repeat characters!
pub fn type_unicode_text(text: &str) -> Result<()> {
    let char_count = text.chars().count();
    let pace_ms = if char_count <= 80 { 2 } else { 1 };
    for ch in text.chars() {
        if ch == '\n' {
            send_inputs(&[vk_input(VK_RETURN, false), vk_input(VK_RETURN, true)])?;
            std::thread::sleep(Duration::from_millis(pace_ms));
            continue;
        }
        if ch == '\t' {
            send_inputs(&[vk_input(VK_TAB, false), vk_input(VK_TAB, true)])?;
            std::thread::sleep(Duration::from_millis(pace_ms));
            continue;
        }
        let mut utf16 = [0u16; 2];
        let mut pair = Vec::with_capacity(4);
        for &mut unit in ch.encode_utf16(&mut utf16) {
            pair.push(INPUT {
                r#type: INPUT_KEYBOARD,
                Anonymous: INPUT_0 {
                    ki: KEYBDINPUT {
                        wVk: VIRTUAL_KEY(0),
                        wScan: unit,
                        dwFlags: KEYEVENTF_UNICODE,
                        time: 0,
                        dwExtraInfo: 0,
                    },
                },
            });
            pair.push(INPUT {
                r#type: INPUT_KEYBOARD,
                Anonymous: INPUT_0 {
                    ki: KEYBDINPUT {
                        wVk: VIRTUAL_KEY(0),
                        wScan: unit,
                        dwFlags: KEYEVENTF_UNICODE | KEYEVENTF_KEYUP,
                        time: 0,
                        dwExtraInfo: 0,
                    },
                },
            });
        }
        send_inputs(&pair)?;
        std::thread::sleep(Duration::from_millis(pace_ms));
    }
    Ok(())
}

/// Parses a hotkey combo string like `"ctrl+shift+["`, `"shift+a"`, `"ctrl++"`, or `"numpad7"`
/// into Win32 `VIRTUAL_KEY`s.
fn parse_hotkey_vks(combo: &str) -> Result<Vec<VIRTUAL_KEY>> {
    let trimmed = combo.trim();
    if trimmed.is_empty() {
        return Err(anyhow!("empty hotkey"));
    }
    let mut parts: Vec<String> = Vec::new();
    if trimmed == "+" {
        parts.push("+".to_string());
    } else if let Some(prefix) = trimmed.strip_suffix("++") {
        for p in prefix.split('+').map(|s| s.trim().to_ascii_lowercase()).filter(|s| !s.is_empty()) {
            parts.push(p);
        }
        parts.push("+".to_string());
    } else {
        for p in trimmed.split('+').map(|s| s.trim().to_ascii_lowercase()).filter(|s| !s.is_empty()) {
            parts.push(p);
        }
    }
    if parts.is_empty() {
        return Err(anyhow!("empty hotkey"));
    }
    let mut vks = Vec::with_capacity(parts.len());
    for part in &parts {
        let vk = parse_vk(part).ok_or_else(|| anyhow!("unknown key '{}'", part))?;
        vks.push(vk);
    }
    Ok(vks)
}

/// Sends a hardware-scanned key chord like `"shift+a"`, `"ctrl+shift+["`, `"alt+f4"`, `"numpad7"`.
/// Uses real Win32 hardware scan codes (`MapVirtualKeyW`), extended-key flags, and brief modifier
/// hold pacing so OpenGL/Vulkan apps like Blender (`GHOST_SystemWin32`), games, Excalidraw,
/// and Chromium register every shortcut cleanly!
pub fn send_hotkey(combo: &str) -> Result<()> {
    let vks = parse_hotkey_vks(combo)?;
    let sends_escape = vks.contains(&VK_ESCAPE);
    if sends_escape {
        SYNTHETIC_ESCAPE_UNTIL_MS.store(now_epoch_ms().saturating_add(220), Ordering::Release);
    }
    if vks.len() == 1 {
        send_inputs(&[vk_input(vks[0], false)])?;
        std::thread::sleep(Duration::from_millis(8));
        send_inputs(&[vk_input(vks[0], true)])?;
        if sends_escape {
            SYNTHETIC_ESCAPE_UNTIL_MS.store(now_epoch_ms().saturating_add(180), Ordering::Release);
        }
        return Ok(());
    }

    let (mods, main_keys) = vks.split_at(vks.len() - 1);
    let main_vk = main_keys[0];

    let mod_downs: Vec<INPUT> = mods.iter().map(|&vk| vk_input(vk, false)).collect();
    send_inputs(&mod_downs)?;
    std::thread::sleep(Duration::from_millis(10));

    send_inputs(&[vk_input(main_vk, false)])?;
    std::thread::sleep(Duration::from_millis(10));
    send_inputs(&[vk_input(main_vk, true)])?;
    std::thread::sleep(Duration::from_millis(6));

    let mod_ups: Vec<INPUT> = mods.iter().rev().map(|&vk| vk_input(vk, true)).collect();
    let res = send_inputs(&mod_ups);
    if sends_escape {
        SYNTHETIC_ESCAPE_UNTIL_MS.store(now_epoch_ms().saturating_add(180), Ordering::Release);
    }
    res
}

fn is_extended_vk(vk: VIRTUAL_KEY) -> bool {
    matches!(
        vk,
        VK_INSERT
            | VK_DELETE
            | VK_HOME
            | VK_END
            | VK_PRIOR
            | VK_NEXT
            | VK_LEFT
            | VK_RIGHT
            | VK_UP
            | VK_DOWN
            | VK_DIVIDE
            | VK_LWIN
    )
}

fn vk_input(vk: VIRTUAL_KEY, key_up: bool) -> INPUT {
    let scan = unsafe { MapVirtualKeyW(vk.0 as u32, MAPVK_VK_TO_VSC) as u16 };
    let mut flags = if key_up {
        KEYEVENTF_KEYUP
    } else {
        Default::default()
    };
    if is_extended_vk(vk) {
        flags |= KEYEVENTF_EXTENDEDKEY;
    }
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: vk,
                wScan: scan,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: 0,
            },
        },
    }
}

fn parse_vk(key: &str) -> Option<VIRTUAL_KEY> {
    match key {
        "ctrl" | "control" => Some(VK_CONTROL),
        "alt" | "menu" => Some(VK_MENU),
        "shift" => Some(VK_SHIFT),
        "win" | "super" | "meta" | "lwin" => Some(VK_LWIN),
        "enter" | "return" => Some(VK_RETURN),
        "tab" => Some(VK_TAB),
        "esc" | "escape" => Some(VK_ESCAPE),
        "space" => Some(VK_SPACE),
        "backspace" | "bksp" => Some(VK_BACK),
        "ins" | "insert" => Some(VK_INSERT),
        "del" | "delete" => Some(VK_DELETE),
        "home" => Some(VK_HOME),
        "end" => Some(VK_END),
        "pageup" | "pgup" => Some(VK_PRIOR),
        "pagedown" | "pgdn" => Some(VK_NEXT),
        "media_play_pause" | "play_pause" | "playpause" => Some(VK_MEDIA_PLAY_PAUSE),
        "media_next" | "next_track" => Some(VK_MEDIA_NEXT_TRACK),
        "media_prev" | "prev_track" | "previous_track" => Some(VK_MEDIA_PREV_TRACK),
        "volume_mute" | "mute" => Some(VK_VOLUME_MUTE),
        "volume_up" | "vol_up" => Some(VK_VOLUME_UP),
        "volume_down" | "vol_down" => Some(VK_VOLUME_DOWN),
        "up" => Some(VK_UP),
        "down" => Some(VK_DOWN),
        "left" => Some(VK_LEFT),
        "right" => Some(VK_RIGHT),
        "[" | "lbracket" | "bracketleft" | "opening square bracket" => Some(VK_OEM_4),
        "]" | "rbracket" | "bracketright" | "closing square bracket" => Some(VK_OEM_6),
        "-" | "minus" | "hyphen" => Some(VK_OEM_MINUS),
        "=" | "equal" | "equals" | "+" | "plus" => Some(VK_OEM_PLUS),
        "," | "comma" => Some(VK_OEM_COMMA),
        "." | "period" | "dot" | "full stop" => Some(VK_OEM_PERIOD),
        "/" | "slash" => Some(VK_OEM_2),
        ";" | "semicolon" => Some(VK_OEM_1),
        "'" | "quote" | "apostrophe" => Some(VK_OEM_7),
        "\\" | "backslash" => Some(VK_OEM_5),
        "`" | "backtick" | "grave" | "~" | "tilde" => Some(VK_OEM_3),
        "numpad0" | "num0" => Some(VK_NUMPAD0),
        "numpad1" | "num1" => Some(VK_NUMPAD1),
        "numpad2" | "num2" => Some(VK_NUMPAD2),
        "numpad3" | "num3" => Some(VK_NUMPAD3),
        "numpad4" | "num4" => Some(VK_NUMPAD4),
        "numpad5" | "num5" => Some(VK_NUMPAD5),
        "numpad6" | "num6" => Some(VK_NUMPAD6),
        "numpad7" | "num7" => Some(VK_NUMPAD7),
        "numpad8" | "num8" => Some(VK_NUMPAD8),
        "numpad9" | "num9" => Some(VK_NUMPAD9),
        "numpad+" | "numpadadd" | "add" => Some(VK_ADD),
        "numpad-" | "numpadsubtract" | "subtract" => Some(VK_SUBTRACT),
        "numpad*" | "numpadmultiply" | "multiply" => Some(VK_MULTIPLY),
        "numpad/" | "numpaddivide" | "divide" => Some(VK_DIVIDE),
        "numpad." | "numpaddecimal" | "decimal" => Some(VK_DECIMAL),
        "f1" => Some(VK_F1),
        "f2" => Some(VK_F2),
        "f3" => Some(VK_F3),
        "f4" => Some(VK_F4),
        "f5" => Some(VK_F5),
        "f6" => Some(VK_F6),
        "f7" => Some(VK_F7),
        "f8" => Some(VK_F8),
        "f9" => Some(VK_F9),
        "f10" => Some(VK_F10),
        "f11" => Some(VK_F11),
        "f12" => Some(VK_F12),
        s if s.len() == 1 => {
            let b = s.as_bytes()[0];
            if b.is_ascii_alphanumeric() {
                Some(VIRTUAL_KEY(b.to_ascii_uppercase() as u16))
            } else {
                None
            }
        }
        _ => None,
    }
}

/// Returns `(hwnd, left, top, right, bottom)` for the current foreground window in <0.1ms
/// without walking the UIA tree (ideal for instant local scroll/hotkey fast-paths).
pub fn foreground_window_rect() -> Option<(isize, i32, i32, i32, i32)> {
    unsafe {
        let fg = GetForegroundWindow();
        if fg.0.is_null() {
            return None;
        }
        let mut r = RECT::default();
        if GetWindowRect(fg, &mut r).is_ok() && (r.right - r.left) > 40 && (r.bottom - r.top) > 40 {
            Some((fg.0 as isize, r.left, r.top, r.right, r.bottom))
        } else {
            None
        }
    }
}

pub fn focus_window_by_hwnd(hwnd_raw: isize) -> Result<()> {
    manage_window_hwnd(hwnd_raw, WindowAction::Focus)
}

pub fn manage_window_hwnd(hwnd_raw: isize, action: WindowAction) -> Result<()> {
    let hwnd = HWND(hwnd_raw as *mut core::ffi::c_void);
    if hwnd.0.is_null() {
        return Err(anyhow!("invalid window handle"));
    }
    unsafe {
        match action {
            WindowAction::Minimize => {
                let _ = ShowWindow(hwnd, SW_MINIMIZE);
            }
            WindowAction::Maximize => {
                let _ = ShowWindow(hwnd, SW_MAXIMIZE);
                let _ = SetForegroundWindow(hwnd);
            }
            WindowAction::Restore => {
                let _ = ShowWindow(hwnd, SW_RESTORE);
                let _ = SetForegroundWindow(hwnd);
            }
            WindowAction::Close => {
                let _ = PostMessageW(hwnd, WM_CLOSE, WPARAM(0), LPARAM(0));
            }
            WindowAction::Focus => {
                let _ = AllowSetForegroundWindow(ASFW_ANY);
                if IsIconic(hwnd).as_bool() {
                    let _ = ShowWindow(hwnd, SW_RESTORE);
                } else {
                    let _ = ShowWindow(hwnd, SW_SHOW);
                }
                let fg = GetForegroundWindow();
                let fg_tid = if !fg.0.is_null() {
                    GetWindowThreadProcessId(fg, None)
                } else {
                    0
                };
                let target_tid = GetWindowThreadProcessId(hwnd, None);
                let cur_tid = GetCurrentThreadId();
                let attached_fg = fg_tid != 0
                    && fg_tid != cur_tid
                    && AttachThreadInput(cur_tid, fg_tid, true).as_bool();
                let attached_tgt = target_tid != 0
                    && target_tid != cur_tid
                    && target_tid != fg_tid
                    && AttachThreadInput(cur_tid, target_tid, true).as_bool();
                let _ = BringWindowToTop(hwnd);
                let _ = SetForegroundWindow(hwnd);
                if GetForegroundWindow() != hwnd {
                    // Break Windows foreground lock (e.g. when UWP ApplicationFrameHost holds focus)
                    let _ = SetWindowPos(hwnd, HWND_TOPMOST, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE);
                    let _ = SetWindowPos(
                        hwnd,
                        HWND_NOTOPMOST,
                        0,
                        0,
                        0,
                        0,
                        SWP_NOMOVE | SWP_NOSIZE | SWP_SHOWWINDOW,
                    );
                    let _ = SetForegroundWindow(hwnd);
                }
                if attached_tgt {
                    let _ = AttachThreadInput(cur_tid, target_tid, false);
                }
                if attached_fg {
                    let _ = AttachThreadInput(cur_tid, fg_tid, false);
                }
            }
        }
    }
    Ok(())
}
