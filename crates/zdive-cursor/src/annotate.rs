use anyhow::{anyhow, Result};
use fontdue::Font;
use crate::typography::{inter, measure_text, draw_text as draw_text_premul};
use serde::{Deserialize, Serialize};
use std::sync::{mpsc, OnceLock};
use std::time::{Duration, Instant};
use tiny_skia::{
    Color, FillRule, LineCap, LineJoin, Paint, PathBuilder, Pixmap, Stroke, Transform,
};
use windows::core::w;
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, SIZE, WPARAM};
use windows::Win32::Graphics::Gdi::{
    CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, SelectObject, AC_SRC_ALPHA,
    AC_SRC_OVER, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, BLENDFUNCTION, DIB_RGB_COLORS,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, PeekMessageW,
    RegisterClassW, SetWindowPos, ShowWindow, TranslateMessage, UpdateLayeredWindow, CS_HREDRAW,
    CS_VREDRAW, HWND_TOPMOST, MSG, PM_REMOVE, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SW_HIDE,
    SW_SHOWNOACTIVATE, ULW_ALPHA, WNDCLASSW, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
    WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum AnnotationItem {
    #[serde(alias = "rect", alias = "highlight")]
    Box {
        x: i32,
        y: i32,
        width: i32,
        height: i32,
        #[serde(default)]
        color: Option<String>,
        #[serde(default)]
        label: Option<String>,
        #[serde(default)]
        fill_alpha: Option<u8>,
    },
    #[serde(alias = "oval", alias = "ellipse")]
    Circle {
        cx: i32,
        cy: i32,
        rx: i32,
        #[serde(default)]
        ry: Option<i32>,
        #[serde(default)]
        color: Option<String>,
        #[serde(default)]
        label: Option<String>,
    },
    Arrow {
        from_x: i32,
        from_y: i32,
        to_x: i32,
        to_y: i32,
        #[serde(default)]
        color: Option<String>,
        #[serde(default)]
        label: Option<String>,
    },
    #[serde(alias = "polyline", alias = "stroke", alias = "freehand")]
    Line {
        points: Vec<(i32, i32)>,
        #[serde(default)]
        color: Option<String>,
        #[serde(default)]
        width: Option<f32>,
    },
    #[serde(alias = "text", alias = "callout")]
    Label {
        x: i32,
        y: i32,
        text: String,
        #[serde(default)]
        color: Option<String>,
    },
}

enum AnnotateCmd {
    Show {
        items: Vec<AnnotationItem>,
        duration_ms: u64,
        append: bool,
    },
    Clear,
}

static OVERLAY: OnceLock<mpsc::Sender<AnnotateCmd>> = OnceLock::new();

fn overlay_tx() -> Result<&'static mpsc::Sender<AnnotateCmd>> {
    if let Some(tx) = OVERLAY.get() {
        return Ok(tx);
    }
    let (tx, rx) = mpsc::channel::<AnnotateCmd>();
    std::thread::Builder::new()
        .name("zdive-screen-annotate".into())
        .spawn(move || {
            if let Err(e) = run_annotate_loop(rx) {
                tracing::warn!("Screen annotation overlay loop ended: {e:#}");
            }
        })?;
    let _ = OVERLAY.set(tx);
    OVERLAY
        .get()
        .ok_or_else(|| anyhow!("failed to initialize screen annotation overlay"))
}

/// Draws one or more click-through highlights, boxes, circles, arrows, freehand lines, and
/// callout labels directly over the user's Windows desktop without stealing focus or blocking input.
///
/// `duration_ms == 0` persists until `clear_screen_annotations()` is called; default is 9000 ms.
pub fn show_screen_annotations(
    items: Vec<AnnotationItem>,
    duration_ms: u64,
    append: bool,
) -> Result<usize> {
    if items.is_empty() {
        return Err(anyhow!("annotate_screen requires at least one annotation item"));
    }
    let count = items.len();
    overlay_tx()?
        .send(AnnotateCmd::Show {
            items,
            duration_ms,
            append,
        })
        .map_err(|_| anyhow!("screen annotation overlay channel closed"))?;
    Ok(count)
}

/// Immediately hides and clears all active on-screen annotations.
pub fn clear_screen_annotations() -> Result<()> {
    if let Some(tx) = OVERLAY.get() {
        let _ = tx.send(AnnotateCmd::Clear);
    }
    Ok(())
}

unsafe extern "system" fn annotate_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

