use super::*;

impl ProviderAdapter for GoogleProviderAdapter {
    fn config(&self) -> &ProviderConfig {
        &self.config
    }

    fn complete(
        &self,
        messages: &[ChatMessage],
        model: &ModelInfo,
        _selected_provider: &str,
    ) -> anyhow::Result<String> {
        let api_key = required_provider_env(&self.config)?;
        let base_url = self
            .config
            .base_url
            .as_deref()
            .ok_or_else(|| anyhow::anyhow!("Provider {} has no base_url", self.config.name))?;
        let payload = google_generate_content_payload(messages, model);
        let url = format!(
            "{}/models/{}:streamGenerateContent?alt=sse&key={}",
            base_url.trim_end_matches('/'),
            model.name,
            api_key
        );
        let request = ureq::post(&url)
            .set("Content-Type", "application/json")
            .set("Accept", "text/event-stream")
            .set("Connection", "close");
        let body = read_ureq_stream_body_with_retry(|| {
            send_provider_json(request.clone(), payload.clone(), &self.config.name)
        })?;
        parse_google_stream(&body)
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
        let url = format!(
            "{}/models/{}:generateContent?key={}",
            base_url.trim_end_matches('/'),
            model.name,
            api_key
        );
        let mut post = |payload: Value| -> anyhow::Result<Value> {
            let request = ureq::post(&url)
                .set("Content-Type", "application/json")
                .set("Accept", "application/json");
            Ok(read_bounded_json_response(
                send_provider_json(request, payload, &self.config.name)?,
                &self.config.name,
            )?)
        };
        google_tool_loop(
            messages,
            model,
            tools,
            execute_tool,
            &mut post,
            turn_tool_rounds(model),
        )
    }
}

impl ProviderAdapter for HBSEGoogleProviderAdapter {
    fn config(&self) -> &ProviderConfig {
        &self.config
    }

    fn complete(
        &self,
        messages: &[ChatMessage],
        model: &ModelInfo,
        _selected_provider: &str,
    ) -> anyhow::Result<String> {
        self.post_generate_content_streaming(messages, model)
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
        let response = self.post_generate_content_streaming(&[message], model)?;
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
        let url = format!(
            "{}/models/{}:generateContent",
            base_url.trim_end_matches('/'),
            model.name
        );
        let mut post = |payload: Value| -> anyhow::Result<Value> {
            let response = hbse_provider_http_with_url_and_headers(
                &self.config,
                &url,
                "application/json",
                serde_json::to_string(&payload)?,
                json!({"Content-Type": "application/json", "Accept": "application/json"}),
            )?;
            provider_http_json_body(&self.config.name, response)
        };
        google_tool_loop(
            messages,
            model,
            tools,
            execute_tool,
            &mut post,
            turn_tool_rounds(model),
        )
    }
}

