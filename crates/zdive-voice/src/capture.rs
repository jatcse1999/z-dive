use crate::corrector::ContextSpeechCorrector;
use crate::ffi::TranscribeEngine;
use crate::resampler::Resampler16k;
use crate::ring::AudioRingBuffer;
use crate::silero::VadEngine;
use crate::speaker::{SpeakerProfile, SpeakerVerifier};
use crate::speech_out::SpeechFeedbackGuard;
use crate::steerer::{classify_speech_signal, IncrementalWordSteerer, SteerDecision};
use anyhow::{anyhow, Result};
use zdive_core::{SteerEvent, SteerSignal, SteeringHub, VoiceConfig};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use parking_lot::RwLock;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Default)]
pub struct VoiceUiState {
    pub ready: bool,
    pub listening: bool,
    pub mic_name: String,
    pub backend_label: String,
    pub partial_transcript: String,
    pub last_heard: String,
    pub rms_level: f32,
    pub waveform: [f32; 16],
    pub last_error: Option<String>,
}

enum VoiceCmd {
    Reload(VoiceConfig),
    StartListening,
    StopListening,
    SetDevice(Option<String>),
    Shutdown,
}

/// Enumerates all Windows WASAPI input microphones (deduplicated, with the system default listed first).
pub fn list_input_devices() -> Vec<String> {
    let host = cpal::default_host();
    let default_name = host
        .default_input_device()
        .and_then(|d| d.name().ok());
    let mut names = Vec::new();
    if let Some(ref def) = default_name {
        names.push(def.clone());
    }
    if let Ok(devs) = host.input_devices() {
        for d in devs {
            if let Ok(name) = d.name() {
                if !name.trim().is_empty() && !names.iter().any(|existing| existing == &name) {
                    names.push(name);
                }
            }
        }
    }
    names
}

fn select_input_device(preferred: Option<&str>) -> Result<cpal::Device> {
    let host = cpal::default_host();
    if let Some(target) = preferred.map(str::trim).filter(|s| !s.is_empty()) {
        if let Ok(devs) = host.input_devices() {
            for d in devs {
                if d.name().ok().as_deref() == Some(target) {
                    return Ok(d);
                }
            }
        }
        tracing::warn!(
            "Preferred microphone {:?} not found; falling back to system default",
            target
        );
    }
    host.default_input_device()
        .ok_or_else(|| anyhow!("no default microphone found"))
}

/// Manages true always-listening local WASAPI microphone capture, anti-aliased 16 kHz resampling,
/// Moonshine Medium / local streaming STT (`transcribe.dll`), pre-speech buffered VAD,
/// and live ~3-word mid-flight steering into `SteeringHub`.
#[derive(Clone)]
pub struct VoiceEngine {
    tx: mpsc::Sender<VoiceCmd>,
    ui_state: Arc<RwLock<VoiceUiState>>,
    listening_flag: Arc<AtomicBool>,
    corrector: ContextSpeechCorrector,
    speech_guard: SpeechFeedbackGuard,
}

impl VoiceEngine {
    pub fn start(cfg: VoiceConfig, hub: SteeringHub) -> Self {
        let (tx, rx) = mpsc::channel::<VoiceCmd>();
        let ui_state = Arc::new(RwLock::new(VoiceUiState {
            backend_label: "Initializing local STT...".into(),
            ..Default::default()
        }));
        let listening_flag = Arc::new(AtomicBool::new(false));
        let corrector = ContextSpeechCorrector::new();
        let speech_guard = SpeechFeedbackGuard::new(cfg.feedback_mode);

        let ui_bg = Arc::clone(&ui_state);
        let flag_bg = Arc::clone(&listening_flag);
        let corr_bg = corrector.clone();
        let guard_bg = speech_guard.clone();
        std::thread::Builder::new()
            .name("zdive-voice-worker".into())
            .spawn(move || {
                run_voice_worker(cfg, hub, rx, ui_bg, flag_bg, corr_bg, guard_bg);
            })
            .ok();

        Self {
            tx,
            ui_state,
            listening_flag,
            corrector,
            speech_guard,
        }
    }

    pub fn corrector(&self) -> &ContextSpeechCorrector {
        &self.corrector
    }

