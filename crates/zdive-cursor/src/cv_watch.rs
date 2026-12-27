use crate::screenshot::capture_scaled_bgra;
use anyhow::{anyhow, Result};
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::UI::WindowsAndMessaging::{
    GetForegroundWindow, GetSystemMetrics, GetWindowRect, SM_CXSCREEN, SM_CYSCREEN,
};

pub const CV_W: usize = 96;
pub const CV_H: usize = 54;
pub const TILE_COLS: usize = 8;
pub const TILE_ROWS: usize = 6;
pub const TOTAL_TILES: usize = TILE_COLS * TILE_ROWS; // 48 tiles (12x9 px each)

/// Ultra-lightweight pure-Rust 96x54 luma + Sobel-edge frame (~10 KB) for ~30 Hz temporal
/// screen-state change detection with <0.1 ms comparison latency and ~3-6 ms GDI capture.
#[derive(Debug, Clone)]
pub struct LumaFrame {
    pub hwnd: isize,
    pub bounds: (i32, i32, i32, i32),
    /// Optional explicit screen-space crop `(left, top, width, height)` so temporal CV watches
    /// can monitor ONLY a specific board/panel/canvas and ignore background PiP videos or ads!
    pub region: Option<(i32, i32, i32, i32)>,
    pub luma: Vec<u8>,
    pub edges: Vec<u8>,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct FrameDelta {
    pub global_mad: f32,
    pub edge_mad: f32,
    pub changed_tiles: usize,
    pub max_tile_mad: f32,
    pub window_switched: bool,
}

impl FrameDelta {
    /// Whether this delta represents a meaningful visual UI state transition (not cursor blink/noise).
    pub fn is_visual_change(&self) -> bool {
        self.window_switched
            || self.changed_tiles >= 2
            || self.global_mad >= 3.2
            || self.edge_mad >= 4.0
            || self.max_tile_mad >= 14.0
    }

    /// Whether two consecutive frames during settling have stabilized (animation/render finished).
    pub fn is_settled(&self) -> bool {
        !self.window_switched
            && self.changed_tiles == 0
            && self.global_mad < 1.8
            && self.edge_mad < 2.2
    }
}

#[derive(Debug, Clone)]
pub struct CvTransitionReport {
    pub changed: bool,
    pub settled: bool,
    pub onset_ms: Option<u64>,
    pub total_ms: u64,
    pub changed_tiles: usize,
    pub global_mad: f32,
    pub window_switched: bool,
    pub frames_sampled: usize,
}

impl CvTransitionReport {
    /// Compact single-line telemetry note appended to tool results so the model immediately knows
    /// whether the screen visually updated or whether an action had no visible effect.
    pub fn summary_tag(&self) -> String {
        if self.changed {
            let win_note = if self.window_switched { ", window switched" } else { "" };
            let settle_note = if self.settled { "settled" } else { "updating" };
            format!(
                "[CV: screen changed ({}/{} tiles{}, onset {}ms, {} in {}ms)]",
                self.changed_tiles,
                TOTAL_TILES,
                win_note,
                self.onset_ms.unwrap_or(self.total_ms),
                settle_note,
                self.total_ms
            )
        } else {
            format!("[CV: no visual screen change in {}ms]", self.total_ms)
        }
    }
}

impl LumaFrame {
    /// Builds a `LumaFrame` from a `CV_W x CV_H` BGRA buffer (Rec.601 integer luma + fast gradient map).
    pub fn from_bgra(hwnd: isize, bounds: (i32, i32, i32, i32), bgra: &[u8]) -> Result<Self> {
        let pixels = CV_W * CV_H;
        if bgra.len() < pixels * 4 {
            return Err(anyhow!(
                "BGRA buffer too small for CV frame: {} < {}",
                bgra.len(),
                pixels * 4
            ));
        }
        let mut luma = vec![0u8; pixels];
        for (i, px) in bgra.chunks_exact(4).take(pixels).enumerate() {
            // Integer Rec.601 luma: (77*R + 150*G + 29*B) >> 8
            luma[i] = ((77u32 * px[2] as u32 + 150u32 * px[1] as u32 + 29u32 * px[0] as u32) >> 8)
                as u8;
        }
        let edges = compute_edge_map(&luma);
        Ok(Self {
            hwnd,
            bounds,
            region: None,
            luma,
            edges,
        })
    }

