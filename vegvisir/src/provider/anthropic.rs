use super::*;

impl ProviderAdapter for AnthropicProviderAdapter {
    fn config(&self) -> &ProviderConfig {
        &self.config
    }

    fn complete(
        &self,
        messages: &[ChatMessage],
        model: &ModelInfo,
        selected_provider: &str,
    ) -> anyhow::Result<String> {
        self.complete_with_usage(messages, model, selected_provider)
            .map(|response| response.content)
    }

    fn complete_with_usage(
        &self,
        messages: &[ChatMessage],
        model: &ModelInfo,
        _selected_provider: &str,
    ) -> anyhow::Result<ProviderResponse> {
        let api_key = required_provider_env(&self.config)?;
        let base_url = self
            .config
            .base_url
            .as_deref()
            .ok_or_else(|| anyhow::anyhow!("Provider {} has no base_url", self.config.name))?;
        let payload = anthropic_messages_payload(messages, model);
        let request = ureq::post(&format!("{}/messages", base_url.trim_end_matches('/')))
            .set("x-api-key", &api_key)
            .set("anthropic-version", "2023-06-01")
            .set("Content-Type", "application/json")
            .set("Accept", "text/event-stream")
            .set("Connection", "close");
        let body = read_ureq_stream_body_with_retry(|| {
            send_provider_json(request.clone(), payload.clone(), &self.config.name)
        })?;
        parse_anthropic_sse_response(&body)
    }

    fn supports_tool_calls(&self, _model: &ModelInfo, _selected_provider: &str) -> bool {
        true
    }

    fn complete_with_tools(
        &self,
        messages: &[ChatMessage],
        model: &ModelInfo,
        tools: &[Value],
        execute_tool: &mut dyn FnMut(&str, Map<String, Value>) -> String,
        _selected_provider: &str,
    ) -> anyhow::Result<String> {
        let api_key = required_provider_env(&self.config)?;
        let base_url = self
            .config
            .base_url
            .as_deref()
            .ok_or_else(|| anyhow::anyhow!("Provider {} has no base_url", self.config.name))?;
        let mut post = |payload: Value| -> anyhow::Result<Value> {
            let request = ureq::post(&format!("{}/messages", base_url.trim_end_matches('/')))
                .set("x-api-key", &api_key)
                .set("anthropic-version", "2023-06-01")
                .set("Content-Type", "application/json")
                .set("Accept", "application/json");
            Ok(read_bounded_json_response(
                send_provider_json(request, payload, &self.config.name)?,
                &self.config.name,
            )?)
        };
        anthropic_tool_loop(
            messages,
            model,
            tools,
            execute_tool,
            &mut post,
            turn_tool_rounds(model),
        )
    }
}

pub(super) fn anthropic_messages_payload(messages: &[ChatMessage], model: &ModelInfo) -> Value {
    let system_prompt = messages
        .iter()
        .filter(|message| message.role == "system")
        .map(text_with_attachment_refs)
        .collect::<Vec<_>>()
        .join("\n")
        .trim()
        .to_string();
    let mut payload = json!({
        "model": model.name,
        "max_tokens": 4096,
        "stream": true,
        "messages": messages
            .iter()
            .filter(|message| message.role != "system")
            .scan(0usize, |inline_image_bytes, message| {
                Some(json!({
                    "role": if message.role == "assistant" { "assistant" } else { "user" },
                    "content": anthropic_message_content(message, inline_image_bytes),
                }))
            })
            .collect::<Vec<_>>(),
    });
    if !system_prompt.is_empty() {
        payload["system"] = anthropic_cached_text_blocks(&system_prompt);
    }
    apply_anthropic_reasoning_settings(&mut payload, model);
    payload
}

fn anthropic_cached_text_blocks(text: &str) -> Value {
    let text = text.trim();
    if text.is_empty() {
        return Value::Array(Vec::new());
    }
    Value::Array(vec![json!({
        "type": "text",
        "text": text,
        "cache_control": {"type": "ephemeral"},
    })])
}

