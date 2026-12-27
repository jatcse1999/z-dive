//! Workflow verification predicates and non-blocking background verification tracker
//! with strict scene-generation fencing.

use zdive_core::VerificationState;
use zdive_uia::UiSnapshot;
use parking_lot::RwLock;
use std::sync::Arc;
use std::time::Instant;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerificationCheck {
    pub state: VerificationState,
    pub evidence: String,
    pub needs_escalation: bool,
}

impl VerificationCheck {
    pub fn verified(evidence: impl Into<String>) -> Self {
        Self {
            state: VerificationState::Verified,
            evidence: evidence.into(),
            needs_escalation: false,
        }
    }

    pub fn checking(evidence: impl Into<String>) -> Self {
        Self {
            state: VerificationState::Checking,
            evidence: evidence.into(),
            needs_escalation: true,
        }
    }

    pub fn uncertain(evidence: impl Into<String>) -> Self {
        Self {
            state: VerificationState::Uncertain,
            evidence: evidence.into(),
            needs_escalation: true,
        }
    }

    pub fn blocked(evidence: impl Into<String>) -> Self {
        Self {
            state: VerificationState::Blocked,
            evidence: evidence.into(),
            needs_escalation: false,
        }
    }
}

/// Verifies YouTube channel's Popular tab is actively selected and results belong to `channel_hint`.
pub fn verify_youtube_popular(snap: &UiSnapshot, channel_hint: &str) -> VerificationCheck {
    let ch = channel_hint.trim().to_ascii_lowercase();
    let title_low = snap.window.title.to_ascii_lowercase();
    let channel_present = ch.is_empty()
        || title_low.contains(&ch)
        || snap
            .nodes
            .iter()
            .any(|n| n.name.to_ascii_lowercase().contains(&ch));

    let popular_selected = snap.nodes.iter().any(|n| {
        let name = n.name.trim().to_ascii_lowercase();
        (name == "popular" || name.starts_with("popular "))
            && n.state
                .as_deref()
                .is_some_and(|st| st.contains("selected") || st.contains("checked"))
    });

    if channel_present && popular_selected {
        VerificationCheck::verified(format!(
            "Popular tab selected on {} channel.",
            if channel_hint.is_empty() {
                "YouTube"
            } else {
                channel_hint
            }
        ))
    } else if !channel_present {
        VerificationCheck::checking(format!(
            "Channel '{}' not yet visible on current YouTube page.",
            channel_hint
        ))
    } else {
        VerificationCheck::checking(
            "Popular sort chip is not selected yet (do not substitute Latest).",
        )
    }
}

/// Verifies WhatsApp displays BOTH the expected chat header AND a writable message composer
/// (never mistaking the sidebar chat-search box for the message composer!).
pub fn verify_whatsapp_chat_ready(snap: &UiSnapshot, contact_hint: &str) -> VerificationCheck {
    let contact = contact_hint.trim().to_ascii_lowercase();
    let win_h = snap.window.rect.height().max(1);
    let win_top = snap.window.rect.top;

    let composer = snap.nodes.iter().find(|n| {
        if !n.is_enabled || !matches!(n.role.as_str(), "edit" | "combo") {
            return false;
        }
        let low = n.name.to_ascii_lowercase();
        let is_search = low.contains("search") || low.contains("address");
        if is_search {
            return false;
        }
        let (_, cy) = n.center();
        let lower_half = (cy - win_top) as f32 / win_h as f32 >= 0.55;
        low.contains("type a message") || low.contains("message") || lower_half
    });

    let header_ok = contact.is_empty()
        || snap.nodes.iter().any(|n| {
            let low = n.name.to_ascii_lowercase();
            let (_, cy) = n.center();
            let upper_content = (cy - win_top) as f32 / win_h as f32 <= 0.35;
            low.contains(&contact) && upper_content
        });

    match (header_ok, composer) {
        (true, Some(c)) => VerificationCheck::verified(format!(
            "WhatsApp chat '{}' header and writable composer ({}) are both ready.",
            contact_hint, c.id
        )),
        (false, _) => VerificationCheck::checking(format!(
            "Expected WhatsApp chat header '{}' not confirmed yet.",
            contact_hint
        )),
        (true, None) => VerificationCheck::checking(
            "Chat header visible, but writable message composer is missing; run targeted UIA query.",
        ),
    }
}