    /// Builds a `LumaFrame` directly from a grayscale luma slice (used in unit tests).
    pub fn from_luma(hwnd: isize, bounds: (i32, i32, i32, i32), luma: Vec<u8>) -> Self {
        let edges = compute_edge_map(&luma);
        Self {
            hwnd,
            bounds,
            region: None,
            luma,
            edges,
        }
    }

    /// Computes global MAD, Sobel edge-energy MAD, and spatial 8x6 tile change counts against `other`.
    pub fn diff(&self, other: &LumaFrame) -> FrameDelta {
        let window_switched = self.hwnd != 0 && other.hwnd != 0 && self.hwnd != other.hwnd;
        let tile_w = CV_W / TILE_COLS; // 12
        let tile_h = CV_H / TILE_ROWS; // 9
        let tile_pixels = (tile_w * tile_h) as f32;

        let mut total_luma_diff = 0u64;
        let mut total_edge_diff = 0u64;
        let mut changed_tiles = 0usize;
        let mut max_tile_mad = 0.0f32;

        for tr in 0..TILE_ROWS {
            let y0 = tr * tile_h;
            for tc in 0..TILE_COLS {
                let x0 = tc * tile_w;
                let mut t_luma = 0u32;
                let mut t_edge = 0u32;
                for y in y0..(y0 + tile_h) {
                    let row_off = y * CV_W + x0;
                    for x in 0..tile_w {
                        let idx = row_off + x;
                        t_luma += self.luma[idx].abs_diff(other.luma[idx]) as u32;
                        t_edge += self.edges[idx].abs_diff(other.edges[idx]) as u32;
                    }
                }
                total_luma_diff += t_luma as u64;
                total_edge_diff += t_edge as u64;

                let tile_luma_mad = t_luma as f32 / tile_pixels;
                let tile_edge_mad = t_edge as f32 / tile_pixels;
                if tile_luma_mad > max_tile_mad {
                    max_tile_mad = tile_luma_mad;
                }
                if tile_luma_mad >= 7.0 || tile_edge_mad >= 9.0 {
                    changed_tiles += 1;
                }
            }
        }

        let total_px = (CV_W * CV_H) as f32;
        FrameDelta {
            global_mad: total_luma_diff as f32 / total_px,
            edge_mad: total_edge_diff as f32 / total_px,
            changed_tiles,
            max_tile_mad,
            window_switched,
        }
    }
}

/// Fast integer Sobel-like gradient magnitude map: emphasizes crisp UI structure (buttons, text,
/// popups, panels) while ignoring gradual lighting/animation noise.
fn compute_edge_map(luma: &[u8]) -> Vec<u8> {
    let mut edges = vec![0u8; CV_W * CV_H];
    for y in 1..(CV_H - 1) {
        let row = y * CV_W;
        let up = (y - 1) * CV_W;
        let dn = (y + 1) * CV_W;
        for x in 1..(CV_W - 1) {
            let dx = luma[row + x + 1].abs_diff(luma[row + x - 1]) as u16;
            let dy = luma[dn + x].abs_diff(luma[up + x]) as u16;
            edges[row + x] = ((dx + dy) >> 1).min(255) as u8;
        }
    }
    edges
}

/// Captures a 96x54 luma+edge CV frame of the active foreground window (or monitor fallback)
/// in ~3-6 ms via hardware GDI `StretchBlt`.
pub fn capture_cv_frame(prefer_hwnd: Option<isize>) -> Result<LumaFrame> {
    capture_cv_region(prefer_hwnd, None)
}

/// Captures a 96x54 luma+edge CV frame of either an explicit screen region `(left, top, w, h)`
/// or the active foreground window (when `region` is `None`). Region-scoped watching prevents
/// unrelated animations elsewhere on screen (e.g. YouTube PiP videos, clocks, ads) from causing
/// false wakeups during `wait(until_change:true)`.
pub fn capture_cv_region(
    prefer_hwnd: Option<isize>,
    region: Option<(i32, i32, i32, i32)>,
) -> Result<LumaFrame> {
    if let Some((left, top, width, height)) = region.filter(|(_, _, w, h)| *w >= 24 && *h >= 24) {
        let fg_raw = unsafe {
            let fg = GetForegroundWindow();
            if !fg.0.is_null() {
                fg.0 as isize
            } else {
                prefer_hwnd.unwrap_or(0)
            }
        };
        let bgra = capture_scaled_bgra(None, left, top, width, height, CV_W as i32, CV_H as i32)?;
        let mut frame = LumaFrame::from_bgra(fg_raw, (left, top, width, height), &bgra)?;
        frame.region = Some((left, top, width, height));
        return Ok(frame);
    }

    let (target_hwnd, hwnd_raw, left, top, width, height) = unsafe {
        let fg = GetForegroundWindow();
        let chosen = if !fg.0.is_null() {
            fg
        } else if let Some(raw) = prefer_hwnd.filter(|&h| h != 0) {
            HWND(raw as *mut _)
        } else {
            HWND(std::ptr::null_mut())
        };
        let mut r = RECT::default();
        if !chosen.0.is_null()
            && GetWindowRect(chosen, &mut r).is_ok()
            && (r.right - r.left) > 40
            && (r.bottom - r.top) > 40
        {
            (
                Some(chosen),
                chosen.0 as isize,
                r.left,
                r.top,
                r.right - r.left,
                r.bottom - r.top,
            )
        } else {
            (
                None,
                0,
                0,
                0,
                GetSystemMetrics(SM_CXSCREEN),
                GetSystemMetrics(SM_CYSCREEN),
            )
        }
    };

    let bgra = capture_scaled_bgra(
        target_hwnd,
        left,
        top,
        width,
        height,
        CV_W as i32,
        CV_H as i32,
    )?;
    LumaFrame::from_bgra(hwnd_raw, (left, top, width, height), &bgra)
}

/// Pure-Rust temporal CV transition detector:
/// 1. Polls 96x54 luma+edge frames at ~30 Hz (`poll_ms`) until visual change onset vs `baseline`
///    (or exits immediately once `onset_timeout_ms` elapses with no visible change).
/// 2. Once visual change starts, tracks frame-to-frame temporal velocity and returns the INSTANT
///    the screen stabilizes (`motion.is_settled()`), eliminating slow fixed post-click waits!
pub fn wait_for_visual_transition(
    baseline: &LumaFrame,
    onset_timeout_ms: u64,
    settle_timeout_ms: u64,
    poll_ms: u64,
) -> CvTransitionReport {
    wait_for_visual_transition_cancellable(baseline, onset_timeout_ms, settle_timeout_ms, poll_ms, || false)
}

/// Cancellable variant of `wait_for_visual_transition` for long passive monitoring waits (e.g.
/// `wait(ms=15000, until_change=true)` while waiting for a friend's reply in continuous chat mode):
/// wakes up the instant the screen changes OR `is_cancelled()` returns true (<100ms abort!).
pub fn wait_for_visual_transition_cancellable<F: Fn() -> bool>(
    baseline: &LumaFrame,
    onset_timeout_ms: u64,
    settle_timeout_ms: u64,
    poll_ms: u64,
    is_cancelled: F,
) -> CvTransitionReport {
    let started = Instant::now();
    let poll = Duration::from_millis(poll_ms.clamp(16, 200));
    let onset_limit = Duration::from_millis(onset_timeout_ms);
    let total_limit = Duration::from_millis(onset_timeout_ms + settle_timeout_ms);

    let mut prev = baseline.clone();
    let mut onset_ms: Option<u64> = None;
    let mut best_tiles = 0usize;
    let mut best_mad = 0.0f32;
    let mut window_switched = false;
    let mut frames_sampled = 0usize;
    let mut quiet_ticks = 0usize;

    loop {
        if is_cancelled() {
            break;
        }
        std::thread::sleep(poll);
        if is_cancelled() {
            break;
        }
        let elapsed = started.elapsed();
        let frame_t0 = Instant::now();
        let Ok(cur) = capture_cv_region(Some(baseline.hwnd), baseline.region) else {
            break;
        };
        let frame_ms = frame_t0.elapsed().as_millis() as u64;
        frames_sampled += 1;

        let vs_base = cur.diff(baseline);
        let vs_prev = cur.diff(&prev);
        if vs_base.changed_tiles > best_tiles {
            best_tiles = vs_base.changed_tiles;
        }
        if vs_base.global_mad > best_mad {
            best_mad = vs_base.global_mad;
        }
        window_switched |= vs_base.window_switched;

        // Guard against slow OpenGL/Vulkan DWM readback (e.g. 4K Blender viewport on integrated GPU):
        // if a single 96x54 capture took >120ms, never loop repeatedly and stall for 1.6+ seconds!
        if frame_ms > 120 && onset_timeout_ms <= 1200 {
            let changed = vs_base.is_visual_change();
            return CvTransitionReport {
                changed,
                settled: true,
                onset_ms: changed.then_some(elapsed.as_millis() as u64),
                total_ms: elapsed.as_millis() as u64,
                changed_tiles: best_tiles,
                global_mad: best_mad,
                window_switched,
                frames_sampled,
            };
        }

        if onset_ms.is_none() {
            if vs_base.is_visual_change() {
                onset_ms = Some(elapsed.as_millis() as u64);
                quiet_ticks = 0;
            } else if elapsed >= onset_limit {
                return CvTransitionReport {
                    changed: false,
                    settled: true,
                    onset_ms: None,
                    total_ms: elapsed.as_millis() as u64,
                    changed_tiles: best_tiles,
                    global_mad: best_mad,
                    window_switched,
                    frames_sampled,
                };
            }
        } else {
            // Visual transition already started; return the moment consecutive frames settle!
            if vs_prev.is_settled() {
                quiet_ticks += 1;
                if quiet_ticks >= 1 {
                    return CvTransitionReport {
                        changed: true,
                        settled: true,
                        onset_ms,
                        total_ms: elapsed.as_millis() as u64,
                        changed_tiles: best_tiles,
                        global_mad: best_mad,
                        window_switched,
                        frames_sampled,
                    };
                }
            } else {
                quiet_ticks = 0;
            }
            if elapsed >= total_limit {
                return CvTransitionReport {
                    changed: true,
                    settled: false,
                    onset_ms,
                    total_ms: elapsed.as_millis() as u64,
                    changed_tiles: best_tiles,
                    global_mad: best_mad,
                    window_switched,
                    frames_sampled,
                };
            }
        }

        prev = cur;
    }

    CvTransitionReport {
        changed: onset_ms.is_some(),
        settled: false,
        onset_ms,
        total_ms: started.elapsed().as_millis() as u64,
        changed_tiles: best_tiles,
        global_mad: best_mad,
        window_switched,
        frames_sampled,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_localized_popup_change_and_ignores_identical_frames() {
        let base = LumaFrame::from_luma(100, (0, 0, 1920, 1080), vec![20u8; CV_W * CV_H]);
        let same = LumaFrame::from_luma(100, (0, 0, 1920, 1080), vec![20u8; CV_W * CV_H]);
        let d0 = same.diff(&base);
        assert!(!d0.is_visual_change());
        assert!(d0.is_settled());

        // Simulate a small crisp dropdown menu opening in 4 tiles (24x18 px on 96x54 grid)
        let mut popup = vec![20u8; CV_W * CV_H];
        for y in 10..28 {
            for x in 24..48 {
                popup[y * CV_W + x] = 220;
            }
        }
        let changed = LumaFrame::from_luma(100, (0, 0, 1920, 1080), popup);
        let d1 = changed.diff(&base);
        assert!(d1.is_visual_change(), "expected localized popup to trigger visual change: {:?}", d1);
        assert!(d1.changed_tiles >= 2);
        // Once popup stops animating, consecutive frames immediately report settled!
        let settled = changed.diff(&changed);
        assert!(settled.is_settled());
    }
}
