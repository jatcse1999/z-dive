mod accounts;
mod pages;
mod shell;
use zdive_voice::tiny;
use crate::i18n::tr;
use zdive_agent::{
    run_sandbox_deterministic_tests, run_test_case, AgentHarness, LiveStatus, TestCaseResult,
    TestMode,
};
use zdive_core::{
    moonshine_medium_installed, SpeechEngineKind, AppConfig, NotchMode, ProviderKind, ReasoningEffort, RunTrace,
    SteerEvent, SteeringHub, TraceEventKind,
};
use zdive_providers::{
    discovery::fallback_models, probe_all_providers, test_byok_connection, ModelInfo, ProviderStatus,
};
use zdive_voice::{
    list_input_devices, IncrementalWordSteerer, SteerDecision, VoiceEngine, VoiceUiState,
};
use parking_lot::RwLock;
use rune::{
    col, el, icon, row, App, AppHandle, AppSpec, Color, ColorScheme, Cx, El, Icon, Key,
    KeyEvent, ScrollSpec, TextEdit, TextStyle, Titlebar, Transition, Tx,
};
use rune_kit::{
    Button, ButtonVariant, ControlSize, Kit, SegmentedControl, Switch,
    TextInput,
};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

// Crisp 16x16 minimal Lucide-style vector icons
static ICON_TIMELINE: Icon = Icon {
    name: "zdive-timeline",
    view: 16.0,
    body: r#"<path d="M3 4.5H13M3 8H10.5M3 11.5H12" stroke="currentColor" stroke-width="1.35" stroke-linecap="round"/>"#,
};
static ICON_MODELS: Icon = Icon {
    name: "zdive-models",
    view: 16.0,
    body: r#"<rect x="2.5" y="2.5" width="4.5" height="4.5" rx="1.2" stroke="currentColor" stroke-width="1.25" fill="none"/><rect x="9" y="2.5" width="4.5" height="4.5" rx="1.2" stroke="currentColor" stroke-width="1.25" fill="none"/><rect x="2.5" y="9" width="4.5" height="4.5" rx="1.2" stroke="currentColor" stroke-width="1.25" fill="none"/><rect x="9" y="9" width="4.5" height="4.5" rx="1.2" stroke="currentColor" stroke-width="1.25" fill="none"/>"#,
};
#[allow(dead_code)]
static ICON_TESTS: Icon = Icon {
    name: "zdive-tests",
    view: 16.0,
    body: r#"<path d="M5.5 3H10.5M6.5 3V6.5L3.4 11.6C2.9 12.4 3.5 13.4 4.4 13.4H11.6C12.5 13.4 13.1 12.4 12.6 11.6L9.5 6.5V3" stroke="currentColor" stroke-width="1.25" stroke-linecap="round" stroke-linejoin="round" fill="none"/>"#,
};
static ICON_MIC: Icon = Icon {
    name: "zdive-mic",
    view: 16.0,
    body: r#"<rect x="6" y="2.2" width="4" height="6.8" rx="2" stroke="currentColor" stroke-width="1.3" fill="none"/><path d="M3.8 7.6A4.2 4.2 0 0 0 12.2 7.6M8 11.8V14M5.8 14H10.2" stroke="currentColor" stroke-width="1.3" stroke-linecap="round" fill="none"/>"#,
};
static ICON_GUIDE: Icon = Icon {
    name: "zdive-guide",
    view: 16.0,
    body: r#"<circle cx="8" cy="8" r="5.8" stroke="currentColor" stroke-width="1.25" fill="none"/><path d="M6.3 6.4A1.75 1.75 0 1 1 8.6 8.1C8.1 8.35 8 8.6 8 9.1M8 11.2V11.3" stroke="currentColor" stroke-width="1.3" stroke-linecap="round" fill="none"/>"#,
};
static ICON_ABOUT: Icon = Icon {
    name: "zdive-about",
    view: 16.0,
    body: r#"<circle cx="8" cy="5.4" r="2.6" stroke="currentColor" stroke-width="1.25" fill="none"/><path d="M3 13.4C3.5 10.9 5.5 9.8 8 9.8C10.5 9.8 12.5 10.9 13 13.4" stroke="currentColor" stroke-width="1.25" stroke-linecap="round" fill="none"/>"#,
};
static ICON_COPY: Icon = Icon {
    name: "zdive-copy",
    view: 16.0,
    body: r#"<rect x="5.5" y="5.5" width="7.5" height="7.5" rx="1.5" stroke="currentColor" stroke-width="1.25" fill="none"/><path d="M3.5 10.5H3A1.2 1.2 0 0 1 1.8 9.3V3A1.2 1.2 0 0 1 3 1.8H9.3A1.2 1.2 0 0 1 10.5 3V3.5" stroke="currentColor" stroke-width="1.25" stroke-linecap="round" fill="none"/>"#,
};
static ICON_STOP: Icon = Icon {
    name: "zdive-stop",
    view: 16.0,
    body: r#"<rect x="4" y="4" width="8" height="8" rx="1.6" fill="currentColor"/>"#,
};
static ICON_WIN_MIN: Icon = Icon {
    name: "zdive-win-min",
    view: 16.0,
    body: r#"<path d="M3.5 8.5H12.5" stroke="currentColor" stroke-width="1.25" stroke-linecap="round"/>"#,
};
static ICON_WIN_MAX: Icon = Icon {
    name: "zdive-win-max",
    view: 16.0,
    body: r#"<rect x="4" y="4" width="8" height="8" rx="1.2" stroke="currentColor" stroke-width="1.2" fill="none"/>"#,
};
static ICON_WIN_CLOSE: Icon = Icon {
    name: "zdive-win-close",
    view: 16.0,
    body: r#"<path d="M4.2 4.2L11.8 11.8M11.8 4.2L4.2 11.8" stroke="currentColor" stroke-width="1.3" stroke-linecap="round"/>"#,
};

// Extra-dark pure black canvas with a slightly lighter charcoal sidebar.
fn bg_void() -> Color { Color::srgb(0x05110D) }
fn bg_surface() -> Color { Color::srgb(0x0C1E18) }
fn bg_elevated() -> Color { Color::srgb(0x142B23) }
fn bg_hover() -> Color { Color::srgb(0x1D3B30) }
fn bg_code() -> Color { Color::srgb(0x081712) }
fn border_subtle() -> Color { Color::srgb(0x18332A) }
fn border_strong() -> Color { Color::srgb(0x2A5143) }
fn text_primary() -> Color { Color::srgb(0xF2FBF7) }
fn text_muted() -> Color { Color::srgb(0xA5BFB4) }
fn text_dim() -> Color { Color::srgb(0x76938A) }
/// Zdive's own colour, the ink that sits on it, the user's voice and anything that stops.
fn accent() -> Color { Color::srgb(0x2BDDA9) }
fn on_accent() -> Color { Color::srgb(0x03140E) }
fn warm() -> Color { Color::srgb(0xFFC94A) }
fn danger() -> Color { Color::srgb(0xFF7A5C) }

/// Every fixed line of the window goes through the language pack.
fn text(line: impl AsRef<str>) -> El { rune::text(tr(line.as_ref()).into_owned()) }
/// A translated line with one `{}` filled in.
fn trf(line: &str, value: &str) -> String { tr(line).replacen("{}", value, 1) }

fn btn(label: impl AsRef<str>) -> Button { Button::new(tr(label.as_ref())) }

