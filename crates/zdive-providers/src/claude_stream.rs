use crate::discovery::{account_env, command_for_provider, resolve_executable, spawn_cli_command};
use crate::types::{ChatImage, TurnDelta, TurnRequest, TurnResponse};
use anyhow::{anyhow, Context, Result};
use zdive_core::{ProviderKind, ReasoningEffort};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin};
use tokio::sync::{mpsc, oneshot, Mutex};

/// Shell-safe single-line base system prompt (no quotes/pipes/newlines so Windows `cmd.exe`
/// `.cmd` shims pass it verbatim while replacing Claude Code's heavy coding prompt).
const CLAUDE_COMPACT_BASE_PROMPT: &str = "You are Zdive, a fast Windows desktop automation planner. Reply only with one raw JSON object. Never call built-in CLI tools.";

#[derive(Debug)]
struct ClaudeTurnDone {
    is_error: bool,
    result_text: String,
    fallback_text: String,
}

struct ActiveClaudeTurn {
    delta_tx: mpsc::UnboundedSender<TurnDelta>,
    fallback_text: String,
    done_tx: Option<oneshot::Sender<ClaudeTurnDone>>,
}

struct LiveClaudeProcess {
    model: String,
    effort: ReasoningEffort,
    stdin: Arc<Mutex<ChildStdin>>,
    active_turn: Arc<Mutex<Option<ActiveClaudeTurn>>>,
    child: Arc<Mutex<Option<Child>>>,
    turns_sent: usize,
    last_system_prompt: String,
}

impl LiveClaudeProcess {
    async fn spawn(
        exe: &Path,
        account: Option<uuid::Uuid>,
        model: &str,
        effort: ReasoningEffort,
        use_env: bool,
    ) -> Result<Self> {
        let cwd = std::env::temp_dir().join("zdive-claude-cwd");
        let _ = std::fs::create_dir_all(&cwd);

        let args = build_claude_stream_args(model, effort);
        let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
        let mut cmd = spawn_cli_command(exe, &arg_refs);
        cmd.current_dir(&cwd)
            .kill_on_drop(true)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        if use_env {
            cmd.env_clear()
                .envs(account_env(&ProviderKind::Claude, account)?);
        }
        #[cfg(windows)]
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW

        let mut child = cmd
            .spawn()
            .with_context(|| format!("failed to spawn {} stream-json", exe.display()))?;
        let stdin = Arc::new(Mutex::new(child.stdin.take().unwrap()));
        let stdout = child.stdout.take().unwrap();
        let active_turn: Arc<Mutex<Option<ActiveClaudeTurn>>> = Arc::new(Mutex::new(None));
        let active_bg = Arc::clone(&active_turn);

        tokio::spawn(async move {
            let mut lines = BufReader::new(stdout).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                let trimmed = line.trim();
                if !trimmed.starts_with('{') {
                    continue;
                }
                let Ok(evt) = serde_json::from_str::<Value>(trimmed) else {
                    continue;
                };
                match parse_claude_stream_line(&evt) {
                    ClaudeStreamEvent::ThinkingDelta(th) => {
                        let guard = active_bg.lock().await;
                        if let Some(active) = guard.as_ref() {
                            let _ = active.delta_tx.send(TurnDelta::Thought(th));
                        }
                    }
                    ClaudeStreamEvent::TextDelta(tx) => {
                        let guard = active_bg.lock().await;
                        if let Some(active) = guard.as_ref() {
                            let _ = active.delta_tx.send(TurnDelta::Text(tx));
                        }
                    }
                    ClaudeStreamEvent::AssistantFallback(txt) => {
                        let mut guard = active_bg.lock().await;
                        if let Some(active) = guard.as_mut() {
                            if !txt.is_empty() {
                                active.fallback_text = txt;
                            }
                        }
                    }
                    ClaudeStreamEvent::Result { is_error, text } => {
                        let finished = active_bg.lock().await.take();
                        if let Some(mut active) = finished {
                            if let Some(done_tx) = active.done_tx.take() {
                                let _ = done_tx.send(ClaudeTurnDone {
                                    is_error,
                                    result_text: text,
                                    fallback_text: active.fallback_text,
                                });
                            }
                        }
                    }
                    ClaudeStreamEvent::Other => {}
                }
            }

            if let Some(mut active) = active_bg.lock().await.take() {
                if let Some(done_tx) = active.done_tx.take() {
                    let _ = done_tx.send(ClaudeTurnDone {
                        is_error: true,
                        result_text: "Claude stream-json process exited before result".into(),
                        fallback_text: active.fallback_text,
                    });
                }
            }
        });

