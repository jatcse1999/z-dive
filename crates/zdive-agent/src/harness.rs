use crate::agenda::{self, Change, Paused};
use crate::controller::{self, ControllerDecision, EvidenceNeed};
use crate::executor::ToolExecutor;
use crate::gate::{ActionKey, DispatchCheck, ExecutionGate, GateVerdict, WindowBinding};
use crate::lens_flow::resolve_lens_selection;
use crate::prepare::SessionPreparer;
use crate::prompt::SYSTEM_PROMPT;
use crate::task_record::{SendAuthVerdict, TaskRecord};
use crate::verify::VerificationTracker;
use anyhow::Result;
use zdive_core::{
    diagnose_provider_error, diagnose_slow_turn, AppConfig, FailureDiagnosis, RunTrace,
    SteerEvent, SteerSource, SteeringHub, TraceEvent, TraceEventKind, TraceStore,
    VerificationState,
};
use zdive_cursor::{emergency_release_all_inputs, DiveLensStore};
use zdive_providers::{
    extract_decision, AgentDecision, ChatImage, PlannedStep, ProviderEngine, StreamParseEvent,
    StreamingActionParser, TurnDelta, TurnRequest,
};
use zdive_uia::UiSnapshot;
use parking_lot::RwLock;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::mpsc;

/// Presentation state is explicit so provider text cannot change the activity indicator.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Activity {
    #[default]
    Idle,
    /// Local subscription CLI (e.g. `agy acp`, `codex app-server`, `claude`) is booting for the first time.
    StartingCli,
    Reading,
    Thinking,
    Acting,
    Watching,
    Verifying,
}

#[derive(Debug, Clone, Default)]
pub struct LiveStatus {
    pub activity: Activity,
    pub output_clock: String,
    pub action_flash: Option<(Instant, Instant, String)>,
    pub running: bool,
    pub offline_retry: Option<String>,
    pub step: usize,
    pub goal: String,
    pub status_text: String,
    pub last_run_id: Option<String>,
    /// Row 2 in Dynamic Notch: live streaming / latest reasoning thought
    pub thinking_text: String,
    /// Row 3 in Dynamic Notch: latest active tool call / action summary
    pub tool_text: String,
    /// Expanded Row 3 log: recent tool calls with timings in this session
    pub tool_history: Vec<String>,
    /// Row 4 in Dynamic Notch: latest response / answer transcript from Zdive
    pub output_text: String,
    /// Timestamp when `output_text` was last updated (keeps notch gently open to read responses)
    pub output_updated_at: Option<Instant>,
    /// Compact network warning badge shown in Notch & Companion when internet is degraded/offline
    pub network_badge: Option<String>,
    /// Actionable user-facing network guidance when internet health drops
    pub network_prompt: Option<String>,
}

impl LiveStatus {
    fn publish_reply(&mut self, text: &str) {
        self.output_text = text.to_owned();
        self.output_clock = chrono::Local::now().format("%H:%M:%S").to_string();
        self.output_updated_at = Some(Instant::now());
    }

    fn begin_tool(&mut self, tool: &str, args: &serde_json::Value) {
        self.activity = match tool {
            "wait" | "watch_dom" => Activity::Watching,
            "inspect" | "screenshot" | "snippet" => Activity::Reading,
            _ => Activity::Acting,
        };
        let label = crate::executor::action_caption(tool, args);
        let now = Instant::now();
        let start = self.action_flash.as_ref()
            .filter(|(_, last, _)| last.elapsed().as_millis() < 1400)
            .map_or(now, |(start, _, _)| *start);
        self.action_flash = (self.activity == Activity::Acting).then(|| (start, now, label.clone()));
        self.tool_text = format!("{label}…");
    }
}

#[derive(Debug, Clone)]
pub struct SessionTurn {
    pub goal: String,
    pub summary: String,
}

/// Watermarked summary generated asynchronously in the background before context rollover
/// so rotating to a fresh session swaps in compressed history + verbatim delta turns with 0ms stall.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CompactedMemory {
    pub summary: String,
    pub covered_turns: usize,
    pub covered_actions: usize,
    pub elapsed_ms: u64,
}

#[derive(Debug, Clone)]
pub struct AgentRunOutcome {
    pub run_id: String,
    pub latest_input: SteerEvent,
    pub used_provider: bool,
    pub provider_turns_in_session: usize,
    pub model_signature: String,
    pub model_label: String,
    pub history: Vec<SessionTurn>,
    pub total_history_turns: usize,
    pub compacted: Option<CompactedMemory>,
    pub recent_actions: Vec<String>,
    pub success: bool,
    pub summary: String,
    pub steps_taken: usize,
    pending_tasks: Vec<Paused>,
    cancel_epoch: u64,
    pub task_record: Option<TaskRecord>,
    pub total_ms: u64,
}

#[derive(Clone)]
pub struct AgentHarness {
    pub providers: ProviderEngine,
    pub executor: ToolExecutor,
    pub traces: TraceStore,
    pub hub: SteeringHub,
    pub live_status: Arc<RwLock<LiveStatus>>,
    pub dom_watch_flag: Option<Arc<std::sync::atomic::AtomicBool>>,
    pub preparer: SessionPreparer,
    pub verifier: VerificationTracker,
    pub lens: DiveLensStore,
    pub context_sync: Option<Arc<dyn Fn(&str, Vec<String>) + Send + Sync>>,
}

impl AgentHarness {
    pub fn new(
        providers: ProviderEngine,
        executor: ToolExecutor,
        traces: TraceStore,
        hub: SteeringHub,
    ) -> Self {
        Self {
            providers,
            executor,
            traces,
            hub,
            live_status: Arc::new(RwLock::new(LiveStatus::default())),
            dom_watch_flag: None,
            preparer: SessionPreparer::new(),
            verifier: VerificationTracker::new(),
            lens: DiveLensStore::new(),
            context_sync: None,
        }
    }

    pub fn with_dom_watch_flag(mut self, flag: Arc<std::sync::atomic::AtomicBool>) -> Self {
        self.dom_watch_flag = Some(flag);
        self
    }

    pub fn with_lens_store(mut self, lens: DiveLensStore) -> Self {
        self.lens = lens;
        self
    }

    pub fn with_context_sync<F>(mut self, f: F) -> Self
    where
        F: Fn(&str, Vec<String>) + Send + Sync + 'static,
    {
        self.context_sync = Some(Arc::new(f));
        self
    }

    /// Concurrently prepares foreground UIA snapshot, network health, and coalesced provider
    /// readiness on mic activation or filler speech ("Uh, can you...") with zero planning turns.
    pub async fn prepare_for_activation(&self, cfg: &AppConfig) {
        let account = cfg.account_id(&cfg.provider);
        let providers = self.providers.for_account(account);
        let ctx = self
            .preparer
            .prepare_concurrent(
                &self.executor.uia,
                &providers,
                cfg,
                &self.hub,
                false,
                ready_reply,
            )
            .await;
        let mut st = self.live_status.write();
        st.network_badge = ctx.network.notch_badge();
        st.network_prompt = ctx.network.user_prompt();
        drop(st);
        if let Some(ref snap) = ctx.snapshot {
            self.record_snapshot_visit(snap);
        }
    }

    /// Probes internet reachability/RTT and updates (or clears) the live network status badge
    /// & actionable prompt in both Dynamic Notch and Companion App.
    pub async fn refresh_network_status(
        &self,
        cfg: &AppConfig,
        force: bool,
    ) -> zdive_core::NetworkSnapshot {
        let account = cfg.account_id(&cfg.provider);
        let providers = self.providers.for_account(account);
        let snap = if cfg.network_health_monitoring {
            providers.network_monitor().probe(force).await
        } else {
            providers.network_monitor().snapshot()
        };
        let mut st = self.live_status.write();
        if cfg.network_health_monitoring {
            st.network_badge = snap.notch_badge();
            st.network_prompt = snap.user_prompt();
        } else {
            st.network_badge = None;
            st.network_prompt = None;
        }
        snap
    }

    pub fn status(&self) -> LiveStatus {
        self.live_status.read().clone()
    }

    pub fn set_status_text(&self, text: impl Into<String>) {
        self.live_status.write().status_text = text.into();
    }

    async fn retry_offline(&self, attempt: u8, run_id: &str, step: usize) {
        let label = format!("Offline - retrying {attempt}/3");
        {
            let mut st = self.live_status.write();
            st.network_prompt = Some(label.clone());
            st.offline_retry = Some(label.clone());
            st.status_text = label.clone();
            st.thinking_text = label.clone();
        }
        self.traces.push_event(run_id, TraceEvent::new(
            step, TraceEventKind::StatusUpdate, "Offline retry", &label,
        ));
        tokio::select! {
            _ = self.hub.cancelled() => {}
            _ = tokio::time::sleep(Duration::from_secs(1 << (attempt - 1))) => {}
        }
        let mut st = self.live_status.write();
        st.offline_retry = None;
        st.network_prompt = None;
    }

    /// Run a desktop task with live speech and UIA steering.
    pub async fn run_task(
        &self,
        initial_goal: impl Into<String>,
        cfg: AppConfig,
        pinned_hwnd: Option<isize>,
    ) -> Result<AgentRunOutcome> {
        let mut events = self.hub.subscribe();
        let text = initial_goal.into();
        let initial = SteerEvent::text_final(&text, text.split_whitespace().count());
        self.run_with_events(initial, cfg, pinned_hwnd, None, &mut events).await
    }

