use super::*;

impl ProviderAdapter for OpenAISsoProfileAdapter {
    fn config(&self) -> &ProviderConfig {
        &self.config
    }

    fn complete(
        &self,
        messages: &[ChatMessage],
        model: &ModelInfo,
        _selected_provider: &str,
    ) -> anyhow::Result<String> {
        let mut output = String::new();
        self.post_response_streaming(messages, model, &mut |delta| output.push_str(delta))?;
        Ok(output)
    }

    fn stream_envelope(
        &self,
        envelope: &CachedPromptEnvelope,
        model: &ModelInfo,
        _selected_provider: &str,
        on_delta: &mut dyn FnMut(&str),
    ) -> anyhow::Result<String> {
        let message = ChatMessage {
            role: "user".to_string(),
            content: envelope.model_request.prompt.clone(),
            attachments: Vec::new(),
            created_at: chrono::Utc::now(),
        };
        self.post_response_streaming(&[message], model, on_delta)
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
        self.complete_with_tools_streaming(
            messages,
            model,
            tools,
            execute_tool,
            _selected_provider,
            &mut |_| {},
        )
    }

    fn complete_with_tools_streaming(
        &self,
        messages: &[ChatMessage],
        model: &ModelInfo,
        tools: &[Value],
        execute_tool: &mut dyn FnMut(&str, Map<String, Value>) -> String,
        _selected_provider: &str,
        on_delta: &mut dyn FnMut(&str),
    ) -> anyhow::Result<String> {
        let mut payload = responses_payload(messages, model);
        payload["stream"] = Value::Bool(true);
        payload["tool_choice"] = Value::String("auto".to_string());
        payload["tools"] = Value::Array(tools.iter().map(responses_tool_schema).collect());
        let max_tool_rounds = turn_tool_rounds(model);
        let mut observations = Vec::<(String, String)>::new();
        for _ in 0..max_tool_rounds {
            enforce_provider_payload_budget(model, &payload)?;
            let response = self.post_response_stream_json(payload.clone(), on_delta)?;
            let tool_calls = response_function_calls(&response);
            if tool_calls.is_empty() {
                if let Some(text) = extract_response_text(&response) {
                    return Ok(text);
                }
                if let Some(error) = response.get("error")
                    && !error.is_null()
                {
                    anyhow::bail!("openai-sso response failed: {error}");
                }
                anyhow::bail!("openai-sso response did not contain assistant text.");
            }
            let input = payload
                .get_mut("input")
                .and_then(Value::as_array_mut)
                .ok_or_else(|| anyhow::anyhow!("openai-sso payload input was not an array"))?;
            if let Some(output) = response.get("output").and_then(Value::as_array) {
                input.extend(output.iter().map(response_output_item_for_followup));
            }
            for (index, call) in tool_calls.into_iter().enumerate() {
                let result = execute_tool_call_for_model(
                    &call.name,
                    call.args,
                    index,
                    execute_tool,
                    &mut observations,
                    |result| Ok(truncate_model_observation(result)),
                )?;
                input.push(json!({
                    "type": "function_call_output",
                    "call_id": call.call_id,
                    "output": result,
                }));
            }
        }
        let result = tool_round_limit_result(&observations, max_tool_rounds)?;
        on_delta(&result);
        Ok(result)
    }
}

