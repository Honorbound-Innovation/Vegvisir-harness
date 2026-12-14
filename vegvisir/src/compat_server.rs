use std::{
    collections::{HashMap, VecDeque, hash_map::Entry},
    path::PathBuf,
};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tiny_http::{Header, Method, Response, Server, StatusCode};

use crate::{app::TuiApplication, provider::TokenUsage};
mod stream;
#[cfg(test)]
mod tests;
use stream::Stream;

#[derive(Clone, Debug)]
pub struct CompatServerOptions {
    pub host: String,
    pub port: u16,
    pub workspace: PathBuf,
    pub provider: Option<String>,
    pub model: Option<String>,
    pub agent: Option<String>,
    pub dangerously_bypass_approvals_and_sandbox: bool,
}

#[derive(Debug, Deserialize)]
struct ChatCompletionRequest {
    model: Option<String>,
    messages: Option<Vec<ChatMessage>>,
    stream: Option<bool>,
    conversation_id: Option<String>,
    metadata: Option<Value>,
}

#[derive(Debug, Deserialize)]
struct ResponsesRequest {
    model: Option<String>,
    input: Option<Value>,
    prompt: Option<Value>,
    conversation_id: Option<String>,
    previous_response_id: Option<String>,
    stream: Option<bool>,
    metadata: Option<Value>,
}

#[derive(Debug, Deserialize)]
struct ChatMessage {
    role: String,
    content: Value,
}

#[derive(Debug, Serialize)]
struct ErrorBody {
    error: ErrorDetail,
}

#[derive(Debug, Serialize)]
struct ErrorDetail {
    message: String,
    #[serde(rename = "type")]
    kind: &'static str,
    code: Option<&'static str>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Protocol {
    Chat,
    Responses,
}

struct Turn {
    key: String,
    model: Option<String>,
    prompt: String,
    stream: bool,
}

impl Turn {
    fn parse(
        protocol: Protocol,
        request: &mut tiny_http::Request,
        sessions: &Sessions,
    ) -> anyhow::Result<Self> {
        let reader = std::io::BufReader::new(request.as_reader());
        let turn = match protocol {
            Protocol::Chat => {
                let input: ChatCompletionRequest = serde_json::from_reader(reader)
                    .map_err(|_| anyhow::anyhow!("invalid chat completions request"))?;
                Self {
                    key: session_key(input.conversation_id.as_deref(), input.metadata.as_ref()),
                    prompt: chat_prompt(&input)?,
                    model: input.model,
                    stream: input.stream.unwrap_or(false),
                }
            }
            Protocol::Responses => {
                let input: ResponsesRequest = serde_json::from_reader(reader)
                    .map_err(|_| anyhow::anyhow!("invalid responses request"))?;
                let previous = input
                    .previous_response_id
                    .as_deref()
                    .map(|id| sessions.resolve(id));
                Self {
                    key: session_key(
                        input.conversation_id.as_deref().or(previous),
                        input.metadata.as_ref(),
                    ),
                    prompt: responses_prompt(&input)?,
                    model: input.model,
                    stream: input.stream.unwrap_or(false),
                }
            }
        };
        anyhow::ensure!(
            !turn.prompt.trim().is_empty(),
            "request requires nonempty text"
        );
        Ok(turn)
    }
}

#[derive(Default)]
struct Sessions {
    apps: HashMap<String, TuiApplication>,
    recent: VecDeque<(String, String)>,
}

impl Sessions {
    fn resolve<'a>(&'a self, response_id: &'a str) -> &'a str {
        self.recent
            .iter()
            .rev()
            .find(|(id, _)| id == response_id)
            .map(|(_, key)| key.as_str())
            .unwrap_or(response_id)
    }

    fn remember(&mut self, id: String, key: String) {
        if self.recent.len() >= 1024 {
            self.recent.pop_front();
        }
        self.recent.push_back((id, key));
    }

    fn select(
        &mut self,
        options: &CompatServerOptions,
        turn: &Turn,
    ) -> anyhow::Result<&mut TuiApplication> {
        let app = match self.apps.entry(turn.key.clone()) {
            Entry::Occupied(entry) => entry.into_mut(),
            Entry::Vacant(entry) => entry.insert(new_app(options)?),
        };
        if let Some(model) = &turn.model {
            apply_requested_model(app, model)?;
        }
        Ok(app)
    }
}

enum Reply {
    Json(Box<tiny_http::Request>),
    Events(Stream),
}