    pub async fn run_with_events(
        &self, mut input: SteerEvent, cfg: AppConfig, pinned_hwnd: Option<isize>,
        resume: Option<&AgentRunOutcome>, steer_rx: &mut tokio::sync::broadcast::Receiver<SteerEvent>,
    ) -> Result<AgentRunOutcome> {
        let started = Instant::now();
        input.text = input.text.trim().to_string();
        {
            let mut status = self.live_status.write();
            anyhow::ensure!(!status.running, "Another task is already active");
            self.hub.reset_for_run();
            status.running = true;
            status.activity = Activity::Reading;
            status.output_text.clear();
            status.output_clock.clear();
            status.action_flash = None;
            status.output_updated_at = None;
        }
        // RAII guard guarantees `live_status.running` ALWAYS resets to `false` on ANY early return,
        // error, cancel, or unwind — the Notch Stop button and runner can NEVER get stuck!
        struct RunActiveGuard {
            live_status: Arc<RwLock<LiveStatus>>,
            dom_watch_flag: Option<Arc<std::sync::atomic::AtomicBool>>,
        }
        impl Drop for RunActiveGuard {
            fn drop(&mut self) {
                let mut st = self.live_status.write();
                st.running = false;
                st.offline_retry = None;
                st.activity = Activity::Idle;
                if let Some(ref flag) = self.dom_watch_flag {
                    flag.store(false, std::sync::atomic::Ordering::SeqCst);
                }
            }
        }
        let _run_guard = RunActiveGuard {
            live_status: Arc::clone(&self.live_status),
            dom_watch_flag: self.dom_watch_flag.clone(),
        };
        if let Some(ref flag) = self.dom_watch_flag {
            flag.store(cfg.dom_event_steering, std::sync::atomic::Ordering::SeqCst);
        }

        let (run_id, offset) = resume.and_then(|prior| {
            let id = &prior.run_id;
            self.traces.resume(id, &input.text).map(|step| {
                self.traces.update_model_info(id, cfg.provider.id(), &cfg.model, cfg.reasoning_effort.as_str());
                (id.to_string(), step)
            })
        }).unwrap_or_else(|| (self.traces.start_run(RunTrace::new(
            &input.text, cfg.provider.id(), &cfg.model, cfg.reasoning_effort.as_str(),
        )), 0));

        {
            let mut st = self.live_status.write();
            st.running = true;
            st.step = 0;
            st.goal = input.text.clone();
            st.status_text = format!("Starting: {}", input.text);
            st.thinking_text.clear();
            st.tool_text.clear();
            st.last_run_id = Some(run_id.clone());
        }

        let continuation = resume.filter(|prev| prev.run_id == run_id && input.extends(&prev.latest_input));
        let event = if continuation.is_some() {
            TraceEvent::new(offset, TraceEventKind::WordSteer,
                format!("Live continuation ({} words)", input.word_count), format!("Full: \"{}\"", input.text))
        } else {
            TraceEvent::new(offset, TraceEventKind::RunStarted,
                format!("Started ({} · {})", cfg.provider.short_name(), cfg.model), format!("Goal: {}", input.text))
        };
        self.traces.push_event(&run_id, event);

        // Capture initial foreground (or pinned sandbox) UIA DOM (reusing fresh SessionPreparer cache!)
        // Race against `hub.cancelled()` so pressing Stop during a heavy browser UIA scan aborts in <1ms!
        let mut last_snap: Option<UiSnapshot> = match pinned_hwnd {
            None if crate::local::early_launch(&input, Some(&self.executor.apps)).is_some() => {
                self.preparer.fresh_snapshot(Duration::from_millis(350))
            }
            Some(hwnd) => {
                let _ = self.executor.focus_hwnd(hwnd);
                tokio::select! {
                    biased;
                    _ = self.hub.cancelled() => None,
                    snap = async {
                        tokio::time::sleep(std::time::Duration::from_millis(80)).await;
                        self.executor.uia.snapshot_window(hwnd, 90).await.ok()
                    } => snap,
                }
            }
            None => match self.preparer.fresh_snapshot(Duration::from_millis(350)) {
                Some(cached) => Some(cached),
                None => tokio::select! {
                    biased;
                    _ = self.hub.cancelled() => None,
                    snap = self.executor.uia.snapshot_foreground(90) => snap.ok(),
                },
            },
        };

        // Structured TaskRecord preserving constraints, target bindings, pending draft slots,
        // and recent canvas shape geometry across consecutive turns in the same session!
        let mut task_record = match resume.and_then(|p| p.task_record.clone()) {
            Some(mut prev_rec) if resume.is_some_and(|p| p.run_id == run_id) => {
                if prev_rec.try_fill_pending_draft(&input) {
                    self.traces.push_event(
                        &run_id,
                        TraceEvent::new(
                            offset,
                            TraceEventKind::LocalDecision,
                            "Filled pending draft slot",
                            prev_rec.status_report(),
                        ),
                    );
                } else {
                    prev_rec.ingest_utterance(&input);
                }
                prev_rec
            }
            Some(prev_rec) => {
                let mut fresh = TaskRecord::from_utterance(&input);
                if last_snap.as_ref().is_some_and(is_canvas_app_snap) {
                    fresh.canvas_shapes = prev_rec.canvas_shapes;
                }
                fresh
            }
            _ => TaskRecord::from_utterance(&input),
        };
        let mut active_canvas_tool = String::from("Shape");
        let mut last_canvas_click_xy: Option<(i32, i32)> = None;
        let mut last_hotkey_was_select_all = false;
        if let Some(onset) = input.speech_onset_ms {
            self.traces.update_metrics(&run_id, |m| {
                m.speech_onset_ms = Some(onset);
                if input.is_final {
                    m.final_transcript_ms = Some(started.elapsed().as_millis() as u64);
                } else {
                    m.first_intent_ms = Some(started.elapsed().as_millis() as u64);
                }
            });
        }
        let mut exec_gate = ExecutionGate::new();
        if last_snap.is_some() {
            exec_gate.note_dom_refreshed();
        }
        let mut first_dispatch_recorded = false;
        let mut first_effect_recorded = false;
        let mut exec_total_ms = 0u64;
        let mut verify_total_ms = 0u64;
        let mut model_calls_count = 0usize;
        let mut local_actions_count = 0usize;
        let mut streamed_actions_count = 0usize;
        let mut screenshot_bytes_total = 0u64;
        let mut started_before_speech_end = false;
        let mut verification_state = VerificationState::Executed;
        let mut active_lens_prompt: Option<String> = None;
        let mut pending_images: Vec<ChatImage> = Vec::new();

        // Resolve any active Dive Lens visual selection ONCE (ShowMe / AssistMe / DoIt)
        if let Some(sel) = self.lens.current() {
            let resolved = resolve_lens_selection(&self.executor.uia, &sel).await;
            self.traces.push_event(
                &run_id,
                TraceEvent::new(
                    offset,
                    TraceEventKind::LensSelection,
                    format!("Dive Lens ({:?})", sel.mode),
                    &resolved.prompt_block,
                ),
            );
            active_lens_prompt = Some(resolved.prompt_block);
            if let Some(crop) = resolved.crop_image {
                screenshot_bytes_total += crop.base64_data.len() as u64;
                pending_images.push(crop);
            }
        }

        if let Some(ref snap) = last_snap {
            self.record_snapshot_visit(snap);
            self.traces.push_event(
                &run_id,
                TraceEvent::new(
                    offset,
                    TraceEventKind::DomSnapshot,
                    format!("Initial UIA DOM ({} nodes)", snap.nodes.len()),
                    snap.to_compact_prompt(90),
                )
                .with_duration(snap.captured_ms),
            );
        }
        let mut verification_frame = false;
        let mut parse_failures = 0;
        let mut provider_blocked = false;
        let mut reminded_renderer = false;
        let mut last_action_report = String::new();
        let mut last_tool_sig = String::new();
        let mut repeat_count = 0usize;
        let mut recovery_note = String::new();
        let mut needs_visual_verify = false;
        let mut verify_passes = 0usize;
        const MAX_VISUAL_VERIFY_PASSES: usize = 2;
        let mut final_success = false;
        let mut final_summary = String::new();
        let mut steps_taken = 0usize;
        let mut committed_prefix = String::new();

        let account = cfg.account_id(&cfg.provider);
        let providers = self.providers.for_account(account);
        let model_signature = format!(
            "{}:{}:{}:{account:?}",
            cfg.provider.id(),
            cfg.model,
            cfg.reasoning_effort.as_str()
        );
        let model_label = cfg.model_pill_label();
        // Roll over the underlying ACP LLM context every 10 turns (or on model switch) so turn #92
        // stays just as fast as turn #1 (~2s instead of 14s!). At turn 7 (70% full), fire an async
        // background sidecar pre-compactor + standby session pre-warm so Turn 10 swaps with 0ms stall!
        const MAX_ACP_TURNS_BEFORE_ROLLOVER: usize = 10;
        const PRECOMPACT_TRIGGER_TURN: usize = 7;
        let switched_model = resume.filter(|p| p.run_id == run_id && p.model_signature != model_signature);
        let same_acp_context = resume.is_some_and(|p| {
            p.used_provider
                && p.run_id == run_id
                && p.model_signature == model_signature
                && p.provider_turns_in_session < MAX_ACP_TURNS_BEFORE_ROLLOVER
        });
        let mut needs_session = !same_acp_context;
        let mut used_provider = same_acp_context;
        let mut provider_turns_in_session = if same_acp_context {
            resume.map_or(0, |p| p.provider_turns_in_session)
        } else {
            0
        };
        let mut prior_history: Vec<SessionTurn> = resume
            .map(|p| p.history.clone())
            .unwrap_or_default();
        let mut total_history_turns: usize = resume
            .map(|p| p.total_history_turns.max(p.history.len()))
            .unwrap_or(0);
        let mut compacted_memory: Option<CompactedMemory> = resume
            .filter(|p| p.run_id == run_id)
            .and_then(|p| p.compacted.clone());
        let precompact_slot: Arc<RwLock<Option<CompactedMemory>>> = Arc::new(RwLock::new(None));
        let mut precompact_launched = false;
        let mut recent_actions: Vec<String> = resume
            .map(|p| p.recent_actions.clone())
            .unwrap_or_default();
        let mut total_actions_count: usize = recent_actions.len();

        // T3-style Provider Context Handoff when user switches provider/model mid-session!
        let mut handoff_packet: Option<String> = None;
        if let Some(prev) = switched_model {
            let mut packet = format!(
                "[PROVIDER CONTEXT HANDOFF]\nSwitched from {} to {} inside the SAME continuous session.\nContinue seamlessly from the current desktop state without repeating already completed work.\n",
                prev.model_label, model_label
            );
            if !prev.history.is_empty() {
                packet.push_str("Prior completed turns handed off:\n");
                for (i, h) in prev.history.iter().rev().take(6).rev().enumerate() {
                    packet.push_str(&format!("{}. User: \"{}\" -> {}\n", i + 1, h.goal, h.summary));
                }
            }
            if !prev.recent_actions.is_empty() {
                packet.push_str("Recent actions already executed:\n");
                for act in prev.recent_actions.iter().rev().take(8).rev() {
                    packet.push_str(&format!("- {}\n", act));
                }
            }
            let mem = self.executor.memory.compact_prompt_context(1100);
            if !mem.is_empty() {
                packet.push_str(&mem);
            }
            let visible_note = format!(
                "Handed off {} turn(s) and {} action(s) from {} -> {}",
                prev.history.len(),
                prev.recent_actions.len(),
                prev.model_label,
                model_label
            );
            self.traces.push_event(
                &run_id,
                TraceEvent::new(
                    offset,
                    TraceEventKind::ContextHandoff,
                    format!("Handoff · {} → {}", prev.model_label, model_label),
                    visible_note,
                ),
            );
            handoff_packet = Some(packet);
        }
        // Keep a separate checkpoint for each unfinished task. Never queue stale model
        // steps or screen coordinates: resumption always starts from a fresh observation.
        let cancel_epoch = self.hub.cancel_epoch();
        let mut pending = resume.filter(|p| p.run_id == run_id && p.cancel_epoch == cancel_epoch)
            .map(|p| p.pending_tasks.clone()).unwrap_or_default();
        let mut transition: Option<Change> = None;
        let mut round = 0usize;
        let mut offline_attempts = 0u8;
        let readiness_ttl = Duration::from_secs(cfg.readiness_ttl_secs.max(15));
        let mut model_ready = providers.is_ready_cached(
            &cfg.provider,
            cfg.api(),
            &cfg.model,
            cfg.reasoning_effort,
            readiness_ttl,
        );
        let mut bot_game: Option<crate::bot::Game> = None;
        let mut progress = Progress::default();
        'planning: loop {
            if cfg.model.trim().is_empty() {
                final_summary = "No model selected. Choose a model in Settings.".into();
                self.traces.push_event(&run_id, TraceEvent::new(offset,TraceEventKind::Error,"Model required",&final_summary));
                break;
            }
            if self.hub.is_cancelled() {
                let cancel_t0 = Instant::now();
                let _ = emergency_release_all_inputs();
                exec_gate.on_cancel();
                let ack_ms = cancel_t0.elapsed().as_millis() as u64;
                self.traces.update_metrics(&run_id, |m| m.cancel_ack_ms = Some(ack_ms));
                final_success = false;
                final_summary = "Cancelled by user.".into();
                break;
            }
            if let Some(change) = transition.take() {
                bot_game = None;
                let step = offset + steps_taken;
                let log = |title: &str, detail: &str| self.traces.push_event(&run_id,
                    TraceEvent::new(step, TraceEventKind::StatusUpdate, title, detail));
                if let Some(ref flag) = self.dom_watch_flag {
                    flag.store(cfg.dom_event_steering, std::sync::atomic::Ordering::SeqCst);
                }
                let mut restore = None;
                match change {
                    Change::Stop => {
                        let cancel_t0 = Instant::now();
                        let _ = emergency_release_all_inputs();
                        exec_gate.on_cancel();
                        self.hub.request_cancel();
                        let ack_ms = cancel_t0.elapsed().as_millis() as u64;
                        self.traces.update_metrics(&run_id, |m| m.cancel_ack_ms = Some(ack_ms));
                        final_summary = "Cancelled by user.".into();
                        break;
                    }
                    Change::DropPrevious | Change::DropOriginal => {
                        if !pending.is_empty() {
                            let index = if matches!(change, Change::DropOriginal) { 0 } else { pending.len() - 1 };
                            log("Discarded paused task", &pending.remove(index).input.text);
                        }
                        recovery_note = "Continue the current task only. Check progress before acting.".into();
                        continue;
                    }
                    Change::Discard | Change::Finished => {
                        if final_success {
                            prior_history.push(SessionTurn { goal: input.text.clone(), summary: final_summary.clone() });
                            total_history_turns += 1;
                            self.executor.memory.append_session_turn(&input.text, &final_summary);
                            log("Interruption completed", &final_summary);
                            self.live_status.write().publish_reply(&final_summary);
                        } else {
                            log("Discarded current task", &input.text);
                        }
                        let Some(old) = pending.pop() else {
                            final_summary = "Discarded the current task.".into();
                            break;
                        };
                        restore = Some(old);
                    }
                    Change::Interrupt(next) => {
                        log("Paused task", &input.text);
                        pending.push(Paused {
                            input: input.clone(),
                            prefix: std::mem::take(&mut committed_prefix),
                            actions: std::mem::take(&mut recent_actions),
                            last_result: std::mem::take(&mut last_action_report),
                            window: last_snap.as_ref().map(|s| s.window.clone()),
                            verify: needs_visual_verify, passes: verify_passes, round,
                        });
                        // Keep at most 2 paused tasks so stale 4-minute-old goals never resurface
                        if pending.len() > 2 {
                            pending.remove(0);
                        }
                        input = next;
                    }
                    Change::Replace(next) => {
                        log("Replaced task", &input.text);
                        input = next;
                    }
                }
                pending_images.clear();
                verification_frame = false;
                parse_failures = 0;
                reminded_renderer = false;
                progress = Progress::default();
                last_tool_sig.clear();
                repeat_count = 0;
                handoff_packet = None;
                needs_session = true;
                provider_turns_in_session = 0;
                precompact_launched = false;
                final_success = false;
                final_summary.clear();
                if let Some(old) = restore {
                    input = old.input;
                    committed_prefix = old.prefix;
                    recent_actions = old.actions;
                    last_action_report = old.last_result;
                    needs_visual_verify = old.verify;
                    verify_passes = old.passes;
                    round = old.round.saturating_sub(1);
                    log("Resuming task", &input.text);
                    let mut window_note = String::new();
                    if let Some(win) = old.window {
                        // Never auto-refocus Zdive's own companion window when resuming a task!
                        if !zdive_uia::is_self_window(&win) {
                            window_note = format!("Previously active window: {} ({}).", win.title, win.process_name);
                            // Check identity before restoring focus. A handle may have been recycled.
                            if pinned_hwnd.is_none() && win.hwnd != 0 && !win.process_name.is_empty()
                                && self.executor.uia.list_windows().await.is_ok_and(|wins|
                                    wins.iter().any(|w| w.hwnd == win.hwnd && w.process_name == win.process_name
                                        && w.title == win.title)) && !self.hub.is_cancelled() {
                                let _ = self.executor.focus_hwnd(win.hwnd);
                            }
                        }
                    }
                    recovery_note = format!(
                        "[RESUMED TASK] {window_note} Check the current window and restore the right app/tab before acting. Continue unfinished work only. Never repeat completed actions or use old element IDs. Recent progress:\n{}",
                        recent_actions.join("\n"));
                    if last_action_report.is_empty() && !recent_actions.is_empty() {
                        last_action_report = recent_actions.join("\n");
                    }
                } else {
                    log("New active task", &input.text);
                    round = 0;
                    needs_visual_verify = false;
                    verify_passes = 0;
                    committed_prefix.clear();
                    recent_actions.clear();
                    last_action_report.clear();
                    recovery_note.clear();
                }
                self.traces.update_goal(&run_id, &input.text);
                {
                    let mut st = self.live_status.write();
                    st.goal = input.text.clone();
                    st.activity = Activity::Reading;
                    st.action_flash = None;
                    st.thinking_text.clear();
                    st.tool_text.clear();
                    st.status_text = format!("{} · {} paused", input.text, pending.len());
                }
                last_snap = match pinned_hwnd {
                    Some(hwnd) => tokio::select! {
                        biased;
                        _ = self.hub.cancelled() => None,
                        snap = self.executor.uia.snapshot_window(hwnd, 90) => snap.ok(),
                    },
                    None if last_action_report.is_empty() && crate::local::early_launch(&input, Some(&self.executor.apps)).is_some() => None,
                    None => tokio::select! {
                        biased;
                        _ = self.hub.cancelled() => None,
                        snap = self.executor.uia.snapshot_foreground(90) => snap.ok(),
                    },
                };
                if self.hub.is_cancelled() { continue; }
            }
            round += 1;
            let continuous_mode = is_continuous_until_stop_goal(&input.text);
            if !continuous_mode && cfg.max_steps > 0 && round > cfg.max_steps {
                break;
            }
            steps_taken += 1;
            let step = offset + steps_taken;
            if self.hub.is_cancelled() {
                final_summary = "Cancelled by user.".into();
                self.traces.push_event(
                    &run_id,
                    TraceEvent::new(step, TraceEventKind::RunCancelled, "Run Cancelled", &final_summary),
                );
                break;
            }

            // Background watermarked pre-compaction + standby session pre-warm at 70% of rollover
            // budget (turn 7 of 10). Runs concurrently on an isolated sidecar session so turns 8-10
            // execute with ZERO interruption, and Turn 10 swaps in the compressed memory + verbatim
            // delta turns with 0ms stall!
            if provider_turns_in_session >= PRECOMPACT_TRIGGER_TURN
                && provider_turns_in_session < MAX_ACP_TURNS_BEFORE_ROLLOVER
                && !precompact_launched
                && used_provider
            {
                precompact_launched = true;
                // 1) Pre-warm the NEXT standby session so Turn 10 rollover skips ~1.2s session/new!
                let warm_providers = providers.clone();
                let warm_kind = cfg.provider.clone();
                let warm_model = cfg.model.clone();
                let warm_effort = cfg.reasoning_effort;
                tokio::spawn(async move {
                    let _ = warm_providers
                        .warm_up_session(warm_kind, &warm_model, warm_effort, SYSTEM_PROMPT)
                        .await;
                });

                // 2) Compact older turns/actions in the background if there is real state to distill
                if let Some(digest_prompt) = build_precompaction_input(
                    compacted_memory.as_ref(),
                    &prior_history,
                    total_history_turns,
                    &recent_actions,
                    total_actions_count,
                    &input.text,
                ) {
                    let slot = Arc::clone(&precompact_slot);
                    let bg_providers = providers.clone();
                    let bg_kind = cfg.provider.clone();
                    let bg_byok = cfg.api().clone();
                    let bg_model = cfg.model.clone();
                    let snap_turns = total_history_turns;
                    let snap_actions = total_actions_count;
                    tokio::spawn(async move {
                        let t0 = Instant::now();
                        if let Ok(Some(summary)) = bg_providers
                            .compact_context(
                                &bg_kind,
                                &bg_byok,
                                &bg_model,
                                crate::prompt::COMPACTION_SYSTEM_PROMPT,
                                &digest_prompt,
                            )
                            .await
                        {
                            let clean = summary.trim();
                            if !clean.is_empty() && clean.len() <= 1400 {
                                *slot.write() = Some(CompactedMemory {
                                    summary: clean.to_string(),
                                    covered_turns: snap_turns,
                                    covered_actions: snap_actions,
                                    elapsed_ms: t0.elapsed().as_millis() as u64,
                                });
                            }
                        }
                    });
                }
            }

            // In long-running sessions, roll over the underlying ACP session every 10 turns so
            // turn #100 stays just as fast (~2s) as turn #1 without overflowing provider context!
            // Never block waiting for background pre-compaction: swap instantaneously if ready!
            if provider_turns_in_session >= MAX_ACP_TURNS_BEFORE_ROLLOVER {
                needs_session = true;
                provider_turns_in_session = 0;
                precompact_launched = false;
                if let Some(ready) = precompact_slot.write().take() {
                    let detail = format!(
                        "Swapped pre-compacted summary (0ms main-loop stall · background {}ms · covered {} turns, {} actions)",
                        ready.elapsed_ms, ready.covered_turns, ready.covered_actions
                    );
                    self.traces.push_event(
                        &run_id,
                        TraceEvent::new(
                            step,
                            TraceEventKind::ContextHandoff,
                            "Pre-compacted context swapped (0ms stall)",
                            detail,
                        ),
                    );
                    compacted_memory = Some(ready);
                }
            }

            self.live_status.write().step = step;

            let pending_launch = if round == 1 && pinned_hwnd.is_none() {
                crate::local::early_launch(&input, Some(&self.executor.apps))
                    .map(|action| (input.clone(), action))
            } else { None };
            // Drain any queued 3-word user steers & coalesce DOM-change steers (keep latest 2!)
            let mut steer_notes = Vec::new();
            let mut dom_steers = Vec::new();
            while let Ok(ev) = steer_rx.try_recv() {
                if ev.source == SteerSource::DomChange {
                    dom_steers.push(ev);
                } else {
                    if let Some(change) = agenda::route(&input, &ev) {
                        transition = Some(change);
                        continue 'planning;
                    }
                    self.apply_steer_event(&run_id, step, &ev, &mut input, &mut committed_prefix, &mut steer_notes);
                }
            }
            // Wait locally for a missing object instead of sending an incomplete drawing
            // prompt and burning model turns inspecting an unchanged window.
            while matches!(input.source, SteerSource::VoiceFinal | SteerSource::VoicePartial)
                && agenda::unfinished_request(&input.text) {
                self.live_status.write().activity = Activity::Watching;
                tokio::select! {
                    biased;
                    _ = self.hub.cancelled() => continue 'planning,
                    Some(ev) = next_user_intent(steer_rx) => {
                        if let Some(change) = agenda::route(&input, &ev) {
                            transition = Some(change);
                            continue 'planning;
                        }
                        self.apply_steer_event(&run_id, step, &ev, &mut input, &mut committed_prefix, &mut steer_notes);
                    }
                    _ = tokio::time::sleep(std::time::Duration::from_millis(3000)) => break,
                }
            }
            let dom_len = dom_steers.len();
            for ev in dom_steers.into_iter().skip(dom_len.saturating_sub(2)) {
                self.apply_steer_event(&run_id, step, &ev, &mut input, &mut committed_prefix, &mut steer_notes);
            }

            if last_action_report.is_empty() && pinned_hwnd.is_none() {
                // GS1-inspired deterministic controller: handles status queries ("What's left?"),
                // filler prep, missing-composer targeted UIA escalation, consequential auth checks,
                // and fast local actions before touching the cloud planner!
                let ctrl_decision = controller::decide(&input, last_snap.as_ref(), Some(&self.executor.apps));
                match &ctrl_decision {
                    ControllerDecision::Stop => {
                        self.hub.request_cancel();
                        let _ = emergency_release_all_inputs();
                        final_summary = "Cancelled by user.".into();
                        break;
                    }
                    ControllerDecision::AnswerStatus => {
                        final_success = true;
                        final_summary = task_record.status_report();
                        self.traces.push_event(
                            &run_id,
                            TraceEvent::new(step, TraceEventKind::LocalDecision, "Status report", &final_summary),
                        );
                        break;
                    }
                    ControllerDecision::Hold { reason } => {
                        task_record.hold_outgoing_draft();
                        self.hub.set_paused(true);
                        self.traces.push_event(
                            &run_id,
                            TraceEvent::new(step, TraceEventKind::LocalDecision, "Holding pending actions", reason),
                        );
                        final_success = true;
                        final_summary = format!("Paused and held pending actions. {}", task_record.status_report());
                        break;
                    }
                    ControllerDecision::RequireAuthorization { verb, reason, .. } => {
                        let live_hwnd = last_snap.as_ref().map_or(0, |s| s.window.hwnd);
                        let live_entity = last_snap.as_ref().map(|s| s.window.title.as_str());
                        let auth = task_record.authorize_standalone_send(live_hwnd, live_entity);
                        self.traces.push_event(
                            &run_id,
                            TraceEvent::new(
                                step,
                                TraceEventKind::LocalDecision,
                                format!("Consequential gate: {verb}"),
                                format!("{reason} Verdict: {auth:?}"),
                            ),
                        );
                        if let SendAuthVerdict::TargetInvalidated { expected, actual } = auth {
                            final_success = false;
                            final_summary = format!(
                                "Stopped before sending: active conversation changed from '{}' to '{}'. Confirm the right chat first.",
                                expected, actual
                            );
                            verification_state = VerificationState::Blocked;
                            break;
                        }
                    }
                    ControllerDecision::GatherEvidence {
                        need: EvidenceNeed::TargetedUia { roles, name_hint, reason },
                        ..
                    } => {
                        self.traces.push_event(
                            &run_id,
                            TraceEvent::new(step, TraceEventKind::LocalDecision, "Targeted UIA escalation", reason),
                        );
                        let hwnd = last_snap.as_ref().map_or(0, |s| s.window.hwnd);
                        if let Ok(extra_nodes) = self
                            .executor
                            .uia
                            .query_controls(hwnd, roles.clone(), name_hint.clone(), 16)
                            .await
                        {
                            if let Some(ref mut snap) = last_snap {
                                for n in extra_nodes {
                                    if !snap.nodes.iter().any(|e| e.rect == n.rect && e.role == n.role) {
                                        snap.nodes.push(n);
                                    }
                                }
                                exec_gate.note_dom_refreshed();
                            }
                        }
                    }
                    _ => {}
                }

                let prefix = pending_launch.filter(|(first, _)| input.extends(first));
                let has_more = prefix.is_some();
                let direct = prefix
                    .map(|(_, action)| action)
                    .or_else(|| {
                        if !cfg.controller_observation_mode {
                            match &ctrl_decision {
                                ControllerDecision::ExecuteLocal {
                                    tool,
                                    args,
                                    has_trailing_clause,
                                    ..
                                } => Some(crate::local::LocalLaunch {
                                    tool,
                                    args: args.clone(),
                                    has_trailing_clause: *has_trailing_clause,
                                }),
                                _ => None,
                            }
                        } else {
                            None
                        }
                    })
                    .or_else(|| crate::local::early_launch(&input, Some(&self.executor.apps)))
                    .or_else(|| {
                        crate::local::point_out(&input.text, last_snap.as_ref()?)
                    })
                    .or_else(|| {
                        crate::local::playback(&input.text, last_snap.as_ref()?).map(|(tool, args)| {
                            crate::local::LocalLaunch {
                                tool,
                                args,
                                has_trailing_clause: false,
                            }
                        })
                    });
                if !model_ready && (direct.is_some() || crate::bot::requested(&input.text)) {
                    // Scoped ReadinessCache with single-flight coalescing:
                    // Reuses verified session readiness in 0ms; when unknown, holds desktop actions
                    // until the live probe succeeds and diagnoses network vs provider accurately!
                    let check = Instant::now();
                    let cli_cold = !providers.is_cli_warm(&cfg.provider).await;
                    let cli_boot_label = cli_cold
                        .then(|| ProviderEngine::cli_startup_label(&cfg.provider))
                        .flatten();
                    {
                        let mut st = self.live_status.write();
                        if let Some(lbl) = cli_boot_label {
                            st.activity = Activity::StartingCli;
                            st.status_text = lbl.to_string();
                            st.thinking_text = format!("First-time CLI startup · {lbl}");
                        } else {
                            st.thinking_text = format!("Checking {model_label}…");
                        }
                    }
                    let result = tokio::select! {
                        biased;
                        _ = self.hub.cancelled() => {
                            let cancel_t0 = Instant::now();
                            let _ = emergency_release_all_inputs();
                            exec_gate.on_cancel();
                            let bg_p = providers.clone();
                            let bg_k = cfg.provider.clone();
                            tokio::spawn(async move {
                                bg_p.cancel_inflight(&bg_k).await;
                            });
                            let ack_ms = cancel_t0.elapsed().as_millis() as u64;
                            self.traces.update_metrics(&run_id, |m| m.cancel_ack_ms = Some(ack_ms));
                            final_summary = "Cancelled by user.".into();
                            break;
                        }
                        res = providers.ensure_ready(
                            &cfg.provider,
                            cfg.api(),
                            &cfg.model,
                            cfg.reasoning_effort,
                            readiness_ttl,
                            ready_reply,
                        ) => res,
                    };
                    match result {
                        Ok((ms, cached)) => {
                            let check_ms = if cached { ms } else { check.elapsed().as_millis() as u64 };
                            self.traces.update_metrics(&run_id, |m| {
                                m.readiness_ms.get_or_insert(check_ms);
                            });
                            self.traces.push_event(
                                &run_id,
                                TraceEvent::new(
                                    step,
                                    TraceEventKind::ReadinessCheck,
                                    if cached {
                                        "Model ready (cached)"
                                    } else if cli_boot_label.is_some() {
                                        "CLI cold start & model ready"
                                    } else {
                                        "Model ready"
                                    },
                                    if let Some(lbl) = cli_boot_label {
                                        format!("{model_label} ({lbl} finished in {check_ms}ms)")
                                    } else {
                                        model_label.clone()
                                    },
                                )
                                .with_duration(check_ms),
                            );
                            needs_session = true;
                            model_ready = true;
                            self.live_status.write().thinking_text.clear();
                            if direct.is_some() {
                                // Overlap SYSTEM_PROMPT thread/session warm-up with local app/URL launch
                                // so Step 2 hits a pre-warmed standby thread with 0ms setup!
                                let warm_p = providers.clone();
                                let warm_kind = cfg.provider.clone();
                                let warm_model = cfg.model.clone();
                                let warm_effort = cfg.reasoning_effort;
                                tokio::spawn(async move {
                                    let _ = warm_p
                                        .warm_up_session(
                                            warm_kind,
                                            &warm_model,
                                            warm_effort,
                                            SYSTEM_PROMPT,
                                        )
                                        .await;
                                });
                            }
                            if !cached && (last_snap.is_some() || !steer_rx.is_empty()) {
                                if last_snap.is_some() {
                                    last_snap = self.executor.uia.snapshot_foreground(90).await.ok();
                                    exec_gate.note_dom_refreshed();
                                }
                                round = round.saturating_sub(1);
                                continue;
                            }
                        }
                        Err(raw_err) => {
                            let net = if cfg.network_health_monitoring {
                                providers.network_monitor().probe(true).await
                            } else {
                                providers.network_monitor().snapshot()
                            };
                            let (diag, msg) = diagnose_provider_error(
                                &raw_err,
                                &model_label,
                                cfg.provider.display_name(),
                                &net,
                            );
                            {
                                let mut st = self.live_status.write();
                                st.network_badge = net.notch_badge();
                                st.network_prompt = net.user_prompt();
                            }
                            // Only restart an untouched first turn. Re-enter planning to drain
                            // new speech and rebuild the request, never replay a committed tool.
                            if cfg.network_health_monitoring && retry_initial_turn(
                                &diag, offline_attempts, round, local_actions_count + streamed_actions_count,
                            ) {
                                offline_attempts += 1;
                                providers.invalidate_readiness(&cfg.provider);
                                model_ready = false;
                                self.retry_offline(offline_attempts, &run_id, step).await;
                                if pinned_hwnd.is_none() { last_snap = None; }
                                round -= 1;
                                continue 'planning;
                            }
                            final_summary = msg;
                            self.traces.push_event(
                                &run_id,
                                TraceEvent::new(
                                    step,
                                    TraceEventKind::Error,
                                    "Model unavailable",
                                    &final_summary,
                                )
                                .with_duration(check.elapsed().as_millis() as u64),
                            );
                            break;
                        }
                    }
                }
                if let Some(launch) = direct {
                    let tool = launch.tool;
                    let args = launch.args;
                    let has_trailing = has_more || launch.has_trailing_clause;
                    let local_rev = exec_gate.next_plan_revision();
                    let local_key = ActionKey {
                        run_id: run_id.clone(),
                        plan_revision: local_rev,
                        seq: 1,
                    };
                    let verdict = exec_gate.check_and_commit(&DispatchCheck {
                        key: local_key,
                        action_cancel_generation: cancel_epoch,
                        current_cancel_generation: self.hub.cancel_epoch(),
                        action_dom_generation: exec_gate.dom_generation(),
                        provider_ready: model_ready,
                        tool,
                        args: &args,
                        bound_window: None,
                        current_window: None,
                        consequential_authorized: false,
                    });
                    if verdict != GateVerdict::Allow {
                        continue;
                    }
                    if !first_dispatch_recorded {
                        first_dispatch_recorded = true;
                        if !input.is_final {
                            started_before_speech_end = true;
                        }
                        let d_ms = started.elapsed().as_millis() as u64;
                        self.traces.update_metrics(&run_id, |m| {
                            m.first_dispatch_ms = Some(d_ms);
                            m.started_before_speech_end |= started_before_speech_end;
                        });
                    }
                    local_actions_count += 1;
                    {
                        let mut st = self.live_status.write();
                        st.begin_tool(tool, &args);
                        st.tool_history.push(format!("local · {}", tool));
                        if st.tool_history.len() > 10 {
                            st.tool_history.remove(0);
                        }
                    }
                    self.traces.push_event(&run_id, TraceEvent::new(step, TraceEventKind::ToolCall,
                        format!("Local · {tool}"), "").with_tool(tool, args.clone()));
                    // Standalone local mini-actions (scroll, pause/play, hotkey, direct click with no
                    // trailing clause) don't need a 400-700ms post-action CV+UIA capture — finish in ~15-35ms!
                    // Race against live Stop or mid-action hard interruption (Discard/Replace/Interrupt)
                    // so interrupting even a 1.2s browser/app launch responds in <5ms!
                    let mut local_steered_in_flight = false;
                    let local_res = {
                        let local_exec_fut = self.executor.execute_observed(
                            tool,
                            &args,
                            last_snap.as_ref(),
                            &cfg,
                            has_trailing,
                            Some(self.hub.clone()),
                        );
                        tokio::pin!(local_exec_fut);
                        loop {
                            tokio::select! {
                                biased;
                                _ = self.hub.cancelled() => {
                                    let cancel_t0 = Instant::now();
                                    let _ = emergency_release_all_inputs();
                                    exec_gate.on_cancel();
                                    let ack_ms = cancel_t0.elapsed().as_millis() as u64;
                                    self.traces.update_metrics(&run_id, |m| m.cancel_ack_ms = Some(ack_ms));
                                    final_summary = "Cancelled by user.".into();
                                    break None;
                                }
                                Some(ev) = next_user_intent(steer_rx) => {
                                    if let Some(change) = agenda::route(&input, &ev) {
                                        let _ = emergency_release_all_inputs();
                                        transition = Some(change);
                                        continue 'planning;
                                    }
                                    if is_explicit_correction(&ev.text) {
                                        let _ = emergency_release_all_inputs();
                                        self.apply_steer_event(&run_id, step, &ev, &mut input, &mut committed_prefix, &mut steer_notes);
                                        task_record.ingest_utterance(&input);
                                        recovery_note = format!(
                                            "User redirected mid-action to: \"{}\". Act immediately on this updated goal.",
                                            input.text
                                        );
                                        continue 'planning;
                                    }
                                    self.apply_steer_event(&run_id, step, &ev, &mut input, &mut committed_prefix, &mut steer_notes);
                                    task_record.ingest_utterance(&input);
                                    local_steered_in_flight = true;
                                }
                                res = &mut local_exec_fut => break Some(res),
                            }
                        }
                    };
                    let Some(local_res) = local_res else {
                        break;
                    };
                    match local_res {
                        Ok(action) => {
                            exec_total_ms += action.duration_ms;
                            if !first_effect_recorded {
                                first_effect_recorded = true;
                                let eff_ms = started.elapsed().as_millis() as u64;
                                self.traces.update_metrics(&run_id, |m| m.first_effect_ms = Some(eff_ms));
                            }
                            task_record.record_effect(step, tool, &action.summary, VerificationState::Executed);
                            {
                                let mut st = self.live_status.write();
                                st.tool_text = format!("{} ({}ms)", action.summary, action.duration_ms);
                                if let Some(last) = st.tool_history.last_mut() {
                                    *last = format!("{} ({}ms)", action.summary, action.duration_ms);
                                }
                            }
                            self.traces.push_event(&run_id, TraceEvent::new(step, TraceEventKind::ToolResult,
                                &action.summary, &action.output).with_duration(action.duration_ms));
                            recent_actions.push(format!("{}: {}", action.summary, action.output.chars().take(120).collect::<String>()));
                            total_actions_count += 1;
                            if recent_actions.len() > 10 { recent_actions.remove(0); }
                            last_action_report = action.output;
                            if let Some(ref s) = action.new_snapshot {
                                self.record_snapshot_visit(s);
                                exec_gate.note_dom_refreshed();
                            }
                            last_snap = action.new_snapshot;
                            if self.hub.is_cancelled() || action.aborted_by_user {
                                let _ = emergency_release_all_inputs();
                                final_summary = "Cancelled by user.".into();
                                break;
                            }
                            let mut redirected = has_trailing || local_steered_in_flight;
                            while let Ok(ev) = steer_rx.try_recv() {
                                if ev.is_user_intent() {
                                    if let Some(change) = agenda::route(&input, &ev) {
                                        transition = Some(change);
                                        continue 'planning;
                                    }
                                    self.apply_steer_event(&run_id, step, &ev, &mut input, &mut committed_prefix, &mut steer_notes);
                                    task_record.ingest_utterance(&input);
                                    redirected = true;
                                }
                            }
                            if redirected {
                                if last_snap.is_none() {
                                    last_snap = self.executor.uia.snapshot_foreground(90).await.ok();
                                    if last_snap.is_some() { exec_gate.note_dom_refreshed(); }
                                }
                                continue;
                            }
                            final_success = true;
                            verification_state = VerificationState::Verified;
                            final_summary = std::mem::take(&mut last_action_report);
                            if !pending.is_empty() {
                                transition = Some(Change::Finished);
                                continue;
                            }
                            self.traces.push_event(&run_id, TraceEvent::new(step, TraceEventKind::RunCompleted,
                                "Done", &final_summary).with_duration(started.elapsed().as_millis() as u64));
                            break;
                        }
                        Err(e) => {
                            self.live_status.write().action_flash = None;
                            self.traces.push_event(&run_id, TraceEvent::new(step, TraceEventKind::Error,
                                "Local action failed", e.to_string()));
                            last_snap = self.executor.uia.snapshot_foreground(90).await.ok();
                            if last_snap.is_some() { exec_gate.note_dom_refreshed(); }
                        }
                    }
                }
            }

            if last_snap.is_none() && pinned_hwnd.is_none() {
                last_snap = self.executor.uia.snapshot_foreground(90).await.ok();
            }

            // Route verified computer games before screenshot capture or provider startup.
            if input.is_final && pinned_hwnd.is_none() && crate::bot::requested(&input.text) {
                if bot_game.is_none() {
                    // The normal 90-node budget reserves 40 slots for inputs and controls,
                    // which can silently drop the newest moves even when Resign is visible.
                    if last_snap.as_ref().is_some_and(is_chess_snap) {
                        last_snap = self.executor.uia.snapshot_foreground(240).await.ok();
                    }
                    if let Some(snap) = &last_snap {
                        bot_game = crate::bot::Game::start(snap, &self.executor.uia).await;
                    }
                }
                if let Some(game) = bot_game.as_mut() {
                    if let Some(ref flag) = self.dom_watch_flag {
                        flag.store(false, std::sync::atomic::Ordering::SeqCst);
                    }
                    let begin = Instant::now();
                    let mv = game.next();
                    let label = mv.map(|m| game.label(m)).unwrap_or_else(|| "Awaiting opponent".into());
                    let args = serde_json::json!({"move":label, "ply":game.moves.len(), "search_ms":begin.elapsed().as_millis()});
                    self.live_status.write().begin_tool("computer_chess", &args);
                    self.set_status_text(format!("Computer chess · {label}"));
                    self.traces.push_event(&run_id, TraceEvent::new(step, TraceEventKind::ToolCall,
                        format!("Local · {label}"), "").with_tool("computer_chess", args));
                    let result = tokio::select! {
                        biased;
                        _ = self.hub.cancelled() => {
                            final_summary = "Cancelled by user.".into();
                            break;
                        }
                        Some(ev) = next_user_intent(steer_rx) => {
                            bot_game = None;
                            last_snap = None;
                            if let Some(ref flag) = self.dom_watch_flag {
                                flag.store(cfg.dom_event_steering, std::sync::atomic::Ordering::SeqCst);
                            }
                            transition = agenda::route(&input, &ev);
                            if transition.is_none() {
                                self.apply_steer_event(&run_id, step, &ev, &mut input, &mut committed_prefix, &mut steer_notes);
                            }
                            continue 'planning;
                        }
                        result = game.play(mv, &self.executor.uia, self.executor.cursor.as_ref().filter(|_| cfg.animate_cursor)) => result,
                    };
                    let elapsed = begin.elapsed().as_millis() as u64;
                    match result {
                        Ok((fresh, end)) => {
                            last_action_report = format!("Recorded {label}. Latest moves: {}",
                                game.moves[game.moves.len().saturating_sub(6)..].join(" "));
                            self.traces.push_event(&run_id, TraceEvent::new(step, TraceEventKind::ToolResult,
                                "Checked computer board", &last_action_report).with_duration(elapsed));
                            last_snap = Some(fresh);
                            if let Some(won) = end {
                                final_success = won;
                                final_summary = if won {format!("Checkmate verified after {label}.")}
                                    else {"Game ended without a verified checkmate by our side.".into()};
                                if won && !pending.is_empty() {
                                    transition = Some(Change::Finished);
                                    continue;
                                }
                                self.traces.push_event(&run_id, TraceEvent::new(step,
                                    if won {TraceEventKind::RunCompleted} else {TraceEventKind::Error},
                                    "Computer game ended", &final_summary));
                                break;
                            }
                            continue;
                        }
                        Err(e) => {
                            final_summary = e.to_string();
                            self.traces.push_event(&run_id, TraceEvent::new(step, TraceEventKind::Error,
                                "Stopped computer game", &final_summary).with_duration(elapsed));
                            break;
                        }
                    }
                }
            } else {
                bot_game = None;
            }

            if !continuous_mode && progress.stalled(&input.text) {
                final_summary = "Stopped after three turns without progress. Check the active window or give a more specific instruction.".into();
                self.traces.push_event(&run_id, TraceEvent::new(step, TraceEventKind::Error,
                    "No progress", &final_summary));
                break;
            }
            // Skydive-style hybrid vision-DOM:
            // - After a visual creation/drawing batch (`needs_visual_verify`), auto-capture a crisp
            //   360p verification frame so the model inspects its own artwork for seams/gaps/defects
            //   (coding-agent Build -> Verify -> Polish loop).
            // - Otherwise, auto-attach a blazing-fast 240p GDI StretchBlt frame (~15ms, ~12KB!)
            //   directly into this turn when the app is sparse-UIA (<= 8 interactive nodes, e.g.
            //   Blender/Paint/games), a browser/native visual canvas (Excalidraw, Figma, Miro,
            //   Tldraw, Canva), or a Turn-1 spatial drawing/annotation request.
            let mut auto_shot_note = String::new();
            let mut paper = None;
            if pending_images.is_empty()
                && needs_visual_verify
                && verify_passes < MAX_VISUAL_VERIFY_PASSES
            {
                self.live_status.write().activity = Activity::Verifying;
                verify_passes += 1;
                needs_visual_verify = false;
                if let Some(ref c) = self.executor.cursor {
                    c.hide();
                }
                tokio::time::sleep(std::time::Duration::from_millis(120)).await;
                if let Some((img, note, detail)) =
                    capture_visual_verify_frame(verify_passes, MAX_VISUAL_VERIFY_PASSES)
                {
                    verification_frame = true;
                    auto_shot_note = format!("{}\n", note);
                    pending_images.push(img);
                    self.set_status_text(format!(
                        "Step {} · Visual verify ({}/{})",
                        step, verify_passes, MAX_VISUAL_VERIFY_PASSES
                    ));
                    self.traces.push_event(
                        &run_id,
                        TraceEvent::new(
                            step,
                            TraceEventKind::StatusUpdate,
                            format!("Visual Verify (360p · {}/{})", verify_passes, MAX_VISUAL_VERIFY_PASSES),
                            detail,
                        ),
                    );
                }
            }
            if pending_images.is_empty() {
                if let Some(ref snap) = last_snap {
                    let is_self = snap.window.process_name.eq_ignore_ascii_case("zdive.exe");
                    if !is_self && needs_canvas_vision(snap, &input.text, round) {
                        let is_paint_draw = snap.window.process_name.eq_ignore_ascii_case("mspaint.exe")
                            && drawing_request(&input.text);
                        let is_chess = is_chess_snap(snap);
                        let res = if is_paint_draw || is_chess {
                            zdive_cursor::ScreenResolution::P360
                        } else {
                            zdive_cursor::ScreenResolution::P240
                        };
                        // On Chess.com / Lichess, crop directly to the 8x8 square board so pieces
                        // are 2x sharper at half the JPEG size (~12KB 360x360) for lightning-fast moves!
                        let scope = if is_chess {
                            chess_board_rect(snap)
                                .map(|br| zdive_cursor::ScreenshotScope::Region {
                                    left: br.left,
                                    top: br.top,
                                    width: br.width(),
                                    height: br.height(),
                                })
                                .unwrap_or(zdive_cursor::ScreenshotScope::Window)
                        } else {
                            zdive_cursor::ScreenshotScope::Window
                        };
                        if let Ok(shot) = zdive_cursor::capture_screenshot(res, scope, &[]) {
                            if is_paint_draw {
                                paper = shot.blank_paper();
                            }
                            auto_shot_note = format!(
                                "[AUTO-VISION {} FRAME ({}x{}, {}KB)]: Screen origin=({},{}), original size={}x{}. Convert image pixel (ix,iy) to screen coords: x = {} + ix*{}/{}, y = {} + iy*{}/{}.\n",
                                res.label(),
                                shot.img_width,
                                shot.img_height,
                                (shot.size_bytes + 512) / 1024,
                                shot.orig_left,
                                shot.orig_top,
                                shot.orig_width,
                                shot.orig_height,
                                shot.orig_left,
                                shot.orig_width,
                                shot.img_width.max(1),
                                shot.orig_top,
                                shot.orig_height,
                                shot.img_height.max(1),
                            );
                            pending_images.push(ChatImage {
                                mime_type: shot.mime_type,
                                base64_data: shot.base64_data,
                            });
                        }
                    }
                }
            }

            if let Some([l,t,r,b]) = paper {
                auto_shot_note.push_str(&format!("Blank Paint canvas: SCREEN pixels x={l}..{r}, y={t}..{b}. Center artwork at ({},{}). Leave a margin on all sides.\n", (l+r)/2, (t+b)/2));
            }
            if let Some(ref snap) = last_snap {
                if snap.window.process_name.eq_ignore_ascii_case("mspaint.exe") {
                    if let Some(palette) = paint_palette_hint(snap) {
                        auto_shot_note.push_str(&palette);
                    }
                }
                if let Some(chess_hint) = chess_board_hint(snap) {
                    auto_shot_note.push_str(&chess_hint);
                }
                if let Some(blender_hint) = blender_workspace_hint(snap) {
                    auto_shot_note.push_str(&blender_hint);
                }
                if let Some(excal_hint) = excalidraw_canvas_hint(snap) {
                    auto_shot_note.push_str(&excal_hint);
                }
            }

            // Build compact prompt for this step
            let mut turn_prompt = String::with_capacity(2048);
            if let Some(packet) = handoff_packet.take() {
                turn_prompt.push_str(&packet);
                turn_prompt.push('\n');
            }
            if round == 1 {
                turn_prompt.push_str(&format!("USER GOAL: {}\n", input.text));
            } else {
                turn_prompt.push_str(&format!("GOAL: {}\n", input.text));
                if !last_action_report.is_empty() {
                    turn_prompt.push_str(&format!("LAST RESULT:\n{}\n", last_action_report));
                }
            }
            if pinned_hwnd.is_none() && (round == 1 || needs_session) {
                let mem_ctx = self.executor.memory.compact_prompt_context(1400);
                if !mem_ctx.is_empty() {
                    turn_prompt.push_str(&mem_ctx);
                }
            }
            if crate::local::location_query(&input.text).is_some() {
                turn_prompt.push_str("[LOCATE] Point out the requested file, control or text with annotate_screen. Use a visible UIA id, or inspect a screenshot and box the exact region if needed. Do not open or activate the target unless asked. If ambiguous, ask which one. Never claim to have highlighted an unseen target.\n");
            }
            if !pending.is_empty() {
                turn_prompt.push_str("[TASK STACK] Work only on the active goal. Earlier tasks are paused. Return done for this goal only and the runtime will resume them.\n");
            }
            if (round == 1 || needs_session) && switched_model.is_none() {
                // Promote any completed background pre-compaction even if rollover was triggered
                // by a task transition or cross-turn continuation!
                if needs_session {
                    if let Some(ready) = precompact_slot.write().take() {
                        compacted_memory = Some(ready);
                    }
                }
                let session_mem = format_session_memory_block(
                    compacted_memory.as_ref(),
                    &prior_history,
                    total_history_turns,
                    &recent_actions,
                    total_actions_count,
                    needs_session || continuous_mode,
                );
                if !session_mem.is_empty() {
                    turn_prompt.push_str(&session_mem);
                }
            }
            if let Some(prev) = continuation.filter(|prev| prev.success && input.extends(&prev.latest_input)) {
                turn_prompt.push_str(&format!(
                    "Already executed during this sentence: {}. Continue from the current screen without repeating it.\n",
                    prev.summary
                ));
            }
            if !input.is_final {
                turn_prompt.push_str("[LIVE PARTIAL SPEECH — USER IS STILL SPEAKING MID-SENTENCE]: Infer ONLY clear, unambiguous prerequisite actions (open named app/URL, click named button, or draw on an active canvas). CRITICAL: NEVER type the user's spoken filler, narration, or meta-speech (e.g. 'You know what...', 'this is what I'm talking about', 'bro') into any search bar or text box! NEVER launch random apps or Google-search incomplete fragments! On a canvas (Paint/Excalidraw/Blender), batch tool select + color + draw together. Do NOT call done until speech finishes.\n");
            }
            if continuous_mode {
                turn_prompt.push_str("[CONTINUOUS MODE — RUN FOREVER UNTIL USER SAYS STOP]: Do NOT call done! Keep the conversation/task going continuously. After sending a message or completing a turn, call wait({\"ms\":15000,\"until_change\":true}) so CV passively watches for the next reply/update (0 wasted turns, instant cancel when user says 'stop'), then respond again.\n");
            }
            let task_block = task_record.to_prompt_block();
            if !task_block.is_empty() {
                turn_prompt.push_str(&task_block);
            }
            if let Some(lens_block) = active_lens_prompt.take() {
                turn_prompt.push_str(&lens_block);
            }
            if !steer_notes.is_empty() {
                turn_prompt.push_str(&steer_notes.join("\n"));
                turn_prompt.push('\n');
            }
            if !recovery_note.is_empty() {
                if recovery_note.starts_with('[') {
                    turn_prompt.push_str(&recovery_note);
                    turn_prompt.push('\n');
                } else {
                    turn_prompt.push_str(&format!("[RECOVERY]: {}\n", recovery_note));
                }
                recovery_note.clear();
            }
            if !auto_shot_note.is_empty() {
                turn_prompt.push_str(&auto_shot_note);
            }
            if let Some(ref snap) = last_snap {
                turn_prompt.push_str("\nCURRENT SCREEN UIA DOM:\n");
                turn_prompt.push_str(&snap.to_compact_prompt(90));
            }
            turn_prompt.push_str("\nReply with ONE JSON object for the next action (or {\"done\":\"<verified summary>\"} only after the action actually succeeded):");

            let cli_cold_turn = !providers.is_cli_warm(&cfg.provider).await;
            let cli_boot_turn_label = cli_cold_turn
                .then(|| ProviderEngine::cli_startup_label(&cfg.provider))
                .flatten();
            {
                let mut st = self.live_status.write();
                // A canvas preview gives the planner context. Only a post-action check is verification.
                st.activity = if std::mem::take(&mut verification_frame) {
                    Activity::Verifying
                } else if cli_boot_turn_label.is_some() {
                    Activity::StartingCli
                } else {
                    Activity::Thinking
                };
                st.action_flash = None;
                st.thinking_text = if st.activity == Activity::Verifying {
                    "Checking the result against your request…".into()
                } else if let Some(lbl) = cli_boot_turn_label {
                    format!("First-time CLI startup · {lbl}")
                } else {
                    format!("Planning the next step with {model_label}…")
                };
                st.status_text = if let Some(lbl) = cli_boot_turn_label {
                    lbl.to_string()
                } else {
                    format!("Step {step} · {:?}", st.activity)
                };
            }

            let paint_plan = matches!(cfg.provider, zdive_core::ProviderKind::Codex)
                && last_snap.as_ref().is_some_and(|s| s.window.process_name.eq_ignore_ascii_case("mspaint.exe"))
                && drawing_request(&input.text);
            let reviewing_paint = paint_plan && verify_passes > 0 && !pending_images.is_empty();
            if reviewing_paint {
                turn_prompt = format!("Review only. Goal: {}\nExecuted: {}\n{}\nReturn one JSON object. Do not repeat the drawing.",
                    input.text, last_action_report, auto_shot_note.lines().next().unwrap_or(""));
            }
            // Honor the user's chosen reasoning effort directly (no silent Low -> Medium slowdown!).
            let turn_effort = cfg.reasoning_effort;
            let native_form = cfg.provider == zdive_core::ProviderKind::Antigravity
                && pending_images.is_empty() && last_snap.as_ref().is_some_and(|snap| {
                    let goal = input.text.to_ascii_lowercase();
                    !snap.nodes.iter().any(|n| n.role == "doc")
                        && snap.nodes.iter().any(|n| matches!(n.role.as_str(), "edit"|"chk"|"combo"))
                        && ["type ", "click ", "toggle ", "select "].iter().any(|v|goal.contains(v))
                        && !["open ", "launch ", "switch ", "draw ", "paste ", "file ", "search "]
                            .iter().any(|v|goal.contains(v))
                });
            let req = TurnRequest {
                system_prompt: if native_form { crate::prompt::CONTROLS }
                    else if reviewing_paint { crate::prompt::PAINT_REVIEW }
                    else if paint_plan { crate::prompt::PAINT_PLAN } else { SYSTEM_PROMPT }.to_string(),
                prompt: turn_prompt,
                images: std::mem::take(&mut pending_images),
                model: cfg.model.clone(),
                effort: turn_effort,
                new_session: needs_session,
            };

            needs_session = false;
            used_provider = true;
            provider_turns_in_session += 1;
            model_calls_count += 1;
            let turn_plan_rev = exec_gate.next_plan_revision();
            let stream_enabled = cfg.streaming_execution
                && ProviderEngine::capabilities(&cfg.provider).supports_streaming_actions;
            let (delta_tx, mut delta_rx) = mpsc::unbounded_channel::<TurnDelta>();
            let status_arc = Arc::clone(&self.live_status);
            let traces_stream = self.traces.clone();
            let run_id_stream = run_id.clone();
            let stream_started = started;
            let (stream_act_tx, mut stream_act_rx) = mpsc::unbounded_channel::<zdive_providers::StreamedAction>();
            let stream_watcher = tokio::spawn(async move {
                let mut json = String::new();
                let mut parser = StreamingActionParser::new();
                let mut first_out = false;
                let mut first_cmd = false;
                while let Some(d) = delta_rx.recv().await {
                    if status_arc.read().activity == Activity::StartingCli {
                        status_arc.write().activity = Activity::Thinking;
                    }
                    if let TurnDelta::Text(t) = d {
                        if !first_out && !t.trim().is_empty() {
                            first_out = true;
                            let ms = stream_started.elapsed().as_millis() as u64;
                            traces_stream.update_metrics(&run_id_stream, |m| {
                                m.first_output_ms.get_or_insert(ms);
                            });
                        }
                        if json.len() <= 4096 {
                            json.push_str(&t);
                            if let Some(plan) = public_plan(&json) {
                                status_arc.write().thinking_text = plan;
                            }
                        }
                        if stream_enabled && !parser.has_failed() {
                            for ev in parser.push_chunk(&t) {
                                match ev {
                                    StreamParseEvent::Thought(th) => {
                                        status_arc.write().thinking_text = th;
                                    }
                                    StreamParseEvent::Action(act) => {
                                        if !first_cmd {
                                            first_cmd = true;
                                            let ms = stream_started.elapsed().as_millis() as u64;
                                            traces_stream.update_metrics(&run_id_stream, |m| {
                                                m.first_valid_command_ms.get_or_insert(ms);
                                            });
                                        }
                                        let _ = stream_act_tx.send(act);
                                    }
                                    _ => {}
                                }
                            }
                        }
                    }
                }
            });

            // Race model turn against live user-steer interrupt, cancel, and validated streamed actions!
            let turn_started_final = input.is_final;
            let turn_started_words = input.word_count;
            let turn_is_verify = self.live_status.read().activity == Activity::Verifying;
            let turn_future = providers
                .send_turn(&cfg.provider, cfg.api(), &req, Some(delta_tx));
            tokio::pin!(turn_future);

            let mut interrupted_by_steer: Option<SteerEvent> = None;
            let mut restarted_for_steer = false;
            let mut dom_changed_mid_turn = false;
            let mut streamed_batch_reports: Vec<String> = Vec::new();
            let mut last_streamed_sig: Option<String> = None;
            let provider_started = Instant::now();
            let slow_turn = tokio::time::sleep(std::time::Duration::from_secs(6));
            tokio::pin!(slow_turn);
            let mut slow_shown = false;
            let turn_res = loop {
                if self.hub.is_cancelled() {
                    let cancel_t0 = Instant::now();
                    let _ = emergency_release_all_inputs();
                    exec_gate.on_cancel();
                    let bg_p = providers.clone();
                    let bg_k = cfg.provider.clone();
                    tokio::spawn(async move {
                        bg_p.cancel_inflight(&bg_k).await;
                    });
                    let ack_ms = cancel_t0.elapsed().as_millis() as u64;
                    self.traces.update_metrics(&run_id, |m| m.cancel_ack_ms = Some(ack_ms));
                    break None;
                }
                tokio::select! {
                    biased;
                    _ = self.hub.cancelled() => {
                        let cancel_t0 = Instant::now();
                        let _ = emergency_release_all_inputs();
                        exec_gate.on_cancel();
                        let bg_p = providers.clone();
                        let bg_k = cfg.provider.clone();
                        tokio::spawn(async move {
                            bg_p.cancel_inflight(&bg_k).await;
                        });
                        let ack_ms = cancel_t0.elapsed().as_millis() as u64;
                        self.traces.update_metrics(&run_id, |m| m.cancel_ack_ms = Some(ack_ms));
                        break None;
                    }
                    res = &mut turn_future => break Some(res),
                    Some(s_act) = stream_act_rx.recv(), if stream_enabled && pinned_hwnd.is_none() => {
                        if s_act.is_consequential
                            || !matches!(s_act.step.tool.as_str(), "open_url" | "open_app" | "switch_tab" | "list_apps")
                        {
                            continue;
                        }
                        // Deduplicate identical consecutive streamed actions (e.g. duplicate switch_tab!)
                        let s_sig = format!("{}:{}", s_act.step.tool, s_act.step.args);
                        if last_streamed_sig.as_deref() == Some(s_sig.as_str()) {
                            continue;
                        }
                        // Safe early streaming dispatch: executes validated complete
                        // safe navigation/discovery actions as tokens stream in, deduplicated by
                        // (run_id, plan_rev, seq) so the final full response NEVER replays them!
                        let skey = ActionKey {
                            run_id: run_id.clone(),
                            plan_revision: turn_plan_rev,
                            seq: s_act.seq,
                        };
                        let verdict = exec_gate.check_and_commit(&DispatchCheck {
                            key: skey,
                            action_cancel_generation: cancel_epoch,
                            current_cancel_generation: self.hub.cancel_epoch(),
                            action_dom_generation: exec_gate.dom_generation(),
                            provider_ready: true,
                            tool: &s_act.step.tool,
                            args: &s_act.step.args,
                            bound_window: None,
                            current_window: None,
                            consequential_authorized: false,
                        });
                        if verdict == GateVerdict::Allow {
                            last_streamed_sig = Some(s_sig);
                            streamed_actions_count += 1;
                            if !first_dispatch_recorded {
                                first_dispatch_recorded = true;
                                let d_ms = started.elapsed().as_millis() as u64;
                                self.traces.update_metrics(&run_id, |m| m.first_dispatch_ms = Some(d_ms));
                            }
                            self.traces.push_event(
                                &run_id,
                                TraceEvent::new(
                                    step,
                                    TraceEventKind::StreamAction,
                                    format!("Streamed #{} · {}", s_act.seq, s_act.step.tool),
                                    "",
                                )
                                .with_tool(&s_act.step.tool, s_act.step.args.clone()),
                            );
                            if let Ok(exec) = self
                                .executor
                                .execute_observed(
                                    &s_act.step.tool,
                                    &s_act.step.args,
                                    last_snap.as_ref(),
                                    &cfg,
                                    true,
                                    Some(self.hub.clone()),
                                )
                                .await
                            {
                                exec_total_ms += exec.duration_ms;
                                if !first_effect_recorded {
                                    first_effect_recorded = true;
                                    let e_ms = started.elapsed().as_millis() as u64;
                                    self.traces.update_metrics(&run_id, |m| m.first_effect_ms = Some(e_ms));
                                }
                                streamed_batch_reports.push(format!("- {}: {}", exec.tool, exec.output));
                                task_record.record_effect(step, &exec.tool, &exec.summary, VerificationState::Executed);
                                if let Some(s) = exec.new_snapshot {
                                    self.record_snapshot_visit(&s);
                                    exec_gate.note_dom_refreshed();
                                    last_snap = Some(s);
                                }
                            }
                        }
                    }
                    _ = &mut slow_turn, if !slow_shown => {
                        slow_shown = true;
                        let net = if cfg.network_health_monitoring {
                            providers.network_monitor().probe(false).await
                        } else {
                            providers.network_monitor().snapshot()
                        };
                        let slow_msg = diagnose_slow_turn(
                            provider_started.elapsed().as_millis() as u64,
                            &model_label,
                            &net,
                        );
                        let mut status = self.live_status.write();
                        status.network_badge = net.notch_badge();
                        status.network_prompt = net.user_prompt();
                        status.status_text = slow_msg.clone();
                        status.thinking_text = slow_msg;
                    }
                    ev_res = steer_rx.recv() => {
                        if self.hub.is_cancelled() {
                            let _ = tokio::time::timeout(
                                std::time::Duration::from_millis(800),
                                providers.cancel_inflight(&cfg.provider),
                            )
                            .await;
                            break None;
                        }
                        if let Ok(ev) = ev_res {
                            if ev.is_user_intent() {
                                let correction = is_explicit_correction(&ev.text);
                                let same_session = ev.session.is_some() && ev.session == input.session;
                                if let Some(change) = agenda::route(&input, &ev) {
                                    transition = Some(change);
                                    let _ = tokio::time::timeout(std::time::Duration::from_millis(800),
                                        providers.cancel_inflight(&cfg.provider)).await;
                                    break None;
                                }
                                self.apply_steer_event(&run_id, step, &ev, &mut input, &mut committed_prefix, &mut steer_notes);
                                interrupted_by_steer = Some(input.clone());
                                let obsolete_tiny_partial = !turn_started_final
                                    && turn_started_words <= 5
                                    && ev.is_final
                                    && input.word_count >= turn_started_words + 4;
                                // If the updated utterance now matches an instant <20ms local fast-path
                                // (e.g. "But can you open LinkedIn" / "Cool so can you go to chess.com")
                                // before Turn 1 has executed anything, preempt the slow LLM call immediately!
                                let preempt_for_local = last_action_report.is_empty()
                                    && pinned_hwnd.is_none()
                                    && crate::local::early_launch(&input, Some(&self.executor.apps)).is_some();
                                if correction || obsolete_tiny_partial || preempt_for_local || (!ev.extends(&input) && !same_session) {
                                    // Explicit reversal/correction, local fast-path preemption, or tiny <6w
                                    // partial superseded by full utterance: cancel obsolete turn immediately!
                                    let _ = tokio::time::timeout(
                                        std::time::Duration::from_millis(800),
                                        providers.cancel_inflight(&cfg.provider),
                                    )
                                    .await;
                                    restarted_for_steer = true;
                                    break None;
                                }
                                // Continuous speech or multi-clause follow-up in the same mic session:
                                // let the current plan finish and execute progressive steps immediately!
                                continue;
                            } else if ev.source == SteerSource::DomChange {
                                dom_changed_mid_turn = true;
                                self.traces.push_event(
                                    &run_id,
                                    TraceEvent::new(step, TraceEventKind::DomChangeSteer, "DOM Changed (mid-turn)", &ev.text),
                                );
                            }
                        }
                    }
                }
            };
            stream_watcher.abort();
            if transition.is_some() { continue; }

            if restarted_for_steer && !self.hub.is_cancelled() {
                if let Some(st_ev) = interrupted_by_steer.take() {
                    recovery_note = format!(
                        "User updated goal mid-flight to: \"{}\". Act immediately on this updated goal.",
                        st_ev.text
                    );
                }
                continue;
            }

            if self.hub.is_cancelled() {
                final_summary = "Cancelled by user.".into();
                self.traces.push_event(
                    &run_id,
                    TraceEvent::new(step, TraceEventKind::RunCancelled, "Run Cancelled", &final_summary),
                );
                break;
            }

            let resp = match turn_res {
                Some(Ok(mut r)) => {
                    r.elapsed_ms = provider_started.elapsed().as_millis() as u64;
                    if turn_is_verify {
                        verify_total_ms += r.elapsed_ms;
                    }
                    // Clear stale network warning once a real provider turn succeeds cleanly
                    {
                        let mut st = self.live_status.write();
                        st.network_badge = None;
                        st.network_prompt = None;
                    }
                    r
                }
                Some(Err(e)) => {
                    let error = format!("{e:#}");
                    let net = if cfg.network_health_monitoring {
                        providers.network_monitor().probe(true).await
                    } else {
                        providers.network_monitor().snapshot()
                    };
                    let (diag, msg) = diagnose_provider_error(
                        &error,
                        &model_label,
                        cfg.provider.display_name(),
                        &net,
                    );
                    if matches!(
                        diag,
                        FailureDiagnosis::QuotaExceeded
                            | FailureDiagnosis::AuthRequired
                            | FailureDiagnosis::InvalidModel
                    ) {
                        providers.invalidate_readiness(&cfg.provider);
                    }
                    // Only restart an untouched first turn. Re-enter planning to drain
                    // new speech and rebuild the request, never replay a committed tool.
                    if cfg.network_health_monitoring && retry_initial_turn(
                        &diag, offline_attempts, round, local_actions_count + streamed_actions_count,
                    ) {
                        offline_attempts += 1;
                        providers.invalidate_readiness(&cfg.provider);
                        model_ready = false;
                        self.retry_offline(offline_attempts, &run_id, step).await;
                        if pinned_hwnd.is_none() { last_snap = None; }
                        round -= 1;
                        continue 'planning;
                    }
                    provider_blocked = matches!(diag, FailureDiagnosis::QuotaExceeded);
                    {
                        let mut st = self.live_status.write();
                        st.network_badge = net.notch_badge();
                        st.network_prompt = net.user_prompt();
                    }
                    self.traces.push_event(
                        &run_id,
                        TraceEvent::new(step, TraceEventKind::Error, "Provider Error", &msg)
                            .with_duration(provider_started.elapsed().as_millis() as u64),
                    );
                    final_summary = msg;
                    break;
                }
                None => break,
            };

            if !resp.thoughts.trim().is_empty() {

                self.traces.push_event(
                    &run_id,
                    TraceEvent::new(
                        step,
                        TraceEventKind::ModelThought,
                        format!("Model Reasoning ({}ms)", resp.elapsed_ms),
                        resp.thoughts.trim(),
                    )
                    .with_duration(resp.elapsed_ms),
                );
            }

            let decision = match extract_decision(&resp.raw_text) {
                Ok(d) => {
                    model_ready = true;
                    providers.mark_ready(
                        &cfg.provider,
                        cfg.api(),
                        &cfg.model,
                        cfg.reasoning_effort,
                        resp.elapsed_ms,
                    );
                    parse_failures = 0;
                    d
                }
                Err(e) => {
                    // ACP can return a quota warning as a successful text completion.
                    if let Some(msg) = provider_limit(&resp.raw_text, cfg.provider.display_name()) {
                        provider_blocked = true;
                        providers.invalidate_readiness(&cfg.provider);
                        self.traces.push_event(&run_id, TraceEvent::new(
                            step, TraceEventKind::Error, "Provider limit", &msg,
                        ).with_duration(resp.elapsed_ms));
                        final_summary = msg;
                        break;
                    }
                    parse_failures += 1;
                    if parse_failures >= 2 {
                        final_summary = format!("{} returned two unreadable plans. Try again or switch models.", cfg.provider.display_name());
                        self.traces.push_event(&run_id, TraceEvent::new(
                            step, TraceEventKind::Error, "Invalid model response", &final_summary,
                        ).with_duration(resp.elapsed_ms));
                        break;
                    }
                    self.traces.push_event(
                        &run_id,
                        TraceEvent::new(
                            step,
                            TraceEventKind::Error,
                            "Parse Recovery",
                            format!("{e}\nRaw output:\n{}", resp.raw_text),
                        )
                        .with_duration(resp.elapsed_ms),
                    );
                    recovery_note =
                        "Your last response was not valid JSON. Reply ONLY with {\"tool\":\"...\",\"args\":{...}} or {\"done\":\"...\"}."
                            .into();
                    continue;
                }
            };

            // A CLI may mistake the absence of an in-process canvas for a missing
            // renderer. Recover once, without repeating any already executed action.
            if paint_plan && verify_passes == 0 && !reminded_renderer
                && matches!(&decision, AgentDecision::Done { summary, .. } if missing_draw_tool(summary)) {
                reminded_renderer = true;
                recovery_note = "Return JSON coordinates for the external Rust renderer. The renderer accepts draw_strokes directly. No local tool invocation is needed.".into();
                self.traces.push_event(&run_id, TraceEvent::new(step, TraceEventKind::StatusUpdate,
                    "Requesting drawing geometry", &recovery_note));
                continue;
            }
            match decision {
                AgentDecision::Done { thought, summary } => {
                    if let Some(th) = thought {
                        self.traces.push_event(
                            &run_id,
                            TraceEvent::new(step, TraceEventKind::ModelThought, "Plan Thought", th),
                        );
                    }
                    // Reject empty/ellipsis placeholder done responses (e.g. model echoing "...")
                    // so they NEVER pollute session history or skip requested actions!
                    if is_placeholder_done(&summary) {
                        self.traces.push_event(
                            &run_id,
                            TraceEvent::new(
                                step,
                                TraceEventKind::StatusUpdate,
                                "Rejected placeholder done",
                                format!("Raw: {}", resp.raw_text.chars().take(240).collect::<String>()),
                            ),
                        );
                        recovery_note = format!(
                            "Invalid placeholder summary '{}'. You MUST execute the remaining tool actions for goal \"{}\" (e.g. snippet, switch_tab, click, type_text) and only return a real verified summary once ALL parts of the goal are finished.",
                            summary.trim(),
                            input.text
                        );
                        continue;
                    }
                    // Reject premature "checkmate/won" claims on Chess.com/Lichess when the live
                    // DOM still shows an active game (no Rematch / Checkmate / Game Over popup)!
                    if !is_clarification_or_incomplete(&summary)
                        && last_snap
                            .as_ref()
                            .is_some_and(|s| should_reject_premature_chess_done(s, &input.text))
                    {
                        self.traces.push_event(
                            &run_id,
                            TraceEvent::new(
                                step,
                                TraceEventKind::StatusUpdate,
                                "Rejected premature chess done",
                                &summary,
                            ),
                        );
                        recovery_note = "[GAME NOT OVER]: The Chess game is STILL ACTIVE (no Rematch / Checkmate / Game Over popup in DOM yet)! Do NOT claim checkmate early — inspect the live board image & move list and play your next move IMMEDIATELY!".into();
                        continue;
                    }
                    // If a new user voice/text steer arrived during this turn, don't finish early!
                    if let Some(st_ev) = interrupted_by_steer.take() {
                        recovery_note = format!(
                            "User just added more instruction mid-flight: \"{}\". Continue fulfilling the updated goal.",
                            st_ev.text
                        );
                        continue;
                    }
                    // If the user is STILL mid-sentence (!is_final), wait briefly for the rest of
                    // their sentence before concluding so mid-sentence execution never cuts off!
                    if !input.is_final {
                        if let Ok(Ok(ev)) = tokio::time::timeout(
                            std::time::Duration::from_millis(900),
                            steer_rx.recv(),
                        )
                        .await
                        {
                            if ev.is_user_intent() {
                                if let Some(change) = agenda::route(&input, &ev) {
                                    transition = Some(change);
                                    continue 'planning;
                                }
                                self.apply_steer_event(
                                    &run_id,
                                    step,
                                    &ev,
                                    &mut input,
                                    &mut committed_prefix,
                                    &mut steer_notes,
                                );
                                recovery_note = format!(
                                    "User finished speaking: \"{}\". Continue fulfilling the full goal.",
                                    input.text
                                );
                                continue;
                            }
                        }
                    }
                    // In continuous "until I say stop" mode, keep monitoring passively instead of
                    // ending early (unless the model genuinely needs clarification from the user!).
                    if continuous_mode
                        && !self.hub.is_cancelled()
                        && !is_clarification_or_incomplete(&summary)
                    {
                        self.traces.push_event(
                            &run_id,
                            TraceEvent::new(
                                step,
                                TraceEventKind::StatusUpdate,
                                "Continuous mode active · watching for next reply",
                                &summary,
                            ),
                        );
                        {
                            let mut st = self.live_status.write();
                            st.publish_reply(&summary);
                            st.begin_tool("watch_dom", &serde_json::Value::Null);
                        }
                        let args = serde_json::json!({"ms": 15000, "until_change": true});
                        let watched = tokio::select! {
                            biased;
                            _ = self.hub.cancelled() => continue,
                            Some(ev) = next_user_intent(steer_rx) => {
                                transition = agenda::route(&input, &ev);
                                if transition.is_none() {
                                    self.apply_steer_event(&run_id, step, &ev, &mut input, &mut committed_prefix, &mut steer_notes);
                                }
                                continue;
                            }
                            result = self.executor.execute_observed("wait", &args, last_snap.as_ref(), &cfg,
                                true, Some(self.hub.clone())) => result,
                        };
                        if let Ok(exec) = watched {
                            last_action_report = exec.output;
                            if let Some(s) = exec.new_snapshot {
                                last_snap = Some(s);
                            }
                            if exec.aborted_by_user || self.hub.is_cancelled() {
                                final_summary = "Stopped by user.".into();
                                break;
                            }
                        }
                        recovery_note = "Continuous mode is still active until the user says stop. Check the latest messages/screen and continue replying or call wait({\"ms\":15000,\"until_change\":true}) if still waiting.".into();
                        continue;
                    }
                    if needs_visual_verify
                        && verify_passes < MAX_VISUAL_VERIFY_PASSES
                        && !self.hub.is_cancelled()
                        && !is_clarification_or_incomplete(&summary)
                    {
                        self.live_status.write().activity = Activity::Verifying;
                        verify_passes += 1;
                        needs_visual_verify = false;
                        if let Some(ref c) = self.executor.cursor {
                            c.hide();
                        }
                        tokio::time::sleep(std::time::Duration::from_millis(120)).await;
                        if let Some((img, note, detail)) =
                            capture_visual_verify_frame(verify_passes, MAX_VISUAL_VERIFY_PASSES)
                        {
                            pending_images.clear();
                            pending_images.push(img);
                            verification_frame = true;
                            recovery_note = note;
                            self.set_status_text(format!(
                                "Step {} · Visual verify ({}/{})",
                                step, verify_passes, MAX_VISUAL_VERIFY_PASSES
                            ));
                            self.traces.push_event(
                                &run_id,
                                TraceEvent::new(
                                    step,
                                    TraceEventKind::StatusUpdate,
                                    format!(
                                        "Visual Verify (360p · {}/{})",
                                        verify_passes, MAX_VISUAL_VERIFY_PASSES
                                    ),
                                    detail,
                                ),
                            );
                            continue;
                        }
                    }
                    final_success = !is_clarification_or_incomplete(&summary);
                    final_summary = summary;
                    if final_success && !pending.is_empty() {
                        transition = Some(Change::Finished);
                        continue;
                    }
                    self.traces.push_event(
                        &run_id,
                        TraceEvent::new(
                            step,
                            if final_success {
                                TraceEventKind::RunCompleted
                            } else {
                                TraceEventKind::StatusUpdate
                            },
                            if final_success { "Done" } else { "Needs Input" },
                            &final_summary,
                        )
                        .with_duration(started.elapsed().as_millis() as u64),
                    );
                    break;
                }

                AgentDecision::Steps { thought, steps } => {
                    if reviewing_paint {
                        let small_stroke_fix = steps.len() == 1
                            && steps[0].tool == "draw_strokes"
                            && crate::executor::parse_draw_strokes_args(&steps[0].args)
                                .is_ok_and(|lines| {
                                    lines.len() <= 5
                                        && lines.iter().map(Vec::len).sum::<usize>() <= 48
                                });
                        let fill_color_fix = !steps.is_empty()
                            && steps.len() <= 24
                            && steps
                                .iter()
                                .all(|s| matches!(s.tool.as_str(), "click" | "done"));
                        if (!small_stroke_fix && !fill_color_fix)
                            || verify_passes >= MAX_VISUAL_VERIFY_PASSES
                        {
                            final_summary = "Drawing made. Verification requested another redraw, so I stopped to preserve the canvas.".into();
                            self.traces.push_event(&run_id, TraceEvent::new(step, TraceEventKind::Error,
                                "Prevented repeated drawing", &final_summary));
                            break;
                        }
                    }
                    if let Some(th) = thought {
                        self.live_status.write().thinking_text = th.clone();
                        self.traces.push_event(
                            &run_id,
                            TraceEvent::new(step, TraceEventKind::ModelThought, "Plan Thought", th)
                                .with_duration(resp.elapsed_ms),
                        );
                    }

                    let mut batch_reports = streamed_batch_reports;
                    let mut aborted = false;

                    // Pre-resolve IDs against the snapshot this batch was planned on so mid-batch
                    // DOM insertions (like Calculator's Expression label) never cause ID shifts!
                    // Execute the ENTIRE planned step sequence through to completion without any
                    // arbitrary step cap (like a coding agent completing the full edit, then verifying once).
                    let pre_batch_snap = last_snap.clone();
                    let batch_steps = if pre_batch_snap.as_ref().and_then(excalidraw_canvas_hint).is_some()
                        && !steps.iter().any(|s| matches!(s.tool.as_str(),"switch_tab"|"open_url"|"focus_window"|"open_app")) {
                        crate::shapes::native(steps, &input.text)
                    } else {steps};
                    let batch_len = batch_steps.len();
                    // Don't transform outlines independently of subsequent bucket fills.
                    if batch_steps.iter().skip_while(|s| s.tool != "draw_strokes").skip(1)
                        .any(|s| matches!(s.tool.as_str(), "click" | "drag" | "draw_strokes")) {
                        paper = None;
                    }
                    let in_static_canvas = pre_batch_snap
                        .as_ref()
                        .is_some_and(|s| is_canvas_app_snap(s));
                    let in_chess_game = pre_batch_snap
                        .as_ref()
                        .is_some_and(is_chess_snap);
                    let batch_has_draw_strokes = batch_steps.iter().any(|s| s.tool == "draw_strokes");
                    let batch_needs_verify = !in_chess_game
                        && is_visual_creation_batch(&batch_steps, in_static_canvas, &input.text)
                        && verify_passes < MAX_VISUAL_VERIFY_PASSES;
                    let step_needs_observe: Vec<bool> = (0..batch_len)
                        .map(|i| {
                            if i + 1 == batch_len {
                                true
                            } else {
                                let next = &batch_steps[i + 1];
                                if next.tool == "done" && input.is_final {
                                    // Batch terminates immediately on the next step — never waste
                                    // 450–1950ms on a CV + UIA snapshot that gets discarded!
                                    return false;
                                }
                                let curr_is_plain_sleep = batch_steps[i].tool == "wait"
                                    && !crate::executor::has_semantic_dom_watch(&batch_steps[i].args)
                                    && !batch_steps[i]
                                        .args
                                        .get("until_change")
                                        .and_then(|v| v.as_bool())
                                        .unwrap_or(false);
                                let curr_navigates = !curr_is_plain_sleep
                                    && matches!(
                                        batch_steps[i].tool.as_str(),
                                        "open_url"
                                            | "switch_tab"
                                            | "open_app"
                                            | "open_path"
                                            | "window_control"
                                            | "focus_window"
                                            | "wait"
                                            | "watch_dom"
                                            | "inspect"
                                    );
                                // Inside Paint/Excalidraw/Figma/Blender, toolbar buttons stay fixed
                                // across clicks/draws — execute the entire drawing + fill batch in
                                // ONE fluid sweep and observe/verify ONCE at the end!
                                if in_static_canvas
                                    && !curr_navigates
                                    && !matches!(next.tool.as_str(), "screenshot" | "snippet")
                                {
                                    return false;
                                }
                                let next_needs_dom = next.args.get("id").is_some()
                                    || next.args.get("one_of").is_some()
                                    || next.args.get("name").is_some()
                                    || matches!(next.tool.as_str(), "screenshot" | "snippet");
                                next_needs_dom || curr_navigates
                            }
                        })
                        .collect();

                    // Pause background DOM event snapshots while tools execute so they NEVER queue
                    // ahead of `uia.invoke`/`uia.focus`/`snapshot_foreground` on Chromium's STA thread!
                    if let Some(ref flag) = self.dom_watch_flag {
                        flag.store(false, std::sync::atomic::Ordering::SeqCst);
                    }
                    // Do NOT wrap the whole batch in BatchCursorScope: each atomic click (<2ms),
                    // scroll (<0.1ms), and Blender hotkey (~25ms) saves & restores the user's
                    // physical cursor immediately so the user keeps full independent cursor control!
                    for (idx, mut planned) in batch_steps.into_iter().enumerate() {
                        // Never replay an action that already executed incrementally during streaming!
                        let step_seq = (idx + 1) as u64;
                        let step_key = ActionKey {
                            run_id: run_id.clone(),
                            plan_revision: turn_plan_rev,
                            seq: step_seq,
                        };
                        if exec_gate.already_executed(&step_key) {
                            continue;
                        }
                        if planned.tool != "done" {
                            let cur_win = last_snap.as_ref().map(|s| WindowBinding {
                                hwnd: s.window.hwnd,
                                process_name: s.window.process_name.clone(),
                                title: s.window.title.clone(),
                            });
                            let bound_win = task_record
                                .bound_target
                                .as_ref()
                                .filter(|t| t.valid)
                                .map(|t| t.to_window_binding());
                            let verdict = exec_gate.check_and_commit(&DispatchCheck {
                                key: step_key,
                                action_cancel_generation: cancel_epoch,
                                current_cancel_generation: self.hub.cancel_epoch(),
                                action_dom_generation: exec_gate.dom_generation(),
                                provider_ready: model_ready,
                                tool: &planned.tool,
                                args: &planned.args,
                                bound_window: bound_win.as_ref(),
                                current_window: cur_win.as_ref(),
                                consequential_authorized: task_record
                                    .draft
                                    .as_ref()
                                    .map_or(true, |d| !d.held_by_user),
                            });
                            match verdict {
                                GateVerdict::Allow => {}
                                GateVerdict::RejectStaleGeneration { .. } => {
                                    aborted = true;
                                    break;
                                }
                                GateVerdict::RejectDuplicate(_) => continue,
                                GateVerdict::HoldNavigationBarrier { reason }
                                | GateVerdict::HoldAuthorizationRequired { reason }
                                | GateVerdict::HoldUncertainDelivery { reason } => {
                                    recovery_note = reason;
                                    break;
                                }
                                GateVerdict::RejectWindowChanged { expected, actual } => {
                                    recovery_note = format!(
                                        "Active window changed from '{}' to '{}'; inspect current screen before acting.",
                                        expected, actual
                                    );
                                    break;
                                }
                                GateVerdict::HoldReadinessUnknown => {
                                    aborted = true;
                                    break;
                                }
                            }
                        }
                        let mut hard_redirect = false;
                        while let Ok(ev) = steer_rx.try_recv() {
                            if ev.is_user_intent() {
                                if is_explicit_correction(&ev.text) {
                                    hard_redirect = true;
                                }
                                if let Some(change) = agenda::route(&input, &ev) {
                                    transition = Some(change);
                                    continue 'planning;
                                }
                                self.apply_steer_event(&run_id, step, &ev, &mut input, &mut committed_prefix, &mut steer_notes);
                                interrupted_by_steer = Some(input.clone());
                            }
                        }
                        if hard_redirect {
                            break;
                        }
                        if interrupted_by_steer.is_some() || !input.is_final {
                            // Never type unstable half-heard ASR text mid-sentence into diagram boxes
                            // or compositors! Wait briefly for speech to finalize before typing labels.
                            if !input.is_final
                                && planned.tool == "type_text"
                                && last_snap.as_ref().is_some_and(is_canvas_app_snap)
                            {
                                if let Ok(Ok(ev)) = tokio::time::timeout(
                                    std::time::Duration::from_millis(450),
                                    steer_rx.recv(),
                                )
                                .await
                                {
                                    if ev.is_user_intent() {
                                        if let Some(change) = agenda::route(&input, &ev) {
                                            transition = Some(change);
                                            continue 'planning;
                                        }
                                        self.apply_steer_event(&run_id, step, &ev, &mut input, &mut committed_prefix, &mut steer_notes);
                                    }
                                }
                                recovery_note = format!(
                                    "Wait until speech finishes before typing canvas text labels so half-heard words aren't typed. Latest cumulative goal: \"{}\".",
                                    input.text
                                );
                                break;
                            }
                            if planned.tool == "done" {
                                recovery_note = format!(
                                    "The user is still speaking. Cumulative goal so far: \"{}\". Do NOT call done yet; act on the latest chunk or continue.",
                                    input.text
                                );
                                break;
                            }
                            if planned.tool == "wait" {
                                if let Ok(Ok(ev)) = tokio::time::timeout(
                                    std::time::Duration::from_millis(140),
                                    steer_rx.recv(),
                                )
                                .await
                                {
                                    if ev.is_user_intent() {
                                        if let Some(change) = agenda::route(&input, &ev) {
                                            transition = Some(change);
                                            continue 'planning;
                                        }
                                        self.apply_steer_event(&run_id, step, &ev, &mut input, &mut committed_prefix, &mut steer_notes);
                                    }
                                }
                                recovery_note = format!(
                                    "Do NOT use wait while the user is speaking! Act immediately on what they've said so far (focus/click/screenshot 144p/type completed clause): \"{}\"",
                                    input.text
                                );
                                break;
                            }
                        }
                        // If the DOM already changed mid-turn, convert ONLY a standalone (`idx == 0`)
                        // non-semantic `wait` into instant `inspect {}`. NEVER convert a chained
                        // post-action `wait` (`idx > 0`, e.g. `type_text -> wait_for`) or any
                        // semantic `wait_for`/`wait_gone`/`watch_*` trigger!
                        if should_convert_mid_turn_wait(dom_changed_mid_turn, idx, &planned) {
                            planned.tool = "inspect".into();
                            planned.args = serde_json::json!({});
                            dom_changed_mid_turn = false;
                        }
                        if self.hub.is_cancelled() {
                            aborted = true;
                            break;
                        }
                        if planned.tool == "done" {
                            if continuous_mode && !self.hub.is_cancelled() {
                                recovery_note = "Continuous mode is active until the user says stop — do NOT call done; call wait({\"ms\":15000,\"until_change\":true}) to watch for the next reply!".into();
                                break;
                            }
                            if last_snap
                                .as_ref()
                                .is_some_and(|s| should_reject_premature_chess_done(s, &input.text))
                            {
                                recovery_note = "[GAME NOT OVER]: The Chess game is STILL ACTIVE (no Rematch / Checkmate / Game Over popup in DOM yet)! Inspect the live board and play your next move IMMEDIATELY!".into();
                                break;
                            }
                            if needs_visual_verify
                                && verify_passes < MAX_VISUAL_VERIFY_PASSES
                                && !self.hub.is_cancelled()
                            {
                                self.live_status.write().activity = Activity::Verifying;
                                verify_passes += 1;
                                needs_visual_verify = false;
                                if let Some(ref c) = self.executor.cursor {
                                    c.hide();
                                }
                                tokio::time::sleep(std::time::Duration::from_millis(120)).await;
                                if let Some((img, note, detail)) = capture_visual_verify_frame(
                                    verify_passes,
                                    MAX_VISUAL_VERIFY_PASSES,
                                ) {
                                    pending_images.clear();
                                    pending_images.push(img);
                                    verification_frame = true;
                                    recovery_note = note;
                                    self.set_status_text(format!(
                                        "Step {} · Visual verify ({}/{})",
                                        step, verify_passes, MAX_VISUAL_VERIFY_PASSES
                                    ));
                                    self.traces.push_event(
                                        &run_id,
                                        TraceEvent::new(
                                            step,
                                            TraceEventKind::StatusUpdate,
                                            format!(
                                                "Visual Verify (360p · {}/{})",
                                                verify_passes, MAX_VISUAL_VERIFY_PASSES
                                            ),
                                            detail,
                                        ),
                                    );
                                    break;
                                }
                            }
                            final_summary = planned
                                .args
                                .get("summary")
                                .and_then(|v| v.as_str())
                                .unwrap_or("Completed.")
                                .to_string();
                            // If a canvas visual review admits an uncolored/unfinished part while we still
                            // have polish budget left, reject premature `done` and finish it cleanly!
                            let admits_unfinished = {
                                let low = final_summary.to_ascii_lowercase();
                                ["remains uncolored", "still uncolored", "uncolored", "not yet colored", "still unfilled", "half finished", "still missing"]
                                    .iter()
                                    .any(|p| low.contains(p))
                            };
                            if admits_unfinished
                                && last_snap.as_ref().is_some_and(is_canvas_app_snap)
                                && verify_passes < MAX_VISUAL_VERIFY_PASSES
                                && !self.hub.is_cancelled()
                            {
                                recovery_note = format!(
                                    "You reported an unfinished part ('{}'). Finish coloring/fixing that remaining part in ONE clean batch now before calling done!",
                                    final_summary
                                );
                                break;
                            }
                            final_success = !is_clarification_or_incomplete(&final_summary);
                            if final_success && !pending.is_empty() && !is_placeholder_done(&final_summary) {
                                transition = Some(Change::Finished);
                                continue 'planning;
                            }
                            self.traces.push_event(
                                &run_id,
                                TraceEvent::new(step, TraceEventKind::RunCompleted, if final_success { "Done" } else { "Needs Input" }, &final_summary),
                            );
                            aborted = true;
                            break;
                        }

                        // If this is step 2+ of a batch and references an ID from pre_batch_snap,
                        // enrich with its exact element name so re-lookup survives DOM shifts!
                        if idx > 0 {
                            if let (Some(pre), Some(obj)) = (&pre_batch_snap, planned.args.as_object_mut()) {
                                if !obj.contains_key("name") {
                                    if let Some(id_str) = obj.get("id").and_then(|v| v.as_str()).map(|s| s.to_string()) {
                                        if let Some(orig) = pre.find_node(Some(&id_str), None) {
                                            if !orig.name.is_empty() {
                                                obj.insert("name".into(), serde_json::Value::String(orig.name.clone()));
                                                obj.remove("id");
                                            }
                                        }
                                    }
                                }
                            }
                        }

                        // A watch may resolve to different buttons on the final round.
                        // Bind only after the watch, never to an ID from before submission.
                        if planned.tool == "click" {
                            if let Some(names) = planned.args.get("one_of").and_then(|v| v.as_str()) {
                                let target = last_snap.as_ref().filter(|snap| {
                                    pre_batch_snap.as_ref().is_some_and(|pre| pre.window.hwnd == snap.window.hwnd)
                                }).and_then(|snap| crate::executor::enabled_button(snap, names));
                                let Some(node) = target else {
                                    batch_reports.push(format!("No unique enabled button for {names}. Inspect the current UI."));
                                    break;
                                };
                                planned.args = serde_json::json!({"id":node.id, "name":node.name});
                            }
                        }

                        if planned.tool == "draw_strokes" {
                            if let Some(bounds) = paper {
                                crate::executor::fit_paper(&mut planned.args, bounds);
                            }
                        }
                        // Loop guard check (allow repeated passive `wait`/`watch_dom` monitors in continuous mode)
                        let is_passive_watch = continuous_mode
                            && matches!(planned.tool.as_str(), "wait" | "watch_dom")
                            && (planned.args.get("until_change").and_then(|v| v.as_bool()).unwrap_or(false)
                                || planned.args.get("watch_text").is_some()
                                || planned.args.get("wait_for").is_some()
                                || planned.args.get("wait_gone").is_some()
                                || planned.args.get("watch_id").is_some()
                                || planned.args.get("watch_name").is_some());
                        let sig = format!("{}:{}", planned.tool, planned.args);
                        if sig == last_tool_sig && !is_passive_watch {
                            repeat_count += 1;
                            if repeat_count >= 2 {
                                recovery_note = format!(
                                    "Repeated '{}' with no progress. Try a different element, hotkey, coordinate click, or screenshot(resolution=\"480p\").",
                                    planned.tool
                                );
                            }
                        } else if !is_passive_watch {
                            last_tool_sig = sig;
                            repeat_count = 0;
                        }

                        self.set_status_text(format!("Step {} · {}", step, planned.tool));
                        {
                            let mut st = self.live_status.write();
                            st.begin_tool(&planned.tool, &planned.args);
                        }
                        self.traces.push_event(
                            &run_id,
                            TraceEvent::new(
                                step,
                                TraceEventKind::ToolCall,
                                format!("Tool: {}", planned.tool),
                                "",
                            )
                            .with_tool(&planned.tool, planned.args.clone()),
                        );

                        // Pinned test actions must not follow a foreground switch, including
                        // one that happened while the provider was still planning.
                        if let Some(hwnd) = pinned_hwnd {
                            if zdive_cursor::foreground_window_rect().map(|w|w.0) != Some(hwnd) {
                                let _ = self.executor.focus_hwnd(hwnd);
                                if zdive_cursor::foreground_window_rect().map(|w|w.0) != Some(hwnd) {
                                    final_summary = "Sandbox lost focus. Stopped before sending input.".into();
                                    aborted = true;
                                    break;
                                }
                            }
                        }
                        let observe_after = step_needs_observe[idx];
                        let is_watch_tool = matches!(planned.tool.as_str(), "wait" | "watch_dom");
                        let exec_res = {
                            let exec_fut = self.executor.execute_observed(
                                &planned.tool,
                                &planned.args,
                                last_snap.as_ref(),
                                &cfg,
                                observe_after,
                                Some(self.hub.clone()),
                            );
                            tokio::pin!(exec_fut);
                            loop {
                                tokio::select! {
                                    biased;
                                    _ = self.hub.cancelled() => {
                                        let cancel_t0 = Instant::now();
                                        let _ = emergency_release_all_inputs();
                                        exec_gate.on_cancel();
                                        let ack_ms = cancel_t0.elapsed().as_millis() as u64;
                                        self.traces.update_metrics(&run_id, |m| m.cancel_ack_ms = Some(ack_ms));
                                        aborted = true;
                                        final_summary = "Cancelled by user.".into();
                                        break None;
                                    }
                                    Some(ev) = next_user_intent(steer_rx) => {
                                        if is_watch_tool {
                                            transition = agenda::route(&input, &ev);
                                            if transition.is_none() {
                                                self.apply_steer_event(&run_id, step, &ev, &mut input, &mut committed_prefix, &mut steer_notes);
                                                if let Some(ref flag) = self.dom_watch_flag {
                                                    flag.store(cfg.dom_event_steering, std::sync::atomic::Ordering::SeqCst);
                                                }
                                            }
                                            continue 'planning;
                                        }
                                        if let Some(change) = agenda::route(&input, &ev) {
                                            let _ = emergency_release_all_inputs();
                                            transition = Some(change);
                                            continue 'planning;
                                        }
                                        if is_explicit_correction(&ev.text) {
                                            let _ = emergency_release_all_inputs();
                                            self.apply_steer_event(&run_id, step, &ev, &mut input, &mut committed_prefix, &mut steer_notes);
                                            recovery_note = format!(
                                                "User redirected mid-action to: \"{}\". Act immediately on this updated goal.",
                                                input.text
                                            );
                                            continue 'planning;
                                        }
                                        // Additive mid-sentence continuation while an action runs: record it
                                        // without dropping the in-flight tool, then stop after this step if needed.
                                        self.apply_steer_event(&run_id, step, &ev, &mut input, &mut committed_prefix, &mut steer_notes);
                                        interrupted_by_steer = Some(input.clone());
                                    }
                                    r = &mut exec_fut => break Some(r),
                                }
                            }
                        };
                        let Some(exec_res) = exec_res else {
                            break;
                        };
                        match exec_res {
                            Ok(exec) => {
                                exec_total_ms += exec.duration_ms;
                                if !first_dispatch_recorded {
                                    first_dispatch_recorded = true;
                                    let d_ms = started.elapsed().as_millis() as u64;
                                    self.traces.update_metrics(&run_id, |m| m.first_dispatch_ms = Some(d_ms));
                                }
                                if !first_effect_recorded {
                                    first_effect_recorded = true;
                                    let e_ms = started.elapsed().as_millis() as u64;
                                    self.traces.update_metrics(&run_id, |m| m.first_effect_ms = Some(e_ms));
                                }
                                task_record.record_effect(
                                    step,
                                    &exec.tool,
                                    &exec.summary,
                                    VerificationState::Executed,
                                );
                                // Track exact canvas shape geometry & labels across turns (100% general
                                // across Excalidraw, Figma, Paint, Slides, Miro, etc.)!
                                if last_snap.as_ref().is_some_and(is_canvas_app_snap) {
                                    match exec.tool.as_str() {
                                        "click" => {
                                            if let Some(n) = planned.args.get("name").and_then(|v| v.as_str()) {
                                                let nl = n.to_ascii_lowercase();
                                                if matches!(
                                                    nl.as_str(),
                                                    "rectangle" | "diamond" | "ellipse" | "oval" | "circle"
                                                        | "arrow" | "line" | "draw" | "text" | "sticky note"
                                                ) {
                                                    active_canvas_tool = n.to_string();
                                                }
                                            }
                                            if let (Some(x), Some(y)) = (
                                                planned.args.get("x").and_then(|v| v.as_i64()),
                                                planned.args.get("y").and_then(|v| v.as_i64()),
                                            ) {
                                                last_canvas_click_xy = Some((x as i32, y as i32));
                                            }
                                        }
                                        "drag" => {
                                            if let (Some(fx), Some(fy), Some(tx), Some(ty)) = (
                                                planned.args.get("from_x").and_then(|v| v.as_i64()),
                                                planned.args.get("from_y").and_then(|v| v.as_i64()),
                                                planned.args.get("to_x").and_then(|v| v.as_i64()),
                                                planned.args.get("to_y").and_then(|v| v.as_i64()),
                                            ) {
                                                task_record.record_canvas_drag(
                                                    &active_canvas_tool,
                                                    fx as i32,
                                                    fy as i32,
                                                    tx as i32,
                                                    ty as i32,
                                                );
                                            }
                                        }
                                        "type_text" => {
                                            if let Some(txt) = planned.args.get("text").and_then(|v| v.as_str()) {
                                                task_record.attach_canvas_label(last_canvas_click_xy, txt);
                                            }
                                        }
                                        "hotkey" => {
                                            let k = planned
                                                .args
                                                .get("keys")
                                                .and_then(|v| v.as_str())
                                                .unwrap_or("")
                                                .to_ascii_lowercase();
                                            if k == "ctrl+a" {
                                                last_hotkey_was_select_all = true;
                                            } else if matches!(k.as_str(), "delete" | "backspace")
                                                && last_hotkey_was_select_all
                                            {
                                                task_record.clear_canvas_shapes();
                                                last_hotkey_was_select_all = false;
                                            } else {
                                                last_hotkey_was_select_all = false;
                                            }
                                        }
                                        _ => {}
                                    }
                                }
                                if let Some(ref img) = exec.attached_image {
                                    screenshot_bytes_total += img.base64_data.len() as u64;
                                }
                                if let Some(ref snap) = exec.new_snapshot {
                                    exec_gate.note_dom_refreshed();
                                    self.verifier.note_scene_mutated(snap.window.hwnd, exec.duration_ms);
                                }
                                if !observe_after {
                                    // Brief 30ms inter-step settle so Chromium/Docs processes focus or hotkeys
                                    // without paying 300-450ms for an unused intermediate UIA DOM scan.
                                    tokio::time::sleep(std::time::Duration::from_millis(30)).await;
                                }
                                {
                                    let mut st = self.live_status.write();
                                    let entry = format!("{} ({}ms)", exec.summary, exec.duration_ms);
                                    st.status_text = exec.summary.clone();
                                    st.tool_text = entry.clone();
                                    st.tool_history.push(entry);
                                    if st.tool_history.len() > 10 {
                                        st.tool_history.remove(0);
                                    }
                                }
                                self.traces.push_event(
                                    &run_id,
                                    TraceEvent::new(
                                        step,
                                        TraceEventKind::ToolResult,
                                        format!("{} ({}ms)", exec.summary, exec.duration_ms),
                                        &exec.output,
                                    )
                                    .with_duration(exec.duration_ms),
                                );
                                let changed = exec.new_snapshot.as_ref().zip(last_snap.as_ref())
                                    .is_some_and(|(new, old)| new.diff_from(old).is_some());
                                progress.observe(&planned, changed);
                                batch_reports.push(format!("- {}: {}", exec.tool, exec.output));
                                recent_actions.push(format!("{}: {}", exec.summary, exec.output.chars().take(120).collect::<String>()));
                                total_actions_count += 1;
                                if recent_actions.len() > 10 {
                                    recent_actions.remove(0);
                                }

                                if let Some(img) = exec.attached_image {
                                    pending_images.push(img);
                                    if needs_visual_verify
                                        && matches!(planned.tool.as_str(), "screenshot" | "snippet")
                                    {
                                        needs_visual_verify = false;
                                        verification_frame = true;
                                        self.live_status.write().activity = Activity::Verifying;
                                        verify_passes += 1;
                                        if recovery_note.is_empty() {
                                            recovery_note = format!(
                                                "[VISUAL VERIFY CHECKPOINT (PASS {}/{})]: Closely inspect the screenshot you just captured for unfilled gaps, seams, asymmetry, or missing details. Fix ALL visible defects in ONE polish batch now, or reply with {{\"done\":\"<verified summary>\"}} only if it visually looks clean and complete!",
                                                verify_passes, MAX_VISUAL_VERIFY_PASSES
                                            );
                                        }
                                    }
                                } else if batch_needs_verify
                                    && (!batch_has_draw_strokes
                                        || matches!(planned.tool.as_str(), "draw_strokes" | "drag"))
                                    && !matches!(
                                        planned.tool.as_str(),
                                        "screenshot"
                                            | "snippet"
                                            | "inspect"
                                            | "wait"
                                            | "memory_save"
                                            | "memory_read"
                                            | "memory_search"
                                    )
                                {
                                    needs_visual_verify = true;
                                }
                                let observed = match (pinned_hwnd, exec.new_snapshot) {
                                    (Some(hwnd), Some(ref snap)) if snap.window.hwnd != hwnd => {
                                        match self.executor.uia.snapshot_window(hwnd, 90).await {
                                            Ok(pinned) => Some(pinned),
                                            Err(_) => {
                                                final_summary = "Sandbox window no longer available.".into();
                                                aborted = true;
                                                break;
                                            }
                                        }
                                    }
                                    (_, fresh) => fresh,
                                };
                                if let Some(new_snap) = observed {
                                    self.record_snapshot_visit(&new_snap);
                                    if idx + 1 == batch_len {
                                        if let Some(ref prev) = last_snap {
                                            if let Some(diff) = new_snap.diff_from(prev) {
                                                self.traces.push_event(
                                                    &run_id,
                                                    TraceEvent::new(
                                                        step,
                                                        TraceEventKind::DomSnapshot,
                                                        format!("Post-action DOM Diff ({} nodes)", new_snap.nodes.len()),
                                                        diff,
                                                    )
                                                    .with_duration(new_snap.captured_ms),
                                                );
                                            }
                                        }
                                    }
                                    last_snap = Some(new_snap);
                                }
                                if exec.aborted_by_user {
                                    aborted = true;
                                    final_summary = "Paused/cancelled by user override.".into();
                                    break;
                                }
                            }
                            Err(err) => {
                                self.live_status.write().action_flash = None;
                                let emsg = format!("Error in {}: {err:#}", planned.tool);
                                self.traces.push_event(
                                    &run_id,
                                    TraceEvent::new(step, TraceEventKind::Error, "Tool Error", &emsg),
                                );
                                batch_reports.push(format!("- {} ERROR: {err:#}", planned.tool));
                                if verify_passes > 0 && last_snap.as_ref().is_some_and(is_canvas_app_snap) {
                                    // Don't burn a visual verification pass on a coordinate/tool error —
                                    // retry the polish fix cleanly!
                                    needs_visual_verify = true;
                                    verify_passes = verify_passes.saturating_sub(1);
                                }
                                break;
                            }
                        }
                    }

                    if let Some(ref flag) = self.dom_watch_flag {
                        flag.store(cfg.dom_event_steering, std::sync::atomic::Ordering::SeqCst);
                    }
                    if !batch_reports.is_empty() {
                        last_action_report = batch_reports.join("\n");
                    }
                    if aborted {
                        break;
                    }
                }
            }
        }

