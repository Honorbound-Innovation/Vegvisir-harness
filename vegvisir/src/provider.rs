use std::{
    fs,
    io::{BufRead, BufReader, Read, Write},
    os::unix::net::UnixStream,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
        mpsc::Receiver,
    },
    thread,
    time::{Duration, Instant},
};

use base64::{Engine as _, engine::general_purpose::STANDARD};
use cms_v2::prompt_cache::CachedPromptEnvelope;
use serde_json::{Map, Value, json};
use uuid::Uuid;

use crate::{
    context::{ContextBudgetAction, ContextBudgetDecision, ContextBudgetPolicy},
    control_requests::{ApprovalControlPayload, ControlRequest},
    core::{Attachment, ChatMessage, ModelInfo, ProviderConfig, ProviderRegistry, SessionState},
    environment::get_env,
    guardrails::ApprovalResolution,
    openai_sso::{codex_base_url, load_fresh_tokens_for_metadata},
    telemetry::{count_text_tokens, selected_usage_or_counted},
    tools::{CommandOutputSink, ToolExecutor, ToolRegistry, with_command_output_sink},
    types::{Observation, ToolCall},
};

// The public provider API stays here. Adapters translate wire protocols while
// the conversation module owns the turn, approvals, steering, and tool events.
mod anthropic;
mod broker;
mod budget;
mod conversation;
mod google;
mod media;
mod openai;
mod reasoning;
mod responses;
mod tool_calls;
mod transport;

pub use broker::hbse_default_or_configured_socket;
pub use conversation::{ConversationRunner, ProviderRunEvent};
pub use openai::{openai_tool_loop, openai_tool_loop_streaming, openai_tool_schema};

use anthropic::{anthropic_messages_payload, anthropic_tool_schema, parse_anthropic_sse};
use broker::{
    hbse_provider_http, hbse_provider_http_with_url, hbse_provider_http_with_url_and_headers,
    hbse_provider_http_with_url_and_purpose, provider_http_json_body,
};
use budget::{
    automatically_compact_session_history, context_repair_target_tokens,
    enforce_openai_payload_budget, enforce_provider_payload_budget,
    provider_payload_budget_decision, session_conversation_messages,
    trim_chat_messages_to_provider_budget,
};
use google::{google_generate_content_payload, google_tool_schema, parse_google_stream};
use media::{
    data_url, extract_generated_artifacts, image_attachment_base64, image_generation_payload,
    image_generation_provider_response, model_outputs_media, model_uses_images_generations_api,
    reserve_inline_image_bytes, response_with_generated_artifact_notice, save_generated_artifacts,
    text_with_attachment_refs,
};
use openai::{openai_messages, parse_openai_sse};
use reasoning::{
    apply_anthropic_reasoning_settings, apply_chat_reasoning_settings,
    apply_google_reasoning_settings, apply_responses_reasoning_settings,
    model_with_session_reasoning,
};
use responses::{
    extract_response_text, parse_response_sse_text_reader, parse_response_sse_value,
    parse_response_sse_value_reader, responses_payload, responses_tool_loop_streaming,
    responses_tool_schema, should_request_reasoning_summary,
};
use tool_calls::{
    compact_model_observation_for_openai_tool_loop, execute_tool_call_for_model,
    parse_tool_arguments, tool_round_limit_result, truncate_model_observation,
};
use transport::{
    append_bounded_provider_text, bounded_json_request_body, read_bounded_json_response,
    read_bounded_stream_line, read_ureq_stream_body_with_retry, send_provider_json,
    stream_ureq_response_with_retry,
};
const TOOL_OBSERVATION_MODEL_MAX_BYTES: usize = 24 * 1024;
const OPENAI_TOOL_LOOP_MAX_BODY_BYTES: usize = 2 * 1024 * 1024;
const MAX_PROVIDER_REQUEST_BYTES: usize = 8 * 1024 * 1024;
const MAX_PROVIDER_RESPONSE_BODY_BYTES: usize = 8 * 1024 * 1024;
const MAX_PROVIDER_RESPONSE_TEXT_BYTES: usize = 512 * 1024;
const MAX_PROVIDER_STREAM_LINE_BYTES: usize = 1024 * 1024;
const MAX_INLINE_IMAGE_BYTES: usize = 6 * 1024 * 1024;
const MAX_INLINE_IMAGE_TOTAL_BYTES: usize = 4 * 1024 * 1024;
const PROVIDER_RESPONSE_TRUNCATION_MARKER: &str =
    "\n[provider response truncated by Vegvisir memory bound]\n";
