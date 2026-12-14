use super::*;

pub struct ConversationRunner<P: ProviderAdapter> {
    pub provider: P,
    pub models: crate::core::ModelRegistry,
    pub tools: Option<ToolRegistry>,
    pub tool_executor: Option<ToolExecutor>,
    pub event_sink: Option<Arc<dyn Fn(ProviderRunEvent) + Send + Sync>>,
    pub cancel_token: Option<Arc<AtomicBool>>,
    pub steering_rx: Option<Receiver<String>>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ProviderRunEvent {
    Activity(String),
    ApprovalRequired {
        request: ControlRequest<ApprovalControlPayload>,
    },
    ToolStart {
        name: String,
        args: String,
    },
    ToolOutput {
        name: String,
        stream: String,
        chunk: String,
        truncated: bool,
    },
    ToolEnd {
        name: String,
        ok: bool,
        summary: String,
        detail: Option<String>,
    },
}

impl serde::Serialize for ProviderRunEvent {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        use serde::ser::SerializeMap;
        match self {
            ProviderRunEvent::Activity(activity) => {
                let mut map = serializer.serialize_map(Some(2))?;
                map.serialize_entry("kind", "activity")?;
                map.serialize_entry("activity", activity)?;
                map.end()
            }
            ProviderRunEvent::ApprovalRequired { request } => {
                let mut map = serializer.serialize_map(Some(6))?;
                map.serialize_entry("kind", "approval_required")?;
                map.serialize_entry("request_id", &request.request_id)?;
                map.serialize_entry("subtype", &request.subtype)?;
                map.serialize_entry("approval_id", &request.payload.approval_id)?;
                map.serialize_entry("tool_name", &request.payload.tool_name)?;
                map.serialize_entry("risk_label", &request.payload.risk_label)?;
                map.end()
            }
            ProviderRunEvent::ToolStart { name, args } => {
                let mut map = serializer.serialize_map(Some(3))?;
                map.serialize_entry("kind", "tool_start")?;
                map.serialize_entry("name", name)?;
                map.serialize_entry("args", args)?;
                map.end()
            }
            ProviderRunEvent::ToolOutput {
                name,
                stream,
                chunk,
                truncated,
            } => {
                let mut map = serializer.serialize_map(Some(5))?;
                map.serialize_entry("kind", "tool_output")?;
                map.serialize_entry("name", name)?;
                map.serialize_entry("stream", stream)?;
                map.serialize_entry("chunk", chunk)?;
                map.serialize_entry("truncated", truncated)?;
                map.end()
            }
            ProviderRunEvent::ToolEnd {
                name,
                ok,
                summary,
                detail,
            } => {
                let mut map = serializer.serialize_map(Some(5))?;
                map.serialize_entry("kind", "tool_end")?;
                map.serialize_entry("name", name)?;
                map.serialize_entry("ok", ok)?;
                map.serialize_entry("summary", summary)?;
                map.serialize_entry("detail", detail)?;
                map.end()
            }
        }
    }
}

fn approval_required_observation(observation: &Observation) -> bool {
    observation.error.as_deref() == Some("ApprovalRequired")
        || observation.content.contains("approval_id=")
        || observation
            .content
            .contains("Risky tool requires permission:")
}

fn approval_id_from_observation(observation: &Observation) -> Option<String> {
    let content = observation.content.split_once("approval_id=")?.1;
    Some(
        content
            .split(|ch: char| ch.is_whitespace() || ch == ';' || ch == ',' || ch == ')')
            .next()
            .unwrap_or_default()
            .trim()
            .to_string(),
    )
    .filter(|id| !id.is_empty())
}

fn approval_control_request_from_pending(
    executor: &ToolExecutor,
    run_id: &str,
    approval_id: &str,
) -> Option<ControlRequest<ApprovalControlPayload>> {
    executor
        .guardrails
        .approvals
        .pending()
        .get(approval_id)
        .cloned()
        .map(|request| ControlRequest::approval(run_id.to_string(), request, None))
}