        Ok(Self {
            model: model.to_string(),
            effort,
            stdin,
            active_turn,
            child: Arc::new(Mutex::new(Some(child))),
            turns_sent: 0,
            last_system_prompt: String::new(),
        })
    }

    async fn is_alive(&self) -> bool {
        let mut guard = self.child.lock().await;
        if let Some(child) = guard.as_mut() {
            matches!(child.try_wait(), Ok(None))
        } else {
            false
        }
    }

    async fn shutdown(&self) {
        if let Some(mut child) = self.child.lock().await.take() {
            let _ = child.kill().await;
        }
    }
}

/// Persistent warm bidirectional NDJSON client for Claude Code CLI
/// (`claude -p --input-format stream-json --output-format stream-json`).
/// Keeps process + auth + multi-turn KV-cached conversation alive across steps,
/// supports native base64 image blocks (vision!), streams thoughts/text live,
/// and pre-warms a standby process while idle for 0ms Turn-1 boot!
pub struct WarmClaudeClient {
    exe: PathBuf,
    account: Option<uuid::Uuid>,
    use_env: bool,
    active: Arc<Mutex<Option<LiveClaudeProcess>>>,
    standby: Arc<Mutex<Option<LiveClaudeProcess>>>,
}

impl WarmClaudeClient {
    pub fn new(account: Option<uuid::Uuid>) -> Result<Self> {
        let cmd_name = command_for_provider(&ProviderKind::Claude);
        let exe = resolve_executable(cmd_name)
            .ok_or_else(|| anyhow!("CLI '{}' not found in PATH", cmd_name))?;
        Ok(Self {
            exe,
            account,
            use_env: true,
            active: Arc::new(Mutex::new(None)),
            standby: Arc::new(Mutex::new(None)),
        })
    }

    #[cfg(test)]
    fn for_test_exe(exe: PathBuf) -> Self {
        Self {
            exe,
            account: None,
            use_env: false,
            active: Arc::new(Mutex::new(None)),
            standby: Arc::new(Mutex::new(None)),
        }
    }

    /// Pre-spawns a warm standby `claude -p --input-format stream-json` process while idle so
    /// the next command starts with 0ms process startup latency!
    pub async fn prewarm_session(&self, model: &str, effort: ReasoningEffort) -> Result<()> {
        let clean_model = model.trim();
        {
            let guard = self.standby.lock().await;
            if let Some(ref proc) = *guard {
                if proc.model == clean_model && proc.effort == effort && proc.is_alive().await {
                    return Ok(());
                }
            }
        }
        let fresh = LiveClaudeProcess::spawn(
            &self.exe,
            self.account,
            clean_model,
            effort,
            self.use_env,
        )
        .await?;
        let old = self.standby.lock().await.replace(fresh);
        if let Some(old_proc) = old {
            old_proc.shutdown().await;
        }
        Ok(())
    }

