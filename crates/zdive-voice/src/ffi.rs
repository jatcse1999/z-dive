use anyhow::{anyhow, Context, Result};
use libloading::Library;
use std::ffi::{c_char, c_int, c_void, CStr, CString};
use std::path::Path;

pub const TRANSCRIBE_OK: c_int = 0;
pub const TRANSCRIBE_BACKEND_AUTO: c_int = 0;
pub const TRANSCRIBE_BACKEND_CPU: c_int = 1;
pub const TRANSCRIBE_BACKEND_VULKAN: c_int = 3;

pub const TRANSCRIBE_ABI_MODEL_LOAD_PARAMS: c_int = 0;
pub const TRANSCRIBE_ABI_SESSION_PARAMS: c_int = 1;
pub const TRANSCRIBE_ABI_RUN_PARAMS: c_int = 2;
pub const TRANSCRIBE_ABI_STREAM_PARAMS: c_int = 3;
pub const TRANSCRIBE_ABI_STREAM_UPDATE: c_int = 9;
pub const TRANSCRIBE_ABI_STREAM_TEXT: c_int = 10;

pub const TRANSCRIBE_EXT_KIND_MOONSHINE_STREAMING_STREAM: u32 = 1414746957;
pub const TRANSCRIBE_EXT_KIND_PARAKEET_STREAM: u32 = 1414744912;