fn wait_for_tool_approval(
    executor: &mut ToolExecutor,
    name: &str,
    args: &Map<String, Value>,
    approval_id: &str,
    cancel_token: Option<&Arc<AtomicBool>>,
) -> anyhow::Result<()> {
    if executor.guardrails.policy.bypass_approvals_and_sandbox {
        return Ok(());
    }
    loop {
        if cancel_token
            .map(|token| token.load(Ordering::SeqCst))
            .unwrap_or(false)
        {
            anyhow::bail!("Cancelled");
        }
        match executor
            .guardrails
            .approvals
            .resolution(approval_id, name, args)
        {
            ApprovalResolution::Approved => return Ok(()),
            ApprovalResolution::Denied => {
                anyhow::bail!("Tool approval denied; approval_id={approval_id}")
            }
            ApprovalResolution::Missing => {
                anyhow::bail!("Tool approval is no longer pending; approval_id={approval_id}")
            }
            ApprovalResolution::Pending => thread::sleep(Duration::from_millis(200)),
        }
    }
}

fn drain_steering_messages(
    steering_rx: &Option<Receiver<String>>,
    session: &mut SessionState,
) -> Vec<String> {
    let Some(receiver) = steering_rx else {
        return Vec::new();
    };
    let mut messages = Vec::new();
    while let Ok(message) = receiver.try_recv() {
        let message = message.trim().to_string();
        if message.is_empty() {
            continue;
        }
        session.messages.push(ChatMessage {
            role: "user".to_string(),
            content: format!("[mid-run steering] {message}"),
            attachments: Vec::new(),
            created_at: chrono::Utc::now(),
        });
        messages.push(message);
    }
    messages
}

fn inject_steering_into_observation(
    steering_rx: &Option<Receiver<String>>,
    session: &mut SessionState,
    observation: String,
) -> String {
    let steering = drain_steering_messages(steering_rx, session);
    if steering.is_empty() {
        return observation;
    }
    let steering = steering
        .into_iter()
        .map(|message| format!("- {message}"))
        .collect::<Vec<_>>()
        .join(
            "
",
        );
    format!(
        "{observation}

[User steering received while you were running; adjust your next step accordingly.]
{steering}"
    )
}

impl<P: ProviderAdapter> ConversationRunner<P> {
    pub fn send(&mut self, session: &mut SessionState, content: &str) -> anyhow::Result<String> {
        self.send_with_context(session, content, None)
    }

    pub fn imagine(&mut self, session: &mut SessionState, prompt: &str) -> anyhow::Result<String> {
        let prompt = prompt.trim();
        if prompt.is_empty() {
            anyhow::bail!("Usage: /imagine <image prompt>");
        }
        session.messages.push(ChatMessage {
            role: "user".to_string(),
            content: format!("/imagine {prompt}"),
            attachments: std::mem::take(&mut session.pending_attachments),
            created_at: chrono::Utc::now(),
        });
        session.status = "streaming".to_string();
        session.activity = "generating image".to_string();
        let catalog_model = self
            .models
            .lookup(&session.current_provider, &session.current_model)
            .ok_or_else(|| anyhow::anyhow!("Unknown model: {}", session.current_model))?;
        if !self
            .models
            .is_model_allowed_for_provider(catalog_model, &session.current_provider)
        {
            session.current_provider = catalog_model.provider.clone();
        }
        if let Some(limit) = catalog_model.context_window {
            session.context_limit = limit;
        }
        let mut model = model_with_session_reasoning(catalog_model, session);
        model
            .metadata
            .insert("output_media".to_string(), json!(true));
        model
            .metadata
            .insert("images_generations_api".to_string(), json!(true));
        let provider_messages = vec![ChatMessage {
            role: "user".to_string(),
            content: prompt.to_string(),
            attachments: session
                .messages
                .last()
                .map(|message| message.attachments.clone())
                .unwrap_or_default(),
            created_at: chrono::Utc::now(),
        }];
        let started = Instant::now();
        let provider_response = self.provider.complete_with_usage(
            &provider_messages,
            &model,
            &session.current_provider,
        )?;
        let saved_artifacts = save_generated_artifacts(session, &provider_response.artifacts)?;
        let response =
            response_with_generated_artifact_notice(provider_response.content, &saved_artifacts);
        update_session_token_usage(
            session,
            model.name.as_str(),
            prompt,
            &response,
            provider_response.usage,
        );
        session.messages.push(ChatMessage {
            role: "assistant".to_string(),
            content: response.clone(),
            attachments: saved_artifacts,
            created_at: chrono::Utc::now(),
        });
        session.last_latency_ms = started.elapsed().as_millis() as u64;
        session.status = "ready".to_string();
        session.activity.clear();
        Ok(response)
    }