fn run_turn(
    mut request: tiny_http::Request,
    sessions: &mut Sessions,
    options: &CompatServerOptions,
    protocol: Protocol,
) -> anyhow::Result<()> {
    let turn = match Turn::parse(protocol, &mut request, sessions) {
        Ok(turn) => turn,
        Err(error) => {
            return respond_json(
                request,
                StatusCode(400),
                json!({
                    "error": {"type":"invalid_request_error","message":error.to_string(),"code":"invalid_request"}
                }),
            );
        }
    };
    let app = match sessions.select(options, &turn) {
        Ok(app) => app,
        Err(error) => return respond_model_error(request, turn.stream, error),
    };
    let prefix = if protocol == Protocol::Chat {
        "chatcmpl-"
    } else {
        "resp_"
    };
    let id = format!("{prefix}{}", uuid::Uuid::new_v4());
    let model = app.session.current_model.clone();
    let before = (
        app.session.input_tokens_used,
        app.session.output_tokens_used,
    );
    let mut reply = if turn.stream {
        Reply::Events(Stream::start(request)?)
    } else {
        Reply::Json(Box::new(request))
    };
    let mut write_error = None;
    // Track a prefix without retaining a second copy of the streamed reply.
    let mut emitted = Sha256::new();
    let mut emitted_bytes = 0;
    let delta = |text: &str| match protocol {
        Protocol::Chat => json!({
            "id":id, "object":"chat.completion.chunk", "model":model,
            "choices":[{"index":0,"delta":{"content":text},"finish_reason":null}]
        }),
        Protocol::Responses => {
            json!({"type":"response.output_text.delta","response_id":id,"delta":text})
        }
    };
    let result = app.send_headless_streaming(&turn.prompt, &mut |text| {
        if let Reply::Events(events) = &mut reply
            && write_error.is_none()
            && !text.is_empty()
        {
            emitted.update(text.as_bytes());
            emitted_bytes += text.len();
            write_error = events.event(delta(text)).err();
        }
    });
    if let Some(error) = write_error {
        return Err(error.into());
    }
    let usage = TokenUsage {
        input_tokens: app.session.input_tokens_used.saturating_sub(before.0),
        output_tokens: app.session.output_tokens_used.saturating_sub(before.1),
    };
    if protocol == Protocol::Responses && result.is_ok() {
        sessions.remember(id.clone(), turn.key);
    }
    let mut events = match reply {
        Reply::Events(events) => events,
        Reply::Json(request) => {
            let request = *request;
            let answer = match result {
                Ok(answer) => answer,
                Err(error) => return respond_model_error(request, false, error),
            };
            let body = match protocol {
                Protocol::Chat => json!({
                    "id":id, "object":"chat.completion", "model":model,
                    "choices":[{"index":0,"message":{"role":"assistant","content":answer},"finish_reason":"stop"}],
                    "usage":chat_usage(usage),
                }),
                Protocol::Responses => response_body(&id, &model, &answer, usage),
            };
            return respond_json(request, StatusCode(200), body);
        }
    };
    match result {
        Ok(answer) => {
            // Some adapters return text without deltas. The runtime can also
            // append a saved media notice after the last provider delta.
            if answer.len() > emitted_bytes
                && let Some((prefix, rest)) = answer.split_at_checked(emitted_bytes)
                && Sha256::digest(prefix.as_bytes()) == emitted.finalize()
            {
                events.event(delta(rest))?;
            }
            events.event(match protocol {
                Protocol::Chat => json!({
                    "id":id, "object":"chat.completion.chunk", "model":model,
                    "choices":[{"index":0,"delta":{},"finish_reason":"stop"}],
                    "usage":chat_usage(usage),
                }),
                Protocol::Responses => json!({
                    "type":"response.completed","response":response_body(&id,&model,&answer,usage)
                }),
            })?;
        }
        Err(error) => events.event(provider_error(error))?,
    }
    events.finish()?;
    Ok(())
}

fn chat_usage(usage: TokenUsage) -> Value {
    json!({"prompt_tokens":usage.input_tokens,"completion_tokens":usage.output_tokens,"total_tokens":usage.total()})
}

pub fn run_openai_compat_server(options: CompatServerOptions) -> anyhow::Result<()> {
    let address = format!("{}:{}", options.host, options.port);
    let server = Server::http(&address).map_err(|error| {
        anyhow::anyhow!("failed to bind compatibility server {address}: {error}")
    })?;
    eprintln!("Vegvisir OpenAI-compatible bridge listening on http://{address}");
    let mut sessions = Sessions::default();
    for request in server.incoming_requests() {
        if let Err(error) = handle_request(request, &mut sessions, &options) {
            eprintln!("compat request failed: {error}");
        }
    }
    Ok(())
}