fn logo(size: f32) -> El {
    static IMAGE: std::sync::OnceLock<rune::Pixels> = std::sync::OnceLock::new();
    let pixels = IMAGE.get_or_init(|| rune::Pixels::from_rgba(256, 256,
        include_bytes!(concat!(env!("OUT_DIR"), "/logo.rgba")).to_vec()));
    el().size(size,size).pixels(pixels)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActiveTab {
    Timeline,
    Models,
    Tests,
    Guide,
    About,
    History,
}

pub struct AppDeps {
    pub harness: AgentHarness,
    pub voice: VoiceEngine,
    pub hub: SteeringHub,
    pub config: Arc<RwLock<AppConfig>>,
    pub runtime: tokio::runtime::Handle,
    pub open_companion_signal: Arc<AtomicBool>,
    pub new_session_signal: Arc<AtomicBool>,
}

pub struct CompanionState {
    deps: Option<Arc<AppDeps>>,
    app_handle: Option<AppHandle<CompanionState>>,

    tab: ActiveTab,
    goal_edit: TextEdit,
    custom_test_edit: TextEdit,
    model_edit: TextEdit,
    hotkey_edit: TextEdit,
    openai_key_edit: TextEdit,
    openai_url_edit: TextEdit,
    anthropic_key_edit: TextEdit,
    anthropic_url_edit: TextEdit,
    gemini_key_edit: TextEdit,
    gemini_url_edit: TextEdit,

    recording_hotkey: bool,
    hotkey_error: Option<String>,
    byok_testing: bool,
    byok_test_status: Option<(bool, String)>,
    network_checking: bool,
    network_summary: Option<String>,
    cli_startup: Option<String>,
    active_lens_label: Option<String>,
    /// Tasks from earlier launches.
    past_runs: Vec<RunTrace>,
    all_voices: bool,
    voice_installed: bool,

    live_word_steer: bool,
    text_steerer: IncrementalWordSteerer,
    text_session: u64,
    selected_run_id: Option<String>,
    details: bool,
    settings_page: usize,
    update_status: String,
    checking: bool,
    connecting: Option<ProviderKind>,
    signout_confirm: Option<ProviderKind>,
    logging_out: bool,
    account_name: TextEdit,
    adding_account: Option<ProviderKind>,
    remove_confirm: bool,
    discovery_version: u64,
    connection_note: Option<String>,
    installing: Option<u8>,
    setup_error: Option<String>,
    setup_page: Option<usize>,
    /// Seconds since launch while the splash screen is up.
    splash: Option<f32>,
    /// Show the start stage instead of the last run.
    home: bool,
    languages: Vec<(String, String)>,
    toast: Option<String>,

    // Cached snapshots updated from background events / sync tick
    cfg_snapshot: AppConfig,
    live_status: LiveStatus,
    voice_ui: VoiceUiState,
    input_devices: Vec<String>,
    runs: Vec<RunTrace>,
    providers: Vec<ProviderStatus>,
    discovering_providers: bool,
    test_results: Vec<TestCaseResult>,
    test_running: bool,
}

impl CompanionState {
    fn from_deps(deps: Arc<AppDeps>, handle: Option<AppHandle<CompanionState>>) -> Self {
        let cfg = deps.config.read().clone();
        let stride = cfg.voice.steer_word_stride;
        Self {
            tab: ActiveTab::Timeline,
            goal_edit: TextEdit::new(""),
            custom_test_edit: TextEdit::new("Open Calculator and compute 57 * 8"),
            model_edit: TextEdit::new(&cfg.model),
            hotkey_edit: TextEdit::new(&cfg.hotkeys.toggle_notch),
            openai_key_edit: TextEdit::new(&cfg.api().openai_api_key),
            openai_url_edit: TextEdit::new(&cfg.api().openai_base_url),
            anthropic_key_edit: TextEdit::new(&cfg.api().anthropic_api_key),
            anthropic_url_edit: TextEdit::new(&cfg.api().anthropic_base_url),
            gemini_key_edit: TextEdit::new(&cfg.api().gemini_api_key),
            gemini_url_edit: TextEdit::new(&cfg.api().gemini_base_url),
            recording_hotkey: false,
            hotkey_error: None,
            byok_testing: false,
            byok_test_status: None,
            network_checking: false,
            network_summary: None,
            cli_startup: deps.harness.providers.startup_status_for(&cfg.provider),
            active_lens_label: None,
            past_runs: crate::history::load(),
            all_voices: false,
            voice_installed: crate::install::voice_ready(&cfg.voice),
            live_word_steer: true,
            text_session: zdive_voice::next_session(),
            text_steerer: IncrementalWordSteerer::new(stride),
            details: false,
            settings_page: 0,
            update_status: "Not checked yet".into(),
            checking: false,
            connecting: None,
            signout_confirm: None,
            logging_out: false,
            account_name: TextEdit::new(""),
            adding_account: None,
            remove_confirm: false,
            discovery_version: 0,
            connection_note: None,
            installing: None,
            setup_error: None,
            setup_page: (!welcome_marker().is_file()).then_some(0),
            splash: Some(0.),
            home: true,
            languages: crate::i18n::available(),
            selected_run_id: None,
            toast: None,
            live_status: deps.harness.status(),
            voice_ui: deps.voice.ui_state(),
            input_devices: list_input_devices(),
            runs: deps.harness.traces.runs(),
            providers: Vec::new(),
            discovering_providers: true,
            test_results: Vec::new(),
            test_running: false,
            cfg_snapshot: cfg,
            deps: Some(deps),
            app_handle: handle,
        }
    }

    /// Demo / preview state used for headless `--snap` visual verification.
    pub fn preview_demo() -> Self {
        let cfg = AppConfig::default();
        let mut demo_run = RunTrace::new(
            "open youtube and go to mrbeast",
            "antigravity",
            "gemini-helium",
            "low",
        );
        demo_run.events.push(
            zdive_core::TraceEvent::new(
                0,
                TraceEventKind::DomSnapshot,
                "Initial UIA DOM (42 nodes)",
                "WIN: \"Calculator\" (ApplicationFrameHost.exe)\ne8 text \"Display is 456\" @(1706,533)\ne19 btn \"Clear\" @(1784,727) [inv]",
            )
            .with_duration(64),
        );
        demo_run.events.push(zdive_core::TraceEvent::new(
            1,
            TraceEventKind::WordSteer,
            "Live 3-Word Steer (6 words)",
            "Full: \"open youtube and go to mrbeast\" | New: \"go to mrbeast\"",
        ));
        demo_run.events.push(
            zdive_core::TraceEvent::new(
                1,
                TraceEventKind::ModelThought,
                "Plan Thought",
                "Open MrBeast channel videos directly via fast-path URL.",
            )
            .with_duration(1820),
        );
        demo_run.events.push(
            zdive_core::TraceEvent::new(1, TraceEventKind::ToolCall, "Tool: open_url", "")
                .with_tool(
                    "open_url",
                    serde_json::json!({ "url": "https://www.youtube.com/@MrBeast/videos" }),
                ),
        );
        demo_run.events.push(
            zdive_core::TraceEvent::new(
                1,
                TraceEventKind::ToolResult,
                "Opening youtube.com/@MrBeast (485ms)",
                "Opened URL https://www.youtube.com/@MrBeast/videos",
            )
            .with_duration(485),
        );
        demo_run.events.push(
            zdive_core::TraceEvent::new(
                2,
                TraceEventKind::DomChangeSteer,
                "Live UIA DOM Change",
                "~ window changed: \"Main: MrBeast - YouTube\" (Dia.exe)\n+ e25 text \"MrBeast, verified\"\n+ e26 text \"@MrBeast\"",
            )
            .with_duration(88),
        );
        demo_run.events.push(
            zdive_core::TraceEvent::new(
                2,
                TraceEventKind::RunCompleted,
                "Done",
                "Opened YouTube and navigated to MrBeast's channel videos.",
            )
            .with_duration(6420),
        );
        demo_run.total_ms = Some(6420);
        demo_run.success = Some(true);
        let rid = demo_run.run_id.clone();

        Self {
            deps: None,
            app_handle: None,
            tab: ActiveTab::Timeline,
            goal_edit: TextEdit::new(""),
            custom_test_edit: TextEdit::new("Open Calculator and compute 57 * 8"),
            model_edit: TextEdit::new(&cfg.model),
            hotkey_edit: TextEdit::new(&cfg.hotkeys.toggle_notch),
            openai_key_edit: TextEdit::new(""),
            openai_url_edit: TextEdit::new(""),
            anthropic_key_edit: TextEdit::new(""),
            anthropic_url_edit: TextEdit::new(""),
            gemini_key_edit: TextEdit::new(""),
            gemini_url_edit: TextEdit::new(""),
            recording_hotkey: false,
            hotkey_error: None,
            byok_testing: false,
            byok_test_status: None,
            network_checking: false,
            network_summary: Some("Online · 24 ms".into()),
            cli_startup: None,
            active_lens_label: None,
            past_runs: Vec::new(),
            all_voices: false,
            voice_installed: true,
            live_word_steer: true,
            text_session: zdive_voice::next_session(),
            text_steerer: IncrementalWordSteerer::new(3),
            details: false,
            settings_page: 0,
            update_status: "Not checked yet".into(),
            checking: false,
            connecting: None,
            signout_confirm: None,
            logging_out: false,
            account_name: TextEdit::new(""),
            adding_account: None,
            remove_confirm: false,
            discovery_version: 0,
            connection_note: None,
            installing: None,
            setup_error: None,
            setup_page: None,
            splash: None,
            home: false,
            languages: crate::i18n::available(),
            selected_run_id: Some(rid.clone()),
            toast: None,
            live_status: LiveStatus {
                running: false,
                step: 2,
                goal: "open youtube and go to mrbeast".into(),
                status_text: "Ready · Alt+Shift+Space".into(),
                last_run_id: None,
                thinking_text: "Open MrBeast channel videos directly via fast-path URL.".into(),
                tool_text: "Opening youtube.com/@MrBeast (485ms)".into(),
                tool_history: vec!["Opening youtube.com/@MrBeast (485ms)".into()],
                output_text: "Opened YouTube and navigated to MrBeast's channel videos.".into(),
                output_updated_at: None,
                ..LiveStatus::default()
            },
            voice_ui: VoiceUiState {
                ready: true,
                dictating: false,
                listening: true,
                mic_name: "Microphone (Brio 105)".into(),
                backend_label: "Light voice (English)".into(),
                partial_transcript: String::new(),
                last_heard: "open youtube and go to mrbeast".into(),
                rms_level: 0.012,
                waveform: [0.0; 16],
                last_error: None,
            },
            input_devices: vec![
                "Microphone (Brio 105)".into(),
                "Microphone Array (Intel Smart Sound Technology)".into(),
            ],
            runs: vec![demo_run],
            providers: vec![
                ProviderStatus {
                    kind: ProviderKind::Antigravity,
                    id: "antigravity".into(),
                    label: "Antigravity (agy acp)".into(),
                    short_label: "Antigravity".into(),
                    command: "agy".into(),
                    installed: true,
                    signed_in: Some(true),
                    account_email: None,
                    executable_path: Some(r"C:\Users\you\AppData\Local\agy\bin\agy.EXE".into()),
                    protocol: "acp-stdio (warm)".into(),
                    login_command: "agy acp --login".into(),
                    supports_effort: true,
                    effort_levels: vec!["low".into(), "medium".into(), "high".into(), "xhigh".into()],
                    supports_vision: true,
                    models: vec![
                        ModelInfo {
                            id: "gemini-helium".into(),
                            name: "Gemini Helium".into(),
                            description: "Ultra-fast default".into(),
                            supported_efforts: vec!["low".into(), "medium".into(), "high".into(), "xhigh".into()],
                        },
                        ModelInfo {
                            id: "gemini-4-neon".into(),
                            name: "Gemini Neon".into(),
                            description: "Balanced reasoning".into(),
                            supported_efforts: vec!["low".into(), "medium".into(), "high".into(), "xhigh".into()],
                        },
                        ModelInfo {
                            id: "gemini-4-carbon".into(),
                            name: "Gemini Carbon".into(),
                            description: "Deep reasoning".into(),
                            supported_efforts: vec!["low".into(), "medium".into(), "high".into()],
                        },
                    ],
                    source: "live-acp".into(),
                },
                ProviderStatus {
                    kind: ProviderKind::Codex,
                    id: "codex".into(),
                    label: "OpenAI Codex".into(),
                    short_label: "Codex".into(),
                    command: "codex".into(),
                    installed: true,
                    signed_in: Some(true),
                    account_email: None,
                    executable_path: Some(r"C:\Users\you\AppData\Roaming\npm\codex.cmd".into()),
                    protocol: "codex exec".into(),
                    login_command: "codex login".into(),
                    supports_effort: true,
                    effort_levels: vec!["low".into(), "medium".into(), "high".into(), "xhigh".into()],
                    supports_vision: true,
                    models: vec![ModelInfo {
                        id: "gpt-6.3-astra".into(),
                        name: "GPT-6.3-Astra".into(),
                        description: "OpenAI Codex flagship".into(),
                        supported_efforts: vec!["low".into(), "medium".into(), "high".into(), "xhigh".into()],
                    }],
                    source: "live-rpc".into(),
                },
                ProviderStatus {
                    kind: ProviderKind::Claude,
                    id: "claude".into(),
                    label: "Claude Code".into(),
                    short_label: "Claude".into(),
                    command: "claude".into(),
                    installed: true,
                    signed_in: Some(true),
                    account_email: None,
                    executable_path: Some(r"C:\Users\you\AppData\Roaming\npm\claude.cmd".into()),
                    protocol: "stream-json".into(),
                    login_command: "claude auth login".into(),
                    supports_effort: true,
                    effort_levels: vec!["low".into(), "medium".into(), "high".into()],
                    supports_vision: true,
                    models: vec![ModelInfo {
                        id: "sonnet".into(),
                        name: "Claude Sonnet".into(),
                        description: "Fast Claude model".into(),
                        supported_efforts: vec!["low".into(), "medium".into(), "high".into()],
                    }],
                    source: "catalog".into(),
                },
            ],
            discovering_providers: false,
            test_results: vec![
                TestCaseResult {
                    name: "Live Calculator (57 * 8 = 456)".into(),
                    mode: TestMode::Live,
                    passed: true,
                    steps: 2,
                    duration_ms: 11720,
                    details: "Batched Clear + 57*8 + Enter, verified Display is 456 via UIA DOM.".into(),
                    run_id: Some(rid.clone()),
                },
                TestCaseResult {
                    name: "3-Word Mid-Flight Voice Steer (YouTube -> MrBeast)".into(),
                    mode: TestMode::Live,
                    passed: true,
                    steps: 3,
                    duration_ms: 16610,
                    details: "Steered mid-flight after 1.2s; Chromium UIA woke Dia.exe and navigated to @MrBeast/videos.".into(),
                    run_id: Some(rid.clone()),
                },
            ],
            test_running: false,
            cfg_snapshot: cfg,
        }
    }

    fn sync_from_live(&mut self) {
        let Some(ref deps) = self.deps else { return };
        let prior = self.runs.last().map(|r| r.run_id.clone());
        self.live_status = deps.harness.status();
        self.voice_ui = deps.voice.ui_state();
        self.runs = deps.harness.traces.runs();
        self.cli_startup = deps
            .harness
            .providers
            .startup_status_for(&self.cfg_snapshot.provider);
        self.active_lens_label = deps.harness.lens.current().map(|sel| {
            let win = if sel.window_title.is_empty() {
                "selected region".to_string()
            } else {
                truncate(&sel.window_title, 28)
            };
            format!("Dive Lens ({:?}) · {}", sel.mode, win)
        });
        if self.selected_run_id.is_none() || self.live_status.running || self.runs.last().map(|r| &r.run_id) != prior.as_ref() {
            if let Some(last) = self.runs.last() {
                self.selected_run_id = Some(last.run_id.clone());
                if self.live_status.running { self.home = false; }
            }
        }
    }

    fn copy_text(&mut self, payload: &str, label: &str) {
        match arboard::Clipboard::new().and_then(|mut cb| cb.set_text(payload.to_string())) {
            Ok(_) => self.toast = Some(format!("Copied {} to clipboard", label)),
            Err(e) => self.toast = Some(format!("Clipboard error: {}", e)),
        }
    }

    fn handle_goal_changed(&mut self) {
        if self.goal_edit.text.trim().is_empty() {
            self.text_steerer.reset();
            self.text_session = zdive_voice::next_session();
            return;
        }
        if !self.live_word_steer { return; }
        if let SteerDecision::EmitPartial { full, delta, word_count, .. } =
            self.text_steerer.on_partial(&self.goal_edit.text, true)
        {
            if let Some(deps) = &self.deps {
                deps.hub.send(SteerEvent::text_partial(full, delta, word_count).in_session(self.text_session));
            }
        }
    }

    fn submit_goal(&mut self) {
        let raw = self.goal_edit.text.trim();
        if raw.is_empty() { return; }
        if let SteerDecision::Finalize { full, word_count, .. } = self.text_steerer.on_final(raw) {
            if let Some(deps) = &self.deps {
                deps.hub.send(SteerEvent::text_final(full, word_count).in_session(self.text_session));
            }
        }
        self.tab = ActiveTab::Timeline;
        self.home = false;
        self.text_session = zdive_voice::next_session();
        self.goal_edit = TextEdit::new("");
    }

    fn finish_setup(&mut self, settings: bool) {
        let path = welcome_marker();
        if let Err(err) = std::fs::create_dir_all(path.parent().unwrap()).and_then(|_| std::fs::write(path, "1")) {
            self.toast = Some(format!("Could not remember setup: {err}"));
        }
        self.setup_page = None;
        self.tab = if settings { ActiveTab::Models } else { ActiveTab::Timeline };
        self.settings_page = 0;
    }

    fn connect_provider(&mut self, kind: ProviderKind, installed: bool, logout: bool) {
        let (Some(deps), Some(handle)) = (self.deps.clone(), self.app_handle.clone()) else { return };
        if self.connecting.is_some() || deps.harness.status().running { return; }
        if logout && self.signout_confirm.as_ref() != Some(&kind) {
            self.signout_confirm = Some(kind.clone());
            self.connection_note = Some(if self.cfg_snapshot.account(&kind).is_none() {
                format!("Sign out of the shared {} CLI? This affects other apps using it.", kind.short_name())
            } else {
                format!("Sign out of this {} account?", kind.short_name())
            });
            return;
        }
        self.signout_confirm = None;
        self.logging_out = logout;
        self.discovery_version += 1;
        self.discovering_providers = false;
        self.connection_note = if kind == ProviderKind::Pi {
            Some("Use /login or /logout in Pi, then close the terminal.".into())
        } else { None };
        let id = self.cfg_snapshot.account_id(&kind);
        let engine = deps.harness.providers.for_account(id);
        self.connecting = Some(kind.clone());
        let onboarding = self.setup_page.is_some();
        deps.runtime.spawn(async move {
            engine.disconnect(&kind).await;
            let result = crate::dependencies::setup(&kind, installed, id, logout).await;
            engine.disconnect(&kind).await;
            let list = probe_all_providers(false).await;
            handle.update(move |s, _| {
                s.connecting = None;
                s.logging_out = false;
                s.providers = list;
                if result.is_ok() && installed { s.reset_session(); }
                if onboarding && result.is_ok() && s.setup_page.is_some() {
                    if s.providers.iter().any(|p| p.kind == kind && p.installed) {
                        s.choose_account(kind, id);
                    }
                }
                s.connection_note = match result {
                    Ok(_) if installed && !logout => {
                        s.prewarm_selected_provider();
                        s.trigger_provider_discovery(true);
                        None
                    }
                    other => Some(other.unwrap_or_else(|e| format!("{e:#}"))),
                };
            });
        });
    }

    fn check_updates(&mut self) {
        let (Some(deps), Some(handle)) = (self.deps.clone(), self.app_handle.clone()) else { return };
        if self.checking { return; }
        self.checking = true;
        deps.runtime.spawn(async move {
            let result = crate::updates::check().await;
            handle.update(move |s, _| {
                s.checking = false;
                s.update_status = result.unwrap_or_else(|e| format!("Check failed · {e}"));
            });
        });
    }

    fn restart_for_update(&mut self) {
        if let (Some(deps), Some(app)) = (&self.deps, &self.app_handle) {
            if deps.harness.status().running || deps.voice.is_listening() || self.test_running || self.connecting.is_some() || self.installing.is_some() {return;}
            crate::updates::restart();
            app.quit();
        }
    }

    fn install_voice(&mut self) {
        let (Some(deps), Some(handle)) = (self.deps.clone(), self.app_handle.clone()) else { return };
        if self.installing.is_some() { return; }
        let runtime_ready = std::path::Path::new(&self.cfg_snapshot.voice.transcribe_dll_path).is_file()
            && std::path::Path::new(&self.cfg_snapshot.voice.vad_model_path).is_file();
        self.installing = Some(0);
        self.setup_error = None;
        deps.runtime.spawn(async move {
            let result = if runtime_ready {
                let p = crate::install::download_moonshine_only(|percent| {
                    handle.update(move |s, _| { s.installing = Some(percent); });
                }).await;
                p.map(|model_path| (None, Some(model_path)))
            } else {
                async {
                    crate::dependencies::speech_runtime().await?;
                    let dir = crate::install::folder()?;
                    crate::install::download(&dir, |percent| {
                        handle.update(move |s, _| { s.installing = Some(percent); });
                    }).await?;
                    Ok::<_, anyhow::Error>((Some(dir), None))
                }.await
            };
            handle.update(move |s, _| {
                s.installing = None;
                match result {
                    Ok((Some(dir), _)) => {
                        crate::install::configure(&mut s.cfg_snapshot.voice, &dir);
                        s.reload_voice();
                    }
                    Ok((None, Some(_))) => s.use_moonshine(),
                    Ok((None, None)) => {}
                    Err(e) => s.setup_error = Some(format!("{e:#}")),
                }
            });
        });
    }

    /// The language offered first: the one in use, else the app's own language, else English.
    fn suggested_voice(&self) -> &'static str {
        let cfg = &self.cfg_snapshot;
        [cfg.voice.language.as_str(), cfg.ui_language.as_str()].into_iter().filter(|c| *c != "en")
            .find_map(|c| tiny::LANGUAGES.iter().find(|l| l.code == c)).map_or("en", |l| l.code)
    }

    /// Uses `code` (or `auto`) for speech, downloading its light pack first when needed.
    fn choose_voice(&mut self, code: &str) {
        if self.installing.is_some() { return; }
        if code == "auto" || crate::install::light_voice_bytes(code) == 0 {
            self.use_light_voice(code);
            return;
        }
        let (Some(deps), Some(handle)) = (self.deps.clone(), self.app_handle.clone()) else { return };
        self.installing = Some(0);
        self.setup_error = None;
        let code = code.to_owned();
        deps.runtime.spawn(async move {
            let mut shown = 0;
            let result = crate::install::download_light_voice(&code, |percent| if percent != shown {
                shown = percent;
                handle.update(move |s, _| { s.installing = Some(percent); });
            }).await;
            handle.update(move |s, _| {
                s.installing = None;
                match result {
                    Ok(()) => s.use_light_voice(&code),
                    Err(e) => s.setup_error = Some(format!("{e:#}")),
                }
            });
        });
    }

    fn use_light_voice(&mut self, code: &str) {
        let voice = &mut self.cfg_snapshot.voice;
        voice.enabled = true;
        voice.engine = SpeechEngineKind::Light;
        voice.language = code.to_owned();
        if code != "auto" && !voice.languages.iter().any(|c| c == code) { voice.languages.push(code.to_owned()); }
        self.reload_voice();
    }

    fn remove_voice(&mut self, code: &str) {
        let voice = &mut self.cfg_snapshot.voice;
        voice.languages.retain(|c| c != code);
        crate::install::remove_light_voice(code, &voice.languages);
        // Detecting needs two languages to choose between.
        if voice.engine == SpeechEngineKind::Light && (voice.language == code || voice.languages.len() < 2) {
            voice.language = voice.languages.first().cloned().unwrap_or_else(|| "en".into());
        }
        self.reload_voice();
    }

    /// Goes back to the larger English model that is already on this PC.
    fn use_moonshine(&mut self) {
        let Some(model) = zdive_core::config::find_moonshine_medium() else { return };
        let voice = &mut self.cfg_snapshot.voice;
        voice.enabled = true;
        voice.engine = SpeechEngineKind::Full;
        voice.language = "en".into();
        voice.stt_model_path = model;
        self.reload_voice();
    }

    fn reload_voice(&mut self) {
        self.commit_config(true);
        self.voice_installed = crate::install::voice_ready(&self.cfg_snapshot.voice);
        if let Some(d) = &self.deps {
            d.voice.reload(self.cfg_snapshot.voice.clone());
            self.voice_ui.ready = false;
            self.voice_ui.last_error = None;
            self.voice_ui.backend_label = "Loading voice…".into();
        }
    }

    fn find_run(&self, id: &str) -> Option<&RunTrace> {
        self.runs.iter().chain(&self.past_runs).find(|r| r.run_id == id)
    }

    fn run_task(&mut self, goal: &str) {
        if self.live_status.running { return; }
        self.text_steerer.reset();
        self.goal_edit = TextEdit::new(goal);
        self.submit_goal();
    }

    fn toggle_saved(&mut self, goal: &str) {
        let saved = &mut self.cfg_snapshot.saved_tasks;
        match saved.iter().position(|t| t == goal) {
            Some(i) => { saved.remove(i); }
            None => saved.push(goal.to_owned()),
        }
        self.commit_config(true);
    }

    fn clear_history(&mut self) {
        self.past_runs.clear();
        self.toast = crate::history::clear().err().map(|e| format!("{e:#}"));
    }

    fn set_ui_language(&mut self, code: &str) {
        self.cfg_snapshot.ui_language = code.to_owned();
        crate::i18n::set(code);
        self.commit_config(true);
    }

    fn test_current_byok(&mut self) {
        let (Some(deps), Some(handle)) = (self.deps.clone(), self.app_handle.clone()) else { return };
        if self.byok_testing { return; }
        self.commit_config(true);
        let kind = self.cfg_snapshot.provider.clone();
        let byok = self.cfg_snapshot.api().clone();
        let model = self.cfg_snapshot.model.clone();
        self.byok_testing = true;
        self.byok_test_status = None;
        deps.runtime.spawn(async move {
            let res = test_byok_connection(&kind, &byok, &model).await;
            handle.update(move |s, _| {
                s.byok_testing = false;
                match res {
                    Ok(msg) => {
                        s.byok_test_status = Some((true, msg.clone()));
                        s.toast = Some(msg);
                    }
                    Err(e) => {
                        let emsg = format!("{e:#}");
                        s.byok_test_status = Some((false, emsg.clone()));
                        s.toast = Some(emsg);
                    }
                }
            });
        });
    }

    fn start_recording_hotkey(&mut self) {
        self.recording_hotkey = !self.recording_hotkey;
        self.hotkey_error = None;
        if self.recording_hotkey {
            self.toast = Some("Press your new shortcut combination (Esc to cancel)".into());
        }
    }

    fn apply_recorded_hotkey(&mut self, chord: String) {
        self.recording_hotkey = false;
        self.hotkey_error = None;
        if self.deps.is_some() {
            if let Err(e) = crate::notch::rebind(&self.cfg_snapshot.hotkeys.toggle_notch, &chord) {
                let msg = e.to_string();
                self.hotkey_error = Some(msg.clone());
                self.toast = Some(msg);
                return;
            }
        }
        self.cfg_snapshot.hotkeys.toggle_notch = chord.clone();
        self.hotkey_edit = TextEdit::new(&chord);
        self.commit_config(true);
        self.toast = Some(format!("Shortcut updated · {}", chord));
    }

    fn prewarm_selected_provider(&self) {
        let Some(ref deps) = self.deps else { return };
        let providers = deps.harness.providers.for_account(self.cfg_snapshot.account_id(&self.cfg_snapshot.provider));
        let kind = self.cfg_snapshot.provider.clone();
        let model = self.cfg_snapshot.model.clone();
        let effort = self.cfg_snapshot.reasoning_effort;
        deps.runtime.spawn(async move {
            let _ = providers
                .warm_up_session(kind, &model, effort, zdive_agent::SYSTEM_PROMPT)
                .await;
        });
    }

    fn toggle_voice(&mut self) {
        if !self.voice_ui.ready {
            self.tab = ActiveTab::Models;
            self.settings_page = 1;
            return;
        }
        if let Some(ref deps) = self.deps {
            deps.voice.toggle_listening();
            crate::notch::wake();
            self.voice_ui = deps.voice.ui_state();
        }
    }

    fn select_microphone(&mut self, device: Option<String>) {
        self.cfg_snapshot.voice.input_device = device.clone();
        if let Some(ref deps) = self.deps {
            deps.voice.set_input_device(device.clone());
            crate::notch::wake();
            self.voice_ui = deps.voice.ui_state();
        }
        self.commit_config(true);
        self.toast = Some(format!(
            "Microphone · {}",
            device.as_deref().unwrap_or("System default")
        ));
    }

    fn refresh_microphones(&mut self) {
        self.input_devices = list_input_devices();
        self.toast = Some(format!("Found {} microphone(s)", self.input_devices.len()));
    }

    fn stop_active(&mut self) {
        if let Some(ref deps) = self.deps {
            let _ = zdive_cursor::emergency_release_all_inputs();
            deps.harness.lens.clear();
            deps.hub.request_cancel();
            self.toast = Some("Stopped active task (mic still listening)".into());
        }
    }

    fn clear_lens(&mut self) {
        if let Some(ref deps) = self.deps {
            deps.harness.lens.clear();
        }
        self.active_lens_label = None;
        self.toast = Some("Cleared Dive Lens selection".into());
    }

    fn check_network_now(&mut self) {
        let (Some(deps), Some(handle)) = (self.deps.clone(), self.app_handle.clone()) else {
            return;
        };
        if self.network_checking {
            return;
        }
        self.network_checking = true;
        let cfg = self.cfg_snapshot.clone();
        let rt = deps.runtime.clone();
        rt.spawn(async move {
            let snap = deps.harness.refresh_network_status(&cfg, true).await;
            crate::notch::wake();
            let summary = match &snap.status {
                zdive_core::NetworkStatus::Healthy { rtt_ms } => format!("Online · {} ms", rtt_ms),
                zdive_core::NetworkStatus::Degraded { rtt_ms, loss_pct, .. } => {
                    format!("Slow network · {} ms ({}% loss)", rtt_ms, loss_pct)
                }
                zdive_core::NetworkStatus::Offline { .. } => {
                    "Offline · no internet reachability".into()
                }
                zdive_core::NetworkStatus::Unknown => "Not checked".into(),
            };
            let toast = snap.user_prompt().unwrap_or_else(|| format!("Internet healthy ({})", summary));
            handle.update(move |s, _| {
                s.network_checking = false;
                s.network_summary = Some(summary);
                s.toast = Some(toast);
                s.sync_from_live();
            });
        });
    }

    fn commit_config(&mut self, save_to_disk: bool) {
        self.cfg_snapshot.model = self.model_edit.text.trim().to_string();
        self.cfg_snapshot.normalize_model_variant();
        self.model_edit = TextEdit::new(&self.cfg_snapshot.model);
        self.cfg_snapshot.save_model();
        let api = self.cfg_snapshot.accounts.iter_mut()
            .find(|a| a.kind.is_byok() && a.kind == self.cfg_snapshot.provider && a.selected)
            .map_or(&mut self.cfg_snapshot.byok, |a| &mut a.api);
        api.openai_api_key = self.openai_key_edit.text.trim().to_string();
        api.openai_base_url = self.openai_url_edit.text.trim().to_string();
        api.anthropic_api_key = self.anthropic_key_edit.text.trim().to_string();
        api.anthropic_base_url = self.anthropic_url_edit.text.trim().to_string();
        api.gemini_api_key = self.gemini_key_edit.text.trim().to_string();
        api.gemini_base_url = self.gemini_url_edit.text.trim().to_string();

        if let Some(ref deps) = self.deps {
            let account = self.cfg_snapshot.account_id(&self.cfg_snapshot.provider);
            deps.harness
                .providers
                .for_account(account)
                .invalidate_readiness(&self.cfg_snapshot.provider);
            *deps.config.write() = self.cfg_snapshot.clone();
            crate::notch::wake();
        }
        if save_to_disk {
            match self.cfg_snapshot.save() {
                Ok(_) => self.toast = Some("Saved settings".into()),
                Err(e) => self.toast = Some(format!("Save error: {}", e)),
            }
        }
    }

    fn trigger_provider_discovery(&mut self, live: bool) {
        let Some(deps) = self.deps.clone() else { return };
        let Some(handle) = self.app_handle.clone() else { return };
        self.discovery_version += 1;
        let version = self.discovery_version;
        self.discovering_providers = true;
        if live {
            self.toast = Some("Probing installed CLIs via ACP / app-server...".into());
        }
        deps.runtime.spawn(async move {
            let list = probe_all_providers(live).await;
            handle.update(move |s, _| {
                if version != s.discovery_version { return; }
                s.providers = list;
                s.connection_note = None;
                s.discovering_providers = false;
                if live {
                    s.toast = Some("Discovered live subscription models".into());
                }
            });
        });
    }

    fn run_deterministic_sandbox(&mut self) {
        let Some(deps) = self.deps.clone() else { return };
        let Some(handle) = self.app_handle.clone() else { return };
        if self.test_running {
            return;
        }
        self.test_running = true;
        let cfg = deps.config.read().clone();
        let rt = deps.runtime.clone();
        rt.spawn(async move {
            let res = run_sandbox_deterministic_tests(&deps.harness, &cfg).await;
            handle.update(move |s, _| {
                s.test_results.extend(res);
                s.test_running = false;
            });
        });
    }

    fn run_single_test(&mut self, name: &'static str, goal: String, mode: TestMode) {
        let Some(deps) = self.deps.clone() else { return };
        let Some(handle) = self.app_handle.clone() else { return };
        if self.test_running {
            return;
        }
        self.test_running = true;
        let cfg = deps.config.read().clone();
        let rt = deps.runtime.clone();
        rt.spawn(async move {
            let res = run_test_case(&deps.harness, &cfg, name, goal, mode).await;
            handle.update(move |s, _| {
                s.test_results.push(res);
                s.test_running = false;
                s.sync_from_live();
            });
        });
    }
}