impl OpenAISsoProfileAdapter {
    fn post_response_stream_json(
        &self,
        payload: Value,
        on_delta: &mut dyn FnMut(&str),
    ) -> anyhow::Result<Value> {
        let tokens = load_fresh_tokens_for_metadata(&self.config.metadata)?;
        let request = ureq::post(&format!(
            "{}/responses",
            codex_base_url(&self.config.metadata)
        ))
        .set("Authorization", &format!("Bearer {}", tokens.access_token))
        .set("ChatGPT-Account-ID", &tokens.account_id)
        .set("Content-Type", "application/json")
        .set("Accept", "text/event-stream")
        .set("Connection", "close");
        let body = bounded_json_request_body(&payload, "openai-sso")?;
        stream_ureq_response_with_retry(
            || match request.clone().send_string(&body) {
                Ok(response) => Ok(response),
                Err(ureq::Error::Status(401, _)) => {
                    anyhow::bail!(
                        "OpenAI SSO rejected the saved login. Run /auth openai-sso again."
                    )
                }
                Err(ureq::Error::Status(code, response)) => {
                    let mut detail = String::new();
                    let _ = response
                        .into_reader()
                        .take(4 * 1024)
                        .read_to_string(&mut detail);
                    anyhow::bail!(
                        "openai-sso request failed: {} {}",
                        code,
                        detail.chars().take(400).collect::<String>()
                    )
                }
                Err(error) => Err(error.into()),
            },
            |response, callback| {
                parse_response_sse_value_reader(BufReader::new(response.into_reader()), callback)
            },
            on_delta,
        )
    }

    fn post_response_streaming(
        &self,
        messages: &[ChatMessage],
        model: &ModelInfo,
        on_delta: &mut dyn FnMut(&str),
    ) -> anyhow::Result<String> {
        let tokens = load_fresh_tokens_for_metadata(&self.config.metadata)?;
        let payload = responses_payload(messages, model);
        let request = ureq::post(&format!(
            "{}/responses",
            codex_base_url(&self.config.metadata)
        ))
        .set("Authorization", &format!("Bearer {}", tokens.access_token))
        .set("ChatGPT-Account-ID", &tokens.account_id)
        .set("Content-Type", "application/json")
        .set("Accept", "text/event-stream")
        .set("Connection", "close");
        let body = bounded_json_request_body(&payload, "openai-sso")?;
        stream_ureq_response_with_retry(
            || match request.clone().send_string(&body) {
                Ok(response) => Ok(response),
                Err(ureq::Error::Status(401, _)) => {
                    anyhow::bail!(
                        "OpenAI SSO rejected the saved login. Run /auth openai-sso again."
                    )
                }
                Err(ureq::Error::Status(code, response)) => {
                    let mut detail = String::new();
                    let _ = response
                        .into_reader()
                        .take(4 * 1024)
                        .read_to_string(&mut detail);
                    anyhow::bail!(
                        "openai-sso request failed: {} {}",
                        code,
                        detail.chars().take(400).collect::<String>()
                    )
                }
                Err(error) => Err(error.into()),
            },
            |response, callback| {
                parse_response_sse_text_reader(BufReader::new(response.into_reader()), callback)
            },
            on_delta,
        )
    }
}

struct ResponseFunctionCall {
    call_id: String,
    name: String,
    args: Map<String, Value>,
}

pub(super) fn responses_tool_loop_streaming(
    messages: &[ChatMessage],
    model: &ModelInfo,
    tools: &[Value],
    execute_tool: &mut dyn FnMut(&str, Map<String, Value>) -> String,
    post_response: &mut dyn FnMut(Value) -> anyhow::Result<Value>,
    max_tool_rounds: usize,
) -> anyhow::Result<String> {
    let mut payload = responses_payload(messages, model);
    payload["stream"] = Value::Bool(true);
    payload["tool_choice"] = Value::String("auto".to_string());
    payload["tools"] = Value::Array(tools.iter().map(responses_tool_schema).collect());
    let mut observations = Vec::<(String, String)>::new();
    for _ in 0..max_tool_rounds {
        enforce_provider_payload_budget(model, &payload)?;
        let response = post_response(payload.clone())?;
        let tool_calls = response_function_calls(&response);
        if tool_calls.is_empty() {
            if let Some(text) = extract_response_text(&response) {
                return Ok(text);
            }
            if let Some(error) = response.get("error")
                && !error.is_null()
            {
                anyhow::bail!("openai-compatible response failed: {error}");
            }
            anyhow::bail!("openai-compatible response did not contain assistant text.");
        }
        let input = payload
            .get_mut("input")
            .and_then(Value::as_array_mut)
            .ok_or_else(|| anyhow::anyhow!("responses payload input was not an array"))?;
        if let Some(output) = response.get("output").and_then(Value::as_array) {
            input.extend(output.iter().map(response_output_item_for_followup));
        }
        for (index, call) in tool_calls.into_iter().enumerate() {
            let result = execute_tool_call_for_model(
                &call.name,
                call.args,
                index,
                execute_tool,
                &mut observations,
                |result| Ok(truncate_model_observation(result)),
            )?;
            input.push(json!({
                "type": "function_call_output",
                "call_id": call.call_id,
                "output": result,
            }));
        }
    }
    tool_round_limit_result(&observations, max_tool_rounds)
}

