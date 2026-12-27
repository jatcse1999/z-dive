//! Per-user, pinned voice pack. Download to staging and verify before publishing.
use anyhow::{Context, Result, ensure};
use zdive_core::VoiceConfig;
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use tokio::io::AsyncWriteExt;

const MODEL: &str = "moonshine-streaming-medium-Q8_0.gguf";
const FILES: [(&str, &str, u64, &str); 4] = [
    ("speech.whl", "https://files.pythonhosted.org/packages/c1/f5/ec28c26e2b922bf108620beff7526b222820f6ed9608ab3216de38f7cb8f/transcribe_cpp_native-0.6.0-py3-none-win_amd64.whl", 18283895, "962831b15077339d2b2fbf3a70d8ade163e67941577f5ffbee3797e5a7d20d4f"),
    ("runtime.whl", "https://files.pythonhosted.org/packages/a9/3e/27039badc39a1b01628b6b40b1ff1bf4a886e6dfb2f311c483606b7c86f7/onnxruntime-1.32.0-cp312-cp312-win_amd64.whl", 16698767, "efe7456952c243a05a53d5b8732953625144642c2f3989094277f6217f0c0c40"),
    ("silero_vad.onnx", "https://raw.githubusercontent.com/snakers4/silero-vad/v6.3/src/silero_vad/data/silero_vad.onnx", 2204103, "f6f4407b41e05e277e7f5cfd9b9ae957b1dfe763c6076a934734c0b448e09b31"),
    (MODEL, "https://huggingface.co/handy-computer/moonshine-streaming-medium-gguf/resolve/56302cde2ae162d1357a833d91775bcd06e91e1b/moonshine-streaming-medium-Q8_0.gguf", 295793568, "f7c9564249b508f6012927ec4f9e536087da53a7047f858ca9975bea5f75299e"),
];

pub fn folder() -> Result<PathBuf> {
    Ok(PathBuf::from(std::env::var_os("LOCALAPPDATA").context("Missing local application folder")?)
        .join("Zdive-Computer").join("voice-0.6"))
}

pub fn models_folder() -> Result<PathBuf> {
    Ok(PathBuf::from(std::env::var_os("LOCALAPPDATA").context("Missing local application folder")?)
        .join("Zdive-Computer").join("models"))
}

pub fn configure(cfg: &mut VoiceConfig, dir: &Path) {
    cfg.enabled = true;
    cfg.transcribe_dll_path = dir.join("transcribe.dll").to_string_lossy().into_owned();
    cfg.stt_model_path = dir.join(MODEL).to_string_lossy().into_owned();
    cfg.vad_model_path = dir.join("silero_vad.onnx").to_string_lossy().into_owned();
}

/// Whisper large-v3-turbo for every language the fast English model does not know.
const MULTILINGUAL: (&str, &str, u64, &str) = ("whisper-large-v3-turbo-Q5_K_M.gguf",
    "https://huggingface.co/handy-computer/whisper-large-v3-turbo-gguf/resolve/18ada752005f5fddef499256f9a458d0b37a203a/whisper-large-v3-turbo-Q5_K_M.gguf",
    619628096, "06fc9923c09fb3ae878ea12c34d1be3ed18fad039ab14b4b045c7b6c40af56b2");

pub fn multilingual_path() -> Result<PathBuf> { Ok(models_folder()?.join(MULTILINGUAL.0)) }

pub async fn download_multilingual(progress: impl FnMut(u8)) -> Result<PathBuf> {
    download_model(MULTILINGUAL, progress).await
}

/// Fast one-click download of just the pinned Moonshine Streaming Medium Q8_0 GGUF (282 MB)
/// when `transcribe.dll` and Silero VAD are already available on this machine.
pub async fn download_moonshine_only(progress: impl FnMut(u8)) -> Result<PathBuf> {
    download_model(FILES[3], progress).await
}