fn handle_request(
    request: tiny_http::Request,
    sessions: &mut Sessions,
    options: &CompatServerOptions,
) -> anyhow::Result<()> {
    let path = request
        .url()
        .split('?')
        .next()
        .unwrap_or(request.url())
        .to_string();
    match (request.method(), path.as_str()) {
        (&Method::Options, _) => {
            respond_empty(request, StatusCode(204))?;
        }
        (&Method::Get, "/v1")
        | (&Method::Get, "/v1/")
        | (&Method::Head, "/v1")
        | (&Method::Head, "/v1/")
        | (&Method::Get, "/")
        | (&Method::Head, "/") => {
            respond_json(
                request,
                StatusCode(200),
                json!({
                    "name": "Vegvisir OpenAI-compatible bridge",
                    "status": "ok",
                    "endpoints": [
                        "/v1/models",
                        "/v1/chat/completions",
                        "/v1/responses"
                    ]
                }),
            )?;
        }
        (&Method::Get, "/v1/models") | (&Method::Get, "/models") => {
            let app = new_app(options)?;
            let data = model_list(&app);
            respond_json(
                request,
                StatusCode(200),
                json!({ "object": "list", "data": data }),
            )?;
        }
        (&Method::Post, "/v1/chat/completions") | (&Method::Post, "/chat/completions") => {
            run_turn(request, sessions, options, Protocol::Chat)?;
        }
        (&Method::Post, "/v1/responses") | (&Method::Post, "/responses") => {
            run_turn(request, sessions, options, Protocol::Responses)?;
        }
        _ => respond_json(
            request,
            StatusCode(404),
            json!(ErrorBody {
                error: ErrorDetail {
                    message: format!("unsupported compatibility endpoint: {path}"),
                    kind: "invalid_request_error",
                    code: Some("not_found"),
                },
            }),
        )?,
    }
    Ok(())
}

fn model_list(app: &TuiApplication) -> Vec<Value> {
    let providers = app
        .provider_registry
        .list()
        .into_iter()
        .filter(|provider| provider.enabled)
        .collect::<Vec<_>>();
    let mut data = Vec::new();
    for model in app.models.list() {
        for provider in &providers {
            if app
                .models
                .is_model_allowed_for_provider(model, &provider.name)
            {
                data.push(json!({
                    "id": format!("{}/{}", provider.name, model.name),
                    "object": "model",
                    "created": 0,
                    "owned_by": provider.name,
                }));
            }
        }
    }
    data
}

fn new_app(options: &CompatServerOptions) -> anyhow::Result<TuiApplication> {
    let mut app = TuiApplication::new_with_dangerous_bypass(
        options.workspace.clone(),
        options.dangerously_bypass_approvals_and_sandbox,
    )?;
    if let Some(provider) = &options.provider {
        app.session.current_provider = provider.clone();
        if provider == "openai-sso" {
            app.ensure_sso_catalog();
        }
    }
    if let Some(model) = &options.model {
        app.session.current_model = model.clone();
    }
    if let Some(agent) = &options.agent {
        let _ = app.execute_command(&format!("/agent use {agent}"))?;
    }
    Ok(app)
}

fn apply_requested_model(app: &mut TuiApplication, value: &str) -> anyhow::Result<()> {
    let value = value.trim();
    if value.is_empty() {
        return Ok(());
    }
    if let Some((provider, model)) = provider_qualified_model(value) {
        let Some(model_info) = app.models.lookup(&provider, &model) else {
            anyhow::bail!("Unknown Vegvisir model requested by compatibility client: {model}");
        };
        if !app
            .models
            .is_model_allowed_for_provider(model_info, &provider)
        {
            anyhow::bail!("Model {model} is not compatible with Vegvisir provider {provider}");
        }
        if app.provider_registry.get(&provider).is_none() {
            anyhow::bail!(
                "Unknown Vegvisir provider requested by compatibility client: {provider}"
            );
        }
        app.session.current_provider = provider;
        app.session.current_model = model;
        if let Some(context_window) = model_info.context_window {
            app.session.context_limit = context_window;
        }
        return Ok(());
    }
    let Some(model_info) = app.models.lookup(&app.session.current_provider, value) else {
        anyhow::bail!("Unknown Vegvisir model requested by compatibility client: {value}");
    };
    if app
        .models
        .is_model_allowed_for_provider(model_info, &app.session.current_provider)
    {
        app.session.current_model = model_info.name.clone();
        if let Some(context_window) = model_info.context_window {
            app.session.context_limit = context_window;
        }
        return Ok(());
    }
    let Some(provider) = app
        .provider_registry
        .list()
        .into_iter()
        .find(|provider| {
            provider.enabled
                && app
                    .models
                    .is_model_allowed_for_provider(model_info, &provider.name)
        })
        .map(|provider| provider.name.clone())
    else {
        anyhow::bail!(
            "No enabled Vegvisir provider can serve requested model {}",
            model_info.name
        );
    };
    app.session.current_provider = provider;
    app.session.current_model = model_info.name.clone();
    if let Some(context_window) = model_info.context_window {
        app.session.context_limit = context_window;
    }
    Ok(())
}