fn inter_style(size: f32, weight: f32) -> TextStyle {
    // Joined scripts such as Bangla break apart when letters are pulled together.
    let tracking = if crate::i18n::is_english() { -0.014 } else { 0. };
    TextStyle::new(size, weight).tracking(size * tracking)
}
fn big_style(size: f32, weight: f32) -> TextStyle {
    TextStyle::new(size, weight).tracking(if crate::i18n::is_english() { size * -0.035 } else { 0. })
}

fn zinc_kit() -> Kit {
    thread_local!(static KIT: Kit = build_kit());
    KIT.with(Clone::clone)
}

fn build_kit() -> Kit {
    let mut k = rune_theme_opencode::kit(true).clone();
    let ty = &mut k.ty;
    for style in [&mut ty.ui, &mut ty.ui_medium, &mut ty.ui_compact, &mut ty.small,
        &mut ty.small_medium, &mut ty.body, &mut ty.body_medium, &mut ty.text_small,
        &mut ty.text_small_medium, &mut ty.text_xsmall, &mut ty.text_xsmall_medium, &mut ty.mono] {
        *style = inter_style(style.size, style.weight).lh(style.line_height);
    }
    k.c.page = bg_void();
    k.c.bg_base = bg_surface();
    k.c.bg_deep = bg_code();
    k.c.layer_01 = bg_surface();
    k.c.layer_02 = bg_elevated();
    k.c.layer_03 = bg_hover();
    k.c.layer_04 = Color::srgb(0x274A3D);
    k.c.bg_button_neutral = bg_elevated();
    k.c.bg_contrast = accent();
    k.c.text_contrast = on_accent();
    k.c.icon_contrast = on_accent();
    k.c.border_muted = border_subtle();
    k.c.border_base = border_subtle();
    k.c.border_strong = border_strong();
    k.c.border_focus = accent();
    k.c.text_base = text_primary();
    k.c.text_muted = text_muted();
    k.c.text_faint = text_dim();
    k.c.bg_accent = accent();
    k.c.text_accent = accent();
    k.c.icon_base = text_primary();
    k.c.icon_muted = text_muted();
    k.c.icon_accent = accent();
    k
}

fn welcome_marker() -> std::path::PathBuf {
    AppConfig::config_path().with_file_name("welcome-v1")
}

