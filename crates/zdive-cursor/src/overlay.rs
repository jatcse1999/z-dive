use anyhow::{anyhow, Result};
use zdive_core::SteeringHub;
use fontdue::Font;
use crate::typography::{inter, measure_text, draw_text as draw_text_premul};
use std::sync::mpsc;
use std::time::{Duration, Instant};
use tiny_skia::{Color, FillRule, Paint, PathBuilder, Pixmap, Stroke, Transform};
use windows::core::w;
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, SIZE, WPARAM};
use windows::Win32::Graphics::Gdi::{
    CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, SelectObject, AC_SRC_ALPHA,
    AC_SRC_OVER, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, BLENDFUNCTION, DIB_RGB_COLORS,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_ESCAPE};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW,
    PeekMessageW, RegisterClassW, SetWindowPos, ShowWindow, TranslateMessage,
    UpdateLayeredWindow, CS_HREDRAW, CS_VREDRAW, HWND_TOPMOST, MSG, PM_REMOVE, SWP_NOACTIVATE,
    SWP_NOMOVE, SWP_NOSIZE, SW_HIDE, SW_SHOWNOACTIVATE, ULW_ALPHA, WNDCLASSW, WS_EX_LAYERED,
    WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
};

const CANVAS_W: i32 = 340;
const CANVAS_H: i32 = 120;
const CURSOR_TIP_X: i32 = 40;
const CURSOR_TIP_Y: i32 = 40;

#[derive(Debug, Clone)]
pub struct CursorState {
    pub x: i32,
    pub y: i32,
    pub label: String,
    pub visible: bool,
}

enum CursorCmd {
    GlideTo {
        x: i32,
        y: i32,
        duration_ms: u64,
        label: String,
        ripple: bool,
    },
    Follow(i32, i32),
    Hide,
    Shutdown,
}

/// Skydive-style animated Win32 layered cursor overlay with pearl cursor,
/// smooth curved glide, click ripple, floating action pill, and instant human-override stop.
#[derive(Clone)]
pub struct CursorAnimator {
    tx: mpsc::Sender<CursorCmd>,
    hub: SteeringHub,
}

impl CursorAnimator {
    pub fn start(hub: SteeringHub, human_override: bool) -> Result<Self> {
        let (tx, rx) = mpsc::channel::<CursorCmd>();

        let worker = hub.clone();
        std::thread::Builder::new()
            .name("zdive-cursor-overlay".into())
            .spawn(move || {
                if let Err(e) = run_overlay_loop(rx, worker, human_override) {
                    tracing::warn!("Cursor overlay thread ended: {e:#}");
                }
            })?;

        Ok(Self { tx, hub })
    }

    /// Presentation runs independently. Never put animation on the input path.
    pub fn glide_to(&self, x: i32, y: i32, duration_ms: u64, label: impl Into<String>, ripple: bool) -> bool {
        if self.hub.is_cancelled() || is_escape_pressed() {
            self.hub.request_cancel();
            return false;
        }
        let _ = self.tx.send(CursorCmd::GlideTo { x, y, duration_ms, label: label.into(), ripple });
        true
    }

    /// Track submitted gesture samples. The renderer coalesces them at frame rate.
    pub fn follow(&self, x: i32, y: i32) {
        let _ = self.tx.send(CursorCmd::Follow(x, y));
    }

    pub fn set_label(&self, label: impl Into<String>) {
        let _ = self.glide_to(96, 144, 165, label, false);
    }

    pub fn hide(&self) {
        let _ = self.tx.send(CursorCmd::Hide);
    }

    pub fn shutdown(&self) {
        let _ = self.tx.send(CursorCmd::Shutdown);
    }
}

unsafe extern "system" fn cursor_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

struct Motion {
    start: Instant,
    from: (f32, f32),
    to: (f32, f32),
    duration: f32,
    label: String,
    ripple: bool,
    tracking: bool,
}

