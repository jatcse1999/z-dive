//! The recognizer behind the microphone: the light engine or transcribe.dll.
use crate::{ffi::TranscribeEngine, tiny::{self, TinyEngine}};
use anyhow::Result;
use std::{borrow::Cow, path::Path};
use zdive_core::{config::light_voice_folder, SpeechEngineKind, VoiceConfig};

#[allow(clippy::large_enum_variant)]
pub enum SpeechEngine {
    Light(TinyEngine),
    Full(TranscribeEngine),
}

impl SpeechEngine {
    pub fn load(cfg: &VoiceConfig) -> Result<Self> {
        Ok(match cfg.engine {
            SpeechEngineKind::Light => Self::Light(TinyEngine::load(&light_voice_folder(), &cfg.language,
                &cfg.languages, cfg.n_threads.clamp(1, 4) as usize)?),
            SpeechEngineKind::Full => Self::Full(TranscribeEngine::load(Path::new(&cfg.transcribe_dll_path),
                Path::new(&cfg.stt_model_path), cfg.n_threads, cfg.use_vulkan, &cfg.language)?),
        })
    }

    pub fn label(&self) -> String {
        match self {
            Self::Light(e) => e.label(),
            Self::Full(e) => format!("{} (transcribe.cpp {})", e.model_label(), e.version()),
        }
    }

    /// Whether a task may start while the user is still speaking. English puts the verb first; for other
    /// languages Zdive waits for the whole sentence.
    pub fn acts_early(&self) -> bool {
        match self {
            Self::Light(e) => e.acts_early(),
            Self::Full(e) => e.is_english(),
        }
    }

    /// The part of a live transcript that will not change under the user's feet.
    pub fn steady<'a>(&self, live: &'a str) -> Cow<'a, str> {
        match self {
            Self::Light(_) => Cow::Borrowed(tiny::steady(live)),
            Self::Full(_) => Cow::Borrowed(live),
        }
    }

    pub fn begin_stream(&mut self) -> Result<()> {
        match self { Self::Light(e) => e.begin(), Self::Full(e) => e.begin_stream() }
    }

    pub fn feed_voiced(&mut self, audio: &[f32], voiced: bool) -> Result<String> {
        match self { Self::Light(e) => e.feed(audio), Self::Full(e) => e.feed_voiced(audio, voiced) }
    }

    pub fn finalize(&mut self) -> Result<String> {
        match self { Self::Light(e) => e.finalize(), Self::Full(e) => e.finalize() }
    }

    pub fn reset(&mut self) {
        match self { Self::Light(e) => e.reset(), Self::Full(e) => e.reset() }
    }
}