        if self.hub.is_cancelled() && final_summary.is_empty() {
            final_summary = "Cancelled by user.".into();
        }
        if final_summary.is_empty() {
            final_summary = format!("Reached max steps ({}).", cfg.max_steps);
        }

        // The action cue fades independently, even for tasks shorter than one frame.
        if let Some(ref flag) = self.dom_watch_flag {
            flag.store(false, std::sync::atomic::Ordering::SeqCst);
        }

        let total_ms = started.elapsed().as_millis() as u64;
        if final_success && verification_state == VerificationState::Executed {
            verification_state = VerificationState::Verified;
        }
        let gstats = exec_gate.stats();
        self.traces.update_metrics(&run_id, |m| {
            m.execution_ms = Some(exec_total_ms);
            if verify_total_ms > 0 {
                m.verification_ms = Some(verify_total_ms);
            }
            m.model_calls += model_calls_count;
            m.local_actions += local_actions_count;
            m.streamed_actions += streamed_actions_count;
            m.screenshot_bytes += screenshot_bytes_total;
            m.stale_rejected += gstats.stale_rejected;
            m.duplicate_rejected += gstats.duplicate_rejected;
            m.started_before_speech_end |= started_before_speech_end;
            m.verification_state = verification_state;
        });
        self.traces.finish_run(&run_id, final_success, &final_summary);
        {
            let mut st = self.live_status.write();
            st.running = false;
            st.offline_retry = None;
            st.activity = Activity::Idle;
            if !final_success { st.action_flash = None; }
            st.publish_reply(&final_summary);
            st.status_text = if final_success {
                format!("Done ({}ms): {}", total_ms, final_summary)
            } else {
                final_summary.clone()
            };
        }