    pub fn send_with_context(
        &mut self,
        session: &mut SessionState,
        content: &str,
        prepared_context: Option<String>,
    ) -> anyhow::Result<String> {
        session.messages.push(ChatMessage {
            role: "user".to_string(),
            content: content.to_string(),
            attachments: std::mem::take(&mut session.pending_attachments),
            created_at: chrono::Utc::now(),
        });
        session.status = "streaming".to_string();
        session.activity = "thinking through the request".to_string();
        let catalog_model = self
            .models
            .lookup(&session.current_provider, &session.current_model)
            .ok_or_else(|| anyhow::anyhow!("Unknown model: {}", session.current_model))?;
        if !self
            .models
            .is_model_allowed_for_provider(catalog_model, &session.current_provider)
        {
            session.current_provider = catalog_model.provider.clone();
        }
        if let Some(limit) = catalog_model.context_window {
            session.context_limit = limit;
        }
        let model = model_with_session_reasoning(catalog_model, session);
        let model = &model;
        if let Some(decision) =
            automatically_compact_session_history(session, model, &session.system_prompt.clone())?
        {
            session.activity = "automatically compacted session context".to_string();
            self.emit_event(ProviderRunEvent::Activity(format!(
                "automatically compacted session context at {:.1}% usage",
                decision.percentage
            )));
        }
        let mut provider_messages = session_conversation_messages(session);
        if !session.system_prompt.is_empty() {
            provider_messages.insert(
                0,
                ChatMessage {
                    role: "system".to_string(),
                    content: session.system_prompt.clone(),
                    attachments: Vec::new(),
                    created_at: chrono::Utc::now(),
                },
            );
        }
        if let Some(prepared_context) = prepared_context.filter(|text| !text.trim().is_empty()) {
            let insertion_index = if session.system_prompt.is_empty() {
                0
            } else {
                1
            };
            provider_messages.insert(
                insertion_index,
                ChatMessage {
                    role: "system".to_string(),
                    content: prepared_context,
                    attachments: Vec::new(),
                    created_at: chrono::Utc::now(),
                },
            );
        }
        let (repaired_messages, budget_decision, repaired) =
            trim_chat_messages_to_provider_budget(provider_messages, model)?;
        provider_messages = repaired_messages;
        if repaired {
            session.activity = "compacted provider context before send".to_string();
            self.emit_event(ProviderRunEvent::Activity(format!(
                "compacted provider context before send: action={} usage={:.1}% remaining={}",
                budget_decision.action.as_str(),
                budget_decision.percentage,
                budget_decision
                    .remaining_tokens
                    .map(|tokens| tokens.to_string())
                    .unwrap_or_else(|| "unknown".to_string())
            )));
        }
        if budget_decision.action == ContextBudgetAction::Block {
            anyhow::bail!(
                "Vegvisir blocked provider send after context repair: estimated context usage remains {:.1}% of the active model budget. {}",
                budget_decision.percentage,
                budget_decision.warnings.join(" ")
            );
        }
        let started = Instant::now();
        let event_sink = self.event_sink.clone();
        let provider_response = if self
            .provider
            .supports_tool_calls(model, &session.current_provider)
            && self.tools.is_some()
            && !model_outputs_media(model)
            && let Some(executor) = self.tool_executor.as_mut()
        {
            session.activity = "thinking through tool use".to_string();
            let tools = self
                .tools
                .as_ref()
                .map(ToolRegistry::schemas)
                .unwrap_or_default();
            let session_id = session.session_id.clone();
            let current_provider = session.current_provider.clone();
            let steering_rx = self.steering_rx.take();
            let mut approval_required = None::<String>;
            let mut execute_tool = |name: &str, args: Map<String, Value>| -> String {
                session.activity = format!("using tool {name}");
                let tool_output_sink = command_output_provider_sink(&event_sink, name);
                let mut observation =
                    with_command_output_sink(Some(tool_output_sink.clone()), || {
                        executor.execute(ToolCall {
                            name: name.to_string(),
                            args: args.clone(),
                        })
                    });
                if approval_required_observation(&observation) {
                    approval_required = Some(observation.content.clone());
                    if let Some(approval_id) = approval_id_from_observation(&observation)
                        && self.cancel_token.is_some()
                    {
                        if let Some(request) = approval_control_request_from_pending(
                            executor,
                            &session_id,
                            &approval_id,
                        ) {
                            emit_provider_event(
                                &event_sink,
                                ProviderRunEvent::ApprovalRequired { request },
                            );
                        }
                        session.activity = format!("waiting for approval {approval_id}");
                        match wait_for_tool_approval(
                            executor,
                            name,
                            &args,
                            &approval_id,
                            self.cancel_token.as_ref(),
                        ) {
                            Ok(()) => {
                                session.activity = format!("using approved tool {name}");
                                observation = with_command_output_sink(
                                    Some(tool_output_sink.clone()),
                                    || {
                                        executor.execute(ToolCall {
                                            name: name.to_string(),
                                            args,
                                        })
                                    },
                                );
                                approval_required = None;
                            }
                            Err(error) => {
                                approval_required = Some(error.to_string());
                                return format!("ApprovalRequired: {error}");
                            }
                        }
                    }
                }
                session.activity = format!("finished tool {name}");
                let observation_text = if observation.ok {
                    observation.content
                } else {
                    format!(
                        "{}: {}",
                        observation.error.unwrap_or_else(|| "ToolError".to_string()),
                        observation.content
                    )
                };
                inject_steering_into_observation(&steering_rx, session, observation_text)
            };
            let _ = session_id;
            let response = self.provider.complete_with_tools_usage(
                &provider_messages,
                model,
                &tools,
                &mut execute_tool,
                &current_provider,
            )?;
            if let Some(message) = approval_required {
                anyhow::bail!("{message}");
            }
            let _ = drain_steering_messages(&steering_rx, session);
            response
        } else {
            self.provider.complete_with_usage(
                &provider_messages,
                model,
                &session.current_provider,
            )?
        };
        let _ = drain_steering_messages(&self.steering_rx, session);
        let saved_artifacts = save_generated_artifacts(session, &provider_response.artifacts)?;
        let response =
            response_with_generated_artifact_notice(provider_response.content, &saved_artifacts);
        update_session_token_usage(
            session,
            model.name.as_str(),
            content,
            &response,
            provider_response.usage,
        );
        session.messages.push(ChatMessage {
            role: "assistant".to_string(),
            content: response.clone(),
            attachments: saved_artifacts,
            created_at: chrono::Utc::now(),
        });
        session.last_latency_ms = started.elapsed().as_millis() as u64;
        session.status = "ready".to_string();
        session.activity.clear();
        Ok(response)
    }