impl Motion {
    fn sample(&self, now: Instant) -> ((f32, f32), f32, f32) {
        let ms = now.saturating_duration_since(self.start).as_secs_f32() * 1000.;
        let t = (ms / self.duration).min(1.);
        let u = 1. - (1. - t).powi(3);
        let (dx, dy) = (self.to.0 - self.from.0, self.to.1 - self.from.1);
        let arc = if self.tracking { 0. } else {
            4. * u * (1. - u) * 0.085f32.min(48. / dx.hypot(dy).max(1.))
        };
        let pos = (self.from.0 + dx * u - dy * arc, self.from.1 + dy * u + dx * arc);
        let arrival = ms - self.duration;
        let pulse = if self.ripple { (arrival / 320.).clamp(0., 1.) } else { 0. };
        let alpha = ((820. - arrival) / 190.).clamp(0., 1.);
        (pos, pulse, alpha)
    }
}

fn run_overlay_loop(
    rx: mpsc::Receiver<CursorCmd>,
    hub: SteeringHub,
    _human_override: bool,
) -> Result<()> {
    let font = inter(true);
    let hwnd = create_cursor_window()?;
    let mut motion: Option<Motion> = None;
    let mut visible = false;
    let mut next_frame = Instant::now();
    let mut pending = None;
    'worker: loop {
        pump_messages();
        let timeout = if motion.is_some() {
            next_frame.saturating_duration_since(Instant::now())
        } else { Duration::from_millis(100) };
        match rx.recv_timeout(timeout) {
            Err(mpsc::RecvTimeoutError::Disconnected) | Ok(CursorCmd::Shutdown) => break,
            Ok(first) => {
                for cmd in std::iter::once(first).chain(rx.try_iter().take(256)) {
                    match cmd {
                        CursorCmd::Shutdown => break 'worker,
                        CursorCmd::Hide => { motion = None; pending = None; }
                        CursorCmd::GlideTo { x, y, duration_ms, label, ripple } => {
                            let now = Instant::now();
                            let to = (x as f32, y as f32);
                            let from = motion.as_ref().map(|m| m.sample(now).0)
                                .unwrap_or((to.0 - 76., to.1 + 40.));
                            motion = Some(Motion { start: now, from, to,
                                duration: duration_ms.clamp(85, 340) as f32,
                                label, ripple, tracking: false });
                            pending = None;
                        }
                        CursorCmd::Follow(x, y) => pending = Some((x as f32, y as f32)),
                    }
                }
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
        }
        if visible && is_escape_pressed() { hub.request_cancel(); }
        let now = Instant::now();
        if hub.is_cancelled() { motion = None; pending = None; }
        if let Some(m) = &mut motion {
            if now < next_frame { continue; }
            let (pos, pulse, alpha) = m.sample(now);
            if let Some(target) = pending.take() {
                m.from = pos;
                m.to = target;
                m.start = now;
                m.duration = 47.;
                m.ripple = false;
                m.tracking = true;
            }
            if alpha > 0. {
                render_cursor_frame(hwnd, pos.0.round() as i32, pos.1.round() as i32,
                    &m.label, pulse, alpha, font);
                if !visible {
                    unsafe { let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE); }
                    visible = true;
                }
                next_frame = now + Duration::from_millis(14);
            } else { motion = None; }
        }
        if visible && motion.is_none() {
            unsafe { let _ = ShowWindow(hwnd, SW_HIDE); }
            visible = false;
        }
    }
    unsafe { let _ = DestroyWindow(hwnd); }
    Ok(())
}

#[test]
fn glide_reaches_target_before_pulse_and_fades_even_without_hide() {
    let start = Instant::now();
    let m = Motion { start, from: (10., 20.), to: (-600., 90.), duration: 180.,
        label: "Test".into(), ripple: true, tracking: false };
    assert_eq!(m.sample(start).0, m.from);
    assert_eq!(m.sample(start + Duration::from_millis(180)).0, m.to);
    assert!(m.sample(start + Duration::from_millis(250)).1 > 0.);
    assert_eq!(m.sample(start + Duration::from_millis(1100)).2, 0.);
}