        // Persist a compact turn record to session-log.md for 1M+ token recall via memory_search!
        if !input.text.trim().is_empty() && !final_summary.trim().is_empty() && !self.hub.is_cancelled() {
            self.executor.memory.append_session_turn(&input.text, &final_summary);
        }

        // Publish only after both status and total duration are committed, so a
        // local task shorter than a UI frame cannot leave the UI showing Running.
        self.traces.push_event(&run_id, TraceEvent::new(offset + steps_taken,
            TraceEventKind::StatusUpdate, "Ready", "").with_duration(total_ms));

        if provider_blocked {
            used_provider = false;
        }
        if used_provider {
            // Pre-warm the NEXT standby ACP session in the background so the next command has 0ms setup!
            let bg_providers = providers.clone();
            let bg_provider = cfg.provider.clone();
            let bg_model = cfg.model.clone();
            let bg_effort = cfg.reasoning_effort;
            tokio::spawn(async move {
                let _ = bg_providers
                    .warm_up_session(bg_provider, &bg_model, bg_effort, SYSTEM_PROMPT)
                    .await;
            });
        }

        // Promote any background pre-compaction that completed before the run ended so the NEXT
        // utterance in this continuous session inherits it immediately!
        if let Some(ready) = precompact_slot.write().take() {
            compacted_memory = Some(ready);
        }