fn welcome(s: &CompanionState, page: usize, k: &Kit) -> El {
    let mut center = col().w_full().grow(1.).center().gap(14.);
    let heading = |title: &str| text(title.to_owned()).font(big_style(36., 700.).lh(48.)).color(text_primary());
    let note = |line: &str| text(line.to_owned()).font(inter_style(14., 420.).lh(21.)).color(text_muted());
    let next = |label: &'static str, id: &'static str, page| btn(label)
        .control_size(ControlSize::Large).variant(if page == 2 && !s.voice_ui.ready { ButtonVariant::GhostMuted } else { ButtonVariant::Contrast })
        .on_press(move |s: &mut CompanionState| s.setup_page = Some(page)).build(k).key(id);
    match page {
        0 => {
            let mut languages = row().gap(10.);
            for (code, name) in &s.languages {
                let (on, pick) = (*code == crate::i18n::code(), code.clone());
                languages = languages.child(row().key(format!("intro-{code}")).h(44.).px(18.).center().radius(22.)
                    .fill(if on { warm() } else { bg_elevated() }).hover_scale(1.04).press_scale(0.95)
                    .on_press(move |s: &mut CompanionState| s.set_ui_language(&pick))
                    .child(rune::text(name.clone()).font(TextStyle::new(14., 600.).lh(21.)).color(if on { on_accent() } else { text_primary() })));
            }
            center = center.child(shell::rise(logo(112.), 0)).child(shell::rise(heading("Welcome to Zdive"), 1))
                .child(shell::rise(note("Speak a task. Watch it happen. Change your mind as you go."), 2))
                .child(el().h(10.)).child(shell::rise(languages, 3)).child(el().h(16.))
                .child(shell::rise(next("Get started", "intro-go", 1), 4));
        }
        1 => {
            center = center.child(heading("Give your computer a voice command."))
                .child(note("Speech is transcribed on this PC. Use the shortcut to toggle your microphone."))
                .child(note("Commands and screen context go to your chosen model for planning."))
                .child(el().h(12.))
                .child(voice_setup(s, k))
                .child(el().h(8.))
                .child(next(if s.voice_ui.ready { "Continue" } else { "Continue with text" }, "voice-next", 2));
        }
        _ => {
            let mut choices = row().gap(10.).items_center();
            for provider in s.providers.iter().filter(|p| matches!(p.kind, ProviderKind::Antigravity | ProviderKind::Codex)) {
                choices = choices.child(provider_button(s, provider, k, "welcome"));
            }
            let available = s.providers.iter().any(|p| p.kind == s.cfg_snapshot.provider && p.installed);
            center = center.child(logo(84.)).child(heading("You’re in control."))
                .child(note(&format!("{} toggles the microphone. Stop on the notch ends the task.", s.cfg_snapshot.hotkeys.toggle_notch)))
                .child(note("Try saying “Open YouTube” or type a command below the timeline."))
                .child(el().h(12.))
                .child(note(&format!("{}  ·  {}", s.cfg_snapshot.model_pill_label(),
                    if available { "Provider detected" } else { "Choose one provider to get started" })))
                .child(choices)
                .child(text(s.connection_note.clone().unwrap_or_else(||
                    "Windows installs the CLI and its dependencies. Sign in with your own account.".into()))
                    .w(560.).wrap().font(inter_style(12., 400.).lh(17.)).color(text_muted()))
                .child(row().gap(12.).items_center()
                    .child(btn("Choose model").variant(ButtonVariant::Neutral).control_size(ControlSize::Large)
                        .on_press(|s: &mut CompanionState| s.finish_setup(true)).build(k).key("choose-model"))
                    .child(btn("Open Zdive").variant(ButtonVariant::Contrast).control_size(ControlSize::Large)
                        .on_press(|s: &mut CompanionState| s.finish_setup(false)).build(k).key("finish")));
        }
    }
    let mut dots = row().w_full().h(68.).center().gap(6.);
    for i in 0..3 {
        dots = dots.child(el().size(if page == i { 20. } else { 6. }, 6.).radius(3.)
            .fill(if page == i { text_primary() } else { border_strong() }));
    }
    col().w_full().h_full().fill(bg_void())
        .child(row().w_full().h(68.).px(24.).justify_between().items_center()
            .child(btn("Back").variant(ButtonVariant::GhostMuted).disabled(page == 0)
                .on_press(move |s: &mut CompanionState| s.setup_page = Some(page.saturating_sub(1)))
                .build(k).key("intro-back").opacity(if page == 0 { 0. } else { 1. }))
            .child(btn("Skip setup").variant(ButtonVariant::GhostMuted)
                .on_press(|s: &mut CompanionState| s.finish_setup(false)).build(k).key("intro-skip")))
        .child(center).child(dots)
}

fn build_custom_titlebar(s: &CompanionState) -> El {
    let win_btn = |key: &'static str, ic: &'static Icon, hover_bg: Color, label: &'static str| {
        row()
            .key(key)
            .w(42.0)
            .h(34.0)
            .center()
            .fill(Color::TRANSPARENT)
            .hover(hover_bg)
            .role("button")
            .label(label)
            .child(icon(ic, 12.5).color(text_muted()))
    };

    let status_pill = if s.recording_hotkey {
        row()
            .px(8.0)
            .py(2.0)
            .radius(5.0)
            .fill(text_primary().alpha(0.14))
            .border(1.0, text_primary().alpha(0.55))
            .child(
                text("Recording shortcut · Press keys (Esc to cancel)")
                    .font(inter_style(10.5, 500.0).lh(13.0))
                    .color(text_primary()),
            )
    } else if let Some(ref cli_boot) = s.cli_startup {
        row()
            .px(8.0)
            .py(2.0)
            .radius(5.0)
            .fill(bg_elevated())
            .border(1.0, border_strong())
            .child(
                text(format!("First-time startup · {cli_boot}"))
                    .font(inter_style(10.5, 550.0).lh(13.0))
                    .color(text_primary()),
            )
    } else {
        el()
    };

    row()
        .key("custom-titlebar")
        .w_full()
        .h(34.0)
        .items_center()
        .child(
            row()
                .grow(1.0)
                .h_full()
                .px(12.0)
                .gap(8.0)
                .items_center()
                .window_drag()
                .child(el().w(78.0))
                .child(status_pill)
                .child(el().grow(1.0)),
        )
        .child(
            win_btn("win-min", &ICON_WIN_MIN, bg_hover(), "Minimize")
                .on_press(|_: &mut CompanionState, tx: &mut Tx| tx.minimize()),
        )
        .child(
            win_btn("win-max", &ICON_WIN_MAX, bg_hover(), "Maximize")
                .on_press(|_: &mut CompanionState, tx: &mut Tx| tx.toggle_maximized()),
        )
        .child(
            win_btn("win-close", &ICON_WIN_CLOSE, Color::srgb(0xB91C1C), "Close")
                .on_press(|_: &mut CompanionState, tx: &mut Tx| tx.close_window()),
        )
}

fn voice_banner(s: &CompanionState, k: &Kit) -> Option<El> {
    if s.voice_installed && s.installing.is_none() {
        return None;
    }
    let content = if let Some(p) = s.installing {
        download_bar(p)
    } else {
        row().w_full().items_center().justify_between().gap(12.0)
            .child(col().grow(1.0).shrink().min_w(0.0).gap(2.0)
                .child(text("Add your voice").font(inter_style(13.5, 620.0).lh(18.0)).color(text_primary()))
                .child(text(s.setup_error.clone().unwrap_or_else(||
                    "Small voice packs for 75 languages. Speech stays on this PC.".into()))
                    .font(inter_style(12., 430.0).lh(16.0)).color(text_muted()).truncate()))
            .child(light_voice_button(s, k, "banner-install-voice"))
    };

    Some(
        row()
            .w_full()
            .px(24.0)
            .pt(12.0)
            .child(
                row()
                    .w_full()
                    .px(14.0)
                    .py(10.0)
                    .radius(10.0)
                    .fill(bg_surface())
                    .border(1.0, border_strong())
                    .child(content),
            ),
    )
}

pub fn view(s: &CompanionState, _cx: &mut Cx<CompanionState>) -> El {
    let k = zinc_kit();

    let inner = if let Some(t) = s.splash {
        pages::splash(t)
    } else if let Some(page) = s.setup_page {
        welcome(s, page, &k)
    } else {
        let mut main_col = col().grow(1.0).shrink().min_w(0.0).h_full();
        if let Some(banner) = voice_banner(s, &k) {
            main_col = main_col.child(banner);
        }
        main_col = main_col.child(match s.tab {
            ActiveTab::Timeline if (s.home && !s.live_status.running) || s.runs.is_empty() && s.selected_run_id.is_none() => shell::home(s, &k),
            ActiveTab::Timeline => rise_page("thread", col().w_full().grow(1.).shrink().min_h(0.)
                .child(build_timeline_pane(s, &k))
                .child(build_top_composer(s, &k))),
            ActiveTab::Models => rise_page("settings", build_models_pane(s, &k)),
            ActiveTab::Tests => build_timeline_pane(s, &k),
            ActiveTab::Guide => rise_page("guide", pages::guide(s)),
            ActiveTab::About => rise_page("about", pages::about(s)),
            ActiveTab::History => rise_page("history", shell::history(s, &k)),
        });
        row().w_full().grow(1.).shrink().min_h(0.).child(shell::rail(s)).child(main_col)
    };

    col().w_full().h_full().fill(bg_void())
        .radial_gradient([0.62, 0.0], 900., [(0., Color::srgb(0x0E3A2D).alpha(0.75)), (1., Color::srgb(0x05110D).alpha(0.))])
        .child(build_custom_titlebar(s))
        .child(inner.grow(1.0).shrink().min_h(0.0))
}

fn rise_page(key: &'static str, page: El) -> El {
    page.key(key).transition(Transition::offset(0., 12.).combined(Transition::opacity()))
}

fn build_top_composer(s: &CompanionState, k: &Kit) -> El {
    let input = TextInput::new(&s.goal_edit)
        .width(None)
        .height(44.0)
        .plain()
        .placeholder(tr("What would you like to do?").into_owned())
        .on_edit(|s: &mut CompanionState| &mut s.goal_edit)
        .on_change(|s: &mut CompanionState, _| s.handle_goal_changed())
        .on_submit(|s: &mut CompanionState, _| s.submit_goal())
        .build(k)
        .label("Command prompt");

    let (mic_fill, mic_ink) = if s.voice_ui.listening { (warm(), on_accent()) } else { (bg_elevated(), text_primary()) };
    let top_row = row().w_full().gap(8.0).items_center()
        .child(el().grow(1.0).shrink().min_w(0.0).child(input))
        .child(shell::composer_button(&ICON_MIC, "Voice", "btn-voice", mic_fill, mic_ink, |s| s.toggle_voice()))
        .child(shell::send_button(s.live_status.running));

    let message = if s.live_status.running { Some(&s.live_status.status_text) }
        else if !s.voice_ui.partial_transcript.is_empty() { Some(&s.voice_ui.partial_transcript) }
        else { s.toast.as_ref() };
    let mut panel = col().w_full().px(24.).pb(22.).pt(10.).gap(10.);
    if let Some(ref cli_boot) = s.cli_startup {
        panel = panel.child(
            row()
                .w_full()
                .px(12.)
                .py(8.)
                .gap(8.)
                .items_center()
                .fill(bg_elevated())
                .radius(10.)
                .border(1., border_strong())
                .child(
                    text("CLI STARTUP")
                        .font(inter_style(10.5, 650.))
                        .color(text_primary()),
                )
                .child(
                    text(format!("{cli_boot} First-time CLI boot takes a few seconds — subsequent turns stay warm."))
                        .grow(1.)
                        .shrink()
                        .min_w(0.)
                        .font(inter_style(12., 450.))
                        .color(text_muted())
                        .truncate(),
                ),
        );
    }
    if let Some(ref net_msg) = s.live_status.network_prompt {
        let badge = s
            .live_status
            .network_badge
            .as_deref()
            .unwrap_or("Network notice");
        panel = panel.child(
            row()
                .w_full()
                .px(12.)
                .py(8.)
                .gap(8.)
                .items_center()
                .fill(Color::srgb(0x241B08))
                .radius(10.)
                .border(1., Color::srgb(0x6B4A0E))
                .child(
                    text(badge.to_string())
                        .font(inter_style(11.5, 650.))
                        .color(Color::srgb(0xFBBF24)),
                )
                .child(
                    text(net_msg.clone())
                        .grow(1.)
                        .shrink()
                        .min_w(0.)
                        .font(inter_style(12., 450.))
                        .color(Color::srgb(0xFDE68A))
                        .truncate(),
                ),
        );
    }
    if let Some(ref lens_label) = s.active_lens_label {
        panel = panel.child(
            row()
                .w_full()
                .px(12.)
                .py(7.)
                .gap(8.)
                .items_center()
                .justify_between()
                .fill(Color::srgb(0x111C2D))
                .radius(10.)
                .border(1., Color::srgb(0x2563EB))
                .child(
                    text(lens_label.clone())
                        .grow(1.)
                        .shrink()
                        .min_w(0.)
                        .font(inter_style(11.8, 550.))
                        .color(Color::srgb(0x93C5FD))
                        .truncate(),
                )
                .child(
                    btn("Clear")
                        .variant(ButtonVariant::GhostMuted)
                        .control_size(ControlSize::Small)
                        .on_press(|s: &mut CompanionState| s.clear_lens())
                        .build(k)
                        .key("btn-clear-lens"),
                ),
        );
    }
    if s.live_status.running && !s.live_status.thinking_text.is_empty() {
        panel = panel.child(text(format!("Thinking  ·  {}", s.live_status.thinking_text))
            .font(inter_style(13., 500.)).color(text_primary()).truncate());
    }
    if let Some(msg) = message {
        panel = panel.child(text(msg.clone()).font(inter_style(12., 450.)).color(text_muted()).truncate());
    }
    panel.child(top_row.px(10.).py(8.).fill(bg_surface()).radius(30.)
        .border(1.5, if s.voice_ui.listening { warm() } else { border_strong() })
        .shadow(14., 40., Color::srgb(0x000000).alpha(0.35)))
}

