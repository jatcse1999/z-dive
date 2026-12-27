//! Fast deterministic loopback integration tests for Zdive 2.0:
//! - Scoped ReadinessCache reuse across consecutive turns
//! - Incremental SSE JSONL action dispatch with zero duplicate replay & RunMetrics recording
//! - Safe refusal on unreachable endpoints (zero desktop/tool dispatch)
#![cfg(windows)]

use zdive_agent::{AgentHarness, ToolExecutor};
use zdive_core::{
    AppConfig, ProviderKind, ReasoningEffort, SteeringHub, TraceEventKind, TraceStore,
    VerificationState,
};
use zdive_cursor::AppCatalog;
use zdive_providers::ProviderEngine;
use zdive_uia::UiaEngine;
use serde_json::json;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

fn shared_uia() -> UiaEngine {
    static UIA: OnceLock<UiaEngine> = OnceLock::new();
    UIA.get_or_init(|| UiaEngine::start().expect("UiaEngine::start"))
        .clone()
}
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;

async fn read_http_request(stream: &mut BufReader<tokio::net::TcpStream>) -> String {
    let mut length = 0usize;
    loop {
        let mut line = String::new();
        let n = stream.read_line(&mut line).await.unwrap();
        if n == 0 || line.trim().is_empty() {
            break;
        }
        if let Some(v) = line.to_ascii_lowercase().strip_prefix("content-length:") {
            length = v.trim().parse().unwrap_or(0);
        }
    }
    let mut body = vec![0u8; length];
    if length > 0 {
        stream.read_exact(&mut body).await.unwrap();
    }
    String::from_utf8_lossy(&body).into_owned()
}

fn sse_chunk(delta: &str) -> String {
    let payload = json!({
        "id": "chatcmpl-dive2",
        "object": "chat.completion.chunk",
        "choices": [{
            "index": 0,
            "delta": { "content": delta },
            "finish_reason": null
        }]
    });
    format!("data: {}\n\n", payload)
}

