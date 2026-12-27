use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use tokio::sync::{broadcast, Notify};

/// Formal priority ordering so Stop and voice corrections NEVER wait behind screenshots or compaction.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[repr(u8)]
pub enum ControlPriority {
    EmergencyStop = 0,
    CorrectionOrHold = 1,
    DesktopExecution = 2,
    UiaUpdate = 3,
    VisualCapture = 4,
    BackgroundVerify = 5,
    MemoryCompaction = 6,
}

/// Adaptive speech/steering intent classification from DIVE2.md.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SteerSignal {
    #[default]
    Speech,
    Stop,
    Hold,
    PrepareSession,
    DirectLocal,
    AppendDependency,
    ParallelPrep,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SteerSource {
    VoicePartial,
    VoiceFinal,
    TextPartial,
    TextFinal,
    DomChange,
    SystemRecovery,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SteerEvent {
    pub source: SteerSource,
    #[serde(default)]
    pub session: Option<u64>,
    /// A mic session can contain several independent utterances.
    #[serde(default)]
    pub utterance: Option<u64>,
    /// Monotonic revision counter within an utterance (replaces only `provisional_tail`).
    #[serde(default)]
    pub revision: u64,
    /// Full cumulative user utterance (for voice/text) or concise DOM diff summary
    pub text: String,
    /// Earlier finalized/committed clause prefix preserved intact across revisions.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub stable_prefix: String,
    /// Active provisional tail that ASR revisions may update without duplicating clauses.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub provisional_tail: String,
    /// Original unnormalized ASR transcript before optional contextual speech correction.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw_transcript: Option<String>,
    /// Incremental words newly added since last steer (if any)
    pub delta: Option<String>,
    pub word_count: usize,
    pub is_final: bool,
    #[serde(default)]
    pub signal: SteerSignal,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub speech_onset_ms: Option<u64>,
    pub timestamp: DateTime<Utc>,
}

impl SteerEvent {
    pub fn voice_partial(full: impl Into<String>, delta: impl Into<String>, words: usize) -> Self {
        let text = full.into();
        let provisional_tail = text.clone();
        Self {
            session: None,
            utterance: None,
            revision: 1,
            source: SteerSource::VoicePartial,
            text,
            stable_prefix: String::new(),
            provisional_tail,
            raw_transcript: None,
            delta: Some(delta.into()),
            word_count: words,
            is_final: false,
            signal: SteerSignal::Speech,
            speech_onset_ms: None,
            timestamp: Utc::now(),
        }
    }

    pub fn voice_final(full: impl Into<String>, words: usize) -> Self {
        let text = full.into();
        let stable_prefix = text.clone();
        Self {
            session: None,
            utterance: None,
            revision: 1,
            source: SteerSource::VoiceFinal,
            text,
            stable_prefix,
            provisional_tail: String::new(),
            raw_transcript: None,
            delta: None,
            word_count: words,
            is_final: true,
            signal: SteerSignal::Speech,
            speech_onset_ms: None,
            timestamp: Utc::now(),
        }
    }

    pub fn text_partial(full: impl Into<String>, delta: impl Into<String>, words: usize) -> Self {
        let text = full.into();
        let provisional_tail = text.clone();
        Self {
            session: None,
            utterance: None,
            revision: 1,
            source: SteerSource::TextPartial,
            text,
            stable_prefix: String::new(),
            provisional_tail,
            raw_transcript: None,
            delta: Some(delta.into()),
            word_count: words,
            is_final: false,
            signal: SteerSignal::Speech,
            speech_onset_ms: None,
            timestamp: Utc::now(),
        }
    }

    pub fn text_final(full: impl Into<String>, words: usize) -> Self {
        let text = full.into();
        let stable_prefix = text.clone();
        Self {
            session: None,
            utterance: None,
            revision: 1,
            source: SteerSource::TextFinal,
            text,
            stable_prefix,
            provisional_tail: String::new(),
            raw_transcript: None,
            delta: None,
            word_count: words,
            is_final: true,
            signal: SteerSignal::Speech,
            speech_onset_ms: None,
            timestamp: Utc::now(),
        }
    }

    pub fn dom_change(diff: impl Into<String>) -> Self {
        let text = diff.into();
        let word_count = text.split_whitespace().count();
        Self {
            session: None,
            utterance: None,
            revision: 0,
            source: SteerSource::DomChange,
            text,
            stable_prefix: String::new(),
            provisional_tail: String::new(),
            raw_transcript: None,
            delta: None,
            word_count,
            is_final: false,
            signal: SteerSignal::Speech,
            speech_onset_ms: None,
            timestamp: Utc::now(),
        }
    }

    pub fn prepare_session(raw: impl Into<String>) -> Self {
        let raw_s = raw.into();
        let wc = raw_s.split_whitespace().count();
        Self {
            session: None,
            utterance: None,
            revision: 0,
            source: SteerSource::SystemRecovery,
            text: raw_s.clone(),
            stable_prefix: String::new(),
            provisional_tail: raw_s.clone(),
            raw_transcript: Some(raw_s),
            delta: None,
            word_count: wc,
            is_final: false,
            signal: SteerSignal::PrepareSession,
            speech_onset_ms: None,
            timestamp: Utc::now(),
        }
    }

    pub fn with_revision(mut self, revision: u64) -> Self {
        self.revision = revision;
        self
    }

    pub fn with_prefix_tail(
        mut self,
        stable_prefix: impl Into<String>,
        provisional_tail: impl Into<String>,
    ) -> Self {
        self.stable_prefix = stable_prefix.into();
        self.provisional_tail = provisional_tail.into();
        self
    }

    pub fn with_raw_transcript(mut self, raw: impl Into<String>) -> Self {
        self.raw_transcript = Some(raw.into());
        self
    }

    pub fn with_signal(mut self, signal: SteerSignal) -> Self {
        self.signal = signal;
        self
    }

    pub fn with_speech_onset_ms(mut self, onset_ms: u64) -> Self {
        self.speech_onset_ms = Some(onset_ms);
        self
    }

    /// Replaces only the provisional tail on an ASR correction while preserving any finalized prefix.
    pub fn apply_provisional_revision(&mut self, next_tail: &str, revision: u64, is_final: bool) {
        let tail = next_tail.trim();
        self.revision = revision.max(self.revision.saturating_add(1));
        self.is_final = is_final;
        if is_final {
            let merged = if self.stable_prefix.trim().is_empty() {
                tail.to_string()
            } else if tail.is_empty() {
                self.stable_prefix.trim().to_string()
            } else {
                format!("{} {}", self.stable_prefix.trim(), tail)
            };
            self.stable_prefix = merged.clone();
            self.provisional_tail.clear();
            self.text = merged;
        } else {
            self.provisional_tail = tail.to_string();
            self.text = if self.stable_prefix.trim().is_empty() {
                tail.to_string()
            } else if tail.is_empty() {
                self.stable_prefix.trim().to_string()
            } else {
                format!("{} {}", self.stable_prefix.trim(), tail)
            };
        }
        self.word_count = self.text.split_whitespace().count();
        self.timestamp = Utc::now();
    }

    pub fn priority(&self) -> ControlPriority {
        match self.signal {
            SteerSignal::Stop => ControlPriority::EmergencyStop,
            SteerSignal::Hold => ControlPriority::CorrectionOrHold,
            _ => match self.source {
                SteerSource::DomChange => ControlPriority::UiaUpdate,
                SteerSource::SystemRecovery => ControlPriority::CorrectionOrHold,
                _ => ControlPriority::CorrectionOrHold,
            },
        }
    }

    pub fn in_session(mut self, session: u64) -> Self {
        self.session = Some(session);
        self.utterance = Some(session);
        self
    }

    pub fn in_utterance(mut self, id: u64) -> Self {
        self.utterance = Some(id);
        self
    }

    pub fn extends(&self, earlier: &Self) -> bool {
        !earlier.is_final && self.utterance.is_some()
            && self.utterance == earlier.utterance && self.session == earlier.session
            && self.word_count > earlier.word_count
            && earlier.text.split_whitespace().zip(self.text.split_whitespace())
                .all(|(a, b)| a.eq_ignore_ascii_case(b))
    }

    pub fn is_user_intent(&self) -> bool {
        matches!(
            self.source,
            SteerSource::VoicePartial
                | SteerSource::VoiceFinal
                | SteerSource::TextPartial
                | SteerSource::TextFinal
        )
    }
}

/// Coordinates real-time mid-flight steers and instant emergency abort across UI, Voice, UIA, and Agent.
#[derive(Clone)]
pub struct SteeringHub {
    tx: broadcast::Sender<SteerEvent>,
    cancel_flag: Arc<AtomicBool>,
    cancel_epoch: Arc<AtomicU64>,
    cancel_notify: Arc<Notify>,
    paused_flag: Arc<AtomicBool>,
}

impl Default for SteeringHub {
    fn default() -> Self {
        Self::new()
    }
}

impl SteeringHub {
    pub fn new() -> Self {
        let (tx, _) = broadcast::channel(256);
        Self {
            tx,
            cancel_flag: Arc::new(AtomicBool::new(false)),
            cancel_epoch: Arc::new(AtomicU64::new(0)),
            cancel_notify: Arc::new(Notify::new()),
            paused_flag: Arc::new(AtomicBool::new(false)),
        }
    }

    pub fn subscribe(&self) -> broadcast::Receiver<SteerEvent> {
        self.tx.subscribe()
    }

    pub fn send(&self, event: SteerEvent) {
        let _ = self.tx.send(event);
    }

    pub fn reset_for_run(&self) {
        self.cancel_flag.store(false, Ordering::SeqCst);
        self.paused_flag.store(false, Ordering::SeqCst);
    }

    pub fn cancel_epoch(&self) -> u64 {
        self.cancel_epoch.load(Ordering::SeqCst)
    }

    pub fn request_cancel(&self) {
        self.cancel_epoch.fetch_add(1, Ordering::SeqCst);
        self.cancel_flag.store(true, Ordering::SeqCst);
        // ALWAYS wake all async waiters and broadcast receivers — even on repeated Stop clicks!
        self.cancel_notify.notify_waiters();
        let mut wake = SteerEvent::dom_change("");
        wake.source = SteerSource::SystemRecovery;
        wake.signal = SteerSignal::Stop;
        self.send(wake);
    }

    /// Resolves immediately if already cancelled, or the instant `request_cancel()` is called.
    pub async fn cancelled(&self) {
        loop {
            if self.is_cancelled() {
                return;
            }
            let notified = self.cancel_notify.notified();
            if self.is_cancelled() {
                return;
            }
            notified.await;
        }
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancel_flag.load(Ordering::SeqCst)
    }

    pub fn set_paused(&self, paused: bool) {
        self.paused_flag.store(paused, Ordering::SeqCst);
    }

    pub fn is_paused(&self) -> bool {
        self.paused_flag.load(Ordering::SeqCst)
    }

    pub fn cancel_handle(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.cancel_flag)
    }
}