async fn download_model(file: (&str, &str, u64, &str), mut progress: impl FnMut(u8)) -> Result<PathBuf> {
    let dir = models_folder()?;
    tokio::fs::create_dir_all(&dir).await?;
    let (name, url, size, hash) = file;
    let stage = dir.join(format!("{name}.part"));
    let dest = dir.join(name);

    let client = reqwest::Client::builder()
        .https_only(true)
        .connect_timeout(std::time::Duration::from_secs(15))
        .read_timeout(std::time::Duration::from_secs(45))
        .build()?;
    let mut response = client.get(url).send().await?.error_for_status()?;
    let mut file = tokio::fs::File::create(&stage).await?;
    let mut digest = Sha256::new();
    let mut count = 0u64;
    let mut percent = 0u8;
    while let Some(bytes) = response.chunk().await? {
        count += bytes.len() as u64;
        ensure!(count <= size, "Unexpected size for {name}");
        digest.update(&bytes);
        file.write_all(&bytes).await?;
        let current = ((count * 100) / size) as u8;
        if current != percent {
            progress(current);
            percent = current;
        }
    }
    file.flush().await?;
    drop(file);
    ensure!(
        count == size && format!("{:x}", digest.finalize()) == hash,
        "Could not verify {name}. Retry the download."
    );
    tokio::fs::rename(stage, &dest).await?;
    Ok(dest)
}

fn unpack(archive: &Path, root: &Path) -> Result<()> {
    let mut zip = zip::ZipArchive::new(std::fs::File::open(archive)?)?;
    for i in 0..zip.len() {
        let mut file = zip.by_index(i)?;
        let Some(path) = file.enclosed_name() else { continue };
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else { continue };
        if name == "onnxruntime.dll" || name == "transcribe.dll"
            || (name.starts_with("ggml") && name.ends_with(".dll")) {
            std::io::copy(&mut file, &mut std::fs::File::create(root.join(name))?)?;
        }
    }
    Ok(())
}

pub async fn download(dir: &Path, mut progress: impl FnMut(u8)) -> Result<()> {
    let client = reqwest::Client::builder().https_only(true)
        .connect_timeout(std::time::Duration::from_secs(15))
        .read_timeout(std::time::Duration::from_secs(45)).build()?;
    tokio::fs::create_dir_all(dir).await?;
    let total = FILES.iter().map(|f| f.2).sum::<u64>();
    let mut received = 0;
    let mut percent = 0;
    for (name, url, size, hash) in FILES {
        let stage = dir.join(format!("{name}.part"));
        let dest = dir.join(name);
        let mut response = client.get(url).send().await?.error_for_status()?;
        let mut file = tokio::fs::File::create(&stage).await?;
        let mut digest = Sha256::new();
        let mut count = 0;
        while let Some(bytes) = response.chunk().await? {
            count += bytes.len() as u64;
            ensure!(count <= size, "Unexpected size for {name}");
            digest.update(&bytes);
            file.write_all(&bytes).await?;
            let current = ((received + count) * 100 / total) as u8;
            if current != percent { progress(current); percent = current; }
        }
        file.flush().await?;
        drop(file);
        ensure!(count == size && format!("{:x}", digest.finalize()) == hash,
            "Could not verify {name}. Retry the download.");
        if name.ends_with(".whl") {
            let (source, root) = (stage.clone(), dir.to_owned());
            tokio::task::spawn_blocking(move || unpack(&source, &root)).await??;
            tokio::fs::remove_file(stage).await?;
        } else {
            tokio::fs::rename(stage, dest).await?;
        }
        received += size;
    }
    for name in ["transcribe.dll", "onnxruntime.dll", "ggml.dll", "ggml-cpu-x64.dll"] {
        ensure!(dir.join(name).is_file(), "Missing {name} in voice pack");
    }
    Ok(())
}

#[tokio::test]
#[ignore = "Downloads the pinned Windows voice pack (333 MB)"]
async fn verify_voice_pack() -> Result<()> {
    let path = std::env::temp_dir().join(format!("zdive-voice-test-{}", std::process::id()));
    std::fs::create_dir(&path)?;
    download(&path, |p| if p % 10 == 0 { println!("{p}%"); }).await?;
    check_pack(&path)
}

#[cfg(test)]
fn check_pack(path: &Path) -> Result<()> {
    let mut cfg = VoiceConfig::default();
    configure(&mut cfg, path);
    let engine = zdive_voice::TranscribeEngine::load(Path::new(&cfg.transcribe_dll_path),
        Path::new(&cfg.stt_model_path), 2, false, "en")?;
    println!("Loaded transcribe {}", engine.version());
    drop(engine);
    let vad = zdive_voice::VadEngine::load_or_fallback(Path::new(&cfg.vad_model_path), 512, 32);
    assert_eq!(vad.label(), "Silero Neural VAD");
    Ok(())
}


#[test]
#[ignore = "Requires a local ZDIVE_TEST_PACK directory"]
fn verify_existing_pack() -> Result<()> {
    let path = PathBuf::from(std::env::var("ZDIVE_TEST_PACK")?);
    check_pack(&path)
}
