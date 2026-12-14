use super::*;

impl ProviderAdapter for OpenAICompatibleProviderAdapter {
    fn config(&self) -> &ProviderConfig {
        &self.config
    }

    fn complete(
        &self,
        messages: &[ChatMessage],
        model: &ModelInfo,
        _selected_provider: &str,
    ) -> anyhow::Result<String> {
        if model_uses_images_generations_api(model) {
            let response = self.post_image_generation(messages, model)?;
            return Ok(response.content);
        }
        if openai_compatible_uses_responses_api(&self.config) {
            return self.post_response_streaming(messages, model, &mut |_| {});
        }
        self.post_chat_completion(model, openai_messages(messages), None)
    }

    fn complete_with_usage(
        &self,
        messages: &[ChatMessage],
        model: &ModelInfo,
        _selected_provider: &str,
    ) -> anyhow::Result<ProviderResponse> {
        if model_uses_images_generations_api(model) {
            return self.post_image_generation(messages, model);
        }
        if openai_compatible_uses_responses_api(&self.config) {
            let response =
                self.post_response_stream_json(responses_payload(messages, model), &mut |_| {})?;
            return Ok(responses_provider_response(&response));
        }
        self.post_chat_completion_with_usage(model, openai_messages(messages), None)
    }

    fn complete_with_usage_streaming(
        &self,
        messages: &[ChatMessage],
        model: &ModelInfo,
        selected_provider: &str,
        on_delta: &mut dyn FnMut(&str),
    ) -> anyhow::Result<ProviderResponse> {
        if openai_compatible_uses_responses_api(&self.config) {
            let response =
                self.post_response_stream_json(responses_payload(messages, model), on_delta)?;
            return Ok(responses_provider_response(&response));
        }
        if model_outputs_media(model) {
            let response = self.complete_with_usage(messages, model, selected_provider)?;
            if !response.content.is_empty() {
                on_delta(&response.content);
            }
            return Ok(response);
        }
        self.post_chat_completion_streaming(model, openai_messages(messages), None, on_delta)
            .map(ProviderResponse::new)
    }

    fn complete_envelope(
        &self,
        envelope: &CachedPromptEnvelope,
        model: &ModelInfo,
        _selected_provider: &str,
    ) -> anyhow::Result<String> {
        if openai_compatible_uses_responses_api(&self.config) {
            let message = ChatMessage {
                role: "system".to_string(),
                content: envelope.model_request.prompt.clone(),
                attachments: Vec::new(),
                created_at: chrono::Utc::now(),
            };
            return self.post_response_streaming(&[message], model, &mut |_| {});
        }
        self.post_chat_completion(
            model,
            vec![json!({"role": "system", "content": envelope.model_request.prompt})],
            Some(prompt_cache_metadata(envelope)),
        )
    }

    fn stream_envelope(
        &self,
        envelope: &CachedPromptEnvelope,
        model: &ModelInfo,
        _selected_provider: &str,
        on_delta: &mut dyn FnMut(&str),
    ) -> anyhow::Result<String> {
        if openai_compatible_uses_responses_api(&self.config) {
            let message = ChatMessage {
                role: "user".to_string(),
                content: envelope.model_request.prompt.clone(),
                attachments: Vec::new(),
                created_at: chrono::Utc::now(),
            };
            return self.post_response_streaming(&[message], model, on_delta);
        }
        self.post_chat_completion_streaming(
            model,
            vec![json!({"role": "system", "content": envelope.model_request.prompt})],
            Some(prompt_cache_metadata(envelope)),
            on_delta,
        )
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
        if openai_compatible_uses_responses_api(&self.config) {
            let mut post = |payload: Value| -> anyhow::Result<Value> {
                self.post_response_stream_json(payload, on_delta)
            };
            return responses_tool_loop_streaming(
                messages,
                model,
                tools,
                execute_tool,
                &mut post,
                turn_tool_rounds(model),
            );
        }
        let api_key = optional_provider_env(&self.config)?;
        let base_url = self
            .config
            .base_url
            .as_deref()
            .ok_or_else(|| anyhow::anyhow!("Provider {} has no base_url", self.config.name))?;
        let url = format!("{}/chat/completions", base_url.trim_end_matches('/'));
        let mut post = |payload: Value| -> anyhow::Result<String> {
            let mut request = ureq::post(&url)
                .set("Content-Type", "application/json")
                .set("Accept", "text/event-stream")
                // Do not reuse a provider connection for SSE. A stale pooled
                // connection can surface as an intermittent chunk decoder error.
                .set("Connection", "close");
            if let Some(api_key) = &api_key {
                request = request.set("Authorization", &format!("Bearer {api_key}"));
            }
            read_ureq_stream_body_with_retry(|| {
                send_provider_json(request.clone(), payload.clone(), &self.config.name)
            })
        };
        openai_tool_loop_streaming(
            model,
            messages,
            tools,
            execute_tool,
            &mut post,
            turn_tool_rounds(model),
            on_delta,
        )
    }
}