#[test]
fn stop_wakes_waiters_and_invalidates_older_speech() {
    let hub = SteeringHub::new();
    let mut rx = hub.subscribe();
    let before = hub.cancel_epoch();
    hub.request_cancel();
    assert!(!rx.try_recv().unwrap().is_user_intent());
    hub.reset_for_run();
    assert!(!hub.is_cancelled());
    assert_ne!(before, hub.cancel_epoch());
}


#[test]
fn continuations_exclude_corrections_and_fresh_utterances() {
    let first = SteerEvent::voice_partial("Open YouTube and", "Open YouTube and", 3)
        .in_session(1).in_utterance(2);
    let more = SteerEvent::voice_final("open youtube and search", 4).in_session(1).in_utterance(2);
    assert!(more.extends(&first));
    assert!(!more.in_utterance(3).extends(&first));
    assert!(!SteerEvent::voice_final("Open Spotify and search", 4)
        .in_session(1).in_utterance(2).extends(&first));
}

#[test]
fn provisional_revision_replaces_tail_without_erasing_stable_prefix() {
    let mut ev = SteerEvent::voice_partial("Open YouTube", "Open YouTube", 2)
        .in_session(1)
        .in_utterance(4)
        .with_prefix_tail("Open YouTube.", "find Niko");
    ev.apply_provisional_revision("find Niko Omilana", 2, false);
    assert_eq!(ev.revision, 2);
    assert_eq!(ev.stable_prefix, "Open YouTube.");
    assert_eq!(ev.provisional_tail, "find Niko Omilana");
    assert_eq!(ev.text, "Open YouTube. find Niko Omilana");
    assert!(!ev.is_final);

    ev.apply_provisional_revision("find Niko Omilana's most popular video", 3, true);
    assert!(ev.is_final);
    assert!(ev.provisional_tail.is_empty());
    assert_eq!(ev.text, "Open YouTube. find Niko Omilana's most popular video");
    assert!(ControlPriority::EmergencyStop < ControlPriority::CorrectionOrHold);
    assert!(ControlPriority::DesktopExecution < ControlPriority::VisualCapture);
}
