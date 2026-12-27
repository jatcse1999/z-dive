use anyhow::{anyhow, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PlannedStep {
    pub tool: String,
    #[serde(default)]
    pub args: Value,
}

#[derive(Debug, Clone)]
pub enum AgentDecision {
    Steps {
        thought: Option<String>,
        steps: Vec<PlannedStep>,
    },
    Done {
        thought: Option<String>,
        summary: String,
    },
}

/// Robustly extracts a JSON decision object from raw model output (handles fences, prose, and trailing braces).
pub fn extract_decision(raw: &str) -> Result<AgentDecision> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(anyhow!("empty model response"));
    }

    // 1. Direct JSON parse (unfenced)
    let unfenced = strip_outer_fence(trimmed);
    if let Ok(val) = serde_json::from_str::<Value>(unfenced) {
        if let Some(dec) = parse_decision_value(&val) {
            return Ok(dec);
        }
    }

    // 1b. Strict Dive 2 JSONL multi-record stream (one JSON object per line with `op`/`tool`/`done`/`thought`)
    if unfenced.contains('\n') {
        if let Some(dec) = parse_jsonl_decision(unfenced) {
            return Ok(dec);
        }
    }

    // 2. Scan fenced code blocks from the end
    let mut fence_candidates = Vec::new();
    let mut rest = trimmed;
    while let Some(start) = rest.find("```") {
        let after = &rest[start + 3..];
        let body_start = after.find('\n').map(|i| i + 1).unwrap_or(0);
        let body = &after[body_start..];
        if let Some(end) = body.find("```") {
            fence_candidates.push(body[..end].trim());
            rest = &body[end + 3..];
        } else {
            break;
        }
    }
    for cand in fence_candidates.into_iter().rev() {
        if let Ok(val) = serde_json::from_str::<Value>(cand) {
            if let Some(dec) = parse_decision_value(&val) {
                return Ok(dec);
            }
        }
    }

    // 3. Balanced brace scan from the end (handles prose before/after JSON).
    // Skip placeholder `{"done":"..."}` stubs when scanning mixed prose+JSON so a real
    // `{"steps":[...]}` or `{"tool":"..."}` earlier in the output isn't shadowed!
    let mut fallback_placeholder: Option<AgentDecision> = None;
    let bytes = trimmed.as_bytes();
    let mut depth = 0i32;
    let mut in_string = false;
    let mut end_idx: Option<usize> = None;

    for i in (0..bytes.len()).rev() {
        let b = bytes[i];
        if b == b'"' {
            // Count preceding backslashes
            let mut bs = 0usize;
            let mut k = i;
            while k > 0 && bytes[k - 1] == b'\\' {
                bs += 1;
                k -= 1;
            }
            if bs % 2 == 0 {
                in_string = !in_string;
            }
            continue;
        }
        if in_string {
            continue;
        }
        if b == b'}' {
            if depth == 0 {
                end_idx = Some(i);
            }
            depth += 1;
        } else if b == b'{' {
            depth -= 1;
            if depth == 0 {
                if let Some(end) = end_idx {
                    let slice = &trimmed[i..=end];
                    if let Ok(val) = serde_json::from_str::<Value>(slice) {
                        if let Some(dec) = parse_decision_value(&val) {
                            if is_placeholder_decision(&dec) {
                                fallback_placeholder.get_or_insert(dec);
                            } else {
                                return Ok(dec);
                            }
                        }
                    }
                    end_idx = None;
                }
            }
        }
    }

    // 4. Forward balanced-brace scan (recovers valid JSON when a model emits stray trailing `]}` or `}`!)
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'{' {
            let mut fdepth = 0i32;
            let mut fstr = false;
            let mut fesc = false;
            for j in i..bytes.len() {
                let b = bytes[j];
                if fesc {
                    fesc = false;
                    continue;
                }
                if fstr {
                    if b == b'\\' {
                        fesc = true;
                    } else if b == b'"' {
                        fstr = false;
                    }
                    continue;
                }
                match b {
                    b'"' => fstr = true,
                    b'{' => fdepth += 1,
                    b'}' => {
                        fdepth -= 1;
                        if fdepth == 0 {
                            let slice = &trimmed[i..=j];
                            if let Ok(val) = serde_json::from_str::<Value>(slice) {
                                if let Some(dec) = parse_decision_value(&val) {
                                    if is_placeholder_decision(&dec) {
                                        fallback_placeholder.get_or_insert(dec);
                                    } else {
                                        return Ok(dec);
                                    }
                                }
                            }
                            break;
                        }
                    }
                    _ => {}
                }
            }
        }
        i += 1;
    }

    if let Some(ph) = fallback_placeholder {
        return Ok(ph);
    }

    Err(anyhow!(
        "could not parse JSON decision from model output: {}",
        &trimmed.chars().take(240).collect::<String>()
    ))
}