    pub fn speech_guard(&self) -> &SpeechFeedbackGuard {
        &self.speech_guard
    }

    pub fn reload(&self, config: VoiceConfig) {
        let _ = self.tx.send(VoiceCmd::Reload(config));
    }

    pub fn start_listening(&self) {
        self.listening_flag.store(true, Ordering::SeqCst);
        let _ = self.tx.send(VoiceCmd::StartListening);
    }

    pub fn stop_listening(&self) {
        self.listening_flag.store(false, Ordering::SeqCst);
        let _ = self.tx.send(VoiceCmd::StopListening);
    }

    /// Preserve the current listening state when selecting an input device.
    pub fn set_input_device(&self, device_name: Option<String>) {
        let _ = self.tx.send(VoiceCmd::SetDevice(device_name));
    }

    pub fn toggle_listening(&self) -> bool {
        if self.is_listening() {
            self.stop_listening();
            false
        } else {
            self.start_listening();
            true
        }
    }

    pub fn is_listening(&self) -> bool {
        self.listening_flag.load(Ordering::SeqCst)
    }

    pub fn ui_state(&self) -> VoiceUiState {
        self.ui_state.read().clone()
    }

    pub fn shutdown(&self) {
        self.listening_flag.store(false, Ordering::SeqCst);
        let _ = self.tx.send(VoiceCmd::Shutdown);
    }
}

fn run_voice_worker(
    cfg: VoiceConfig,
    hub: SteeringHub,
    cmd_rx: mpsc::Receiver<VoiceCmd>,
    ui: Arc<RwLock<VoiceUiState>>,
    listening_flag: Arc<AtomicBool>,
    corrector: ContextSpeechCorrector,
    speech_guard: SpeechFeedbackGuard,
) {
    let mut cfg = cfg;
    loop {
        let Some(next) =
            run_with_config(&cfg, &hub, &cmd_rx, &ui, &listening_flag, &corrector, &speech_guard)
        else {
            break;
        };
        cfg = next;
    }
}