    pub fn send_with_envelope(
        &mut self,
        session: &mut SessionState,
        content: &str,
        envelope: CachedPromptEnvelope,
    ) -> anyhow::Result<String> {
        self.send_with_envelope_streaming(session, content, envelope, &mut |_| {})
    }

    pub fn send_with_envelope_streaming(
        &mut self,
        session: &mut SessionState,
        content: &str,
        envelope: CachedPromptEnvelope,
        on_delta: &mut dyn FnMut(&str),
    ) -> anyhow::Result<String> {
        session.messages.push(ChatMessage {
            role: "user".to_string(),
            content: content.to_string(),
            attachments: std::mem::take(&mut session.pending_attachments),
            created_at: chrono::Utc::now(),
        });
        session.status = "streaming".to_string();
        session.activity = "using CMS-v2 prepared model request".to_string();
        let catalog_model = self
            .models
            .lookup(&session.current_provider, &session.current_model)
            .ok_or_else(|| anyhow::anyhow!("Unknown model: {}", session.current_model))?;
        if !self
            .models
            .is_model_allowed_for_provider(catalog_model, &session.current_provider)
        {
            session.current_provider = catalog_model.provider.clone();
        }
        if let Some(limit) = catalog_model.context_window {
            session.context_limit = limit;
        }
        let model = model_with_session_reasoning(catalog_model, session);
        let model = &model;
        self.emit_event(ProviderRunEvent::Activity(
            "using CMS-v2 prepared model request".to_string(),
        ));
        let mut envelope = envelope;
        apply_system_prompt_to_envelope(&mut envelope, &session.system_prompt);
        if let Some(decision) =
            automatically_compact_session_history(session, model, &envelope.model_request.prompt)?
        {
            session.activity = "automatically compacted session context".to_string();
            self.emit_event(ProviderRunEvent::Activity(format!(
                "automatically compacted session context at {:.1}% usage",
                decision.percentage
            )));
        }
        let mut provider_messages = session_conversation_messages(session);
        provider_messages.insert(
            0,
            ChatMessage {
                role: "system".to_string(),
                content: envelope.model_request.prompt.clone(),
                attachments: Vec::new(),
                created_at: chrono::Utc::now(),
            },
        );
        let (repaired_messages, budget_decision, repaired) =
            trim_chat_messages_to_provider_budget(provider_messages, model)?;
        provider_messages = repaired_messages;
        if repaired {
            session.activity = "compacted provider context before send".to_string();
            self.emit_event(ProviderRunEvent::Activity(format!(
                "compacted provider context before send: action={} usage={:.1}% remaining={}",
                budget_decision.action.as_str(),
                budget_decision.percentage,
                budget_decision
                    .remaining_tokens
                    .map(|tokens| tokens.to_string())
                    .unwrap_or_else(|| "unknown".to_string())
            )));
        }
        if budget_decision.action == ContextBudgetAction::Block {
            anyhow::bail!(
                "Vegvisir blocked provider send after context repair: estimated context usage remains {:.1}% of the active model budget. {}",
                budget_decision.percentage,
                budget_decision.warnings.join(" ")
            );
        }
        let started = Instant::now();
        let provider_response = if self
            .provider
            .supports_tool_calls(model, &session.current_provider)
            && self.tools.is_some()
            && !model_outputs_media(model)
            && let Some(executor) = self.tool_executor.as_mut()
        {
            session.activity = "thinking through tool use".to_string();
            let event_sink = self.event_sink.clone();
            emit_provider_event(
                &event_sink,
                ProviderRunEvent::Activity("thinking through tool use".to_string()),
            );
            let tools = self
                .tools
                .as_ref()
                .map(ToolRegistry::schemas)
                .unwrap_or_default();
            let session_id = session.session_id.clone();
            let current_provider = session.current_provider.clone();
            let steering_rx = self.steering_rx.take();
            let mut approval_required = None::<String>;
            let mut execute_tool = |name: &str, args: Map<String, Value>| -> String {
                session.activity = format!("using tool {name}");
                emit_provider_event(
                    &event_sink,
                    ProviderRunEvent::ToolStart {
                        name: name.to_string(),
                        args: summarize_tool_args(&args),
                    },
                );
                let tool_output_sink = command_output_provider_sink(&event_sink, name);
                let mut observation =
                    with_command_output_sink(Some(tool_output_sink.clone()), || {
                        executor.execute(ToolCall {
                            name: name.to_string(),
                            args: args.clone(),
                        })
                    });
                if approval_required_observation(&observation) {
                    approval_required = Some(observation.content.clone());
                    if let Some(approval_id) = approval_id_from_observation(&observation)
                        && self.cancel_token.is_some()
                    {
                        if let Some(request) = approval_control_request_from_pending(
                            executor,
                            &session_id,
                            &approval_id,
                        ) {
                            emit_provider_event(
                                &event_sink,
                                ProviderRunEvent::ApprovalRequired { request },
                            );
                        }
                        session.activity = format!("waiting for approval {approval_id}");
                        emit_provider_event(
                            &event_sink,
                            ProviderRunEvent::Activity(format!(
                                "waiting for approval {approval_id}"
                            )),
                        );
                        match wait_for_tool_approval(
                            executor,
                            name,
                            &args,
                            &approval_id,
                            self.cancel_token.as_ref(),
                        ) {
                            Ok(()) => {
                                session.activity = format!("using approved tool {name}");
                                emit_provider_event(
                                    &event_sink,
                                    ProviderRunEvent::Activity(format!(
                                        "using approved tool {name}"
                                    )),
                                );
                                observation = with_command_output_sink(
                                    Some(tool_output_sink.clone()),
                                    || {
                                        executor.execute(ToolCall {
                                            name: name.to_string(),
                                            args,
                                        })
                                    },
                                );
                                approval_required = None;
                            }
                            Err(error) => {
                                approval_required = Some(error.to_string());
                                return format!("ApprovalRequired: {error}");
                            }
                        }
                    }
                }
                session.activity = format!("finished tool {name}");
                emit_provider_event(
                    &event_sink,
                    ProviderRunEvent::ToolEnd {
                        name: name.to_string(),
                        ok: observation.ok,
                        summary: summarize_observation(&observation),
                        detail: tool_display_detail(name, &observation),
                    },
                );
                let observation_text = if observation.ok {
                    observation.content
                } else {
                    format!(
                        "{}: {}",
                        observation.error.unwrap_or_else(|| "ToolError".to_string()),
                        observation.content
                    )
                };
                inject_steering_into_observation(&steering_rx, session, observation_text)
            };
            let response = self.provider.complete_with_tools_streaming(
                &provider_messages,
                model,
                &tools,
                &mut execute_tool,
                &current_provider,
                on_delta,
            )?;
            if let Some(message) = approval_required {
                anyhow::bail!("{message}");
            }
            let _ = drain_steering_messages(&steering_rx, session);
            ProviderResponse::new(response)
        } else {
            self.provider.complete_with_usage_streaming(
                &provider_messages,
                model,
                &session.current_provider,
                on_delta,
            )?
        };
        let _ = drain_steering_messages(&self.steering_rx, session);
        let saved_artifacts = save_generated_artifacts(session, &provider_response.artifacts)?;
        let response =
            response_with_generated_artifact_notice(provider_response.content, &saved_artifacts);
        session.last_prompt_cache_key = Some(envelope.manifest.prompt_cache_key.clone());
        session.last_prompt_manifest_id = Some(envelope.manifest.manifest_id.clone());
        session.messages.push(ChatMessage {
            role: "assistant".to_string(),
            content: response.clone(),
            attachments: saved_artifacts,
            created_at: chrono::Utc::now(),
        });
        session.last_latency_ms = started.elapsed().as_millis() as u64;
        let input_text = format!("{}\n{}", envelope.model_request.prompt, content);
        update_session_token_usage(
            session,
            model.name.as_str(),
            &input_text,
            &response,
            provider_response.usage,
        );
        session.status = "ready".to_string();
        session.activity.clear();
        Ok(response)
    }

