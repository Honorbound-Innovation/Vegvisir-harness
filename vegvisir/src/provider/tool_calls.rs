use super::*;

pub(super) fn compact_model_observation_for_openai_tool_loop(
    model: &ModelInfo,
    wire_messages: &[Value],
    payload_tools: &[Value],
    tool_call_id: Value,
    name: &str,
    observation: &str,
    stream: bool,
) -> anyhow::Result<String> {
    let target_tokens = context_repair_target_tokens(model);
    let mut max_bytes = TOOL_OBSERVATION_MODEL_MAX_BYTES
        .min(observation.len())
        .max(1024);
    let mut compacted = compact_tool_observation(observation, max_bytes);

    for _ in 0..8 {
        let mut probe_messages = wire_messages.to_vec();
        probe_messages.push(json!({
            "role": "tool",
            "tool_call_id": tool_call_id,
            "name": name,
            "content": compacted,
        }));
        let mut payload = json!({
            "model": model.name,
            "messages": probe_messages,
            "stream": stream,
            "tools": payload_tools,
            "tool_choice": "auto",
            "parallel_tool_calls": true,
        });
        apply_chat_reasoning_settings(&mut payload, model);
        let decision = provider_payload_budget_decision(model, &payload)?;
        if decision.action != ContextBudgetAction::Block
            && (target_tokens == 0
                || count_text_tokens(&model.name, &serde_json::to_string(&payload)?) as usize
                    <= target_tokens)
        {
            return Ok(compacted);
        }
        if max_bytes <= 1024 {
            break;
        }
        max_bytes = (max_bytes / 2).max(1024);
        compacted = compact_tool_observation(observation, max_bytes);
    }

    let final_budget = 1024.min(observation.len()).max(256);
    let compacted = compact_tool_observation(observation, final_budget);
    let mut probe_messages = wire_messages.to_vec();
    probe_messages.push(json!({
        "role": "tool",
        "tool_call_id": tool_call_id,
        "name": name,
        "content": compacted,
    }));
    let mut payload = json!({
        "model": model.name,
        "messages": probe_messages,
        "stream": stream,
        "tools": payload_tools,
        "tool_choice": "auto",
        "parallel_tool_calls": true,
    });
    apply_chat_reasoning_settings(&mut payload, model);
    enforce_openai_payload_budget(model, &payload)?;
    Ok(compacted)
}

pub(super) fn truncate_model_observation(value: &str) -> String {
    compact_tool_observation(value, TOOL_OBSERVATION_MODEL_MAX_BYTES)
}

pub(super) fn approval_required_tool_output(content: &str) -> bool {
    let first_line = content
        .lines()
        .find(|line| !line.trim().is_empty())
        .unwrap_or(content)
        .trim_start();
    let lower = first_line.to_ascii_lowercase();
    lower.starts_with("approvalrequired:")
        || lower.starts_with("risky tool requires human approval:")
        || lower.starts_with("risky tool requires permission:")
        || lower.starts_with("command network access requires human approval:")
        || (lower.contains("approval_id=")
            && (lower.contains("requires human approval")
                || lower.contains("requires permission")
                || lower.contains("tool approval")))
}