fn create_annotate_window() -> Result<HWND> {
    unsafe {
        let hinstance = GetModuleHandleW(None)?;
        let class_name = w!("ZdiveScreenAnnotateClass");
        let wc = WNDCLASSW {
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(annotate_wnd_proc),
            hInstance: hinstance.into(),
            lpszClassName: class_name,
            ..Default::default()
        };
        let _ = RegisterClassW(&wc);

        let hwnd = CreateWindowExW(
            WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
            class_name,
            w!("Zdive Screen Annotations"),
            WS_POPUP,
            0,
            0,
            16,
            16,
            None,
            None,
            hinstance,
            None,
        )?;
        if hwnd.0.is_null() {
            return Err(anyhow!("CreateWindowExW for screen annotations returned null"));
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

fn run_annotate_loop(rx: mpsc::Receiver<AnnotateCmd>) -> Result<()> {
    let font = inter(true);
    let hwnd = create_annotate_window()?;
    let mut active_items: Vec<AnnotationItem> = Vec::new();
    let mut expires_at: Option<Instant> = None;
    let mut visible = false;

    loop {
        pump_messages();
        let wait = if visible {
            Duration::from_millis(45)
        } else {
            Duration::from_millis(120)
        };

        let mut dirty = false;
        match rx.recv_timeout(wait) {
            Ok(AnnotateCmd::Show {
                items,
                duration_ms,
                append,
            }) => {
                if append {
                    active_items.extend(items);
                } else {
                    active_items = items;
                }
                expires_at = if duration_ms == 0 {
                    None
                } else {
                    Some(Instant::now() + Duration::from_millis(duration_ms.clamp(500, 120_000)))
                };
                dirty = true;
            }
            Ok(AnnotateCmd::Clear) => {
                active_items.clear();
                expires_at = None;
                if visible {
                    unsafe {
                        let _ = ShowWindow(hwnd, SW_HIDE);
                    }
                    visible = false;
                }
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }

        if visible {
            if let Some(exp) = expires_at {
                if Instant::now() >= exp {
                    active_items.clear();
                    expires_at = None;
                    unsafe {
                        let _ = ShowWindow(hwnd, SW_HIDE);
                    }
                    visible = false;
                    dirty = false;
                }
            }
        }

        if dirty && !active_items.is_empty() {
            if let Some((ox, oy, pixmap)) = render_annotations(&active_items, font) {
                present_layered_pixmap(hwnd, ox, oy, &pixmap);
                unsafe {
                    let _ = SetWindowPos(
                        hwnd,
                        HWND_TOPMOST,
                        0,
                        0,
                        0,
                        0,
                        SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
                    );
                    if !visible {
                        let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
                        visible = true;
                    }
                }
            }
        }
    }

    unsafe {
        let _ = DestroyWindow(hwnd);
    }
    Ok(())
}

// Lay out callouts once in screen coordinates, before allocating the transparent surface.
struct Callout {
    x: i32, y: i32, width: i32, text: String, color: (u8, u8, u8),
}

fn callout(item: &AnnotationItem, font: Option<&Font>) -> Option<Callout> {
    use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, MonitorFromPoint, MONITORINFO, MONITOR_DEFAULTTONEAREST};
    let (x, top, bottom, label, color, standalone) = match item {
        AnnotationItem::Box { x, y, height, label, color, .. } =>
            (*x, *y, y + height, label.as_ref()?, color, false),
        AnnotationItem::Circle { cx, cy, rx, ry, label, color } => {
            let r = ry.unwrap_or(*rx).abs();
            (cx - rx.abs(), cy - r, cy + r, label.as_ref()?, color, false)
        }
        AnnotationItem::Arrow { from_x, from_y, label, color, .. } =>
            (*from_x, *from_y, *from_y, label.as_ref()?, color, false),
        AnnotationItem::Label { x, y, text, color } => (*x, *y, *y, text, color, true),
        AnnotationItem::Line { .. } => return None,
    };
    let text = label.split_whitespace().collect::<Vec<_>>().join(" ");
    if text.is_empty() { return None; }
    let text = crate::typography::fit(&text, 14., font, 340.);
    let width = measure_text(&text, 14., font).ceil() as i32 + 24;
    let mut pos = Callout { x, y: if standalone { top } else { top - 38 }, width, text,
        color: parse_color(color.as_deref()) };
    let mut info = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
    let monitor = unsafe { MonitorFromPoint(POINT { x, y: top }, MONITOR_DEFAULTTONEAREST) };
    if unsafe { GetMonitorInfoW(monitor, &mut info) }.as_bool() {
        let r = info.rcMonitor;
        pos.x = x.clamp(r.left + 6, (r.right - width - 6).max(r.left + 6));
        if !standalone && pos.y < r.top + 6 { pos.y = bottom + 8; }
        pos.y = pos.y.clamp(r.top + 6, (r.bottom - 36).max(r.top + 6));
    }
    Some(pos)
}

pub fn compute_bounds(items: &[AnnotationItem]) -> Option<(i32, i32, i32, i32)> {
    let labels = items.iter().filter_map(|item| callout(item, inter(true))).collect::<Vec<_>>();
    bounds(items, &labels)
}

fn bounds(items: &[AnnotationItem], labels: &[Callout]) -> Option<(i32, i32, i32, i32)> {
    let (mut l, mut t, mut r, mut b) = (i32::MAX, i32::MAX, i32::MIN, i32::MIN);
    let mut include = |x: i32, y: i32| {
        l = l.min(x);
        t = t.min(y);
        r = r.max(x);
        b = b.max(y);
    };
    for item in items {
        match item {
            AnnotationItem::Box { x, y, width, height, .. } => {
                include(*x, *y);
                include(x + (*width).max(6), y + (*height).max(6));
            }
            AnnotationItem::Circle { cx, cy, rx, ry, .. } => {
                let ry = ry.unwrap_or(*rx).abs().max(6);
                include(cx - rx.abs(), cy - ry);
                include(cx + rx.abs(), cy + ry);
            }
            AnnotationItem::Arrow { from_x, from_y, to_x, to_y, .. } => {
                include(*from_x, *from_y);
                include(*to_x, *to_y);
            }
            AnnotationItem::Line { points, .. } => {
                for &(x, y) in points { include(x, y); }
            }
            AnnotationItem::Label { .. } => {}
        }
    }
    for label in labels {
        include(label.x, label.y);
        include(label.x + label.width, label.y + 30);
    }
    if l == i32::MAX { return None; }
    Some((l - 20, t - 20, (r - l + 40).clamp(16, 3840), (b - t + 40).clamp(16, 2160)))
}

fn render_annotations(items: &[AnnotationItem], font: Option<&Font>) -> Option<(i32, i32, Pixmap)> {
    let labels = items.iter().filter_map(|item| callout(item, font)).collect::<Vec<_>>();
    let (ox, oy, w, h) = bounds(items, &labels)?;
    let mut pixmap = Pixmap::new(w as u32, h as u32)?;

    for item in items {
        match item {
            AnnotationItem::Box {
                x,
                y,
                width,
                height,
                color,
                label: _,
                fill_alpha,
            } => {
                let rgb = parse_color(color.as_deref());
                let lx = (*x - ox) as f32;
                let ly = (*y - oy) as f32;
                let lw = (*width).max(6) as f32;
                let lh = (*height).max(6) as f32;

                // Translucent highlight fill + crisp accent outline
                if let Some(path) = rounded_rect(lx, ly, lw, lh, 7.0) {
                    let mut fill = Paint::default();
                    fill.set_color(Color::from_rgba8(
                        rgb.0,
                        rgb.1,
                        rgb.2,
                        fill_alpha.unwrap_or(18),
                    ));
                    fill.anti_alias = true;
                    pixmap.fill_path(&path, &fill, FillRule::Winding, Transform::identity(), None);

                    let mut border = Paint::default();
                    border.set_color(Color::from_rgba8(rgb.0, rgb.1, rgb.2, 245));
                    border.anti_alias = true;
                    pixmap.stroke_path(
                        &path,
                        &border,
                        &Stroke { width: 2.0, ..Stroke::default() },
                        Transform::identity(),
                        None,
                    );
                }

            }

            AnnotationItem::Circle {
                cx,
                cy,
                rx,
                ry,
                color,
                label: _,
            } => {
                let rgb = parse_color(color.as_deref());
                let lcx = (*cx - ox) as f32;
                let lcy = (*cy - oy) as f32;
                let rx_f = rx.abs().max(6) as f32;
                let ry_f = ry.unwrap_or(*rx).abs().max(6) as f32;

                if let Some(path) = ellipse_path(lcx, lcy, rx_f, ry_f) {
                    let mut fill = Paint::default();
                    fill.set_color(Color::from_rgba8(rgb.0, rgb.1, rgb.2, 17));
                    fill.anti_alias = true;
                    pixmap.fill_path(&path, &fill, FillRule::Winding, Transform::identity(), None);

                    let mut border = Paint::default();
                    border.set_color(Color::from_rgba8(rgb.0, rgb.1, rgb.2, 245));
                    border.anti_alias = true;
                    pixmap.stroke_path(
                        &path,
                        &border,
                        &Stroke { width: 2.0, ..Stroke::default() },
                        Transform::identity(),
                        None,
                    );
                }

            }

            AnnotationItem::Arrow {
                from_x,
                from_y,
                to_x,
                to_y,
                color,
                label: _,
            } => {
                let rgb = parse_color(color.as_deref());
                let x0 = (*from_x - ox) as f32;
                let y0 = (*from_y - oy) as f32;
                let x1 = (*to_x - ox) as f32;
                let y1 = (*to_y - oy) as f32;
                let dx = x1 - x0;
                let dy = y1 - y0;
                let len = dx.hypot(dy).max(1.0);
                let ux = dx / len;
                let uy = dy / len;
                let head_len = 13.0f32.min(len * 0.45);
                let head_w = 6.5f32;
                let shaft_end_x = x1 - ux * (head_len * 0.7);
                let shaft_end_y = y1 - uy * (head_len * 0.7);

                let mut pb = PathBuilder::new();
                pb.move_to(x0, y0);
                pb.line_to(shaft_end_x, shaft_end_y);
                if let Some(shaft) = pb.finish() {
                    let mut line_p = Paint::default();
                    line_p.set_color(Color::from_rgba8(rgb.0, rgb.1, rgb.2, 250));
                    line_p.anti_alias = true;
                    pixmap.stroke_path(
                        &shaft,
                        &line_p,
                        &Stroke {
                            width: 2.6,
                            line_cap: LineCap::Round,
                            ..Stroke::default()
                        },
                        Transform::identity(),
                        None,
                    );
                }

                // Crisp filled arrowhead
                let bx = x1 - ux * head_len;
                let by = y1 - uy * head_len;
                let px = -uy * head_w;
                let py = ux * head_w;
                let mut head_pb = PathBuilder::new();
                head_pb.move_to(x1, y1);
                head_pb.line_to(bx + px, by + py);
                head_pb.line_to(bx - px, by - py);
                head_pb.close();
                if let Some(head) = head_pb.finish() {
                    let mut hp = Paint::default();
                    hp.set_color(Color::from_rgba8(rgb.0, rgb.1, rgb.2, 255));
                    hp.anti_alias = true;
                    pixmap.fill_path(&head, &hp, FillRule::Winding, Transform::identity(), None);
                }

            }

            AnnotationItem::Line {
                points,
                color,
                width,
            } => {
                if points.len() < 2 {
                    continue;
                }
                let rgb = parse_color(color.as_deref());
                let stroke_w = width.unwrap_or(4.0).clamp(1.5, 24.0);
                let mut pb = PathBuilder::new();
                pb.move_to((points[0].0 - ox) as f32, (points[0].1 - oy) as f32);
                for &(px, py) in &points[1..] {
                    pb.line_to((px - ox) as f32, (py - oy) as f32);
                }
                if let Some(path) = pb.finish() {
                    let mut p = Paint::default();
                    p.set_color(Color::from_rgba8(rgb.0, rgb.1, rgb.2, 245));
                    p.anti_alias = true;
                    pixmap.stroke_path(
                        &path,
                        &p,
                        &Stroke {
                            width: stroke_w,
                            line_cap: LineCap::Round,
                            line_join: LineJoin::Round,
                            ..Stroke::default()
                        },
                        Transform::identity(),
                        None,
                    );
                }
            }

            AnnotationItem::Label { .. } => {}
        }
    }
    for label in &labels {
        let x = (label.x - ox) as f32;
        let y = (label.y - oy) as f32;
        let w = label.width as f32;
        let mut paint = Paint::default();
        for (spread, dy, alpha) in [(4., 2., 12), (2., 1., 21), (1., 1., 32)] {
            let path = rounded_rect(x - spread, y + dy - spread, w + spread * 2., 30. + spread * 2., 8. + spread)?;
            paint.set_color(Color::from_rgba8(0, 0, 0, alpha));
            pixmap.fill_path(&path, &paint, FillRule::Winding, Transform::identity(), None);
        }
        let path = rounded_rect(x, y, w, 30., 8.)?;
        let (r, g, b) = label.color;
        paint.set_color(Color::from_rgba8(15 + r / 24, 15 + g / 24, 15 + b / 24, 255));
        pixmap.fill_path(&path, &paint, FillRule::Winding, Transform::identity(), None);
        paint.set_color(Color::from_rgba8(255, 255, 255, 65));
        pixmap.stroke_path(&path, &paint, &Stroke { width: 1., ..Stroke::default() }, Transform::identity(), None);
        if let Some(f) = font {
            draw_text_premul(&mut pixmap, f, &label.text, 14., x as i32 + 12, y as i32 + 20, (250,250,251));
        }
    }
    Some((ox, oy, pixmap))
}

pub fn preview(path: &str) -> Result<()> {
    let item = AnnotationItem::Box {
        x: 150, y: 180, width: 268, height: 36, label: Some("Quarterly report.pdf".into()),
        color: None, fill_alpha: None,
    };
    let (_, _, pm) = render_annotations(&[item], inter(true)).ok_or_else(|| anyhow!("No annotation"))?;
    pm.save_png(path)?;
    Ok(())
}

pub fn parse_color(name: Option<&str>) -> (u8, u8, u8) {
    let Some(raw) = name.map(str::trim).filter(|s| !s.is_empty()) else {
        return (65, 124, 237);
    };
    if let Some(hex) = raw.strip_prefix('#') {
        if hex.len() == 6 && hex.is_ascii() {
            if let (Ok(r), Ok(g), Ok(b)) = (
                u8::from_str_radix(&hex[0..2], 16),
                u8::from_str_radix(&hex[2..4], 16),
                u8::from_str_radix(&hex[4..6], 16),
            ) {
                return (r, g, b);
            }
        }
    }
    match raw.to_ascii_lowercase().as_str() {
        "green" | "lime" | "emerald" => (34, 197, 94),
        "yellow" | "amber" | "gold" => (250, 204, 21),
        "orange" => (251, 146, 60),
        "red" | "crimson" => (239, 68, 68),
        "pink" | "magenta" | "rose" => (236, 72, 153),
        "purple" | "violet" => (168, 85, 247),
        "white" => (248, 250, 252),
        "blue" | "cyan" | "sky" => (56, 189, 248),
        _ => (56, 189, 248),
    }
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

fn ellipse_path(cx: f32, cy: f32, rx: f32, ry: f32) -> Option<tiny_skia::Path> {
    let segs = 40;
    let mut pb = PathBuilder::new();
    for i in 0..=segs {
        let theta = 2.0 * std::f32::consts::PI * (i as f32) / (segs as f32);
        let px = cx + rx * theta.cos();
        let py = cy + ry * theta.sin();
        if i == 0 {
            pb.move_to(px, py);
        } else {
            pb.line_to(px, py);
        }
    }
    pb.close();
    pb.finish()
}

fn present_layered_pixmap(hwnd: HWND, screen_x: i32, screen_y: i32, pixmap: &Pixmap) {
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
        if bits_ptr.is_null() {
            let _ = DeleteObject(hbmp);
            let _ = DeleteDC(mem_dc);
            return;
        }

        let src = pixmap.data();
        let dst = std::slice::from_raw_parts_mut(bits_ptr as *mut u8, (w * h * 4) as usize);
        for (s, d) in src.chunks_exact(4).zip(dst.chunks_exact_mut(4)) {
            d[0] = s[2];
            d[1] = s[1];
            d[2] = s[0];
            d[3] = s[3];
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

        let _ = SelectObject(mem_dc, old);
        let _ = DeleteObject(hbmp);
        let _ = DeleteDC(mem_dc);
    }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn computes_tight_overlay_bounds_and_renders_all_primitives() {
        let items = vec![
            AnnotationItem::Box {
                x: 400,
                y: 300,
                width: 240,
                height: 36,
                color: Some("green".into()),
                label: Some("setup.exe is right here".into()),
                fill_alpha: None,
            },
            AnnotationItem::Arrow {
                from_x: 320,
                from_y: 250,
                to_x: 400,
                to_y: 315,
                color: Some("#FF6B6B".into()),
                label: None,
            },
            AnnotationItem::Circle {
                cx: 520,
                cy: 318,
                rx: 40,
                ry: Some(22),
                color: Some("yellow".into()),
                label: None,
            },
        ];
        let (ox, oy, w, h) = compute_bounds(&items).unwrap();
        assert!(ox < 320 && oy < 250 && w > 240 && h > 80);
        let rendered = render_annotations(&items, None).unwrap();
        assert!(rendered.2.data().iter().any(|&b| b > 0));
        assert_eq!(parse_color(Some("#FF6B6B")), (255, 107, 107));
        assert_eq!(parse_color(Some("green")), (34, 197, 94));
    }
}