    pub async fn send_turn(
        &self,
        req: &TurnRequest,
        delta_tx: Option<mpsc::UnboundedSender<TurnDelta>>,
    ) -> Result<TurnResponse> {
        let started = Instant::now();
        let clean_model = req.model.trim();

        let mut proc = self.take_or_spawn_active(clean_model, req.effort, req.new_session).await?;

        // Include full SYSTEM_PROMPT once on turn 1 (or if system_prompt switched mid-session),
        // then omit on follow-up turns so Claude reuses its persistent KV-cached conversation!
        let include_sys = !req.system_prompt.is_empty()
            && (proc.turns_sent == 0 || proc.last_system_prompt != req.system_prompt);
        let prompt_text = if include_sys {
            format!("{}\n\n{}", req.system_prompt, req.prompt)
        } else {
            req.prompt.clone()
        };
        let payload = build_claude_user_message(&prompt_text, &req.images);

        let (local_tx, mut local_rx) = mpsc::unbounded_channel::<TurnDelta>();
        let (done_tx, done_rx) = oneshot::channel::<ClaudeTurnDone>();
        {
            let mut guard = proc.active_turn.lock().await;
            *guard = Some(ActiveClaudeTurn {
                delta_tx: local_tx,
                fallback_text: String::new(),
                done_tx: Some(done_tx),
            });
        }

        let delta_fwd = delta_tx.clone();
        let collector = tokio::spawn(async move {
            let mut text = String::new();
            let mut thoughts = String::new();
            while let Some(d) = local_rx.recv().await {
                match &d {
                    TurnDelta::Thought(t) => thoughts.push_str(t),
                    TurnDelta::Text(t) => text.push_str(t),
                }
                if let Some(ref ext) = delta_fwd {
                    let _ = ext.send(d);
                }
            }
            (text, thoughts)
        });

        // Write NDJSON message line to warm Claude stdin
        let write_res = {
            let mut stdin = proc.stdin.lock().await;
            let line = format!("{}\n", payload);
            tokio::time::timeout(Duration::from_secs(10), async {
                stdin.write_all(line.as_bytes()).await?;
                stdin.flush().await?;
                Ok::<_, std::io::Error>(())
            })
            .await
        };

        if let Err(err) = write_res.map_err(|_| anyhow!("Claude stdin write timed out")).and_then(|r| r.map_err(anyhow::Error::from)) {
            proc.active_turn.lock().await.take();
            let _ = collector.await;
            proc.shutdown().await;
            return Err(err);
        }

        let wait_res = tokio::time::timeout(Duration::from_secs(45), done_rx).await;
        let done = match wait_res {
            Ok(Ok(d)) => d,
            Ok(Err(_)) => {
                proc.active_turn.lock().await.take();
                let _ = collector.await;
                proc.shutdown().await;
                return Err(anyhow!("Claude stream-json turn channel closed"));
            }
            Err(_) => {
                proc.active_turn.lock().await.take();
                let _ = collector.await;
                proc.shutdown().await;
                return Err(anyhow!("Claude took more than 45 seconds to respond"));
            }
        };

        let (mut text, thoughts) = collector.await.unwrap_or_default();
        if text.trim().is_empty() {
            if !done.result_text.trim().is_empty() {
                text = done.result_text.clone();
            } else if !done.fallback_text.trim().is_empty() {
                text = done.fallback_text.clone();
            }
        }

        if done.is_error {
            proc.shutdown().await;
            let msg = if !done.result_text.trim().is_empty() {
                done.result_text
            } else {
                "Claude returned an error result".into()
            };
            return Err(anyhow!("Claude error: {msg}"));
        }

        proc.turns_sent += 1;
        if include_sys {
            proc.last_system_prompt = req.system_prompt.clone();
        }
        if proc.is_alive().await {
            *self.active.lock().await = Some(proc);
        } else {
            proc.shutdown().await;
        }

        Ok(TurnResponse {
            raw_text: text,
            thoughts,
            elapsed_ms: started.elapsed().as_millis() as u64,
        })
    }

    async fn take_or_spawn_active(
        &self,
        model: &str,
        effort: ReasoningEffort,
        new_session: bool,
    ) -> Result<LiveClaudeProcess> {
        let existing = self.active.lock().await.take();
        if let Some(proc) = existing {
            if !new_session
                && proc.model == model
                && proc.effort == effort
                && proc.is_alive().await
            {
                return Ok(proc);
            }
            proc.shutdown().await;
        }

        let standby = self.standby.lock().await.take();
        if let Some(proc) = standby {
            if proc.model == model && proc.effort == effort && proc.is_alive().await {
                tracing::debug!("Using pre-warmed standby Claude stream-json process (0ms spawn!)");
                return Ok(proc);
            }
            proc.shutdown().await;
        }

        LiveClaudeProcess::spawn(&self.exe, self.account, model, effort, self.use_env).await
    }

    pub async fn cancel_active_turn(&self) {
        if let Some(proc) = self.active.lock().await.take() {
            tokio::spawn(async move {
                proc.shutdown().await;
            });
        }
    }