fn response_function_calls(response: &Value) -> Vec<ResponseFunctionCall> {
    response
        .get("output")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|item| item.get("type").and_then(Value::as_str) == Some("function_call"))
        .filter_map(|item| {
            let call_id = item.get("call_id").and_then(Value::as_str)?.to_string();
            let name = item.get("name").and_then(Value::as_str)?.to_string();
            Some(ResponseFunctionCall {
                call_id,
                name,
                args: parse_tool_arguments(item.get("arguments")),
            })
        })
        .collect()
}

fn response_output_item_for_followup(item: &Value) -> Value {
    let mut item = item.clone();
    if let Value::Object(object) = &mut item {
        object.remove("id");
    }
    item
}

pub(super) fn responses_tool_schema(tool: &Value) -> Value {
    let schema = openai_tool_schema(tool);
    let function = schema.get("function").and_then(Value::as_object);
    json!({
        "type": "function",
        "name": function.and_then(|item| item.get("name")).and_then(Value::as_str).unwrap_or(""),
        "description": function.and_then(|item| item.get("description")).and_then(Value::as_str).unwrap_or(""),
        "parameters": function.and_then(|item| item.get("parameters")).cloned().unwrap_or_else(|| json!({"type":"object","properties":{},"additionalProperties":false})),
    })
}

pub(super) fn responses_payload(messages: &[ChatMessage], model: &ModelInfo) -> Value {
    let instructions = messages
        .iter()
        .filter(|message| message.role == "system")
        .map(text_with_attachment_refs)
        .collect::<Vec<_>>()
        .join("\n")
        .trim()
        .to_string();
    let mut input = messages
        .iter()
        .filter(|message| message.role != "system")
        .scan(0usize, |inline_image_bytes, message| {
            let role = if message.role == "assistant" {
                "assistant"
            } else {
                "user"
            };
            let text_type = if role == "assistant" {
                "output_text"
            } else {
                "input_text"
            };
            let mut content =
                vec![json!({"type": text_type, "text": text_with_attachment_refs(message)})];
            if role == "user" {
                for attachment in &message.attachments {
                    if attachment.kind == "image"
                        && reserve_inline_image_bytes(attachment, inline_image_bytes)
                        && let Ok(url) = data_url(&attachment.path, attachment.mime_type.as_deref())
                    {
                        content.push(json!({"type": "input_image", "image_url": url}));
                    }
                }
            }
            Some(json!({
                "type": "message",
                "role": role,
                "content": content,
            }))
        })
        .collect::<Vec<_>>();
    if input.is_empty() {
        let fallback = if instructions.trim().is_empty() {
            "Continue.".to_string()
        } else {
            instructions.clone()
        };
        input.push(json!({
            "type": "message",
            "role": "user",
            "content": [{"type": "input_text", "text": fallback}],
        }));
    }
    let mut payload = json!({
        "model": model.name,
        "instructions": instructions,
        "input": input,
        "tools": [],
        "tool_choice": "none",
        "parallel_tool_calls": true,
        "store": false,
        "stream": true,
        "include": [],
    });
    apply_responses_reasoning_settings(&mut payload, model);
    payload
}