fn build_timeline_pane(s: &CompanionState, k: &Kit) -> El {
    let selected = s
        .selected_run_id
        .as_deref()
        .and_then(|id| s.find_run(id))
        .or_else(|| s.runs.last());

    let Some(run) = selected else {
        return shell::home(s, k);
    };

    let run_id = run.run_id.clone();
    let json_id = run_id.clone();
    let (again, save) = (run.goal.clone(), run.goal.clone());
    let saved = s.cfg_snapshot.saved_tasks.contains(&run.goal);
    let state = match run.success { Some(true) => "Completed", Some(false) => "Stopped", None => "Running" };
    let is_latest = s.runs.last().is_some_and(|l| l.run_id == run.run_id);
    let shown_model = if is_latest && run.model != s.cfg_snapshot.model {
        format!("{} (next: {})", short_model(&run.model), s.cfg_snapshot.model_display_name())
    } else {
        short_model(&run.model)
    };
    let header = row().w_full().px(28.).py(20.).gap(8.).items_center()
        .child(col().grow(1.).shrink().min_w(0.).gap(6.)
            .child(rune::text(run.goal.clone()).font(big_style(25., 700.).lh(33.)).color(text_primary()).truncate())
            .child(text(format!("{}   ·   {}   ·   {:.2} s", tr(state), shown_model, run.total_ms.unwrap_or(0) as f64 / 1000.))
                .font(inter_style(12., 450.)).color(text_dim())))
        .child(btn("New task").variant(ButtonVariant::Contrast)
            .on_press(|s: &mut CompanionState| {
                if let Some(ref d) = s.deps { d.new_session_signal.store(true, Ordering::SeqCst); }
                s.home = true;
            }).build(k).key("new-session-btn"))
        .child(btn("Run again").disabled(s.live_status.running)
            .on_press(move |s: &mut CompanionState| s.run_task(&again)).build(k).key("run-again"))
        .child(btn(if saved { "Saved" } else { "Save task" }).variant(if saved { ButtonVariant::GhostMuted } else { ButtonVariant::Neutral })
            .on_press(move |s: &mut CompanionState| s.toggle_saved(&save)).build(k).key("save-task"))
        .child(btn(if s.details {"Summary"} else {"Details"})
            .variant(ButtonVariant::Neutral).on_press(|s: &mut CompanionState| s.details = !s.details).build(k).key("details"))
        .child(btn("Copy").icon(&ICON_COPY).variant(ButtonVariant::GhostMuted)
            .on_press(move |s: &mut CompanionState| {
                if let Some(r) = s.find_run(&run_id) { s.copy_text(&r.to_markdown(), "Markdown"); }
            }).build(k).key("copy-md"))
        .child(btn("JSON").variant(ButtonVariant::GhostMuted)
            .on_press(move |s: &mut CompanionState| {
                if let Some(r) = s.find_run(&json_id) { s.copy_text(&r.to_json_pretty(), "JSON"); }
            }).build(k).key("copy-json"));

    // Long sessions stay smooth: only the newest part of a run is laid out.
    let limit = if s.details { 60 } else { 160 };
    let mut shown = 0;
    let first = run.events.iter().position(|e| matches!(e.kind, TraceEventKind::RunStarted | TraceEventKind::ContextHandoff
        | TraceEventKind::WordSteer | TraceEventKind::ToolResult | TraceEventKind::Error | TraceEventKind::RunCompleted
        | TraceEventKind::RunCancelled) || e.kind == TraceEventKind::ModelThought && e.title == "Plan Thought");
    let mut feed = col().w_full().px(28.0).py(8.0).gap(if s.details { 10. } else { 0. });
    for (idx, ev) in run.events.iter().enumerate().rev().take(limit) {
        if !s.details {
            let (label, body) = match ev.kind {
                TraceEventKind::RunStarted => ("You", ev.content.trim_start_matches("Goal: ")),
                TraceEventKind::ContextHandoff => ("Handoff", ev.content.as_str()),
                TraceEventKind::WordSteer => ("Update", ev.content.split(" | New:").next()
                    .unwrap_or_default().trim_start_matches("Full: ").trim_matches('"')),
                TraceEventKind::ModelThought if ev.title == "Plan Thought" => ("Thinking", ev.content.as_str()),
                TraceEventKind::ToolResult => ("Action", ev.content.as_str()),
                TraceEventKind::Error => ("Error", ev.content.as_str()),
                TraceEventKind::RunCompleted => ("Done", ev.content.as_str()),
                TraceEventKind::RunCancelled => ("Stopped", ev.content.as_str()),
                _ => continue,
            };
            let last = first == Some(idx);
            let item = shell::step(&ev.id.to_string(), shown, last, label, body, ev.duration_ms);
            shown += 1;
            feed = feed.child(item);
            continue;
        }
        let (accent, tag) = match ev.kind {
            TraceEventKind::ContextHandoff => (text_primary(), "HANDOFF"),
            TraceEventKind::ReadinessCheck => (text_muted(), "READY"),
            TraceEventKind::LocalDecision => (text_primary(), "LOCAL"),
            TraceEventKind::WordSteer | TraceEventKind::UserUtterance => (text_primary(), "3-WORD STEER"),
            TraceEventKind::DomChangeSteer => (text_primary(), "DOM EVENT"),
            TraceEventKind::DomSnapshot => (text_muted(), "UIA DOM"),
            TraceEventKind::ModelThought => (text_primary(), "THOUGHT"),
            TraceEventKind::StreamAction => (text_primary(), "STREAM"),
            TraceEventKind::ToolCall => (text_primary(), "TOOL CALL"),
            TraceEventKind::ToolResult => (text_primary(), "RESULT"),
            TraceEventKind::Verification => (text_primary(), "VERIFY"),
            TraceEventKind::LensSelection => (text_primary(), "LENS"),
            TraceEventKind::Error => (text_primary(), "ERROR"),
            TraceEventKind::RunCompleted => (text_primary(), "COMPLETED"),
            TraceEventKind::RunCancelled => (text_primary(), "CANCELLED"),
            _ => (text_muted(), "INFO"),
        };

        let event_id = ev.id.clone();
        let copy_lbl = format!("Step {} {}", ev.step, tag);
        let time_str = ev.timestamp.format("%H:%M:%S%.3f").to_string();

        let mut card_inner = col()
            .grow(1.0)
            .shrink()
            .min_w(0.0)
            .px(14.0)
            .py(11.0)
            .gap(6.0)
            .child(
                row()
                    .w_full()
                    .gap(8.0)
                    .items_center()
                    .child(pill_badge(&format!("S{} · {}", ev.step, tag), accent))
                    .child(
                        text(ev.title.clone())
                            .font(inter_style(13.0, 600.0).lh(17.0))
                            .color(text_primary())
                            .truncate()
                            .grow(1.0)
                            .shrink()
                            .min_w(0.0),
                    )
                    .child(
                        text(match ev.duration_ms {
                            Some(ms) => format!("{}ms · {}", ms, time_str),
                            None => time_str,
                        })
                        .font(inter_style(11.0, 400.0).lh(14.0))
                        .color(text_dim()),
                    )
                    .child(
                        btn("Copy")
                            .variant(ButtonVariant::GhostMuted)
                            .control_size(ControlSize::Small)
                            .on_press(move |s: &mut CompanionState| {
                                if let Some(ev) = s.runs.iter().chain(&s.past_runs).flat_map(|r| &r.events).find(|e| e.id == event_id) {
                                    s.copy_text(&ev.to_markdown(), &copy_lbl);
                                }
                            })
                            .build(k)
                            .key(format!("copy-ev-{idx}")),
                    ),
            );

        if let Some(ref args) = ev.tool_args {
            let pretty = serde_json::to_string_pretty(args).unwrap_or_default();
            card_inner = card_inner.child(code_block(&pretty, text_primary()));
        }

        if !ev.content.trim().is_empty() {
            let is_code = matches!(
                ev.kind,
                TraceEventKind::DomSnapshot | TraceEventKind::DomChangeSteer
            );
            if is_code {
                card_inner = card_inner.child(code_block(ev.content.trim(), text_muted()));
            } else {
                card_inner = card_inner.child(
                    text(ev.content.trim().to_string())
                        .font(inter_style(12.5, 400.0).lh(18.0))
                        .color(text_primary().alpha(0.9))
                        .wrap(),
                );
            }
        }

        let card = row()
            .key(format!("ev-card-{}", ev.id))
            .w_full()
            .radius(9.0)
            .fill(bg_surface())
            .border(1.0, border_subtle())
            .clip_rounded(9.0)
            .child(card_inner);

        feed = feed.child(card);
    }

    col()
        .grow(1.0)
        .shrink()
        .min_h(0.0)
        .w_full()
        .child(header)
        .child(
            feed.grow(1.0)
                .shrink()
                .min_h(0.0)
                .scroll(ScrollSpec::default()),
        )
}

fn provider_button(s: &CompanionState, p: &ProviderStatus, k: &Kit, prefix: &str) -> El {
    let kind = p.kind.clone();
    if kind.is_byok() {
        let pk = kind.clone();
        return btn("Configure API")
            .variant(ButtonVariant::Neutral)
            .on_press(move |s: &mut CompanionState| {
                let id = s.cfg_snapshot.account_id(&pk);
                s.choose_account(pk.clone(), id);
                s.settings_page = 0;
            })
            .build(k)
            .key(format!("{prefix}-{}", p.id));
    }
    let installed = p.installed;
    let is_signed_in = p.signed_in == Some(true);
    let verb = if s.connecting.as_ref() == Some(&kind) {
        if s.logging_out { "Signing out…" } else if installed { "Signing in…" } else { "Installing…" }
    } else if is_signed_in {
        "Signed in"
    } else if installed {
        "Sign in"
    } else if crate::dependencies::package(&kind).is_some() {
        "Install"
    } else {
        "Setup guide"
    };
    let label = if prefix == "welcome" {
        format!("{verb}  ·  {}", kind.short_name())
    } else {
        verb.to_string()
    };
    btn(label)
        .variant(if is_signed_in { ButtonVariant::GhostMuted } else { ButtonVariant::Neutral })
        .disabled(is_signed_in || s.connecting.is_some() || s.discovering_providers || s.live_status.running)
        .on_press(move |s: &mut CompanionState| s.connect_provider(kind.clone(), installed, false))
        .build(k)
        .key(format!("{prefix}-{}", p.id))
}

fn megabytes(bytes: u64) -> String { format!("{} MB", bytes.div_ceil(1_000_000)) }

fn download_bar(percent: u8) -> El {
    row().w_full().items_center().justify_between().gap(16.)
        .child(rune::text(trf("Downloading voice pack: {}%", &percent.to_string())).font(inter_style(13., 600.)).color(text_primary()))
        .child(row().w(280.).h(6.).radius(3.).fill(bg_hover())
            .child(el().h(6.).radius(3.).fill(accent()).animated_width(2.8 * percent as f32, rune::Spring::new(0.4, 0.))))
}

/// One click to a working microphone in the most likely language.
fn light_voice_button(s: &CompanionState, k: &Kit, key: &'static str) -> El {
    let code = s.suggested_voice();
    let name = tiny::LANGUAGES.iter().find(|l| l.code == code).map_or(code, |l| l.name);
    let size = crate::install::light_voice_bytes(code);
    let label = if size == 0 { trf("Use {}", name) } else { trf("Install {}", &format!("{name}  ·  {}", megabytes(size))) };
    btn(label).variant(ButtonVariant::Contrast).control_size(ControlSize::Large)
        .on_press(move |s: &mut CompanionState| s.choose_voice(code)).build(k).key(key)
}

fn voice_setup(s: &CompanionState, k: &Kit) -> El {
    let mut panel = col().w_full().gap(12.).items_center();
    if let Some(p) = s.installing {
        return panel.child(row().w(480.).child(download_bar(p)));
    }
    if s.voice_installed && s.voice_ui.last_error.is_none() {
        return panel.child(field_label(&if s.voice_ui.ready {
            trf("{} is ready on this computer.", &s.voice_ui.backend_label)
        } else {
            tr("Checking speech files…").into_owned()
        }));
    }
    if let Some(error) = &s.setup_error {
        panel = panel.child(text(error.clone()).w(440.).wrap().color(text_muted()));
    }
    panel.child(light_voice_button(s, k, "install-voice"))
        .child(field_label("Small voice packs for 75 languages. Speech stays on this PC."))
}

/// The larger English recognizer, for people who prefer it over the light packs.
fn larger_voice(s: &CompanionState, k: &Kit) -> El {
    let active = s.cfg_snapshot.voice.engine == SpeechEngineKind::Full;
    let action = if active && s.voice_installed {
        pill_badge("In use", accent())
    } else if moonshine_medium_installed() {
        btn("Use").on_press(|s: &mut CompanionState| s.use_moonshine()).build(k).key("use-moonshine")
    } else {
        btn("Install (333 MB)").disabled(s.installing.is_some())
            .on_press(|s: &mut CompanionState| s.install_voice()).build(k).key("install-moonshine")
    };
    section_card("Larger English model", row().w_full().gap(16.).items_center().justify_between()
        .child(text("Moonshine Medium. English only, a bigger download and more memory.")
            .font(inter_style(12.5, 430.).lh(18.)).color(text_muted()).wrap().grow(1.).shrink().min_w(0.))
        .child(action))
}

