use zdive_core::{AppConfig, ProviderKind};
use zdive_providers::{ProviderEngine, TurnRequest};
use std::time::Instant;

/// Separate service latency from desktop inspection and tool execution.
#[tokio::test]
#[ignore = "Uses one real request on the selected subscription"]
async fn text_only_latency() -> anyhow::Result<()> {
    let cfg = AppConfig::load();
    anyhow::ensure!(
        cfg.provider == ProviderKind::Antigravity,
        "Select Antigravity first"
    );
    let engine = ProviderEngine::new().for_account(cfg.account_id(&cfg.provider));
    let request = TurnRequest {
        system_prompt: "Connection check. No tools.".into(),
        prompt: "Reply with exactly READY.".into(),
        images: vec![],
        model: cfg.model.clone(),
        effort: cfg.reasoning_effort,
        new_session: true,
    };
    let start = Instant::now();
    let result = engine
        .send_turn(&cfg.provider, cfg.api(), &request, None)
        .await;
    println!(
        "{} text-only wall time: {:?}",
        cfg.model_pill_label(),
        start.elapsed()
    );
    engine.shutdown_all().await;
    let response = result?;
    anyhow::ensure!(
        response
            .raw_text
            .trim()
            .trim_end_matches('.')
            .eq_ignore_ascii_case("ready"),
        "Provider returned an unexpected reply"
    );
    Ok(())
}