const PROVIDER_CONTEXT_REPAIR_TARGET_PERCENT: f64 = 75.0;
// Image inputs are billed by dimensions/detail, not by tokenizing their base64 transport.
// This intentionally conservative allowance exceeds typical provider image-token charges.
const PROVIDER_IMAGE_INPUT_TOKEN_ESTIMATE: usize = 4_096;
static RUNTIME_MAX_TOOL_ROUNDS: AtomicUsize = AtomicUsize::new(0);

pub fn direct_provider_auth_allowed() -> bool {
    if env_truthy("VEGVISIR_ALLOW_DIRECT_PROVIDER_AUTH") {
        return true;
    }
    !production_auth_required()
}

pub fn production_auth_required() -> bool {
    env_truthy("VEGVISIR_PRODUCTION")
        || get_env("VEGVISIR_AUTH_MODE")
            .map(|mode| {
                matches!(
                    mode.trim().to_ascii_lowercase().as_str(),
                    "production" | "prod" | "hbse" | "hbse-only"
                )
            })
            .unwrap_or(false)
}

pub fn direct_provider_auth_error(config: &ProviderConfig) -> anyhow::Error {
    anyhow::anyhow!(
        "Direct API-key provider auth is disabled in production mode for {}. Configure the secret in HBSE with `/hbse provider {}` and select the HBSE-routed provider.",
        config.display_name.as_deref().unwrap_or(&config.name),
        canonical_hbse_provider_id(&config.name)
    )
}

fn env_truthy(name: &str) -> bool {
    get_env(name)
        .map(|value| {
            matches!(
                value.trim().to_ascii_lowercase().as_str(),
                "1" | "true" | "yes" | "on" | "required"
            )
        })
        .unwrap_or(false)
}

fn max_tool_rounds() -> usize {
    let runtime_limit = RUNTIME_MAX_TOOL_ROUNDS.load(Ordering::Relaxed);
    if runtime_limit > 0 {
        return runtime_limit;
    }
    get_env("VEGVISIR_MAX_TOOL_ROUNDS")
        .and_then(|value| value.trim().parse::<usize>().ok())
        .filter(|value| *value > 0)
        .unwrap_or(usize::MAX)
}

pub fn configured_max_tool_rounds() -> Option<usize> {
    let rounds = max_tool_rounds();
    if rounds == usize::MAX {
        None
    } else {
        Some(rounds)
    }
}

pub fn configured_max_tool_rounds_label() -> String {
    configured_max_tool_rounds()
        .map(|rounds| rounds.to_string())
        .unwrap_or_else(|| "unlimited".to_string())
}

