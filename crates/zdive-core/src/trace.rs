use chrono::{DateTime, Utc};
use parking_lot::RwLock;
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use tokio::sync::broadcast;
use uuid::Uuid;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VerificationState {
    #[default]
    Executed,
    Checking,
    Verified,
    Blocked,
    Uncertain,
}

impl VerificationState {
    pub fn label(&self) -> &'static str {
        match self {
            Self::Executed => "executed",
            Self::Checking => "checking",
            Self::Verified => "verified",
            Self::Blocked => "blocked",
            Self::Uncertain => "uncertain",
        }
    }
}

/// Structured milestone latencies and execution counters tracked on every run and Arena replay.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunMetrics {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub speech_onset_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub first_intent_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub final_transcript_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub readiness_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub first_output_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub first_valid_command_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub first_dispatch_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub first_effect_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub execution_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verification_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cancel_ack_ms: Option<u64>,
    #[serde(default)]
    pub model_calls: usize,
    #[serde(default)]
    pub local_actions: usize,
    #[serde(default)]
    pub streamed_actions: usize,
    #[serde(default)]
    pub screenshot_bytes: u64,
    #[serde(default)]
    pub stale_rejected: usize,
    #[serde(default)]
    pub duplicate_rejected: usize,
    #[serde(default)]
    pub started_before_speech_end: bool,
    #[serde(default)]
    pub verification_state: VerificationState,
}

impl RunMetrics {
    pub fn has_any_timing(&self) -> bool {
        self.readiness_ms.is_some()
            || self.first_dispatch_ms.is_some()
            || self.first_effect_ms.is_some()
            || self.execution_ms.is_some()
            || self.verification_ms.is_some()
            || self.cancel_ack_ms.is_some()
            || self.model_calls > 0
            || self.local_actions > 0
            || self.streamed_actions > 0
    }
}

/// Summary percentiles computed across repeated Dive Arena benchmark trials.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LatencyStats {
    pub count: usize,
    pub min_ms: u64,
    pub p50_ms: u64,
    pub p95_ms: u64,
    pub max_ms: u64,
}