#[tokio::test(flavor = "multi_thread")]
async fn streams_jsonl_actions_once_reuses_readiness_cache_and_records_metrics() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let request_count = Arc::new(AtomicUsize::new(0));
    let req_counter_srv = Arc::clone(&request_count);

    // Mock OpenAI SSE server serving 2 consecutive turns:
    // Turn 1: streams strict JSONL `list_apps` (seq 1) -> waits 80ms -> streams `done` (seq 2).
    // Turn 2: verifies ReadinessCache was already warm (no preflight probe!) and completes cleanly.
    let server = tokio::spawn(async move {
        for turn in 0..2 {
            let (sock, _) = listener.accept().await.unwrap();
            let mut reader = BufReader::new(sock);
            let _body = read_http_request(&mut reader).await;
            req_counter_srv.fetch_add(1, Ordering::SeqCst);

            let mut sock = reader.into_inner();
            let headers = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nCache-Control: no-cache\r\nConnection: close\r\n\r\n";
            sock.write_all(headers.as_bytes()).await.unwrap();

            if turn == 0 {
                // Chunk 1: thought + seq 1 (`list_apps` — read-only, safe for early streaming dispatch!)
                let c1 = sse_chunk(
                    "{\"thought\":\"Checking installed calculator apps\"}\n{\"seq\":1,\"op\":\"list_apps\",\"args\":{\"query\":\"calc\"}}\n",
                );
                sock.write_all(c1.as_bytes()).await.unwrap();
                sock.flush().await.unwrap();

                // Brief gap simulating remaining LLM generation while seq 1 runs concurrently!
                tokio::time::sleep(Duration::from_millis(80)).await;

                // Chunk 2: seq 2 (`done`)
                let c2 = sse_chunk(
                    "{\"seq\":2,\"op\":\"done\",\"args\":{\"summary\":\"Listed installed calculator apps.\"}}\n",
                );
                sock.write_all(c2.as_bytes()).await.unwrap();
            } else {
                let c = sse_chunk("{\"done\":\"Second turn completed from warm readiness cache.\"}");
                sock.write_all(c.as_bytes()).await.unwrap();
            }
            sock.write_all(b"data: [DONE]\n\n").await.unwrap();
            sock.flush().await.unwrap();
        }
    });

    let hub = SteeringHub::new();
    let traces = TraceStore::new();
    let providers = ProviderEngine::new();
    let harness = AgentHarness::new(
        providers.clone(),
        ToolExecutor::new(shared_uia(), None, AppCatalog::new_indexed()),
        traces.clone(),
        hub.clone(),
    );

    let mut cfg = AppConfig::default();
    cfg.provider = ProviderKind::OpenAiByok;
    cfg.model = "dive2-loopback-test".into();
    cfg.reasoning_effort = ReasoningEffort::Low;
    cfg.byok.openai_base_url = format!("http://{addr}");
    cfg.byok.openai_api_key = "test-key".into();
    cfg.animate_cursor = false;
    cfg.streaming_execution = true;
    cfg.network_health_monitoring = false;

    // Turn 1: streams `list_apps` before HTTP response finishes and NEVER replays seq 1!
    let out1 = harness
        .run_task("List installed calculator apps", cfg.clone(), None)
        .await
        .unwrap();
    assert!(out1.success, "Turn 1 failed: {}", out1.summary);
    assert!(
        out1.summary.contains("Listed installed calculator apps"),
        "unexpected Turn 1 summary: {}",
        out1.summary
    );

    let run1 = traces.get_run(&out1.run_id).unwrap();
    let streamed_count = run1
        .events
        .iter()
        .filter(|e| e.kind == TraceEventKind::StreamAction && e.tool_name.as_deref() == Some("list_apps"))
        .count();
    let replayed_count = run1
        .events
        .iter()
        .filter(|e| e.kind == TraceEventKind::ToolCall && e.tool_name.as_deref() == Some("list_apps"))
        .count();
    assert_eq!(streamed_count, 1, "expected seq 1 to dispatch once during streaming");
    assert_eq!(replayed_count, 0, "seq 1 must NEVER replay after full response arrives");
    assert_eq!(run1.metrics.streamed_actions, 1);
    assert!(run1.metrics.first_output_ms.is_some());
    assert!(run1.metrics.first_valid_command_ms.is_some());
    assert!(run1.metrics.first_dispatch_ms.is_some());
    assert!(run1.metrics.first_effect_ms.is_some());
    assert_eq!(run1.metrics.verification_state, VerificationState::Verified);

    // ReadinessCache must now hold a warm entry for this exact scope!
    let account = cfg.account_id(&cfg.provider);
    let scoped = providers.for_account(account);
    assert!(
        scoped.is_ready_cached(
            &cfg.provider,
            cfg.api(),
            &cfg.model,
            cfg.reasoning_effort,
            Duration::from_secs(60),
        ),
        "Turn 1 completion must populate scoped ReadinessCache"
    );

    // Turn 2: consecutive command hits cached readiness (total HTTP requests across 2 turns == 2, not 3+!)
    let out2 = harness
        .run_task("Summarize what you just checked", cfg.clone(), None)
        .await
        .unwrap();
    assert!(out2.success, "Turn 2 failed: {}", out2.summary);
    assert_eq!(
        request_count.load(Ordering::SeqCst),
        2,
        "ReadinessCache reuse must avoid redundant preflight HTTP requests"
    );

    // Changing model must miss ReadinessCache immediately
    assert!(!scoped.is_ready_cached(
        &cfg.provider,
        cfg.api(),
        "different-model-v2",
        cfg.reasoning_effort,
        Duration::from_secs(60),
    ));

    server.await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn unreachable_endpoint_blocks_local_launch_with_clear_network_diagnosis() {
    let hub = SteeringHub::new();
    let traces = TraceStore::new();
    let harness = AgentHarness::new(
        ProviderEngine::new(),
        ToolExecutor::new(shared_uia(), None, AppCatalog::new_indexed()),
        traces.clone(),
        hub,
    );

    let mut cfg = AppConfig::default();
    cfg.provider = ProviderKind::OpenAiByok;
    cfg.model = "offline-test".into();
    cfg.byok.openai_base_url = "http://127.0.0.1:1/v1".into();
    cfg.byok.openai_api_key = "test-key".into();
    cfg.animate_cursor = false;
    cfg.network_health_monitoring = false;

    let out = harness
        .run_task("Open Calculator", cfg, None)
        .await
        .unwrap();
    assert!(!out.success, "unreachable provider must not report success");
    let run = traces.get_run(&out.run_id).unwrap();
    assert!(
        run.events
            .iter()
            .all(|e| !matches!(e.kind, TraceEventKind::ToolCall | TraceEventKind::StreamAction)),
        "zero desktop actions may dispatch when readiness fails"
    );
    assert!(
        out.summary.contains("Network") || out.summary.contains("connect") || out.summary.contains("unreachable"),
        "expected network diagnosis, got: {}",
        out.summary
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn warm_mini_actions_execute_locally_with_zero_model_calls_and_fast_latency() {
    let hub = SteeringHub::new();
    let traces = TraceStore::new();
    let providers = ProviderEngine::new();
    let harness = AgentHarness::new(
        providers.clone(),
        ToolExecutor::new(shared_uia(), None, AppCatalog::new_indexed()),
        traces.clone(),
        hub,
    );

    let mut cfg = AppConfig::default();
    cfg.provider = ProviderKind::OpenAiByok;
    cfg.model = "dive2-mini-bench".into();
    cfg.reasoning_effort = ReasoningEffort::Low;
    cfg.byok.openai_base_url = "http://127.0.0.1:1/v1".into();
    cfg.byok.openai_api_key = "test-key".into();
    cfg.animate_cursor = false;
    cfg.network_health_monitoring = false;

    // Seed warm ReadinessCache (simulating an active GUI session where readiness is already verified)
    let account = cfg.account_id(&cfg.provider);
    providers.for_account(account).mark_ready(
        &cfg.provider,
        cfg.api(),
        &cfg.model,
        cfg.reasoning_effort,
        42,
    );

    // Measure real local mini-action latency on Windows (scroll down/up, press escape)
    for (cmd, expected_tool) in [
        ("Scroll down", "scroll"),
        ("Scroll up", "scroll"),
        ("Press escape", "hotkey"),
    ] {
        let out = harness.run_task(cmd, cfg.clone(), None).await.unwrap();
        assert!(out.success, "mini-action '{}' failed: {}", cmd, out.summary);
        let run = traces.get_run(&out.run_id).unwrap();
        assert_eq!(run.metrics.model_calls, 0, "mini-action '{}' must use 0 model calls", cmd);
        assert_eq!(run.metrics.local_actions, 1);
        assert!(
            run.events
                .iter()
                .any(|e| e.kind == TraceEventKind::ToolCall && e.tool_name.as_deref() == Some(expected_tool)),
            "expected local tool '{}' for '{}'",
            expected_tool,
            cmd
        );
        eprintln!(
            "[MINI-ACTION BENCH] \"{}\" -> {} in {} ms (exec={} ms, model_calls={})",
            cmd,
            expected_tool,
            out.total_ms,
            run.metrics.execution_ms.unwrap_or(0),
            run.metrics.model_calls
        );
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn mid_way_stop_redirect_and_tool_interruption_complete_in_milliseconds() {
    use zdive_core::SteerEvent;
    use std::time::Instant;

    // ── 1. Mid-turn Stop while provider HTTP stream is stalled ──────────────────────────
    let listener1 = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr1 = listener1.local_addr().unwrap();
    let stream_started1 = Arc::new(tokio::sync::Notify::new());
    let stream_started1_srv = Arc::clone(&stream_started1);
    let srv1 = tokio::spawn(async move {
        if let Ok((sock, _)) = listener1.accept().await {
            let mut reader = BufReader::new(sock);
            let _ = read_http_request(&mut reader).await;
            let mut sock = reader.into_inner();
            let headers = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n";
            let _ = sock.write_all(headers.as_bytes()).await;
            let _ = sock.write_all(sse_chunk("{\"thought\":\"working").as_bytes()).await;
            let _ = sock.flush().await;
            stream_started1_srv.notify_one();
            tokio::time::sleep(Duration::from_secs(10)).await;
        }
    });

    let hub1 = SteeringHub::new();
    let traces1 = TraceStore::new();
    let providers1 = ProviderEngine::new();
    let harness1 = AgentHarness::new(
        providers1.clone(),
        ToolExecutor::new(shared_uia(), None, AppCatalog::new_indexed()),
        traces1.clone(),
        hub1.clone(),
    );
    let mut cfg1 = AppConfig::default();
    cfg1.provider = ProviderKind::OpenAiByok;
    cfg1.model = "dive2-interrupt-bench".into();
    cfg1.byok.openai_base_url = format!("http://{addr1}");
    cfg1.byok.openai_api_key = "test-key".into();
    cfg1.animate_cursor = false;
    cfg1.network_health_monitoring = false;
    providers1.for_account(cfg1.account_id(&cfg1.provider)).mark_ready(
        &cfg1.provider,
        cfg1.api(),
        &cfg1.model,
        cfg1.reasoning_effort,
        15,
    );

    let stop_sent_at = Arc::new(parking_lot::Mutex::new(None::<Instant>));
    let stop_slot = Arc::clone(&stop_sent_at);
    let hub1_cancel = hub1.clone();
    tokio::spawn(async move {
        stream_started1.notified().await;
        tokio::time::sleep(Duration::from_millis(30)).await;
        *stop_slot.lock() = Some(Instant::now());
        hub1_cancel.request_cancel();
    });
    let out1 = harness1
        .run_task("Analyze the entire screen carefully", cfg1, None)
        .await
        .unwrap();
    let stop_total_ms = stop_sent_at.lock().unwrap().elapsed().as_millis() as u64;
    let run1 = traces1.get_run(&out1.run_id).unwrap();
    let ack_ms = run1.metrics.cancel_ack_ms.unwrap_or(9999);
    eprintln!(
        "[INTERRUPT BENCH 1] Mid-turn Stop: cancel_ack={} ms | full_exit={} ms",
        ack_ms, stop_total_ms
    );
    assert!(!out1.success && out1.summary.contains("Cancelled"));
    assert!(ack_ms < 50, "cancel_ack_ms was {} ms (expected <50ms)", ack_ms);
    assert!(stop_total_ms < 180, "mid-turn Stop exit took {} ms (expected <180ms)", stop_total_ms);
    srv1.abort();

    // ── 2. Mid-turn voice redirect to instant local mini-action ("Actually scratch that, scroll down")
    let listener2 = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr2 = listener2.local_addr().unwrap();
    let stream_started2 = Arc::new(tokio::sync::Notify::new());
    let stream_started2_srv = Arc::clone(&stream_started2);
    let srv2 = tokio::spawn(async move {
        if let Ok((sock, _)) = listener2.accept().await {
            let mut reader = BufReader::new(sock);
            let _ = read_http_request(&mut reader).await;
            let mut sock = reader.into_inner();
            let headers = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n";
            let _ = sock.write_all(headers.as_bytes()).await;
            let _ = sock.write_all(sse_chunk("{\"thought\":\"thinking slowly").as_bytes()).await;
            let _ = sock.flush().await;
            stream_started2_srv.notify_one();
            tokio::time::sleep(Duration::from_secs(10)).await;
        }
    });

    let hub2 = SteeringHub::new();
    let traces2 = TraceStore::new();
    let providers2 = ProviderEngine::new();
    let harness2 = AgentHarness::new(
        providers2.clone(),
        ToolExecutor::new(shared_uia(), None, AppCatalog::new_indexed()),
        traces2.clone(),
        hub2.clone(),
    );
    let mut cfg2 = AppConfig::default();
    cfg2.provider = ProviderKind::OpenAiByok;
    cfg2.model = "dive2-interrupt-bench".into();
    cfg2.byok.openai_base_url = format!("http://{addr2}");
    cfg2.byok.openai_api_key = "test-key".into();
    cfg2.animate_cursor = false;
    cfg2.network_health_monitoring = false;
    providers2.for_account(cfg2.account_id(&cfg2.provider)).mark_ready(
        &cfg2.provider,
        cfg2.api(),
        &cfg2.model,
        cfg2.reasoning_effort,
        15,
    );

    let redir_sent_at = Arc::new(parking_lot::Mutex::new(None::<Instant>));
    let redir_slot = Arc::clone(&redir_sent_at);
    let hub2_steer = hub2.clone();
    tokio::spawn(async move {
        stream_started2.notified().await;
        tokio::time::sleep(Duration::from_millis(30)).await;
        *redir_slot.lock() = Some(Instant::now());
        hub2_steer.send(
            SteerEvent::voice_final("Actually scratch that, scroll down", 5)
                .in_session(77)
                .in_utterance(2),
        );
    });
    let mut rx2 = hub2.subscribe();
    let init2 = SteerEvent::voice_final("Analyze the entire screen carefully", 5)
        .in_session(77)
        .in_utterance(1);
    let out2 = harness2
        .run_with_events(init2, cfg2, None, None, &mut rx2)
        .await
        .unwrap();
    let redir_ms = redir_sent_at.lock().unwrap().elapsed().as_millis() as u64;
    let run2 = traces2.get_run(&out2.run_id).unwrap();
    eprintln!(
        "[INTERRUPT BENCH 2] Mid-turn redirect -> local scroll: {} ms (local_actions={}, model_calls={})",
        redir_ms, run2.metrics.local_actions, run2.metrics.model_calls
    );
    assert!(out2.success, "mid-turn redirect failed: {}", out2.summary);
    assert_eq!(run2.metrics.local_actions, 1);
    assert!(
        run2.events
            .iter()
            .any(|e| e.kind == TraceEventKind::ToolCall && e.tool_name.as_deref() == Some("scroll")),
        "expected redirected local scroll action"
    );
    assert!(redir_ms < 250, "mid-turn redirect took {} ms (expected <250ms)", redir_ms);
    srv2.abort();

    // ── 3. Mid-tool interruption during a 10-second `wait` -> instant local `hotkey(Escape)`
    let listener3 = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr3 = listener3.local_addr().unwrap();
    let srv3 = tokio::spawn(async move {
        if let Ok((sock, _)) = listener3.accept().await {
            let mut reader = BufReader::new(sock);
            let _ = read_http_request(&mut reader).await;
            let mut sock = reader.into_inner();
            let body = json!({
                "choices": [{
                    "message": {
                        "content": "{\"tool\":\"wait\",\"args\":{\"ms\":10000}}"
                    }
                }]
            })
            .to_string();
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nContent-Type: application/json\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            let _ = sock.write_all(resp.as_bytes()).await;
            let _ = sock.flush().await;
        }
    });

    let hub3 = SteeringHub::new();
    let traces3 = TraceStore::new();
    let mut trace_rx3 = traces3.subscribe();
    let providers3 = ProviderEngine::new();
    let harness3 = AgentHarness::new(
        providers3.clone(),
        ToolExecutor::new(shared_uia(), None, AppCatalog::new_indexed()),
        traces3.clone(),
        hub3.clone(),
    );
    let mut cfg3 = AppConfig::default();
    cfg3.provider = ProviderKind::OpenAiByok;
    cfg3.model = "dive2-interrupt-bench".into();
    cfg3.byok.openai_base_url = format!("http://{addr3}");
    cfg3.byok.openai_api_key = "test-key".into();
    cfg3.animate_cursor = false;
    cfg3.network_health_monitoring = false;
    providers3.for_account(cfg3.account_id(&cfg3.provider)).mark_ready(
        &cfg3.provider,
        cfg3.api(),
        &cfg3.model,
        cfg3.reasoning_effort,
        15,
    );

    let tool_int_at = Arc::new(parking_lot::Mutex::new(None::<Instant>));
    let tool_slot = Arc::clone(&tool_int_at);
    let hub3_steer = hub3.clone();
    tokio::spawn(async move {
        while let Ok((_, ev)) = trace_rx3.recv().await {
            if ev.title == "Tool: wait" {
                tokio::time::sleep(Duration::from_millis(60)).await;
                *tool_slot.lock() = Some(Instant::now());
                hub3_steer.send(
                    SteerEvent::voice_final("Actually scratch that, press escape", 5)
                        .in_session(88)
                        .in_utterance(2),
                );
                break;
            }
        }
    });
    let mut rx3 = hub3.subscribe();
    let init3 = SteerEvent::voice_final("Wait for something slow", 4)
        .in_session(88)
        .in_utterance(1);
    let out3 = harness3
        .run_with_events(init3, cfg3, None, None, &mut rx3)
        .await
        .unwrap();
    let tool_int_ms = tool_int_at.lock().unwrap().elapsed().as_millis() as u64;
    let run3 = traces3.get_run(&out3.run_id).unwrap();
    eprintln!(
        "[INTERRUPT BENCH 3] Mid-wait(10s) interrupt -> local Escape: {} ms (local_actions={})",
        tool_int_ms, run3.metrics.local_actions
    );
    assert!(out3.success, "mid-tool interrupt failed: {}", out3.summary);
    assert!(
        run3.events
            .iter()
            .any(|e| e.kind == TraceEventKind::ToolCall && e.tool_name.as_deref() == Some("hotkey")),
        "expected redirected local hotkey action"
    );
    assert!(tool_int_ms < 250, "mid-tool interrupt took {} ms (expected <250ms)", tool_int_ms);
    srv3.abort();
}

#[tokio::test(flavor = "multi_thread")]
async fn offline_first_turn_retries_and_recovers_without_desktop_actions() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let monitor = zdive_core::NetworkMonitor::with_endpoints(vec![]);
    let providers = ProviderEngine::new().with_network_monitor(monitor);
    let hub = SteeringHub::new();
    let traces = TraceStore::new();
    let harness = AgentHarness::new(
        providers,
        ToolExecutor::new(shared_uia(), None, AppCatalog::new_indexed()),
        traces.clone(),
        hub,
    );
    let mut cfg = AppConfig::default();
    cfg.provider = ProviderKind::OpenAiByok;
    cfg.model = "recovery-test".into();
    cfg.byok.openai_base_url = format!("http://{addr}");
    cfg.byok.openai_api_key = "test-key".into();
    cfg.network_health_monitoring = true;
    let server = tokio::spawn(async move {
        for attempt in 0..2 {
            let (sock, _) = listener.accept().await.unwrap();
            let mut reader = BufReader::new(sock);
            read_http_request(&mut reader).await;
            let mut sock = reader.into_inner();
            if attempt == 0 {
                sock.write_all(b"HTTP/1.1 503 Unavailable\r\nConnection: close\r\n\r\nnetwork is unreachable").await.unwrap();
            } else {
                let chunk = sse_chunk(r#"{"done":"Connection recovered."}"#);
                let reply = format!("HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n{chunk}data: [DONE]\n\n");
                sock.write_all(reply.as_bytes()).await.unwrap();
            }
        }
    });
    let out = tokio::time::timeout(Duration::from_secs(15),
        harness.run_task("Explain what a keyboard is", cfg, None)).await.unwrap().unwrap();
    assert!(out.success, "{}", out.summary);
    server.await.unwrap();
    let run = traces.get_run(&out.run_id).unwrap();
    assert_eq!(run.events.iter().filter(|e| e.title == "Offline retry").count(), 1);
    assert!(!run.events.iter().any(|e| e.kind == TraceEventKind::ToolCall));
    assert!(harness.status().offline_retry.is_none());
}