fn create_cursor_window() -> Result<HWND> {
    unsafe {
        let hinstance = GetModuleHandleW(None)?;
        let class_name = w!("ZdiveCursorOverlayClass");
        let wc = WNDCLASSW {
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(cursor_wnd_proc),
            hInstance: hinstance.into(),
            lpszClassName: class_name,
            ..Default::default()
        };
        let _ = RegisterClassW(&wc);

        let hwnd = CreateWindowExW(
            WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
            class_name,
            w!("Zdive Cursor"),
            WS_POPUP,
            0,
            0,
            CANVAS_W,
            CANVAS_H,
            None,
            None,
            hinstance,
            None,
        )?;
        if hwnd.0.is_null() {
            return Err(anyhow!("CreateWindowExW for cursor overlay returned null"));
        }
        let _ = SetWindowPos(
            hwnd,
            HWND_TOPMOST,
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
        );
        Ok(hwnd)
    }
}

fn render_cursor_frame(
    hwnd: HWND,
    tip_x: i32,
    tip_y: i32,
    label: &str,
    ripple_t: f32,
    opacity: f32,
    font: Option<&Font>,
) {
    let Some(mut pixmap) = Pixmap::new(CANVAS_W as u32, CANVAS_H as u32) else {
        return;
    };

    use windows::Win32::Graphics::Gdi::{
        GetMonitorInfoW, MonitorFromPoint, MONITORINFO, MONITOR_DEFAULTTONEAREST,
    };
    let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
    let monitor = unsafe { MonitorFromPoint(POINT { x: tip_x, y: tip_y }, MONITOR_DEFAULTTONEAREST) };
    let valid = unsafe { GetMonitorInfoW(monitor, &mut mi).as_bool() };
    let left = valid && tip_x > mi.rcMonitor.right - 278;
    let above = valid && tip_y > mi.rcMonitor.bottom - 58;
    let tx = if left { CANVAS_W - CURSOR_TIP_X } else { CURSOR_TIP_X } as f32;
    let ty = if above { CANVAS_H - CURSOR_TIP_Y } else { CURSOR_TIP_Y } as f32;

    // 1. Expanding click ripple ring
    if ripple_t > 0.01 {
        let radius = 8.0 + ripple_t * 28.0;
        let alpha = ((1.0 - ripple_t) * 0.85).clamp(0.0, 1.0);
        if let Some(circle) = PathBuilder::from_circle(tx, ty, radius) {
            let mut paint = Paint::default();
            paint.set_color(Color::from_rgba(0.92, 0.92, 0.95, alpha).unwrap());
            paint.anti_alias = true;
            let stroke = Stroke {
                width: 2.6 * (1.0 - ripple_t * 0.5),
                ..Stroke::default()
            };
            pixmap.stroke_path(&circle, &paint, &stroke, Transform::identity(), None);
        }
    }

    // A fine contrasting edge keeps the pointer visible on light and dark surfaces.
    let mut pb = PathBuilder::new();
    pb.move_to(tx, ty + 2.);
    pb.quad_to(tx, ty - 1., tx + 2.5, ty + 0.8);
    pb.line_to(tx + 22., ty + 15.);
    pb.quad_to(tx + 24., ty + 17., tx + 20.5, ty + 17.2);
    pb.line_to(tx + 13., ty + 18.);
    pb.quad_to(tx + 11., ty + 18., tx + 10., ty + 20.);
    pb.line_to(tx + 5.5, ty + 26.);
    pb.quad_to(tx + 3., ty + 29., tx + 2.8, ty + 25.);
    pb.close();
    if let Some(arrow) = pb.finish() {
        let mut paint = Paint::default();
        paint.set_color(Color::from_rgba8(12, 12, 14, 235));
        pixmap.stroke_path(&arrow, &paint, &Stroke { width: 3., ..Stroke::default() }, Transform::identity(), None);
        paint.shader = tiny_skia::LinearGradient::new(
            tiny_skia::Point::from_xy(tx, ty), tiny_skia::Point::from_xy(tx + 4., ty + 27.),
            vec![tiny_skia::GradientStop::new(0., Color::WHITE),
                 tiny_skia::GradientStop::new(0.49, Color::from_rgba8(249, 249, 250, 255)),
                 tiny_skia::GradientStop::new(1., Color::from_rgba8(194, 196, 202, 255))],
            tiny_skia::SpreadMode::Pad, Transform::identity()).unwrap();
        pixmap.fill_path(&arrow, &paint, FillRule::Winding, Transform::identity(), None);
    }

    if !label.trim().is_empty() {
        let font_size = 13.5;
        let pill_text = crate::typography::fit(label, font_size, font, 230.);
        let text_w = measure_text(&pill_text, font_size, font);
        let pill_w = (text_w + 22.).ceil();
        let pill_x = if left { tx - pill_w - 14. } else { tx + 22. };
        let pill_y = if above { ty - 37. } else { ty + 16. };
        let pill_h = 26.0;

        if let Some(pill_path) = rounded_rect(pill_x, pill_y, pill_w, pill_h, 8.0) {
            let mut bg = Paint::default();
            bg.set_color(Color::from_rgba8(22, 22, 24, 255));
            bg.anti_alias = true;
            pixmap.fill_path(&pill_path, &bg, FillRule::Winding, Transform::identity(), None);

            let mut rim = Paint::default();
            rim.set_color(Color::from_rgba8(255, 255, 255, 58));
            rim.anti_alias = true;
            pixmap.stroke_path(
                &pill_path,
                &rim,
                &Stroke {
                    width: 1.2,
                    ..Stroke::default()
                },
                Transform::identity(),
                None,
            );
        }

        if let Some(f) = font {
            draw_text_premul(
                &mut pixmap,
                f,
                &pill_text,
                font_size,
                (pill_x + 11.0).round() as i32,
                (pill_y + 17.5) as i32,
                (248, 248, 248),
            );
        }
    }

    present_layered_pixmap(hwnd, tip_x - tx as i32, tip_y - ty as i32, &pixmap, opacity);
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

fn present_layered_pixmap(hwnd: HWND, screen_x: i32, screen_y: i32, pixmap: &Pixmap, opacity: f32) {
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
                biHeight: -h, // top-down DIB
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
        if bits_ptr.is_null() {
            let _ = DeleteObject(hbmp);
            let _ = DeleteDC(mem_dc);
            return;
        }

        // Convert premultiplied RGBA (tiny-skia) -> premultiplied BGRA (Win32 UpdateLayeredWindow)
        let src = pixmap.data();
        let dst = std::slice::from_raw_parts_mut(bits_ptr as *mut u8, (w * h * 4) as usize);
        for (s, d) in src.chunks_exact(4).zip(dst.chunks_exact_mut(4)) {
            d[0] = s[2]; // B
            d[1] = s[1]; // G
            d[2] = s[0]; // R
            d[3] = s[3]; // A
        }

        let old = SelectObject(mem_dc, hbmp);
        let dst_pt = POINT {
            x: screen_x,
            y: screen_y,
        };
        let size = SIZE { cx: w, cy: h };
        let src_pt = POINT { x: 0, y: 0 };
        let blend = BLENDFUNCTION {
            BlendOp: AC_SRC_OVER as u8,
            BlendFlags: 0,
            SourceConstantAlpha: (255. * opacity).round() as u8,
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

        let _ = SelectObject(mem_dc, old);
        let _ = DeleteObject(hbmp);
        let _ = DeleteDC(mem_dc);
    }
}

fn is_escape_pressed() -> bool {
    if crate::input::is_synthetic_escape_active() {
        return false;
    }
    unsafe { (GetAsyncKeyState(VK_ESCAPE.0 as i32) as u16 & 0x8000) != 0 }
}

fn pump_messages() {
    let mut msg = MSG::default();
    unsafe {
        while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}