    fn emit_event(&self, event: ProviderRunEvent) {
        emit_provider_event(&self.event_sink, event);
    }
}

fn update_session_token_usage(
    session: &mut SessionState,
    model: &str,
    input_text: &str,
    output_text: &str,
    provider_usage: Option<TokenUsage>,
) {
    let reported_usage = provider_usage;
    let (usage, source) = selected_usage_or_counted(reported_usage, model, input_text, output_text);
    session.input_tokens_used = session.input_tokens_used.saturating_add(usage.input_tokens);
    session.output_tokens_used = session
        .output_tokens_used
        .saturating_add(usage.output_tokens);
    session.tokens_used = session.tokens_used.saturating_add(usage.total());
    if reported_usage.is_some() && source == crate::telemetry::TokenCountSource::ProviderReported {
        session.provider_reported_input_tokens = session
            .provider_reported_input_tokens
            .saturating_add(usage.input_tokens);
        session.provider_reported_output_tokens = session
            .provider_reported_output_tokens
            .saturating_add(usage.output_tokens);
    }
}

fn emit_provider_event(
    sink: &Option<Arc<dyn Fn(ProviderRunEvent) + Send + Sync>>,
    event: ProviderRunEvent,
) {
    if let Some(sink) = sink {
        sink(event);
    }
}