pub(super) fn parse_response_sse_text_reader<R: BufRead>(
    mut reader: R,
    on_delta: &mut dyn FnMut(&str),
) -> anyhow::Result<String> {
    let mut output = String::new();
    let mut body_lines = Vec::new();
    let mut emitted_reasoning_trace = false;
    let mut emitted_answer_header = false;
    let mut line = String::new();
    let mut stream_bytes = 0usize;
    while read_bounded_stream_line(&mut reader, &mut line)? {
        stream_bytes = stream_bytes.saturating_add(line.len());
        if stream_bytes > MAX_PROVIDER_RESPONSE_BODY_BYTES {
            anyhow::bail!(
                "Vegvisir rejected a provider stream larger than the {} MiB response bound",
                MAX_PROVIDER_RESPONSE_BODY_BYTES / (1024 * 1024)
            );
        }
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let Some(data) = line.strip_prefix("data:") else {
            body_lines.push(line.to_string());
            continue;
        };
        let data = data.trim();
        if data == "[DONE]" {
            break;
        }
        let value: Value = serde_json::from_str(data)?;
        handle_response_stream_text_event(
            &value,
            &mut output,
            on_delta,
            &mut emitted_reasoning_trace,
            &mut emitted_answer_header,
        )?;
    }
    if output.is_empty() && !body_lines.is_empty() {
        let value: Value = serde_json::from_str(&body_lines.join("\n"))?;
        if let Some(text) = extract_response_text(&value) {
            emit_response_output_delta(
                &text,
                &mut output,
                on_delta,
                emitted_reasoning_trace,
                &mut emitted_answer_header,
            );
        }
    }
    close_reasoning_trace_if_unanswered(on_delta, emitted_reasoning_trace, emitted_answer_header);
    if output.is_empty() {
        anyhow::bail!("openai-sso response stream did not contain assistant text.");
    }
    Ok(output)
}

pub(super) fn parse_response_sse_value(
    text: &str,
    on_delta: &mut dyn FnMut(&str),
) -> anyhow::Result<Value> {
    parse_response_sse_value_reader(BufReader::new(text.as_bytes()), on_delta)
}

