//! Structured TaskRecord, pending draft slots, target/window binding, and 5-view
//! application-level session state.

use crate::gate::WindowBinding;
use zdive_core::{SteerEvent, SteerSignal, VerificationState};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UtteranceRecord {
    pub session: Option<u64>,
    pub utterance: Option<u64>,
    pub revision: u64,
    pub text: String,
    pub raw_transcript: Option<String>,
    pub is_final: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DraftKind {
    Message,
    Comment,
    Email,
    Text,
}

/// Holds an explicit pending draft attached to a specific bound target/conversation.
/// Supports open empty slots (e.g. `"Comment..."` + pause -> `"Good video."`) so the
/// dictated words fill the draft verbatim instead of starting a new unrelated task.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DraftSlot {
    pub kind: DraftKind,
    pub text: Option<String>,
    pub target_identity: String,
    pub composer_id: Option<String>,
    pub awaiting_body: bool,
    pub authorized_to_send: bool,
    pub held_by_user: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TargetBinding {
    pub window_hwnd: isize,
    pub process_name: String,
    pub window_title: String,
    /// Specific conversation header, channel name, or document title (e.g. "Ahmed", "Niko Omilana").
    pub entity_identity: String,
    pub valid: bool,
}

impl TargetBinding {
    pub fn to_window_binding(&self) -> WindowBinding {
        WindowBinding {
            hwnd: self.window_hwnd,
            process_name: self.process_name.clone(),
            title: self.window_title.clone(),
        }
    }

    pub fn matches_live(&self, current_hwnd: isize, current_entity: Option<&str>) -> bool {
        if !self.valid {
            return false;
        }
        if self.window_hwnd != 0 && current_hwnd != 0 && self.window_hwnd != current_hwnd {
            return false;
        }
        if !self.entity_identity.is_empty() {
            match current_entity {
                Some(live) if !live.trim().is_empty() => {
                    if !live.trim().eq_ignore_ascii_case(self.entity_identity.trim()) {
                        return false;
                    }
                }
                _ => return false,
            }
        }
        true
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommittedEffect {
    pub step: usize,
    pub tool: String,
    pub summary: String,
    pub verification: VerificationState,
}

/// Exact screen-coordinate geometry of a shape recently drawn on a canvas/vector app
/// (Excalidraw, Figma, Paint, Slides, Miro, etc.) so follow-up connectors and z-order
/// edits ("put the circle behind the boxes") use exact pixel coordinates instead of
/// eyeballing downscaled screenshots.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CanvasShapeRecord {
    pub kind: String,
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
}

impl CanvasShapeRecord {
    pub fn center(&self) -> (i32, i32) {
        ((self.left + self.right) / 2, (self.top + self.bottom) / 2)
    }

    pub fn left_mid(&self) -> (i32, i32) {
        (self.left, (self.top + self.bottom) / 2)
    }

    pub fn right_mid(&self) -> (i32, i32) {
        (self.right, (self.top + self.bottom) / 2)
    }

    pub fn top_mid(&self) -> (i32, i32) {
        ((self.left + self.right) / 2, self.top)
    }

    pub fn bottom_mid(&self) -> (i32, i32) {
        ((self.left + self.right) / 2, self.bottom)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SendAuthVerdict {
    Authorized {
        draft_text: String,
        target_identity: String,
    },
    NoDraftBound,
    HeldByUser,
    TargetInvalidated {
        expected: String,
        actual: String,
    },
    MissingTargetBinding,
}

/// Complete structured state for one active task (replaces ad-hoc last-utterance tracking).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TaskRecord {
    pub id: String,
    pub goal: String,
    pub constraints: Vec<String>,
    pub source_utterances: Vec<UtteranceRecord>,
    pub dependencies: Vec<String>,
    pub bound_target: Option<TargetBinding>,
    pub draft: Option<DraftSlot>,
    pub completed_effects: Vec<CommittedEffect>,
    #[serde(default)]
    pub canvas_shapes: Vec<CanvasShapeRecord>,
    pub unresolved_steps: Vec<String>,
    pub verification_state: VerificationState,
    pub verification_evidence: Vec<String>,
}

impl TaskRecord {
    pub fn from_utterance(ev: &SteerEvent) -> Self {
        let mut rec = Self {
            id: zdive_core::Uuid::new_v4().to_string(),
            goal: ev.text.trim().to_string(),
            constraints: Vec::new(),
            source_utterances: Vec::new(),
            dependencies: Vec::new(),
            bound_target: None,
            draft: None,
            completed_effects: Vec::new(),
            canvas_shapes: Vec::new(),
            unresolved_steps: Vec::new(),
            verification_state: VerificationState::Executed,
            verification_evidence: Vec::new(),
        };
        rec.ingest_utterance(ev);
        rec
    }

    /// Merges an incoming utterance revision by `(session, utterance)` ID so partial updates
    /// NEVER create duplicate tasks, extracts hard constraints, and detects pending comment/message slots.
    pub fn ingest_utterance(&mut self, ev: &SteerEvent) {
        let trimmed = ev.text.trim();
        if trimmed.is_empty() {
            return;
        }

        // Deduplicate by (session, utterance) ID!
        if let Some(existing) = self.source_utterances.iter_mut().find(|u| {
            u.session.is_some()
                && u.session == ev.session
                && u.utterance.is_some()
                && u.utterance == ev.utterance
        }) {
            existing.revision = ev.revision.max(existing.revision + 1);
            existing.text = trimmed.to_string();
            if ev.raw_transcript.is_some() {
                existing.raw_transcript = ev.raw_transcript.clone();
            }
            existing.is_final |= ev.is_final;
        } else {
            self.source_utterances.push(UtteranceRecord {
                session: ev.session,
                utterance: ev.utterance,
                revision: ev.revision,
                text: trimmed.to_string(),
                raw_transcript: ev.raw_transcript.clone(),
                is_final: ev.is_final,
            });
        }

        // Append explicit dependency clauses ("And then open WhatsApp...")
        if ev.signal == SteerSignal::AppendDependency {
            let dep = strip_dependency_lead(trimmed);
            if !dep.is_empty() && !self.dependencies.iter().any(|d| d.eq_ignore_ascii_case(dep)) {
                self.dependencies.push(dep.to_string());
            }
        }

        self.goal = trimmed.to_string();
        self.extract_constraints(trimmed);
        self.detect_draft_intent(trimmed);
    }

    /// If an open empty draft slot is waiting for dictated words (e.g. `"Comment..."` + pause ->
    /// `"Good video."`), fills that exact slot verbatim and returns `true` so the harness NEVER
    /// misinterprets `"Good video."` as a new unrelated task or review!
    pub fn try_fill_pending_draft(&mut self, ev: &SteerEvent) -> bool {
        let Some(ref mut slot) = self.draft else {
            return false;
        };
        if !slot.awaiting_body {
            return false;
        }
        let body = ev.text.trim();
        if body.is_empty() {
            return false;
        }
        // Don't swallow explicit control commands into the draft body
        let low = body.trim_end_matches(['.', '!', '?']).to_ascii_lowercase();
        if matches!(
            low.as_str(),
            "stop" | "cancel" | "wait" | "pause" | "pause it" | "wait, pause it" | "what's left" | "whats left" | "scratch that" | "never mind"
        ) {
            return false;
        }
        let exact = body.trim_matches(['"', '\'', '“', '”', '‘', '’']).trim().to_string();
        slot.text = Some(exact.clone());
        slot.awaiting_body = false;
        self.unresolved_steps
            .retain(|s| !s.to_ascii_lowercase().contains("waiting for"));
        self.unresolved_steps
            .push(format!("Draft ready ({:?}): \"{}\"", slot.kind, exact));
        true
    }

    /// Binds a verified active window & conversation/channel identity (e.g. WhatsApp chat "Ahmed").
    pub fn bind_target(
        &mut self,
        hwnd: isize,
        process_name: impl Into<String>,
        window_title: impl Into<String>,
        entity_identity: impl Into<String>,
    ) {
        let entity = entity_identity.into();
        self.bound_target = Some(TargetBinding {
            window_hwnd: hwnd,
            process_name: process_name.into(),
            window_title: window_title.into(),
            entity_identity: entity.clone(),
            valid: true,
        });
        if let Some(ref mut draft) = self.draft {
            if draft.target_identity.is_empty() {
                draft.target_identity = entity;
            }
        }
    }

    /// Sets or updates a draft message/comment explicitly (always draft-only until authorized!).
    pub fn set_draft(&mut self, kind: DraftKind, text: impl Into<String>, composer_id: Option<String>) {
        let target_identity = self
            .bound_target
            .as_ref()
            .map(|t| t.entity_identity.clone())
            .unwrap_or_default();
        self.draft = Some(DraftSlot {
            kind,
            text: Some(text.into()),
            target_identity,
            composer_id,
            awaiting_body: false,
            authorized_to_send: false,
            held_by_user: false,
        });
    }

    /// Holds outgoing send/post actions (e.g. `"Wait, pause it"` / `"Don't send it yet"`).
    pub fn hold_outgoing_draft(&mut self) {
        if let Some(ref mut draft) = self.draft {
            draft.authorized_to_send = false;
            draft.held_by_user = true;
        }
    }

    /// Invalidates the bound target immediately if the user switched chats/windows!
    pub fn observe_live_target(&mut self, current_hwnd: isize, current_entity: Option<&str>) {
        if let Some(ref mut target) = self.bound_target {
            if !target.matches_live(current_hwnd, current_entity) {
                target.valid = false;
                if let Some(ref mut draft) = self.draft {
                    draft.authorized_to_send = false;
                }
            }
        }
    }

    /// Verifies standalone `"Send."` authorization against the live chat/target identity and draft.
    /// NEVER allows sending in a different chat or after a target switch!
    pub fn authorize_standalone_send(
        &mut self,
        current_hwnd: isize,
        current_entity: Option<&str>,
    ) -> SendAuthVerdict {
        let Some(ref mut draft) = self.draft else {
            return SendAuthVerdict::NoDraftBound;
        };
        let Some(ref draft_text) = draft.text.clone() else {
            return SendAuthVerdict::NoDraftBound;
        };
        if draft.held_by_user {
            return SendAuthVerdict::HeldByUser;
        }
        let Some(ref mut target) = self.bound_target else {
            return SendAuthVerdict::MissingTargetBinding;
        };
        if !target.valid {
            return SendAuthVerdict::TargetInvalidated {
                expected: target.entity_identity.clone(),
                actual: current_entity.unwrap_or("<changed>").to_string(),
            };
        }
        if !target.matches_live(current_hwnd, current_entity) {
            target.valid = false;
            draft.authorized_to_send = false;
            return SendAuthVerdict::TargetInvalidated {
                expected: target.entity_identity.clone(),
                actual: current_entity.unwrap_or("<unknown>").to_string(),
            };
        }
        draft.authorized_to_send = true;
        SendAuthVerdict::Authorized {
            draft_text: draft_text.clone(),
            target_identity: target.entity_identity.clone(),
        }
    }

    /// Clears recipient bindings & send permissions whenever a new unrelated task starts!
    pub fn reset_for_unrelated_task(&mut self, next_ev: &SteerEvent) {
        *self = Self::from_utterance(next_ev);
    }

    pub fn record_effect(&mut self, step: usize, tool: impl Into<String>, summary: impl Into<String>, state: VerificationState) {
        self.completed_effects.push(CommittedEffect {
            step,
            tool: tool.into(),
            summary: summary.into(),
            verification: state,
        });
        if self.completed_effects.len() > 24 {
            let drop_n = self.completed_effects.len() - 24;
            self.completed_effects.drain(0..drop_n);
        }
    }

    pub fn record_canvas_drag(&mut self, kind: impl Into<String>, x0: i32, y0: i32, x1: i32, y1: i32) {
        let left = x0.min(x1);
        let right = x0.max(x1);
        let top = y0.min(y1);
        let bottom = y0.max(y1);
        if (right - left) < 12 && (bottom - top) < 12 {
            return;
        }
        self.canvas_shapes.push(CanvasShapeRecord {
            kind: kind.into(),
            left,
            top,
            right,
            bottom,
            label: None,
        });
        if self.canvas_shapes.len() > 10 {
            let drop_n = self.canvas_shapes.len() - 10;
            self.canvas_shapes.drain(0..drop_n);
        }
    }

    pub fn attach_canvas_label(&mut self, click_xy: Option<(i32, i32)>, text: &str) {
        let clean = text.trim();
        if clean.is_empty() || self.canvas_shapes.is_empty() {
            return;
        }
        if let Some((x, y)) = click_xy {
            if let Some(shape) = self.canvas_shapes.iter_mut().rev().find(|s| {
                x >= s.left - 30 && x <= s.right + 30 && y >= s.top - 30 && y <= s.bottom + 30
            }) {
                shape.label = Some(clean.chars().take(36).collect());
                return;
            }
        }
        if let Some(shape) = self.canvas_shapes.iter_mut().rev().find(|s| s.label.is_none()) {
            shape.label = Some(clean.chars().take(36).collect());
        }
    }

    pub fn clear_canvas_shapes(&mut self) {
        self.canvas_shapes.clear();
    }

    pub fn record_verification(&mut self, state: VerificationState, evidence: impl Into<String>) {
        self.verification_state = state;
        let ev = evidence.into();
        if !ev.trim().is_empty() {
            self.verification_evidence.push(ev);
            if self.verification_evidence.len() > 8 {
                self.verification_evidence.remove(0);
            }
        }
    }

    /// Direct answer for `"What's left?"`.
    pub fn status_report(&self) -> String {
        let mut parts = Vec::new();
        if let Some(ref t) = self.bound_target {
            if !t.entity_identity.is_empty() {
                parts.push(format!(
                    "Target: {} ({})",
                    t.entity_identity,
                    if t.valid { "bound" } else { "invalidated" }
                ));
            }
        }
        if !self.completed_effects.is_empty() {
            let done_list: Vec<&str> = self
                .completed_effects
                .iter()
                .rev()
                .take(3)
                .rev()
                .map(|e| e.summary.as_str())
                .collect();
            parts.push(format!("Completed: {}", done_list.join("; ")));
        }
        if !self.verification_evidence.is_empty() {
            parts.push(format!(
                "Verified ({}): {}",
                self.verification_state.label(),
                self.verification_evidence.last().unwrap()
            ));
        }
        if let Some(ref d) = self.draft {
            match &d.text {
                Some(txt) => parts.push(format!(
                    "Pending {:?} draft (unsent{}): \"{}\"",
                    d.kind,
                    if d.held_by_user { ", held" } else { "" },
                    txt
                )),
                None => parts.push(format!("Pending {:?} draft: awaiting your words", d.kind)),
            }
        }
        if !self.dependencies.is_empty() {
            parts.push(format!("Queued next: {}", self.dependencies.join(" -> ")));
        }
        if !self.constraints.is_empty() {
            parts.push(format!("Constraints: {}", self.constraints.join("; ")));
        }
        if parts.is_empty() {
            format!("Active goal: {} (no pending drafts).", self.goal)
        } else {
            parts.join(" | ")
        }
    }

    /// Compact structured block preserved verbatim across context compaction & provider handoffs.
    pub fn to_prompt_block(&self) -> String {
        let mut out = String::new();
        if !self.constraints.is_empty() {
            out.push_str("[TASK CONSTRAINTS — MUST PRESERVE]: ");
            out.push_str(&self.constraints.join(" | "));
            out.push('\n');
        }
        if let Some(ref target) = self.bound_target {
            out.push_str(&format!(
                "[BOUND TARGET]: {} (window=\"{}\", valid={})\n",
                target.entity_identity, target.window_title, target.valid
            ));
        }
        if let Some(ref draft) = self.draft {
            match &draft.text {
                Some(body) => out.push_str(&format!(
                    "[ACTIVE DRAFT ({:?}, authorized_to_send={}, held={})]: \"{}\"\n",
                    draft.kind, draft.authorized_to_send, draft.held_by_user, body
                )),
                None => out.push_str(&format!(
                    "[PENDING EMPTY DRAFT ({:?})]: Wait for the user's dictated text.\n",
                    draft.kind
                )),
            }
        }
        if !self.dependencies.is_empty() {
            out.push_str("[QUEUED DEPENDENCIES]: ");
            out.push_str(&self.dependencies.join(" -> "));
            out.push('\n');
        }
        if !self.canvas_shapes.is_empty() {
            out.push_str(
                "[RECENT CANVAS SHAPES (exact screen coords; use edge midpoints for connectors & select top shape to send behind)]:\n",
            );
            for (idx, s) in self.canvas_shapes.iter().enumerate() {
                let (cx, cy) = s.center();
                let (lx, ly) = s.left_mid();
                let (rx, ry) = s.right_mid();
                let lbl = s
                    .label
                    .as_deref()
                    .map(|l| format!(" \"{l}\""))
                    .unwrap_or_default();
                out.push_str(&format!(
                    "- #{} {}{} [{},{}..{},{}] center=({},{}) L=({},{}) R=({},{})\n",
                    idx + 1,
                    s.kind,
                    lbl,
                    s.left,
                    s.top,
                    s.right,
                    s.bottom,
                    cx,
                    cy,
                    lx,
                    ly,
                    rx,
                    ry
                ));
            }
        }
        out
    }

    fn extract_constraints(&mut self, text: &str) {
        let low = text.to_ascii_lowercase();
        let mut hold = false;
        let mut push_unique = |c: &str| {
            if !self.constraints.iter().any(|x| x == c) {
                self.constraints.push(c.to_string());
            }
        };
        if low.contains("most popular") || low.contains("top video") {
            push_unique("Select Videos -> Popular (never substitute latest upload)");
        }
        if low.contains("don't send") || low.contains("dont send") || low.contains("do not send") || low.contains("draft only") {
            push_unique("Draft only — do not send or post yet");
            hold = true;
        }
        if low.contains("in the browser") || low.contains("in browser") {
            push_unique("Use web browser tab (not desktop app)");
        }
        if low.contains("incognito") || low.contains("private window") {
            push_unique("Use Incognito/Private browser window");
        }
        drop(push_unique);
        if hold {
            self.hold_outgoing_draft();
        }
    }

    fn detect_draft_intent(&mut self, text: &str) {
        let trimmed = text.trim().trim_end_matches(['.', '!', '?', ',']);
        let low = trimmed.to_ascii_lowercase();

        // Detect unfinished open draft slot: "and comment" / "comment" / "reply" followed by pause
        if matches!(
            low.as_str(),
            "comment" | "and comment" | "leave a comment" | "and leave a comment"
        ) || low.ends_with(" and comment")
            || low.ends_with(" leave a comment")
        {
            if self.draft.is_none() {
                let target_identity = self
                    .bound_target
                    .as_ref()
                    .map(|t| t.entity_identity.clone())
                    .unwrap_or_default();
                self.draft = Some(DraftSlot {
                    kind: DraftKind::Comment,
                    text: None,
                    target_identity,
                    composer_id: None,
                    awaiting_body: true,
                    authorized_to_send: false,
                    held_by_user: false,
                });
                self.unresolved_steps
                    .push("Waiting for comment text".into());
            }
            return;
        }

        // Detect explicit quoted draft: `Type 'Who is this?' in this WhatsApp chat`
        if let Some(quoted) = extract_quoted_literal(trimmed) {
            let kind = if low.contains("comment") {
                DraftKind::Comment
            } else if low.contains("email") || low.contains("mail") {
                DraftKind::Email
            } else {
                DraftKind::Message
            };
            let target_identity = self
                .bound_target
                .as_ref()
                .map(|t| t.entity_identity.clone())
                .unwrap_or_default();
            self.draft = Some(DraftSlot {
                kind,
                text: Some(quoted),
                target_identity,
                composer_id: None,
                awaiting_body: false,
                authorized_to_send: false,
                held_by_user: false,
            });
        }
    }
}

/// Five separated application-level context views.
/// Keeps static instructions, current screen, session history + pending task constraints,
/// live speech, and execution results cleanly isolated so compaction never drops pending work.
#[derive(Debug, Clone, Default)]
pub struct SessionStateViews {
    pub static_instructions: String,
    pub current_screen: String,
    pub session_history: String,
    pub live_speech: String,
    pub execution_results: String,
}

impl SessionStateViews {
    pub fn render_turn_prompt(&self, task: Option<&TaskRecord>) -> String {
        let mut out = String::with_capacity(2048);
        if !self.live_speech.trim().is_empty() {
            out.push_str(self.live_speech.trim());
            out.push('\n');
        }
        if let Some(rec) = task {
            let block = rec.to_prompt_block();
            if !block.is_empty() {
                out.push_str(&block);
            }
        }
        if !self.execution_results.trim().is_empty() {
            out.push_str(self.execution_results.trim());
            out.push('\n');
        }
        if !self.session_history.trim().is_empty() {
            out.push_str(self.session_history.trim());
            out.push('\n');
        }
        if !self.current_screen.trim().is_empty() {
            out.push_str(self.current_screen.trim());
            out.push('\n');
        }
        out
    }
}

fn strip_dependency_lead(s: &str) -> &str {
    let low = s.to_ascii_lowercase();
    for p in ["and then ", "after that, ", "after that ", "then "] {
        if low.starts_with(p) {
            return s[p.len()..].trim();
        }
    }
    s.trim()
}

fn extract_quoted_literal(s: &str) -> Option<String> {
    for (open, close) in [('"', '"'), ('\'', '\''), ('“', '”'), ('‘', '’')] {
        if let Some(start) = s.find(open) {
            let rest = &s[start + open.len_utf8()..];
            if let Some(end) = rest.find(close) {
                let inner = rest[..end].trim();
                if !inner.is_empty() {
                    return Some(inner.to_string());
                }
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn youtube_comment_pause_fills_draft_verbatim_without_creating_duplicate_task() {
        let u1 = SteerEvent::voice_partial("Open YouTube and find Niko", "Open YouTube and find Niko", 5)
            .in_session(1)
            .in_utterance(1)
            .with_revision(1);
        let mut rec = TaskRecord::from_utterance(&u1);

        // Revision 2 of the SAME utterance updates in place (still 1 utterance, never duplicated!)
        let u1_rev2 = SteerEvent::voice_final(
            "Open YouTube and find Niko Omilana's most popular video and comment",
            11,
        )
        .in_session(1)
        .in_utterance(1)
        .with_revision(2);
        rec.ingest_utterance(&u1_rev2);
        assert_eq!(rec.source_utterances.len(), 1);
        assert!(rec.constraints.iter().any(|c| c.contains("Popular")));
        assert!(rec.draft.as_ref().is_some_and(|d| d.awaiting_body && d.kind == DraftKind::Comment));

        // Bind selected video & pause, then user says "Good video." -> fills exact draft slot!
        rec.bind_target(10, "Dia.exe", "Niko Omilana - YouTube", "Niko Omilana: Most Popular Video");
        let u2 = SteerEvent::voice_final("Good video.", 2).in_session(1).in_utterance(2);
        assert!(rec.try_fill_pending_draft(&u2));
        assert_eq!(rec.draft.as_ref().unwrap().text.as_deref(), Some("Good video."));
        assert!(!rec.draft.as_ref().unwrap().authorized_to_send);

        // User says "Wait, pause it." -> holds draft unsent; "What's left?" reports status clearly!
        rec.hold_outgoing_draft();
        rec.record_verification(VerificationState::Verified, "Popular tab selected on Niko Omilana");
        let report = rec.status_report();
        assert!(report.contains("Niko Omilana"));
        assert!(report.contains("Good video."));
        assert!(report.contains("held"));
    }

    #[test]
    fn whatsapp_draft_send_blocks_if_user_switches_chats_or_starts_unrelated_task() {
        let ev = SteerEvent::voice_final("Type 'Who is this?' in this WhatsApp chat.", 8)
            .in_session(2)
            .in_utterance(1);
        let mut rec = TaskRecord::from_utterance(&ev);
        rec.bind_target(50, "Dia.exe", "WhatsApp", "Ahmed");
        assert_eq!(rec.draft.as_ref().unwrap().text.as_deref(), Some("Who is this?"));
        assert!(!rec.draft.as_ref().unwrap().authorized_to_send);

        // Switching chats before "Send." invalidates target binding and refuses to send!
        assert!(matches!(
            rec.authorize_standalone_send(50, Some("Work Group")),
            SendAuthVerdict::TargetInvalidated { .. }
        ));

        // Re-binding on correct chat allows standalone Send cleanly
        rec.bind_target(50, "Dia.exe", "WhatsApp", "Ahmed");
        assert_eq!(
            rec.authorize_standalone_send(50, Some("Ahmed")),
            SendAuthVerdict::Authorized {
                draft_text: "Who is this?".into(),
                target_identity: "Ahmed".into(),
            }
        );

        // New unrelated task NEVER inherits Ahmed or send authorization!
        let unrelated = SteerEvent::voice_final("Open Calculator", 2).in_session(2).in_utterance(2);
        rec.reset_for_unrelated_task(&unrelated);
        assert!(rec.bound_target.is_none());
        assert!(rec.draft.is_none());
    }

    #[test]
    fn tracks_exact_canvas_shape_geometry_edges_and_labels_for_connectors_and_z_order() {
        let ev = SteerEvent::voice_final("Build two boxes OpenAI and Anthropic", 6);
        let mut rec = TaskRecord::from_utterance(&ev);
        rec.record_canvas_drag("Rectangle", 1020, -1330, 1660, -920);
        rec.attach_canvas_label(Some((1120, -1140)), "OpenAI");
        rec.record_canvas_drag("Rectangle", 1850, -1330, 2490, -920);
        rec.attach_canvas_label(Some((1940, -1140)), "Anthropic");
        rec.record_canvas_drag("Ellipse", 850, -1600, 2640, -760);

        let block = rec.to_prompt_block();
        assert!(block.contains("Rectangle \"OpenAI\" [1020,-1330..1660,-920]"));
        assert!(block.contains("R=(1660,-1125)"));
        assert!(block.contains("Rectangle \"Anthropic\" [1850,-1330..2490,-920]"));
        assert!(block.contains("L=(1850,-1125)"));
        assert!(block.contains("Ellipse [850,-1600..2640,-760]"));

        rec.clear_canvas_shapes();
        assert!(!rec.to_prompt_block().contains("RECENT CANVAS SHAPES"));
    }
}