    pub async fn shutdown(&self) {
        if let Some(proc) = self.active.lock().await.take() {
            proc.shutdown().await;
        }
        if let Some(proc) = self.standby.lock().await.take() {
            proc.shutdown().await;
        }
    }
}

pub(crate) fn build_claude_stream_args(model: &str, effort: ReasoningEffort) -> Vec<String> {
    let mut args = vec![
        "-p".to_string(),
        "--input-format".into(),
        "stream-json".into(),
        "--output-format".into(),
        "stream-json".into(),
        "--verbose".into(),
        "--include-partial-messages".into(),
        "--tools".into(),
        "".into(),
        "--strict-mcp-config".into(),
        "--disable-slash-commands".into(),
        "--no-session-persistence".into(),
        "--system-prompt".into(),
        CLAUDE_COMPACT_BASE_PROMPT.into(),
        "--effort".into(),
        effort.as_str().into(),
    ];
    if !model.is_empty() && model != "default" {
        args.push("--model".into());
        args.push(model.to_string());
    }
    args
}

pub(crate) fn build_claude_user_message(prompt_text: &str, images: &[ChatImage]) -> Value {
    let mut content = Vec::with_capacity(images.len() + 1);
    for img in images {
        content.push(json!({
            "type": "image",
            "source": {
                "type": "base64",
                "media_type": img.mime_type,
                "data": img.base64_data
            }
        }));
    }
    content.push(json!({
        "type": "text",
        "text": prompt_text
    }));
    json!({
        "type": "user",
        "message": {
            "role": "user",
            "content": content
        }
    })
}

enum ClaudeStreamEvent {
    ThinkingDelta(String),
    TextDelta(String),
    AssistantFallback(String),
    Result { is_error: bool, text: String },
    Other,
}