fn command_output_provider_sink(
    event_sink: &Option<Arc<dyn Fn(ProviderRunEvent) + Send + Sync>>,
    tool_name: &str,
) -> CommandOutputSink {
    let event_sink = event_sink.clone();
    let tool_name = tool_name.to_string();
    Arc::new(move |chunk| {
        emit_provider_event(
            &event_sink,
            ProviderRunEvent::ToolOutput {
                name: tool_name.clone(),
                stream: chunk.stream,
                chunk: chunk.chunk,
                truncated: chunk.truncated,
            },
        );
    })
}

fn summarize_tool_args(args: &Map<String, Value>) -> String {
    let raw = serde_json::to_string(args).unwrap_or_else(|_| "{}".to_string());
    truncate_summary(&raw.replace('\n', " "), 240)
}

fn summarize_observation(observation: &Observation) -> String {
    let status = if observation.ok { "ok" } else { "error" };
    let content = observation.content.replace('\n', " ");
    let detail = if content.trim().is_empty() {
        observation.error.clone().unwrap_or_default()
    } else {
        content
    };
    truncate_summary(&format!("{status}: {detail}"), 240)
}

fn tool_display_detail(name: &str, observation: &Observation) -> Option<String> {
    if !observation.ok {
        return None;
    }
    if let Some(diff) = observation.data.get("diff").and_then(Value::as_str)
        && !diff.trim().is_empty()
    {
        return Some(format!("```diff\n{}\n```", diff.trim_end()));
    }
    if name == "read_file" {
        let path = observation
            .data
            .get("path")
            .and_then(Value::as_str)
            .unwrap_or("file");
        let language = language_for_path(path);
        return Some(format!(
            "```{}\n{}\n```",
            language,
            observation.content.trim_end()
        ));
    }
    None
}