        let mut history = prior_history;
        if !input.text.trim().is_empty()
            && !final_summary.trim().is_empty()
            && !is_placeholder_done(&final_summary)
        {
            history.push(SessionTurn {
                goal: input.text.clone(),
                summary: final_summary.clone(),
            });
            total_history_turns += 1;
            if history.len() > 14 {
                let drop_n = history.len() - 14;
                history.drain(0..drop_n);
            }
        }

        Ok(AgentRunOutcome {
            latest_input: input,
            run_id,
            used_provider,
            provider_turns_in_session,
            model_signature,
            model_label,
            history,
            total_history_turns,
            compacted: compacted_memory,
            recent_actions,
            success: final_success,
            summary: final_summary,
            steps_taken,
            cancel_epoch,
            pending_tasks: if self.hub.is_cancelled() { Vec::new() } else { pending },
            task_record: if self.hub.is_cancelled() { None } else { Some(task_record) },
            total_ms,
        })
    }

    fn record_snapshot_visit(&self, snap: &UiSnapshot) {
        if zdive_uia::is_self_window(&snap.window) || snap.window.title.trim().is_empty() {
            return;
        }
        let doc_url = snap
            .nodes
            .iter()
            .find(|n| n.role == "doc")
            .and_then(|n| n.value.as_deref())
            .filter(|v| v.contains("://"));
        let active_tab = snap
            .browser_tabs
            .iter()
            .find(|t| t.is_selected)
            .map(|t| t.title.as_str())
            .unwrap_or("");
        self.executor.memory.record_visit(
            doc_url,
            active_tab,
            &snap.window.title,
            &snap.window.process_name,
        );
        if let Some(ref sync) = self.context_sync {
            let mut labels = Vec::with_capacity(48);
            for w in snap.open_windows.iter().take(10) {
                if !w.title.trim().is_empty() {
                    labels.push(w.title.clone());
                }
                let proc_clean = w
                    .process_name
                    .strip_suffix(".exe")
                    .or_else(|| w.process_name.strip_suffix(".EXE"))
                    .unwrap_or(&w.process_name);
                if !proc_clean.is_empty() {
                    labels.push(proc_clean.to_string());
                }
            }
            for t in snap.browser_tabs.iter().take(12) {
                if !t.title.trim().is_empty() {
                    labels.push(t.title.clone());
                }
            }
            for n in snap.nodes.iter().take(24) {
                if !n.name.trim().is_empty() {
                    labels.push(n.name.clone());
                }
            }
            sync(&snap.window.title, labels);
        }
    }

    fn apply_steer_event(
        &self,
        run_id: &str,
        step: usize,
        ev: &SteerEvent,
        input: &mut SteerEvent,
        committed_prefix: &mut String,
        notes: &mut Vec<String>,
    ) {
        match ev.source {
            SteerSource::VoicePartial
            | SteerSource::VoiceFinal
            | SteerSource::TextPartial
            | SteerSource::TextFinal => {
                apply_cumulative_voice_update(input, committed_prefix, ev);
                self.traces.update_goal(run_id, &input.text);
                self.live_status.write().goal = input.text.clone();
                let label = if ev.is_final {
                    "Final Utterance Steer"
                } else {
                    "Live 3-Word Steer"
                };
                self.traces.push_event(
                    run_id,
                    TraceEvent::new(
                        step,
                        TraceEventKind::WordSteer,
                        format!("{} ({} words)", label, input.word_count),
                        format!(
                            "Full: \"{}\"{}",
                            input.text,
                            ev.delta
                                .as_deref()
                                .map(|d| format!(" | New: \"{}\"", d))
                                .unwrap_or_default()
                        ),
                    ),
                );
                notes.push(format!("[LIVE USER STEER]: Full cumulative goal is now: \"{}\"", input.text));
            }
            SteerSource::DomChange => {
                self.traces.push_event(
                    run_id,
                    TraceEvent::new(step, TraceEventKind::DomChangeSteer, "Live UIA DOM Change", &ev.text),
                );
                notes.push(format!("[DOM CHANGED]:\n{}", ev.text));
            }
            SteerSource::SystemRecovery => {
                notes.push(format!("[SYSTEM]: {}", ev.text));
            }
        }
    }
}