impl HBSEGoogleProviderAdapter {
    fn post_generate_content_streaming(
        &self,
        messages: &[ChatMessage],
        model: &ModelInfo,
    ) -> anyhow::Result<String> {
        let base_url = self
            .config
            .base_url
            .as_deref()
            .ok_or_else(|| anyhow::anyhow!("Provider {} has no base_url", self.config.name))?;
        let response = hbse_provider_http_with_url_and_headers(
            &self.config,
            &format!(
                "{}/models/{}:streamGenerateContent?alt=sse",
                base_url.trim_end_matches('/'),
                model.name
            ),
            "text/event-stream",
            serde_json::to_string(&google_generate_content_payload(messages, model))?,
            json!({"Content-Type": "application/json", "Accept": "text/event-stream"}),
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
        parse_google_stream(&body)
    }
}

pub(super) fn google_generate_content_payload(
    messages: &[ChatMessage],
    model: &ModelInfo,
) -> Value {
    let system_prompt = messages
        .iter()
        .filter(|message| message.role == "system")
        .map(text_with_attachment_refs)
        .collect::<Vec<_>>()
        .join("\n")
        .trim()
        .to_string();
    let mut contents = messages
        .iter()
        .filter(|message| message.role != "system")
        .scan(0usize, |inline_image_bytes, message| {
            Some(json!({
                "role": if message.role == "assistant" { "model" } else { "user" },
                "parts": google_message_parts(message, inline_image_bytes),
            }))
        })
        .collect::<Vec<_>>();
    if contents.is_empty() {
        contents.push(json!({"role": "user", "parts": [{"text": ""}]}));
    }
    let mut payload = json!({ "contents": contents });
    if !system_prompt.is_empty() {
        payload["systemInstruction"] = json!({"parts": [{"text": system_prompt}]});
    }
    apply_google_reasoning_settings(&mut payload, model);
    payload
}

fn google_message_parts(message: &ChatMessage, inline_image_bytes: &mut usize) -> Vec<Value> {
    let mut parts = vec![json!({"text": text_with_attachment_refs(message)})];
    for attachment in &message.attachments {
        if attachment.kind != "image" {
            continue;
        }
        if reserve_inline_image_bytes(attachment, inline_image_bytes)
            && let Ok(data) = image_attachment_base64(&attachment.path)
        {
            parts.push(json!({
                "inlineData": {
                    "mimeType": attachment
                        .mime_type
                        .as_deref()
                        .unwrap_or("application/octet-stream"),
                    "data": data,
                },
            }));
        }
    }
    parts
}

fn google_tool_loop(
    messages: &[ChatMessage],
    model: &ModelInfo,
    tools: &[Value],
    execute_tool: &mut dyn FnMut(&str, Map<String, Value>) -> String,
    post: &mut dyn FnMut(Value) -> anyhow::Result<Value>,
    max_tool_rounds: usize,
) -> anyhow::Result<String> {
    let base_payload = google_generate_content_payload(messages, model);
    let system_instruction = base_payload.get("systemInstruction").cloned();
    let mut contents = base_payload
        .get("contents")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_else(|| vec![json!({"role": "user", "parts": [{"text": ""}]})]);
    let mut observations = Vec::<(String, String)>::new();
    for _ in 0..max_tool_rounds {
        let mut payload = json!({
            "contents": contents,
            "tools": [{"functionDeclarations": tools.iter().map(google_tool_schema).collect::<Vec<_>>()}],
            "toolConfig": {"functionCallingConfig": {"mode": "AUTO"}},
        });
        if let Some(system_instruction) = &system_instruction {
            payload["systemInstruction"] = system_instruction.clone();
        }
        enforce_provider_payload_budget(model, &payload)?;
        let response = post(payload)?;
        let parts = response
            .pointer("/candidates/0/content/parts")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let text = parts
            .iter()
            .filter_map(|part| part.get("text").and_then(Value::as_str))
            .collect::<Vec<_>>()
            .join("");
        let calls = parts
            .iter()
            .filter_map(|part| part.get("functionCall"))
            .cloned()
            .collect::<Vec<_>>();
        if calls.is_empty() {
            return Ok(text);
        }
        contents.push(json!({"role": "model", "parts": parts}));
        let mut response_parts = Vec::new();
        for (index, call) in calls.into_iter().enumerate() {
            let Some(name) = call.get("name").and_then(Value::as_str).map(str::to_string) else {
                continue;
            };
            let args = parse_tool_arguments(call.get("args"));
            let result = execute_tool_call_for_model(
                &name,
                args,
                index,
                execute_tool,
                &mut observations,
                |result| Ok(truncate_model_observation(result)),
            )?;
            response_parts.push(json!({
                "functionResponse": {
                    "name": name,
                    "response": {"result": result},
                }
            }));
        }
        contents.push(json!({"role": "user", "parts": response_parts}));
    }
    tool_round_limit_result(&observations, max_tool_rounds)
}

pub(super) fn google_tool_schema(tool: &Value) -> Value {
    let schema = openai_tool_schema(tool);
    let function = schema.get("function").and_then(Value::as_object);
    json!({
        "name": function.and_then(|item| item.get("name")).and_then(Value::as_str).unwrap_or(""),
        "description": function.and_then(|item| item.get("description")).and_then(Value::as_str).unwrap_or(""),
        "parameters": function.and_then(|item| item.get("parameters")).cloned().unwrap_or_else(|| json!({"type":"object","properties":{},"additionalProperties":false})),
    })
}

pub(super) fn parse_google_stream(text: &str) -> anyhow::Result<String> {
    let mut output = String::new();
    let mut body_lines = Vec::new();
    for line in text.lines().map(str::trim).filter(|line| !line.is_empty()) {
        if let Some(data) = line.strip_prefix("data:") {
            let data = data.trim();
            if data == "[DONE]" {
                break;
            }
            append_google_json(data, &mut output)?;
        } else {
            body_lines.push(line);
        }
    }
    if !body_lines.is_empty() {
        let body = body_lines.join("\n");
        let value: Value = serde_json::from_str(&body)?;
        if let Some(items) = value.as_array() {
            for item in items {
                append_google_value(item, &mut output)?;
            }
        } else {
            append_google_value(&value, &mut output)?;
        }
    }
    Ok(output)
}

fn append_google_json(data: &str, output: &mut String) -> anyhow::Result<()> {
    let value: Value = serde_json::from_str(data)?;
    append_google_value(&value, output)
}

fn append_google_value(value: &Value, output: &mut String) -> anyhow::Result<()> {
    if let Some(message) = google_error_message(value) {
        anyhow::bail!(message);
    }
    let Some(candidates) = value.get("candidates").and_then(Value::as_array) else {
        return Ok(());
    };
    for candidate in candidates {
        let Some(parts) = candidate
            .pointer("/content/parts")
            .and_then(Value::as_array)
        else {
            continue;
        };
        for part in parts {
            if let Some(text) = part.get("text").and_then(Value::as_str) {
                let _ = append_bounded_provider_text(output, text);
            }
        }
    }
    Ok(())
}

fn google_error_message(value: &Value) -> Option<String> {
    value
        .pointer("/error/message")
        .and_then(Value::as_str)
        .or_else(|| {
            value
                .pointer("/promptFeedback/blockReasonMessage")
                .and_then(Value::as_str)
        })
        .or_else(|| {
            value
                .pointer("/promptFeedback/blockReason")
                .and_then(Value::as_str)
        })
        .map(str::to_string)
}