fn parse_claude_stream_line(evt: &Value) -> ClaudeStreamEvent {
    let etype = evt.get("type").and_then(|v| v.as_str()).unwrap_or("");
    match etype {
        "stream_event" => {
            if let Some(delta) = evt.pointer("/event/delta") {
                let dtype = delta.get("type").and_then(|v| v.as_str()).unwrap_or("");
                if dtype == "thinking_delta" {
                    if let Some(th) = delta.get("thinking").and_then(|v| v.as_str()) {
                        if !th.is_empty() {
                            return ClaudeStreamEvent::ThinkingDelta(th.to_string());
                        }
                    }
                } else if dtype == "text_delta" {
                    if let Some(tx) = delta.get("text").and_then(|v| v.as_str()) {
                        if !tx.is_empty() {
                            return ClaudeStreamEvent::TextDelta(tx.to_string());
                        }
                    }
                }
            }
            ClaudeStreamEvent::Other
        }
        "assistant" => {
            let mut out = String::new();
            if let Some(arr) = evt.pointer("/message/content").and_then(|v| v.as_array()) {
                for block in arr {
                    if block.get("type").and_then(|v| v.as_str()) == Some("text") {
                        if let Some(t) = block.get("text").and_then(|v| v.as_str()) {
                            out.push_str(t);
                        }
                    }
                }
            }
            ClaudeStreamEvent::AssistantFallback(out)
        }
        "result" => {
            let is_error = evt
                .get("is_error")
                .and_then(|v| v.as_bool())
                .unwrap_or(false)
                || evt.get("subtype").and_then(|v| v.as_str()) == Some("error_during_execution");
            let text = evt
                .get("result")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            ClaudeStreamEvent::Result { is_error, text }
        }
        _ => ClaudeStreamEvent::Other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_stream_json_args_and_multimodal_user_messages() {
        let args = build_claude_stream_args("claude-sonnet-5-6", ReasoningEffort::XHigh);
        assert!(args.contains(&"--input-format".to_string()));
        assert!(args.contains(&"--strict-mcp-config".to_string()));
        assert!(args.contains(&"--disable-slash-commands".to_string()));
        assert!(args.contains(&"xhigh".to_string()));
        assert!(args.contains(&"claude-sonnet-5-6".to_string()));

        let msg = build_claude_user_message(
            "Click Send",
            &[ChatImage {
                mime_type: "image/jpeg".into(),
                base64_data: "abc123".into(),
            }],
        );
        assert_eq!(msg["type"], "user");
        assert_eq!(msg["message"]["role"], "user");
        assert_eq!(msg["message"]["content"][0]["type"], "image");
        assert_eq!(msg["message"]["content"][0]["source"]["media_type"], "image/jpeg");
        assert_eq!(msg["message"]["content"][0]["source"]["data"], "abc123");
        assert_eq!(msg["message"]["content"][1]["type"], "text");
        assert_eq!(msg["message"]["content"][1]["text"], "Click Send");
    }

    #[tokio::test]
    async fn persistent_warm_claude_reuses_process_streams_deltas_and_caches_system_prompt() {
        // Spawn a mock Python script speaking Claude Code's exact stream-json NDJSON protocol
        let dir = std::env::temp_dir().join(format!("zdive-mock-claude-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let py_script = dir.join("mock_claude.py");
        let shim = dir.join("mock_claude.cmd");
        std::fs::write(
            &py_script,
            r#"import sys, json, os
turn = 0
for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    msg = json.loads(line)
    turn += 1
    blocks = msg["message"]["content"]
    has_img = any(b.get("type") == "image" for b in blocks)
    txt = next((b.get("text", "") for b in blocks if b.get("type") == "text"), "")
    has_sys = "SYS_CONTRACT" in txt
    print(json.dumps({"type":"stream_event","event":{"delta":{"type":"thinking_delta","thinking":f"t{turn}"}}}), flush=True)
    out = json.dumps({"done": f"pid={os.getpid()} turn={turn} img={has_img} sys={has_sys}"})
    print(json.dumps({"type":"stream_event","event":{"delta":{"type":"text_delta","text":out}}}), flush=True)
    print(json.dumps({"type":"result","is_error":False,"result":out}), flush=True)
"#,
        )
        .unwrap();
        std::fs::write(
            &shim,
            format!("@echo off\r\npython \"{}\" %*\r\n", py_script.display()),
        )
        .unwrap();

        let client = WarmClaudeClient::for_test_exe(shim.clone());
        let (tx, mut rx) = mpsc::unbounded_channel();

        // Turn 1: sends SYS_CONTRACT + image
        let r1 = client
            .send_turn(
                &TurnRequest {
                    system_prompt: "SYS_CONTRACT".into(),
                    prompt: "Step 1".into(),
                    images: vec![ChatImage {
                        mime_type: "image/jpeg".into(),
                        base64_data: "AAAA".into(),
                    }],
                    model: "claude-sonnet-5-6".into(),
                    effort: ReasoningEffort::Low,
                    new_session: true,
                },
                Some(tx.clone()),
            )
            .await
            .unwrap();
        assert!(r1.raw_text.contains("turn=1"), "r1={}", r1.raw_text);
        assert!(r1.raw_text.contains("img=True"), "r1={}", r1.raw_text);
        assert!(r1.raw_text.contains("sys=True"), "r1={}", r1.raw_text);
        assert_eq!(r1.thoughts, "t1");

        // Turn 2: reuses the EXACT SAME warm process (turn=2, same PID!) and skips re-sending SYS_CONTRACT!
        let r2 = client
            .send_turn(
                &TurnRequest {
                    system_prompt: "SYS_CONTRACT".into(),
                    prompt: "Step 2".into(),
                    images: vec![],
                    model: "claude-sonnet-5-6".into(),
                    effort: ReasoningEffort::Low,
                    new_session: false,
                },
                Some(tx),
            )
            .await
            .unwrap();
        assert!(r2.raw_text.contains("turn=2"), "r2={}", r2.raw_text);
        assert!(r2.raw_text.contains("img=False"), "r2={}", r2.raw_text);
        assert!(r2.raw_text.contains("sys=False"), "r2={}", r2.raw_text);
        assert_eq!(r2.thoughts, "t2");

        // Verify live deltas streamed through the channel
        let mut got_thought = false;
        while let Ok(d) = rx.try_recv() {
            if matches!(d, TurnDelta::Thought(_)) {
                got_thought = true;
            }
        }
        assert!(got_thought);

        client.shutdown().await;
        let _ = std::fs::remove_dir_all(&dir);
    }
}