fn build_models_pane(s: &CompanionState, k: &Kit) -> El {
    let active_provider = s.providers.iter().find(|p| p.kind == s.cfg_snapshot.provider);
    let provider_models: Vec<ModelInfo> = active_provider
        .map(|p| p.models.clone())
        .filter(|m| !m.is_empty())
        .unwrap_or_else(|| fallback_models(&s.cfg_snapshot.provider));
    let supported_efforts: Vec<ReasoningEffort> = if s.cfg_snapshot.provider.is_byok() {
        Vec::new()
    } else {
        provider_models
            .iter()
            .find(|m| m.id == s.cfg_snapshot.model)
            .map(|m| {
                m.supported_efforts
                    .iter()
                    .filter_map(|e| ReasoningEffort::from_str_loose(e))
                    .collect::<Vec<_>>()
            })
            .unwrap_or_else(|| {
                active_provider
                    .map(|p| {
                        p.effort_levels
                            .iter()
                            .filter_map(|e| ReasoningEffort::from_str_loose(e))
                            .collect()
                    })
                    .unwrap_or_else(|| {
                        vec![
                            ReasoningEffort::Low,
                            ReasoningEffort::Medium,
                            ReasoningEffort::High,
                            ReasoningEffort::XHigh,
                        ]
                    })
            })
    };
    let effort_labels: Vec<&'static str> = supported_efforts.iter().map(|e| e.label()).collect();
    let effort_idx = supported_efforts
        .iter()
        .position(|e| *e == s.cfg_snapshot.reasoning_effort)
        .unwrap_or(0);

    let header = row()
        .w_full()
        .items_center()
        .justify_between()
        .child(
            col()
                .gap(2.0)
                .child(
                    text("Settings")
                        .font(big_style(28.0, 700.0).lh(36.0))
                        .color(text_primary()),
                )
                .child(
                    text("Choose how Zdive works on this computer.")
                        .font(inter_style(12.5, 400.0).lh(17.0))
                        .color(text_muted()),
                ),
        )
        .child(
            row()
                .gap(8.0)
                .child(
                    btn(if s.discovering_providers {
                        "Discovering..."
                    } else {
                        "Refresh models"
                    })
                    .disabled(s.discovering_providers)
                    .variant(ButtonVariant::Neutral)
                    .control_size(ControlSize::Regular)
                    .on_press(|s: &mut CompanionState| s.trigger_provider_discovery(true))
                    .build(k)
                    .key("btn-discover"),
                )
                .child(
                    btn("Save")
                        .variant(ButtonVariant::Contrast)
                        .control_size(ControlSize::Regular)
                        .on_press(|s: &mut CompanionState| s.commit_config(true))
                        .build(k)
                        .key("btn-save"),
                ),
        );

    // Active Provider chips
    let mut prov_chips = row().w_full().flex_wrap().gap(6.0);
    for p in ProviderKind::all() {
        let active = s.cfg_snapshot.provider == *p;
        let pk = p.clone();
        prov_chips = prov_chips.child(
            row()
                .key(format!("prov-{}", p.id()))
                .px(11.0)
                .py(6.0)
                .radius(7.0)
                .fill(if active {
                    text_primary().alpha(0.14)
                } else {
                    bg_elevated()
                })
                .border(
                    1.0,
                    if active {
                        text_primary().alpha(0.55)
                    } else {
                        border_subtle()
                    },
                )
                .hover(bg_hover())
                .on_press(move |s: &mut CompanionState| {
                    let id = s.cfg_snapshot.account_id(&pk);
                    s.choose_account(pk.clone(), id);
                })
                .child(
                    text(p.short_name())
                        .font(inter_style(12.0, if active { 600.0 } else { 400.0 }).lh(15.0))
                        .color(if active { text_primary() } else { text_muted() }),
                ),
        );
    }

    // Quick-pick models for active provider (always populated from live catalog or fallback)
    let mut model_chips = row().w_full().flex_wrap().gap(6.0);
    for m in provider_models.iter().take(14) {
            let selected = s.cfg_snapshot.model == m.id;
            let mid = m.id.clone();
            let sup_effs = m.supported_efforts.clone();
            model_chips = model_chips.child(
                row()
                    .key(format!("mod-{}", m.id))
                    .px(9.0)
                    .py(5.0)
                    .radius(6.0)
                    .fill(if selected { bg_hover() } else { bg_code() })
                    .border(
                        1.0,
                        if selected {
                            text_primary().alpha(0.6)
                        } else {
                            border_subtle()
                        },
                    )
                    .hover(bg_hover())
                    .on_press(move |s: &mut CompanionState| {
                        s.cfg_snapshot.model = mid.clone();
                        s.model_edit = TextEdit::new(&mid);
                        if !sup_effs.is_empty()
                            && !sup_effs
                                .iter()
                                .any(|e| e.eq_ignore_ascii_case(s.cfg_snapshot.reasoning_effort.as_str()))
                        {
                            if let Some(first) = sup_effs
                                .first()
                                .and_then(|e| ReasoningEffort::from_str_loose(e))
                            {
                                s.cfg_snapshot.reasoning_effort = first;
                            }
                        }
                        s.commit_config(true);
                        s.prewarm_selected_provider();
                    })
                    .child(
                        text(m.name.clone())
                            .font(inter_style(11.5, if selected { 600.0 } else { 400.0 }).lh(14.0))
                            .color(if selected { text_primary() } else { text_muted() }),
                    ),
            );
        }

    let active_card = section_card(
        "Model",
        col()
            .w_full()
            .gap(12.0)
            .child(prov_chips)
            .child(accounts::picker(s, k, &s.cfg_snapshot.provider, "model"))
            .child(
                row()
                    .w_full()
                    .gap(12.0)
                    .items_center()
                    .child(
                        col()
                            .grow(1.0)
                            .shrink()
                            .min_w(0.0)
                            .gap(4.0)
                            .child(field_label("Model ID"))
                            .child(
                                TextInput::new(&s.model_edit)
                                    .width(None)
                                    .on_edit(|s: &mut CompanionState| &mut s.model_edit)
                                    .on_blur(|s: &mut CompanionState, _| {
                                        s.commit_config(true);
                                        s.prewarm_selected_provider();
                                    })
                                    .build(k)
                                    .label("Model ID"),
                            ),
                    )
                    .child(if !effort_labels.is_empty() {
                        let choices = supported_efforts.clone();
                        col()
                            .gap(4.0)
                            .child(field_label("Reasoning Effort"))
                            .child(
                                SegmentedControl::new(&effort_labels, Some(effort_idx))
                                    .key("seg-effort")
                                    .fit()
                                    .on_pick(move |s: &mut CompanionState, idx: usize, _| {
                                        if let Some(&eff) = choices.get(idx) {
                                            s.cfg_snapshot.reasoning_effort = eff;
                                            s.commit_config(true);
                                            s.prewarm_selected_provider();
                                        }
                                    })
                                    .build(k),
                            )
                    } else {
                        el()
                    }),
            )
            .child(model_chips)
            .child(if s.cfg_snapshot.provider.is_byok() {
                build_byok_config_section(s, k)
            } else if let Some(p) = s.providers.iter().find(|p| p.kind == s.cfg_snapshot.provider) {
                row().gap(12.).items_center().child(accounts::controls(s,p,k,"selected"))
                    .child(field_label(s.connection_note.as_deref().unwrap_or(
                        if p.signed_in == Some(true) { p.account_email.as_deref().unwrap_or("Signed in and ready on this PC.") }
                        else if p.signed_in == Some(false) { "Sign in to connect your account." }
                        else if p.installed { "Installed. Manage access in the provider window." }
                        else if crate::dependencies::package(&p.kind).is_some() { "Windows Package Manager will install the CLI and dependencies." }
                        else { "Follow the setup guide, then refresh models." })))
            } else {el()}),
    );

    // Subscription CLI roster table (aligned fixed columns, zero overlap)
    let mut roster = col().w_full().gap(6.0);
    for p in &s.providers {
        let badge_color = if p.installed { text_primary() } else { text_dim() };
        roster = roster.child(
            row()
                .key(format!("roster-{}", p.id))
                .w_full()
                .px(12.0)
                .py(9.0)
                .radius(7.0)
                .fill(bg_code())
                .border(1.0, border_subtle())
                .items_center()
                .gap(12.0)
                .child(
                    text(s.cfg_snapshot.account(&p.kind)
                        .map(|a| format!("{} · {}", p.short_label, a.name))
                        .unwrap_or_else(|| p.label.clone()))
                        .font(inter_style(12.5, 500.0).lh(16.0))
                        .color(text_primary())
                        .w(168.0)
                        .truncate(),
                )
                .child(
                    row()
                        .w(86.0)
                        .child(pill_badge(
                            if p.kind.is_byok() {
                                "Built in"
                            } else if p.signed_in == Some(true) {
                                "Signed in"
                            } else if p.installed {
                                "Installed"
                            } else {
                                "Optional"
                            },
                            badge_color,
                        )),
                )
                .child(text(format!("{}  ·  {} model{}", p.protocol, p.models.len(), if p.models.len() == 1 { "" } else { "s" }))
                    .font(inter_style(11.5, 400.).lh(15.)).color(text_muted())
                    .truncate().grow(1.).shrink().min_w(0.))
                .child(accounts::controls(s, p, k, "roster")),
        );
    }
    let roster_card = col().w_full().gap(14.)
        .child(accounts::panel(s, k))
        .child(section_card("Provider availability", col().w_full().gap(10.)
            .child(field_label(s.connection_note.as_deref().unwrap_or("Access applies to the selected account for each provider.")))
            .child(roster)));

    // Microphone & Always-On Voice selector card
    let mut mic_chips = row().w_full().flex_wrap().gap(6.0);
    let default_selected = self_mic_matches(&s.cfg_snapshot.voice.input_device, None);
    mic_chips = mic_chips.child(
        row()
            .key("mic-default")
            .px(11.0)
            .py(6.0)
            .radius(7.0)
            .fill(if default_selected {
                text_primary().alpha(0.14)
            } else {
                bg_elevated()
            })
            .border(
                1.0,
                if default_selected {
                    text_primary().alpha(0.55)
                } else {
                    border_subtle()
                },
            )
            .hover(bg_hover())
            .on_press(|s: &mut CompanionState| s.select_microphone(None))
            .child(
                text("System default")
                    .font(inter_style(12.0, if default_selected { 600.0 } else { 400.0 }).lh(15.0))
                    .color(if default_selected { text_primary() } else { text_muted() }),
            ),
    );
    for (idx, dev) in s.input_devices.iter().enumerate() {
        let selected = self_mic_matches(&s.cfg_snapshot.voice.input_device, Some(dev.as_str()));
        let dev_clone = dev.clone();
        mic_chips = mic_chips.child(
            row()
                .key(format!("mic-dev-{idx}"))
                .px(11.0)
                .py(6.0)
                .radius(7.0)
                .fill(if selected {
                    text_primary().alpha(0.14)
                } else {
                    bg_elevated()
                })
                .border(
                    1.0,
                    if selected {
                        text_primary().alpha(0.55)
                    } else {
                        border_subtle()
                    },
                )
                .hover(bg_hover())
                .on_press(move |s: &mut CompanionState| s.select_microphone(Some(dev_clone.clone())))
                .child(
                    text(dev.clone())
                        .font(inter_style(12.0, if selected { 600.0 } else { 400.0 }).lh(15.0))
                        .color(if selected { text_primary() } else { text_muted() }),
                ),
        );
    }

    let mic_level_pct = (s.voice_ui.rms_level * 1800.0).clamp(4.0, 140.0);
    let voice_card = section_card(
        "Microphone",
        col()
            .w_full()
            .gap(10.0)
            .child(
                row()
                    .w_full()
                    .items_center()
                    .justify_between()
                    .gap(10.0)
                    .child(
                        row()
                            .gap(8.0)
                            .items_center()
                            .child(pill_badge(
                                if s.voice_ui.listening { "ALWAYS ON" } else { "MUTED" },
                                if s.voice_ui.listening { text_primary() } else { text_primary() },
                            ))
                            .child(
                                text(if s.voice_ui.mic_name.is_empty() {
                                    "Waiting for microphone...".to_string()
                                } else {
                                    format!("Active: {}", s.voice_ui.mic_name)
                                })
                                .font(inter_style(12.0, 500.0).lh(15.0))
                                .color(text_primary())
                                .truncate(),
                            )
                            .child(
                                row()
                                    .w(140.0)
                                    .h(6.0)
                                    .radius(3.0)
                                    .fill(bg_code())
                                    .border(1.0, border_subtle())
                                    .clip_rounded(3.0)
                                    .child(el().w(mic_level_pct).h_full().fill(text_primary())),
                            ),
                    )
                    .child(
                        btn("Refresh")
                            .variant(ButtonVariant::GhostMuted)
                            .control_size(ControlSize::Small)
                            .on_press(|s: &mut CompanionState| s.refresh_microphones())
                            .build(k)
                            .key("btn-refresh-mics"),
                    ),
            )
            .child(mic_chips)
            .child(toggle_row(
                "Listen on startup",
                "The shortcut toggles listening. Stop cancels the task.",
                s.cfg_snapshot.voice.always_listening,
                "sw-always-listen",
                |s: &mut CompanionState| {
                    s.cfg_snapshot.voice.always_listening = !s.cfg_snapshot.voice.always_listening;
                    if s.cfg_snapshot.voice.always_listening {
                        if let Some(ref deps) = s.deps {
                            deps.voice.start_listening();
                        }
                    } else if let Some(ref deps) = s.deps {
                        deps.voice.stop_listening();
                    }
                    s.commit_config(true);
                },
                k,
            )),
    );

    // Clean Controls card (NO BYOK keys here — BYOK lives in OpenAI / Anthropic / Gemini under Model!)
    let notch_mode_idx = match s.cfg_snapshot.notch_mode {
        NotchMode::Compact => 0,
        NotchMode::Detailed => 1,
    };
    let toggles_card = section_card(
        "Controls",
        col()
            .w_full()
            .gap(10.0)
            .child(
                row()
                    .w_full()
                    .items_center()
                    .justify_between()
                    .gap(12.0)
                    .child(
                        col()
                            .grow(1.0)
                            .shrink()
                            .min_w(0.0)
                            .gap(2.0)
                            .child(
                                text("Notch style")
                                    .font(inter_style(13.0, 500.0).lh(16.0))
                                    .color(text_primary()),
                            )
                            .child(
                                text("Compact monotone pill with expandable/hideable output drawer, or Full Detailed HUD. Click the notch to switch anytime.")
                                    .font(inter_style(11.5, 400.0).lh(15.0))
                                    .color(text_dim())
                                    .wrap(),
                            ),
                    )
                    .child(
                        SegmentedControl::new(&["Compact", "Detailed"], Some(notch_mode_idx))
                            .key("seg-notch-mode")
                            .fit()
                            .on_pick(|s: &mut CompanionState, idx: usize, _| {
                                s.cfg_snapshot.notch_mode = if idx == 0 {
                                    NotchMode::Compact
                                } else {
                                    NotchMode::Detailed
                                };
                                s.commit_config(true);
                                crate::notch::wake();
                            })
                            .build(k),
                    ),
            )
            .child(toggle_row("Live typing", "Start after three words while typing", s.live_word_steer,
                "sw-3word", |s| s.live_word_steer = !s.live_word_steer, k))
            .child(toggle_row(
                "Show agent cursor",
                "Show the current action beside the agent pointer.",
                s.cfg_snapshot.animate_cursor,
                "sw-cursor",
                |s: &mut CompanionState| {
                    s.cfg_snapshot.animate_cursor = !s.cfg_snapshot.animate_cursor;
                    s.commit_config(true);
                },
                k,
            ))
            .child(toggle_row(
                "Follow screen changes",
                "Watch for changes during a task.",
                s.cfg_snapshot.dom_event_steering,
                "sw-dom",
                |s: &mut CompanionState| {
                    s.cfg_snapshot.dom_event_steering = !s.cfg_snapshot.dom_event_steering;
                    s.commit_config(true);
                },
                k,
            ))
            .child(toggle_row(
                "Mouse override",
                "Cancel when you move the mouse quickly during a glide.",
                s.cfg_snapshot.human_override_enabled,
                "sw-override",
                |s: &mut CompanionState| {
                    s.cfg_snapshot.human_override_enabled = !s.cfg_snapshot.human_override_enabled;
                    s.commit_config(true);
                },
                k,
            ))
            .child(toggle_row(
                "Stream actions incrementally",
                "Dispatch validated actions as tokens arrive instead of waiting for full replies.",
                s.cfg_snapshot.streaming_execution,
                "sw-stream-exec",
                |s: &mut CompanionState| {
                    s.cfg_snapshot.streaming_execution = !s.cfg_snapshot.streaming_execution;
                    s.commit_config(true);
                },
                k,
            ))
            .child(toggle_row(
                "Pointer-independent mode",
                "Never move the real Windows cursor; explain if a gesture needs foreground pointer.",
                s.cfg_snapshot.pointer_independent_mode,
                "sw-ptr-indep",
                |s: &mut CompanionState| {
                    s.cfg_snapshot.pointer_independent_mode = !s.cfg_snapshot.pointer_independent_mode;
                    s.commit_config(true);
                },
                k,
            ))
            .child(toggle_row(
                "Track network health",
                "Detect weak or offline internet and distinguish it from slow AI providers.",
                s.cfg_snapshot.network_health_monitoring,
                "sw-net-health",
                |s: &mut CompanionState| {
                    s.cfg_snapshot.network_health_monitoring = !s.cfg_snapshot.network_health_monitoring;
                    s.commit_config(true);
                },
                k,
            ))
            .child(
                row()
                    .w_full()
                    .items_center()
                    .justify_between()
                    .gap(12.0)
                    .child(
                        text(
                            s.network_summary
                                .clone()
                                .or_else(|| s.live_status.network_badge.clone())
                                .unwrap_or_else(|| "Internet health · ready to check".into()),
                        )
                        .font(inter_style(11.5, 450.0).lh(15.0))
                        .color(if s.live_status.network_badge.is_some() {
                            Color::srgb(0xFBBF24)
                        } else {
                            text_muted()
                        }),
                    )
                    .child(
                        btn(if s.network_checking { "Checking…" } else { "Check network" })
                            .disabled(s.network_checking)
                            .variant(ButtonVariant::Neutral)
                            .control_size(ControlSize::Small)
                            .on_press(|s: &mut CompanionState| s.check_network_now())
                            .build(k)
                            .key("btn-check-network"),
                    ),
            )
            .child(toggle_row(
                "Context speech correction",
                "Normalize app & channel names from screen context without changing dictated text.",
                s.cfg_snapshot.voice.contextual_correction,
                "sw-ctx-corr",
                |s: &mut CompanionState| {
                    s.cfg_snapshot.voice.contextual_correction =
                        !s.cfg_snapshot.voice.contextual_correction;
                    s.commit_config(true);
                },
                k,
            ))
            .child(
                row()
                    .w_full()
                    .pt(8.0)
                    .items_center()
                    .justify_between()
                    .gap(12.0)
                    .child(
                        col()
                            .grow(1.0)
                            .shrink()
                            .min_w(0.0)
                            .gap(2.0)
                            .child(
                                text("Microphone shortcut")
                                    .font(inter_style(13.0, 500.0).lh(16.0))
                                    .color(text_primary()),
                            )
                            .child(
                                text(
                                    s.hotkey_error
                                        .clone()
                                        .unwrap_or_else(|| {
                                            if s.recording_hotkey {
                                                "Press Ctrl/Alt/Shift + key now (Esc to cancel)".into()
                                            } else if s.deps.is_some() && !crate::notch::registered() {
                                                "Current shortcut unavailable — record a new one".into()
                                            } else {
                                                "Click Record or click the bottom-left shortcut badge anytime".into()
                                            }
                                        }),
                                )
                                .font(inter_style(11.5, 400.0).lh(15.0))
                                .color(text_dim()),
                            ),
                    )
                    .child(
                        row()
                            .gap(8.0)
                            .items_center()
                            .child(pill_badge(
                                if s.recording_hotkey {
                                    "Listening for keys…"
                                } else {
                                    &s.cfg_snapshot.hotkeys.toggle_notch
                                },
                                text_primary(),
                            ))
                            .child(
                                btn(if s.recording_hotkey { "Cancel" } else { "Record shortcut" })
                                    .variant(if s.recording_hotkey {
                                        ButtonVariant::Contrast
                                    } else {
                                        ButtonVariant::Neutral
                                    })
                                    .control_size(ControlSize::Regular)
                                    .on_press(|s: &mut CompanionState| s.start_recording_hotkey())
                                    .build(k)
                                    .key("btn-record-hotkey"),
                            ),
                    ),
            ),
    );

    col()
        .grow(1.0)
        .shrink()
        .min_h(0.0)
        .w_full()
        .px(24.0)
        .py(20.0)
        .gap(16.0)
        .scroll(ScrollSpec::default())
        .child(header)
        .child(SegmentedControl::new(&["Model", "Voice", "Controls", "Providers", "Updates", "Language"].map(|l| tr(l).into_owned()), Some(s.settings_page))
            .key("settings-section").fit().on_pick(|s: &mut CompanionState, page, _| s.settings_page = page).build(k))
        .child(match s.settings_page {
            1 => col().w_full().gap(16.).child(voice_card).child(voice_setup(s,k)).child(larger_voice(s, k))
                .child(btn("Review setup").variant(ButtonVariant::GhostMuted)
                    .on_press(|s: &mut CompanionState| {s.setup_page = Some(0);})
                    .build(k).key("review-setup")),
            2 => toggles_card,
            3 => roster_card,
            4 => {
                let ready = crate::updates::ready();
                let busy = s.live_status.running || s.voice_ui.listening || s.test_running || s.connecting.is_some() || s.installing.is_some();
                section_card(concat!("Zdive  ·  ", env!("CARGO_PKG_VERSION")), col().gap(14.)
                    .child(field_label(if s.checking { "Checking GitHub…" } else { &s.update_status }))
                    .child(field_label(if ready && busy { "Finish your task and turn off the microphone to restart." }
                        else { "When updates are on, checks every six hours and installs when you quit." }))
                    .child(row().child(btn(if ready { "Install and restart" } else { "Check now" })
                        .disabled(s.checking || (ready && busy)).variant(ButtonVariant::Contrast)
                        .on_press(|s: &mut CompanionState| if crate::updates::ready() {s.restart_for_update()} else {s.check_updates()})
                        .build(k).key("check-updates"))))
            }
            5 => pages::language(s, k),
            _ => active_card,
        })
        .child(field_label(s.toast.as_deref().unwrap_or("")))
}