/// Verifies that an input field holds the intended value directly from UIA (0 screenshots!).
pub fn verify_field_value(
    snap: &UiSnapshot,
    id: Option<&str>,
    name: Option<&str>,
    expected: &str,
) -> VerificationCheck {
    let Some(node) = snap.find_node(id, name) else {
        return VerificationCheck::uncertain("Target input control is no longer visible in UIA.");
    };
    let want = expected.trim();
    if let Some(ref val) = node.value {
        if val.contains(want) {
            return VerificationCheck::verified(format!(
                "Verified field '{}' contains expected text ({} chars).",
                node.name,
                want.chars().count()
            ));
        }
        return VerificationCheck::checking(format!(
            "Field '{}' value '{}' does not yet match expected '{}'.",
            node.name, val, want
        ));
    }
    if node.name.contains(want) {
        return VerificationCheck::verified(format!("Verified control text contains '{}'.", want));
    }
    VerificationCheck::uncertain(format!(
        "Control '{}' does not expose ValuePattern readback; inspect region if confirmation is required.",
        node.name
    ))
}

/// Verifies an app or URL launch by inspecting process name, window title, or browser document URL.
pub fn verify_launch_effect(snap: &UiSnapshot, expected_needle: &str) -> VerificationCheck {
    let needle = expected_needle.trim().to_ascii_lowercase();
    if needle.is_empty() {
        return VerificationCheck::verified("Window observed.");
    }
    let title_ok = snap.window.title.to_ascii_lowercase().contains(&needle);
    let proc_ok = snap.window.process_name.to_ascii_lowercase().contains(&needle);
    let doc_ok = snap.nodes.iter().any(|n| {
        n.role == "doc"
            && n.value
                .as_deref()
                .is_some_and(|u| u.to_ascii_lowercase().contains(&needle))
    });
    if title_ok || proc_ok || doc_ok {
        VerificationCheck::verified(format!(
            "Verified active destination '{}' ({}).",
            snap.window.title, snap.window.process_name
        ))
    } else {
        VerificationCheck::checking(format!(
            "Destination '{}' not active yet (currently '{}').",
            expected_needle, snap.window.title
        ))
    }
}