impl LatencyStats {
    pub fn from_samples(samples: &[u64]) -> Option<Self> {
        if samples.is_empty() {
            return None;
        }
        let mut sorted = samples.to_vec();
        sorted.sort_unstable();
        let n = sorted.len();
        let at_pct = |num: usize, den: usize| -> u64 {
            let idx = ((n * num).div_ceil(den)).saturating_sub(1).min(n - 1);
            sorted[idx]
        };
        Some(Self {
            count: n,
            min_ms: sorted[0],
            p50_ms: at_pct(50, 100),
            p95_ms: at_pct(95, 100),
            max_ms: sorted[n - 1],
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TraceEventKind {
    RunStarted,
    ContextHandoff,
    ReadinessCheck,
    LocalDecision,
    UserUtterance,
    WordSteer,
    DomChangeSteer,
    DomSnapshot,
    ModelThought,
    StreamAction,
    ToolCall,
    ToolResult,
    Verification,
    LensSelection,
    StatusUpdate,
    Error,
    RunCompleted,
    RunCancelled,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TraceEvent {
    pub id: String,
    pub step: usize,
    pub kind: TraceEventKind,
    pub title: String,
    pub content: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_args: Option<serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<u64>,
    pub timestamp: DateTime<Utc>,
}

impl TraceEvent {
    pub fn new(step: usize, kind: TraceEventKind, title: impl Into<String>, content: impl Into<String>) -> Self {
        Self {
            id: Uuid::new_v4().to_string(),
            step,
            kind,
            title: title.into(),
            content: content.into(),
            tool_name: None,
            tool_args: None,
            duration_ms: None,
            timestamp: Utc::now(),
        }
    }

    pub fn with_duration(mut self, ms: u64) -> Self {
        self.duration_ms = Some(ms);
        self
    }

    pub fn with_tool(mut self, name: impl Into<String>, args: serde_json::Value) -> Self {
        self.tool_name = Some(name.into());
        self.tool_args = Some(args);
        self
    }

    pub fn to_markdown(&self) -> String {
        let mut out = format!(
            "### [Step {}] {} ({:?})\n- Time: `{}`\n",
            self.step,
            self.title,
            self.kind,
            self.timestamp.format("%H:%M:%S%.3f")
        );
        if let Some(ms) = self.duration_ms {
            out.push_str(&format!("- Duration: `{} ms`\n", ms));
        }
        if let Some(tool) = &self.tool_name {
            out.push_str(&format!("- Tool: `{}`\n", tool));
        }
        if let Some(args) = &self.tool_args {
            out.push_str(&format!(
                "```json\n{}\n```\n",
                serde_json::to_string_pretty(args).unwrap_or_default()
            ));
        }
        if !self.content.trim().is_empty() {
            out.push_str(&format!("\n{}\n", self.content.trim()));
        }
        out
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RunTrace {
    pub run_id: String,
    pub goal: String,
    pub provider: String,
    pub model: String,
    pub reasoning_effort: String,
    pub started_at: DateTime<Utc>,
    pub finished_at: Option<DateTime<Utc>>,
    pub total_ms: Option<u64>,
    pub success: Option<bool>,
    pub summary: Option<String>,
    #[serde(default)]
    pub metrics: RunMetrics,
    pub events: Vec<TraceEvent>,
}

impl RunTrace {
    pub fn new(
        goal: impl Into<String>,
        provider: impl Into<String>,
        model: impl Into<String>,
        reasoning_effort: impl Into<String>,
    ) -> Self {
        Self {
            run_id: Uuid::new_v4().to_string(),
            goal: goal.into(),
            provider: provider.into(),
            model: model.into(),
            reasoning_effort: reasoning_effort.into(),
            started_at: Utc::now(),
            finished_at: None,
            total_ms: None,
            success: None,
            summary: None,
            metrics: RunMetrics::default(),
            events: Vec::new(),
        }
    }

    pub fn to_markdown(&self) -> String {
        let mut out = format!(
            "# Zdive Run Trace\n\n- **Run ID**: `{}`\n- **Goal**: {}\n- **Model**: `{} / {} ({})`\n- **Started**: `{}`\n",
            self.run_id,
            self.goal,
            self.provider,
            self.model,
            self.reasoning_effort,
            self.started_at.to_rfc3339()
        );
        if let Some(ms) = self.total_ms {
            out.push_str(&format!("- **Total Duration**: `{} ms`\n", ms));
        }
        if let Some(ok) = self.success {
            out.push_str(&format!("- **Outcome**: {}\n", if ok { "SUCCESS" } else { "FAILED" }));
        }
        if let Some(summary) = &self.summary {
            out.push_str(&format!("- **Summary**: {}\n", summary));
        }
        if self.metrics.has_any_timing() {
            let m = &self.metrics;
            let mut parts = Vec::new();
            if let Some(v) = m.readiness_ms { parts.push(format!("readiness={}ms", v)); }
            if let Some(v) = m.first_output_ms { parts.push(format!("first_output={}ms", v)); }
            if let Some(v) = m.first_valid_command_ms { parts.push(format!("first_cmd={}ms", v)); }
            if let Some(v) = m.first_dispatch_ms { parts.push(format!("first_dispatch={}ms", v)); }
            if let Some(v) = m.first_effect_ms { parts.push(format!("first_effect={}ms", v)); }
            if let Some(v) = m.execution_ms { parts.push(format!("exec={}ms", v)); }
            if let Some(v) = m.verification_ms { parts.push(format!("verify={}ms", v)); }
            if let Some(v) = m.cancel_ack_ms { parts.push(format!("cancel_ack={}ms", v)); }
            parts.push(format!("calls={}", m.model_calls));
            if m.local_actions > 0 { parts.push(format!("local={}", m.local_actions)); }
            if m.streamed_actions > 0 { parts.push(format!("streamed={}", m.streamed_actions)); }
            if m.screenshot_bytes > 0 { parts.push(format!("screenshots={}B", m.screenshot_bytes)); }
            if m.started_before_speech_end { parts.push("pre_speech_end=true".into()); }
            parts.push(format!("state={}", m.verification_state.label()));
            out.push_str(&format!("- **Metrics**: `{}`\n", parts.join(" | ")));
        }
        out.push_str("\n---\n\n");
        for ev in &self.events {
            out.push_str(&ev.to_markdown());
            out.push('\n');
        }
        out
    }

    pub fn to_json_pretty(&self) -> String {
        serde_json::to_string_pretty(self).unwrap_or_else(|_| "{}".to_string())
    }
}

#[derive(Clone)]
pub struct TraceStore {
    inner: Arc<RwLock<Vec<RunTrace>>>,
    tx: broadcast::Sender<(String, TraceEvent)>,
}

impl Default for TraceStore {
    fn default() -> Self {
        Self::new()
    }
}

impl TraceStore {
    pub fn new() -> Self {
        let (tx, _) = broadcast::channel(512);
        Self {
            inner: Arc::new(RwLock::new(Vec::new())),
            tx,
        }
    }

    pub fn subscribe(&self) -> broadcast::Receiver<(String, TraceEvent)> {
        self.tx.subscribe()
    }

    pub fn start_run(&self, trace: RunTrace) -> String {
        let id = trace.run_id.clone();
        let mut guard = self.inner.write();
        guard.push(trace);
        if guard.len() > 50 {
            let drain = guard.len() - 50;
            guard.drain(0..drain);
        }
        id
    }

    /// Resume the active continuous session trace (even after Stop/Cancel or model switches),
    /// accumulating active work time while keeping all prior steps in one single conversation.
    pub fn resume(&self, id: &str, goal: &str) -> Option<usize> {
        let mut guard = self.inner.write();
        let run = guard.last_mut().filter(|r| r.run_id == id)?;
        run.finished_at = None;
        run.success = None;
        run.summary = None;
        run.goal = goal.to_owned();
        Some(run.events.last().map_or(0, |e| e.step + 1))
    }

    pub fn update_model_info(&self, id: &str, provider: &str, model: &str, effort: &str) {
        let mut guard = self.inner.write();
        if let Some(run) = guard.iter_mut().rev().find(|r| r.run_id == id) {
            run.provider = provider.to_string();
            run.model = model.to_string();
            run.reasoning_effort = effort.to_string();
        }
    }

    pub fn push_event(&self, run_id: &str, event: TraceEvent) {
        let should_flush = matches!(
            event.kind,
            TraceEventKind::RunStarted | TraceEventKind::ToolResult | TraceEventKind::Error
        );
        let exported = {
            let mut guard = self.inner.write();
            if let Some(run) = guard.iter_mut().rev().find(|r| r.run_id == run_id) {
                run.events.push(event.clone());
                if should_flush {
                    Some(run.to_markdown())
                } else {
                    None
                }
            } else {
                None
            }
        };
        let _ = self.tx.send((run_id.to_string(), event));
        #[cfg(not(test))]
        if let Some(md) = exported {
            Self::write_latest_trace(&md);
        }
        #[cfg(test)]
        let _ = exported;
    }

    #[cfg(not(test))]
    fn write_latest_trace(md: &str) {
        let log_dir = crate::AppConfig::config_path()
            .parent()
            .map(|p| p.join("logs"))
            .unwrap_or_else(|| std::env::temp_dir().join("zdive-logs"));
        if std::fs::create_dir_all(&log_dir).is_ok() {
            let _ = std::fs::write(log_dir.join("latest-trace.md"), md);
        }
    }

    pub fn update_goal(&self, run_id: &str, goal: impl Into<String>) {
        let mut guard = self.inner.write();
        if let Some(run) = guard.iter_mut().rev().find(|r| r.run_id == run_id) {
            run.goal = goal.into();
        }
    }

    pub fn update_metrics(&self, run_id: &str, update: impl FnOnce(&mut RunMetrics)) {
        let mut guard = self.inner.write();
        if let Some(run) = guard.iter_mut().rev().find(|r| r.run_id == run_id) {
            update(&mut run.metrics);
        }
    }

    pub fn finish_run(&self, run_id: &str, success: bool, summary: impl Into<String>) {
        let exported = {
            let mut guard = self.inner.write();
            if let Some(run) = guard.iter_mut().rev().find(|r| r.run_id == run_id) {
                let now = Utc::now();
                run.finished_at = Some(now);
                let start = run.events.iter().rev().find(|e| e.kind == TraceEventKind::RunStarted)
                    .map_or(run.started_at, |e| e.timestamp);
                run.total_ms = Some(run.total_ms.unwrap_or(0) + (now - start).num_milliseconds().max(0) as u64);
                run.success = Some(success);
                run.summary = Some(summary.into());
                Some(run.to_markdown())
            } else {
                None
            }
        };
        #[cfg(not(test))]
        if let Some(md) = exported {
            let log_dir = crate::AppConfig::config_path()
                .parent()
                .map(|p| p.join("logs"))
                .unwrap_or_else(|| std::env::temp_dir().join("zdive-logs"));
            if std::fs::create_dir_all(&log_dir).is_ok() {
                let _ = std::fs::write(log_dir.join("latest-trace.md"), md);
            }
        }
        #[cfg(test)]
        let _ = exported;
    }

    pub fn runs(&self) -> Vec<RunTrace> {
        self.inner.read().clone()
    }

    pub fn latest_run(&self) -> Option<RunTrace> {
        self.inner.read().last().cloned()
    }

    pub fn get_run(&self, run_id: &str) -> Option<RunTrace> {
        self.inner.read().iter().rev().find(|r| r.run_id == run_id).cloned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn four_phrases_share_one_trace_and_keep_their_steps() {
        let store = TraceStore::new();
        let id = store.start_run(RunTrace::new("open", "test", "model", "low"));
        for i in 0..4 {
            if i > 0 { assert_eq!(store.resume(&id, "next"), Some(i)); }
            store.push_event(&id, TraceEvent::new(i, TraceEventKind::RunStarted, "Command", ""));
            store.finish_run(&id, true, "done");
        }
        assert_eq!(store.runs().len(), 1);
        assert_eq!(store.latest_run().unwrap().events.len(), 4);
        store.start_run(RunTrace::new("new", "test", "model", "low"));
        assert!(store.resume(&id, "old").is_none());
    }

    #[test]
    fn trace_store_records_and_exports_markdown_and_json() {
        let store = TraceStore::new();
        let run_id = store.start_run(RunTrace::new(
            "Open YouTube and go to MrBeast",
            "antigravity",
            "gemini-helium-low",
            "low",
        ));
        store.push_event(
            &run_id,
            TraceEvent::new(1, TraceEventKind::ToolCall, "open_url", "Opening YouTube")
                .with_tool("open_url", serde_json::json!({"url": "https://www.youtube.com/@MrBeast/videos"}))
                .with_duration(42),
        );
        store.finish_run(&run_id, true, "Navigated to MrBeast videos");

        let run = store.get_run(&run_id).expect("run should exist");
        assert_eq!(run.events.len(), 1);
        assert_eq!(run.success, Some(true));
        let md = run.to_markdown();
        assert!(md.contains("Open YouTube and go to MrBeast"));
        assert!(md.contains("open_url"));
        assert!(md.contains("42 ms"));
        let json = run.to_json_pretty();
        assert!(json.contains("gemini-helium-low"));
    }

    #[test]
    fn metrics_and_percentile_stats_export_cleanly() {
        let store = TraceStore::new();
        let run_id = store.start_run(RunTrace::new("Open YouTube", "antigravity", "gemini-helium", "low"));
        store.update_metrics(&run_id, |m| {
            m.readiness_ms = Some(12);
            m.first_dispatch_ms = Some(64);
            m.execution_ms = Some(70);
            m.verification_ms = Some(28);
            m.local_actions = 1;
            m.started_before_speech_end = true;
            m.verification_state = VerificationState::Verified;
        });
        let run = store.get_run(&run_id).unwrap();
        let md = run.to_markdown();
        assert!(md.contains("readiness=12ms"));
        assert!(md.contains("first_dispatch=64ms"));
        assert!(md.contains("verify=28ms"));
        assert!(md.contains("pre_speech_end=true"));
        assert!(md.contains("state=verified"));

        let stats = LatencyStats::from_samples(&[90, 10, 40, 20, 50, 30, 80, 60, 70, 100]).unwrap();
        assert_eq!(stats.count, 10);
        assert_eq!(stats.min_ms, 10);
        assert_eq!(stats.p50_ms, 50);
        assert_eq!(stats.p95_ms, 100);
        assert_eq!(stats.max_ms, 100);
        assert!(LatencyStats::from_samples(&[]).is_none());
    }
}