impl OpenAICompatibleProviderAdapter {
    fn post_image_generation(
        &self,
        messages: &[ChatMessage],
        model: &ModelInfo,
    ) -> anyhow::Result<ProviderResponse> {
        let api_key = optional_provider_env(&self.config)?;
        let base_url = self
            .config
            .base_url
            .as_deref()
            .ok_or_else(|| anyhow::anyhow!("Provider {} has no base_url", self.config.name))?;
        let url = format!("{}/images/generations", base_url.trim_end_matches('/'));
        let payload = image_generation_payload(messages, model, &self.config)?;
        let mut request = ureq::post(&url)
            .set("Content-Type", "application/json")
            .set("Accept", "application/json");
        if let Some(api_key) = api_key {
            request = request.set("Authorization", &format!("Bearer {api_key}"));
        }
        let response: Value = read_bounded_json_response(
            send_provider_json(request, payload, &self.config.name)?,
            &self.config.name,
        )?;
        let provider_response = image_generation_provider_response(&response);
        if provider_response.artifacts.is_empty() {
            anyhow::bail!(
                "Provider {} image generation response did not include media artifacts",
                self.config.name
            );
        }
        Ok(provider_response)
    }

    fn post_response_streaming(
        &self,
        messages: &[ChatMessage],
        model: &ModelInfo,
        on_delta: &mut dyn FnMut(&str),
    ) -> anyhow::Result<String> {
        let response =
            self.post_response_stream_json(responses_payload(messages, model), on_delta)?;
        extract_response_text(&response).ok_or_else(|| {
            anyhow::anyhow!(
                "Provider {} response did not include assistant text",
                self.config.name
            )
        })
    }

    fn post_response_stream_json(
        &self,
        payload: Value,
        on_delta: &mut dyn FnMut(&str),
    ) -> anyhow::Result<Value> {
        let api_key = optional_provider_env(&self.config)?;
        let base_url = self
            .config
            .base_url
            .as_deref()
            .ok_or_else(|| anyhow::anyhow!("Provider {} has no base_url", self.config.name))?;
        let url = format!("{}/responses", base_url.trim_end_matches('/'));
        let mut request = ureq::post(&url)
            .set("Content-Type", "application/json")
            .set("Accept", "text/event-stream")
            // Do not reuse a provider connection for SSE. A stale pooled
            // connection can surface as an intermittent chunk decoder error.
            .set("Connection", "close");
        if let Some(api_key) = api_key {
            request = request.set("Authorization", &format!("Bearer {api_key}"));
        }
        stream_ureq_response_with_retry(
            || send_provider_json(request.clone(), payload.clone(), &self.config.name),
            |response, callback| {
                parse_response_sse_value_reader(BufReader::new(response.into_reader()), callback)
            },
            on_delta,
        )
    }

    fn post_chat_completion_streaming(
        &self,
        model: &ModelInfo,
        messages: Vec<Value>,
        metadata: Option<Value>,
        on_delta: &mut dyn FnMut(&str),
    ) -> anyhow::Result<String> {
        let api_key = optional_provider_env(&self.config)?;
        let base_url = self
            .config
            .base_url
            .as_deref()
            .ok_or_else(|| anyhow::anyhow!("Provider {} has no base_url", self.config.name))?;
        let url = format!("{}/chat/completions", base_url.trim_end_matches('/'));
        let mut payload = json!({
            "model": model.name,
            "messages": messages,
            "stream": true
        });
        apply_chat_reasoning_settings(&mut payload, model);
        let store = provider_store_enabled(&self.config);
        if store {
            payload["store"] = json!(true);
        }
        if store && let Some(metadata) = metadata {
            payload["metadata"] = metadata;
        }
        let mut request = ureq::post(&url)
            .set("Content-Type", "application/json")
            .set("Accept", "text/event-stream")
            // Do not reuse a provider connection for SSE. A stale pooled
            // connection can surface as an intermittent chunk decoder error.
            .set("Connection", "close");
        if let Some(api_key) = api_key {
            request = request.set("Authorization", &format!("Bearer {api_key}"));
        }
        stream_ureq_response_with_retry(
            || send_provider_json(request.clone(), payload.clone(), &self.config.name),
            |response, callback| {
                parse_openai_sse_reader(BufReader::new(response.into_reader()), callback)
            },
            on_delta,
        )
    }