fn run_with_config(
    cfg: &VoiceConfig,
    hub: &SteeringHub,
    cmd_rx: &mpsc::Receiver<VoiceCmd>,
    ui: &Arc<RwLock<VoiceUiState>>,
    listening_flag: &Arc<AtomicBool>,
    corrector: &ContextSpeechCorrector,
    speech_guard: &SpeechFeedbackGuard,
) -> Option<VoiceConfig> {
    speech_guard.set_mode(cfg.feedback_mode);
    let profile = SpeakerProfile::load(&SpeakerProfile::default_path());
    let speaker_verifier = SpeakerVerifier::new(
        cfg.speaker_filter_enabled,
        cfg.speaker_threshold,
        profile,
    );
    let mut engine: Option<TranscribeEngine> = None;
    if cfg.enabled {
        match TranscribeEngine::load(
            Path::new(&cfg.transcribe_dll_path),
            Path::new(&cfg.stt_model_path),
            cfg.n_threads,
            cfg.use_vulkan,
            &cfg.language,
        ) {
            Ok(eng) => {
                let label = format!("{} (transcribe.cpp {})", eng.model_label(), eng.version());
                tracing::info!("Local STT ready: {}", label);
                let mut st = ui.write();
                st.ready = true;
                st.backend_label = label;
                st.last_error = None;
                engine = Some(eng);
            }
            Err(e) => {
                tracing::warn!("Local STT unavailable (text steering still active): {e:#}");
                let mut st = ui.write();
                st.ready = false;
                st.backend_label = "Text mode (local STT model/DLL unavailable)".into();
                st.last_error = Some(format!("{e:#}"));
            }
        }
    } else {
        let mut st = ui.write();
        st.backend_label = "Voice disabled in settings".into();
    }

    let mut steerer = IncrementalWordSteerer::new(cfg.steer_word_stride);
    let mut vad = VadEngine::load_or_fallback(
        Path::new(&cfg.vad_model_path),
        cfg.vad_silence_ms.clamp(380, 1100),
        32,
    );

    let mut selected_device: Option<String> = cfg.input_device.clone();

    // Auto-start true always-listening mode as soon as local STT is ready!
    if engine.is_some() && cfg.always_listening {
        listening_flag.store(true, Ordering::SeqCst);
    }

    loop {
        if listening_flag.load(Ordering::SeqCst) {
            let Some(ref mut stt) = engine else {
                listening_flag.store(false, Ordering::SeqCst);
                continue;
            };

            steerer.reset();
            vad.reset();
            {
                let mut st = ui.write();
                st.listening = true;
                st.partial_transcript.clear();
                st.last_error = None;
            }

            let res = run_continuous_listening(
                stt,
                &mut steerer,
                &mut vad,
                &hub,
                &ui,
                &listening_flag,
                &cmd_rx,
                &mut selected_device,
                cfg.contextual_correction,
                corrector,
                &speaker_verifier,
                speech_guard,
            );

            stt.reset();
            match res {
                Ok(ListenExit::Reload(cfg)) => return Some(cfg),
                Ok(ListenExit::Shutdown) => {
                    let mut st = ui.write();
                    st.listening = false;
                    st.rms_level = 0.0;
                    st.waveform = [0.0; 16];
                    break;
                }
                Ok(ListenExit::SwitchDevice) => {
                    // Immediately re-enter the loop with the newly selected microphone!
                    continue;
                }
                Ok(ListenExit::Muted) => {
                    let mut st = ui.write();
                    st.listening = false;
                    st.rms_level = 0.0;
                    st.waveform = [0.0; 16];
                }
                Err(e) => {
                    tracing::error!("Always-listening mic stream error: {e:#}");
                    {
                        let mut st = ui.write();
                        st.listening = false;
                        st.rms_level = 0.0;
                        st.waveform = [0.0; 16];
                        st.last_error = Some(format!("Mic error: {e:#}"));
                    }
                    // If user did not mute, retry cleanly after a short backoff (e.g. USB mic reconnect)
                    if listening_flag.load(Ordering::SeqCst) {
                        std::thread::sleep(Duration::from_secs(2));
                    }
                }
            }
            continue;
        }

        // Idle / muted: block on commands with 0% CPU usage
        match cmd_rx.recv() {
            Ok(VoiceCmd::Reload(cfg)) => return Some(cfg),
            Ok(VoiceCmd::Shutdown) | Err(_) => break,
            Ok(VoiceCmd::StartListening) => {
                if engine.is_some() {
                    listening_flag.store(true, Ordering::SeqCst);
                } else {
                    listening_flag.store(false, Ordering::SeqCst);
                }
            }
            Ok(VoiceCmd::SetDevice(dev)) => {
                selected_device = dev;
            }
            Ok(VoiceCmd::StopListening) => {
                listening_flag.store(false, Ordering::SeqCst);
                let mut st = ui.write();
                st.listening = false;
                st.rms_level = 0.0;
                st.waveform = [0.0; 16];
            }
        }
    }
    None
}

enum ListenExit {
    Reload(VoiceConfig),
    Muted,
    SwitchDevice,
    Shutdown,
}

/// Always use Windows WASAPI's native `default_input_config()` (e.g. 44.1 kHz or 48 kHz)
/// and resample cleanly with `Resampler16k`. Never override rate/channels on WASAPI shared mode!
fn open_default_input_config(
    device: &cpal::Device,
) -> Result<(cpal::StreamConfig, cpal::SampleFormat)> {
    let def = device.default_input_config()?;
    let fmt = def.sample_format();
    Ok((def.into(), fmt))
}