pub fn set_runtime_max_tool_rounds(limit: Option<usize>) -> Option<usize> {
    match limit {
        Some(limit) => {
            let limit = limit.max(1);
            RUNTIME_MAX_TOOL_ROUNDS.store(limit, Ordering::Relaxed);
            Some(limit)
        }
        None => {
            RUNTIME_MAX_TOOL_ROUNDS.store(0, Ordering::Relaxed);
            configured_max_tool_rounds()
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TokenUsage {
    pub input_tokens: u64,
    pub output_tokens: u64,
}

impl TokenUsage {
    pub fn total(self) -> u64 {
        self.input_tokens.saturating_add(self.output_tokens)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProviderGeneratedArtifact {
    pub kind: String,
    pub mime_type: String,
    pub bytes: Vec<u8>,
    pub suggested_filename: Option<String>,
}

impl ProviderGeneratedArtifact {
    fn new(kind: impl Into<String>, mime_type: impl Into<String>, bytes: Vec<u8>) -> Self {
        Self {
            kind: kind.into(),
            mime_type: mime_type.into(),
            bytes,
            suggested_filename: None,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ProviderResponse {
    pub content: String,
    pub usage: Option<TokenUsage>,
    pub artifacts: Vec<ProviderGeneratedArtifact>,
}

impl ProviderResponse {
    pub fn new(content: String) -> Self {
        Self {
            content,
            usage: None,
            artifacts: Vec::new(),
        }
    }
}

pub trait ProviderAdapter {
    fn config(&self) -> &ProviderConfig;
    fn complete(
        &self,
        messages: &[ChatMessage],
        model: &ModelInfo,
        selected_provider: &str,
    ) -> anyhow::Result<String>;

    fn complete_with_usage(
        &self,
        messages: &[ChatMessage],
        model: &ModelInfo,
        selected_provider: &str,
    ) -> anyhow::Result<ProviderResponse> {
        self.complete(messages, model, selected_provider)
            .map(ProviderResponse::new)
    }

    fn complete_with_usage_streaming(
        &self,
        messages: &[ChatMessage],
        model: &ModelInfo,
        selected_provider: &str,
        on_delta: &mut dyn FnMut(&str),
    ) -> anyhow::Result<ProviderResponse> {
        let response = self.complete_with_usage(messages, model, selected_provider)?;
        if !response.content.is_empty() {
            on_delta(&response.content);
        }
        Ok(response)
    }

    fn complete_envelope(
        &self,
        envelope: &CachedPromptEnvelope,
        model: &ModelInfo,
        selected_provider: &str,
    ) -> anyhow::Result<String> {
        let message = ChatMessage {
            role: "system".to_string(),
            content: envelope.model_request.prompt.clone(),
            attachments: Vec::new(),
            created_at: chrono::Utc::now(),
        };
        self.complete(&[message], model, selected_provider)
    }

    fn stream_envelope(
        &self,
        envelope: &CachedPromptEnvelope,
        model: &ModelInfo,
        selected_provider: &str,
        on_delta: &mut dyn FnMut(&str),
    ) -> anyhow::Result<String> {
        let response = self.complete_envelope(envelope, model, selected_provider)?;
        on_delta(&response);
        Ok(response)
    }

    fn supports_tool_calls(&self, _model: &ModelInfo, _selected_provider: &str) -> bool {
        false
    }

    fn complete_with_tools(
        &self,
        _messages: &[ChatMessage],
        model: &ModelInfo,
        _tools: &[Value],
        _execute_tool: &mut dyn FnMut(&str, Map<String, Value>) -> String,
        _selected_provider: &str,
    ) -> anyhow::Result<String> {
        anyhow::bail!(
            "Provider {} does not support native tool calls.",
            model.provider
        )
    }

    fn complete_with_tools_usage(
        &self,
        messages: &[ChatMessage],
        model: &ModelInfo,
        tools: &[Value],
        execute_tool: &mut dyn FnMut(&str, Map<String, Value>) -> String,
        selected_provider: &str,
    ) -> anyhow::Result<ProviderResponse> {
        self.complete_with_tools(messages, model, tools, execute_tool, selected_provider)
            .map(ProviderResponse::new)
    }

    fn complete_with_tools_streaming(
        &self,
        messages: &[ChatMessage],
        model: &ModelInfo,
        tools: &[Value],
        execute_tool: &mut dyn FnMut(&str, Map<String, Value>) -> String,
        selected_provider: &str,
        on_delta: &mut dyn FnMut(&str),
    ) -> anyhow::Result<String> {
        let response =
            self.complete_with_tools(messages, model, tools, execute_tool, selected_provider)?;
        on_delta(&response);
        Ok(response)
    }
}

#[derive(Clone, Debug)]
pub struct DemoProviderAdapter {
    pub config: ProviderConfig,
}

impl DemoProviderAdapter {
    pub fn new() -> Self {
        Self {
            config: ProviderConfig {
                name: "demo".to_string(),
                display_name: Some("Demo Local".to_string()),
                kind: "local".to_string(),
                api_key_env: None,
                base_url: None,
                auth_type: "none".to_string(),
                enabled: true,
                metadata: Default::default(),
            },
        }
    }
}

impl Default for DemoProviderAdapter {
    fn default() -> Self {
        Self::new()
    }
}

impl ProviderAdapter for DemoProviderAdapter {
    fn config(&self) -> &ProviderConfig {
        &self.config
    }

    fn complete(
        &self,
        messages: &[ChatMessage],
        model: &ModelInfo,
        _selected_provider: &str,
    ) -> anyhow::Result<String> {
        let latest = messages
            .iter()
            .rev()
            .find(|message| message.role == "user")
            .map(|message| message.content.as_str())
            .unwrap_or("");
        let attachment_count: usize = messages
            .iter()
            .map(|message| message.attachments.len())
            .sum();
        Ok(format!(
            "Demo response from {}: received {} characters and {} attachment(s). No external API was called.",
            model.name,
            latest.len(),
            attachment_count,
        ))
    }

    fn supports_tool_calls(&self, _model: &ModelInfo, _selected_provider: &str) -> bool {
        true
    }

    fn complete_with_tools(
        &self,
        messages: &[ChatMessage],
        model: &ModelInfo,
        tools: &[Value],
        _execute_tool: &mut dyn FnMut(&str, Map<String, Value>) -> String,
        selected_provider: &str,
    ) -> anyhow::Result<String> {
        if let Some(prepared_prompt) = messages
            .iter()
            .find(|message| message.role == "system")
            .map(|message| message.content.as_str())
        {
            return Ok(format!(
                "Demo response from {}: received CMS-v2 model request with {} prompt characters. {} tool(s) are exposed. No external API was called.",
                model.name,
                prepared_prompt.len(),
                tools.len(),
            ));
        }
        let mut response = self.complete(messages, model, selected_provider)?;
        response.push_str(&format!(" {} tool(s) are exposed.", tools.len()));
        Ok(response)
    }

    fn complete_envelope(
        &self,
        envelope: &CachedPromptEnvelope,
        model: &ModelInfo,
        _selected_provider: &str,
    ) -> anyhow::Result<String> {
        Ok(format!(
            "Demo response from {}: received CMS-v2 model request with {} prompt characters and cache key {}. No external API was called.",
            model.name,
            envelope.model_request.prompt.len(),
            envelope.manifest.prompt_cache_key,
        ))
    }
}

#[derive(Clone, Debug)]
pub struct OpenAICompatibleProviderAdapter {
    pub config: ProviderConfig,
}

#[derive(Clone, Debug)]
pub struct HBSEOpenAICompatibleProviderAdapter {
    pub config: ProviderConfig,
}

#[derive(Clone, Debug)]
pub struct HBSEAzureOpenAIProviderAdapter {
    pub config: ProviderConfig,
}

#[derive(Clone, Debug)]
pub struct AnthropicProviderAdapter {
    pub config: ProviderConfig,
}

#[derive(Clone, Debug)]
pub struct HBSEAnthropicProviderAdapter {
    pub config: ProviderConfig,
}

#[derive(Clone, Debug)]
pub struct GoogleProviderAdapter {
    pub config: ProviderConfig,
}

#[derive(Clone, Debug)]
pub struct HBSEGoogleProviderAdapter {
    pub config: ProviderConfig,
}

#[derive(Clone, Debug)]
pub struct OpenAISsoProfileAdapter {
    pub config: ProviderConfig,
}

fn prompt_cache_metadata(envelope: &CachedPromptEnvelope) -> Value {
    json!({
        "prompt_cache_key": envelope.manifest.prompt_cache_key,
        "cacheable_prefix_tokens": envelope.manifest.cacheable_prefix_tokens.to_string(),
    })
}

fn provider_store_enabled(config: &ProviderConfig) -> bool {
    config
        .metadata
        .get("store")
        .and_then(Value::as_bool)
        .unwrap_or(false)
}

fn openai_compatible_uses_responses_api(config: &ProviderConfig) -> bool {
    if let Some(enabled) = config
        .metadata
        .get("responses_api")
        .and_then(Value::as_bool)
    {
        return enabled;
    }
    config.kind == "openai"
        || config.name == "openai"
        || config
            .base_url
            .as_deref()
            .is_some_and(|url| url.contains("api.openai.com"))
}

fn required_provider_env(config: &ProviderConfig) -> anyhow::Result<String> {
    if !direct_provider_auth_allowed() {
        return Err(direct_provider_auth_error(config));
    }
    let Some(env) = &config.api_key_env else {
        anyhow::bail!("Provider {} has no api_key_env", config.name);
    };
    get_env(env).ok_or_else(|| {
        anyhow::anyhow!(
            "Set {env} to use {}.",
            config.display_name.as_deref().unwrap_or(&config.name)
        )
    })
}

fn optional_provider_env(config: &ProviderConfig) -> anyhow::Result<Option<String>> {
    let Some(env) = &config.api_key_env else {
        return Ok(None);
    };
    if !direct_provider_auth_allowed() {
        return Err(direct_provider_auth_error(config));
    }
    let Some(value) = get_env(env) else {
        anyhow::bail!(
            "Set {env} to use {}.",
            config.display_name.as_deref().unwrap_or(&config.name)
        );
    };
    Ok(Some(value))
}

fn canonical_hbse_provider_id(provider_name: &str) -> &str {
    provider_name.strip_suffix("-hbse").unwrap_or(provider_name)
}

fn extract_provider_usage(response: &Value) -> Option<TokenUsage> {
    let usage = response.get("usage")?;
    let input_tokens = usage
        .get("prompt_tokens")
        .or_else(|| usage.get("input_tokens"))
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
        .get("completion_tokens")
        .or_else(|| usage.get("output_tokens"))
        .and_then(Value::as_u64)
        .unwrap_or(0);
    if input_tokens == 0 && output_tokens == 0 {
        None
    } else {
        Some(TokenUsage {
            input_tokens,
            output_tokens,
        })
    }
}

fn provider_error_message(value: &Value) -> Option<String> {
    value
        .pointer("/error/message")
        .and_then(Value::as_str)
        .or_else(|| {
            value
                .pointer("/error/error/message")
                .and_then(Value::as_str)
        })
        .or_else(|| {
            value
                .pointer("/response/error/message")
                .and_then(Value::as_str)
        })
        .map(str::to_string)
}

#[derive(Clone, Debug)]
pub enum ProviderAdapterKind {
    Demo(DemoProviderAdapter),
    OpenAICompatible(OpenAICompatibleProviderAdapter),
    HBSEOpenAICompatible(HBSEOpenAICompatibleProviderAdapter),
    HBSEAzureOpenAI(HBSEAzureOpenAIProviderAdapter),
    Anthropic(AnthropicProviderAdapter),
    HBSEAnthropic(HBSEAnthropicProviderAdapter),
    Google(GoogleProviderAdapter),
    HBSEGoogle(HBSEGoogleProviderAdapter),
    OpenAISso(OpenAISsoProfileAdapter),
}

impl ProviderAdapter for ProviderAdapterKind {
    fn config(&self) -> &ProviderConfig {
        match self {
            Self::Demo(adapter) => adapter.config(),
            Self::OpenAICompatible(adapter) => adapter.config(),
            Self::HBSEOpenAICompatible(adapter) => adapter.config(),
            Self::HBSEAzureOpenAI(adapter) => adapter.config(),
            Self::Anthropic(adapter) => adapter.config(),
            Self::HBSEAnthropic(adapter) => adapter.config(),
            Self::Google(adapter) => adapter.config(),
            Self::HBSEGoogle(adapter) => adapter.config(),
            Self::OpenAISso(adapter) => adapter.config(),
        }
    }

    fn complete(
        &self,
        messages: &[ChatMessage],
        model: &ModelInfo,
        selected_provider: &str,
    ) -> anyhow::Result<String> {
        match self {
            Self::Demo(adapter) => adapter.complete(messages, model, selected_provider),
            Self::OpenAICompatible(adapter) => adapter.complete(messages, model, selected_provider),
            Self::HBSEOpenAICompatible(adapter) => {
                adapter.complete(messages, model, selected_provider)
            }
            Self::HBSEAzureOpenAI(adapter) => adapter.complete(messages, model, selected_provider),
            Self::Anthropic(adapter) => adapter.complete(messages, model, selected_provider),
            Self::HBSEAnthropic(adapter) => adapter.complete(messages, model, selected_provider),
            Self::Google(adapter) => adapter.complete(messages, model, selected_provider),
            Self::HBSEGoogle(adapter) => adapter.complete(messages, model, selected_provider),
            Self::OpenAISso(adapter) => adapter.complete(messages, model, selected_provider),
        }
    }

    fn complete_with_usage(
        &self,
        messages: &[ChatMessage],
        model: &ModelInfo,
        selected_provider: &str,
    ) -> anyhow::Result<ProviderResponse> {
        match self {
            Self::Demo(adapter) => adapter.complete_with_usage(messages, model, selected_provider),
            Self::OpenAICompatible(adapter) => {
                adapter.complete_with_usage(messages, model, selected_provider)
            }
            Self::HBSEOpenAICompatible(adapter) => {
                adapter.complete_with_usage(messages, model, selected_provider)
            }
            Self::HBSEAzureOpenAI(adapter) => {
                adapter.complete_with_usage(messages, model, selected_provider)
            }
            Self::Anthropic(adapter) => {
                adapter.complete_with_usage(messages, model, selected_provider)
            }
            Self::HBSEAnthropic(adapter) => {
                adapter.complete_with_usage(messages, model, selected_provider)
            }
            Self::Google(adapter) => {
                adapter.complete_with_usage(messages, model, selected_provider)
            }
            Self::HBSEGoogle(adapter) => {
                adapter.complete_with_usage(messages, model, selected_provider)
            }
            Self::OpenAISso(adapter) => {
                adapter.complete_with_usage(messages, model, selected_provider)
            }
        }
    }

    fn complete_envelope(
        &self,
        envelope: &CachedPromptEnvelope,
        model: &ModelInfo,
        selected_provider: &str,
    ) -> anyhow::Result<String> {
        match self {
            Self::Demo(adapter) => adapter.complete_envelope(envelope, model, selected_provider),
            Self::OpenAICompatible(adapter) => {
                adapter.complete_envelope(envelope, model, selected_provider)
            }
            Self::HBSEOpenAICompatible(adapter) => {
                adapter.complete_envelope(envelope, model, selected_provider)
            }
            Self::HBSEAzureOpenAI(adapter) => {
                adapter.complete_envelope(envelope, model, selected_provider)
            }
            Self::Anthropic(adapter) => {
                adapter.complete_envelope(envelope, model, selected_provider)
            }
            Self::HBSEAnthropic(adapter) => {
                adapter.complete_envelope(envelope, model, selected_provider)
            }
            Self::Google(adapter) => adapter.complete_envelope(envelope, model, selected_provider),
            Self::HBSEGoogle(adapter) => {
                adapter.complete_envelope(envelope, model, selected_provider)
            }
            Self::OpenAISso(adapter) => {
                adapter.complete_envelope(envelope, model, selected_provider)
            }
        }
    }

    fn stream_envelope(
        &self,
        envelope: &CachedPromptEnvelope,
        model: &ModelInfo,
        selected_provider: &str,
        on_delta: &mut dyn FnMut(&str),
    ) -> anyhow::Result<String> {
        match self {
            Self::Demo(adapter) => {
                adapter.stream_envelope(envelope, model, selected_provider, on_delta)
            }
            Self::OpenAICompatible(adapter) => {
                adapter.stream_envelope(envelope, model, selected_provider, on_delta)
            }
            Self::HBSEOpenAICompatible(adapter) => {
                adapter.stream_envelope(envelope, model, selected_provider, on_delta)
            }
            Self::HBSEAzureOpenAI(adapter) => {
                adapter.stream_envelope(envelope, model, selected_provider, on_delta)
            }
            Self::Anthropic(adapter) => {
                adapter.stream_envelope(envelope, model, selected_provider, on_delta)
            }
            Self::HBSEAnthropic(adapter) => {
                adapter.stream_envelope(envelope, model, selected_provider, on_delta)
            }
            Self::Google(adapter) => {
                adapter.stream_envelope(envelope, model, selected_provider, on_delta)
            }
            Self::HBSEGoogle(adapter) => {
                adapter.stream_envelope(envelope, model, selected_provider, on_delta)
            }
            Self::OpenAISso(adapter) => {
                adapter.stream_envelope(envelope, model, selected_provider, on_delta)
            }
        }
    }

    fn supports_tool_calls(&self, model: &ModelInfo, selected_provider: &str) -> bool {
        match self {
            Self::Demo(adapter) => adapter.supports_tool_calls(model, selected_provider),
            Self::OpenAICompatible(adapter) => {
                adapter.supports_tool_calls(model, selected_provider)
            }
            Self::HBSEOpenAICompatible(adapter) => {
                adapter.supports_tool_calls(model, selected_provider)
            }
            Self::HBSEAzureOpenAI(adapter) => adapter.supports_tool_calls(model, selected_provider),
            Self::Anthropic(adapter) => adapter.supports_tool_calls(model, selected_provider),
            Self::HBSEAnthropic(adapter) => adapter.supports_tool_calls(model, selected_provider),
            Self::Google(adapter) => adapter.supports_tool_calls(model, selected_provider),
            Self::HBSEGoogle(adapter) => adapter.supports_tool_calls(model, selected_provider),
            Self::OpenAISso(adapter) => adapter.supports_tool_calls(model, selected_provider),
        }
    }

    fn complete_with_tools(
        &self,
        messages: &[ChatMessage],
        model: &ModelInfo,
        tools: &[Value],
        execute_tool: &mut dyn FnMut(&str, Map<String, Value>) -> String,
        selected_provider: &str,
    ) -> anyhow::Result<String> {
        match self {
            Self::Demo(adapter) => {
                adapter.complete_with_tools(messages, model, tools, execute_tool, selected_provider)
            }
            Self::OpenAICompatible(adapter) => {
                adapter.complete_with_tools(messages, model, tools, execute_tool, selected_provider)
            }
            Self::HBSEOpenAICompatible(adapter) => {
                adapter.complete_with_tools(messages, model, tools, execute_tool, selected_provider)
            }
            Self::HBSEAzureOpenAI(adapter) => {
                adapter.complete_with_tools(messages, model, tools, execute_tool, selected_provider)
            }
            Self::Anthropic(adapter) => {
                adapter.complete_with_tools(messages, model, tools, execute_tool, selected_provider)
            }
            Self::HBSEAnthropic(adapter) => {
                adapter.complete_with_tools(messages, model, tools, execute_tool, selected_provider)
            }
            Self::Google(adapter) => {
                adapter.complete_with_tools(messages, model, tools, execute_tool, selected_provider)
            }
            Self::HBSEGoogle(adapter) => {
                adapter.complete_with_tools(messages, model, tools, execute_tool, selected_provider)
            }
            Self::OpenAISso(adapter) => {
                adapter.complete_with_tools(messages, model, tools, execute_tool, selected_provider)
            }
        }
    }

    fn complete_with_tools_streaming(
        &self,
        messages: &[ChatMessage],
        model: &ModelInfo,
        tools: &[Value],
        execute_tool: &mut dyn FnMut(&str, Map<String, Value>) -> String,
        selected_provider: &str,
        on_delta: &mut dyn FnMut(&str),
    ) -> anyhow::Result<String> {
        match self {
            Self::Demo(adapter) => adapter.complete_with_tools_streaming(
                messages,
                model,
                tools,
                execute_tool,
                selected_provider,
                on_delta,
            ),
            Self::OpenAICompatible(adapter) => adapter.complete_with_tools_streaming(
                messages,
                model,
                tools,
                execute_tool,
                selected_provider,
                on_delta,
            ),
            Self::HBSEOpenAICompatible(adapter) => adapter.complete_with_tools_streaming(
                messages,
                model,
                tools,
                execute_tool,
                selected_provider,
                on_delta,
            ),
            Self::HBSEAzureOpenAI(adapter) => adapter.complete_with_tools_streaming(
                messages,
                model,
                tools,
                execute_tool,
                selected_provider,
                on_delta,
            ),
            Self::Anthropic(adapter) => adapter.complete_with_tools_streaming(
                messages,
                model,
                tools,
                execute_tool,
                selected_provider,
                on_delta,
            ),
            Self::HBSEAnthropic(adapter) => adapter.complete_with_tools_streaming(
                messages,
                model,
                tools,
                execute_tool,
                selected_provider,
                on_delta,
            ),
            Self::Google(adapter) => adapter.complete_with_tools_streaming(
                messages,
                model,
                tools,
                execute_tool,
                selected_provider,
                on_delta,
            ),
            Self::HBSEGoogle(adapter) => adapter.complete_with_tools_streaming(
                messages,
                model,
                tools,
                execute_tool,
                selected_provider,
                on_delta,
            ),
            Self::OpenAISso(adapter) => adapter.complete_with_tools_streaming(
                messages,
                model,
                tools,
                execute_tool,
                selected_provider,
                on_delta,
            ),
        }
    }
}

#[derive(Clone, Debug)]
pub struct ProviderRouter {
    providers: std::collections::BTreeMap<String, ProviderAdapterKind>,
}

impl ProviderRouter {
    pub fn from_registry(registry: &ProviderRegistry) -> Self {
        let providers = registry
            .list()
            .into_iter()
            .map(|config| (config.name.clone(), adapter_for_config(config.clone())))
            .collect();
        Self { providers }
    }

    pub fn get(&self, provider: &str) -> Option<&ProviderAdapterKind> {
        self.providers.get(provider)
    }

    pub fn for_model(
        &self,
        model: &ModelInfo,
        selected_provider: &str,
    ) -> Option<&ProviderAdapterKind> {
        if selected_provider == "openai-sso" && model.provider == "openai" {
            return self.get("openai-sso");
        }
        if selected_provider == "azure-openai-hbse" && model.provider == "azure-openai" {
            return self.get("azure-openai-hbse");
        }
        if selected_provider
            .strip_suffix("-hbse")
            .is_some_and(|base_provider| model.provider == base_provider)
        {
            return self.get(selected_provider);
        }
        self.get(&model.provider)
    }
}

fn adapter_for_config(config: ProviderConfig) -> ProviderAdapterKind {
    match config.kind.as_str() {
        "demo" | "local" => ProviderAdapterKind::Demo(DemoProviderAdapter { config }),
        "anthropic" => ProviderAdapterKind::Anthropic(AnthropicProviderAdapter { config }),
        "hbse_anthropic" => {
            ProviderAdapterKind::HBSEAnthropic(HBSEAnthropicProviderAdapter { config })
        }
        "google" => ProviderAdapterKind::Google(GoogleProviderAdapter { config }),
        "hbse_google" => ProviderAdapterKind::HBSEGoogle(HBSEGoogleProviderAdapter { config }),
        "openai_sso" => ProviderAdapterKind::OpenAISso(OpenAISsoProfileAdapter { config }),
        "hbse_openai_compatible" => {
            ProviderAdapterKind::HBSEOpenAICompatible(HBSEOpenAICompatibleProviderAdapter {
                config,
            })
        }
        "hbse_azure_openai" => {
            ProviderAdapterKind::HBSEAzureOpenAI(HBSEAzureOpenAIProviderAdapter { config })
        }
        _ => ProviderAdapterKind::OpenAICompatible(OpenAICompatibleProviderAdapter { config }),
    }
}

fn truncate_utf8(value: &str, max_bytes: usize) -> &str {
    if value.len() <= max_bytes {
        return value;
    }
    let mut end = max_bytes;
    while end > 0 && !value.is_char_boundary(end) {
        end -= 1;
    }
    &value[..end]
}

// Provider adapters already receive a per-turn copy of the catalog model.
/// Keep execution limits out of saved sessions and shared catalog entries.
const SESSION_ROUNDS: &str = "_vegvisir_session_tool_rounds";

fn turn_tool_rounds(model: &ModelInfo) -> usize {
    model
        .metadata
        .get(SESSION_ROUNDS)
        .and_then(Value::as_u64)
        .and_then(|n| usize::try_from(n).ok())
        .filter(|n| *n > 0)
        .unwrap_or_else(max_tool_rounds)
}

#[doc(hidden)]
pub mod test_support {
    use super::*;

    pub fn openai_messages_for_test(messages: &[ChatMessage]) -> Vec<Value> {
        openai_messages(messages)
    }

    pub fn responses_payload_for_test(messages: &[ChatMessage], model: &ModelInfo) -> Value {
        responses_payload(messages, model)
    }

    pub fn anthropic_messages_payload_for_test(
        messages: &[ChatMessage],
        model: &ModelInfo,
    ) -> Value {
        anthropic_messages_payload(messages, model)
    }

    pub fn google_generate_content_payload_for_test(
        messages: &[ChatMessage],
        model: &ModelInfo,
    ) -> Value {
        google_generate_content_payload(messages, model)
    }

    pub fn parse_tool_arguments_for_test(value: Option<&Value>) -> Map<String, Value> {
        parse_tool_arguments(value)
    }

    pub fn tool_round_limit_result_for_test(
        observations: &[(String, String)],
        max_tool_rounds: usize,
    ) -> anyhow::Result<String> {
        tool_round_limit_result(observations, max_tool_rounds)
    }

    pub fn parse_openai_sse_for_test(text: &str) -> anyhow::Result<String> {
        parse_openai_sse(text)
    }

    pub fn parse_responses_sse_for_test(text: &str) -> anyhow::Result<String> {
        parse_response_sse_text_reader(BufReader::new(text.as_bytes()), &mut |_| {})
    }

    pub fn parse_anthropic_sse_for_test(text: &str) -> anyhow::Result<String> {
        parse_anthropic_sse(text)
    }

    pub fn parse_google_stream_for_test(text: &str) -> anyhow::Result<String> {
        parse_google_stream(text)
    }

    pub fn anthropic_tool_schema_for_test(tool: &Value) -> Value {
        anthropic_tool_schema(tool)
    }

    pub fn google_tool_schema_for_test(tool: &Value) -> Value {
        google_tool_schema(tool)
    }

    pub fn responses_tool_schema_for_test(tool: &Value) -> Value {
        responses_tool_schema(tool)
    }
}

#[cfg(test)]
mod tests;