fn is_placeholder_decision(dec: &AgentDecision) -> bool {
    matches!(dec, AgentDecision::Done { summary, .. } if matches!(summary.trim(), "" | "." | ".." | "..." | "…" | "<verified summary>"))
}

fn strip_outer_fence(s: &str) -> &str {
    let t = s.trim();
    if let Some(after) = t.strip_prefix("```") {
        let after = after
            .strip_prefix("json")
            .or_else(|| after.strip_prefix("JSON"))
            .unwrap_or(after);
        let after = after.trim_start_matches(['\r', '\n', ' ']);
        if let Some(inner) = after.strip_suffix("```") {
            return inner.trim();
        }
    }
    t
}

fn parse_decision_value(val: &Value) -> Option<AgentDecision> {
    let obj = val.as_object()?;
    let thought = obj
        .get("thought")
        .or_else(|| obj.get("plan"))
        .and_then(|v| v.as_str())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    // Batch multi-action steps: {"steps": [{"tool": "...", "args": {...}}, ...]}
    if let Some(arr) = obj.get("steps").or_else(|| obj.get("actions")).and_then(|v| v.as_array()) {
        let mut steps = Vec::new();
        for item in arr {
            if let Some(sobj) = item.as_object() {
                if let Some(tool) = sobj.get("tool").and_then(|v| v.as_str()) {
                    let args = sobj
                        .get("args")
                        .cloned()
                        .unwrap_or_else(|| Value::Object(Default::default()));
                    steps.push(PlannedStep {
                        tool: tool.trim().to_string(),
                        args,
                    });
                }
            }
        }
        if !steps.is_empty() {
            if steps.len() == 1 && steps[0].tool == "done" {
                let summary = steps[0]
                    .args
                    .get("summary")
                    .or_else(|| steps[0].args.get("text"))
                    .and_then(|v| v.as_str())
                    .unwrap_or("Done")
                    .to_string();
                return Some(AgentDecision::Done { thought, summary });
            }
            return Some(AgentDecision::Steps { thought, steps });
        }
    }

    // Single tool call: {"tool": "...", "args": {...}} or Dive 2 {"seq": 1, "op": "...", "args": {...}}
    if let Some(tool) = obj
        .get("tool")
        .or_else(|| obj.get("op"))
        .and_then(|v| v.as_str())
    {
        let tool = tool.trim();
        if tool == "done" || tool == "finish" {
            let summary = obj
                .get("args")
                .and_then(|a| a.get("summary").or_else(|| a.get("text")).or_else(|| a.get("message")))
                .or_else(|| obj.get("summary"))
                .or_else(|| obj.get("text"))
                .and_then(|v| v.as_str())
                .unwrap_or("Task completed.")
                .to_string();
            return Some(AgentDecision::Done { thought, summary });
        }
        let args = obj
            .get("args")
            .cloned()
            .unwrap_or_else(|| Value::Object(Default::default()));
        return Some(AgentDecision::Steps {
            thought,
            steps: vec![PlannedStep {
                tool: tool.to_string(),
                args,
            }],
        });
    }

    // Direct completion: {"done": "..."} or {"text": "..."}
    if let Some(summary) = obj
        .get("done")
        .or_else(|| obj.get("text"))
        .or_else(|| obj.get("summary"))
        .and_then(|v| v.as_str())
    {
        return Some(AgentDecision::Done {
            thought,
            summary: summary.trim().to_string(),
        });
    }

    None
}

