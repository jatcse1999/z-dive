//! Only install the provider chosen by the user. Leave sign-in to the vendor CLI.
use anyhow::{Context, Result, ensure};
use zdive_core::ProviderKind;
use zdive_cursor::AppCatalog;
use zdive_providers::{
    discovery::{account_env, command_for_provider, login_command_for_provider, signed_in, spawn_cli_command},
    resolve_executable,
};

pub fn package(kind: &ProviderKind) -> Option<&'static str> {
    use ProviderKind::*;
    Some(match kind {
        Codex => "OpenAI.Codex",
        Antigravity => "Google.AntigravityCLI",
        Claude => "Anthropic.ClaudeCode",
        OpenCode => "Anomaly.OpenCode",
        _ => return None,
    })
}

fn guide(kind: &ProviderKind) -> Option<&'static str> {
    use ProviderKind::*;
    Some(match kind {
        Cursor => "https://cursor.com/docs/cli/installation",
        Kiro => "https://kiro.dev/docs/cli/",
        Grok => "https://docs.x.ai/",
        Pi => "https://pi.dev/",
        _ => return None,
    })
}

async fn winget(id: &str) -> Result<()> {
    let Some(path) = resolve_executable("winget") else {
        AppCatalog::open_url("https://apps.microsoft.com/detail/9nblggh4nns1")?;
        anyhow::bail!("Get App Installer from Microsoft, then retry.");
    };
    let status = tokio::process::Command::new(path)
        .args([
            "install",
            "--exact",
            "--id",
            id,
            "--source",
            "winget",
            "--silent",
            "--disable-interactivity",
            "--accept-source-agreements",
            "--accept-package-agreements",
        ])
        .creation_flags(0x08000000)
        .status()
        .await
        .context("Windows Package Manager could not start")?;
    ensure!(
        status.success(),
        "WinGet could not install {id} ({status}). Check App Installer and retry."
    );
    Ok(())
}

pub async fn speech_runtime() -> Result<()> {
    let system = std::path::PathBuf::from(
        std::env::var_os("SystemRoot").context("Missing Windows directory")?,
    )
    .join("System32");
    if [
        "vcruntime140.dll",
        "vcruntime140_1.dll",
        "msvcp140.dll",
        "msvcp140_1.dll",
    ]
    .iter()
    .any(|name| !system.join(name).is_file())
    {
        winget("Microsoft.VCRedist.2015+.x64").await?;
    }
    Ok(())
}

pub async fn setup(kind: &ProviderKind, installed: bool, id: Option<zdive_core::Uuid>, logout: bool) -> Result<String> {
    ensure!(installed || !logout, "Provider not installed.");
    let command = command_for_provider(kind);
    if !installed {
        if let Some(id) = package(kind) {
            winget(id).await?;
            ensure!(
                resolve_executable(command).is_some(),
                "Installed. Restart Zdive to refresh the Windows path."
            );
            return Ok(format!(
                "{} installed. Choose Sign in to connect your account.",
                kind.short_name()
            ));
        }
        AppCatalog::open_url(guide(kind).context("Use an API key in Controls")?)?;
        return Ok("Follow the provider instructions, then refresh models.".into());
    }
    let path = resolve_executable(command)
        .context("Provider missing. Refresh models and install it again.")?;
    if !logout && signed_in(kind, &path, id).await == Some(true) {
        return Ok(format!("{} is signed in.", kind.short_name()));
    }
    let args = auth_args(kind, logout)?;
    let mut cmd = spawn_cli_command(&path, &args);
    // The vendor owns the interactive OAuth browser/device flow. Never put
    // tokens in the UI, command line, trace, or the parent process environment.
    cmd.current_dir(std::env::temp_dir()).env_clear().envs(account_env(kind, id)?)
        .creation_flags(0x00000010); // CREATE_NEW_CONSOLE
    let mut child = cmd.spawn().context("Could not open the provider window")?;
    // OAuth may have completed while the CLI is still waiting for its terminal to close.
    let status = loop {
        tokio::select! {
            status = child.wait() => break status?,
            _ = tokio::time::sleep(std::time::Duration::from_secs(2)), if *kind == ProviderKind::Antigravity => {
                if signed_in(kind, &path, id).await == Some(!logout) {
                    tokio::spawn(async move { let _ = child.wait().await; });
                    return Ok(if logout {"Signed out."} else {"Signed in."}.into());
                }
            }
        }
    };
    let confirmed = signed_in(kind, &path, id).await;
    ensure!(confirmed.map_or(status.success(), |yes| yes != logout),
        "Account change unfinished. Try again or refresh models.");
    let label = match (logout, confirmed) {
        (_, None) => "account window closed. Check your provider to confirm.",
        (true, _) => "signed out.",
        _ => "signed in.",
    };
    Ok(format!("{} {label}", kind.short_name()))
}

fn auth_args(kind: &ProviderKind, logout: bool) -> Result<Vec<&'static str>> {
    ensure!(!kind.is_byok(), "Use API settings for this provider.");
    // Pi uses interactive /login and /logout commands inside its terminal.
    if *kind == ProviderKind::Pi { return Ok(vec![]); }
    let mut args: Vec<_> = login_command_for_provider(kind).split_whitespace().skip(1).collect();
    ensure!(args.last() == Some(&"login"), "Unsupported authentication command.");
    if logout { *args.last_mut().unwrap() = "logout"; }
    Ok(args)
}

#[test]
fn auth_commands_use_the_vendor_entrypoint() {
    use ProviderKind::*;
    for kind in [Antigravity, Codex, Cursor, Grok, Kiro] {
        assert_eq!(auth_args(&kind, true).unwrap(), ["logout"]);
        assert_eq!(auth_args(&kind, false).unwrap(), ["login"]);
    }
    for kind in [Claude, OpenCode] {
        assert_eq!(auth_args(&kind, true).unwrap(), ["auth", "logout"]);
        assert_eq!(auth_args(&kind, false).unwrap(), ["auth", "login"]);
    }
    assert!(auth_args(&OpenAiByok, true).is_err());
}

#[test]
fn every_subscription_has_an_install_path() {
    for kind in ProviderKind::all_byos() {
        assert!(package(kind).is_some() || guide(kind).is_some());
        assert_eq!(
            login_command_for_provider(kind).split_whitespace().next(),
            Some(command_for_provider(kind))
        );
    }
    assert_eq!(package(&ProviderKind::Codex), Some("OpenAI.Codex"));
}