async fn next_user_intent(rx: &mut tokio::sync::broadcast::Receiver<SteerEvent>) -> Option<SteerEvent> {
    loop {
        match rx.recv().await {
            Ok(ev) if ev.is_user_intent() => return Some(ev),
            Err(tokio::sync::broadcast::error::RecvError::Closed) => return None,
            _ => {}
        }
    }
}

fn apply_cumulative_voice_update(
    input: &mut SteerEvent,
    committed_prefix: &mut String,
    ev: &SteerEvent,
) {
    let same_session = ev.session.is_some() && ev.session == input.session;
    let same_utterance = same_session && ev.utterance.is_some() && ev.utterance == input.utterance;
    if is_explicit_correction(&ev.text) {
        committed_prefix.clear();
        *input = ev.clone();
        return;
    }
    if same_utterance {
        let merged = merge_voice_clauses(committed_prefix, &ev.text);
        let wc = merged.split_whitespace().count();
        let mut next = ev.clone();
        next.text = merged;
        next.word_count = wc;
        *input = next;
    } else if ev.extends(input) {
        committed_prefix.clear();
        *input = ev.clone();
    } else {
        // New refinement (possibly typed after speaking): freeze earlier clauses in `committed_prefix`
        // so subsequent partials of this new utterance NEVER overwrite clause #1!
        *committed_prefix = input.text.clone();
        let merged = merge_voice_clauses(committed_prefix, &ev.text);
        let wc = merged.split_whitespace().count();
        let mut next = ev.clone();
        next.text = merged;
        next.word_count = wc;
        *input = next;
    }
}

fn is_explicit_correction(text: &str) -> bool {
    let lower = text.trim().to_ascii_lowercase();
    [
        "actually ",
        "instead ",
        "never mind",
        "nevermind",
        "scratch that",
        "forget that",
        "wait no",
        "no, ",
        "no ",
    ]
    .iter()
    .any(|p| lower.starts_with(p))
}

fn merge_voice_clauses(existing: &str, addition: &str) -> String {
    let a = existing.trim();
    let b = addition.trim();
    if a.is_empty() {
        return b.to_string();
    }
    if b.is_empty() {
        return a.to_string();
    }
    let a_low = a.to_ascii_lowercase();
    let b_low = b.to_ascii_lowercase();
    if a_low.ends_with(&b_low) {
        return a.to_string();
    }
    if b_low.starts_with(&a_low) {
        return b.to_string();
    }
    if agenda::unfinished_request(a) {
        return format!("{} {}", a.trim_end_matches(['.', '!', '?', ',']), b);
    }
    if a.ends_with(['.', '!', '?']) {
        format!("{} {}", a, b)
    } else {
        format!("{}. {}", a, b)
    }
}

fn is_continuous_until_stop_goal(goal: &str) -> bool {
    let g = goal.to_ascii_lowercase();
    [
        "until i say stop",
        "until i stop",
        "until stopped",
        "until i tell you to stop",
        "hold a convo",
        "hold a conversation",
        "keep a convo",
        "keep a conversation",
        "keep chatting",
        "keep talking to",
        "keep texting",
        "keep replying",
        "keep playing",
        "keep diving",
        "endless mode",
        "forever until",
        "nonstop until",
        "don't stop until",
        "dont stop until",
        "keep going until",
        "monitor until",
    ]
    .iter()
    .any(|p| g.contains(p))
}

fn is_visual_creation_step(tool: &str, in_canvas_app: bool) -> bool {
    tool == "draw_strokes" || (in_canvas_app && tool == "drag")
}

fn is_visual_creation_batch(
    steps: &[PlannedStep],
    in_canvas_app: bool,
    goal: &str,
) -> bool {
    if steps.iter().any(|s| s.tool == "draw_strokes") {
        return true;
    }
    if !in_canvas_app {
        return false;
    }
    let g = goal.to_ascii_lowercase();
    // Side-by-side pasting / comparing screenshots isn't freehand drawing — don't interrupt mid-paste!
    if (g.contains("paste") || g.contains("screenshot") || g.contains("side by side"))
        && !steps.iter().any(|s| s.tool == "draw_strokes")
    {
        return false;
    }
    if steps.iter().any(|s| is_visual_creation_step(&s.tool, in_canvas_app)) {
        return true;
    }
    let creation_goal = [
        "draw", "paint", "sketch", "color", "colour", "fill", "design", "illustrat",
        "diagram", "model", "sculpt", "build", "make a ", "create a ", "add a ",
        "3d ", "house", "scene", "mesh", "donut", "torus", "cube", "shape",
    ]
    .iter()
    .any(|k| g.contains(k));
    if !creation_goal {
        return false;
    }
    let mutating_canvas_steps = steps
        .iter()
        .filter(|s| {
            matches!(
                s.tool.as_str(),
                "click" | "drag" | "draw_strokes" | "hotkey" | "type_text"
            )
        })
        .count();
    mutating_canvas_steps >= 2
}

fn capture_visual_verify_frame(
    pass: usize,
    max_passes: usize,
) -> Option<(ChatImage, String, String)> {
    let shot = zdive_cursor::capture_screenshot(
        zdive_cursor::ScreenResolution::P360,
        zdive_cursor::ScreenshotScope::Window,
        &[],
    )
    .ok()?;
    let kb = (shot.size_bytes + 512) / 1024;
    let max_x = shot.orig_left + shot.orig_width as i32;
    let max_y = shot.orig_top + shot.orig_height as i32;
    let note = format!(
        "[VISUAL VERIFY CHECKPOINT (PASS {}/{}) — 360p FRAME ({}x{}, {}KB)]: Screen origin=({},{}), original size={}x{}, VALID WINDOW BOUNDS x={}..{}, y={}..{}. Convert image pixel (ix,iy) to screen coords: x = {} + ix*{}/{}, y = {} + iy*{}/{} (MUST stay strictly within x={}..{}, y={}..{}!).\nClosely inspect the ACTUAL pixels in this fresh 360p screenshot! Check for:\n1) Wrong colors, unfilled white regions/window panes, white slivers/seams, or leaked bucket fills\n2) Missing details, crooked lines, occluded shapes behind opaque fills, or wrong labels\n3) Any unfinished part of the user's request (including 3D camera rotation/angle/framing in Blender)\nIf you spot ANY visible defect, fix ALL defects in ONE clean polish batch now using exact coordinates strictly inside x={}..{}, y={}..{}. ONLY reply with {{\"done\":\"<verified summary>\"}} once every requested detail and color visually matches!",
        pass,
        max_passes,
        shot.img_width,
        shot.img_height,
        kb,
        shot.orig_left,
        shot.orig_top,
        shot.orig_width,
        shot.orig_height,
        shot.orig_left,
        max_x,
        shot.orig_top,
        max_y,
        shot.orig_left,
        shot.orig_width,
        shot.img_width.max(1),
        shot.orig_top,
        shot.orig_height,
        shot.img_height.max(1),
        shot.orig_left,
        max_x,
        shot.orig_top,
        max_y,
        shot.orig_left,
        max_x,
        shot.orig_top,
        max_y,
    );
    let detail = format!(
        "Captured 360p verify frame ({}x{}, {}KB) — pass {}/{}",
        shot.img_width, shot.img_height, kb, pass, max_passes
    );
    Some((
        ChatImage {
            mime_type: shot.mime_type,
            base64_data: shot.base64_data,
        },
        note,
        detail,
    ))
}

