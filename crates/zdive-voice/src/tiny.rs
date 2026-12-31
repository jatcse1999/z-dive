//! Light speech engine: one 30-40 MB pack per language group, decoded on this PC by tinyasr.
use anyhow::{anyhow, Context, Result};
use std::{collections::HashMap, path::{Path, PathBuf}};
use tinyasr::{lid, Event, Models, Session, Word};

/// A file Zdive downloads, checks and unpacks: `<name><ext>.gz` in the pinned tinyasr commit.
pub struct Pack { pub name: &'static str, pub ext: &'static str, pub bytes: u64, pub sha256: &'static str }
const fn pack(name: &'static str, bytes: u64, sha256: &'static str) -> Pack { Pack { name, ext: ".tzf", bytes, sha256 } }

impl Pack {
    pub fn url(&self) -> String {
        format!("https://raw.githubusercontent.com/dkaraush/tinyasr/c2e03f26442ab2e4b9e14c3919a85eede2f86d84/models/{}{}.gz", self.name, self.ext)
    }
    pub fn path(&self, dir: &Path) -> PathBuf { dir.join(format!("{}{}", self.name, self.ext)) }
}

/// Needed by every language: tells speech from silence, and one language from another.
pub const SHARED: [Pack; 2] = [
    Pack { name: "silero_vad", ext: ".onnx", bytes: 1936861, sha256: "4f4fd094f7d05a852d037c5c190c91fd2c0b87047f4f788da63ad7322e7fbc13" },
    Pack { name: "tinylid", ext: ".bin", bytes: 3878012, sha256: "3c5a84e8ef21c8245f07a9fe1f3ea2c0bf1366b2a2db7ecc26668d491ecf8e79" },
];

pub const PACKS: [Pack; 37] = [
    pack("en-ru-uk", 33400935, "5215d4e6c90b9c119f1267862d83833ba5b6ea9c28c5df4ebefe4265e26f2f53"),
    pack("en-es-it-pt", 32201841, "7f2dcfcf16abd076769291aff538afa48ae08697c1ec69b90c7b9896f28b2e20"),
    pack("bn", 35834382, "acf676cdf33b97072f83224a5af7af105f1a4d86d7e448b6a4afc5d387cba791"),
    pack("hi-mr-ur", 31845599, "5f537351717b1770462a9d5b5c073e02a8f861b7610afcf517f7b7127cff3840"),
    pack("ar", 31288207, "5fe1ead077de58c3ad899b9ca8f25bf64797872ca8f8a380d41a8ed927e8cbb4"),
    pack("fr-de", 32274593, "bad824503ae2250abab9004e36e863746e540209e01200a2294314e185a6b226"),
    pack("id-ms", 31307751, "6182c427226c7ac59e92690fb86cde8414eba8ecb41af1d048bfb19d0e552756"),
    pack("tr-az", 31313514, "84120b4649fa4d0d44888ef149d03cac9e4cdfd895d3dd17739f07cc63c85f67"),
    pack("vi", 36794081, "3181dd5e2382c447fb09e204b90dd43f5cf93d44dab32ee20bb2b162cee139bb"),
    pack("zh", 37248441, "5c381dab6ed388ac485c957835e3fe0d67edaebf00c98163b0666dabab478eea"),
    pack("ja", 38764152, "a45ae9ceefd835f445129186d305162ee40a2c7603b2c8bd762e4a51cbb303d7"),
    pack("ko", 37771646, "90628502ceb88b0d06f7d47a0d01f2a2c5be7ff5df940050c8a58837396a24f0"),
    pack("ta-te-kn-ml", 38749394, "650a602c38c3472f0edc7aed79419fa059dc1b8887dc2e49e2333503add04853"),
    pack("gu-bn-pa-si-or-as", 38290793, "5199fb8981ed019731d7baa1b078043607814b9c10ee76f0ef741a4583d9c83d"),
    pack("fa", 35815700, "aaec798b1752cac92070a21f76ade1eb5773d118990345006f92891978a81514"),
    pack("he", 37799563, "dcda824d137c690816796803af6dfccaab82beb3a1d9387e446803b12aa2d365"),
    pack("th-lo", 36804890, "eb8454822468b5d6b84846cd51ad92b1714278d435cefb818f8b43de68916e5c"),
    pack("my", 35838550, "d0deec7b8c745e5f66424c3b98e745d300b0c5f881372a040216dfcbdffda7ce"),
    pack("en-km", 30127841, "3c967ecf85208ef859f8610084df306b844f01a82f072aeda1413f960774d590"),
    pack("nl-sv-no-da-is-af", 38278216, "f3953e13b986071c11fc333ae6d9ca973fc0a67e9364fb5203e4ac7082e8d234"),
    pack("pl-cs-sk", 31813790, "571550b959e5214de3d8426db75cf108eda63bb532795200c32f0838fbb91849"),
    pack("ro-sq", 36809390, "3ded1e7a2330cf38ebabbf1521d90f91ab6f3c32fbf01be009910fc190546d91"),
    pack("hu-fi-et", 37774766, "1a9748a89206e1dd0d34111d36e9c26e6ce81118da9258287601adcaaebca353"),
    pack("bg-sr-hr-bs-sl-mk", 36792926, "633afa5ce0d5f8395bf340c40d74135e8c688e9039d7a29b2f3793ceb1fe55a9"),
    pack("el", 35845004, "d3f8672c1908d2bcc34c92ee33b32ea89deea0c0e94559b923d5b4a7f3cc2361"),
    pack("be", 36771925, "550c75a2e67f7d9a8f9a294a30d174ea3d4e6823035ce7905581f034c406f744"),
    pack("lt-lv", 36807639, "908d833e27a77289c20ff114b9567e45836d33eb7b79af037df649906b7d6991"),
    pack("ka-hy", 36813389, "28977ea8f4dae34968e1bc8f717dc8c34773fdbad97e5991c4fa369e22e5d73b"),
    pack("kk-ky", 37766871, "8cebf29c2f128fbbeed46a93681f47303dc80d0418a723671ba56fe2c2da1f06"),
    pack("uz", 34192850, "525696fb30a35ca5adb5615faec55553f451b9c2aa5401b33fa15bec2ae833b6"),
    pack("tg", 36742404, "33eaf337b15c98673606e8865be06aa5847c329aed16fd623ac80cdf46592785"),
    pack("tk", 36778359, "17c8a03f92f6a80f3d20536fea81b685b8fe801f7b2226c767cf0f27fb27c967"),
    pack("tt-ba", 37754690, "ef115fb5378a2dfed47504c39383fb64a57561fdc417044e1732a2959b7feb7c"),
    pack("mn", 36715471, "4ad0c074a4996f2e7de27a96504b5967fb53dc218b1c701c7c7b34d87f50f295"),
    pack("ku", 36787172, "9036cad19914bbdef6e57e75632c397bfea8a38fa2c247ac07098deb73e4b04a"),
    pack("am", 36730123, "51a75b6df8bdc1b1d220015c5a9849499dfe63b8e1c59b7e9d4fa5777f6bb827"),
    pack("yue", 39728127, "8e7cce5aed5c546930259bb7f0eb5073b72194c2a403775b5b30e00c32fec29e"),
];

pub struct Language { pub code: &'static str, pub name: &'static str, pub pack: &'static str }

/// Every spoken language, the most requested first.
pub const LANGUAGES: [Language; 75] = [
    Language { code: "en", name: "English", pack: "en-ru-uk" },
    Language { code: "bn", name: "বাংলা", pack: "bn" },
    Language { code: "hi", name: "हिन्दी", pack: "hi-mr-ur" },
    Language { code: "ur", name: "اردو", pack: "hi-mr-ur" },
    Language { code: "ar", name: "العربية", pack: "ar" },
    Language { code: "es", name: "Español", pack: "en-es-it-pt" },
    Language { code: "fr", name: "Français", pack: "fr-de" },
    Language { code: "de", name: "Deutsch", pack: "fr-de" },
    Language { code: "pt", name: "Português", pack: "en-es-it-pt" },
    Language { code: "it", name: "Italiano", pack: "en-es-it-pt" },
    Language { code: "ru", name: "Русский", pack: "en-ru-uk" },
    Language { code: "tr", name: "Türkçe", pack: "tr-az" },
    Language { code: "id", name: "Indonesia", pack: "id-ms" },
    Language { code: "ms", name: "Melayu", pack: "id-ms" },
    Language { code: "vi", name: "Tiếng Việt", pack: "vi" },
    Language { code: "ta", name: "தமிழ்", pack: "ta-te-kn-ml" },
    Language { code: "te", name: "తెలుగు", pack: "ta-te-kn-ml" },
    Language { code: "mr", name: "मराठी", pack: "hi-mr-ur" },
    Language { code: "gu", name: "ગુજરાતી", pack: "gu-bn-pa-si-or-as" },
    Language { code: "pa", name: "ਪੰਜਾਬੀ", pack: "gu-bn-pa-si-or-as" },
    Language { code: "zh-Hans", name: "中文 (简体)", pack: "zh" },
    Language { code: "zh-Hant", name: "中文 (繁體)", pack: "zh" },
    Language { code: "ja", name: "日本語", pack: "ja" },
    Language { code: "ko", name: "한국어", pack: "ko" },
    Language { code: "kn", name: "ಕನ್ನಡ", pack: "ta-te-kn-ml" },
    Language { code: "ml", name: "മലയാളം", pack: "ta-te-kn-ml" },
    Language { code: "si", name: "සිංහල", pack: "gu-bn-pa-si-or-as" },
    Language { code: "or", name: "ଓଡ଼ିଆ", pack: "gu-bn-pa-si-or-as" },
    Language { code: "as", name: "অসমীয়া", pack: "gu-bn-pa-si-or-as" },
    Language { code: "fa", name: "فارسی", pack: "fa" },
    Language { code: "he", name: "עברית", pack: "he" },
    Language { code: "th", name: "ไทย", pack: "th-lo" },
    Language { code: "lo", name: "ລາວ", pack: "th-lo" },
    Language { code: "my", name: "မြန်မာ", pack: "my" },
    Language { code: "km", name: "ខ្មែរ", pack: "en-km" },
    Language { code: "yue", name: "粵語", pack: "yue" },
    Language { code: "uk", name: "Українська", pack: "en-ru-uk" },
    Language { code: "pl", name: "Polski", pack: "pl-cs-sk" },
    Language { code: "cs", name: "Čeština", pack: "pl-cs-sk" },
    Language { code: "sk", name: "Slovenčina", pack: "pl-cs-sk" },
    Language { code: "nl", name: "Nederlands", pack: "nl-sv-no-da-is-af" },
    Language { code: "sv", name: "Svenska", pack: "nl-sv-no-da-is-af" },
    Language { code: "no-Bokmål", name: "Norsk", pack: "nl-sv-no-da-is-af" },
    Language { code: "da", name: "Dansk", pack: "nl-sv-no-da-is-af" },
    Language { code: "is", name: "Íslenska", pack: "nl-sv-no-da-is-af" },
    Language { code: "af", name: "Afrikaans", pack: "nl-sv-no-da-is-af" },
    Language { code: "fi", name: "Suomi", pack: "hu-fi-et" },
    Language { code: "et", name: "Eesti", pack: "hu-fi-et" },
    Language { code: "hu", name: "Magyar", pack: "hu-fi-et" },
    Language { code: "ro", name: "Română", pack: "ro-sq" },
    Language { code: "sq", name: "Shqip", pack: "ro-sq" },
    Language { code: "el", name: "Ελληνικά", pack: "el" },
    Language { code: "bg", name: "Български", pack: "bg-sr-hr-bs-sl-mk" },
    Language { code: "sr", name: "Српски", pack: "bg-sr-hr-bs-sl-mk" },
    Language { code: "hr", name: "Hrvatski", pack: "bg-sr-hr-bs-sl-mk" },
    Language { code: "bs", name: "Bosanski", pack: "bg-sr-hr-bs-sl-mk" },
    Language { code: "sl", name: "Slovenščina", pack: "bg-sr-hr-bs-sl-mk" },
    Language { code: "mk", name: "Македонски", pack: "bg-sr-hr-bs-sl-mk" },
    Language { code: "be", name: "Беларуская", pack: "be" },
    Language { code: "lt", name: "Lietuvių", pack: "lt-lv" },
    Language { code: "lv", name: "Latviešu", pack: "lt-lv" },
    Language { code: "ka", name: "ქართული", pack: "ka-hy" },
    Language { code: "hy", name: "Հայերեն", pack: "ka-hy" },
    Language { code: "az", name: "Azərbaycan", pack: "tr-az" },
    Language { code: "kk", name: "Қазақша", pack: "kk-ky" },
    Language { code: "ky", name: "Кыргызча", pack: "kk-ky" },
    Language { code: "uz-Latn", name: "Oʻzbekcha", pack: "uz" },
    Language { code: "tg", name: "Тоҷикӣ", pack: "tg" },
    Language { code: "tk", name: "Türkmençe", pack: "tk" },
    Language { code: "tt", name: "Татарча", pack: "tt-ba" },
    Language { code: "ba", name: "Башҡортса", pack: "tt-ba" },
    Language { code: "mn", name: "Монгол", pack: "mn" },
    Language { code: "ku-Kurmanji", name: "Kurdî (Kurmancî)", pack: "ku" },
    Language { code: "ku-Sorani", name: "کوردی (سۆرانی)", pack: "ku" },
    Language { code: "am", name: "አማርኛ", pack: "am" },
];

pub fn pack_for(code: &str) -> Option<&'static Pack> {
    let name = LANGUAGES.iter().find(|l| l.code == code)?.pack;
    PACKS.iter().find(|p| p.name == name)
}

/// The files `code` needs, whether or not they are on disk yet.
pub fn files_for(code: &str) -> Vec<&'static Pack> {
    pack_for(code).map(|p| SHARED.iter().chain([p]).collect()).unwrap_or_default()
}