pub(super) fn parse_response_sse_value_reader<R: BufRead>(
    mut reader: R,
    on_delta: &mut dyn FnMut(&str),
) -> anyhow::Result<Value> {
    let mut body_lines = Vec::new();
    let mut completed = None;
    let mut output = Vec::<Value>::new();
    let mut output_index_by_item_id = std::collections::BTreeMap::<String, usize>::new();
    let mut argument_deltas = std::collections::BTreeMap::<String, String>::new();
    let mut output_text = String::new();
    let mut emitted_reasoning_trace = false;
    let mut emitted_answer_header = false;
    let mut line = String::new();
    let mut stream_bytes = 0usize;
    while read_bounded_stream_line(&mut reader, &mut line)? {
        stream_bytes = stream_bytes.saturating_add(line.len());
        if stream_bytes > MAX_PROVIDER_RESPONSE_BODY_BYTES {
            anyhow::bail!(
                "Vegvisir rejected a provider stream larger than the {} MiB response bound",
                MAX_PROVIDER_RESPONSE_BODY_BYTES / (1024 * 1024)
            );
        }
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let Some(data) = line.strip_prefix("data:") else {
            body_lines.push(line.to_string());
            continue;
        };
        let data = data.trim();
        if data == "[DONE]" {
            break;
        }
        let value: Value = serde_json::from_str(data)?;
        match value.get("type").and_then(Value::as_str) {
            Some("response.completed") => {
                completed = value
                    .get("response")
                    .cloned()
                    .or_else(|| Some(value.clone()));
            }
            Some("response.output_item.added") => {
                if let Some(item) = value.get("item").cloned() {
                    if let Some(id) = item.get("id").and_then(Value::as_str) {
                        output_index_by_item_id.insert(id.to_string(), output.len());
                    }
                    output.push(item);
                }
            }
            Some("response.output_item.done") => {
                if let Some(item) = value.get("item").cloned() {
                    if let Some(id) = item.get("id").and_then(Value::as_str) {
                        if let Some(index) = output_index_by_item_id.get(id).copied() {
                            output[index] = item;
                        } else {
                            output_index_by_item_id.insert(id.to_string(), output.len());
                            output.push(item);
                        }
                    } else {
                        output.push(item);
                    }
                }
            }
            Some("response.function_call_arguments.delta") => {
                if let Some(item_id) = value.get("item_id").and_then(Value::as_str) {
                    let delta = value.get("delta").and_then(Value::as_str).unwrap_or("");
                    let arguments = argument_deltas.entry(item_id.to_string()).or_default();
                    arguments.push_str(delta);
                    *arguments = crate::core::truncate_utf8_middle(
                        arguments,
                        64 * 1024,
                        "provider tool arguments",
                    );
                }
            }
            Some("response.function_call_arguments.done") => {
                if let Some(item_id) = value.get("item_id").and_then(Value::as_str) {
                    let arguments = value.get("arguments").and_then(Value::as_str).unwrap_or("");
                    argument_deltas.insert(
                        item_id.to_string(),
                        crate::core::truncate_utf8_middle(
                            arguments,
                            64 * 1024,
                            "provider tool arguments",
                        ),
                    );
                }
            }
            Some("response.reasoning_summary_text.delta")
            | Some("response.reasoning_text.delta") => emit_reasoning_trace_delta(
                value.get("delta").and_then(Value::as_str).unwrap_or(""),
                on_delta,
                &mut emitted_reasoning_trace,
            ),
            Some("response.output_text.delta") => emit_response_output_delta(
                value.get("delta").and_then(Value::as_str).unwrap_or(""),
                &mut output_text,
                on_delta,
                emitted_reasoning_trace,
                &mut emitted_answer_header,
            ),
            Some("response.failed") => {
                let message = value
                    .pointer("/response/error/message")
                    .and_then(Value::as_str)
                    .unwrap_or("openai-sso response failed.");
                anyhow::bail!("{message}")
            }
            _ => {
                if let Some(text) = extract_response_text(&value) {
                    let _ = append_bounded_provider_text(&mut output_text, &text);
                }
            }
        }
    }
    if let Some(mut response) = completed {
        let completed_output_empty = response
            .get("output")
            .and_then(Value::as_array)
            .map(Vec::is_empty)
            .unwrap_or(true);
        if completed_output_empty && !output.is_empty() {
            response["output"] = Value::Array(output);
        }
        if let Some(items) = response.get_mut("output").and_then(Value::as_array_mut) {
            for item in items {
                if let Some(id) = item.get("id").and_then(Value::as_str)
                    && let Some(arguments) = argument_deltas.get(id)
                {
                    item["arguments"] = Value::String(arguments.clone());
                }
            }
        }
        if output_text.is_empty()
            && let Some(text) = extract_response_text(&response)
            && !text.is_empty()
        {
            emit_response_output_delta(
                &text,
                &mut output_text,
                on_delta,
                emitted_reasoning_trace,
                &mut emitted_answer_header,
            );
        }
        if !output_text.is_empty() && response.get("output_text").is_none() {
            response["output_text"] = Value::String(output_text);
        }
        return Ok(response);
    }
    for (item_id, arguments) in argument_deltas {
        if let Some(index) = output_index_by_item_id.get(&item_id)
            && let Some(item) = output.get_mut(*index)
        {
            item["arguments"] = Value::String(arguments);
        }
    }
    if !output.is_empty() || !output_text.is_empty() {
        close_reasoning_trace_if_unanswered(
            on_delta,
            emitted_reasoning_trace,
            emitted_answer_header,
        );
        return Ok(json!({
            "output": output,
            "output_text": output_text,
        }));
    }
    close_reasoning_trace_if_unanswered(on_delta, emitted_reasoning_trace, emitted_answer_header);
    if !body_lines.is_empty() {
        return Ok(serde_json::from_str(&body_lines.join("\n"))?);
    }
    anyhow::bail!("openai-sso response stream did not contain a completed response.");
}

pub(super) fn should_request_reasoning_summary(model: &ModelInfo) -> bool {
    model
        .metadata
        .get("reasoning_summary")
        .and_then(Value::as_bool)
        .unwrap_or_else(|| {
            model.provider.contains("openai")
                || model.name.starts_with("gpt-")
                || model.name.starts_with('o')
        })
}

