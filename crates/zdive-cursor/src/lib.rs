pub mod annotate;
pub mod apps;
pub mod clipboard;
pub mod cv_watch;
pub mod input;
pub mod lens;
pub mod overlay;
pub mod screenshot;
pub mod typography;

pub use annotate::{clear_screen_annotations, show_screen_annotations, AnnotationItem};
pub use apps::{AppCatalog, FileEntry, InstalledApp};
pub use clipboard::{
    clipboard_read, clipboard_write_files, clipboard_write_image_file, clipboard_write_image_rgba,
    clipboard_write_text, ClipboardContent,
};
pub use cv_watch::{
    capture_cv_frame, capture_cv_region, wait_for_visual_transition,
    wait_for_visual_transition_cancellable, CvTransitionReport, FrameDelta, LumaFrame,
};
pub use input::{
    catmull_rom_resample, compute_eased_relative_steps, compute_relative_drag_steps,
    emergency_release_all_inputs, ensure_foreground_pointer_allowed, focus_window_by_hwnd,
    foreground_window_rect, generate_arc_points, generate_ellipse_points, generate_star_points,
    held_inputs_count, hold_key, hover_point, is_synthetic_escape_active, manage_window_hwnd,
    mouse_click, mouse_drag, mouse_drag_cancellable, mouse_drag_drop, mouse_drag_ext,
    mouse_draw_strokes, mouse_scroll, relative_move, send_hotkey, subdivide_polyline,
    type_unicode_text, BatchCursorScope, DragOptions, EaseCurve, MouseButton, WindowAction,
};
pub use lens::{
    classify_lens_stroke, DiveLensStore, LensGesture, LensMode, LensSelection, MonitorBinding,
};
pub use overlay::{CursorAnimator, CursorState};
pub use screenshot::{
    capture_screenshot, capture_snippet, capture_snippet_sized, ScreenResolution, ScreenshotResult,
    ScreenshotScope, SnippetResult,
};