pub fn installed(dir: &Path, code: &str) -> bool {
    let files = files_for(code);
    !files.is_empty() && files.iter().all(|f| f.path(dir).is_file())
}

/// Audio heard before the language is guessed (samples at 16 kHz). Shorter speech is judged when it ends.
const DETECT_AFTER: usize = 32_000;
/// Longest utterance whose language is checked again at the end.
const REMEMBER: usize = 20 * 16_000;

pub struct TinyEngine {
    // Dropped before `packs`, which it borrows from.
    session: Option<Session<'static>>,
    packs: HashMap<&'static str, Box<Models>>,
    detector: Option<lid::Model>,
    dir: PathBuf,
    threads: usize,
    /// Languages to choose between; a single one needs no guess.
    choices: Vec<&'static str>,
    current: &'static str,
    /// The whole utterance, kept while the language can still change.
    heard: Vec<f32>,
    committed: String,
    partial: String,
    active: bool,
}

impl TinyEngine {
    pub fn load(dir: &Path, language: &str, picked: &[String], threads: usize) -> Result<Self> {
        let known = |code: &str| LANGUAGES.iter().map(|l| l.code).find(|c| *c == code);
        let choices: Vec<&'static str> = if language == "auto" {
            picked.iter().filter_map(|c| known(c)).filter(|c| installed(dir, c)).collect()
        } else {
            known(language).into_iter().collect()
        };
        let current = *choices.first().ok_or_else(|| anyhow!("Choose a voice language in Settings."))?;
        let vad = std::fs::read(SHARED[0].path(dir)).context("The voice pack is not installed yet")?;
        let detector = if choices.len() > 1 {
            let mut model = lid::Model::from_file(SHARED[1].path(dir)).map_err(|e| anyhow!("Language detector: {e}"))?;
            model.set_vad(&vad).map_err(|e| anyhow!("Language detector: {e}"))?;
            model.set_threads(threads);
            Some(model)
        } else { None };
        let mut engine = Self { session: None, packs: HashMap::new(), detector, dir: dir.to_owned(), threads,
            choices, current, heard: Vec::new(), committed: String::new(), partial: String::new(), active: false };
        engine.models(current)?;
        Ok(engine)
    }

    pub fn label(&self) -> String {
        let names: Vec<_> = LANGUAGES.iter().filter(|l| self.choices.contains(&l.code)).map(|l| l.name).collect();
        format!("Light voice ({})", names.join(", "))
    }

    /// Bangla, Hindi and many others put the verb last, so half a sentence says nothing safe to act on.
    pub fn acts_early(&self) -> bool { self.choices == ["en"] }

    fn models(&mut self, code: &str) -> Result<&Models> {
        let pack = pack_for(code).ok_or_else(|| anyhow!("Unknown language {code}"))?;
        if !self.packs.contains_key(pack.name) {
            let mut models = Models::load_file(pack.path(&self.dir), SHARED[0].path(&self.dir)).map_err(|e| anyhow!("Voice pack {}: {e}", pack.name))?;
            models.set_threads(self.threads);
            self.packs.insert(pack.name, Box::new(models));
        }
        Ok(&self.packs[pack.name])
    }

    pub fn begin(&mut self) -> Result<()> {
        self.reset();
        self.active = true;
        if self.detector.is_none() { self.open(self.current)?; }
        Ok(())
    }

    fn open(&mut self, code: &'static str) -> Result<()> {
        self.session = None;
        let session = Session::new(self.models(code)?, code, Default::default()).map_err(|e| anyhow!(e))?;
        // SAFETY: the session borrows a boxed `Models` that `packs` never removes or moves while the engine
        // lives, and `session` is declared first, so it is dropped before `packs`.
        self.session = Some(unsafe { std::mem::transmute::<Session<'_>, Session<'static>>(session) });
        self.current = code;
        Ok(())
    }

    /// Picks the language of the audio so far and lets the recognizer catch up on it. A few words are easy
    /// to mistake (Bangla for Hindi, say), so this runs again on the finished sentence.
    fn settle(&mut self) -> Result<()> {
        if self.detector.is_none() { return Ok(()); }
        let base = |c: &'static str| c.split('-').next().unwrap_or(c);
        let codes: Vec<&str> = self.choices.iter().map(|c| base(c)).collect();
        let guess = self.detector.as_ref().and_then(|d| d.detect(&self.heard, &codes))
            .filter(|(_, sure)| *sure >= 0.15).map(|(code, _)| code);
        // Nothing certain: stay with the language heard last.
        let code = self.choices.iter().copied().find(|c| guess.as_deref() == Some(base(c))).unwrap_or(self.current);
        if self.session.is_some() && code == self.current { return Ok(()); }
        self.open(code)?;
        self.committed.clear();
        self.partial.clear();
        let audio = std::mem::take(&mut self.heard);
        self.run(&audio);
        self.heard = audio;
        Ok(())
    }

    fn run(&mut self, audio: &[f32]) {
        let Some(session) = &mut self.session else { return };
        let events = session.push(audio);
        self.take(events);
    }

    fn take(&mut self, events: Vec<Event>) {
        for event in events {
            match event {
                Event::Commit(words) => { append(&mut self.committed, &words); self.partial.clear(); }
                Event::Replace(words) => { self.committed.clear(); append(&mut self.committed, &words); self.partial.clear(); }
                Event::Partial { open, tail } => {
                    self.partial.clear();
                    append(&mut self.partial, &open);
                    append(&mut self.partial, &tail);
                }
                Event::Eou { .. } => {}
            }
        }
    }

    pub fn feed(&mut self, audio: &[f32]) -> Result<String> {
        if !self.active { self.begin()?; }
        if self.detector.is_some() && self.heard.len() < REMEMBER { self.heard.extend_from_slice(audio); }
        if self.session.is_some() {
            self.run(audio);
        } else if self.heard.len() >= DETECT_AFTER {
            self.settle()?;
        }
        Ok(self.text())
    }

    pub fn finalize(&mut self) -> Result<String> {
        if !self.active { return Ok(String::new()); }
        // Past this length the first guess had plenty to go on, and a replay would be incomplete.
        if self.heard.len() < REMEMBER { self.settle()?; }
        if let Some(session) = &mut self.session {
            let events = session.finish();
            self.take(events);
        }
        let text = self.text();
        self.reset();
        Ok(text)
    }

    pub fn reset(&mut self) {
        self.session = None;
        self.heard.clear();
        self.committed.clear();
        self.partial.clear();
        self.active = false;
    }

    fn text(&self) -> String {
        match (self.committed.is_empty(), self.partial.is_empty()) {
            (_, true) => self.committed.clone(),
            (true, _) => self.partial.clone(),
            _ => format!("{} {}", self.committed, self.partial),
        }
    }
}

