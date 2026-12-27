use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Rect {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

impl Rect {
    pub fn width(&self) -> i32 {
        (self.right - self.left).max(0)
    }

    pub fn height(&self) -> i32 {
        (self.bottom - self.top).max(0)
    }

    pub fn is_empty(&self) -> bool {
        self.width() <= 0 || self.height() <= 0
    }

    pub fn center(&self) -> (i32, i32) {
        ((self.left + self.right) / 2, (self.top + self.bottom) / 2)
    }

    pub fn area(&self) -> i64 {
        (self.width() as i64) * (self.height() as i64)
    }

    pub fn contains_point(&self, x: i32, y: i32) -> bool {
        !self.is_empty() && x >= self.left && x <= self.right && y >= self.top && y <= self.bottom
    }

    pub fn intersects(&self, other: &Rect) -> bool {
        !self.is_empty()
            && !other.is_empty()
            && self.left <= other.right
            && self.right >= other.left
            && self.top <= other.bottom
            && self.bottom >= other.top
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct WindowInfo {
    pub hwnd: isize,
    pub title: String,
    pub process_name: String,
    pub class_name: String,
    pub rect: Rect,
    pub is_minimized: bool,
    pub is_maximized: bool,
    pub is_foreground: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UiAction {
    Invoke,
    Value,
    Toggle,
    Select,
    Expand,
    Scroll,
}

impl UiAction {
    pub fn short_tag(&self) -> &'static str {
        match self {
            UiAction::Invoke => "inv",
            UiAction::Value => "val",
            UiAction::Toggle => "tog",
            UiAction::Select => "sel",
            UiAction::Expand => "exp",
            UiAction::Scroll => "scr",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UiNode {
    pub id: String,
    pub role: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub automation_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub value: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub state: Option<String>,
    pub rect: Rect,
    pub actions: Vec<UiAction>,
    #[serde(default)]
    pub has_focus: bool,
    #[serde(default)]
    pub is_enabled: bool,
    #[serde(skip)]
    pub runtime_id: Vec<i32>,
}

impl UiNode {
    pub fn is_interactive(&self) -> bool {
        !self.actions.is_empty()
            || matches!(
                self.role.as_str(),
                "btn" | "edit" | "link" | "chk" | "rad" | "tab" | "menu" | "item" | "combo" | "slider"
            )
    }

    pub fn center(&self) -> (i32, i32) {
        self.rect.center()
    }

    pub fn fingerprint(&self) -> String {
        format!(
            "{}|{}|{}",
            self.role,
            self.name.trim(),
            self.automation_id.trim()
        )
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BrowserTab {
    pub title: String,
    #[serde(default)]
    pub is_selected: bool,
    #[serde(default)]
    pub hwnd: isize,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub process_name: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct UiSnapshot {
    pub window: WindowInfo,
    pub open_windows: Vec<WindowInfo>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub browser_tabs: Vec<BrowserTab>,
    pub nodes: Vec<UiNode>,
    pub captured_ms: u64,
    pub is_sparse: bool,
}

impl UiSnapshot {
    /// Renders an ultra-compact, high-signal DOM representation (<500 tokens target).
    pub fn to_compact_prompt(&self, max_nodes: usize) -> String {
        let mut out = String::with_capacity(2048);
        let r = self.window.rect;
        out.push_str(&format!(
            "WIN: \"{}\" ({}) [{},{}..{},{}]\n",
            truncate_str(&self.window.title, 70),
            self.window.process_name,
            r.left,
            r.top,
            r.right,
            r.bottom
        ));

        if !self.open_windows.is_empty() {
            let titles: Vec<String> = self
                .open_windows
                .iter()
                .filter(|w| !crate::engine::is_self_window(w))
                .take(8)
                .map(|w| {
                    let proc_short = w
                        .process_name
                        .strip_suffix(".exe")
                        .or_else(|| w.process_name.strip_suffix(".EXE"))
                        .unwrap_or(&w.process_name);
                    if !proc_short.is_empty()
                        && !w
                            .title
                            .to_ascii_lowercase()
                            .contains(&proc_short.to_ascii_lowercase())
                    {
                        format!("\"{} ({})\"", truncate_str(&w.title, 30), proc_short)
                    } else {
                        format!("\"{}\"", truncate_str(&w.title, 34))
                    }
                })
                .collect();
            if !titles.is_empty() {
                out.push_str(&format!("OPEN: [{}]\n", titles.join(", ")));
            }
        }

        if !self.browser_tabs.is_empty() {
            let tab_labels: Vec<String> = self
                .browser_tabs
                .iter()
                .take(12)
                .map(|t| {
                    if t.is_selected {
                        format!("\"*ACTIVE* {}\"", truncate_str(&t.title, 34))
                    } else {
                        format!("\"{}\"", truncate_str(&t.title, 34))
                    }
                })
                .collect();
            out.push_str(&format!("TABS: [{}]\n", tab_labels.join(", ")));
        }

        let interactive_count = self.nodes.iter().filter(|n| n.is_interactive()).count();
        out.push_str(&format!(
            "UI ({} nodes, {} interactive, {}ms):\n",
            self.nodes.len(),
            interactive_count,
            self.captured_ms
        ));

        let mut shown = 0usize;
        for node in &self.nodes {
            if shown >= max_nodes {
                let remaining = self.nodes.len().saturating_sub(shown);
                if remaining > 0 {
                    out.push_str(&format!("... (+{} more)\n", remaining));
                }
                break;
            }
            let (cx, cy) = node.center();
            let mut line = format!("{} {} ", node.id, node.role);
            let name_limit = if matches!(node.role.as_str(), "text" | "item" | "link" | "edit") {
                120
            } else {
                64
            };
            if !node.name.is_empty() {
                line.push_str(&format!("\"{}\"", truncate_str(&node.name, name_limit)));
            } else if !node.automation_id.is_empty() {
                line.push_str(&format!("#{}", truncate_str(&node.automation_id, 36)));
            } else {
                line.push_str("\"\"");
            }
            if let Some(val) = &node.value {
                if !val.is_empty() && val != &node.name {
                    line.push_str(&format!(" val=\"{}\"", truncate_str(val, 64)));
                }
            }
            if let Some(st) = &node.state {
                line.push_str(&format!(" ({})", st));
            }
            if node.has_focus {
                line.push_str(" *FOCUS*");
            }
            line.push_str(&format!(" @({},{})", cx, cy));
            if !node.actions.is_empty() {
                let tags: Vec<&str> = node.actions.iter().map(|a| a.short_tag()).collect();
                line.push_str(&format!(" [{}]", tags.join(",")));
            }
            line.push('\n');
            out.push_str(&line);
            shown += 1;
        }

        if self.is_sparse {
            out.push_str(
                "[Note: UIA tree is sparse on this window; call screenshot(resolution=\"480p\") or \"720p\" if you need visual inspection.]\n",
            );
        }

        out
    }

    /// Computes a concise structural diff from a previous snapshot for real-time DOM-change steering.
    pub fn diff_from(&self, prev: &UiSnapshot) -> Option<String> {
        let mut lines = Vec::new();

        if self.window.hwnd != prev.window.hwnd || self.window.title != prev.window.title {
            lines.push(format!(
                "~ window changed: \"{}\" ({})",
                truncate_str(&self.window.title, 60),
                self.window.process_name
            ));
        }

        let prev_map: HashMap<String, &UiNode> =
            prev.nodes.iter().map(|n| (n.fingerprint(), n)).collect();
        let curr_set: HashSet<String> = self.nodes.iter().map(|n| n.fingerprint()).collect();

        let mut added = Vec::new();
        let mut changed = Vec::new();
        for node in &self.nodes {
            let fp = node.fingerprint();
            if let Some(old) = prev_map.get(&fp) {
                if node.value != old.value {
                    if let Some(v) = &node.value {
                        changed.push(format!(
                            "~ {} {} \"{}\" val=\"{}\"",
                            node.id,
                            node.role,
                            truncate_str(&node.name, 32),
                            truncate_str(v, 32)
                        ));
                    }
                } else if node.state != old.state {
                    if let Some(s) = &node.state {
                        changed.push(format!(
                            "~ {} {} \"{}\" ({})",
                            node.id,
                            node.role,
                            truncate_str(&node.name, 32),
                            s
                        ));
                    }
                } else if node.has_focus && !old.has_focus {
                    changed.push(format!(
                        "~ focused {} {} \"{}\"",
                        node.id,
                        node.role,
                        truncate_str(&node.name, 32)
                    ));
                }
            } else if node.is_interactive() || !node.name.is_empty() {
                added.push(format!(
                    "+ {} {} \"{}\"",
                    node.id,
                    node.role,
                    truncate_str(&node.name, 96)
                ));
            }
        }

        let removed_count = prev
            .nodes
            .iter()
            .filter(|n| !curr_set.contains(&n.fingerprint()))
            .count();

        for a in added.into_iter().take(6) {
            lines.push(a);
        }
        for c in changed.into_iter().take(4) {
            lines.push(c);
        }
        if removed_count > 0 && lines.is_empty() && removed_count >= 2 {
            lines.push(format!("- {} elements disappeared", removed_count));
        }

        if lines.is_empty() {
            None
        } else {
            Some(lines.join("\n"))
        }
    }

    pub fn find_node(&self, id: Option<&str>, name: Option<&str>) -> Option<&UiNode> {
        if let Some(id) = id {
            let id_trim = id.trim();
            if let Some(node) = self.nodes.iter().find(|n| n.id.eq_ignore_ascii_case(id_trim)) {
                return Some(node);
            }
        }
        if let Some(name) = name {
            let q = name.trim().to_ascii_lowercase();
            if q.is_empty() {
                return None;
            }
            // Prefer exact match on interactive node, then starts-with, then contains
            if let Some(n) = self
                .nodes
                .iter()
                .find(|n| n.is_interactive() && n.name.to_ascii_lowercase() == q)
            {
                return Some(n);
            }
            if let Some(n) = self
                .nodes
                .iter()
                .find(|n| n.name.to_ascii_lowercase() == q || n.automation_id.to_ascii_lowercase() == q)
            {
                return Some(n);
            }
            if let Some(n) = self
                .nodes
                .iter()
                .find(|n| n.is_interactive() && n.name.to_ascii_lowercase().contains(&q))
            {
                return Some(n);
            }
            return self
                .nodes
                .iter()
                .find(|n| n.name.to_ascii_lowercase().contains(&q));
        }
        None
    }
}

pub fn truncate_str(s: &str, max_chars: usize) -> String {
    let cleaned: String = s
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    let trimmed = cleaned.trim();
    if trimmed.chars().count() <= max_chars {
        trimmed.to_string()
    } else {
        let mut out: String = trimmed.chars().take(max_chars.saturating_sub(1)).collect();
        out.push('…');
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compact_prompt_is_concise_and_diffs_cleanly() {
        let snap1 = UiSnapshot {
            window: WindowInfo {
                hwnd: 1,
                title: "Calculator".into(),
                process_name: "CalculatorApp.exe".into(),
                rect: Rect { left: 0, top: 0, right: 320, bottom: 500 },
                ..Default::default()
            },
            open_windows: vec![],
            browser_tabs: vec![],
            nodes: vec![
                UiNode {
                    id: "e1".into(),
                    role: "btn".into(),
                    name: "Seven".into(),
                    automation_id: "num7Button".into(),
                    value: None,
                    state: None,
                    rect: Rect { left: 10, top: 200, right: 80, bottom: 250 },
                    actions: vec![UiAction::Invoke],
                    has_focus: false,
                    is_enabled: true,
                    runtime_id: vec![1],
                },
                UiNode {
                    id: "e2".into(),
                    role: "text".into(),
                    name: "Display is 0".into(),
                    automation_id: "CalculatorResults".into(),
                    value: Some("0".into()),
                    state: None,
                    rect: Rect { left: 10, top: 60, right: 300, bottom: 120 },
                    actions: vec![],
                    has_focus: false,
                    is_enabled: true,
                    runtime_id: vec![2],
                },
            ],
            captured_ms: 12,
            is_sparse: false,
        };

        let prompt = snap1.to_compact_prompt(50);
        assert!(prompt.contains("WIN: \"Calculator\""));
        assert!(prompt.contains("e1 btn \"Seven\" @(45,225) [inv]"));
        assert!(prompt.len() < 400);

        let mut snap2 = snap1.clone();
        snap2.nodes[1].value = Some("7".into());
        let diff = snap2.diff_from(&snap1).expect("should produce diff");
        assert!(diff.contains("val=\"7\""));
    }

    #[test]
    fn prompt_renders_browser_tabs_and_hides_own_zdive_window() {
        let snap = UiSnapshot {
            window: WindowInfo {
                hwnd: 10,
                title: "Main: (39) lofi music - YouTube".into(),
                process_name: "Dia.exe".into(),
                rect: Rect { left: 0, top: 0, right: 1920, bottom: 1080 },
                is_foreground: true,
                ..Default::default()
            },
            open_windows: vec![
                WindowInfo {
                    hwnd: 10,
                    title: "Main: (39) lofi music - YouTube".into(),
                    process_name: "Dia.exe".into(),
                    ..Default::default()
                },
                WindowInfo {
                    hwnd: 99,
                    title: "Zdive".into(),
                    process_name: "zdive.exe".into(),
                    ..Default::default()
                },
            ],
            browser_tabs: vec![
                BrowserTab {
                    title: "WhatsApp".into(),
                    is_selected: false,
                    hwnd: 10,
                    process_name: "Dia.exe".into(),
                },
                BrowserTab {
                    title: "(39) lofi music".into(),
                    is_selected: true,
                    hwnd: 10,
                    process_name: "Dia.exe".into(),
                },
            ],
            nodes: vec![],
            captured_ms: 8,
            is_sparse: false,
        };
        let prompt = snap.to_compact_prompt(50);
        assert!(!prompt.contains("\"Zdive\""));
        assert!(prompt.contains("TABS: [\"WhatsApp\", \"*ACTIVE* (39) lofi music\"]"));
        assert!(crate::score_browser_tab_match("WhatsApp", &["whatsapp".into()]) >= 90);
        assert!(crate::score_browser_tab_match("(39) lofi music", &["lofi music".into()]) >= 70);
        assert!(crate::is_browser_process("Dia.exe"));
        assert!(!crate::is_browser_process("msedgewebview2.exe"));

        let r1 = Rect { left: 100, top: 100, right: 200, bottom: 160 };
        let r2 = Rect { left: 150, top: 120, right: 260, bottom: 200 };
        let r3 = Rect { left: 300, top: 300, right: 350, bottom: 350 };
        assert_eq!(r1.area(), 6000);
        assert!(r1.contains_point(150, 130));
        assert!(!r1.contains_point(99, 130));
        assert!(r1.intersects(&r2));
        assert!(!r1.intersects(&r3));
    }
}
