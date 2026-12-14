use super::*;

fn model_reasoning_level(model: &ModelInfo) -> Option<&str> {
    model
        .metadata
        .get("reasoning_level")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
}

fn model_reasoning_effort(model: &ModelInfo) -> Option<&str> {
    model
        .metadata
        .get("reasoning_effort")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .or_else(|| match model_reasoning_level(model) {
            Some("minimal") | Some("low") | Some("medium") | Some("high") | Some("xhigh")
            | Some("max") => model_reasoning_level(model),
            _ => None,
        })
}

pub(super) fn apply_responses_reasoning_settings(payload: &mut Value, model: &ModelInfo) {
    let summary = should_request_reasoning_summary(model);
    let effort = model_reasoning_effort(model);
    if !summary && effort.is_none() {
        return;
    }
    let mut reasoning = Map::new();
    if summary {
        reasoning.insert("summary".to_string(), json!("auto"));
    }
    if let Some(effort) = effort {
        reasoning.insert("effort".to_string(), json!(effort));
    }
    payload["reasoning"] = Value::Object(reasoning);
}

pub(super) fn apply_chat_reasoning_settings(payload: &mut Value, model: &ModelInfo) {
    if let Some(effort) = model_reasoning_effort(model) {
        payload["reasoning_effort"] = json!(effort);
    }
}

pub(super) fn anthropic_thinking_budget_tokens(model: &ModelInfo) -> Option<u64> {
    model
        .metadata
        .get("thinking_budget_tokens")
        .and_then(Value::as_u64)
        .filter(|value| *value > 0)
        .or_else(|| match model_reasoning_level(model) {
            Some("low") => Some(4_096),
            Some("medium") => Some(8_192),
            Some("high") => Some(16_384),
            Some("xhigh") => Some(24_576),
            Some("max") => Some(32_768),
            _ => None,
        })
}

pub(super) fn apply_anthropic_reasoning_settings(payload: &mut Value, model: &ModelInfo) {
    if let Some(budget) = anthropic_thinking_budget_tokens(model) {
        payload["thinking"] = json!({
            "type": "enabled",
            "budget_tokens": budget,
        });
    }
}

fn google_thinking_budget(model: &ModelInfo) -> Option<i64> {
    model
        .metadata
        .get("thinking_budget")
        .and_then(Value::as_i64)
        .or_else(|| match model_reasoning_level(model) {
            Some("minimal") => Some(0),
            Some("low") => Some(1_024),
            Some("medium") => Some(8_192),
            // Gemini exposes a provider-specific token budget rather than
            // OpenAI's named effort values. Keep the strongest portable
            // levels within the currently supported 32K budget ceiling.
            Some("high") | Some("xhigh") | Some("max") => Some(32_768),
            _ => None,
        })
}

pub(super) fn apply_google_reasoning_settings(payload: &mut Value, model: &ModelInfo) {
    if let Some(budget) = google_thinking_budget(model) {
        payload["generationConfig"]["thinkingConfig"]["thinkingBudget"] = json!(budget);
    }
}

pub(super) fn model_with_session_reasoning(model: &ModelInfo, session: &SessionState) -> ModelInfo {
    let mut model = model.clone();
    model.metadata.remove(SESSION_ROUNDS);
    if let Some(limit) = session.tool_round_limit {
        model.metadata.insert(SESSION_ROUNDS.into(), json!(limit));
    }
    if let Some(level) = session
        .current_reasoning_level
        .as_deref()
        .map(str::trim)
        .filter(|level| !level.is_empty())
    {
        model
            .metadata
            .insert("reasoning_level".to_string(), json!(level));
        model.metadata.remove("reasoning_effort");
        model.metadata.remove("thinking_budget_tokens");
        model.metadata.remove("thinking_budget");
    }
    if session.fast_mode && model_supports_fast_mode(&model) {
        apply_fast_mode_to_model(&mut model);
    }
    model
}

fn model_supports_fast_mode(model: &ModelInfo) -> bool {
    model
        .metadata
        .get("fast_capable")
        .and_then(Value::as_bool)
        .unwrap_or(false)
        && matches!(model.provider.as_str(), "openai" | "anthropic")
}

fn apply_fast_mode_to_model(model: &mut ModelInfo) {
    model.metadata.insert("fast_mode".to_string(), json!(true));
    match model.provider.as_str() {
        "openai" => {
            model
                .metadata
                .insert("reasoning_level".to_string(), json!("minimal"));
            model
                .metadata
                .insert("reasoning_effort".to_string(), json!("minimal"));
            model.metadata.remove("thinking_budget_tokens");
            model.metadata.remove("thinking_budget");
        }
        "anthropic" => {
            model.metadata.remove("reasoning_level");
            model.metadata.remove("reasoning_effort");
            model.metadata.remove("thinking_budget_tokens");
            model.metadata.remove("thinking_budget");
        }
        _ => {}
    }
}