    fn post_chat_completion(
        &self,
        model: &ModelInfo,
        messages: Vec<Value>,
        metadata: Option<Value>,
    ) -> anyhow::Result<String> {
        let api_key = optional_provider_env(&self.config)?;
        let base_url = self
            .config
            .base_url
            .as_deref()
            .ok_or_else(|| anyhow::anyhow!("Provider {} has no base_url", self.config.name))?;
        let url = format!("{}/chat/completions", base_url.trim_end_matches('/'));
        let stream = self
            .config
            .metadata
            .get("stream")
            .and_then(Value::as_bool)
            .unwrap_or(true);
        let mut payload = json!({
            "model": model.name,
            "messages": messages,
            "stream": stream
        });
        apply_chat_reasoning_settings(&mut payload, model);
        let store = provider_store_enabled(&self.config);
        if store {
            payload["store"] = json!(true);
        }
        if store && let Some(metadata) = metadata {
            payload["metadata"] = metadata;
        }
        let mut request = ureq::post(&url)
            .set("Content-Type", "application/json")
            .set(
                "Accept",
                if stream {
                    "text/event-stream"
                } else {
                    "application/json"
                },
            );
        if stream {
            request = request.set("Connection", "close");
        }
        if let Some(api_key) = api_key {
            request = request.set("Authorization", &format!("Bearer {api_key}"));
        }
        if stream {
            let body = read_ureq_stream_body_with_retry(|| {
                send_provider_json(request.clone(), payload.clone(), &self.config.name)
            })?;
            parse_openai_sse(&body)
        } else {
            let response = send_provider_json(request, payload, &self.config.name)?;
            let response: Value = read_bounded_json_response(response, &self.config.name)?;
            extract_openai_compatible_text(&response).ok_or_else(|| {
                anyhow::anyhow!(
                    "Provider {} response did not include assistant text",
                    self.config.name
                )
            })
        }
    }

    fn post_chat_completion_with_usage(
        &self,
        model: &ModelInfo,
        messages: Vec<Value>,
        metadata: Option<Value>,
    ) -> anyhow::Result<ProviderResponse> {
        let api_key = optional_provider_env(&self.config)?;
        let base_url = self
            .config
            .base_url
            .as_deref()
            .ok_or_else(|| anyhow::anyhow!("Provider {} has no base_url", self.config.name))?;
        let url = format!("{}/chat/completions", base_url.trim_end_matches('/'));
        let mut payload = json!({
            "model": model.name,
            "messages": messages,
            "stream": false
        });
        apply_chat_reasoning_settings(&mut payload, model);
        let store = provider_store_enabled(&self.config);
        if store {
            payload["store"] = json!(true);
        }
        if store && let Some(metadata) = metadata {
            payload["metadata"] = metadata;
        }
        let mut request = ureq::post(&url)
            .set("Content-Type", "application/json")
            .set("Accept", "application/json");
        if let Some(api_key) = api_key {
            request = request.set("Authorization", &format!("Bearer {api_key}"));
        }
        let response: Value = read_bounded_json_response(
            send_provider_json(request, payload, &self.config.name)?,
            &self.config.name,
        )?;
        let provider_response = openai_compatible_provider_response(&response);
        if provider_response.content.is_empty() && provider_response.artifacts.is_empty() {
            anyhow::bail!(
                "Provider {} response did not include assistant text or media artifacts",
                self.config.name
            );
        }
        Ok(provider_response)
    }
}

impl ProviderAdapter for HBSEOpenAICompatibleProviderAdapter {
    fn config(&self) -> &ProviderConfig {
        &self.config
    }

    fn complete(
        &self,
        messages: &[ChatMessage],
        model: &ModelInfo,
        _selected_provider: &str,
    ) -> anyhow::Result<String> {
        if model_uses_images_generations_api(model) {
            let response = self.post_image_generation(messages, model)?;
            return Ok(response.content);
        }
        if openai_compatible_uses_responses_api(&self.config) {
            return self.post_response_streaming(messages, model, &mut |_| {});
        }
        self.post_chat_completion(model, openai_messages(messages), None)
    }

    fn complete_with_usage(
        &self,
        messages: &[ChatMessage],
        model: &ModelInfo,
        _selected_provider: &str,
    ) -> anyhow::Result<ProviderResponse> {
        if model_uses_images_generations_api(model) {
            return self.post_image_generation(messages, model);
        }
        if openai_compatible_uses_responses_api(&self.config) {
            let response =
                self.post_response_stream_json(responses_payload(messages, model), &mut |_| {})?;
            return Ok(responses_provider_response(&response));
        }
        self.post_chat_completion_with_usage(model, openai_messages(messages), None)
    }

    fn complete_with_usage_streaming(
        &self,
        messages: &[ChatMessage],
        model: &ModelInfo,
        selected_provider: &str,
        on_delta: &mut dyn FnMut(&str),
    ) -> anyhow::Result<ProviderResponse> {
        if openai_compatible_uses_responses_api(&self.config) {
            let response =
                self.post_response_stream_json(responses_payload(messages, model), on_delta)?;
            return Ok(responses_provider_response(&response));
        }
        if model_outputs_media(model) {
            let response = self.complete_with_usage(messages, model, selected_provider)?;
            if !response.content.is_empty() {
                on_delta(&response.content);
            }
            return Ok(response);
        }
        self.post_chat_completion_streaming(model, openai_messages(messages), None, on_delta)
            .map(ProviderResponse::new)
    }