fn build_resampled_input_stream(
    device: &cpal::Device,
    stream_cfg: &cpal::StreamConfig,
    sample_fmt: cpal::SampleFormat,
    pcm_tx: mpsc::SyncSender<Vec<f32>>,
) -> Result<cpal::Stream> {
    let src_rate = stream_cfg.sample_rate.0;
    let channels = stream_cfg.channels as usize;
    let err_fn = |err| tracing::warn!("cpal audio input error: {err}");

    let stream = match sample_fmt {
        cpal::SampleFormat::F32 => {
            let mut resampler = Resampler16k::new(src_rate, channels);
            device.build_input_stream(
                stream_cfg,
                move |data: &[f32], _| {
                    let mono16 = resampler.push_interleaved(data);
                    if !mono16.is_empty() {
                        let _ = pcm_tx.try_send(mono16);
                    }
                },
                err_fn,
                None,
            )?
        }
        cpal::SampleFormat::I16 => {
            let mut resampler = Resampler16k::new(src_rate, channels);
            device.build_input_stream(
                stream_cfg,
                move |data: &[i16], _| {
                    let f32s: Vec<f32> = data.iter().map(|&s| s as f32 / 32768.0).collect();
                    let mono16 = resampler.push_interleaved(&f32s);
                    if !mono16.is_empty() {
                        let _ = pcm_tx.try_send(mono16);
                    }
                },
                err_fn,
                None,
            )?
        }
        cpal::SampleFormat::U16 => {
            let mut resampler = Resampler16k::new(src_rate, channels);
            device.build_input_stream(
                stream_cfg,
                move |data: &[u16], _| {
                    let f32s: Vec<f32> = data
                        .iter()
                        .map(|&s| (s as f32 - 32768.0) / 32768.0)
                        .collect();
                    let mono16 = resampler.push_interleaved(&f32s);
                    if !mono16.is_empty() {
                        let _ = pcm_tx.try_send(mono16);
                    }
                },
                err_fn,
                None,
            )?
        }
        other => return Err(anyhow!("unsupported mic sample format {:?}", other)),
    };
    Ok(stream)
}