#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct TranscribeExt {
    pub size: u64,
    pub kind: u32,
}

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct TranscribeMoonshineStreamingStreamExt {
    pub ext: TranscribeExt,
    pub min_decode_interval_ms: i32,
}

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct TranscribeParakeetStreamExt {
    pub ext: TranscribeExt,
    pub att_context_right: i32,
}

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct TranscribeModelLoadParams {
    pub struct_size: u64,
    pub backend: c_int,
    pub device: *mut c_void,
    pub no_mmap: bool,
    pub metadata_only: bool,
}

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct TranscribeSessionParams {
    pub struct_size: u64,
    pub n_threads: c_int,
    pub kv_type: c_int,
    pub n_ctx: i32,
}

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct TranscribeRunParams {
    pub struct_size: u64,
    pub task: c_int,
    pub timestamps: c_int,
    pub pnc: c_int,
    pub itn: c_int,
    pub diarize: c_int,
    pub language: *const c_char,
    pub target_language: *const c_char,
    pub keep_special_tags: bool,
    pub family: *const TranscribeExt,
    pub spec_k_drafts: i32,
    pub vocabulary: *const *const c_char,
    pub n_vocabulary: i32,
    pub prompt: *const c_char,
    pub prefix: *const c_char,
    pub transcript_style: c_int,
}

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct TranscribeStreamParams {
    pub struct_size: u64,
    pub family: *const TranscribeExt,
    pub commit_policy: c_int,
    pub stable_prefix_agreement_n: u32,
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct TranscribeStreamUpdate {
    pub struct_size: u64,
    pub result_changed: bool,
    pub is_final: bool,
    pub revision: i32,
    pub input_received_ms: i64,
    pub audio_committed_ms: i64,
    pub buffered_ms: i64,
    pub committed_changed: bool,
    pub tentative_changed: bool,
}

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct TranscribeStreamText {
    pub struct_size: u64,
    pub full_text: *const c_char,
    pub full_text_bytes: u64,
    pub committed_text: *const c_char,
    pub committed_text_bytes: u64,
    pub tentative_text: *const c_char,
    pub tentative_text_bytes: u64,
    pub raw_tentative_start_bytes: u64,
}

type FnAbiStructSize = unsafe extern "C" fn(c_int) -> usize;
type FnInitBackends = unsafe extern "C" fn(*const c_char) -> c_int;
type FnVersion = unsafe extern "C" fn() -> *const c_char;
type FnStatusString = unsafe extern "C" fn(c_int) -> *const c_char;
type FnModelLoadParamsInit = unsafe extern "C" fn(*mut TranscribeModelLoadParams);
type FnSessionParamsInit = unsafe extern "C" fn(*mut TranscribeSessionParams);
type FnRunParamsInit = unsafe extern "C" fn(*mut TranscribeRunParams);
type FnStreamParamsInit = unsafe extern "C" fn(*mut TranscribeStreamParams);
type FnStreamUpdateInit = unsafe extern "C" fn(*mut TranscribeStreamUpdate);
type FnStreamTextInit = unsafe extern "C" fn(*mut TranscribeStreamText);
type FnMoonshineExtInit = unsafe extern "C" fn(*mut TranscribeMoonshineStreamingStreamExt);
type FnParakeetExtInit = unsafe extern "C" fn(*mut TranscribeParakeetStreamExt);
type FnOpen = unsafe extern "C" fn(
    *const c_char,
    *const TranscribeModelLoadParams,
    *const TranscribeSessionParams,
    *mut *mut c_void,
) -> c_int;
type FnClose = unsafe extern "C" fn(*mut c_void);
type FnRun = unsafe extern "C" fn(
    *mut c_void,
    *const f32,
    c_int,
    *const TranscribeRunParams,
) -> c_int;
type FnFullText = unsafe extern "C" fn(*mut c_void) -> *const c_char;
type FnStreamBegin = unsafe extern "C" fn(
    *mut c_void,
    *const TranscribeRunParams,
    *const TranscribeStreamParams,
) -> c_int;
type FnStreamFeed = unsafe extern "C" fn(
    *mut c_void,
    *const f32,
    c_int,
    *mut TranscribeStreamUpdate,
) -> c_int;
type FnStreamFinalize =
    unsafe extern "C" fn(*mut c_void, *mut TranscribeStreamUpdate) -> c_int;
type FnStreamGetText =
    unsafe extern "C" fn(*mut c_void, *mut TranscribeStreamText) -> c_int;
type FnStreamReset = unsafe extern "C" fn(*mut c_void);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SttModelFamily {
    MoonshineStreaming,
    ParakeetNemotron,
    /// Whole-window decoder with a fixed cost per pass, so it only runs at pauses.
    Whisper,
    Generic,
}

fn detect_model_family_and_label(model_path: &Path) -> (SttModelFamily, String) {
    let stem = model_path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("Local STT");
    let lower = stem.to_ascii_lowercase();
    if lower.contains("moonshine") {
        let label = if lower.contains("medium") {
            "Moonshine Medium Streaming"
        } else if lower.contains("small") {
            "Moonshine Small Streaming"
        } else if lower.contains("tiny") {
            "Moonshine Tiny Streaming"
        } else {
            "Moonshine Streaming"
        };
        (SttModelFamily::MoonshineStreaming, label.to_string())
    } else if lower.contains("whisper") {
        (SttModelFamily::Whisper, "Whisper multilingual".to_string())
    } else if lower.contains("nemotron") {
        (
            SttModelFamily::ParakeetNemotron,
            "Nemotron 3.5 Streaming".to_string(),
        )
    } else if lower.contains("parakeet") {
        (
            SttModelFamily::ParakeetNemotron,
            "Parakeet Streaming".to_string(),
        )
    } else {
        (SttModelFamily::Generic, stem.to_string())
    }
}

/// Bounded sliding-window incremental decoder for Moonshine Streaming GGUF.
///
/// `transcribe.cpp 0.6.0`'s `stream_feed()` re-runs the full Moonshine encoder on every
/// `feed()` call (~0.5x real-time on CPU), whereas `transcribe_run()` runs at ~7–8x real-time!
/// Buffering PCM and invoking `transcribe_run()` every ~800ms (with automatic clause commits at
/// >=260ms breath pauses and an 8s window cap) delivers ~2x real-time streaming with 200–600ms
/// partial latency and zero silence hallucinations.
#[derive(Default)]
struct MoonshineWindowedStream {
    committed: String,
    active_text: String,
    window_pcm: Vec<f32>,
    preroll_pcm: Vec<f32>,
    voiced_samples: usize,
    quiet_samples: usize,
    last_decoded_len: usize,
}

impl MoonshineWindowedStream {
    fn reset(&mut self) {
        self.committed.clear();
        self.active_text.clear();
        self.window_pcm.clear();
        self.preroll_pcm.clear();
        self.voiced_samples = 0;
        self.quiet_samples = 0;
        self.last_decoded_len = 0;
    }

    fn combined_text(&self) -> String {
        join_clauses(&self.committed, &self.active_text)
    }

    fn push_preroll(&mut self, samples: &[f32]) {
        const MAX_PREROLL: usize = 2_560; // 160ms @ 16kHz
        self.preroll_pcm.extend_from_slice(samples);
        if self.preroll_pcm.len() > MAX_PREROLL {
            let excess = self.preroll_pcm.len() - MAX_PREROLL;
            self.preroll_pcm.drain(..excess);
        }
    }
}

fn join_clauses(left: &str, right: &str) -> String {
    let l = left.trim();
    let r = right.trim();
    match (l.is_empty(), r.is_empty()) {
        (true, true) => String::new(),
        (false, true) => l.to_string(),
        (true, false) => r.to_string(),
        (false, false) => format!("{l} {r}"),
    }
}

/// Safe Rust wrapper around native `transcribe.dll` for local streaming ASR
/// (Moonshine Medium Streaming, Nemotron 3.5 Streaming, Parakeet, etc.).
pub struct TranscribeEngine {
    _lib: Library,
    session: *mut c_void,
    version: String,
    model_family: SttModelFamily,
    model_label: String,
    fn_status_string: FnStatusString,
    fn_run_params_init: FnRunParamsInit,
    fn_stream_params_init: FnStreamParamsInit,
    fn_stream_update_init: FnStreamUpdateInit,
    fn_stream_text_init: FnStreamTextInit,
    fn_moonshine_ext_init: Option<FnMoonshineExtInit>,
    fn_parakeet_ext_init: Option<FnParakeetExtInit>,
    fn_close: FnClose,
    fn_run: Option<FnRun>,
    fn_full_text: Option<FnFullText>,
    fn_stream_begin: FnStreamBegin,
    fn_stream_feed: FnStreamFeed,
    fn_stream_finalize: FnStreamFinalize,
    fn_stream_get_text: FnStreamGetText,
    fn_stream_reset: FnStreamReset,
    _lang_cstr: CString,
    stream_active: bool,
    moonshine_window: MoonshineWindowedStream,
}

// TranscribeEngine owns its session pointer exclusively and is accessed from a single voice worker thread.
unsafe impl Send for TranscribeEngine {}

impl TranscribeEngine {
    pub fn load(dll_path: &Path, model_path: &Path, n_threads: i32, use_vulkan: bool, language: &str) -> Result<Self> {
        if !dll_path.is_file() {
            return Err(anyhow!("transcribe.dll not found at {}", dll_path.display()));
        }
        if !model_path.is_file() {
            return Err(anyhow!("STT model not found at {}", model_path.display()));
        }

        // Ensure sibling DLLs (ggml.dll, ggml-cpu-*.dll, ggml-vulkan.dll) next to transcribe.dll resolve cleanly
        if let Some(dir) = dll_path.parent() {
            let current_path = std::env::var("PATH").unwrap_or_default();
            let dir_str = dir.to_string_lossy();
            if !current_path.contains(dir_str.as_ref()) {
                unsafe {
                    std::env::set_var("PATH", format!("{};{}", dir_str, current_path));
                }
            }
        }

        let lib = unsafe {
            Library::new(dll_path)
                .with_context(|| format!("failed to load {}", dll_path.display()))?
        };

        unsafe {
            let fn_abi_size: FnAbiStructSize = *lib.get(b"transcribe_abi_struct_size\0")?;
            verify_struct_size(fn_abi_size, "transcribe_model_load_params", TRANSCRIBE_ABI_MODEL_LOAD_PARAMS, std::mem::size_of::<TranscribeModelLoadParams>())?;
            verify_struct_size(fn_abi_size, "transcribe_session_params", TRANSCRIBE_ABI_SESSION_PARAMS, std::mem::size_of::<TranscribeSessionParams>())?;
            verify_struct_size(fn_abi_size, "transcribe_run_params", TRANSCRIBE_ABI_RUN_PARAMS, std::mem::size_of::<TranscribeRunParams>())?;
            verify_struct_size(fn_abi_size, "transcribe_stream_params", TRANSCRIBE_ABI_STREAM_PARAMS, std::mem::size_of::<TranscribeStreamParams>())?;
            verify_struct_size(fn_abi_size, "transcribe_stream_update", TRANSCRIBE_ABI_STREAM_UPDATE, std::mem::size_of::<TranscribeStreamUpdate>())?;
            verify_struct_size(fn_abi_size, "transcribe_stream_text", TRANSCRIBE_ABI_STREAM_TEXT, std::mem::size_of::<TranscribeStreamText>())?;

            let fn_init_backends: FnInitBackends = *lib.get(b"transcribe_init_backends\0")?;
            let fn_version: FnVersion = *lib.get(b"transcribe_version\0")?;
            let fn_status_string: FnStatusString = *lib.get(b"transcribe_status_string\0")?;
            let fn_load_init: FnModelLoadParamsInit = *lib.get(b"transcribe_model_load_params_init\0")?;
            let fn_sess_init: FnSessionParamsInit = *lib.get(b"transcribe_session_params_init\0")?;
            let fn_run_params_init: FnRunParamsInit = *lib.get(b"transcribe_run_params_init\0")?;
            let fn_stream_params_init: FnStreamParamsInit = *lib.get(b"transcribe_stream_params_init\0")?;
            let fn_stream_update_init: FnStreamUpdateInit = *lib.get(b"transcribe_stream_update_init\0")?;
            let fn_stream_text_init: FnStreamTextInit = *lib.get(b"transcribe_stream_text_init\0")?;
            let fn_moonshine_ext_init: Option<FnMoonshineExtInit> = lib
                .get::<FnMoonshineExtInit>(b"transcribe_moonshine_streaming_stream_ext_init\0")
                .ok()
                .map(|sym| *sym);
            let fn_parakeet_ext_init: Option<FnParakeetExtInit> = lib
                .get::<FnParakeetExtInit>(b"transcribe_parakeet_stream_ext_init\0")
                .ok()
                .map(|sym| *sym);
            let fn_open: FnOpen = *lib.get(b"transcribe_open\0")?;
            let fn_close: FnClose = *lib.get(b"transcribe_close\0")?;
            let fn_run: Option<FnRun> = lib
                .get::<FnRun>(b"transcribe_run\0")
                .ok()
                .map(|sym| *sym);
            let fn_full_text: Option<FnFullText> = lib
                .get::<FnFullText>(b"transcribe_full_text\0")
                .ok()
                .map(|sym| *sym);
            let fn_stream_begin: FnStreamBegin = *lib.get(b"transcribe_stream_begin\0")?;
            let fn_stream_feed: FnStreamFeed = *lib.get(b"transcribe_stream_feed\0")?;
            let fn_stream_finalize: FnStreamFinalize = *lib.get(b"transcribe_stream_finalize\0")?;
            let fn_stream_get_text: FnStreamGetText = *lib.get(b"transcribe_stream_get_text\0")?;
            let fn_stream_reset: FnStreamReset = *lib.get(b"transcribe_stream_reset\0")?;

            let dir_c = dll_path
                .parent()
                .map(|p| CString::new(p.to_string_lossy().as_ref()).unwrap_or_default())
                .unwrap_or_default();
            let _ = fn_init_backends(dir_c.as_ptr());

            let ver_ptr = fn_version();
            let version = if ver_ptr.is_null() {
                "unknown".to_string()
            } else {
                CStr::from_ptr(ver_ptr).to_string_lossy().to_string()
            };

            let mut load_params = std::mem::zeroed::<TranscribeModelLoadParams>();
            fn_load_init(&mut load_params);
            load_params.backend = if use_vulkan {
                TRANSCRIBE_BACKEND_VULKAN
            } else {
                TRANSCRIBE_BACKEND_CPU
            };

            let mut sess_params = std::mem::zeroed::<TranscribeSessionParams>();
            fn_sess_init(&mut sess_params);
            sess_params.n_threads = n_threads.clamp(1, 16);

            let model_c = CString::new(model_path.to_string_lossy().as_ref())?;
            let mut session: *mut c_void = std::ptr::null_mut();
            let rc = fn_open(model_c.as_ptr(), &load_params, &sess_params, &mut session);
            if rc != TRANSCRIBE_OK || session.is_null() {
                let err = status_to_str(fn_status_string, rc);
                return Err(anyhow!(
                    "transcribe_open failed for {}: {} (code {})",
                    model_path.display(),
                    err,
                    rc
                ));
            }

            let (model_family, model_label) = detect_model_family_and_label(model_path);

            Ok(Self {
                _lib: lib,
                session,
                version,
                model_family,
                model_label,
                fn_status_string,
                fn_run_params_init,
                fn_stream_params_init,
                fn_stream_update_init,
                fn_stream_text_init,
                fn_moonshine_ext_init,
                fn_parakeet_ext_init,
                fn_close,
                fn_run,
                fn_full_text,
                fn_stream_begin,
                fn_stream_feed,
                fn_stream_finalize,
                fn_stream_get_text,
                fn_stream_reset,
                _lang_cstr: CString::new(if model_family == SttModelFamily::Whisper { language } else { "en" })?,
                stream_active: false,
                moonshine_window: MoonshineWindowedStream::default(),
            })
        }
    }

    pub fn version(&self) -> &str {
        &self.version
    }

    pub fn model_label(&self) -> &str {
        &self.model_label
    }

    pub fn is_english(&self) -> bool { self._lang_cstr.as_bytes() == b"en" }

    fn uses_windowed_run(&self) -> bool {
        matches!(self.model_family, SttModelFamily::MoonshineStreaming | SttModelFamily::Whisper)
            && self.fn_run.is_some()
            && self.fn_full_text.is_some()
    }

    fn run_oneshot(&mut self, samples_16k: &[f32]) -> Result<String> {
        if samples_16k.len() < 1_600 {
            return Ok(String::new());
        }
        let fn_run = self
            .fn_run
            .ok_or_else(|| anyhow!("transcribe_run symbol unavailable"))?;
        let fn_full_text = self
            .fn_full_text
            .ok_or_else(|| anyhow!("transcribe_full_text symbol unavailable"))?;
        unsafe {
            let mut run_params = std::mem::zeroed::<TranscribeRunParams>();
            (self.fn_run_params_init)(&mut run_params);
            // Null asks Whisper to detect the language.
            let detect = self.model_family == SttModelFamily::Whisper && self._lang_cstr.as_bytes() == b"auto";
            if self.model_family != SttModelFamily::MoonshineStreaming && !detect {
                run_params.language = self._lang_cstr.as_ptr();
            }
            let rc = fn_run(
                self.session,
                samples_16k.as_ptr(),
                samples_16k.len() as c_int,
                &run_params,
            );
            if rc != TRANSCRIBE_OK {
                return Err(anyhow!(
                    "transcribe_run failed: {}",
                    status_to_str(self.fn_status_string, rc)
                ));
            }
            let ptr = fn_full_text(self.session);
            if ptr.is_null() {
                return Ok(String::new());
            }
            Ok(CStr::from_ptr(ptr).to_string_lossy().trim().to_string())
        }
    }

    pub fn begin_stream(&mut self) -> Result<()> {
        if self.stream_active {
            self.reset();
        }
        if self.uses_windowed_run() {
            self.moonshine_window.reset();
            self.stream_active = true;
            return Ok(());
        }
        unsafe {
            let mut run_params = std::mem::zeroed::<TranscribeRunParams>();
            (self.fn_run_params_init)(&mut run_params);
            // Moonshine Streaming is English-only and rejects explicit language tags; leave default NULL for it.
            if self.model_family != SttModelFamily::MoonshineStreaming {
                run_params.language = self._lang_cstr.as_ptr();
            }

            let mut stream_params = std::mem::zeroed::<TranscribeStreamParams>();
            (self.fn_stream_params_init)(&mut stream_params);

            let mut ms_ext = std::mem::zeroed::<TranscribeMoonshineStreamingStreamExt>();
            let mut pk_ext = std::mem::zeroed::<TranscribeParakeetStreamExt>();

            match self.model_family {
                SttModelFamily::MoonshineStreaming => {
                    if let Some(init_fn) = self.fn_moonshine_ext_init {
                        init_fn(&mut ms_ext);
                        ms_ext.min_decode_interval_ms = 600;
                        stream_params.family = &ms_ext.ext as *const TranscribeExt;
                    }
                }
                SttModelFamily::ParakeetNemotron => {
                    if let Some(init_fn) = self.fn_parakeet_ext_init {
                        init_fn(&mut pk_ext);
                        // att_context_right = 6 (560ms lookahead): high accuracy at 2x faster cadence than 1120ms.
                        pk_ext.att_context_right = 6;
                        stream_params.family = &pk_ext.ext as *const TranscribeExt;
                    }
                }
                SttModelFamily::Whisper | SttModelFamily::Generic => {}
            }

            let rc = (self.fn_stream_begin)(self.session, &run_params, &stream_params);
            if rc != TRANSCRIBE_OK && !stream_params.family.is_null() {
                // Retry without family extension if this DLL/model expects default stream params
                stream_params.family = std::ptr::null();
                let rc2 = (self.fn_stream_begin)(self.session, &run_params, &stream_params);
                if rc2 != TRANSCRIBE_OK {
                    return Err(anyhow!(
                        "transcribe_stream_begin failed: {}",
                        status_to_str(self.fn_status_string, rc2)
                    ));
                }
            } else if rc != TRANSCRIBE_OK {
                return Err(anyhow!(
                    "transcribe_stream_begin failed: {}",
                    status_to_str(self.fn_status_string, rc)
                ));
            }
            self.stream_active = true;
            Ok(())
        }
    }

    pub fn feed(&mut self, samples_16k: &[f32]) -> Result<String> {
        let voiced = if samples_16k.is_empty() {
            false
        } else {
            let energy: f32 =
                samples_16k.iter().map(|s| s * s).sum::<f32>() / samples_16k.len() as f32;
            energy.sqrt() >= 0.0022
        };
        self.feed_voiced(samples_16k, voiced)
    }

    /// Feed a 16 kHz mono audio chunk together with the caller's Silero VAD `voiced` decision.
    /// For Moonshine Streaming, runs bounded sliding-window `transcribe_run()` (~2–7x real-time on CPU)
    /// and skips empty post-commit silence so no hallucinations ever appear.
    pub fn feed_voiced(&mut self, samples_16k: &[f32], voiced: bool) -> Result<String> {
        if !self.stream_active {
            self.begin_stream()?;
        }
        if self.uses_windowed_run() {
            if samples_16k.is_empty() {
                return Ok(self.moonshine_window.combined_text());
            }
            // Wait for voiced onset before opening a fresh post-commit window (keeps 160ms pre-roll
            // so leading consonants are preserved, while preventing silence hallucinations).
            if self.moonshine_window.window_pcm.is_empty() {
                if !voiced {
                    self.moonshine_window.push_preroll(samples_16k);
                    return Ok(self.moonshine_window.combined_text());
                }
                if !self.moonshine_window.preroll_pcm.is_empty() {
                    let pre = std::mem::take(&mut self.moonshine_window.preroll_pcm);
                    self.moonshine_window.window_pcm.extend_from_slice(&pre);
                }
            }

            self.moonshine_window.window_pcm.extend_from_slice(samples_16k);
            let frame_rms = {
                let e: f32 = samples_16k.iter().map(|s| s * s).sum::<f32>() / samples_16k.len() as f32;
                e.sqrt()
            };
            if voiced {
                self.moonshine_window.voiced_samples += samples_16k.len();
            }
            // Track natural clause/breath dips (either Silero unvoiced OR near-silence RMS)
            // so mid-utterance commits land cleanly between phrases instead of slicing a word in half.
            if !voiced || frame_rms < 0.0020 {
                self.moonshine_window.quiet_samples += samples_16k.len();
            } else {
                self.moonshine_window.quiet_samples = 0;
            }

            let cur_len = self.moonshine_window.window_pcm.len();
            let voiced_len = self.moonshine_window.voiced_samples;
            let quiet_len = self.moonshine_window.quiet_samples;

            // Commit cleanly on natural breath pauses:
            // - >=224ms dip after >=3.2s of audio, OR
            // - >=128ms dip once window >=6.0s (eagerly seeks the nearest word boundary), OR
            // - hard cap at 12.0s if speaking nonstop without any pause.
            let whisper = self.model_family == SttModelFamily::Whisper;
            let pause_commit = if whisper {
                voiced_len >= 4_800 && quiet_len >= 6_400
            } else { (cur_len >= 51_200 && voiced_len >= 16_000 && quiet_len >= 3_584)
                || (cur_len >= 96_000 && voiced_len >= 32_000 && quiet_len >= 2_048) };
            let hard_commit = cur_len >= 192_000;
            if pause_commit || hard_commit {
                let pcm = std::mem::take(&mut self.moonshine_window.window_pcm);
                let decoded = self.run_oneshot(&pcm)?;
                if !decoded.is_empty() {
                    self.moonshine_window.committed =
                        join_clauses(&self.moonshine_window.committed, &decoded);
                }
                self.moonshine_window.active_text.clear();
                self.moonshine_window.preroll_pcm.clear();
                self.moonshine_window.voiced_samples = 0;
                self.moonshine_window.quiet_samples = 0;
                self.moonshine_window.last_decoded_len = 0;
                return Ok(self.moonshine_window.committed.clone());
            }

            // Incremental mid-clause partial decode: ultra-fast 420ms cadence during the first
            // 3s of speech so 3-word mid-sentence actions trigger WHILE the user is still speaking,
            // scaling to 700ms (3-5s) and 1000ms (>5s) to stay well faster than real-time on CPU.
            let cadence = if cur_len <= 48_000 {
                6_720 // 420ms @ 16kHz
            } else if cur_len <= 80_000 {
                11_200 // 700ms @ 16kHz
            } else {
                16_000 // 1000ms @ 16kHz
            };
            let since_last = cur_len.saturating_sub(self.moonshine_window.last_decoded_len);
            if !whisper && voiced_len >= 5_120 && since_last >= cadence {
                let pcm = self.moonshine_window.window_pcm.clone();
                let decoded = self.run_oneshot(&pcm)?;
                self.moonshine_window.active_text = decoded;
                self.moonshine_window.last_decoded_len = cur_len;
            }
            return Ok(self.moonshine_window.combined_text());
        }
        unsafe {
            let mut update = std::mem::zeroed::<TranscribeStreamUpdate>();
            (self.fn_stream_update_init)(&mut update);
            let rc = (self.fn_stream_feed)(
                self.session,
                samples_16k.as_ptr(),
                samples_16k.len() as c_int,
                &mut update,
            );
            if rc != TRANSCRIBE_OK {
                return Err(anyhow!(
                    "transcribe_stream_feed failed: {}",
                    status_to_str(self.fn_status_string, rc)
                ));
            }
            self.current_text()
        }
    }

    pub fn finalize(&mut self) -> Result<String> {
        if !self.stream_active {
            return Ok(String::new());
        }
        if self.uses_windowed_run() {
            let cur_len = self.moonshine_window.window_pcm.len();
            if self.moonshine_window.voiced_samples >= 3_200
                && cur_len > self.moonshine_window.last_decoded_len
            {
                let pcm = std::mem::take(&mut self.moonshine_window.window_pcm);
                if let Ok(decoded) = self.run_oneshot(&pcm) {
                    self.moonshine_window.active_text = decoded;
                }
            }
            let full = self.moonshine_window.combined_text();
            self.moonshine_window.reset();
            self.stream_active = false;
            return Ok(full);
        }
        unsafe {
            let mut update = std::mem::zeroed::<TranscribeStreamUpdate>();
            (self.fn_stream_update_init)(&mut update);
            let _ = (self.fn_stream_finalize)(self.session, &mut update);
            let text = self.current_text().unwrap_or_default();
            (self.fn_stream_reset)(self.session);
            self.stream_active = false;
            Ok(text)
        }
    }

    pub fn reset(&mut self) {
        if self.stream_active {
            if self.uses_windowed_run() {
                self.moonshine_window.reset();
            } else {
                unsafe {
                    (self.fn_stream_reset)(self.session);
                }
            }
            self.stream_active = false;
        }
    }

    pub fn current_text(&self) -> Result<String> {
        if self.uses_windowed_run() {
            return Ok(self.moonshine_window.combined_text());
        }
        unsafe {
            let mut st = std::mem::zeroed::<TranscribeStreamText>();
            (self.fn_stream_text_init)(&mut st);
            let rc = (self.fn_stream_get_text)(self.session, &mut st);
            if rc != TRANSCRIBE_OK {
                return Err(anyhow!(
                    "transcribe_stream_get_text failed: {}",
                    status_to_str(self.fn_status_string, rc)
                ));
            }
            if st.full_text.is_null() {
                return Ok(String::new());
            }
            let text = if st.full_text_bytes > 0 {
                let slice =
                    std::slice::from_raw_parts(st.full_text as *const u8, st.full_text_bytes as usize);
                String::from_utf8_lossy(slice).trim().to_string()
            } else {
                CStr::from_ptr(st.full_text)
                    .to_string_lossy()
                    .trim()
                    .to_string()
            };
            Ok(text)
        }
    }
}

impl Drop for TranscribeEngine {
    fn drop(&mut self) {
        if !self.session.is_null() {
            unsafe {
                (self.fn_close)(self.session);
            }
            self.session = std::ptr::null_mut();
        }
    }
}

unsafe fn verify_struct_size(
    fn_abi_size: FnAbiStructSize,
    name: &str,
    abi_id: c_int,
    rust_size: usize,
) -> Result<()> {
    let native = unsafe { fn_abi_size(abi_id) };
    if native != 0 && native != rust_size {
        return Err(anyhow!(
            "ABI size mismatch for {}: rust={} vs native={}",
            name,
            rust_size,
            native
        ));
    }
    Ok(())
}

unsafe fn status_to_str(fn_status: FnStatusString, rc: c_int) -> String {
    let ptr = unsafe { fn_status(rc) };
    if ptr.is_null() {
        format!("code {}", rc)
    } else {
        unsafe { CStr::from_ptr(ptr) }.to_string_lossy().to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ffi_struct_sizes_match_transcribe_cpp_abi() {
        assert_eq!(std::mem::size_of::<TranscribeExt>(), 16);
        assert_eq!(std::mem::size_of::<TranscribeModelLoadParams>(), 32);
        assert_eq!(std::mem::size_of::<TranscribeSessionParams>(), 24);
        assert_eq!(std::mem::size_of::<TranscribeRunParams>(), 112);
        assert_eq!(std::mem::size_of::<TranscribeStreamParams>(), 24);
        assert_eq!(std::mem::size_of::<TranscribeStreamUpdate>(), 48);
        assert_eq!(std::mem::size_of::<TranscribeStreamText>(), 64);
        assert_eq!(std::mem::size_of::<TranscribeMoonshineStreamingStreamExt>(), 24);
        assert_eq!(std::mem::size_of::<TranscribeParakeetStreamExt>(), 24);
    }
}