fn anthropic_apply_cache_control_to_last(items: &mut [Value]) {
    if let Some(Value::Object(object)) = items.last_mut() {
        object.insert("cache_control".to_string(), json!({"type": "ephemeral"}));
    }
}

fn anthropic_message_content(message: &ChatMessage, inline_image_bytes: &mut usize) -> Value {
    let image_attachments = message
        .attachments
        .iter()
        .filter(|attachment| attachment.kind == "image")
        .collect::<Vec<_>>();
    if image_attachments.is_empty() {
        return Value::String(text_with_attachment_refs(message));
    }
    let mut blocks = vec![json!({
        "type": "text",
        "text": text_with_attachment_refs(message),
    })];
    for attachment in image_attachments {
        if reserve_inline_image_bytes(attachment, inline_image_bytes)
            && let Ok(data) = image_attachment_base64(&attachment.path)
        {
            blocks.push(json!({
                "type": "image",
                "source": {
                    "type": "base64",
                    "media_type": attachment
                        .mime_type
                        .as_deref()
                        .unwrap_or("application/octet-stream"),
                    "data": data,
                },
            }));
        }
    }
    Value::Array(blocks)
}

fn anthropic_tool_loop(
    messages: &[ChatMessage],
    model: &ModelInfo,
    tools: &[Value],
    execute_tool: &mut dyn FnMut(&str, Map<String, Value>) -> String,
    post: &mut dyn FnMut(Value) -> anyhow::Result<Value>,
    max_tool_rounds: usize,
) -> anyhow::Result<String> {
    let system_prompt = messages
        .iter()
        .filter(|message| message.role == "system")
        .map(text_with_attachment_refs)
        .collect::<Vec<_>>()
        .join("\n")
        .trim()
        .to_string();
    let mut wire_messages = messages
        .iter()
        .filter(|message| message.role != "system")
        .map(|message| {
            json!({
                "role": if message.role == "assistant" { "assistant" } else { "user" },
                "content": text_with_attachment_refs(message),
            })
        })
        .collect::<Vec<_>>();
    if wire_messages.is_empty() {
        wire_messages.push(json!({"role": "user", "content": "Continue."}));
    }
    let mut anthropic_tools = tools.iter().map(anthropic_tool_schema).collect::<Vec<_>>();
    anthropic_apply_cache_control_to_last(&mut anthropic_tools);
    let mut observations = Vec::<(String, String)>::new();
    for _ in 0..max_tool_rounds {
        let mut payload = json!({
            "model": model.name,
            "max_tokens": 4096,
            "stream": false,
            "messages": wire_messages,
            "tools": anthropic_tools.clone(),
            "tool_choice": {"type": "auto"},
        });
        apply_anthropic_reasoning_settings(&mut payload, model);
        if !system_prompt.is_empty() {
            payload["system"] = anthropic_cached_text_blocks(&system_prompt);
        }
        enforce_provider_payload_budget(model, &payload)?;
        let response = post(payload)?;
        let content = response
            .get("content")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let text = content
            .iter()
            .filter(|part| part.get("type").and_then(Value::as_str) == Some("text"))
            .filter_map(|part| part.get("text").and_then(Value::as_str))
            .collect::<Vec<_>>()
            .join("");
        let tool_uses = content
            .iter()
            .filter(|part| part.get("type").and_then(Value::as_str) == Some("tool_use"))
            .cloned()
            .collect::<Vec<_>>();
        if tool_uses.is_empty() {
            return Ok(text);
        }
        wire_messages.push(json!({"role": "assistant", "content": content}));
        let mut results = Vec::new();
        for (index, tool_use) in tool_uses.into_iter().enumerate() {
            let Some(id) = tool_use
                .get("id")
                .and_then(Value::as_str)
                .map(str::to_string)
            else {
                continue;
            };
            let Some(name) = tool_use
                .get("name")
                .and_then(Value::as_str)
                .map(str::to_string)
            else {
                continue;
            };
            let args = parse_tool_arguments(tool_use.get("input"));
            let result = execute_tool_call_for_model(
                &name,
                args,
                index,
                execute_tool,
                &mut observations,
                |result| Ok(truncate_model_observation(result)),
            )?;
            results.push(json!({
                "type": "tool_result",
                "tool_use_id": id,
                "content": result,
            }));
        }
        wire_messages.push(json!({"role": "user", "content": results}));
    }
    tool_round_limit_result(&observations, max_tool_rounds)
}