fn handle_response_stream_text_event(
    value: &Value,
    output: &mut String,
    on_delta: &mut dyn FnMut(&str),
    emitted_reasoning_trace: &mut bool,
    emitted_answer_header: &mut bool,
) -> anyhow::Result<()> {
    match value.get("type").and_then(Value::as_str) {
        Some("response.reasoning_summary_text.delta") | Some("response.reasoning_text.delta") => {
            emit_reasoning_trace_delta(
                value.get("delta").and_then(Value::as_str).unwrap_or(""),
                on_delta,
                emitted_reasoning_trace,
            );
            Ok(())
        }
        Some("response.output_text.delta") => {
            emit_response_output_delta(
                value.get("delta").and_then(Value::as_str).unwrap_or(""),
                output,
                on_delta,
                *emitted_reasoning_trace,
                emitted_answer_header,
            );
            Ok(())
        }
        _ => {
            if let Some(delta) = response_event_text(value)? {
                emit_response_output_delta(
                    &delta,
                    output,
                    on_delta,
                    *emitted_reasoning_trace,
                    emitted_answer_header,
                );
            }
            Ok(())
        }
    }
}

fn emit_reasoning_trace_delta(
    _delta: &str,
    _on_delta: &mut dyn FnMut(&str),
    _emitted_reasoning_trace: &mut bool,
) {
    // Provider reasoning/thinking summaries are intentionally hidden from the
    // chat transcript. Keep accepting these stream events so provider streams
    // parse normally, but do not render or persist them as assistant content.
}

fn emit_response_output_delta(
    delta: &str,
    output: &mut String,
    on_delta: &mut dyn FnMut(&str),
    emitted_reasoning_trace: bool,
    emitted_answer_header: &mut bool,
) {
    if delta.is_empty() {
        return;
    }
    if emitted_reasoning_trace && !*emitted_answer_header {
        on_delta("\n```\n\n**Answer**\n\n");
        *emitted_answer_header = true;
    }
    let emitted = append_bounded_provider_text(output, delta);
    if !emitted.is_empty() {
        on_delta(&emitted);
    }
}

fn close_reasoning_trace_if_unanswered(
    on_delta: &mut dyn FnMut(&str),
    emitted_reasoning_trace: bool,
    emitted_answer_header: bool,
) {
    if emitted_reasoning_trace && !emitted_answer_header {
        on_delta("\n```\n");
    }
}

fn response_event_text(value: &Value) -> anyhow::Result<Option<String>> {
    match value.get("type").and_then(Value::as_str) {
        Some("response.output_text.delta") => Ok(value
            .get("delta")
            .and_then(Value::as_str)
            .map(str::to_string)),
        Some("response.failed") => {
            let message = value
                .pointer("/response/error/message")
                .and_then(Value::as_str)
                .unwrap_or("openai-sso response failed.");
            anyhow::bail!("{message}")
        }
        Some("response.completed") | Some("message") => Ok(extract_response_text(value)),
        _ => Ok(extract_response_text(value)),
    }
}

pub(super) fn extract_response_text(value: &Value) -> Option<String> {
    value
        .get("output_text")
        .and_then(Value::as_str)
        .map(str::to_string)
        .or_else(|| {
            value
                .pointer("/choices/0/message/content")
                .and_then(Value::as_str)
                .map(str::to_string)
        })
        .or_else(|| {
            let output = value.get("output")?.as_array()?;
            let parts = output
                .iter()
                .filter_map(|item| item.get("content"))
                .flat_map(|content| {
                    content
                        .as_array()
                        .cloned()
                        .unwrap_or_else(|| vec![content.clone()])
                })
                .filter_map(|part| {
                    part.get("text")
                        .and_then(Value::as_str)
                        .or_else(|| part.as_str())
                        .map(str::to_string)
                })
                .collect::<Vec<_>>();
            (!parts.is_empty()).then(|| parts.join(""))
        })
}
