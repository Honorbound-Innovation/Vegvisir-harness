use super::*;

pub(super) fn enforce_provider_payload_budget(
    model: &ModelInfo,
    payload: &Value,
) -> anyhow::Result<ContextBudgetDecision> {
    let serialized = serde_json::to_string(payload)?;
    let bytes = serialized.len();
    if bytes > OPENAI_TOOL_LOOP_MAX_BODY_BYTES {
        anyhow::bail!(
            "Vegvisir blocked an oversized model request before provider send: {bytes} bytes exceeds {OPENAI_TOOL_LOOP_MAX_BODY_BYTES} bytes. This usually means tool observations or context are too large."
        );
    }
    // Text-only requests already have a serialized representation for the byte
    // bound. Only inline images need a second, redacted token accounting pass.
    let estimated_tokens = if serialized.contains("image/") {
        estimated_provider_payload_tokens(model, payload)?
    } else {
        count_text_tokens(&model.name, &serialized) as usize
    };
    let decision = evaluate_payload_token_budget(model, estimated_tokens);
    if decision.action == ContextBudgetAction::Block {
        anyhow::bail!(
            "Vegvisir blocked an oversized model request before provider send: estimated {} input tokens for model {} exceeds the active context budget ({}; {:.1}% used). {}",
            estimated_tokens,
            model.name,
            model
                .context_window
                .map(|limit| limit.to_string())
                .unwrap_or_else(|| "unknown".to_string()),
            decision.percentage,
            decision.warnings.join(" ")
        );
    }
    Ok(decision)
}

pub(super) fn enforce_openai_payload_budget(
    model: &ModelInfo,
    payload: &Value,
) -> anyhow::Result<()> {
    enforce_provider_payload_budget(model, payload).map(|_| ())
}

fn evaluate_payload_token_budget(model: &ModelInfo, used_tokens: usize) -> ContextBudgetDecision {
    let max_tokens = model.context_window.unwrap_or(0) as usize;
    ContextBudgetPolicy::default().evaluate(used_tokens, max_tokens)
}

pub(super) fn estimated_provider_payload_tokens(
    model: &ModelInfo,
    payload: &Value,
) -> anyhow::Result<usize> {
    let mut accounting_payload = payload.clone();
    let image_count = redact_inline_images_for_token_accounting(&mut accounting_payload);
    let serialized = serde_json::to_string(&accounting_payload)?;
    Ok((count_text_tokens(&model.name, &serialized) as usize)
        .saturating_add(image_count.saturating_mul(PROVIDER_IMAGE_INPUT_TOKEN_ESTIMATE)))
}

fn redact_inline_images_for_token_accounting(value: &mut Value) -> usize {
    match value {
        Value::Array(items) => items
            .iter_mut()
            .map(redact_inline_images_for_token_accounting)
            .sum(),
        Value::Object(object) => {
            let mut image_count = 0;

            // OpenAI/Responses-style data URLs.
            if let Some(Value::String(url)) = object.get_mut("image_url")
                && url.starts_with("data:image/")
                && url.contains(";base64,")
            {
                *url = "[inline image omitted from text token accounting]".to_string();
                image_count += 1;
            }

            // Anthropic-style {type: base64, media_type: image/*, data: ...} blocks.
            let anthropic_image = object.get("type").and_then(Value::as_str) == Some("base64")
                && object
                    .get("media_type")
                    .and_then(Value::as_str)
                    .is_some_and(|mime| mime.starts_with("image/"));
            // Google-style {mimeType: image/*, data: ...} inlineData blocks.
            let google_image = object
                .get("mimeType")
                .and_then(Value::as_str)
                .is_some_and(|mime| mime.starts_with("image/"));
            if (anthropic_image || google_image)
                && let Some(Value::String(data)) = object.get_mut("data")
                && !data.is_empty()
            {
                *data = "[inline image omitted from text token accounting]".to_string();
                image_count += 1;
            }

            image_count
                + object
                    .values_mut()
                    .map(redact_inline_images_for_token_accounting)
                    .sum::<usize>()
        }
        _ => 0,
    }
}