pub(super) fn anthropic_tool_schema(tool: &Value) -> Value {
    let schema = openai_tool_schema(tool);
    let function = schema.get("function").and_then(Value::as_object);
    json!({
        "name": function.and_then(|item| item.get("name")).and_then(Value::as_str).unwrap_or(""),
        "description": function.and_then(|item| item.get("description")).and_then(Value::as_str).unwrap_or(""),
        "input_schema": function.and_then(|item| item.get("parameters")).cloned().unwrap_or_else(|| json!({"type":"object","properties":{},"additionalProperties":false})),
    })
}

impl ProviderAdapter for HBSEAnthropicProviderAdapter {
    fn config(&self) -> &ProviderConfig {
        &self.config
    }

    fn complete(
        &self,
        messages: &[ChatMessage],
        model: &ModelInfo,
        selected_provider: &str,
    ) -> anyhow::Result<String> {
        self.complete_with_usage(messages, model, selected_provider)
            .map(|response| response.content)
    }

    fn complete_with_usage(
        &self,
        messages: &[ChatMessage],
        model: &ModelInfo,
        _selected_provider: &str,
    ) -> anyhow::Result<ProviderResponse> {
        self.post_messages_streaming_with_usage(messages, model)
    }

    fn stream_envelope(
        &self,
        envelope: &CachedPromptEnvelope,
        model: &ModelInfo,
        _selected_provider: &str,
        on_delta: &mut dyn FnMut(&str),
    ) -> anyhow::Result<String> {
        let message = ChatMessage {
            role: "system".to_string(),
            content: envelope.model_request.prompt.clone(),
            attachments: Vec::new(),
            created_at: chrono::Utc::now(),
        };
        let response = self.post_messages_streaming(&[message], model)?;
        on_delta(&response);
        Ok(response)
    }

    fn supports_tool_calls(&self, _model: &ModelInfo, _selected_provider: &str) -> bool {
        true
    }

    fn complete_with_tools(
        &self,
        messages: &[ChatMessage],
        model: &ModelInfo,
        tools: &[Value],
        execute_tool: &mut dyn FnMut(&str, Map<String, Value>) -> String,
        _selected_provider: &str,
    ) -> anyhow::Result<String> {
        let base_url = self
            .config
            .base_url
            .as_deref()
            .ok_or_else(|| anyhow::anyhow!("Provider {} has no base_url", self.config.name))?;
        let mut post = |payload: Value| -> anyhow::Result<Value> {
            let response = hbse_provider_http_with_url_and_headers(
                &self.config,
                &format!("{}/messages", base_url.trim_end_matches('/')),
                "application/json",
                serde_json::to_string(&payload)?,
                json!({
                    "Content-Type": "application/json",
                    "Accept": "application/json",
                    "anthropic-version": self.config
                        .metadata
                        .get("anthropic_version")
                        .and_then(Value::as_str)
                        .unwrap_or("2023-06-01")
                }),
            )?;
            provider_http_json_body(&self.config.name, response)
        };
        anthropic_tool_loop(
            messages,
            model,
            tools,
            execute_tool,
            &mut post,
            turn_tool_rounds(model),
        )
    }
}

impl HBSEAnthropicProviderAdapter {
    fn post_messages_streaming(
        &self,
        messages: &[ChatMessage],
        model: &ModelInfo,
    ) -> anyhow::Result<String> {
        self.post_messages_streaming_with_usage(messages, model)
            .map(|response| response.content)
    }