fn parse_jsonl_decision(raw: &str) -> Option<AgentDecision> {
    let mut thought: Option<String> = None;
    let mut steps: Vec<PlannedStep> = Vec::new();
    let mut saw_any_json_line = false;

    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(val) = serde_json::from_str::<Value>(trimmed) else {
            return None;
        };
        let Some(obj) = val.as_object() else {
            return None;
        };
        saw_any_json_line = true;
        if let Some(th) = obj
            .get("thought")
            .or_else(|| obj.get("plan"))
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            thought = Some(th.to_string());
        }
        if let Some(op) = obj
            .get("op")
            .or_else(|| obj.get("tool"))
            .and_then(|v| v.as_str())
        {
            let tool = op.trim().to_string();
            let args = obj
                .get("args")
                .cloned()
                .unwrap_or_else(|| Value::Object(Default::default()));
            steps.push(PlannedStep { tool, args });
        } else if let Some(done) = obj.get("done").and_then(|v| v.as_str()) {
            steps.push(PlannedStep {
                tool: "done".into(),
                args: serde_json::json!({ "summary": done.trim() }),
            });
        }
    }

    if !saw_any_json_line || steps.is_empty() {
        return None;
    }
    if steps.len() == 1 && steps[0].tool == "done" {
        let summary = steps[0]
            .args
            .get("summary")
            .or_else(|| steps[0].args.get("text"))
            .and_then(|v| v.as_str())
            .unwrap_or("Done")
            .to_string();
        return Some(AgentDecision::Done { thought, summary });
    }
    Some(AgentDecision::Steps { thought, steps })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_single_batch_and_fenced_decisions() {
        let d1 = extract_decision(r#"{"tool":"open_url","args":{"url":"https://youtube.com"}}"#).unwrap();
        match d1 {
            AgentDecision::Steps { steps, .. } => {
                assert_eq!(steps.len(), 1);
                assert_eq!(steps[0].tool, "open_url");
            }
            _ => panic!("expected steps"),
        }

        let d2 = extract_decision(
            "Sure! Here is the next action:\n```json\n{\"thought\":\"open calc\",\"steps\":[{\"tool\":\"open_app\",\"args\":{\"app\":\"calc\"}}]}\n```",
        )
        .unwrap();
        match d2 {
            AgentDecision::Steps { thought, steps } => {
                assert_eq!(thought.as_deref(), Some("open calc"));
                assert_eq!(steps[0].tool, "open_app");
            }
            _ => panic!("expected steps"),
        }

        let d3 = extract_decision(r#"{"tool":"done","args":{"summary":"Computed 42"}}"#).unwrap();
        match d3 {
            AgentDecision::Done { summary, .. } => assert_eq!(summary, "Computed 42"),
            _ => panic!("expected done"),
        }

        // Recovers full batch even when a model appends stray trailing `]}`!
        let d4 = extract_decision(
            r#"{"steps":[{"tool":"click","args":{"name":"Pencil"}},{"tool":"click","args":{"x":1955,"y":376}}]}]}"#,
        )
        .unwrap();
        match d4 {
            AgentDecision::Steps { steps, .. } => assert_eq!(steps.len(), 2),
            _ => panic!("expected steps"),
        }

        // Parses strict Dive 2 multi-line JSONL records cleanly in sequence order
        let d5 = extract_decision(
            "{\"thought\":\"Listing apps\"}\n{\"seq\":1,\"op\":\"list_apps\",\"args\":{\"query\":\"calc\"}}\n{\"seq\":2,\"op\":\"done\",\"args\":{\"summary\":\"Listed\"}}\n",
        )
        .unwrap();
        match d5 {
            AgentDecision::Steps { thought, steps } => {
                assert_eq!(thought.as_deref(), Some("Listing apps"));
                assert_eq!(steps.len(), 2);
                assert_eq!(steps[0].tool, "list_apps");
                assert_eq!(steps[1].tool, "done");
            }
            _ => panic!("expected steps"),
        }
    }
}
