use anyhow::{anyhow, Context, Result};
use arboard::{Clipboard, ImageData};
use std::borrow::Cow;
use std::ffi::c_void;
use std::path::{Path, PathBuf};

const CF_HDROP: u32 = 15;
const GMEM_MOVEABLE: u32 = 0x0002;
const GMEM_ZEROINIT: u32 = 0x0040;

#[repr(C)]
struct DropFilesHeader {
    p_files: u32,
    pt_x: i32,
    pt_y: i32,
    f_nc: i32,
    f_wide: i32,
}

#[link(name = "user32")]
unsafe extern "system" {
    fn OpenClipboard(hwnd_new_owner: *mut c_void) -> i32;
    fn EmptyClipboard() -> i32;
    fn SetClipboardData(u_format: u32, h_mem: *mut c_void) -> *mut c_void;
    fn CloseClipboard() -> i32;
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn GlobalAlloc(u_flags: u32, dw_bytes: usize) -> *mut c_void;
    fn GlobalLock(h_mem: *mut c_void) -> *mut c_void;
    fn GlobalUnlock(h_mem: *mut c_void) -> i32;
    fn GlobalFree(h_mem: *mut c_void) -> *mut c_void;
}

#[derive(Debug, Clone)]
pub enum ClipboardContent {
    Text(String),
    Image { width: usize, height: usize },
    Empty,
}

/// Reads current Windows clipboard text (truncated cleanly to `max_chars`), or reports if the
/// clipboard currently holds an image.
pub fn clipboard_read(max_chars: usize) -> Result<ClipboardContent> {
    let mut cb = Clipboard::new().context("failed to open Windows clipboard")?;
    match cb.get_text() {
        Ok(text) => {
            let cap = max_chars.clamp(64, 32_000);
            let truncated: String = text.chars().take(cap).collect();
            if truncated.is_empty() {
                if let Ok(img) = cb.get_image() {
                    return Ok(ClipboardContent::Image {
                        width: img.width,
                        height: img.height,
                    });
                }
                return Ok(ClipboardContent::Empty);
            }
            Ok(ClipboardContent::Text(truncated))
        }
        Err(_) => {
            if let Ok(img) = cb.get_image() {
                return Ok(ClipboardContent::Image {
                    width: img.width,
                    height: img.height,
                });
            }
            Ok(ClipboardContent::Empty)
        }
    }
}

/// Copies UTF-8 text to the Windows clipboard in <2ms.
pub fn clipboard_write_text(text: &str) -> Result<()> {
    let mut cb = Clipboard::new().context("failed to open Windows clipboard")?;
    cb.set_text(text.to_string())
        .context("failed to write text to Windows clipboard")
}

/// Copies RGBA8 image bytes directly to the Windows clipboard (ready for instant Ctrl+V paste!).
pub fn clipboard_write_image_rgba(width: usize, height: usize, rgba: Vec<u8>) -> Result<()> {
    let expected = width
        .checked_mul(height)
        .and_then(|px| px.checked_mul(4))
        .ok_or_else(|| anyhow!("clipboard image dimensions overflow: {}x{}", width, height))?;
    if rgba.len() != expected {
        return Err(anyhow!(
            "clipboard RGBA buffer size mismatch: got {}, expected {}",
            rgba.len(),
            expected
        ));
    }
    let mut cb = Clipboard::new().context("failed to open Windows clipboard")?;
    cb.set_image(ImageData {
        width,
        height,
        bytes: Cow::Owned(rgba),
    })
    .context("failed to write image to Windows clipboard")
}

/// Decodes a PNG or JPEG image file from disk (supports `"Downloads\\file.jpg"` shorthand!) and
/// copies its RGBA pixels directly onto the Windows clipboard (`CF_DIB`), ready for instant
/// `Ctrl+V` pasting into Excalidraw, Figma, Paint, Google Docs, Discord, or WhatsApp!
pub fn clipboard_write_image_file(raw_path: &str) -> Result<(PathBuf, u32, u32)> {
    let p = resolve_user_file_path(raw_path);
    if !p.exists() {
        return Err(anyhow!("image file not found: {}", p.display()));
    }
    let img = image::open(&p)
        .with_context(|| format!("failed to decode image file {}", p.display()))?
        .to_rgba8();
    let (w, h) = img.dimensions();
    clipboard_write_image_rgba(w as usize, h as usize, img.into_raw())?;
    Ok((p, w, h))
}