pub(super) fn provider_payload_budget_decision(
    model: &ModelInfo,
    payload: &Value,
) -> anyhow::Result<ContextBudgetDecision> {
    Ok(evaluate_payload_token_budget(
        model,
        estimated_provider_payload_tokens(model, payload)?,
    ))
}

fn provider_message_budget_decision(
    messages: &[ChatMessage],
    model: &ModelInfo,
) -> anyhow::Result<ContextBudgetDecision> {
    provider_payload_budget_decision(model, &provider_budget_probe_payload(messages, model))
}

fn provider_budget_probe_payload(messages: &[ChatMessage], model: &ModelInfo) -> Value {
    match model.provider.as_str() {
        "anthropic" => anthropic_messages_payload(messages, model),
        "google" => google_generate_content_payload(messages, model),
        _ => {
            let mut payload = if model_uses_responses_payload(model) {
                responses_payload(messages, model)
            } else {
                json!({
                    "model": model.name,
                    "messages": openai_messages(messages),
                    "stream": true,
                })
            };
            apply_chat_reasoning_settings(&mut payload, model);
            payload
        }
    }
}

fn model_uses_responses_payload(model: &ModelInfo) -> bool {
    matches!(model.provider.as_str(), "openai" | "openai-sso")
        || model
            .metadata
            .get("responses_api")
            .and_then(Value::as_bool)
            .unwrap_or(false)
}

pub(super) fn context_repair_target_tokens(model: &ModelInfo) -> usize {
    let max_tokens = model.context_window.unwrap_or(0) as usize;
    if max_tokens == 0 {
        return 0;
    }
    ((max_tokens as f64) * (PROVIDER_CONTEXT_REPAIR_TARGET_PERCENT / 100.0)).floor() as usize
}

pub(super) fn trim_chat_messages_to_provider_budget(
    messages: Vec<ChatMessage>,
    model: &ModelInfo,
) -> anyhow::Result<(Vec<ChatMessage>, ContextBudgetDecision, bool)> {
    let initial = provider_message_budget_decision(&messages, model)?;
    if initial.action != ContextBudgetAction::CompactRecommended
        && initial.action != ContextBudgetAction::Block
    {
        return Ok((messages, initial, false));
    }
    let target_tokens = context_repair_target_tokens(model);
    if target_tokens == 0 {
        return Ok((messages, initial, false));
    }

    let system_messages = messages
        .iter()
        .filter(|message| message.role == "system")
        .cloned()
        .collect::<Vec<_>>();
    let conversational = messages
        .iter()
        .filter(|message| message.role != "system")
        .cloned()
        .collect::<Vec<_>>();
    let mut kept = Vec::new();
    for message in conversational.iter().rev() {
        kept.push(message.clone());
        let candidate = repaired_provider_messages(&system_messages, &kept, conversational.len());
        let decision = provider_message_budget_decision(&candidate, model)?;
        if decision.action == ContextBudgetAction::Block
            || (decision.percentage > PROVIDER_CONTEXT_REPAIR_TARGET_PERCENT
                && count_probe_tokens(&candidate, model) > target_tokens)
        {
            kept.pop();
            if kept.is_empty() {
                kept.push(truncate_chat_message_for_provider_budget(
                    message,
                    model,
                    target_tokens,
                ));
            }
            break;
        }
    }
    if kept.is_empty() && !conversational.is_empty() {
        if let Some(message) = conversational.last() {
            kept.push(truncate_chat_message_for_provider_budget(
                message,
                model,
                target_tokens,
            ));
        }
    }
    let repaired = repaired_provider_messages(&system_messages, &kept, conversational.len());
    let repaired_decision = provider_message_budget_decision(&repaired, model)?;
    Ok((repaired, repaired_decision, true))
}

fn repaired_provider_messages(
    system_messages: &[ChatMessage],
    kept_reversed: &[ChatMessage],
    original_conversation_len: usize,
) -> Vec<ChatMessage> {
    let mut repaired = system_messages.to_vec();
    let omitted = original_conversation_len.saturating_sub(kept_reversed.len());
    if omitted > 0 {
        repaired.push(ChatMessage {
            role: "system".to_string(),
            content: format!(
                "Earlier conversation history was omitted by Vegvisir before provider send because the active context budget required compaction. Omitted messages: {omitted}."
            ),
            attachments: Vec::new(),
            created_at: chrono::Utc::now(),
        });
    }
    repaired.extend(kept_reversed.iter().rev().cloned());
    repaired
}