    fn complete_envelope(
        &self,
        envelope: &CachedPromptEnvelope,
        model: &ModelInfo,
        _selected_provider: &str,
    ) -> anyhow::Result<String> {
        if openai_compatible_uses_responses_api(&self.config) {
            let message = ChatMessage {
                role: "system".to_string(),
                content: envelope.model_request.prompt.clone(),
                attachments: Vec::new(),
                created_at: chrono::Utc::now(),
            };
            return self.post_response_streaming(&[message], model, &mut |_| {});
        }
        self.post_chat_completion(
            model,
            vec![json!({"role": "system", "content": envelope.model_request.prompt})],
            Some(prompt_cache_metadata(envelope)),
        )
    }

    fn stream_envelope(
        &self,
        envelope: &CachedPromptEnvelope,
        model: &ModelInfo,
        _selected_provider: &str,
        on_delta: &mut dyn FnMut(&str),
    ) -> anyhow::Result<String> {
        if openai_compatible_uses_responses_api(&self.config) {
            let message = ChatMessage {
                role: "user".to_string(),
                content: envelope.model_request.prompt.clone(),
                attachments: Vec::new(),
                created_at: chrono::Utc::now(),
            };
            return self.post_response_streaming(&[message], model, on_delta);
        }
        self.post_chat_completion_streaming(
            model,
            vec![json!({"role": "system", "content": envelope.model_request.prompt})],
            Some(prompt_cache_metadata(envelope)),
            on_delta,
        )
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
        if openai_compatible_uses_responses_api(&self.config) {
            let mut post = |payload: Value| -> anyhow::Result<Value> {
                self.post_response_stream_json(payload, on_delta)
            };
            return responses_tool_loop_streaming(
                messages,
                model,
                tools,
                execute_tool,
                &mut post,
                turn_tool_rounds(model),
            );
        }
        let mut post = |payload: Value| -> anyhow::Result<String> {
            let response = hbse_provider_http(
                &self.config,
                "text/event-stream",
                serde_json::to_string(&payload)?,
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
            Ok(body)
        };
        openai_tool_loop_streaming(
            model,
            messages,
            tools,
            execute_tool,
            &mut post,
            turn_tool_rounds(model),
            on_delta,
        )
    }
}

impl HBSEOpenAICompatibleProviderAdapter {
    fn post_image_generation(
        &self,
        messages: &[ChatMessage],
        model: &ModelInfo,
    ) -> anyhow::Result<ProviderResponse> {
        let base_url = self
            .config
            .base_url
            .as_deref()
            .ok_or_else(|| anyhow::anyhow!("Provider {} has no base_url", self.config.name))?;
        let payload = image_generation_payload(messages, model, &self.config)?;
        let response = hbse_provider_http_with_url_and_purpose(
            &self.config,
            &format!("{}/images/generations", base_url.trim_end_matches('/')),
            "application/json",
            serde_json::to_string(&payload)?,
            self.config
                .metadata
                .get("hbse_image_generation_purpose")
                .and_then(Value::as_str)
                .or(Some("model.image_generation")),
        )?;
        let value = provider_http_json_body(&self.config.name, response)?;
        let provider_response = image_generation_provider_response(&value);
        if provider_response.artifacts.is_empty() {
            anyhow::bail!(
                "Provider {} image generation response did not include media artifacts",
                self.config.name
            );
        }
        Ok(provider_response)
    }

    fn post_response_streaming(
        &self,
        messages: &[ChatMessage],
        model: &ModelInfo,
        on_delta: &mut dyn FnMut(&str),
    ) -> anyhow::Result<String> {
        let response =
            self.post_response_stream_json(responses_payload(messages, model), on_delta)?;
        extract_response_text(&response).ok_or_else(|| {
            anyhow::anyhow!(
                "Provider {} response did not include assistant text",
                self.config.name
            )
        })
    }

