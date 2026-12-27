//! Inter is shipped with the app so native overlays and the Rune UI share metrics.
use fontdue::{Font, FontSettings};
use std::sync::OnceLock;
use tiny_skia::Pixmap;

pub const TRACKING: f32 = -0.06;

pub fn inter(semibold: bool) -> Option<&'static Font> {
    static REGULAR: OnceLock<Option<Font>> = OnceLock::new();
    static SEMIBOLD: OnceLock<Option<Font>> = OnceLock::new();
    let (slot, bytes): (_, &[u8]) = if semibold {
        (
            &SEMIBOLD,
            include_bytes!("../../../assets/fonts/Inter-SemiBold.ttf"),
        )
    } else {
        (
            &REGULAR,
            include_bytes!("../../../assets/fonts/Inter-Regular.ttf"),
        )
    };
    slot.get_or_init(|| Font::from_bytes(bytes, FontSettings::default()).ok())
        .as_ref()
}

pub fn advance(width: f32, size: f32) -> f32 {
    (width + size * TRACKING).max(0.)
}

pub fn measure_text(text: &str, px: f32, font: Option<&Font>) -> f32 {
    if needs_shaping(text) {
        if let Some(run) = system::shape(text, px) { return run.width as f32; }
    }
    let Some(f) = font else {
        return text.chars().count() as f32 * px * 0.55;
    };
    text.chars()
        .map(|c| advance(f.metrics(c, px).advance_width, px))
        .sum()
}

pub fn fit(text: &str, px: f32, font: Option<&Font>, limit: f32) -> String {
    let text = text.trim();
    if measure_text(text, px, font) <= limit {
        return text.into();
    }
    if needs_shaping(text) {
        let mut cut = text.to_owned();
        while cut.pop().is_some() && measure_text(&cut, px, font) > limit - px {}
        return format!("{}…", cut.trim_end());
    }
    let mut width = measure_text("…", px, font);
    for (i, c) in text.char_indices() {
        width += font.map_or(px * 0.55, |f| advance(f.metrics(c, px).advance_width, px));
        if width > limit {
            return format!("{}…", text[..i].trim_end());
        }
    }
    text.into()
}

#[test]
fn bundled_faces_and_tracked_truncation() {
    for bold in [false, true] {
        let font = inter(bold).unwrap();
        let line = fit("Résumé — detailed project notes.pdf", 14., Some(font), 110.);
        assert!(line.ends_with('…'));
        assert!(measure_text(&line, 14., Some(font)) <= 110.);
        assert_eq!(advance(10., 20.), 8.8);
    }
}

pub fn draw_text(
    pixmap: &mut Pixmap,
    font: &Font,
    text: &str,
    px: f32,
    start_x: i32,
    baseline_y: i32,
    rgb: (u8, u8, u8),
) {
    let w = pixmap.width() as i32;
    let h = pixmap.height() as i32;
    let data = pixmap.data_mut();
    if needs_shaping(text) {
        if let Some(run) = system::shape(text, px) {
            let top = baseline_y - run.ascent;
            for y in 0..run.height {
                for x in 0..run.width {
                    let (dx, dy, cov) = (start_x + x, top + y, run.cover[(y * run.width + x) as usize]);
                    if cov == 0 || dx < 0 || dy < 0 || dx >= w || dy >= h { continue; }
                    let at = ((dy * w + dx) * 4) as usize;
                    let sa = cov as f32 / 255.;
                    for (i, c) in [rgb.0, rgb.1, rgb.2, 255].into_iter().enumerate() {
                        data[at + i] = (c as f32 * sa + data[at + i] as f32 * (1. - sa)).min(255.) as u8;
                    }
                }
            }
            return;
        }
    }
    let mut pen_x = start_x as f32;

    for ch in text.chars() {
        let (metrics, bitmap) = font.rasterize(ch, px);
        let gx0 = pen_x.round() as i32 + metrics.xmin;
        let gy0 = baseline_y - metrics.height as i32 - metrics.ymin;

        for row in 0..metrics.height {
            let dy = gy0 + row as i32;
            if dy < 0 || dy >= h {
                continue;
            }
            for col in 0..metrics.width {
                let dx = gx0 + col as i32;
                if dx < 0 || dx >= w {
                    continue;
                }
                let cov = bitmap[row * metrics.width + col];
                if cov == 0 {
                    continue;
                }
                let idx = ((dy * w + dx) * 4) as usize;
                let sa = cov as f32 / 255.0;
                let inv = 1.0 - sa;
                data[idx] = (rgb.0 as f32 * sa + data[idx] as f32 * inv).min(255.0) as u8;
                data[idx + 1] = (rgb.1 as f32 * sa + data[idx + 1] as f32 * inv).min(255.0) as u8;
                data[idx + 2] = (rgb.2 as f32 * sa + data[idx + 2] as f32 * inv).min(255.0) as u8;
                data[idx + 3] = (sa * 255.0 + data[idx + 3] as f32 * inv).min(255.0) as u8;
            }
        }
        pen_x += advance(metrics.advance_width, px);
    }
}