fn truncate_chat_message_for_provider_budget(
    message: &ChatMessage,
    model: &ModelInfo,
    target_tokens: usize,
) -> ChatMessage {
    let marker = "[Message truncated by Vegvisir before provider send to fit the active model context budget.]\n";
    let approx_chars = target_tokens.saturating_mul(3).clamp(512, 64 * 1024);
    let marker_chars = marker.chars().count();
    let available = approx_chars.saturating_sub(marker_chars).max(256);
    let mut truncated = message.clone();
    let suffix = message
        .content
        .chars()
        .rev()
        .take(available)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect::<String>();
    truncated.content = format!("{marker}{suffix}");
    if provider_message_budget_decision(&[truncated.clone()], model)
        .map(|decision| decision.action == ContextBudgetAction::Block)
        .unwrap_or(false)
    {
        let hard_suffix = message
            .content
            .chars()
            .rev()
            .take(256)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect::<String>();
        truncated.content = format!("{marker}{hard_suffix}");
    }
    truncated
}

fn count_probe_tokens(messages: &[ChatMessage], model: &ModelInfo) -> usize {
    serde_json::to_string(&provider_budget_probe_payload(messages, model))
        .map(|serialized| count_text_tokens(&model.name, &serialized) as usize)
        .unwrap_or(usize::MAX)
}

pub(super) fn session_conversation_messages(session: &SessionState) -> Vec<ChatMessage> {
    fit_conversation_messages_to_budget(
        session_provider_context_messages(session),
        provider_history_char_budget(session),
    )
}

fn session_provider_context_messages(session: &SessionState) -> Vec<ChatMessage> {
    session
        .messages
        .iter()
        .filter(|message| {
            message.role != "system"
                || message.content.starts_with("Context Capsule:")
                || message
                    .content
                    .starts_with("Earlier conversation history was compacted by Vegvisir")
        })
        .cloned()
        .collect()
}

pub(super) fn automatically_compact_session_history(
    session: &mut SessionState,
    model: &ModelInfo,
    stable_system_context: &str,
) -> anyhow::Result<Option<ContextBudgetDecision>> {
    let messages = session_provider_context_messages(session);
    if messages.len() < 2 {
        return Ok(None);
    }

    let mut probe = messages.clone();
    if !stable_system_context.trim().is_empty() {
        probe.insert(
            0,
            ChatMessage {
                role: "system".to_string(),
                content: stable_system_context.to_string(),
                attachments: Vec::new(),
                created_at: chrono::Utc::now(),
            },
        );
    }
    let decision = provider_message_budget_decision(&probe, model)?;
    if !matches!(
        decision.action,
        ContextBudgetAction::CompactRecommended | ContextBudgetAction::Block
    ) {
        return Ok(None);
    }

    let current_chars = messages
        .iter()
        .map(|message| message.content.chars().count())
        .sum::<usize>();
    let system_tokens = count_text_tokens(&model.name, stable_system_context) as usize;
    let token_target_chars = context_repair_target_tokens(model)
        .saturating_sub(system_tokens)
        .saturating_mul(3);
    let ratio_target_chars = if decision.percentage > 0.0 {
        ((current_chars as f64) * (PROVIDER_CONTEXT_REPAIR_TARGET_PERCENT / decision.percentage))
            .floor() as usize
    } else {
        current_chars
    };
    let target_chars = token_target_chars
        .min(ratio_target_chars)
        .min(current_chars.saturating_sub(1));
    if target_chars == 0 {
        return Ok(None);
    }

    let compacted = fit_conversation_messages_to_budget(messages.clone(), target_chars);
    let changed = compacted.len() != messages.len()
        || compacted
            .iter()
            .zip(messages.iter())
            .any(|(left, right)| left.role != right.role || left.content != right.content);
    if !changed {
        return Ok(None);
    }

    session.messages = compacted;
    Ok(Some(decision))
}