fn language_for_path(path: &str) -> &'static str {
    match std::path::Path::new(path)
        .extension()
        .and_then(|extension| extension.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase()
        .as_str()
    {
        "rs" => "rust",
        "py" => "python",
        "js" => "javascript",
        "ts" => "typescript",
        "tsx" => "tsx",
        "jsx" => "jsx",
        "json" => "json",
        "toml" => "toml",
        "yaml" | "yml" => "yaml",
        "md" => "markdown",
        "html" => "html",
        "css" => "css",
        "sh" | "bash" => "bash",
        "diff" | "patch" => "diff",
        _ => "text",
    }
}

fn truncate_summary(value: &str, max_chars: usize) -> String {
    if value.chars().count() <= max_chars {
        return value.to_string();
    }
    let mut out = value
        .chars()
        .take(max_chars.saturating_sub(1))
        .collect::<String>();
    out.push('…');
    out
}

fn apply_system_prompt_to_envelope(envelope: &mut CachedPromptEnvelope, system_prompt: &str) {
    let system_prompt = system_prompt.trim();
    if system_prompt.is_empty() {
        return;
    }
    envelope.model_request.prompt = format!(
        "Harness system prompt:\n{system_prompt}\n\n{}",
        envelope.model_request.prompt
    );
    envelope.manifest.total_prompt_tokens = envelope
        .manifest
        .total_prompt_tokens
        .saturating_add(system_prompt.split_whitespace().count());
}