    fn post_messages_streaming_with_usage(
        &self,
        messages: &[ChatMessage],
        model: &ModelInfo,
    ) -> anyhow::Result<ProviderResponse> {
        let base_url = self
            .config
            .base_url
            .as_deref()
            .ok_or_else(|| anyhow::anyhow!("Provider {} has no base_url", self.config.name))?;
        let response = hbse_provider_http_with_url_and_headers(
            &self.config,
            &format!("{}/messages", base_url.trim_end_matches('/')),
            "text/event-stream",
            serde_json::to_string(&anthropic_messages_payload(messages, model))?,
            json!({
                "Content-Type": "application/json",
                "Accept": "text/event-stream",
                "anthropic-version": self.config
                    .metadata
                    .get("anthropic_version")
                    .and_then(Value::as_str)
                    .unwrap_or("2023-06-01")
            }),
        )?;
        let status = response
            .get("status_code")
            .and_then(Value::as_i64)
            .unwrap_or(0);
        let body = response
            .get("body")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        if status >= 400 {
            anyhow::bail!(
                "{} request failed through HBSE: {} {}",
                self.config.name,
                status,
                body.chars().take(400).collect::<String>()
            );
        }
        parse_anthropic_sse_response(&body)
    }
}

pub(super) fn parse_anthropic_sse(text: &str) -> anyhow::Result<String> {
    parse_anthropic_sse_response(text).map(|response| response.content)
}

pub(super) fn parse_anthropic_sse_response(text: &str) -> anyhow::Result<ProviderResponse> {
    let mut output = String::new();
    let mut usage = TokenUsage::default();
    for line in text.lines().map(str::trim) {
        let Some(data) = line.strip_prefix("data:") else {
            continue;
        };
        let data = data.trim();
        if data == "[DONE]" {
            break;
        }
        let value: Value = serde_json::from_str(data)?;
        match value.get("type").and_then(Value::as_str) {
            Some("message_start") => {
                if let Some(event_usage) = value
                    .get("message")
                    .and_then(|message| message.get("usage"))
                {
                    usage = merge_token_usage(usage, anthropic_usage_tokens(event_usage));
                }
            }
            Some("message_delta") => {
                if let Some(event_usage) = value.get("usage") {
                    usage = merge_token_usage(usage, anthropic_usage_tokens(event_usage));
                }
            }
            Some("content_block_delta") => {
                if let Some(delta) = value.pointer("/delta/text").and_then(Value::as_str) {
                    let _ = append_bounded_provider_text(&mut output, delta);
                }
            }
            Some("error") => {
                let message = value
                    .pointer("/error/message")
                    .and_then(Value::as_str)
                    .unwrap_or("anthropic stream failed.");
                anyhow::bail!("{message}");
            }
            _ => {}
        }
    }
    Ok(ProviderResponse {
        content: output,
        usage: (usage.total() > 0).then_some(usage),
        artifacts: Vec::new(),
    })
}

fn merge_token_usage(left: TokenUsage, right: TokenUsage) -> TokenUsage {
    TokenUsage {
        input_tokens: left.input_tokens.saturating_add(right.input_tokens),
        output_tokens: left.output_tokens.saturating_add(right.output_tokens),
    }
}

fn anthropic_usage_tokens(usage: &Value) -> TokenUsage {
    let input_tokens = usage
        .get("input_tokens")
        .and_then(Value::as_u64)
        .unwrap_or(0)
        .saturating_add(
            usage
                .get("cache_creation_input_tokens")
                .and_then(Value::as_u64)
                .unwrap_or(0),
        )
        .saturating_add(
            usage
                .get("cache_read_input_tokens")
                .and_then(Value::as_u64)
                .unwrap_or(0),
        );
    let output_tokens = usage
        .get("output_tokens")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    TokenUsage {
        input_tokens,
        output_tokens,
    }
}