/// Computes exact screen coordinates of all 20 standard Windows 11 MS Paint palette swatches
/// directly from `Color 1`, `Color 2`, and `Edit colors` UIA rects (works at any DPI / position).
fn paint_palette_hint(snap: &UiSnapshot) -> Option<String> {
    let c1 = snap
        .nodes
        .iter()
        .find(|n| n.name.starts_with("Color 1"))?;
    let c2 = snap
        .nodes
        .iter()
        .find(|n| n.name.starts_with("Color 2"))?;
    let edit = snap
        .nodes
        .iter()
        .find(|n| n.name.eq_ignore_ascii_case("Edit colors"))?;

    let c1x = c1.center().0 as f64;
    let edit_x = edit.center().0 as f64;
    let span = edit_x - c1x;
    if span < 120.0 {
        return None;
    }
    let y2 = edit.center().1;
    let c_dy = (c2.center().1 - c1.center().1).max(20) as f64;
    let y1 = y2 - (c_dy * 0.56).round() as i32;

    const ROW1: [&str; 10] = [
        "Black", "Gray", "DarkRed", "Red", "Orange", "Yellow", "Green", "Turquoise", "Indigo",
        "Purple",
    ];
    const ROW2: [&str; 10] = [
        "White", "LightGray", "Brown", "Rose", "Gold", "Cream", "Lime", "SkyBlue", "BlueGray",
        "Lavender",
    ];

    let mut r1 = Vec::with_capacity(10);
    let mut r2 = Vec::with_capacity(10);
    for i in 0..10 {
        let x = (c1x + span * (0.116 + 0.748 * (i as f64 / 9.0))).round() as i32;
        r1.push(format!("{}({},{})", ROW1[i], x, y1));
        r2.push(format!("{}({},{})", ROW2[i], x, y2));
    }
    Some(format!(
        "EXACT MS PAINT COLOR SWATCH COORDS (click Fill first, then click swatch coord, then click interior of closed region):\n- Row1: {}\n- Row2: {}\n",
        r1.join(" "),
        r2.join(" ")
    ))
}

/// Builds a compact digest input for the background sidecar pre-compactor.
/// Returns `None` when there is too little uncovered state (< 3 turns+actions) so short
/// tasks pay $0 extra tokens and zero sidecar calls.
fn build_precompaction_input(
    existing: Option<&CompactedMemory>,
    prior_history: &[SessionTurn],
    total_history_turns: usize,
    recent_actions: &[String],
    total_actions_count: usize,
    active_goal: &str,
) -> Option<String> {
    let covered_turns = existing.map_or(0, |c| c.covered_turns);
    let covered_actions = existing.map_or(0, |c| c.covered_actions);
    let uncovered_turns_n = total_history_turns.saturating_sub(covered_turns);
    let uncovered_actions_n = total_actions_count.saturating_sub(covered_actions);

    if uncovered_turns_n + uncovered_actions_n < 3 {
        return None;
    }

    let mut out = String::with_capacity(1200);
    if let Some(prev) = existing {
        if !prev.summary.trim().is_empty() {
            out.push_str("PRIOR COMPACTED SUMMARY:\n");
            out.push_str(prev.summary.trim());
            out.push_str("\n\n");
        }
    }

    let take_turns = uncovered_turns_n.min(prior_history.len());
    if take_turns > 0 {
        out.push_str("NEW COMPLETED TURNS:\n");
        let start = prior_history.len() - take_turns;
        for (i, h) in prior_history[start..].iter().enumerate() {
            out.push_str(&format!(
                "{}. User: \"{}\" -> {}\n",
                covered_turns + i + 1,
                h.goal,
                h.summary
            ));
        }
        out.push('\n');
    }

    let take_actions = uncovered_actions_n.min(recent_actions.len());
    if take_actions > 0 {
        out.push_str("RECENT EXECUTED ACTIONS:\n");
        let start = recent_actions.len() - take_actions;
        for act in &recent_actions[start..] {
            out.push_str(&format!("- {}\n", act));
        }
        out.push('\n');
    }

    if !active_goal.trim().is_empty() {
        out.push_str(&format!("CURRENT ACTIVE GOAL: {}\n", active_goal.trim()));
    }
    Some(out)
}

/// Formats session memory for Turn 1 or after a context rollover.
/// When a watermarked `CompactedMemory` is present, emits the dense pre-compacted summary
/// PLUS ONLY the verbatim delta turns & actions executed after the compaction watermark
/// (zero lost state, zero duplicate tokens, 0ms rollover stall!).
fn format_session_memory_block(
    compacted: Option<&CompactedMemory>,
    prior_history: &[SessionTurn],
    total_history_turns: usize,
    recent_actions: &[String],
    total_actions_count: usize,
    include_recent_actions: bool,
) -> String {
    let mut out = String::new();
    if let Some(comp) = compacted {
        if !comp.summary.trim().is_empty() {
            out.push_str(&format!(
                "[PRE-COMPACTED SESSION SUMMARY (through turn {})]:\n{}\n",
                comp.covered_turns,
                comp.summary.trim()
            ));
            let delta_turns = total_history_turns
                .saturating_sub(comp.covered_turns)
                .min(prior_history.len());
            if delta_turns > 0 {
                out.push_str("[RECENT TURNS SINCE COMPACTION]:\n");
                let start = prior_history.len() - delta_turns;
                for (i, h) in prior_history[start..].iter().enumerate() {
                    out.push_str(&format!(
                        "{}. User: \"{}\" -> {}\n",
                        comp.covered_turns + i + 1,
                        h.goal,
                        h.summary
                    ));
                }
            }
            if include_recent_actions {
                let delta_actions = total_actions_count
                    .saturating_sub(comp.covered_actions)
                    .min(recent_actions.len());
                if delta_actions > 0 {
                    out.push_str("[RECENT ACTIONS SINCE COMPACTION]:\n");
                    let start = recent_actions.len() - delta_actions;
                    for act in &recent_actions[start..] {
                        out.push_str(&format!("- {}\n", act));
                    }
                }
            }
            return out;
        }
    }

    if !prior_history.is_empty() {
        out.push_str("[PRIOR TURNS IN THIS SESSION]:\n");
        for (i, h) in prior_history.iter().rev().take(6).rev().enumerate() {
            out.push_str(&format!(
                "{}. User: \"{}\" -> {}\n",
                i + 1,
                h.goal,
                h.summary
            ));
        }
    }
    if include_recent_actions && !recent_actions.is_empty() {
        out.push_str("[RECENT ACTIONS CARRIED OVER]:\n");
        for act in recent_actions.iter().rev().take(6).rev() {
            out.push_str(&format!("- {}\n", act));
        }
    }
    out
}

fn is_chess_snap(snap: &UiSnapshot) -> bool {
    let title = snap.window.title.to_ascii_lowercase();
    let doc_url = snap
        .nodes
        .iter()
        .find(|n| n.role == "doc")
        .and_then(|n| n.value.as_deref())
        .unwrap_or("")
        .to_ascii_lowercase();
    title.contains("chess.com")
        || title.contains("lichess")
        || doc_url.contains("chess.com")
        || doc_url.contains("lichess.org")
}

pub(crate) fn chess_board_rect(snap: &UiSnapshot) -> Option<zdive_uia::Rect> {
    if !is_chess_snap(snap) {
        return None;
    }
    snap.nodes
        .iter()
        .find(|n| {
            n.role == "img"
                && n.rect.width() >= 260
                && n.rect.height() >= 260
                && (n.rect.width() - n.rect.height()).abs() <= 24
        })
        .map(|n| n.rect)
        .or_else(|| {
            let avatar = snap
                .nodes
                .iter()
                .find(|n| n.role == "img" && n.name.starts_with("Avatar") && n.rect.left > 100)?;
            let settings = snap.nodes.iter().find(|n| {
                n.role == "btn" && n.name == "Settings" && n.rect.left > avatar.rect.left + 260
            })?;
            let size = settings.rect.left - avatar.rect.left;
            let top = avatar.rect.bottom + 20;
            Some(zdive_uia::Rect {
                left: avatar.rect.left,
                top,
                right: avatar.rect.left + size,
                bottom: top + size,
            })
        })
}

fn should_convert_mid_turn_wait(
    dom_changed_mid_turn: bool,
    step_idx: usize,
    planned: &PlannedStep,
) -> bool {
    dom_changed_mid_turn
        && step_idx == 0
        && planned.tool == "wait"
        && !crate::executor::has_semantic_dom_watch(&planned.args)
}

pub(crate) fn is_chess_move_number(s: &str) -> bool {
    let t = s.trim();
    let Some(num) = t.strip_suffix('.') else {
        return false;
    };
    !num.is_empty() && num.len() <= 3 && num.chars().all(|c| c.is_ascii_digit())
}

pub(crate) fn is_chess_san_move(s: &str) -> bool {
    let t = s.trim();
    if t.len() < 2 || t.len() > 8 || t.contains(' ') {
        return false;
    }
    if matches!(t, "O-O" | "O-O-O" | "O-O+" | "O-O#" | "O-O-O+" | "O-O-O#" | "0-0" | "0-0-0") {
        return true;
    }
    let first = t.as_bytes()[0];
    let starts_ok = matches!(first, b'K' | b'Q' | b'R' | b'B' | b'N' | b'a'..=b'h');
    let has_rank = t.bytes().any(|b| matches!(b, b'1'..=b'8'));
    let chars_ok = t.bytes().all(|b| {
        matches!(
            b,
            b'K' | b'Q' | b'R' | b'B' | b'N' | b'a'..=b'h' | b'1'..=b'8' | b'x' | b'=' | b'+' | b'#' | b'!' | b'?'
        )
    });
    starts_ok && has_rank && chars_ok
}

pub(crate) fn is_chess_game_over(snap: &UiSnapshot) -> bool {
    snap.nodes.iter().any(|n| {
        let low = n.name.trim().to_ascii_lowercase();
        low == "rematch"
            || low == "new bot"
            || low.contains("you beat ")
            || low.contains("you won")
            || low.contains("by checkmate")
            || low.contains("stalemate")
            || low.contains("draw by")
            || (is_chess_san_move(n.name.trim()) && low.ends_with('#'))
    })
}

fn should_reject_premature_chess_done(snap: &UiSnapshot, goal: &str) -> bool {
    if !is_chess_snap(snap) || is_chess_game_over(snap) {
        return false;
    }
    let g = goal.to_ascii_lowercase();
    g.split(|c: char| !c.is_alphanumeric())
        .any(|w| matches!(w, "checkmate" | "mate" | "beat" | "win"))
}

/// Extracts the visible algebraic move list and turn/game-over state from a live Chess.com /
/// Lichess UIA snapshot so the model NEVER wastes a standalone 5s `wait` turn when it's already
/// White's turn!
fn chess_live_game_state(snap: &UiSnapshot) -> String {
    if is_chess_game_over(snap) {
        return "LIVE GAME STATE: GAME OVER. Verify the result and winner. A rematch button alone does not establish a win.\n".into();
    }

    let mut pairs: Vec<(String, Vec<String>)> = Vec::new();
    let mut cur_num: Option<String> = None;
    let mut cur_moves: Vec<String> = Vec::new();
    for node in &snap.nodes {
        if !matches!(node.role.as_str(), "text" | "btn" | "link" | "item") {
            continue;
        }
        let name = node.name.trim();
        if is_chess_move_number(name) {
            if let Some(num) = cur_num.take() {
                pairs.push((num, std::mem::take(&mut cur_moves)));
            }
            cur_num = Some(name.to_string());
        } else if cur_num.is_some() && cur_moves.len() < 2 && is_chess_san_move(name) {
            cur_moves.push(name.to_string());
        }
    }
    if let Some(num) = cur_num {
        pairs.push((num, cur_moves));
    }

    if pairs.is_empty() {
        if !snap.nodes.iter().any(|n| n.name.trim() == "Starting Position") {
            return "LIVE GAME STATE: No readable move list. Verify turn from the board.\n".into();
        }
        return "LIVE GAME STATE: New game (no moves yet) | WHITE TO MOVE NOW — play your opening move IMMEDIATELY!\n".into();
    }

    let tail_str: String = pairs
        .iter()
        .rev()
        .take(5)
        .rev()
        .map(|(num, mvs)| {
            if mvs.is_empty() {
                num.clone()
            } else {
                format!("{num} {}", mvs.join(" "))
            }
        })
        .collect::<Vec<_>>()
        .join(" ");

    let last_count = pairs.last().map(|(_, m)| m.len()).unwrap_or(0);
    let last_move = pairs
        .last()
        .and_then(|(_, m)| m.last())
        .map(String::as_str)
        .unwrap_or("");
    if last_count == 0 {
        return format!("LIVE GAME STATE: Incomplete row [{tail_str}]. Verify turn from the board.\n");
    }
    if last_count == 2 {
        format!(
            "LIVE GAME STATE: Recent moves [{tail_str}] | WHITE TO MOVE NOW (opponent already replied '{last_move}') — play your next move IMMEDIATELY; NEVER emit a standalone wait turn!\n"
        )
    } else {
        format!(
            "LIVE GAME STATE: Recent moves [{tail_str}] | Last recorded move: White '{last_move}'. If the board image already shows Black's reply, play immediately; otherwise wait(until_change:true, ms:3000).\n"
        )
    }
}

/// Dynamically computes exact screen pixel centers for all 64 squares (`a1..h8`) on Chess.com /
/// Lichess directly from the live square board UIA bounding box (zero hardcoded screen coords!).
fn chess_board_hint(snap: &UiSnapshot) -> Option<String> {
    let board_rect = chess_board_rect(snap)?;

    let w = board_rect.width() as f64;
    let h = board_rect.height() as f64;
    let files = ['a', 'b', 'c', 'd', 'e', 'f', 'g', 'h'];
    let mut fx = Vec::with_capacity(8);
    let mut ry = Vec::with_capacity(8);
    for i in 0..8 {
        let cx = (board_rect.left as f64 + (i as f64 + 0.5) * w / 8.0).round() as i32;
        let cy = (board_rect.top as f64 + (i as f64 + 0.5) * h / 8.0).round() as i32;
        fx.push(format!("{}={}", files[i], cx));
        ry.push(format!("{}={}", 8 - i, cy));
    }
    let state_line = chess_live_game_state(snap);
    Some(format!(
        "EXACT CHESS BOARD COORDS (8x8 [{},{}..{},{}], play a move with [click(from_x,from_y), click(to_x,to_y), wait(until_change:true, delay_ms:450, ms:3500)]):\n- Files (x, White at bottom): {}\n- Ranks (y, White at bottom): {}\n(If Black is at bottom, reverse files h..a and ranks 1..8.)\n{}",
        board_rect.left,
        board_rect.top,
        board_rect.right,
        board_rect.bottom,
        fx.join(" "),
        ry.join(" "),
        state_line
    ))
}

/// Dynamically computes Blender's 3D Viewport and Scripting Text Editor centers from the live
/// Blender window rect so ANY 3D model can be generated in one fast native `bpy` sweep!
fn blender_workspace_hint(snap: &UiSnapshot) -> Option<String> {
    if !snap.window.process_name.to_ascii_lowercase().contains("blender") {
        return None;
    }
    let r = snap.window.rect;
    let w = r.width();
    let h = r.height();
    if w < 300 || h < 300 {
        return None;
    }
    let vp_x = r.left + (w * 42) / 100;
    let vp_y = r.top + (h * 46) / 100;
    let te_x = r.left + (w * 52) / 100;
    let te_y = r.top + (h * 45) / 100;
    Some(format!(
        "BLENDER WORKSPACE COORDS (window [{},{}..{},{}]): 3D Viewport=({vp_x},{vp_y}), Scripting Text Editor=({te_x},{te_y}).\nFASTEST WAY TO BUILD ANY COLORED 3D SCENE IN 1 TURN: [hotkey('escape'), hotkey('ctrl+pageup'), hotkey('alt+n', x:{te_x}, y:{te_y}), clipboard_write(text:'import bpy, math\\n...', paste:true, x:{te_x}, y:{te_y}), hotkey('alt+p', x:{te_x}, y:{te_y}), hotkey('ctrl+pagedown'), hotkey('z', x:{vp_x}, y:{vp_y}), hotkey('2', x:{vp_x}, y:{vp_y}), hotkey('numpad1', x:{vp_x}, y:{vp_y}), hotkey('home', x:{vp_x}, y:{vp_y}), drag(button:'middle', dx:-150, dy:85)]. Keep ground compact (~7x7) so the hero model fills the frame, put front details (door/windows/face) on -Y, and end bpy script with bpy.ops.object.select_all(action='DESELECT')!\n",
        r.left, r.top, r.right, r.bottom
    ))
}

/// Dynamically computes clean side-by-side layout anchor coordinates inside Excalidraw's live `doc`.
fn excalidraw_canvas_hint(snap: &UiSnapshot) -> Option<String> {
    let title = snap.window.title.to_ascii_lowercase();
    let doc = snap.nodes.iter().find(|n| n.role == "doc")?;
    let url = doc.value.as_deref().unwrap_or("").to_ascii_lowercase();
    if !title.contains("excalidraw") && !url.contains("excalidraw.com") {
        return None;
    }
    let r = doc.rect;
    let w = r.width();
    let h = r.height();
    if w < 400 || h < 300 {
        return None;
    }
    let cx = r.left + w / 2;
    let cy = r.top + (h * 48) / 100;
    let left_x = r.left + (w * 32) / 100;
    let right_x = r.left + (w * 74) / 100;
    let label_y = r.top + (h * 72) / 100;
    Some(format!(
        "EXCALIDRAW: ALWAYS select tools by stable name (`click {{\"name\":\"Ellipse\"}}`, `\"Rectangle\"`, `\"Line\"`, `\"Text\"`, `\"Selection\"`, `\"transparent\"`, `\"Send to back — Ctrl+Shift+[\"` — NEVER numeric IDs that shift when panels open!). Batch clear (`ctrl+a`, `delete`) + ALL shapes & labels in ONE single sweep! Draw enclosing circles/boxes FIRST with `\"transparent\"` fill (or switch to `\"Selection\"`, click its border, and invoke `Send to back`). Connect boxes using `[RECENT CANVAS SHAPES]` exact edge midpoints. Press `escape` or click empty canvas to deselect cleanly. CANVAS LAYOUT (doc [{},{}..{},{}]): Paste lands at Center=({cx},{cy}). For side-by-side comparison: Left slot=({left_x},{cy}), Center VS=({cx},{cy}), Right slot=({right_x},{cy}), Below-Left label=({left_x},{label_y}), Below-Right label=({right_x},{label_y}).\n",
        r.left, r.top, r.right, r.bottom
    ))
}

fn is_canvas_app_snap(snap: &UiSnapshot) -> bool {
    let title = snap.window.title.to_ascii_lowercase();
    let proc = snap.window.process_name.to_ascii_lowercase();
    let doc_url = snap
        .nodes
        .iter()
        .find(|n| n.role == "doc")
        .and_then(|n| n.value.as_deref())
        .unwrap_or("")
        .to_ascii_lowercase();
    [
        "excalidraw", "figma", "figjam", "tldraw", "miro", "canva", "whiteboard", "photopea",
        "photoshop", "krita", "gimp", "mspaint", "paint", "blender", "draw.io", "diagrams.net",
        "lucidchart", "illustrator", "chess.com", "lichess",
    ]
    .iter()
    .any(|k| title.contains(k) || proc.contains(k) || doc_url.contains(k))
}

fn needs_canvas_vision(snap: &UiSnapshot, goal: &str, round: usize) -> bool {
    let interactive_count = snap.nodes.iter().filter(|n| n.is_interactive()).count();
    if interactive_count <= 8 || is_canvas_app_snap(snap) {
        return true;
    }
    if round == 1 {
        let g = goal.to_ascii_lowercase();
        let spatial_goal = [
            "draw ", "circle", "ellipse", "rectangle", "square", "arrow", "sketch", "diagram",
            "donut", "torus", "cube", "mesh", "highlight", "annotate", "point to",
        ]
        .iter()
        .any(|k| g.contains(k));
        if spatial_goal {
            return true;
        }
    }
    false
}

/// Bound idle planning, including alternation between the same few actions.
/// A productive task can keep working across provider context rollovers.
#[derive(Default)]
struct Progress {
    goal: String,
    idle: usize,
    recent: std::collections::VecDeque<u64>,
}

impl Progress {
    fn stalled(&mut self, goal: &str) -> bool {
        if self.goal != goal {
            self.goal = goal.into();
            self.idle = 0;
            self.recent.clear();
        }
        self.idle += 1;
        self.idle > 3
    }

    fn observe(&mut self, action: &PlannedStep, changed: bool) {
        use std::hash::{DefaultHasher, Hash, Hasher};
        let mut h = DefaultHasher::new();
        action.tool.hash(&mut h);
        action.args.hash(&mut h);
        let key = h.finish();
        let passive = matches!(action.tool.as_str(), "wait" | "watch_dom" | "inspect" | "screenshot" | "snippet");
        if changed || (!passive && !self.recent.contains(&key)) {
            self.idle = 0;
        }
        if self.recent.len() == 64 { self.recent.pop_front(); }
        self.recent.push_back(key);
    }
}

#[test]
fn productive_tasks_continue_beyond_24_but_idle_plans_stop() {
    let mut progress = Progress::default();
    for i in 0..40 {
        assert!(!progress.stalled("organize"));
        progress.observe(&PlannedStep { tool:"click".into(), args:serde_json::json!({"id":i}) }, false);
    }
    for _ in 0..3 {
        assert!(!progress.stalled("organize"));
        progress.observe(&PlannedStep { tool:"inspect".into(), args:serde_json::json!({}) }, false);
    }
    assert!(progress.stalled("organize"));
    assert!(!progress.stalled("new request"));
}

// Display only the short user-facing action plan in the response envelope.
fn public_plan(raw: &str) -> Option<String> {
    let fields = raw.trim_start().strip_prefix('{')?.trim_start().strip_prefix("\"thought\"")?;
    let value = fields.trim_start().strip_prefix(':')?.trim_start();
    let plan = serde_json::Deserializer::from_str(value).into_iter::<String>().next()?.ok()?;
    (!plan.trim().is_empty()).then(|| plan.trim().chars().take(240).collect())
}

fn ready_reply(raw: &str) -> bool {
    raw.trim().eq_ignore_ascii_case("READY") ||
        matches!(extract_decision(raw), Ok(AgentDecision::Done { summary, .. }) if summary.trim().eq_ignore_ascii_case("READY"))
}

