pub mod chromium;
pub mod engine;
pub mod types;
pub mod watcher;

pub use engine::{is_browser_process, is_self_window, score_browser_tab_match, UiaActionResult, UiaEngine};
pub use types::{BrowserTab, Rect, UiAction, UiNode, UiSnapshot, WindowInfo};
pub use watcher::{UiaChangeSignal, UiaEventWatcher};