#[allow(dead_code)]
fn build_tests_pane(s: &CompanionState, k: &Kit) -> El {
    let busy = s.test_running;
    let header = row()
        .w_full()
        .items_center()
        .justify_between()
        .child(
            col()
                .gap(2.0)
                .child(
                    text("Tests")
                        .font(inter_style(17.0, 600.0).lh(22.0))
                        .color(text_primary()),
                )
                .child(
                    text("Sandbox tests use a temporary window. Live tests control your desktop.")
                        .font(inter_style(12.5, 400.0).lh(17.0))
                        .color(text_muted()),
                ),
        )
        .child(
            btn("Clear Results")
                .variant(ButtonVariant::GhostMuted)
                .control_size(ControlSize::Regular)
                .on_press(|s: &mut CompanionState| s.test_results.clear())
                .build(k)
                .key("btn-clear-tests"),
        );

    let suite_row = row()
        .w_full()
        .flex_wrap()
        .gap(8.0)
        .child(
            btn("Sandbox controls")
                .disabled(busy)
                .variant(ButtonVariant::Neutral)
                .control_size(ControlSize::Large)
                .on_press(|s: &mut CompanionState| s.run_deterministic_sandbox())
                .build(k)
                .key("btn-t1"),
        )
        .child(
            btn("Sandbox agent")
                .disabled(busy)
                .variant(ButtonVariant::Neutral)
                .control_size(ControlSize::Large)
                .on_press(|s: &mut CompanionState| {
                    s.run_single_test(
                        "Sandbox End-to-End (LLM)",
                        "In the Zdive Sandbox Target window, type 'Hello Rune' into the text box, click Submit Query, toggle Enable Turbo, and click Increment Counter, then call done.".into(),
                        TestMode::Sandbox,
                    );
                })
                .build(k)
                .key("btn-t2"),
        )
        .child(
            btn("Live calculator")
                .disabled(busy)
                .variant(ButtonVariant::Neutral)
                .control_size(ControlSize::Large)
                .on_press(|s: &mut CompanionState| {
                    s.run_single_test(
                        "Live Calculator 57*8",
                        "Open Calculator and compute 57 * 8, then report the result.".into(),
                        TestMode::Live,
                    );
                })
                .build(k)
                .key("btn-t3"),
        )
        .child(
            btn("Live YouTube")
                .disabled(busy)
                .variant(ButtonVariant::Neutral)
                .control_size(ControlSize::Large)
                .on_press(|s: &mut CompanionState| {
                    s.run_single_test(
                        "Live YouTube MrBeast",
                        "Open YouTube and go directly to MrBeast's channel videos.".into(),
                        TestMode::Live,
                    );
                })
                .build(k)
                .key("btn-t4"),
        );

    let custom_bar = row()
        .w_full()
        .gap(8.0)
        .items_center()
        .child(
            el().grow(1.0).shrink().min_w(0.0).child(
                TextInput::new(&s.custom_test_edit)
                    .width(None)
                    .placeholder("Enter a desktop task")
                    .on_edit(|s: &mut CompanionState| &mut s.custom_test_edit)
                    .build(k)
                    .label("Custom benchmark prompt"),
            ),
        )
        .child(
            btn("Run on desktop")
                .disabled(busy)
                .variant(ButtonVariant::Contrast)
                .control_size(ControlSize::Regular)
                .on_press(|s: &mut CompanionState| {
                    let p = s.custom_test_edit.text.trim().to_string();
                    if !p.is_empty() {
                        s.run_single_test("Desktop task", p, TestMode::Live);
                    }
                })
                .build(k)
                .key("btn-custom-test"),
        );

    let mut results_col = col().w_full().gap(8.0);
    if s.test_results.is_empty() {
        results_col = results_col.child(
            text("Your results will appear here.")
                .font(inter_style(12.5, 400.0).lh(17.0))
                .color(text_dim())
                .py(10.0),
        );
    } else {
        for (i, r) in s.test_results.iter().rev().enumerate() {
            let accent = if r.passed { text_primary() } else { text_primary() };
            let mut row_top = row()
                .w_full()
                .gap(8.0)
                .items_center()
                .child(pill_badge(if r.passed { "PASS" } else { "FAIL" }, accent))
                .child(
                    text(r.name.clone())
                        .font(inter_style(13.0, 600.0).lh(17.0))
                        .color(text_primary())
                        .grow(1.0)
                        .shrink()
                        .min_w(0.0),
                )
                .child(
                    text(format!("{:?} · {} steps · {} ms", r.mode, r.steps, r.duration_ms))
                        .font(inter_style(11.0, 400.0).lh(14.0))
                        .color(text_muted()),
                );
            if let Some(ref rid) = r.run_id {
                let rid = rid.clone();
                row_top = row_top.child(
                    btn("Inspect Trace")
                        .variant(ButtonVariant::GhostMuted)
                        .control_size(ControlSize::Small)
                        .on_press(move |s: &mut CompanionState| {
                            s.selected_run_id = Some(rid.clone());
                            s.tab = ActiveTab::Timeline;
                        })
                        .build(k)
                        .key(format!("btn-tr-{i}")),
                );
            }
            results_col = results_col.child(
                col()
                    .key(format!("res-{i}"))
                    .w_full()
                    .px(14.0)
                    .py(11.0)
                    .gap(5.0)
                    .radius(8.0)
                    .fill(bg_code())
                    .border(1.0, border_subtle())
                    .child(row_top)
                    .child(
                        text(r.details.clone())
                            .font(inter_style(11.5, 400.0).lh(16.0))
                            .color(text_muted())
                            .wrap(),
                    ),
            );
        }
    }

    col()
        .grow(1.0)
        .shrink()
        .min_h(0.0)
        .w_full()
        .px(24.0)
        .py(20.0)
        .gap(16.0)
        .scroll(ScrollSpec::default())
        .child(header)
        .child(section_card("Choose a test", col().w_full().gap(10.0).child(suite_row).child(custom_bar)))
        .child(section_card("Results", results_col))
}

fn section_card(title: &str, content: El) -> El {
    col()
        .w_full()
        .px(22.0)
        .py(20.0)
        .gap(14.0)
        .radius(22.0)
        .fill(bg_surface())
        .border(1.0, border_subtle())
        .child(
            text(title.to_string())
                .font(inter_style(14.5, 650.0).lh(19.0))
                .color(text_primary()),
        )
        .child(content)
}

fn field_label(label: &str) -> El {
    text(label.to_string())
        .font(inter_style(11.5, 500.0).lh(14.0))
        .color(text_muted())
}

fn pill_badge(label: &str, color: Color) -> El {
    row()
        .px(7.0)
        .py(2.0)
        .radius(5.0)
        .fill(bg_elevated())
        .border(1.0, border_subtle())
        .child(
            text(label.to_string())
                .font(inter_style(10.5, 600.0).lh(13.0))
                .color(color),
        )
}

fn code_block(content: &str, color: Color) -> El {
    el()
        .w_full()
        .px(10.0)
        .py(8.0)
        .radius(6.0)
        .fill(bg_code())
        .border(1.0, border_subtle())
        .child(
            text(content.to_string())
                .font(inter_style(11.5, 400.0).lh(16.0))
                .color(color)
                .wrap(),
        )
}

fn toggle_row(
    title: &str,
    subtitle: &str,
    checked: bool,
    key: &'static str,
    on_toggle: impl Fn(&mut CompanionState) + 'static,
    k: &Kit,
) -> El {
    row()
        .w_full()
        .py(4.0)
        .items_center()
        .justify_between()
        .gap(12.0)
        .child(
            col()
                .grow(1.0)
                .shrink()
                .min_w(0.0)
                .gap(2.0)
                .child(
                    text(title.to_string())
                        .font(inter_style(13.0, 500.0).lh(16.0))
                        .color(text_primary()),
                )
                .child(
                    text(subtitle.to_string())
                        .font(inter_style(11.5, 400.0).lh(15.0))
                        .color(text_dim()),
                ),
        )
        .child(
            Switch::new(checked)
                .key(key)
                .label(title)
                .hide_label()
                .track_on_color(text_primary())
                .on_toggle(on_toggle)
                .build(k),
        )
}

fn truncate(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_string()
    } else {
        format!("{}…", s.chars().take(max.saturating_sub(1)).collect::<String>())
    }
}

fn self_mic_matches(configured: &Option<String>, candidate: Option<&str>) -> bool {
    match (configured.as_deref().map(str::trim).filter(|s| !s.is_empty()), candidate) {
        (None, None) => true,
        (Some(a), Some(b)) => a == b,
        _ => false,
    }
}

fn short_model(m: &str) -> String {
    m.replace("gemini-4-", "").replace("gemini-", "")
}

/// Inline BYOK API Key + Base URL override + live "Test API" card rendered right inside
/// the OpenAI / Anthropic / Gemini provider area in Settings → Model.
fn build_byok_config_section(s: &CompanionState, k: &Kit) -> El {
    let (key_label, key_placeholder, url_placeholder, key_edit, url_edit, kind) =
        match s.cfg_snapshot.provider {
            ProviderKind::OpenAiByok => (
                "OpenAI API Key",
                "sk-...",
                "https://api.openai.com/v1 (optional proxy/compatible endpoint)",
                &s.openai_key_edit,
                &s.openai_url_edit,
                ProviderKind::OpenAiByok,
            ),
            ProviderKind::AnthropicByok => (
                "Anthropic API Key",
                "sk-ant-...",
                "https://api.anthropic.com (optional proxy/gateway URL)",
                &s.anthropic_key_edit,
                &s.anthropic_url_edit,
                ProviderKind::AnthropicByok,
            ),
            _ => (
                "Gemini API Key",
                "AIza...",
                "https://generativelanguage.googleapis.com (optional URL override)",
                &s.gemini_key_edit,
                &s.gemini_url_edit,
                ProviderKind::GeminiByok,
            ),
        };

    let key_input = match kind {
        ProviderKind::OpenAiByok => TextInput::new(key_edit)
            .secure()
            .width(None)
            .placeholder(key_placeholder)
            .on_edit(|s: &mut CompanionState| &mut s.openai_key_edit)
            .on_blur(|s: &mut CompanionState, _| s.commit_config(true))
            .build(k)
            .label(key_label),
        ProviderKind::AnthropicByok => TextInput::new(key_edit)
            .secure()
            .width(None)
            .placeholder(key_placeholder)
            .on_edit(|s: &mut CompanionState| &mut s.anthropic_key_edit)
            .on_blur(|s: &mut CompanionState, _| s.commit_config(true))
            .build(k)
            .label(key_label),
        _ => TextInput::new(key_edit)
            .secure()
            .width(None)
            .placeholder(key_placeholder)
            .on_edit(|s: &mut CompanionState| &mut s.gemini_key_edit)
            .on_blur(|s: &mut CompanionState, _| s.commit_config(true))
            .build(k)
            .label(key_label),
    };

    let url_input = match kind {
        ProviderKind::OpenAiByok => TextInput::new(url_edit)
            .width(None)
            .placeholder(url_placeholder)
            .on_edit(|s: &mut CompanionState| &mut s.openai_url_edit)
            .on_blur(|s: &mut CompanionState, _| s.commit_config(true))
            .build(k)
            .label("Base URL override"),
        ProviderKind::AnthropicByok => TextInput::new(url_edit)
            .width(None)
            .placeholder(url_placeholder)
            .on_edit(|s: &mut CompanionState| &mut s.anthropic_url_edit)
            .on_blur(|s: &mut CompanionState, _| s.commit_config(true))
            .build(k)
            .label("Base URL override"),
        _ => TextInput::new(url_edit)
            .width(None)
            .placeholder(url_placeholder)
            .on_edit(|s: &mut CompanionState| &mut s.gemini_url_edit)
            .on_blur(|s: &mut CompanionState, _| s.commit_config(true))
            .build(k)
            .label("Base URL override"),
    };

    let status_el = if let Some((ok, ref msg)) = s.byok_test_status {
        text(msg.clone())
            .font(inter_style(11.5, 500.0).lh(15.0))
            .color(if ok { Color::srgb(0x4ADE80) } else { Color::srgb(0xF87171) })
            .truncate()
            .grow(1.0)
            .shrink()
            .min_w(0.0)
    } else {
        field_label("Keys and URL overrides save automatically on blur or Save.")
    };

    col()
        .w_full()
        .mt(4.0)
        .px(12.0)
        .py(12.0)
        .gap(10.0)
        .radius(8.0)
        .fill(bg_code())
        .border(1.0, border_subtle())
        .child(
            row()
                .w_full()
                .gap(12.0)
                .child(
                    col()
                        .grow(1.0)
                        .shrink()
                        .min_w(0.0)
                        .gap(4.0)
                        .child(field_label(key_label))
                        .child(key_input),
                )
                .child(
                    col()
                        .grow(1.0)
                        .shrink()
                        .min_w(0.0)
                        .gap(4.0)
                        .child(field_label("Base URL Override (Optional)"))
                        .child(url_input),
                ),
        )
        .child(
            row()
                .w_full()
                .gap(10.0)
                .items_center()
                .child(
                    btn(if s.byok_testing { "Testing…" } else { "Test API" })
                        .disabled(s.byok_testing)
                        .variant(ButtonVariant::Contrast)
                        .control_size(ControlSize::Small)
                        .on_press(|s: &mut CompanionState| s.test_current_byok())
                        .build(k)
                        .key("btn-test-byok"),
                )
                .child(status_el),
        )
}