fn provider_qualified_model(value: &str) -> Option<(String, String)> {
    let (provider, model) = value.split_once('/')?;
    if provider.trim().is_empty() || model.trim().is_empty() {
        return None;
    }
    Some((provider.to_string(), model.to_string()))
}

fn session_key(conversation_id: Option<&str>, metadata: Option<&Value>) -> String {
    conversation_id
        .map(str::to_string)
        .or_else(|| {
            metadata
                .and_then(|value| value.get("thread_id"))
                .and_then(Value::as_str)
                .map(str::to_string)
        })
        .unwrap_or_else(|| "default".to_string())
}

fn chat_prompt(input: &ChatCompletionRequest) -> anyhow::Result<String> {
    let messages = input
        .messages
        .as_ref()
        .ok_or_else(|| anyhow::anyhow!("chat completions request requires messages"))?;
    messages
        .iter()
        .rev()
        .find(|message| message.role == "user")
        .map(|message| content_text(&message.content))
        .transpose()?
        .ok_or_else(|| anyhow::anyhow!("chat completions request requires a user message"))
}

fn responses_prompt(input: &ResponsesRequest) -> anyhow::Result<String> {
    let value = input
        .input
        .as_ref()
        .or(input.prompt.as_ref())
        .ok_or_else(|| anyhow::anyhow!("responses request requires input or prompt"))?;
    content_text(value)
}

fn content_text(value: &Value) -> anyhow::Result<String> {
    match value {
        Value::String(text) => Ok(text.clone()),
        Value::Array(items) => {
            let mut parts = Vec::new();
            for item in items {
                if let Some(text) = item.as_str() {
                    parts.push(text.to_string());
                } else if let Some(text) = item.get("text").and_then(Value::as_str) {
                    parts.push(text.to_string());
                } else if let Some(content @ (Value::String(_) | Value::Array(_))) =
                    item.get("content")
                {
                    parts.push(content_text(content)?);
                }
            }
            Ok(parts.join("\n"))
        }
        other => Ok(other.to_string()),
    }
}

fn response_body(id: &str, model: &str, answer: &str, usage: TokenUsage) -> Value {
    json!({
        "id": id,
        "object": "response",
        "model":model,
        "status": "completed",
        "output_text": answer,
        "output": [{
            "id": format!("msg_{}", uuid::Uuid::new_v4()),
            "type": "message",
            "status": "completed",
            "role": "assistant",
            "content": [{ "type": "output_text", "text": answer }]
        }],
        "usage": { "input_tokens":usage.input_tokens,"output_tokens":usage.output_tokens,"total_tokens":usage.total() }
    })
}

fn respond_json(
    request: tiny_http::Request,
    status: StatusCode,
    body: Value,
) -> anyhow::Result<()> {
    let response = Response::from_string(serde_json::to_string(&body)?)
        .with_status_code(status)
        .with_header(Header::from_bytes(&b"Content-Type"[..], &b"application/json"[..]).unwrap())
        .with_header(cors_origin_header())
        .with_header(cors_methods_header())
        .with_header(cors_headers_header());
    request.respond(response)?;
    Ok(())
}

fn provider_error(error: anyhow::Error) -> Value {
    json!({"error":{"message":error.to_string(),"type":"provider_error","code":"provider_error"}})
}

fn respond_model_error(
    request: tiny_http::Request,
    stream: bool,
    error: anyhow::Error,
) -> anyhow::Result<()> {
    if stream {
        let mut events = Stream::start(request)?;
        events.event(provider_error(error))?;
        events.finish()?;
        Ok(())
    } else {
        respond_json(request, StatusCode(502), provider_error(error))
    }
}

fn respond_empty(request: tiny_http::Request, status: StatusCode) -> anyhow::Result<()> {
    let response = Response::empty(status)
        .with_header(cors_origin_header())
        .with_header(cors_methods_header())
        .with_header(cors_headers_header());
    request.respond(response)?;
    Ok(())
}

fn cors_origin_header() -> Header {
    Header::from_bytes(&b"Access-Control-Allow-Origin"[..], &b"*"[..]).unwrap()
}

fn cors_methods_header() -> Header {
    Header::from_bytes(
        &b"Access-Control-Allow-Methods"[..],
        &b"GET, POST, HEAD, OPTIONS"[..],
    )
    .unwrap()
}

fn cors_headers_header() -> Header {
    Header::from_bytes(
        &b"Access-Control-Allow-Headers"[..],
        &b"authorization, content-type, openai-organization, openai-project"[..],
    )
    .unwrap()
}