    fn post_response_stream_json(
        &self,
        payload: Value,
        on_delta: &mut dyn FnMut(&str),
    ) -> anyhow::Result<Value> {
        let base_url = self
            .config
            .base_url
            .as_deref()
            .ok_or_else(|| anyhow::anyhow!("Provider {} has no base_url", self.config.name))?;
        let response = hbse_provider_http_with_url(
            &self.config,
            &format!("{}/responses", base_url.trim_end_matches('/')),
            "text/event-stream",
            serde_json::to_string(&payload)?,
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
        parse_response_sse_value(&body, on_delta)
    }

    fn post_chat_completion_streaming(
        &self,
        model: &ModelInfo,
        messages: Vec<Value>,
        metadata: Option<Value>,
        on_delta: &mut dyn FnMut(&str),
    ) -> anyhow::Result<String> {
        let base_url = self
            .config
            .base_url
            .as_deref()
            .ok_or_else(|| anyhow::anyhow!("Provider {} has no base_url", self.config.name))?;
        let mut payload = json!({
            "model": model.name,
            "messages": messages,
            "stream": true,
        });
        apply_chat_reasoning_settings(&mut payload, model);
        let store = provider_store_enabled(&self.config);
        if store {
            payload["store"] = json!(true);
        }
        if store && let Some(metadata) = metadata {
            payload["metadata"] = metadata;
        }
        let response = hbse_provider_http_with_url(
            &self.config,
            &format!("{}/chat/completions", base_url.trim_end_matches('/')),
            "text/event-stream",
            serde_json::to_string(&payload)?,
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
        parse_openai_sse_with_callback(&body, on_delta)
    }

    fn post_chat_completion(
        &self,
        model: &ModelInfo,
        messages: Vec<Value>,
        metadata: Option<Value>,
    ) -> anyhow::Result<String> {
        let base_url = self
            .config
            .base_url
            .as_deref()
            .ok_or_else(|| anyhow::anyhow!("Provider {} has no base_url", self.config.name))?;
        let stream = self
            .config
            .metadata
            .get("stream")
            .and_then(Value::as_bool)
            .unwrap_or(true);
        let mut payload = json!({
            "model": model.name,
            "messages": messages,
            "stream": stream,
        });
        apply_chat_reasoning_settings(&mut payload, model);
        let store = provider_store_enabled(&self.config);
        if store {
            payload["store"] = json!(true);
        }
        if store && let Some(metadata) = metadata {
            payload["metadata"] = metadata;
        }
        let response = hbse_provider_http_with_url(
            &self.config,
            &format!("{}/chat/completions", base_url.trim_end_matches('/')),
            if stream {
                "text/event-stream"
            } else {
                "application/json"
            },
            serde_json::to_string(&payload)?,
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
        if stream {
            parse_openai_sse(&body)
        } else {
            let value: Value = serde_json::from_str(&body)?;
            extract_openai_compatible_text(&value).ok_or_else(|| {
                anyhow::anyhow!(
                    "Provider {} response did not include assistant text",
                    self.config.name
                )
            })
        }
    }

    fn post_chat_completion_with_usage(
        &self,
        model: &ModelInfo,
        messages: Vec<Value>,
        metadata: Option<Value>,
    ) -> anyhow::Result<ProviderResponse> {
        let base_url = self
            .config
            .base_url
            .as_deref()
            .ok_or_else(|| anyhow::anyhow!("Provider {} has no base_url", self.config.name))?;
        let mut payload = json!({
            "model": model.name,
            "messages": messages,
            "stream": false,
        });
        apply_chat_reasoning_settings(&mut payload, model);
        let store = provider_store_enabled(&self.config);
        if store {
            payload["store"] = json!(true);
        }
        if store && let Some(metadata) = metadata {
            payload["metadata"] = metadata;
        }
        let response = hbse_provider_http_with_url(
            &self.config,
            &format!("{}/chat/completions", base_url.trim_end_matches('/')),
            "application/json",
            serde_json::to_string(&payload)?,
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
        let value: Value = serde_json::from_str(&body)?;
        let provider_response = openai_compatible_provider_response(&value);
        if provider_response.content.is_empty() && provider_response.artifacts.is_empty() {
            anyhow::bail!(
                "Provider {} response did not include assistant text or media artifacts",
                self.config.name
            );
        }
        Ok(provider_response)
    }
}

impl ProviderAdapter for HBSEAzureOpenAIProviderAdapter {
    fn config(&self) -> &ProviderConfig {
        &self.config
    }

    fn complete(
        &self,
        messages: &[ChatMessage],
        model: &ModelInfo,
        _selected_provider: &str,
    ) -> anyhow::Result<String> {
        self.post_chat_completion(model, openai_messages(messages), None)
    }

    fn complete_envelope(
        &self,
        envelope: &CachedPromptEnvelope,
        model: &ModelInfo,
        _selected_provider: &str,
    ) -> anyhow::Result<String> {
        self.post_chat_completion(
            model,
            vec![json!({"role": "system", "content": envelope.model_request.prompt})],
            Some(prompt_cache_metadata(envelope)),
        )
    }

    fn stream_envelope(
        &self,
        envelope: &CachedPromptEnvelope,
        model: &ModelInfo,
        _selected_provider: &str,
        on_delta: &mut dyn FnMut(&str),
    ) -> anyhow::Result<String> {
        let response = self.post_chat_completion(
            model,
            vec![json!({"role": "system", "content": envelope.model_request.prompt})],
            Some(prompt_cache_metadata(envelope)),
        )?;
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
        let mut post = |payload: Value| -> anyhow::Result<String> {
            let response = hbse_provider_http_with_url_and_headers(
                &self.config,
                &azure_chat_completions_url(&self.config, model)?,
                "text/event-stream",
                serde_json::to_string(&payload)?,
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
            Ok(body)
        };
        openai_tool_loop_streaming(
            model,
            messages,
            tools,
            execute_tool,
            &mut post,
            turn_tool_rounds(model),
            on_delta,
        )
    }
}

impl HBSEAzureOpenAIProviderAdapter {
    fn post_chat_completion(
        &self,
        model: &ModelInfo,
        messages: Vec<Value>,
        metadata: Option<Value>,
    ) -> anyhow::Result<String> {
        let stream = self
            .config
            .metadata
            .get("stream")
            .and_then(Value::as_bool)
            .unwrap_or(true);
        let mut payload = json!({
            "messages": messages,
            "stream": stream,
        });
        apply_chat_reasoning_settings(&mut payload, model);
        let store = provider_store_enabled(&self.config);
        if store {
            payload["store"] = json!(true);
        }
        if store && let Some(metadata) = metadata {
            payload["metadata"] = metadata;
        }
        let response = hbse_provider_http_with_url_and_headers(
            &self.config,
            &azure_chat_completions_url(&self.config, model)?,
            if stream {
                "text/event-stream"
            } else {
                "application/json"
            },
            serde_json::to_string(&payload)?,
            json!({
                "Content-Type": "application/json",
                "Accept": if stream { "text/event-stream" } else { "application/json" },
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
        if stream {
            parse_openai_sse(&body)
        } else {
            let value: Value = serde_json::from_str(&body)?;
            extract_openai_compatible_text(&value).ok_or_else(|| {
                anyhow::anyhow!(
                    "Provider {} response did not include assistant text",
                    self.config.name
                )
            })
        }
    }
}

fn azure_chat_completions_url(
    config: &ProviderConfig,
    model: &ModelInfo,
) -> anyhow::Result<String> {
    let endpoint = config
        .base_url
        .as_deref()
        .or_else(|| {
            config
                .metadata
                .get("azure_endpoint")
                .and_then(Value::as_str)
        })
        .ok_or_else(|| anyhow::anyhow!("Provider {} has no Azure endpoint/base_url", config.name))?
        .trim_end_matches('/');
    let deployment = config
        .metadata
        .get("azure_deployment")
        .and_then(Value::as_str)
        .unwrap_or_else(|| model.name.strip_prefix("azure:").unwrap_or(&model.name));
    let api_version = config
        .metadata
        .get("api_version")
        .or_else(|| config.metadata.get("azure_api_version"))
        .and_then(Value::as_str)
        .unwrap_or("2024-10-21");
    Ok(format!(
        "{endpoint}/openai/deployments/{deployment}/chat/completions?api-version={api_version}"
    ))
}

pub(super) fn openai_messages(messages: &[ChatMessage]) -> Vec<Value> {
    messages
        .iter()
        .map(|message| {
            let role = if matches!(message.role.as_str(), "system" | "user" | "assistant") {
                message.role.as_str()
            } else {
                "user"
            };
            if message.attachments.is_empty() {
                return json!({"role": role, "content": message.content});
            }
            let mut content = vec![json!({
                "type": "text",
                "text": text_with_attachment_refs(message),
            })];
            for attachment in &message.attachments {
                if attachment.kind == "image"
                    && let Ok(url) = data_url(&attachment.path, attachment.mime_type.as_deref())
                {
                    content.push(json!({
                        "type": "image_url",
                        "image_url": {"url": url},
                    }));
                }
            }
            json!({"role": role, "content": content})
        })
        .collect()
}

fn extract_openai_compatible_text(response: &Value) -> Option<String> {
    openai_compatible_text_parts(response)
        .map(|parts| parts.join(""))
        .filter(|text| !text.is_empty())
}

pub(super) fn openai_compatible_provider_response(response: &Value) -> ProviderResponse {
    ProviderResponse {
        content: openai_compatible_text_parts(response)
            .map(|parts| parts.join(""))
            .unwrap_or_default(),
        usage: extract_provider_usage(response),
        artifacts: extract_generated_artifacts(response),
    }
}

pub(super) fn responses_provider_response(response: &Value) -> ProviderResponse {
    ProviderResponse {
        content: extract_response_text(response).unwrap_or_default(),
        usage: extract_provider_usage(response),
        artifacts: extract_generated_artifacts(response),
    }
}

fn openai_compatible_text_parts(response: &Value) -> Option<Vec<String>> {
    if let Some(text) = response
        .pointer("/choices/0/message/content")
        .and_then(Value::as_str)
        .or_else(|| response.get("output_text").and_then(Value::as_str))
        .or_else(|| response.pointer("/choices/0/text").and_then(Value::as_str))
    {
        return Some(vec![text.to_string()]);
    }
    let parts = response
        .pointer("/choices/0/message/content")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(text_from_content_part)
        .collect::<Vec<_>>();
    (!parts.is_empty()).then_some(parts)
}

fn text_from_content_part(part: &Value) -> Option<String> {
    part.get("text")
        .and_then(Value::as_str)
        .or_else(|| part.get("output_text").and_then(Value::as_str))
        .or_else(|| part.as_str())
        .map(str::to_string)
}

pub(super) fn parse_openai_sse(text: &str) -> anyhow::Result<String> {
    parse_openai_sse_with_callback(text, &mut |_| {})
}

fn parse_openai_sse_with_callback(
    text: &str,
    on_delta: &mut dyn FnMut(&str),
) -> anyhow::Result<String> {
    parse_openai_sse_reader(BufReader::new(text.as_bytes()), on_delta)
}

pub(super) fn parse_openai_sse_reader<R: BufRead>(
    mut reader: R,
    on_delta: &mut dyn FnMut(&str),
) -> anyhow::Result<String> {
    let mut output = String::new();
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
        let Some(data) = line.strip_prefix("data:") else {
            continue;
        };
        let data = data.trim();
        if data == "[DONE]" {
            break;
        }
        let value: Value = serde_json::from_str(data)?;
        if let Some(message) = provider_error_message(&value) {
            anyhow::bail!(message);
        }
        let delta = value
            .pointer("/choices/0/delta/content")
            .and_then(Value::as_str)
            .or_else(|| value.pointer("/choices/0/text").and_then(Value::as_str))
            .or_else(|| value.get("delta").and_then(Value::as_str))
            .or_else(|| value.get("output_text").and_then(Value::as_str));
        if let Some(delta) = delta {
            let emitted = append_bounded_provider_text(&mut output, delta);
            if !emitted.is_empty() {
                on_delta(&emitted);
            }
        }
    }
    Ok(output)
}

pub fn openai_tool_schema(tool: &Value) -> Value {
    let parameters = tool
        .get("parameters")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    let normalized = if parameters.contains_key("type") {
        normalize_json_schema(&Value::Object(parameters))
    } else {
        json!({
            "type": "object",
            "properties": normalize_tool_properties(
                parameters
                    .get("properties")
                    .and_then(Value::as_object)
                    .unwrap_or(&parameters),
            ),
            "required": parameters.get("required").cloned().unwrap_or_else(|| json!([])),
            "additionalProperties": false,
        })
    };
    json!({
        "type": "function",
        "function": {
            "name": tool.get("name").and_then(Value::as_str).unwrap_or(""),
            "description": tool.get("description").and_then(Value::as_str).unwrap_or(""),
            "parameters": normalized,
        }
    })
}

fn normalize_tool_properties(properties: &Map<String, Value>) -> Value {
    Value::Object(
        properties
            .iter()
            .map(|(key, value)| (key.clone(), normalize_json_schema(value)))
            .collect(),
    )
}

fn normalize_json_schema(value: &Value) -> Value {
    let mut object = match value {
        Value::String(kind) => {
            let mut object = Map::new();
            object.insert("type".to_string(), Value::String(kind.clone()));
            object
        }
        Value::Object(object) => object.clone(),
        _ => Map::new(),
    };
    match object.get("type").and_then(Value::as_str) {
        Some("array") if !object.contains_key("items") => {
            object.insert("items".to_string(), json!({"type": "string"}));
        }
        Some("object") => {
            let properties = object
                .get("properties")
                .and_then(Value::as_object)
                .cloned()
                .unwrap_or_default();
            object.insert(
                "properties".to_string(),
                normalize_tool_properties(&properties),
            );
            object
                .entry("additionalProperties".to_string())
                .or_insert(Value::Bool(false));
        }
        None => {
            object.insert("type".to_string(), Value::String("string".to_string()));
        }
        _ => {}
    }
    Value::Object(object)
}

pub fn openai_tool_loop(
    model: &ModelInfo,
    messages: &[ChatMessage],
    tools: &[Value],
    execute_tool: &mut dyn FnMut(&str, Map<String, Value>) -> String,
    post: &mut dyn FnMut(Value) -> anyhow::Result<Value>,
    max_tool_rounds: usize,
) -> anyhow::Result<String> {
    let mut wire_messages = openai_messages(messages);
    let payload_tools = tools.iter().map(openai_tool_schema).collect::<Vec<_>>();
    let mut observations = Vec::<(String, String)>::new();
    for _ in 0..max_tool_rounds {
        let mut payload = json!({
            "model": model.name,
            "messages": wire_messages,
            "stream": false,
            "tools": payload_tools,
            "tool_choice": "auto",
            "parallel_tool_calls": true,
        });
        apply_chat_reasoning_settings(&mut payload, model);
        enforce_openai_payload_budget(model, &payload)?;
        let data = post(payload)?;
        let message = data
            .pointer("/choices/0/message")
            .cloned()
            .unwrap_or_default();
        let tool_calls = message
            .get("tool_calls")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let content = message
            .get("content")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        if tool_calls.is_empty() {
            return Ok(content);
        }
        wire_messages.push(json!({
            "role": "assistant",
            "content": content,
            "tool_calls": tool_calls,
        }));
        for (index, tool_call) in tool_calls.into_iter().enumerate() {
            let name = tool_call
                .pointer("/function/name")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let args = parse_tool_arguments(tool_call.pointer("/function/arguments"));
            let tool_call_id = tool_call.get("id").cloned().unwrap_or(Value::Null);
            let result = execute_tool_call_for_model(
                &name,
                args,
                index,
                execute_tool,
                &mut observations,
                |result| {
                    compact_model_observation_for_openai_tool_loop(
                        model,
                        &wire_messages,
                        &payload_tools,
                        tool_call_id,
                        &name,
                        result,
                        false,
                    )
                },
            )?;
            wire_messages.push(json!({
                "role": "tool",
                "tool_call_id": tool_call.get("id").cloned().unwrap_or(Value::Null),
                "name": name,
                "content": result,
            }));
        }
    }
    tool_round_limit_result(&observations, max_tool_rounds)
}

pub fn openai_tool_loop_streaming(
    model: &ModelInfo,
    messages: &[ChatMessage],
    tools: &[Value],
    execute_tool: &mut dyn FnMut(&str, Map<String, Value>) -> String,
    post_stream: &mut dyn FnMut(Value) -> anyhow::Result<String>,
    max_tool_rounds: usize,
    on_delta: &mut dyn FnMut(&str),
) -> anyhow::Result<String> {
    let mut wire_messages = openai_messages(messages);
    let payload_tools = tools.iter().map(openai_tool_schema).collect::<Vec<_>>();
    let mut observations = Vec::<(String, String)>::new();
    for _ in 0..max_tool_rounds {
        let mut payload = json!({
            "model": model.name,
            "messages": wire_messages,
            "stream": true,
            "tools": payload_tools,
            "tool_choice": "auto",
            "parallel_tool_calls": true,
        });
        apply_chat_reasoning_settings(&mut payload, model);
        enforce_openai_payload_budget(model, &payload)?;
        let body = post_stream(payload)?;
        let (content, tool_calls) = parse_openai_tool_sse_with_callback(&body, on_delta)?;
        if tool_calls.is_empty() {
            return Ok(content);
        }
        wire_messages.push(json!({
            "role": "assistant",
            "content": content,
            "tool_calls": tool_calls,
        }));
        for (index, tool_call) in tool_calls.into_iter().enumerate() {
            let name = tool_call
                .pointer("/function/name")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let args = parse_tool_arguments(tool_call.pointer("/function/arguments"));
            let tool_call_id = tool_call.get("id").cloned().unwrap_or(Value::Null);
            let result = execute_tool_call_for_model(
                &name,
                args,
                index,
                execute_tool,
                &mut observations,
                |result| {
                    compact_model_observation_for_openai_tool_loop(
                        model,
                        &wire_messages,
                        &payload_tools,
                        tool_call_id,
                        &name,
                        result,
                        true,
                    )
                },
            )?;
            wire_messages.push(json!({
                "role": "tool",
                "tool_call_id": tool_call.get("id").cloned().unwrap_or(Value::Null),
                "name": name,
                "content": result,
            }));
        }
    }
    let result = tool_round_limit_result(&observations, max_tool_rounds)?;
    on_delta(&result);
    Ok(result)
}

#[derive(Default)]
struct OpenAiToolCallPart {
    id: String,
    name: String,
    arguments: String,
}

fn parse_openai_tool_sse_with_callback(
    text: &str,
    on_delta: &mut dyn FnMut(&str),
) -> anyhow::Result<(String, Vec<Value>)> {
    let mut output = String::new();
    let mut calls = std::collections::BTreeMap::<usize, OpenAiToolCallPart>::new();
    for line in text.lines() {
        let line = line.trim();
        let Some(data) = line.strip_prefix("data:") else {
            continue;
        };
        let data = data.trim();
        if data == "[DONE]" {
            break;
        }
        let value: Value = serde_json::from_str(data)?;
        let Some(delta) = value.pointer("/choices/0/delta") else {
            continue;
        };
        if let Some(content) = delta.get("content").and_then(Value::as_str)
            && !content.is_empty()
        {
            let emitted = append_bounded_provider_text(&mut output, content);
            if !emitted.is_empty() {
                on_delta(&emitted);
            }
        }
        for item in delta
            .get("tool_calls")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            let index = item.get("index").and_then(Value::as_u64).unwrap_or(0) as usize;
            let part = calls.entry(index).or_default();
            if let Some(id) = item.get("id").and_then(Value::as_str) {
                part.id = id.to_string();
            }
            if let Some(name) = item.pointer("/function/name").and_then(Value::as_str) {
                part.name.push_str(name);
            }
            if let Some(arguments) = item.pointer("/function/arguments").and_then(Value::as_str) {
                part.arguments.push_str(arguments);
                part.arguments = crate::core::truncate_utf8_middle(
                    &part.arguments,
                    64 * 1024,
                    "provider tool arguments",
                );
            }
        }
    }
    let tool_calls = calls
        .into_values()
        .filter(|part| !part.name.is_empty())
        .map(|part| {
            json!({
                "id": if part.id.is_empty() { "call".to_string() } else { part.id },
                "type": "function",
                "function": {
                    "name": part.name,
                    "arguments": part.arguments,
                }
            })
        })
        .collect();
    Ok((output, tool_calls))
}