/// Runs ONE continuous always-listening mic session across unlimited utterances until muted, device-switched, or shutdown.
#[allow(clippy::too_many_arguments)]
fn run_continuous_listening(
    stt: &mut TranscribeEngine,
    steerer: &mut IncrementalWordSteerer,
    vad: &mut VadEngine,
    hub: &SteeringHub,
    ui: &Arc<RwLock<VoiceUiState>>,
    listening_flag: &Arc<AtomicBool>,
    cmd_rx: &mpsc::Receiver<VoiceCmd>,
    selected_device: &mut Option<String>,
    contextual_correction: bool,
    corrector: &ContextSpeechCorrector,
    speaker_verifier: &SpeakerVerifier,
    speech_guard: &SpeechFeedbackGuard,
) -> Result<ListenExit> {
    let device = select_input_device(selected_device.as_deref())?;
    let dev_name = device.name().unwrap_or_else(|_| "Default Mic".into());
    let (stream_cfg, sample_fmt) = open_default_input_config(&device)?;
    let src_rate = stream_cfg.sample_rate.0;
    let channels = stream_cfg.channels as usize;

    tracing::info!(
        "Always-listening mic started: {} ({}Hz, {}ch, {:?})",
        dev_name,
        src_rate,
        channels,
        sample_fmt
    );
    ui.write().mic_name = dev_name;

    let (pcm_tx, pcm_rx) = mpsc::sync_channel::<Vec<f32>>(128);
    let stream = build_resampled_input_stream(&device, &stream_cfg, sample_fmt, pcm_tx)?;
    stream.play()?;

    let mut acc: Vec<f32> = Vec::with_capacity(4096);
    // Ephemeral timestamped ring buffer (~1.5s) replays only unconsumed frames across barge-in boundaries
    let mut ring = AudioRingBuffer::new(48);
    let mut utterance_pcm: Vec<f32> = Vec::with_capacity(16_000);
    let session_clock = Instant::now();
    let session = crate::steerer::next_session();
    let mut utterance = session;
    let mut utterance_onset_ms: Option<u64> = None;
    let mut sent_partial = String::new();
    let mut speech_epoch = hub.cancel_epoch();
    let mut stream_active = false;
    let mut last_partial = String::new();
    let mut speech_frames = 0usize;
    let mut quiet_frames = 0usize;
    let mut exit_reason = ListenExit::Muted;
    let silence_limit = vad.silence_limit_frames();

    while listening_flag.load(Ordering::SeqCst) {
        let mut switch_now = false;
        while let Ok(c) = cmd_rx.try_recv() {
            match c {
                VoiceCmd::Reload(cfg) => return Ok(ListenExit::Reload(cfg)),
                VoiceCmd::Shutdown => {
                    exit_reason = ListenExit::Shutdown;
                    listening_flag.store(false, Ordering::SeqCst);
                }
                VoiceCmd::StopListening => {
                    exit_reason = ListenExit::Muted;
                    listening_flag.store(false, Ordering::SeqCst);
                }
                VoiceCmd::SetDevice(dev) => {
                    *selected_device = dev;
                    exit_reason = ListenExit::SwitchDevice;
                    switch_now = true;
                }
                VoiceCmd::StartListening => {}
            }
        }
        if switch_now || !listening_flag.load(Ordering::SeqCst) {
            break;
        }

        let chunk = match pcm_rx.recv_timeout(Duration::from_millis(35)) {
            Ok(c) => c,
            Err(mpsc::RecvTimeoutError::Timeout) => continue,
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        };

        acc.extend_from_slice(&chunk);
        while acc.len() >= 512 {
            let frame: Vec<f32> = acc.drain(..512).collect();
            let (voiced, rms, _prob, ended) = vad.process(&frame);
            let now_ms = session_clock.elapsed().as_millis() as u64;
            let frame_seq = ring.push(now_ms, rms, voiced, frame.clone());

            {
                let mut st = ui.write();
                st.rms_level = rms;
                st.waveform.rotate_left(1);
                st.waveform[15] = (rms * 32.0).clamp(0.06, 1.0);
            }

            if !stream_active {
                if voiced {
                    // Cancel any active spoken feedback immediately on user barge-in!
                    speech_guard.cancel_on_barge_in();
                    stt.begin_stream()?;
                    stream_active = true;
                    utterance = crate::steerer::next_session();
                    utterance_onset_ms = Some(now_ms);
                    utterance_pcm.clear();
                    sent_partial.clear();
                    speech_epoch = hub.cancel_epoch();
                    steerer.reset();
                    last_partial.clear();
                    speech_frames = 0;
                    quiet_frames = 0;

                    // Replay ONLY unconsumed ring frames (up to 14 frames / ~448ms) so opening
                    // interruption syllables ("no, Ahmed") are never clipped or double-fed!
                    let lead = ring.take_unconsumed_pcm(14);
                    if !lead.is_empty() {
                        if utterance_pcm.len() < 48_000 {
                            utterance_pcm.extend_from_slice(&lead);
                        }
                        let _ = stt.feed_voiced(&lead, true);
                        // Current frame was included in `lead`, skip feeding it twice!
                        speech_frames += 1;
                        quiet_frames = 0;
                        continue;
                    }
                } else {
                    continue;
                }
            }

            speech_frames += 1;
            if voiced {
                quiet_frames = 0;
            } else {
                quiet_frames += 1;
            }
            ring.mark_consumed(frame_seq);
            if voiced && utterance_pcm.len() < 48_000 {
                utterance_pcm.extend_from_slice(&frame);
            }

            // Feed clean un-distorted 16kHz PCM directly to local STT (Moonshine's CMVN frontend
            // and Nemotron's log-mel frontend handle low-RMS mics cleanly without pumping AGC).
            if let Ok(text) = stt.feed_voiced(&frame, voiced) {
                let trimmed = text.trim();
                if !trimmed.is_empty() && trimmed != last_partial {
                    last_partial = trimmed.to_string();
                    ui.write().partial_transcript = last_partial.clone();

                    // Instant voice abort command while an agent task is running (bypasses speaker & echo filters)
                    if is_cancel_command(&last_partial) {
                        tracing::info!("Voice cancel keyword detected: {:?}", last_partial);
                        hub.request_cancel();
                    } else if speech_guard.is_likely_self_echo(&last_partial, false) {
                        // Ignore our own spoken playback echo
                    } else if speech_epoch != hub.cancel_epoch() {
                        // Discard the rest of an utterance interrupted by Stop.
                    } else {
                        let corrected_out = if contextual_correction {
                            corrector.correct(&last_partial)
                        } else {
                            crate::corrector::CorrectionOutcome {
                                raw_transcript: last_partial.clone(),
                                corrected: last_partial.clone(),
                                applied_replacements: Vec::new(),
                            }
                        };
                        loop {
                            let (decision, signal) =
                                steerer.on_partial_adaptive(&corrected_out.corrected, false);
                            match decision {
                                SteerDecision::Stop { .. } => {
                                    hub.request_cancel();
                                    break;
                                }
                                SteerDecision::Hold { raw } => {
                                    hub.set_paused(true);
                                    let mut ev = SteerEvent::voice_partial(raw.clone(), raw, 1)
                                        .in_session(session)
                                        .in_utterance(utterance)
                                        .with_revision(steerer.revision())
                                        .with_signal(SteerSignal::Hold)
                                        .with_raw_transcript(corrected_out.raw_transcript.clone());
                                    if let Some(onset) = utterance_onset_ms {
                                        ev = ev.with_speech_onset_ms(onset);
                                    }
                                    hub.send(ev);
                                    break;
                                }
                                SteerDecision::PrepareSession { raw } => {
                                    let mut ev = SteerEvent::prepare_session(raw)
                                        .in_session(session)
                                        .in_utterance(utterance);
                                    if let Some(onset) = utterance_onset_ms {
                                        ev = ev.with_speech_onset_ms(onset);
                                    }
                                    hub.send(ev);
                                    break;
                                }
                                SteerDecision::EmitPartial {
                                    full,
                                    delta,
                                    word_count,
                                    ..
                                } => {
                                    tracing::info!(
                                        "Voice steer ({} words, {:?}): full={:?} delta={:?}",
                                        word_count,
                                        signal,
                                        full,
                                        delta
                                    );
                                    sent_partial = full.clone();
                                    let mut ev = SteerEvent::voice_partial(full, delta, word_count)
                                        .in_session(session)
                                        .in_utterance(utterance)
                                        .with_revision(steerer.revision())
                                        .with_signal(signal)
                                        .with_raw_transcript(corrected_out.raw_transcript.clone());
                                    if let Some(onset) = utterance_onset_ms {
                                        ev = ev.with_speech_onset_ms(onset);
                                    }
                                    hub.send(ev);
                                }
                                SteerDecision::None | SteerDecision::Finalize { .. } => break,
                            }
                        }
                    }
                }
            }

            // Wall-clock gaps between recognizer updates are not pauses. On a
            // loaded CPU, several voiced frames can share the same transcript.
            let vad_done = ended || quiet_frames >= silence_limit;
            let max_len = speech_frames >= 900;
            if vad_done || max_len {
                let final_text = stt.finalize().unwrap_or_else(|_| last_partial.clone());
                let chosen_raw = if final_text.trim().is_empty() {
                    last_partial.trim().to_string()
                } else {
                    final_text.trim().to_string()
                };

                if !chosen_raw.is_empty() && !is_filler_noise(&chosen_raw) {
                    let is_stop = is_cancel_command(&chosen_raw);
                    let spk = speaker_verifier.verify(&utterance_pcm, is_stop);
                    let echo = speech_guard.is_likely_self_echo(&chosen_raw, is_stop);
                    let corr = if contextual_correction {
                        corrector.correct(&chosen_raw)
                    } else {
                        crate::corrector::CorrectionOutcome {
                            raw_transcript: chosen_raw.clone(),
                            corrected: chosen_raw.clone(),
                            applied_replacements: Vec::new(),
                        }
                    };
                    let chosen = corr.corrected;
                    tracing::info!(
                        "Voice utterance finalized: {:?} (speaker={:?}, echo={})",
                        chosen,
                        spk,
                        echo
                    );
                    {
                        let mut st = ui.write();
                        st.last_heard = chosen.clone();
                        st.partial_transcript.clear();
                    }
                    if is_stop {
                        hub.request_cancel();
                    } else if echo || !spk.should_accept_for_capture() {
                        tracing::debug!("Ignored utterance (echo={} speaker={:?})", echo, spk);
                    } else if speech_epoch != hub.cancel_epoch()
                        || same_transcript(&chosen, &sent_partial)
                    {
                        // Stop must also suppress a late confirmation after cancellation.
                    } else if let SteerDecision::Finalize {
                        full, word_count, ..
                    } = steerer.on_final(&chosen)
                    {
                        let sig = classify_speech_signal(&full);
                        let mut ev = SteerEvent::voice_final(full, word_count)
                            .in_session(session)
                            .in_utterance(utterance)
                            .with_revision(steerer.revision() + 1)
                            .with_signal(sig)
                            .with_raw_transcript(corr.raw_transcript);
                        if let Some(onset) = utterance_onset_ms {
                            ev = ev.with_speech_onset_ms(onset);
                        }
                        hub.send(ev);
                    }
                } else {
                    ui.write().partial_transcript.clear();
                }

                // Reset ONLY this utterance and STAY ALWAYS LISTENING!
                stt.reset();
                steerer.reset();
                vad.reset_utterance();
                utterance_pcm.clear();
                utterance_onset_ms = None;
                last_partial.clear();
                stream_active = false;
                speech_frames = 0;
                quiet_frames = 0;
            }
        }
    }

    drop(stream);
    Ok(exit_reason)
}

