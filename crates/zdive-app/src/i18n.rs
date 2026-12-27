//! Interface languages. English text is the key, so anything without a translation stays readable.
//! Built-in packs live in `assets/lang`. A JSON file with the same shape in
//! `%APPDATA%\Zdive-Computer\lang` adds a language or overrides a built-in one.
use anyhow::{Context, Result};
use serde::Deserialize;
use std::{borrow::Cow, collections::{BTreeMap, HashMap}, path::PathBuf, sync::Arc};

#[derive(Deserialize, Clone)]
struct Pack {
    code: String,
    name: String,
    strings: HashMap<String, String>,
}

struct Active { code: String, strings: Arc<HashMap<String, String>> }

const BUILT_IN: [&str; 3] = [
    include_str!("../../../assets/lang/bn.json"),
    include_str!("../../../assets/lang/hi.json"),
    include_str!("../../../assets/lang/es.json"),
];
static ACTIVE: parking_lot::RwLock<Option<Active>> = parking_lot::RwLock::new(None);

pub fn folder() -> PathBuf {
    zdive_core::AppConfig::config_path().with_file_name("lang")
}

fn packs() -> BTreeMap<String, Pack> {
    let mut all: BTreeMap<String, Pack> = BUILT_IN.iter()
        .filter_map(|raw| serde_json::from_str::<Pack>(raw).ok())
        .map(|p| (p.code.clone(), p)).collect();
    for file in std::fs::read_dir(folder()).into_iter().flatten().flatten() {
        let path = file.path();
        if path.extension().is_none_or(|e| e != "json") || path.file_name().is_some_and(|n| n == "template.json") { continue; }
        let parsed = std::fs::read_to_string(&path).map_err(anyhow::Error::from)
            .and_then(|raw| Ok(serde_json::from_str::<Pack>(raw.trim_start_matches('\u{feff}'))?));
        match parsed {
            Ok(mut pack) => {
                // Lines left out of a user's file fall back to the built-in translation.
                if let Some(old) = all.get(&pack.code) {
                    for (k, v) in &old.strings { pack.strings.entry(k.clone()).or_insert_with(|| v.clone()); }
                }
                all.insert(pack.code.clone(), pack);
            }
            Err(e) => tracing::warn!("Skipped language file {}: {e:#}", path.display()),
        }
    }
    all
}

/// Every language the picker offers, as (code, name in that language).
pub fn available() -> Vec<(String, String)> {
    let mut list = vec![("en".to_string(), "English".to_string())];
    list.extend(packs().into_values().filter(|p| p.code != "en").map(|p| (p.code, p.name)));
    list
}

pub fn set(code: &str) {
    *ACTIVE.write() = packs().remove(code)
        .map(|p| Active { code: p.code, strings: Arc::new(p.strings) });
}

pub fn code() -> String {
    ACTIVE.read().as_ref().map_or_else(|| "en".into(), |a| a.code.clone())
}

pub fn is_english() -> bool { ACTIVE.read().is_none() }

pub fn tr(source: &str) -> Cow<'_, str> {
    match ACTIVE.read().as_ref() {
        Some(a) => a.strings.get(source).filter(|v| !v.is_empty()).map_or(Cow::Borrowed(source), |v| Cow::Owned(v.clone())),
        None => Cow::Borrowed(source),
    }
}

/// Writes a file that lists every English line, ready to translate.
pub fn write_template() -> Result<PathBuf> {
    let base: Pack = serde_json::from_str(BUILT_IN[0]).context("Built-in language pack")?;
    let strings: BTreeMap<&String, &str> = base.strings.keys().map(|k| (k, "")).collect();
    let dir = folder();
    std::fs::create_dir_all(&dir)?;
    let path = dir.join("template.json");
    std::fs::write(&path, serde_json::to_string_pretty(&serde_json::json!({
        "code": "xx", "name": "Language name", "strings": strings,
    }))?)?;
    Ok(path)
}

#[test]
fn built_in_packs_cover_the_same_lines() {
    let packs: Vec<Pack> = BUILT_IN.iter().map(|raw| serde_json::from_str(raw).unwrap()).collect();
    for pack in &packs {
        for line in packs[0].strings.keys() {
            assert!(pack.strings.get(line).is_some_and(|v| !v.is_empty()), "{} lacks: {line}", pack.code);
        }
        assert_eq!(pack.strings.len(), packs[0].strings.len(), "{}", pack.code);
        for (k, v) in &pack.strings {
            assert_eq!(k.matches("{}").count(), v.matches("{}").count(), "{}: {k}", pack.code);
        }
    }
}