/// Scripts that Inter does not cover, or whose letters join and reorder.
pub fn needs_shaping(text: &str) -> bool {
    text.chars().any(|c| matches!(c as u32, 0x0590..=0x1DFF | 0x2E80..=0xD7FF | 0xF900..=0xFAFF | 0xFB1D..=0xFEFC))
}

/// Text drawn by Windows itself, which shapes every script it ships a font for.
mod system {
    use std::{cell::RefCell, rc::Rc};
    use windows::{Win32::{Foundation::{COLORREF, SIZE}, Graphics::Gdi::*}, core::HSTRING};

    pub struct Run { pub cover: Vec<u8>, pub width: i32, pub height: i32, pub ascent: i32 }

    fn face(text: &str) -> &'static str {
        match text.chars().map(|c| c as u32).find(|c| *c >= 0x0590 && !(0x1E00..0x2E80).contains(c)).unwrap_or(0) {
            0x0900..=0x0DFF => "Nirmala UI",
            0x3040..=0x30FF => "Yu Gothic UI",
            0x1100..=0x11FF | 0xAC00..=0xD7FF => "Malgun Gothic",
            0x2E80..=0x9FFF => "Microsoft YaHei UI",
            0x0E00..=0x0EFF => "Leelawadee UI",
            _ => "Segoe UI",
        }
    }

    pub fn shape(text: &str, px: f32) -> Option<Rc<Run>> {
        // The notch redraws the same few lines many times a second.
        thread_local!(static RECENT: RefCell<Vec<(String, u32, Rc<Run>)>> = const { RefCell::new(Vec::new()) });
        RECENT.with(|recent| {
            let mut recent = recent.borrow_mut();
            if let Some(hit) = recent.iter().find(|r| r.0 == text && r.1 == px.to_bits()) { return Some(Rc::clone(&hit.2)); }
            let run = Rc::new(unsafe { draw(text, px) }?);
            if recent.len() >= 24 { recent.remove(0); }
            recent.push((text.to_owned(), px.to_bits(), Rc::clone(&run)));
            Some(run)
        })
    }

    unsafe fn draw(text: &str, px: f32) -> Option<Run> {
        unsafe {
            let dc = CreateCompatibleDC(None);
            if dc.is_invalid() { return None; }
            let font = CreateFontW(-(px.round() as i32), 0, 0, 0, 500, 0, 0, 0, 1, 0, 0, 4, 0, &HSTRING::from(face(text)));
            let old_font = SelectObject(dc, font);
            let wide: Vec<u16> = text.encode_utf16().collect();
            let (mut size, mut metrics) = (SIZE::default(), TEXTMETRICW::default());
            let _ = GetTextExtentPoint32W(dc, &wide, &mut size);
            let _ = GetTextMetricsW(dc, &mut metrics);
            let (width, height) = (size.cx + 2, size.cy);
            let mut run = None;
            if (1..=8192).contains(&width) && (1..=512).contains(&height) {
                let info = BITMAPINFO { bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32, biWidth: width, biHeight: -height,
                    biPlanes: 1, biBitCount: 32, ..Default::default() }, ..Default::default() };
                let mut bits = std::ptr::null_mut();
                if let Ok(bitmap) = CreateDIBSection(dc, &info, DIB_RGB_COLORS, &mut bits, None, 0) {
                    let old = SelectObject(dc, bitmap);
                    SetBkMode(dc, TRANSPARENT);
                    SetTextColor(dc, COLORREF(0x00FF_FFFF));
                    let _ = TextOutW(dc, 0, 0, &wide);
                    let _ = GdiFlush();
                    if !bits.is_null() {
                        let raw = std::slice::from_raw_parts(bits as *const u8, (width * height * 4) as usize);
                        run = Some(Run { cover: raw.chunks_exact(4).map(|p| p[1]).collect(), width, height, ascent: metrics.tmAscent });
                    }
                    SelectObject(dc, old);
                    let _ = DeleteObject(bitmap);
                }
            }
            SelectObject(dc, old_font);
            let _ = DeleteObject(font);
            let _ = DeleteDC(dc);
            run
        }
    }
}