fn is_cancel_command(text: &str) -> bool {
    let clean: String = text
        .chars()
        .filter(|c| c.is_alphanumeric() || c.is_whitespace())
        .collect::<String>()
        .trim()
        .to_ascii_lowercase();
    matches!(clean.as_str(), "stop" | "cancel" | "abort" | "stop now" | "cancel that")
}

fn same_transcript(a: &str, b: &str) -> bool {
    let normalized = |s: &str| s.trim().trim_end_matches(['.', '?', '!', ',']).to_lowercase();
    normalized(a) == normalized(b)
}

#[test]
fn confirmation_and_stray_speech_do_not_redirect_a_command() {
    assert!(same_transcript("Like this video.", "like this video"));
    assert!(!same_transcript("play this video", "pause this video"));
    assert!(is_filler_noise("I."));
    assert!(is_filler_noise("Uh, can you"));
    assert!(is_filler_noise("And you know"));
    assert!(!is_filler_noise("Pause."));
    assert!(!is_filler_noise("Open Google Docs"));
}

fn is_filler_noise(text: &str) -> bool {
    !crate::steerer::has_actionable_text(text)
}

/// Live diagnostic probe for `zdive test-mic`: opens default WASAPI input, records `duration_ms`,
/// resamples to 16 kHz, and reports device info, sample count, ambient/peak RMS, and Silero neural VAD probabilities.
pub fn probe_microphone(duration_ms: u64) -> Result<String> {
    let cfg = zdive_core::VoiceConfig::default();
    let host = cpal::default_host();
    let device = host
        .default_input_device()
        .ok_or_else(|| anyhow!("no default microphone found"))?;
    let dev_name = device.name().unwrap_or_else(|_| "Default Mic".into());
    let (stream_cfg, sample_fmt) = open_default_input_config(&device)?;
    let (pcm_tx, pcm_rx) = mpsc::sync_channel::<Vec<f32>>(256);
    let stream = build_resampled_input_stream(&device, &stream_cfg, sample_fmt, pcm_tx)?;
    stream.play()?;

    let mut vad = VadEngine::load_or_fallback(Path::new(&cfg.vad_model_path), 512, 32);
    let mut acc = Vec::new();
    let mut total_samples = 0usize;
    let mut peak_rms = 0.0f32;
    let mut min_rms = f32::MAX;
    let mut peak_prob = 0.0f32;
    let mut voiced_frames = 0usize;
    let mut total_frames = 0usize;
    let started = Instant::now();
    let target = Duration::from_millis(duration_ms.max(300));

    while started.elapsed() < target {
        if let Ok(chunk) = pcm_rx.recv_timeout(Duration::from_millis(40)) {
            total_samples += chunk.len();
            acc.extend_from_slice(&chunk);
            while acc.len() >= 512 {
                let frame: Vec<f32> = acc.drain(..512).collect();
                let (voiced, rms, prob, _) = vad.process(&frame);
                peak_rms = peak_rms.max(rms);
                min_rms = min_rms.min(rms);
                peak_prob = peak_prob.max(prob);
                if voiced {
                    voiced_frames += 1;
                }
                total_frames += 1;
            }
        }
    }
    drop(stream);

    Ok(format!(
        "Device: {} | Native: {}Hz {}ch {:?} | VAD: {} | 16kHz samples: {} ({} frames) | min_rms={:.5} peak_rms={:.5} | peak_speech_prob={:.3} | voiced_frames={}/{}",
        dev_name,
        stream_cfg.sample_rate.0,
        stream_cfg.channels,
        sample_fmt,
        vad.label(),
        total_samples,
        total_frames,
        if min_rms == f32::MAX { 0.0 } else { min_rms },
        peak_rms,
        peak_prob,
        voiced_frames,
        total_frames
    ))
}
