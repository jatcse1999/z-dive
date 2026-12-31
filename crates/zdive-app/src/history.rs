//! Finished tasks kept on this PC, so they are still listed after a restart.
use anyhow::Result;
use std::path::{Path, PathBuf};
use zdive_core::{AppConfig, RunTrace, TraceEventKind};

const LIMIT: usize = 100;

fn path() -> PathBuf { AppConfig::config_path().with_file_name("history.json") }

pub fn load() -> Vec<RunTrace> { read(&path()) }

pub fn clear() -> Result<()> {
    match std::fs::remove_file(path()) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.into()),
        _ => Ok(()),
    }
}

pub fn record(run: &RunTrace) -> Result<()> { merge(&path(), run) }

fn read(path: &Path) -> Vec<RunTrace> {
    std::fs::read(path).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
}

fn merge(path: &Path, run: &RunTrace) -> Result<()> {
    let mut runs = read(path);
    runs.retain(|r| r.run_id != run.run_id);
    runs.push(slim(run));
    let extra = runs.len().saturating_sub(LIMIT);
    runs.drain(..extra);
    if let Some(dir) = path.parent() { std::fs::create_dir_all(dir)?; }
    // A crash while writing must not lose the older tasks.
    let stage = path.with_extension("json.part");
    std::fs::write(&stage, serde_json::to_vec(&runs)?)?;
    std::fs::rename(stage, path)?;
    Ok(())
}

/// Only what the task view shows: no screen contents, tool arguments or full results.
fn slim(run: &RunTrace) -> RunTrace {
    let mut out = run.clone();
    out.success = Some(run.success == Some(true));
    out.events.retain(|e| matches!(e.kind, TraceEventKind::RunStarted | TraceEventKind::ContextHandoff
        | TraceEventKind::WordSteer | TraceEventKind::ToolResult | TraceEventKind::Error
        | TraceEventKind::RunCompleted | TraceEventKind::RunCancelled)
        || e.kind == TraceEventKind::ModelThought && e.title == "Plan Thought");
    for event in &mut out.events {
        event.tool_args = None;
        if event.kind == TraceEventKind::ToolResult {
            event.content = event.content.lines().next().unwrap_or_default().chars().take(160).collect();
        } else {
            event.content = event.content.chars().take(2000).collect();
        }
    }
    out
}

#[test]
fn keeps_recent_tasks_without_screen_contents() {
    use zdive_core::TraceEvent;
    let path = std::env::temp_dir().join(format!("zdive-history-{}.json", std::process::id()));
    let _ = std::fs::remove_file(&path);
    let mut run = RunTrace::new("Open Notepad", "p", "m", "low");
    run.events.push(TraceEvent::new(0, TraceEventKind::DomSnapshot, "DOM", "private screen"));
    run.events.push(TraceEvent::new(1, TraceEventKind::ToolResult, "Read", "Read the window\nprivate screen")
        .with_tool("read", serde_json::json!({"text": "private screen"})));
    merge(&path, &run).unwrap();
    merge(&path, &run).unwrap();
    assert!(!std::fs::read_to_string(&path).unwrap().contains("private screen"));
    assert_eq!(read(&path).len(), 1);
    for i in 0..LIMIT + 5 { merge(&path, &RunTrace::new(format!("task {i}"), "p", "m", "low")).unwrap(); }
    let kept = read(&path);
    assert_eq!((kept.len(), kept.last().unwrap().goal.as_str()), (LIMIT, "task 104"));
    std::fs::remove_file(path).unwrap();
}