/// Captures a live key chord when interactive shortcut recording is active.
fn handle_key_capture(s: &mut CompanionState, ev: &KeyEvent, _tx: &mut Tx) -> bool {
    if !s.recording_hotkey {
        return false;
    }
    if ev.key == Key::Escape {
        s.recording_hotkey = false;
        s.hotkey_error = None;
        s.toast = Some("Shortcut recording cancelled".into());
        return true;
    }
    if matches!(ev.key, Key::Modifier { .. }) {
        return true;
    }

    let key_part = match &ev.key {
        Key::Text(t) if t == " " => Some("Space".to_string()),
        Key::Text(t) if t.len() == 1 && t.as_bytes()[0].is_ascii_alphanumeric() => {
            Some(t.to_ascii_uppercase())
        }
        Key::Command(' ') => Some("Space".to_string()),
        Key::Command(c) if c.is_ascii_alphanumeric() => Some(c.to_ascii_uppercase().to_string()),
        Key::Function(n) if (1..=24).contains(n) && *n != 12 => Some(format!("F{}", n)),
        _ => None,
    };

    let Some(key_name) = key_part else {
        s.hotkey_error = Some("Use Ctrl, Alt, or Shift + Space, letter, digit, or F1–F11".into());
        return true;
    };

    let mut parts = Vec::new();
    if ev.mods.ctrl || ev.mods.cmd {
        parts.push("Ctrl".to_string());
    }
    if ev.mods.alt {
        parts.push("Alt".to_string());
    }
    if ev.mods.shift {
        parts.push("Shift".to_string());
    }
    if parts.is_empty() {
        s.hotkey_error = Some("Hold at least one modifier (Ctrl, Alt, or Shift) with the key".into());
        return true;
    }
    parts.push(key_name);
    let chord = parts.join("+");
    s.apply_recorded_hotkey(chord);
    true
}

/// Applies the executable's embedded Zdive PNG icon (`zdive.ico` resource #1) to our Win32 window
/// so the Windows taskbar and Alt-Tab switcher show the crisp Zdive logo instead of a generic exe icon.
#[cfg(windows)]
fn apply_window_icon_from_exe() {
    use windows::core::{w, PCWSTR};
    use windows::Win32::Foundation::{LPARAM, WPARAM};
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::UI::WindowsAndMessaging::{
        FindWindowW, LoadImageW, SendMessageW, ICON_BIG, ICON_SMALL, IMAGE_ICON, LR_DEFAULTCOLOR,
        WM_SETICON,
    };
    unsafe {
        let hwnd = FindWindowW(PCWSTR::null(), w!("Zdive")).unwrap_or_default();
        if hwnd.0.is_null() {
            return;
        }
        let Ok(hmod) = GetModuleHandleW(None) else { return };
        let res_id = PCWSTR(1usize as *const u16);
        if let Ok(sm) = LoadImageW(hmod, res_id, IMAGE_ICON, 16, 16, LR_DEFAULTCOLOR) {
            if !sm.is_invalid() {
                let _ = SendMessageW(hwnd, WM_SETICON, WPARAM(ICON_SMALL as usize), LPARAM(sm.0 as isize));
            }
        }
        if let Ok(lg) = LoadImageW(hmod, res_id, IMAGE_ICON, 64, 64, LR_DEFAULTCOLOR) {
            if !lg.is_invalid() {
                let _ = SendMessageW(hwnd, WM_SETICON, WPARAM(ICON_BIG as usize), LPARAM(lg.0 as isize));
            }
        }
    }
}

/// Launches the pure-Rust GPU-rendered Rune Companion App window.
pub fn run_rune_companion(deps: Arc<AppDeps>) {
    let spec = AppSpec::<CompanionState> {
        fonts: rune_theme_opencode::FONTS,
        families: rune_theme_opencode::FAMILIES,
        ..AppSpec::new(
            "Zdive",
            (1140.0, 720.0),
            CompanionState::preview_demo,
            view,
        )
    };

    let app = App::new(spec)
        .color_scheme(ColorScheme::Dark)
        .titlebar(Titlebar::new(34.0).controls(false))
        .on_key_capture(handle_key_capture);
    let handle = app.handle();
    let ready_handle = handle.clone();
    let init_handle = handle.clone();
    let init_deps = Arc::clone(&deps);
    let ready_deps = Arc::clone(&deps);

    app.init(move || CompanionState::from_deps(Arc::clone(&init_deps), Some(init_handle.clone())))
        .on_ready(move |_| {
            #[cfg(windows)]
            apply_window_icon_from_exe();
            {
                let intro = ready_handle.clone();
                ready_deps.runtime.spawn(async move {
                    let start = std::time::Instant::now();
                    let clicked = Arc::new(AtomicBool::new(false));
                    loop {
                        let seconds = start.elapsed().as_secs_f32();
                        let skip = Arc::clone(&clicked);
                        let done = seconds >= pages::SPLASH_SECONDS;
                        // A click clears the splash, so never bring it back.
                        intro.update(move |s, _| if s.splash.is_some() {
                            s.splash = (!done).then_some(seconds);
                        } else {
                            skip.store(true, Ordering::Relaxed);
                        });
                        if done || clicked.load(Ordering::Relaxed) { break; }
                        tokio::time::sleep(Duration::from_millis(16)).await;
                    }
                });
            }
            let updates = ready_handle.clone();
            ready_deps.runtime.spawn(async move {
                loop {
                    updates.update(|s, _| s.check_updates());
                    tokio::time::sleep(Duration::from_secs(6 * 60 * 60)).await;
                }
            });
            // Reconcile external CLI sign-ins as well as browser callbacks after the login terminal exits.
            let auth_handle = ready_handle.clone();
            let auth_deps = Arc::clone(&ready_deps);
            ready_deps.runtime.spawn(async move {
                loop {
                    tokio::time::sleep(Duration::from_secs(15)).await;
                    let kind = ProviderKind::Antigravity;
                    let cfg = auth_deps.config.read().clone();
                    if cfg.provider != kind || auth_deps.harness.status().running { continue; }
                    let id = cfg.account_id(&kind);
                    let fresh = zdive_providers::discovery::discover_provider(kind.clone(), false).await;
                    if fresh.signed_in.is_none() { continue; }
                    auth_handle.update(move |s, _| {
                        if s.connecting.is_some() || s.live_status.running || s.cfg_snapshot.provider != kind
                            || s.cfg_snapshot.account_id(&kind) != id { return; }
                        let Some(old) = s.providers.iter_mut().find(|p| p.kind == kind) else { return };
                        if old.signed_in == fresh.signed_in && old.account_email == fresh.account_email {return;}
                        *old = fresh;
                        s.connection_note = None;
                        s.reset_session();
                        if let Some(deps) = &s.deps {
                            let engine = deps.harness.providers.for_account(id);
                            deps.runtime.spawn(async move { engine.disconnect(&kind).await; });
                        }
                        s.trigger_provider_discovery(true);
                    });
                }
            });
            // 1. Initial fast CLI probe + automatic background live model discovery
            let probe_handle = ready_handle.clone();
            let probe_deps = Arc::clone(&ready_deps);
            probe_deps.runtime.spawn(async move {
                let quick = probe_all_providers(false).await;
                probe_handle.update(move |s, _| {
                    if s.discovery_version != 0 { return; }
                    s.providers = quick;
                    s.discovering_providers = false;
                });
                let live = probe_all_providers(true).await;
                probe_handle.update(move |s, _| {
                    if s.discovery_version != 0 { return; }
                    s.providers = live;
                });
            });

            // 2. Reactive TraceStore event stream -> pushes UI updates immediately (0% idle spin!)
            let trace_handle = ready_handle.clone();
            let trace_deps = Arc::clone(&ready_deps);
            let trace_rt = trace_deps.runtime.clone();
            trace_rt.spawn(async move {
                let mut rx = trace_deps.harness.traces.subscribe();
                while !matches!(rx.recv().await, Err(tokio::sync::broadcast::error::RecvError::Closed)) {
                    while rx.try_recv().is_ok() {}
                    trace_handle.update(|s, _| s.sync_from_live());
                }
            });

            // 3. Lightweight heartbeat ONLY while voice/agent is active or Notch requested Companion focus
            let pulse_handle = ready_handle.clone();
            let pulse_deps = Arc::clone(&ready_deps);
            let pulse_rt = pulse_deps.runtime.clone();
            pulse_rt.spawn(async move {
                let mut was_active = false;
                let mut was_running = false;
                let mut voice_state = None;
                loop {
                    tokio::time::sleep(Duration::from_millis(120)).await;
                    let running = pulse_deps.harness.status().running;
                    let listening = pulse_deps.voice.is_listening();
                    let open_req = pulse_deps
                        .open_companion_signal
                        .swap(false, Ordering::SeqCst);

                    if open_req { pulse_handle.show(); pulse_handle.focus(); }
                    if (running || listening) && !was_active { crate::notch::wake(); }
                    let pulse_voice = pulse_deps.voice.ui_state();
                    let next = (pulse_voice.ready, pulse_voice.last_error.clone());
                    let voice_changed = voice_state.as_ref() != Some(&next);
                    voice_state = Some(next);
                    if running || listening || was_active || open_req || voice_changed {
                        let pulse_deps_status = pulse_deps.harness.status();
                        pulse_handle.update(move |s, _| {
                            s.live_status = pulse_deps_status;
                            s.voice_ui = pulse_voice;
                            if !running && was_running { s.sync_from_live(); }
                        });
                    }
                    was_active = running || listening;
                    was_running = running;
                }
            });
        })
        .run();
}

/// Renders the Rune UI headlessly to a PNG file (zero display required!) so we can visually inspect it.
pub fn render_headless_snap(out_path: &str, tab: ActiveTab, screen: &str) -> anyhow::Result<()> {
    use rune::render::cpu_boot::{CpuPainter, Scene, Target};

    let mut state = CompanionState::preview_demo();
    state.tab = tab;
    match screen {
        "welcome" => state.setup_page = Some(0),
        "homeidle" => { state.home = true; state.voice_ui.listening = false; }
        "homevoice" => { state.home = true; state.voice_ui.listening = true; }
        "history" => state.tab = ActiveTab::History,
        "language" => { state.tab = ActiveTab::Models; state.settings_page = 5; }
        "guide" => state.tab = ActiveTab::Guide,
        "about" => state.tab = ActiveTab::About,
        "voices" => {
            state.tab = ActiveTab::Models;
            state.settings_page = 5;
            state.cfg_snapshot.voice.languages = vec!["bn".into(), "en".into(), "hi".into()];
            state.cfg_snapshot.voice.language = "auto".into();
        }
        "novoice" => { state.home = true; state.voice_ui.listening = false; state.voice_installed = false; }
        "saved" => {
            state.home = true;
            state.voice_ui.listening = false;
            state.cfg_snapshot.saved_tasks = vec!["Open my mail and read the newest one".into(), "Start a 25 minute timer".into()];
        }
        s if s.starts_with("splash") => state.splash = Some(s[6..].parse().unwrap_or(1.6)),
        "setup" => {state.setup_page = Some(1); state.voice_ui.ready = false; state.voice_ui.listening = false;}
        "ready" => state.setup_page = Some(2),
        "fresh" => {
            state.setup_page = Some(2);
            for p in &mut state.providers {p.installed = false; p.signed_in = None;}
        }
        "home" => state.runs.clear(),
        "details" => state.details = true,
        "providers" => { state.tab = ActiveTab::Models; state.settings_page = 3; }
        "add-provider" => {
            state.tab = ActiveTab::Models;
            state.settings_page = 3;
            state.adding_account = Some(ProviderKind::Codex);
            state.account_name = TextEdit::new("Work");
        }
        "accounts" => {
            state.tab = ActiveTab::Models;
            state.settings_page = 3;
            state.cfg_snapshot.add_account(ProviderKind::Codex, "Work", "gpt-6-luna")?;
            if let Some(p) = state.providers.iter_mut().find(|p| p.kind == ProviderKind::Codex) {
                p.signed_in = Some(false);
            }
        }
        "updates" => { state.tab = ActiveTab::Models; state.settings_page = 4; }
        "controls" => { state.tab = ActiveTab::Models; state.settings_page = 2; }
        "byok" => {
            state.tab = ActiveTab::Models;
            state.settings_page = 0;
            state.cfg_snapshot.provider = ProviderKind::OpenAiByok;
            state.cfg_snapshot.model = "gpt-5.4-mini".into();
            state.model_edit = TextEdit::new("gpt-5.4-mini");
        }
        "voice" => { state.tab = ActiveTab::Models; state.settings_page = 1; }
        _ => {}
    }
    let w_pt = 1180.0f32;
    let h_pt = 740.0f32;
    let scale = 1.5f32;
    let mut rt = rune::Runtime::new(state, view, (w_pt, h_pt), rune::Env::new(true, scale));
    for font_bytes in rune_theme_opencode::FONTS {
        rt.add_font(font_bytes.to_vec());
    }
    rt.set_font_families(
        rune_theme_opencode::FAMILIES.0,
        rune_theme_opencode::FAMILIES.1,
    );
    rt.frame(0.0);
    rt.frame(0.1);
    rt.frame(1.6);

    let px_w = (w_pt * scale).round() as u32;
    let px_h = (h_pt * scale).round() as u32;
    let stride = px_w as usize * 4;
    let mut bgra = vec![0u8; stride * px_h as usize];
    let mut painter = CpuPainter::new(2);
    {
        let core = rt.core_mut();
        painter.fill_masks(&mut core.text.atlas);
        let scene = Scene::new(
            &core.instances,
            &core.text.atlas,
            &core.images,
            (px_w, px_h),
            core.clear_color(),
        )
        .srgb_blend(core.srgb_blend());
        painter
            .paint(&scene, &mut Target::with_stride(&mut bgra, px_w, px_h, stride))
            .map_err(|e| anyhow::anyhow!("Rune CpuPainter failed: {:?}", e))?;
    }

    // Convert BGRA (premultiplied) -> straight RGBA for FramePixels::to_png()
    let mut rgba = vec![0u8; bgra.len()];
    for (src, dst) in bgra.chunks_exact(4).zip(rgba.chunks_exact_mut(4)) {
        let a = src[3];
        if a == 255 {
            dst[0] = src[2];
            dst[1] = src[1];
            dst[2] = src[0];
            dst[3] = 255;
        } else if a > 0 {
            let af = a as f32 / 255.0;
            dst[0] = ((src[2] as f32 / af).round().clamp(0.0, 255.0)) as u8;
            dst[1] = ((src[1] as f32 / af).round().clamp(0.0, 255.0)) as u8;
            dst[2] = ((src[0] as f32 / af).round().clamp(0.0, 255.0)) as u8;
            dst[3] = a;
        }
    }

    let fp = rune::FramePixels {
        width: px_w,
        height: px_h,
        scale,
        rgba: rgba.into(),
    };
    let png = fp
        .to_png()
        .ok_or_else(|| anyhow::anyhow!("FramePixels::to_png returned None"))?;
    std::fs::write(out_path, png)?;
    Ok(())
}