pub(super) fn provider_history_char_budget(session: &SessionState) -> usize {
    let approximate_chars = session.context_limit.saturating_mul(2) as usize;
    approximate_chars.clamp(32_000, 240_000)
}

pub(super) fn fit_conversation_messages_to_budget(
    messages: Vec<ChatMessage>,
    budget_chars: usize,
) -> Vec<ChatMessage> {
    let total_chars = messages
        .iter()
        .map(|message| message.content.chars().count())
        .sum::<usize>();
    if total_chars <= budget_chars {
        return messages;
    }

    // Reserve part of the provider-history budget for a digest before selecting the
    // recent suffix. Adding a digest after filling the entire budget would make the
    // supposedly fitted request exceed its own limit.
    let summary_budget = (budget_chars / 5).clamp(1_024, 12_000).min(budget_chars);
    let recent_history_budget = budget_chars.saturating_sub(summary_budget);
    let mut kept = Vec::new();
    let mut used_chars = 0usize;
    for message in messages.iter().rev() {
        let message_chars = message.content.chars().count();
        if !kept.is_empty() && used_chars.saturating_add(message_chars) > recent_history_budget {
            break;
        }
        if message_chars > recent_history_budget {
            kept.push(truncate_conversation_message(
                message,
                recent_history_budget,
            ));
            break;
        }
        kept.push(message.clone());
        used_chars = used_chars.saturating_add(message_chars);
    }
    kept.reverse();

    let omitted = messages.len().saturating_sub(kept.len());
    if omitted > 0 {
        kept.insert(
            0,
            ChatMessage {
                role: "system".to_string(),
                content: compact_omitted_conversation(&messages[..omitted], summary_budget),
                attachments: Vec::new(),
                created_at: chrono::Utc::now(),
            },
        );
    }
    kept
}

pub(super) fn compact_omitted_conversation(messages: &[ChatMessage], max_chars: usize) -> String {
    let header = format!(
        "Earlier conversation history was compacted by Vegvisir before this provider request. Compacted messages: {}.\n\nCompacted history digest (newest omitted excerpts take priority):",
        messages.len()
    );
    if messages.is_empty() || max_chars <= header.chars().count() {
        return truncate_chars_owned(&header, max_chars);
    }

    let mut excerpts = Vec::new();
    let mut used = header.chars().count();
    for message in messages.iter().rev() {
        let role = if message.role.trim().is_empty() {
            "unknown"
        } else {
            message.role.as_str()
        };
        let compact = message
            .content
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        if compact.is_empty() {
            continue;
        }

        let prefix = format!("- [{role}] ");
        let separator_chars = 1;
        let remaining = max_chars.saturating_sub(used + separator_chars);
        if remaining <= prefix.chars().count() {
            break;
        }
        let excerpt_budget = remaining.saturating_sub(prefix.chars().count()).min(900);
        let excerpt = truncate_chars_owned(&compact, excerpt_budget);
        let entry = format!("{prefix}{excerpt}");
        used = used.saturating_add(separator_chars + entry.chars().count());
        excerpts.push(entry);
    }
    excerpts.reverse();

    if excerpts.is_empty() {
        header
    } else {
        format!("{header}\n{}", excerpts.join("\n"))
    }
}

fn truncate_chars_owned(value: &str, max_chars: usize) -> String {
    if value.chars().count() <= max_chars {
        return value.to_string();
    }
    if max_chars <= 1 {
        return "…".chars().take(max_chars).collect();
    }
    let mut truncated = value.chars().take(max_chars - 1).collect::<String>();
    truncated.push('…');
    truncated
}

pub(super) fn truncate_conversation_message(
    message: &ChatMessage,
    budget_chars: usize,
) -> ChatMessage {
    let marker =
        "\n\n[Message truncated by Vegvisir before provider send to fit the model context budget.]";
    let mut truncated = message.clone();
    let marker_chars = marker.chars().count();
    if budget_chars <= marker_chars {
        truncated.content = truncate_chars_owned(marker, budget_chars);
        return truncated;
    }
    let available = budget_chars - marker_chars;
    let tail = message
        .content
        .chars()
        .rev()
        .take(available)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect::<String>();
    truncated.content = format!("{marker}{tail}");
    truncated
}