/// Places one or more existing file/folder paths on the Windows clipboard in standard `CF_HDROP`
/// format (identical to Ctrl+C in File Explorer), ready for instant `Ctrl+V` file paste into
/// Discord, WhatsApp, Slack, Gmail, File Explorer, or any file-accepting app!
pub fn clipboard_write_files(paths: &[String]) -> Result<Vec<PathBuf>> {
    let mut resolved = Vec::new();
    for raw in paths {
        let p = resolve_user_file_path(raw);
        if !p.exists() {
            return Err(anyhow!("file not found for clipboard copy: {}", p.display()));
        }
        let abs = std::fs::canonicalize(&p).unwrap_or(p);
        // Strip Windows \\?\ extended-length prefix so Explorer/Chromium CF_HDROP consumers accept it
        let clean_str = abs.to_string_lossy();
        let normalized = clean_str
            .strip_prefix(r"\\?\")
            .map(PathBuf::from)
            .unwrap_or(abs);
        resolved.push(normalized);
    }
    if resolved.is_empty() {
        return Err(anyhow!("clipboard_copy_files requires at least one file path"));
    }

    let payload = build_cf_hdrop_bytes(&resolved);
    unsafe {
        let hglobal = GlobalAlloc(GMEM_MOVEABLE | GMEM_ZEROINIT, payload.len());
        if hglobal.is_null() {
            return Err(anyhow!("GlobalAlloc failed for CF_HDROP"));
        }
        let ptr = GlobalLock(hglobal) as *mut u8;
        if ptr.is_null() {
            GlobalFree(hglobal);
            return Err(anyhow!("GlobalLock failed for CF_HDROP"));
        }
        std::ptr::copy_nonoverlapping(payload.as_ptr(), ptr, payload.len());
        GlobalUnlock(hglobal);

        if OpenClipboard(std::ptr::null_mut()) == 0 {
            GlobalFree(hglobal);
            return Err(anyhow!("OpenClipboard failed"));
        }
        EmptyClipboard();
        let set_ok = !SetClipboardData(CF_HDROP, hglobal).is_null();
        CloseClipboard();
        if !set_ok {
            GlobalFree(hglobal);
            return Err(anyhow!("SetClipboardData(CF_HDROP) failed"));
        }
    }
    Ok(resolved)
}

fn resolve_user_file_path(raw: &str) -> PathBuf {
    let t = raw.trim().trim_matches('"');
    let p = Path::new(t);
    if p.is_absolute() {
        return p.to_path_buf();
    }
    let profile = std::env::var("USERPROFILE").unwrap_or_else(|_| r"C:\Users\Public".into());
    let low = t.to_ascii_lowercase();
    for (prefix, folder) in [
        ("downloads\\", "Downloads"),
        ("downloads/", "Downloads"),
        ("desktop\\", "Desktop"),
        ("desktop/", "Desktop"),
        ("documents\\", "Documents"),
        ("documents/", "Documents"),
    ] {
        if low.starts_with(prefix) {
            return PathBuf::from(&profile)
                .join(folder)
                .join(&t[prefix.len()..]);
        }
    }
    PathBuf::from(t)
}

fn build_cf_hdrop_bytes(paths: &[PathBuf]) -> Vec<u8> {
    let header_size = std::mem::size_of::<DropFilesHeader>();
    let mut utf16: Vec<u16> = Vec::new();
    for p in paths {
        utf16.extend(p.to_string_lossy().encode_utf16());
        utf16.push(0);
    }
    utf16.push(0); // double-NUL terminator

    let header = DropFilesHeader {
        p_files: header_size as u32,
        pt_x: 0,
        pt_y: 0,
        f_nc: 0,
        f_wide: 1,
    };
    let mut buf = Vec::with_capacity(header_size + utf16.len() * 2);
    let hdr_bytes = unsafe {
        std::slice::from_raw_parts((&header as *const DropFilesHeader) as *const u8, header_size)
    };
    buf.extend_from_slice(hdr_bytes);
    for unit in utf16 {
        buf.extend_from_slice(&unit.to_le_bytes());
    }
    buf
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_valid_utf16_cf_hdrop_buffer() {
        assert_eq!(std::mem::size_of::<DropFilesHeader>(), 20);
        let bytes = build_cf_hdrop_bytes(&[PathBuf::from(r"C:\Temp\a.txt")]);
        // 20-byte header + (13 chars + 1 NUL + 1 final NUL) * 2 = 50 bytes
        assert_eq!(bytes.len(), 50);
        assert_eq!(u32::from_le_bytes(bytes[0..4].try_into().unwrap()), 20);
        assert_eq!(i32::from_le_bytes(bytes[16..20].try_into().unwrap()), 1);
        assert_eq!(&bytes[46..50], &[0, 0, 0, 0]);
    }
}