/// Fast local geometric verification for Excalidraw/Paint drawings separating input delivery
/// from expensive aesthetic visual review.
pub fn verify_canvas_geometry_delta(changed_tiles: usize, global_mad: f32) -> VerificationCheck {
    if changed_tiles >= 2 || global_mad >= 2.8 {
        VerificationCheck::verified(format!(
            "Canvas geometry changed ({changed_tiles} tiles, MAD={global_mad:.1}); eligible for async quality review."
        ))
    } else {
        VerificationCheck::uncertain(format!(
            "Minimal canvas pixel delta ({changed_tiles} tiles, MAD={global_mad:.1}); verify focus/tool selection."
        ))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReviewApplyResult {
    Accepted,
    DiscardedStale {
        review_gen: u64,
        current_gen: u64,
    },
}

#[derive(Debug, Clone)]
struct VerificationInner {
    target_hwnd: isize,
    scene_generation: u64,
    state: VerificationState,
    last_evidence: String,
    execution_ms: u64,
    verification_ms: u64,
    started_check_at: Option<Instant>,
}

/// Tracks asynchronous verification state & scene generations so expensive visual checks
/// run without blocking unrelated tasks, and stale reviews from an older generation can
/// NEVER amend a newer drawing or approve a different target!
#[derive(Clone)]
pub struct VerificationTracker {
    inner: Arc<RwLock<VerificationInner>>,
}

impl Default for VerificationTracker {
    fn default() -> Self {
        Self::new()
    }
}

impl VerificationTracker {
    pub fn new() -> Self {
        Self {
            inner: Arc::new(RwLock::new(VerificationInner {
                target_hwnd: 0,
                scene_generation: 0,
                state: VerificationState::Executed,
                last_evidence: String::new(),
                execution_ms: 0,
                verification_ms: 0,
                started_check_at: None,
            })),
        }
    }

    /// Bumps the scene generation whenever a mutating action runs on `target_hwnd`, immediately
    /// invalidating any older in-flight background review.
    pub fn note_scene_mutated(&self, target_hwnd: isize, exec_ms: u64) -> u64 {
        let mut g = self.inner.write();
        g.target_hwnd = target_hwnd;
        g.scene_generation = g.scene_generation.saturating_add(1);
        g.state = VerificationState::Executed;
        g.execution_ms = g.execution_ms.saturating_add(exec_ms);
        g.scene_generation
    }

    /// Marks background visual verification as in progress for `(target_hwnd, scene_gen)`.
    pub fn begin_background_check(&self, target_hwnd: isize) -> (isize, u64) {
        let mut g = self.inner.write();
        g.target_hwnd = target_hwnd;
        g.state = VerificationState::Checking;
        g.started_check_at = Some(Instant::now());
        (g.target_hwnd, g.scene_generation)
    }

    /// Applies the result of a background visual review ONLY if both `target_hwnd` and
    /// `scene_generation` still match the live scene!
    pub fn complete_background_check(
        &self,
        review_hwnd: isize,
        review_gen: u64,
        state: VerificationState,
        evidence: impl Into<String>,
        elapsed_ms: u64,
    ) -> ReviewApplyResult {
        let mut g = self.inner.write();
        if review_gen != g.scene_generation || (review_hwnd != 0 && review_hwnd != g.target_hwnd) {
            return ReviewApplyResult::DiscardedStale {
                review_gen,
                current_gen: g.scene_generation,
            };
        }
        g.state = state;
        g.last_evidence = evidence.into();
        g.verification_ms = g.verification_ms.saturating_add(elapsed_ms);
        g.started_check_at = None;
        ReviewApplyResult::Accepted
    }

    pub fn snapshot(&self) -> (VerificationState, u64, u64, String) {
        let g = self.inner.read();
        (g.state, g.execution_ms, g.verification_ms, g.last_evidence.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use zdive_uia::{Rect, UiNode, WindowInfo};

    fn node(id: &str, role: &str, name: &str, state: Option<&str>, rect: Rect) -> UiNode {
        UiNode {
            id: id.into(),
            role: role.into(),
            name: name.into(),
            automation_id: String::new(),
            value: None,
            state: state.map(str::to_string),
            rect,
            actions: vec![],
            has_focus: false,
            is_enabled: true,
            runtime_id: vec![],
        }
    }

    #[test]
    fn verifies_youtube_popular_and_whatsapp_header_composer_copresence() {
        let mut yt = UiSnapshot::default();
        yt.window = WindowInfo {
            hwnd: 1,
            title: "Niko Omilana - YouTube".into(),
            ..Default::default()
        };
        yt.nodes.push(node("e1", "btn", "Popular", None, Rect { left: 100, top: 200, right: 180, bottom: 230 }));
        assert_eq!(verify_youtube_popular(&yt, "Niko Omilana").state, VerificationState::Checking);

        yt.nodes[0].state = Some("selected".into());
        assert_eq!(verify_youtube_popular(&yt, "Niko Omilana").state, VerificationState::Verified);

        let mut wa = UiSnapshot::default();
        wa.window = WindowInfo {
            hwnd: 2,
            title: "WhatsApp".into(),
            rect: Rect { left: 0, top: 0, right: 1920, bottom: 1080 },
            ..Default::default()
        };
        wa.nodes.push(node("e10", "text", "Ahmed", None, Rect { left: 520, top: 60, right: 640, bottom: 90 }));
        wa.nodes.push(node("e11", "edit", "Search or start a new chat", None, Rect { left: 40, top: 110, right: 380, bottom: 145 }));
        // Missing composer -> Checking, NOT Verified!
        assert_eq!(verify_whatsapp_chat_ready(&wa, "Ahmed").state, VerificationState::Checking);

        wa.nodes.push(node("e68", "edit", "Type a message", None, Rect { left: 500, top: 980, right: 1700, bottom: 1020 }));
        assert_eq!(verify_whatsapp_chat_ready(&wa, "Ahmed").state, VerificationState::Verified);
    }

    #[test]
    fn background_verifier_fences_stale_reviews_when_scene_mutates() {
        let tracker = VerificationTracker::new();
        let gen1 = tracker.note_scene_mutated(500, 5900);
        let (hwnd, rev_gen) = tracker.begin_background_check(500);
        assert_eq!(rev_gen, gen1);

        // User starts a new drawing mutation before the slow visual check finishes!
        let gen2 = tracker.note_scene_mutated(500, 1200);
        assert!(gen2 > gen1);

        // Late visual check from gen1 MUST be discarded!
        assert_eq!(
            tracker.complete_background_check(hwnd, rev_gen, VerificationState::Verified, "old roof ok", 34000),
            ReviewApplyResult::DiscardedStale {
                review_gen: gen1,
                current_gen: gen2,
            }
        );

        // Fresh check on gen2 succeeds and keeps execution_ms separate from verification_ms!
        assert_eq!(
            tracker.complete_background_check(500, gen2, VerificationState::Verified, "new house ok", 420),
            ReviewApplyResult::Accepted
        );
        let (state, exec_ms, verify_ms, evidence) = tracker.snapshot();
        assert_eq!(state, VerificationState::Verified);
        assert_eq!(exec_ms, 7100);
        assert_eq!(verify_ms, 420);
        assert_eq!(evidence, "new house ok");
    }
}