fn execute_tool_or_stop_for_approval(
    name: &str,
    args: Map<String, Value>,
    execute_tool: &mut dyn FnMut(&str, Map<String, Value>) -> String,
) -> anyhow::Result<String> {
    let output = execute_tool(name, args);
    if approval_required_tool_output(&output) {
        anyhow::bail!(output);
    }
    Ok(output)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum ToolBatchDecision {
    Execute,
    Defer,
}

fn read_only_same_round_tool(name: &str) -> bool {
    matches!(
        name,
        "list_files"
            | "read_file"
            | "cms_prepare_context"
            | "cms_prepare_model_request"
            | "cms_recall"
            | "cms_recent"
            | "cms_search_chatgpt_archive"
            | "eternium_prepare_context"
            | "msp_client_check_compatibility"
            | "msp_client_info"
            | "msp_client_load"
            | "msp_client_manifest"
            | "msp_client_search"
            | "msp_client_verify_trust"
            | "skiller_eval"
            | "skiller_load"
            | "skiller_readiness"
            | "skiller_route"
            | "skiller_suspicious_commands"
            | "skiller_validate"
            | "subagents_list"
            | "subagents_show"
    )
}

pub(super) fn same_round_tool_batch_decision(index: usize, name: &str) -> ToolBatchDecision {
    if index == 0 || read_only_same_round_tool(name) {
        ToolBatchDecision::Execute
    } else {
        ToolBatchDecision::Defer
    }
}

pub(super) fn execute_tool_call_for_model(
    name: &str,
    args: Map<String, Value>,
    index: usize,
    execute_tool: &mut dyn FnMut(&str, Map<String, Value>) -> String,
    observations: &mut Vec<(String, String)>,
    compact: impl FnOnce(&str) -> anyhow::Result<String>,
) -> anyhow::Result<String> {
    match same_round_tool_batch_decision(index, name) {
        ToolBatchDecision::Execute => {
            let output = execute_tool_or_stop_for_approval(name, args, execute_tool)?;
            let result = completed_tool_observation(name, &output);
            let result = compact(&result)?;
            observations.push((name.to_string(), result.clone()));
            Ok(result)
        }
        ToolBatchDecision::Defer => Ok(deferred_tool_observation(name)),
    }
}

pub(super) fn completed_tool_observation(name: &str, content: &str) -> String {
    let trimmed = content.trim_end();
    let status = if trimmed
        .lines()
        .next()
        .map(|line| {
            let lower = line.trim_start().to_ascii_lowercase();
            lower.starts_with("toolerror:")
                || lower.starts_with("approvalrequired:")
                || lower.starts_with("permissiondenied:")
                || lower.starts_with("invalidtoolarguments:")
                || lower.starts_with("unknowntool:")
                || lower.starts_with("testsfailed:")
        })
        .unwrap_or(false)
    {
        "failed"
    } else {
        "completed"
    };
    format!(
        "[Vegvisir tool completed]\nname: {name}\nstatus: {status}\n\n{}",
        trimmed
    )
}

fn deferred_tool_observation(name: &str) -> String {
    format!(
        "[Vegvisir tool deferred]\nname: {name}\nstatus: deferred\nreason: Vegvisir only executes same-round sibling calls for tools classified as read-only. Risky, unknown, or side-effecting sibling calls are deferred until the model can review prior completed observations."
    )
}

fn compact_tool_observation(value: &str, max_bytes: usize) -> String {
    if value.len() <= max_bytes {
        return value.to_string();
    }
    let head_bytes = max_bytes.saturating_mul(2) / 3;
    let tail_bytes = max_bytes.saturating_sub(head_bytes).saturating_sub(256);
    let head = truncate_utf8(value, head_bytes);
    let tail_start = value.len().saturating_sub(tail_bytes);
    let mut tail_start = tail_start;
    while tail_start < value.len() && !value.is_char_boundary(tail_start) {
        tail_start += 1;
    }
    let tail = &value[tail_start..];
    format!(
        "{head}\n[tool observation compacted: omitted {} bytes from middle; showing head and tail; original {} bytes, budget {} bytes]\n{tail}",
        value.len().saturating_sub(head.len() + tail.len()),
        value.len(),
        max_bytes
    )
}

pub(super) fn tool_round_limit_result(
    observations: &[(String, String)],
    max_tool_rounds: usize,
) -> anyhow::Result<String> {
    let summary = if observations.is_empty() {
        format!(
            "No completed tool observation was recorded before the {max_tool_rounds}-round limit."
        )
    } else {
        observations
            .iter()
            .rev()
            .take(3)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .map(|(name, content)| format!("[{name}]\n{content}"))
            .collect::<Vec<_>>()
            .join("\n\n")
    };
    Ok(format!(
        "Tool-call round limit reached before the model produced a final answer. Latest tool observations:\n\n{summary}\n\nRecovery guidance: do not repeat the same failed tool call unless the previous observation shows a clear corrected input. Summarize the failure, switch strategy, or ask the user only if blocked."
    ))
}

pub(super) fn parse_tool_arguments(value: Option<&Value>) -> Map<String, Value> {
    match value {
        Some(Value::String(raw)) => parse_tool_arguments_str(raw),
        Some(Value::Object(object)) => object.clone(),
        _ => Map::new(),
    }
}

fn parse_tool_arguments_str(raw: &str) -> Map<String, Value> {
    let raw = raw.trim();
    if raw.is_empty() {
        return Map::new();
    }
    if let Ok(args) = serde_json::from_str::<Map<String, Value>>(raw) {
        return args;
    }
    let unwrapped = raw
        .strip_prefix("```json")
        .or_else(|| raw.strip_prefix("```"))
        .and_then(|text| text.strip_suffix("```"))
        .map(str::trim);
    if let Some(unwrapped) = unwrapped
        && let Ok(args) = serde_json::from_str::<Map<String, Value>>(unwrapped)
    {
        return args;
    }
    if let Some(start) = raw.find('{')
        && let Some(end) = raw.rfind('}')
        && start < end
        && let Ok(args) = serde_json::from_str::<Map<String, Value>>(&raw[start..=end])
    {
        return args;
    }
    Map::new()
}