#[cfg(test)]
fn model_error(raw: &str, model: &str) -> String {
    if let Some(quota) = provider_limit(raw, model) { return quota; }
    let low = raw.to_ascii_lowercase();
    if ["network is unreachable","connection refused","connection reset","dns error",
        "failed to connect","error sending request","no such host","internet disconnected",
        "network error","connection timed out"].iter().any(|e|low.contains(e)) {
        return "Network connection weak or unavailable. Check your internet and retry.".into();
    }
    if low.contains("timeout") || low.contains("timed out") {
        return "Model took too long. Check the connection or choose another model in Settings.".into();
    }
    if ["unauthorized","sign in","not authenticated","401","invalid api key"].iter().any(|e|low.contains(e)) {
        return format!("Sign in again for {model} in Settings.");
    }
    format!("{model} unavailable. Choose a working model in Settings.")
}

fn provider_limit(raw: &str, provider: &str) -> Option<String> {
    let lower = raw.to_ascii_lowercase();
    let label = if ["quota reached", "quota exceeded", "quota exhausted", "insufficient_quota",
        "usage limit reached", "hit your usage limit", "exceeded your current quota"]
        .iter().any(|p| lower.contains(p)) {
        "quota reached"
    } else if ["rate limit reached", "rate limit exceeded", "rate_limit_exceeded",
        "too many requests", "http 429"].iter().any(|p| lower.contains(p)) {
        "rate limited"
    } else {
        return None;
    };
    let reset = lower.split_once("resets in ").and_then(|(_, s)| s.split_whitespace().next())
        .map(|s| s.trim_end_matches(['.', ',', '"']))
        .filter(|s| s.len() <= 24 && s.starts_with(|c: char| c.is_ascii_digit())
            && s.ends_with(['s', 'm', 'h', 'd'])
            && s.chars().all(|c| c.is_ascii_digit() || "smhd".contains(c)));
    Some(match reset {
        Some(delay) => format!("{provider} {label}. Resets in {delay}. Switch providers or retry later."),
        None => format!("{provider} {label}. Switch providers or retry later."),
    })
}

fn is_placeholder_done(summary: &str) -> bool {
    let s = summary.trim();
    if s.is_empty() {
        return true;
    }
    let alnum = s.chars().filter(|c| c.is_alphanumeric()).count();
    if alnum < 2 {
        return true;
    }
    matches!(
        s.to_ascii_lowercase().as_str(),
        "..." | "…" | "concise verified result" | "<verified summary>"
    )
}

fn drawing_request(goal: &str) -> bool {
    goal.split(|c: char| !c.is_alphanumeric()).any(|word|
        matches!(word.to_ascii_lowercase().as_str(), "draw" | "sketch" | "illustrate" | "drawing"))
}

fn missing_draw_tool(summary: &str) -> bool {
    let s = summary.to_ascii_lowercase().replace('’', "'");
    ["can't draw", "cannot draw", "unable to draw", "no drawing tool", "can't access the canvas"]
        .iter().any(|phrase| s.contains(phrase))
}

fn is_clarification_or_incomplete(summary: &str) -> bool {
    let s = summary.trim();
    let low = s.to_ascii_lowercase();
    s.ends_with('?')
        || missing_draw_tool(s)
        || low.starts_with("incomplete:")
        || low.contains("is incomplete")
        || low.contains("please specify")
        || low.contains("haven't said what")
        || low.contains("what would you like me to")
        || low.contains("unable to verify")
        || low.contains("cannot verify")
        || low.contains("canvas is blank")
        || low.contains("nothing was drawn")
}

#[cfg(test)]
mod tests {
    #[test]
    fn readiness_and_status_are_distinct() {
        assert!(super::ready_reply(r#"{"done":"READY"}"#));
        assert!(!super::ready_reply(r#"{"tool":"click","args":{}}"#));
        assert!(!super::ready_reply("not ready"));
        assert!(super::model_error("dns error", "Test").contains("Network"));
        assert!(!super::model_error("quota exceeded", "Test").contains("Network"));
        assert!(super::model_error("invalid model", "Test").contains("Settings"));
        assert_eq!(super::public_plan(r#"{"thought":"Choose shapes","steps":["#).as_deref(),Some("Choose shapes"));
        assert!(super::public_plan(r#"{"thought":"Choos"#).is_none());
    }

    #[test]
    fn a_missing_canvas_report_is_not_success() {
        assert!(super::drawing_request("Open paint? And draw a Lamborghini"));
        assert!(!super::drawing_request("Open the drawer"));
        assert!(super::is_clarification_or_incomplete(
            "Paint is open, but I can’t draw on its canvas with the tools available in this session."));
    }

    #[test]
    fn quota_notices_keep_the_reset_time_and_drop_the_upsell() {
        let warning = "⚠ Individual quota reached. Please upgrade your subscription to increase your limits. Resets in 1h13m56s.";
        assert_eq!(super::provider_limit(warning, "Antigravity").unwrap(),
            "Antigravity quota reached. Resets in 1h13m56s. Switch providers or retry later.");
        assert!(super::provider_limit("HTTP 429 Too Many Requests", "API").is_some());
        assert!(super::provider_limit("invalid JSON", "API").is_none());
    }

    #[test]
    fn activity_and_reply_clock_are_independent() {
        let mut live = super::LiveStatus::default();
        live.begin_tool("open_url", &serde_json::Value::Null);
        assert_eq!(live.activity, super::Activity::Acting);
        live.publish_reply("Opened");
        let clock = live.output_clock.clone();
        assert!(chrono::NaiveTime::parse_from_str(&clock, "%H:%M:%S").is_ok());
        live.begin_tool("watch_dom", &serde_json::Value::Null);
        assert_eq!(live.activity, super::Activity::Watching);
        assert_eq!(live.output_clock, clock);
        assert_eq!(live.output_text, "Opened");
        live.begin_tool("screenshot", &serde_json::Value::Null);
        assert_eq!(live.activity, super::Activity::Reading);
    }

    use super::*;

    #[test]
    fn merges_multi_clause_voice_instructions_without_erasing_earlier_clauses() {
        let m1 = merge_voice_clauses("Niko Omilana", "And play his most popular video");
        let m2 = merge_voice_clauses(&m1, "And comment Good video.");
        assert_eq!(m2, "Niko Omilana. And play his most popular video. And comment Good video.");
        assert!(is_explicit_correction("Actually open Spotify instead"));
        assert!(!is_explicit_correction("And play his most popular video"));
    }

    #[test]
    fn join_voice_noun_phrase_across_silence() {
        assert_eq!(super::merge_voice_clauses("Can you draw a", "car like a Lamborghini"), "Can you draw a car like a Lamborghini");
    }

    #[test]
    fn typed_refinement_preserves_the_voice_goal() {
        let mut input = SteerEvent::voice_final("Draw a house", 3).in_session(1);
        let edit = SteerEvent::text_final("make it red", 3).in_session(2);
        apply_cumulative_voice_update(&mut input, &mut String::new(), &edit);
        assert_eq!(input.text, "Draw a house. make it red");
    }

    #[test]
    fn multi_clause_streaming_partials_never_erase_earlier_clause() {
        let mut input = SteerEvent::voice_final("Open Google Docs.", 3)
            .in_session(10)
            .in_utterance(1);
        let mut prefix = String::new();

        let p1 = SteerEvent::voice_partial("and type heading", "and type heading", 3)
            .in_session(10)
            .in_utterance(2);
        apply_cumulative_voice_update(&mut input, &mut prefix, &p1);
        assert_eq!(input.text, "Open Google Docs. and type heading");

        // Second partial of utterance #2 must KEEP "Open Google Docs." intact!
        let p2 = SteerEvent::voice_partial("and type heading one what's up", "one what's up", 6)
            .in_session(10)
            .in_utterance(2);
        apply_cumulative_voice_update(&mut input, &mut prefix, &p2);
        assert_eq!(input.text, "Open Google Docs. and type heading one what's up");

        // Explicit correction replaces cleanly
        let corr = SteerEvent::voice_final("Actually open YouTube instead.", 4)
            .in_session(10)
            .in_utterance(3);
        apply_cumulative_voice_update(&mut input, &mut prefix, &corr);
        assert_eq!(input.text, "Actually open YouTube instead.");
        assert!(prefix.is_empty());
    }

    #[test]
    fn flags_clarification_questions_as_not_completed() {
        assert!(is_clarification_or_incomplete("Your request ('Send') is incomplete — please specify who to send to."));
        assert!(is_clarification_or_incomplete("What would you like me to write?"));
        assert!(!is_clarification_or_incomplete("Typed and sent 'Who is this?' in WhatsApp."));
    }

    #[test]
    fn attaches_canvas_auto_vision_for_excalidraw_even_with_many_toolbar_nodes() {
        use zdive_uia::{UiNode, WindowInfo};
        let mut snap = UiSnapshot::default();
        snap.window = WindowInfo {
            title: "Main: Excalidraw Whiteboard".into(),
            process_name: "Dia.exe".into(),
            ..Default::default()
        };
        for i in 0..30 {
            snap.nodes.push(UiNode {
                id: format!("e{i}"),
                role: "btn".into(),
                name: format!("Tool {i}"),
                automation_id: String::new(),
                value: None,
                state: None,
                rect: zdive_uia::Rect::default(),
                actions: vec![zdive_uia::UiAction::Invoke],
                has_focus: false,
                is_enabled: true,
                runtime_id: Vec::new(),
            });
        }
        assert!(needs_canvas_vision(&snap, "Draw a circle", 1));
        assert!(needs_canvas_vision(&snap, "Color it green", 2));

        snap.window.title = "Main: LinkedIn Feed".into();
        assert!(!needs_canvas_vision(&snap, "Scroll down", 1));
        assert!(needs_canvas_vision(&snap, "Highlight the setup.exe file", 1));
    }

    #[test]
    fn computes_exact_ms_paint_palette_swatch_coordinates() {
        use zdive_uia::{Rect, UiNode};
        let node = |name: &str, cx: i32, cy: i32| UiNode {
            id: "e1".into(),
            role: "rad".into(),
            name: name.into(),
            automation_id: String::new(),
            value: None,
            state: None,
            rect: Rect { left: cx - 20, top: cy - 20, right: cx + 20, bottom: cy + 20 },
            actions: vec![],
            has_focus: false,
            is_enabled: true,
            runtime_id: Vec::new(),
        };
        let mut snap = UiSnapshot::default();
        snap.nodes.push(node("Color 1: Black", 1742, 381));
        snap.nodes.push(node("Color 2: White", 1742, 457));
        snap.nodes.push(node("Edit colors", 2326, 419));

        let hint = paint_palette_hint(&snap).unwrap();
        assert!(hint.contains("DarkRed(1907,376)"), "hint={hint}");
        assert!(hint.contains("Brown(1907,419)"), "hint={hint}");
        assert!(hint.contains("Cream(2052,419)"), "hint={hint}");
        assert!(hint.contains("SkyBlue(2150,419)"), "hint={hint}");
    }

    #[test]
    fn requires_visual_verify_for_drawing_and_canvas_creation_batches_only() {
        let step = |tool: &str| PlannedStep {
            tool: tool.into(),
            args: serde_json::json!({}),
        };

        // Any draw_strokes batch (even with trailing done!) MUST trigger visual verification
        assert!(is_visual_creation_batch(
            &[step("click"), step("draw_strokes"), step("click"), step("done")],
            true,
            "Make a 3D house colored",
        ));
        assert!(is_visual_creation_batch(
            &[step("draw_strokes"), step("done")],
            false,
            "Sketch a star",
        ));

        // Canvas drag or multi-step Blender hotkey creation triggers visual verify
        assert!(is_visual_creation_batch(
            &[step("drag"), step("done")],
            true,
            "Draw a box",
        ));
        assert!(is_visual_creation_batch(
            &[step("hotkey"), step("hotkey"), step("hotkey"), step("done")],
            true,
            "Build a 3D house mesh in Blender",
        ));

        // Non-creation 1-step canvas actions and non-canvas apps stay 0ms overhead!
        assert!(!is_visual_creation_batch(
            &[step("hotkey"), step("done")],
            true,
            "Undo in Paint",
        ));
        assert!(!is_visual_creation_batch(
            &[step("click"), step("type_text"), step("done")],
            false,
            "Search LinkedIn",
        ));
    }

    #[test]
    fn detects_continuous_until_stop_conversation_goals() {
        assert!(is_continuous_until_stop_goal(
            "Text my friend Ali and hold a convo with him until I say stop"
        ));
        assert!(is_continuous_until_stop_goal("Keep replying to him until I stop"));
        assert!(is_continuous_until_stop_goal("Keep playing Krillion until I say stop"));
        assert!(!is_continuous_until_stop_goal("Text Ali hey what's up"));
        assert!(is_placeholder_done("..."));
        assert!(is_placeholder_done("…"));
        assert!(is_placeholder_done(""));
        assert!(!is_placeholder_done("Opened Downloads."));
    }

    #[test]
    fn watermarked_precompaction_preserves_inflight_delta_and_skips_short_runs() {
        let turn = |g: &str, s: &str| SessionTurn {
            goal: g.into(),
            summary: s.into(),
        };

        // Short 1-turn run pays zero background compaction overhead
        assert!(build_precompaction_input(
            None,
            &[turn("Open WhatsApp", "Opened WhatsApp")],
            1,
            &["open_url: WhatsApp".into()],
            1,
            "Open WhatsApp",
        )
        .is_none());

        // Long session builds compact digest across turns + actions
        let history = vec![
            turn("Open WhatsApp", "Opened WhatsApp Web tab"),
            turn("Message Saim", "Sent 'meeting at 8pm' to Saim"),
            turn("Open YouTube", "Playing Lofi Girl"),
            turn("Open Excalidraw", "Drew architecture boxes"),
        ];
        let actions = vec![
            "open_url: WhatsApp".into(),
            "type_text: meeting at 8pm".into(),
            "open_url: YouTube".into(),
            "draw_strokes: 2 boxes".into(),
        ];
        let digest = build_precompaction_input(None, &history, 4, &actions, 4, "Color boxes").unwrap();
        assert!(digest.contains("Message Saim"));
        assert!(digest.contains("meeting at 8pm"));

        // Suppose background compaction captured turns 1..2 (actions 1..2), while turns 3..4 ran concurrently!
        let compacted = CompactedMemory {
            summary: "- Opened WhatsApp Web and told Saim 'meeting at 8pm'".into(),
            covered_turns: 2,
            covered_actions: 2,
            elapsed_ms: 950,
        };
        let rendered = format_session_memory_block(Some(&compacted), &history, 4, &actions, 4, true);
        assert!(rendered.contains("[PRE-COMPACTED SESSION SUMMARY (through turn 2)]"));
        assert!(rendered.contains("meeting at 8pm"));
        assert!(rendered.contains("[RECENT TURNS SINCE COMPACTION]"));
        assert!(rendered.contains("3. User: \"Open YouTube\""));
        assert!(rendered.contains("4. User: \"Open Excalidraw\""));
        // Turns 1..2 MUST NOT be duplicated verbatim after the summary
        assert!(!rendered.contains("1. User: \"Open WhatsApp\""));
        assert!(rendered.contains("draw_strokes: 2 boxes"));
        assert!(!rendered.contains("open_url: WhatsApp"));
    }

    #[test]
    fn computes_dynamic_chess_blender_and_excalidraw_layout_hints() {
        use zdive_uia::{Rect, UiNode, WindowInfo};

        // 1. Chess.com 1088x1088 square board
        let mut chess = UiSnapshot::default();
        chess.window = WindowInfo {
            title: "Main: Play Chess Online - Chess.com".into(),
            process_name: "Dia.exe".into(),
            ..Default::default()
        };
        chess.nodes.push(UiNode {
            id: "e16".into(),
            role: "doc".into(),
            name: "Chess.com".into(),
            automation_id: String::new(),
            value: Some("https://www.chess.com/play/computer".into()),
            state: None,
            rect: Rect { left: 470, top: 90, right: 3052, bottom: 1804 },
            actions: vec![],
            has_focus: false,
            is_enabled: true,
            runtime_id: vec![],
        });
        chess.nodes.push(UiNode {
            id: "e20".into(),
            role: "img".into(),
            name: String::new(),
            automation_id: String::new(),
            value: None,
            state: None,
            rect: Rect { left: 916, top: 222, right: 2004, bottom: 1310 },
            actions: vec![],
            has_focus: false,
            is_enabled: true,
            runtime_id: vec![],
        });
        let ch = chess_board_hint(&chess).unwrap();
        assert!(ch.contains("a=984"), "ch={ch}");
        assert!(ch.contains("e=1528"), "ch={ch}");
        assert!(ch.contains("2=1106"), "ch={ch}");
        assert!(ch.contains("4=834"), "ch={ch}");

        // 2. Blender workspace coords
        let mut bl = UiSnapshot::default();
        bl.window = WindowInfo {
            title: "Blender 5.3.1".into(),
            process_name: "blender.exe".into(),
            rect: Rect { left: 0, top: 0, right: 3000, bottom: 1800 },
            ..Default::default()
        };
        let bh = blender_workspace_hint(&bl).unwrap();
        assert!(bh.contains("3D Viewport=(1260,828)"), "bh={bh}");
        assert!(bh.contains("Scripting Text Editor=(1560,810)"), "bh={bh}");

        // 3. Excalidraw layout coords
        let mut ex = UiSnapshot::default();
        ex.window = WindowInfo {
            title: "Main: Excalidraw Whiteboard".into(),
            process_name: "Dia.exe".into(),
            ..Default::default()
        };
        ex.nodes.push(UiNode {
            id: "e16".into(),
            role: "doc".into(),
            name: "Excalidraw".into(),
            automation_id: String::new(),
            value: Some("https://excalidraw.com/".into()),
            state: None,
            rect: Rect { left: 470, top: 90, right: 3050, bottom: 1800 },
            actions: vec![],
            has_focus: false,
            is_enabled: true,
            runtime_id: vec![],
        });
        let eh = excalidraw_canvas_hint(&ex).unwrap();
        assert!(eh.contains("Left slot="), "eh={eh}");
        assert!(eh.contains("Right slot="), "eh={eh}");
    }

    #[test]
    fn mid_turn_dom_change_never_breaks_chained_or_semantic_waits() {
        let semantic_wait = PlannedStep {
            tool: "wait".into(),
            args: serde_json::json!({"wait_for": "DESCEND ▼|SURFACE ▲", "ms": 7500}),
        };
        let cv_wait = PlannedStep {
            tool: "wait".into(),
            args: serde_json::json!({"until_change": true, "delay_ms": 450, "ms": 3500}),
        };
        // Standalone non-semantic wait at idx 0 converts when DOM already changed mid-turn
        assert!(should_convert_mid_turn_wait(true, 0, &cv_wait));
        assert!(!should_convert_mid_turn_wait(false, 0, &cv_wait));
        // Chained wait at idx > 0 (e.g. click -> click -> wait, or type_text -> wait) NEVER converts!
        assert!(!should_convert_mid_turn_wait(true, 1, &cv_wait));
        assert!(!should_convert_mid_turn_wait(true, 2, &cv_wait));
        // Semantic DOM predicate wait NEVER converts even at idx == 0!
        assert!(!should_convert_mid_turn_wait(true, 0, &semantic_wait));
        assert!(!should_convert_mid_turn_wait(true, 1, &semantic_wait));
    }

    #[test]
    fn chess_live_game_state_detects_turn_and_checkmate() {
        use zdive_uia::{Rect, UiNode};
        let txt = |name: &str| UiNode {
            id: "e1".into(),
            role: "text".into(),
            name: name.into(),
            automation_id: String::new(),
            value: None,
            state: None,
            rect: Rect::default(),
            actions: vec![],
            has_focus: false,
            is_enabled: true,
            runtime_id: vec![],
        };
        let mut snap = UiSnapshot::default();
        assert!(chess_live_game_state(&snap).contains("No readable move list"));
        snap.nodes.push(txt("Starting Position"));
        assert!(chess_live_game_state(&snap).contains("WHITE TO MOVE NOW"));
        snap.nodes.push(txt("1."));
        assert!(chess_live_game_state(&snap).contains("Incomplete row"));
        snap.nodes.clear();

        snap.nodes.extend([txt("1."), txt("e4"), txt("c5"), txt("2."), txt("Bc4")]);
        assert!(chess_live_game_state(&snap).contains("White 'Bc4'"));

        snap.nodes.push(txt("Nc6"));
        let st = chess_live_game_state(&snap);
        assert!(st.contains("WHITE TO MOVE NOW"), "st={st}");
        assert!(st.contains("Nc6"), "st={st}");

        snap.nodes.push(txt("Rematch"));
        assert!(chess_live_game_state(&snap).contains("GAME OVER"));
    }

    #[test]
    fn rejects_premature_chess_done_until_game_over_visible() {
        use zdive_uia::{Rect, UiNode, WindowInfo};
        let mut snap = UiSnapshot::default();
        snap.window = WindowInfo {
            title: "Main: Play Chess Online - Chess.com".into(),
            process_name: "Dia.exe".into(),
            ..Default::default()
        };
        assert!(should_reject_premature_chess_done(
            &snap,
            "Checkmate the bot as fast as you can"
        ));
        assert!(!should_reject_premature_chess_done(&snap, "Open Chess.com"));
        assert!(!should_reject_premature_chess_done(&snap, "Estimate window size"));

        snap.nodes.push(UiNode {
            id: "e50".into(),
            role: "btn".into(),
            name: "Rematch".into(),
            automation_id: String::new(),
            value: None,
            state: None,
            rect: Rect::default(),
            actions: vec![],
            has_focus: false,
            is_enabled: true,
            runtime_id: vec![],
        });
        assert!(!should_reject_premature_chess_done(
            &snap,
            "Checkmate the bot as fast as you can"
        ));
    }
}

fn retry_initial_turn(diag: &FailureDiagnosis, attempts: u8, round: usize, dispatched: usize) -> bool {
    matches!(diag, FailureDiagnosis::Offline) && attempts < 3 && round == 1 && dispatched == 0
}

#[test]
fn offline_retries_are_bounded_and_never_replay_actions() {
    use FailureDiagnosis::*;
    for n in 0..3 {
        assert!(retry_initial_turn(&Offline, n, 1, 0));
    }
    assert!(!retry_initial_turn(&Offline, 3, 1, 0));
    assert!(!retry_initial_turn(&Offline, 0, 1, 1));
    assert!(!retry_initial_turn(&Offline, 0, 2, 0));
    for reason in [InvalidModel, AuthRequired, QuotaExceeded] {
        assert!(!retry_initial_turn(&reason, 0, 1, 0));
    }
}