fn append(line: &mut String, words: &[Word]) {
    for word in words {
        if !line.is_empty() && !word.join { line.push(' '); }
        line.push_str(&word.text);
    }
}

/// Live text that is steady enough to act on: without the newest word or the full stop the recognizer guesses.
pub fn steady(text: &str) -> &str {
    text.trim_end_matches(['.', '!', '?', ',', '…', ' ']).rsplit_once(' ').map_or("", |(head, _)| head)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_language_has_a_pack() {
        for language in &LANGUAGES {
            assert_eq!(files_for(language.code).len(), 3, "{}", language.code);
        }
        for pack in &PACKS {
            assert!(LANGUAGES.iter().any(|l| l.pack == pack.name) && pack.sha256.len() == 64, "{}", pack.name);
        }
    }

    #[test]
    fn a_guess_at_the_newest_word_is_not_acted_on() {
        assert_eq!(steady("Open notes."), "Open");
        assert_eq!(steady("Search the web for Easy Past."), "Search the web for Easy");
        assert_eq!(steady("Open"), "");
    }

    /// Set ZDIVE_TINY_DIR (unpacked files) and ZDIVE_TINY_AUDIO (`code=file.f32=expected words;...`, 16 kHz f32).
    #[test]
    #[ignore = "Needs downloaded voice packs"]
    fn hears_recorded_speech() {
        let dir = PathBuf::from(std::env::var("ZDIVE_TINY_DIR").unwrap());
        let cases = std::env::var("ZDIVE_TINY_AUDIO").unwrap();
        let cases: Vec<Vec<&str>> = cases.split(';').map(|c| c.split('=').collect()).collect();
        let mut picked: Vec<String> = cases.iter().map(|c| c[0].to_owned()).collect();
        picked.sort(); picked.dedup();
        let mut auto = TinyEngine::load(&dir, "auto", &picked, 2).unwrap();
        for case in &cases {
            let pcm: Vec<f32> = std::fs::read(case[1]).unwrap().chunks_exact(4)
                .map(|b| f32::from_le_bytes(b.try_into().unwrap())).collect();
            let mut single = TinyEngine::load(&dir, case[0], &[], 2).unwrap();
            for engine in [&mut single, &mut auto] {
                // Twice: the second utterance must start clean.
                for _ in 0..2 {
                    engine.begin().unwrap();
                    for frame in pcm.chunks(512) { engine.feed(frame).unwrap(); }
                    let text = engine.finalize().unwrap();
                    println!("{} -> {} [{}]", case[0], text, engine.current);
                    assert!(text.contains(case[2]), "{text}");
                }
            }
        }
    }
}
