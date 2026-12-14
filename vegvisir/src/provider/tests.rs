use super::anthropic::parse_anthropic_sse_response;
use super::budget::{
    compact_omitted_conversation, estimated_provider_payload_tokens,
    fit_conversation_messages_to_budget, provider_history_char_budget,
    truncate_conversation_message,
};
use super::openai::{
    openai_compatible_provider_response, parse_openai_sse_reader, responses_provider_response,
};
use super::reasoning::anthropic_thinking_budget_tokens;
use super::tool_calls::{
    ToolBatchDecision, approval_required_tool_output, completed_tool_observation,
    same_round_tool_batch_decision,
};
use std::{
    collections::BTreeMap,
    io::{Read, Write},
    net::TcpListener,
};

use super::*;
use std::sync::Mutex;

static TOOL_ROUND_LIMIT_TEST_LOCK: Mutex<()> = Mutex::new(());

#[test]
fn provider_text_and_request_bodies_have_hard_bounds() -> anyhow::Result<()> {
    let oversized_payload = json!({
        "content": "x".repeat(MAX_PROVIDER_REQUEST_BYTES),
    });
    let request_error = bounded_json_request_body(&oversized_payload, "test-provider")
        .expect_err("oversized request should be rejected");
    assert!(
        request_error
            .to_string()
            .contains("oversized test-provider provider request")
    );

    let source = "y".repeat(MAX_PROVIDER_RESPONSE_TEXT_BYTES * 2);
    let mut output = String::new();
    let emitted = append_bounded_provider_text(&mut output, &source);
    assert!(output.len() <= MAX_PROVIDER_RESPONSE_TEXT_BYTES);
    assert!(emitted.len() <= MAX_PROVIDER_RESPONSE_TEXT_BYTES);
    assert!(output.contains("provider response truncated"));
    Ok(())
}

#[test]
fn malformed_chunked_stream_is_retried_before_turn_failure() -> anyhow::Result<()> {
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let address = listener.local_addr()?;
    let server = thread::spawn(move || {
        for (index, incoming) in listener.incoming().take(2).enumerate() {
            let Ok(mut stream) = incoming else {
                return;
            };
            let mut request = [0_u8; 1024];
            let _ = stream.read(&mut request);
            let response = if index == 0 {
                concat!(
                    "HTTP/1.1 200 OK\r\n",
                    "Transfer-Encoding: chunked\r\n",
                    "Connection: close\r\n",
                    "\r\n",
                    "not-a-chunk\r\n",
                    "broken\r\n"
                )
            } else {
                concat!(
                    "HTTP/1.1 200 OK\r\n",
                    "Transfer-Encoding: chunked\r\n",
                    "Connection: close\r\n",
                    "\r\n",
                    "5\r\nhello\r\n",
                    "0\r\n\r\n"
                )
            };
            let _ = stream.write_all(response.as_bytes());
        }
    });

    let body = read_ureq_stream_body_with_retry(|| {
        Ok(ureq::get(&format!("http://{address}/stream"))
            .set("Connection", "close")
            .call()?)
    })?;

    assert_eq!(body, "hello");
    server
        .join()
        .map_err(|_| anyhow::anyhow!("chunk test server panicked"))?;
    Ok(())
}

#[test]
fn mid_stream_chunk_failure_retries_without_duplicate_visible_text() -> anyhow::Result<()> {
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let address = listener.local_addr()?;
    let server = thread::spawn(move || {
        for (index, incoming) in listener.incoming().take(2).enumerate() {
            let Ok(mut stream) = incoming else {
                return;
            };
            let mut request = [0_u8; 1024];
            let _ = stream.read(&mut request);
            let response = if index == 0 {
                let first_event = "data: {\"choices\":[{\"delta\":{\"content\":\"hello \"}}]}\n\n";
                format!(
                    "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n{:x}\r\n{}\r\nnot-a-chunk\r\nbroken\r\n",
                    first_event.len(),
                    first_event
                )
            } else {
                let body = concat!(
                    "data: {\"choices\":[{\"delta\":{\"content\":\"hello world\"}}]}\n\n",
                    "data: [DONE]\n\n"
                );
                format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                )
            };
            let _ = stream.write_all(response.as_bytes());
        }
    });

    let mut visible = String::new();
    let response = stream_ureq_response_with_retry(
        || {
            Ok(ureq::get(&format!("http://{address}/stream"))
                .set("Connection", "close")
                .call()?)
        },
        |response, callback| {
            parse_openai_sse_reader(BufReader::new(response.into_reader()), callback)
        },
        &mut |delta| visible.push_str(delta),
    )?;

    assert_eq!(response, "hello world");
    assert_eq!(visible, "hello world");
    server
        .join()
        .map_err(|_| anyhow::anyhow!("chunk test server panicked"))?;
    Ok(())
}

#[test]
fn provider_payload_budget_blocks_oversized_request() {
    let model = ModelInfo {
        name: "gpt-4o".to_string(),
        provider: "openai".to_string(),
        display_name: None,
        context_window: Some(256),
        supports_streaming: true,
        enabled: true,
        metadata: Default::default(),
    };
    let payload = json!({
        "model": model.name,
        "messages": [{"role": "user", "content": "large context ".repeat(800)}],
        "stream": false,
    });

    let error = enforce_provider_payload_budget(&model, &payload)
        .expect_err("oversized prompt should be blocked before provider send");

    assert!(
        error
            .to_string()
            .contains("blocked an oversized model request before provider send")
    );
}

#[test]
fn provider_payload_budget_does_not_tokenize_inline_image_base64_as_text() -> anyhow::Result<()> {
    let model = ModelInfo {
        name: "gpt-5.6-sol".to_string(),
        provider: "openai-sso".to_string(),
        display_name: None,
        context_window: Some(372_000),
        supports_streaming: true,
        enabled: true,
        metadata: Default::default(),
    };
    // Mirrors the transport size of the 614,555-byte PNG from the reported failure.
    let image_base64 = "A".repeat(820_000);
    let payload = json!({
        "model": model.name,
        "input": [{
            "type": "message",
            "role": "user",
            "content": [
                {"type": "input_text", "text": "inspect this screenshot"},
                {
                    "type": "input_image",
                    "image_url": format!("data:image/png;base64,{image_base64}")
                }
            ]
        }]
    });
    let estimated = estimated_provider_payload_tokens(&model, &payload)?;
    assert!(
        estimated < 10_000,
        "unexpected image-aware estimate: {estimated}"
    );
    assert_ne!(
        provider_payload_budget_decision(&model, &payload)?.action,
        ContextBudgetAction::Block
    );
    enforce_provider_payload_budget(&model, &payload)?;
    Ok(())
}

#[test]
fn image_token_accounting_handles_openai_anthropic_and_google_shapes() -> anyhow::Result<()> {
    let model = ModelInfo {
        name: "gpt-4o".to_string(),
        provider: "openai".to_string(),
        display_name: None,
        context_window: Some(128_000),
        supports_streaming: true,
        enabled: true,
        metadata: Default::default(),
    };
    let payload = json!({
        "openai": {"image_url": format!("data:image/png;base64,{}", "A".repeat(20_000))},
        "anthropic": {
            "type": "base64",
            "media_type": "image/png",
            "data": "B".repeat(20_000)
        },
        "google": {
            "inlineData": {
                "mimeType": "image/png",
                "data": "C".repeat(20_000)
            }
        }
    });

    let estimated = estimated_provider_payload_tokens(&model, &payload)?;
    assert!(estimated >= 3 * PROVIDER_IMAGE_INPUT_TOKEN_ESTIMATE);
    assert!(estimated < 4 * PROVIDER_IMAGE_INPUT_TOKEN_ESTIMATE);
    Ok(())
}

#[test]
fn provider_message_budget_repair_keeps_recent_context() -> anyhow::Result<()> {
    let model = ModelInfo {
        name: "gpt-4o".to_string(),
        provider: "openai".to_string(),
        display_name: None,
        context_window: Some(1024),
        supports_streaming: true,
        enabled: true,
        metadata: Default::default(),
    };
    let messages = vec![
        ChatMessage {
            role: "system".to_string(),
            content: "stable system prompt".to_string(),
            attachments: Vec::new(),
            created_at: chrono::Utc::now(),
        },
        ChatMessage {
            role: "user".to_string(),
            content: "old context ".repeat(400),
            attachments: Vec::new(),
            created_at: chrono::Utc::now(),
        },
        ChatMessage {
            role: "assistant".to_string(),
            content: "old answer ".repeat(400),
            attachments: Vec::new(),
            created_at: chrono::Utc::now(),
        },
        ChatMessage {
            role: "user".to_string(),
            content: "latest request: keep me".to_string(),
            attachments: Vec::new(),
            created_at: chrono::Utc::now(),
        },
    ];

    let (repaired, decision, changed) = trim_chat_messages_to_provider_budget(messages, &model)?;

    assert!(changed);
    assert_ne!(decision.action, ContextBudgetAction::Block);
    assert!(
        repaired
            .iter()
            .any(|message| message.content.contains("Omitted messages"))
    );
    assert_eq!(
        repaired.last().map(|message| message.content.as_str()),
        Some("latest request: keep me")
    );
    assert!(
        repaired
            .iter()
            .all(|message| !message.content.contains("old context old context"))
    );
    Ok(())
}

#[test]
fn compacted_history_digest_prioritizes_recent_omitted_context_and_stays_bounded() {
    let messages = (0..20)
        .map(|index| ChatMessage {
            role: if index % 2 == 0 { "user" } else { "assistant" }.to_string(),
            content: format!("history item {index} {}", "detail ".repeat(200)),
            attachments: Vec::new(),
            created_at: chrono::Utc::now(),
        })
        .collect::<Vec<_>>();

    let digest = compact_omitted_conversation(&messages, 1_200);

    assert!(digest.contains("Compacted messages: 20"));
    assert!(digest.contains("history item 19"));
    assert!(digest.chars().count() <= 1_200);
}

#[test]
fn fitted_conversation_includes_digest_without_exceeding_budget() {
    let messages = vec![
        ChatMessage {
            role: "user".to_string(),
            content: "old task: repair context compaction".to_string(),
            attachments: Vec::new(),
            created_at: chrono::Utc::now(),
        },
        ChatMessage {
            role: "assistant".to_string(),
            content: "a".repeat(3_500),
            attachments: Vec::new(),
            created_at: chrono::Utc::now(),
        },
        ChatMessage {
            role: "user".to_string(),
            content: "continue".to_string(),
            attachments: Vec::new(),
            created_at: chrono::Utc::now(),
        },
    ];

    let fitted = fit_conversation_messages_to_budget(messages, 4_000);
    let total_chars = fitted
        .iter()
        .map(|message| message.content.chars().count())
        .sum::<usize>();

    assert!(total_chars <= 4_000);
    assert!(fitted[0].content.contains("repair context compaction"));
    assert_eq!(
        fitted.last().map(|message| message.content.as_str()),
        Some("continue")
    );
}

#[test]
fn truncating_a_message_honors_even_a_tiny_character_budget() {
    let message = ChatMessage {
        role: "assistant".to_string(),
        content: "content that cannot fit".to_string(),
        attachments: Vec::new(),
        created_at: chrono::Utc::now(),
    };

    for budget in [0, 1, 16, 128] {
        let truncated = truncate_conversation_message(&message, budget);
        assert!(truncated.content.chars().count() <= budget);
    }
}

#[test]
fn session_limits_are_isolated_and_ephemeral() {
    let model = ModelInfo {
        name: "fixture".into(),
        provider: "demo".into(),
        display_name: None,
        context_window: None,
        supports_streaming: true,
        enabled: true,
        metadata: BTreeMap::new(),
    };
    let mut first = SessionState::new(".", vec![], vec![]);
    let mut second = first.clone();
    first.tool_round_limit = std::num::NonZeroUsize::new(2);
    second.tool_round_limit = std::num::NonZeroUsize::new(5);
    assert_eq!(
        turn_tool_rounds(&model_with_session_reasoning(&model, &first)),
        2
    );
    assert_eq!(
        turn_tool_rounds(&model_with_session_reasoning(&model, &second)),
        5
    );
    assert!(model.metadata.is_empty());
    let resumed: SessionState = serde_json::from_value(json!(first)).unwrap();
    assert!(resumed.tool_round_limit.is_none());
}

#[test]
fn default_tool_round_limit_is_unlimited() {
    let _guard = TOOL_ROUND_LIMIT_TEST_LOCK.lock().unwrap();
    let previous = RUNTIME_MAX_TOOL_ROUNDS.swap(0, Ordering::Relaxed);
    assert_eq!(configured_max_tool_rounds(), None);
    assert_eq!(configured_max_tool_rounds_label(), "unlimited");
    RUNTIME_MAX_TOOL_ROUNDS.store(previous, Ordering::Relaxed);
}

#[test]
fn runtime_tool_round_limit_override_still_applies() {
    let _guard = TOOL_ROUND_LIMIT_TEST_LOCK.lock().unwrap();
    let previous = RUNTIME_MAX_TOOL_ROUNDS.swap(0, Ordering::Relaxed);
    assert_eq!(set_runtime_max_tool_rounds(Some(3)), Some(3));
    assert_eq!(configured_max_tool_rounds(), Some(3));
    RUNTIME_MAX_TOOL_ROUNDS.store(previous, Ordering::Relaxed);
}

#[test]
fn completed_tool_observation_marks_tool_errors_failed() {
    let observation = completed_tool_observation("run_tests", "TestsFailed: one test failed");
    assert!(observation.contains("status: failed"));
}

#[test]
fn same_round_batch_decision_executes_read_only_siblings_only() {
    assert_eq!(
        same_round_tool_batch_decision(0, "write_file"),
        ToolBatchDecision::Execute
    );
    assert_eq!(
        same_round_tool_batch_decision(1, "read_file"),
        ToolBatchDecision::Execute
    );
    assert_eq!(
        same_round_tool_batch_decision(1, "list_files"),
        ToolBatchDecision::Execute
    );
    assert_eq!(
        same_round_tool_batch_decision(1, "cms_recall"),
        ToolBatchDecision::Execute
    );
    assert_eq!(
        same_round_tool_batch_decision(1, "write_file"),
        ToolBatchDecision::Defer
    );
    assert_eq!(
        same_round_tool_batch_decision(1, "run_command"),
        ToolBatchDecision::Defer
    );
}

#[test]
fn openai_tool_loop_executes_read_only_sibling_same_round_and_defers_write() -> anyhow::Result<()> {
    let model = ModelInfo {
        name: "gpt-test".to_string(),
        provider: "openai".to_string(),
        display_name: None,
        context_window: Some(200000),
        supports_streaming: false,
        enabled: true,
        metadata: Default::default(),
    };
    let messages = vec![ChatMessage {
        role: "user".to_string(),
        content: "inspect files".to_string(),
        attachments: Vec::new(),
        created_at: chrono::Utc::now(),
    }];
    let tools = vec![
        json!({
            "name": "read_file",
            "description": "read",
            "parameters": {"type": "object", "properties": {}},
        }),
        json!({
            "name": "list_files",
            "description": "list",
            "parameters": {"type": "object", "properties": {}},
        }),
        json!({
            "name": "write_file",
            "description": "write",
            "parameters": {"type": "object", "properties": {}},
        }),
    ];
    let mut post_calls = 0usize;
    let mut payload_parallel = None;
    let mut post = |payload: Value| -> anyhow::Result<Value> {
        post_calls += 1;
        if post_calls == 1 {
            payload_parallel = payload.get("parallel_tool_calls").and_then(Value::as_bool);
            Ok(json!({
                "choices": [{
                    "message": {
                        "content": "",
                        "tool_calls": [
                            {"id": "call_1", "type": "function", "function": {"name": "read_file", "arguments": "{\"path\":\"a.rs\"}"}},
                            {"id": "call_2", "type": "function", "function": {"name": "list_files", "arguments": "{\"path\":\"src\"}"}},
                            {"id": "call_3", "type": "function", "function": {"name": "write_file", "arguments": "{\"path\":\"x\",\"content\":\"y\"}"}}
                        ]
                    }
                }]
            }))
        } else {
            Ok(json!({"choices": [{"message": {"content": "done"}}]}))
        }
    };
    let mut executed = Vec::<String>::new();
    let mut execute_tool = |name: &str, _args: Map<String, Value>| -> String {
        executed.push(name.to_string());
        format!("ok from {name}")
    };

    let answer = openai_tool_loop(&model, &messages, &tools, &mut execute_tool, &mut post, 3)?;

    assert_eq!(answer, "done");
    assert_eq!(payload_parallel, Some(true));
    assert_eq!(executed, vec!["read_file", "list_files"]);
    Ok(())
}

#[test]
fn approval_required_tool_output_is_detected_before_model_followup() {
    assert!(approval_required_tool_output(
        "Risky tool requires human approval: write_file; approval_id=apr_123"
    ));
    assert!(approval_required_tool_output(
        "ApprovalRequired: Human approval required; approval_id=apr_456"
    ));
    assert!(approval_required_tool_output(
        "Command network access requires human approval: git fetch; approval_id=apr_789"
    ));
    assert!(!approval_required_tool_output("normal tool output"));
    assert!(!approval_required_tool_output(
        r#"ok: read file

```typescript
const message = "approval_id=apr_123";
```"#
    ));
}

#[test]
fn tool_round_limit_returns_recovery_guidance_instead_of_error_when_observations_exist() {
    let observations = vec![(
        "run_tests".to_string(),
        completed_tool_observation("run_tests", "TestsFailed: one test failed"),
    )];
    let result = tool_round_limit_result(&observations, 1)
        .expect("observed tool loops should produce a recoverable summary");
    assert!(result.contains("Tool-call round limit reached"));
    assert!(result.contains("Recovery guidance"));
    assert!(result.contains("do not repeat the same failed tool call"));
}

#[test]
fn tool_round_limit_without_observations_is_recoverable() {
    let result =
        tool_round_limit_result(&[], 12).expect("tool loop limit should not fail the whole turn");
    assert!(result.contains("Tool-call round limit reached"));
    assert!(result.contains("No completed tool observation was recorded"));
    assert!(result.contains("12-round limit"));
}

#[test]
fn responses_stream_hides_reasoning_summary_and_streams_answer() -> anyhow::Result<()> {
    let body = concat!(
        r#"data: {"type":"response.reasoning_summary_text.delta","delta":"Checking context."}

"#,
        r#"data: {"type":"response.output_text.delta","delta":"Final answer."}

"#,
        r#"data: {"type":"response.completed","response":{"id":"resp_1","output_text":"Final answer.","output":[]}}

"#,
        "data: [DONE]\n\n"
    );
    let mut visible = String::new();
    let value = parse_response_sse_value(body, &mut |delta| visible.push_str(delta))?;

    assert_eq!(
        value.get("output_text").and_then(Value::as_str),
        Some("Final answer.")
    );
    assert_eq!(visible, "Final answer.");
    assert!(!visible.contains("Thinking trace"));
    assert!(!visible.contains("Checking context."));
    Ok(())
}

#[test]
fn openai_compatible_provider_response_extracts_base64_media_artifact() {
    let response = json!({
        "choices": [{
            "message": {
                "content": [
                    {"type": "text", "text": "Here is the image."},
                    {
                        "type": "image/png",
                        "data": STANDARD.encode(b"fake png bytes"),
                        "filename": "render.png"
                    }
                ]
            }
        }],
        "usage": {"prompt_tokens": 1, "completion_tokens": 2}
    });

    let parsed = openai_compatible_provider_response(&response);

    assert_eq!(parsed.content, "Here is the image.");
    assert_eq!(parsed.artifacts.len(), 1);
    assert_eq!(parsed.artifacts[0].kind, "image");
    assert_eq!(parsed.artifacts[0].mime_type, "image/png");
    assert_eq!(parsed.artifacts[0].bytes, b"fake png bytes");
    assert_eq!(
        parsed.artifacts[0].suggested_filename.as_deref(),
        Some("render.png")
    );
    assert_eq!(
        parsed.usage,
        Some(TokenUsage {
            input_tokens: 1,
            output_tokens: 2,
        })
    );
}

#[test]
fn responses_provider_response_extracts_image_generation_result_without_mime() {
    let png = b"\x89PNG\r\n\x1a\nrest";
    let response = json!({
        "output": [{
            "type": "image_generation_call",
            "result": STANDARD.encode(png)
        }]
    });

    let parsed = responses_provider_response(&response);

    assert_eq!(parsed.artifacts.len(), 1);
    assert_eq!(parsed.artifacts[0].kind, "image");
    assert_eq!(parsed.artifacts[0].mime_type, "image/png");
    assert_eq!(parsed.artifacts[0].bytes, png);
}

#[test]
fn grok_imagine_uses_images_generations_payload_without_system_prompt() -> anyhow::Result<()> {
    let model = ModelInfo {
        name: "grok-imagine".to_string(),
        provider: "xai".to_string(),
        display_name: None,
        context_window: None,
        supports_streaming: false,
        enabled: true,
        metadata: Default::default(),
    };
    let config = ProviderConfig {
        name: "xai-hbse".to_string(),
        display_name: None,
        kind: "hbse_openai_compatible".to_string(),
        api_key_env: None,
        base_url: Some("https://api.x.ai/v1".to_string()),
        auth_type: "hbse".to_string(),
        enabled: true,
        metadata: Default::default(),
    };
    let messages = vec![
        ChatMessage {
            role: "system".to_string(),
            content: "do not include me".to_string(),
            attachments: Vec::new(),
            created_at: chrono::Utc::now(),
        },
        ChatMessage {
            role: "user".to_string(),
            content: "create a highly detailed Vegvisir".to_string(),
            attachments: Vec::new(),
            created_at: chrono::Utc::now(),
        },
    ];

    assert!(model_uses_images_generations_api(&model));
    let payload = image_generation_payload(&messages, &model, &config)?;

    assert_eq!(payload["model"], "grok-imagine");
    assert_eq!(payload["prompt"], "create a highly detailed Vegvisir");
    assert_eq!(payload["response_format"], "b64_json");
    assert!(!payload.to_string().contains("do not include me"));
    Ok(())
}

#[test]
fn image_generation_provider_response_extracts_data_url_artifact() {
    let png = b"\x89PNG\r\n\x1a\nrest";
    let response = json!({
        "created": 123,
        "data": [{
            "url": format!("data:image/png;base64,{}", STANDARD.encode(png)),
            "revised_prompt": "ornate Vegvisir"
        }]
    });

    let parsed = image_generation_provider_response(&response);

    assert!(parsed.content.contains("ornate Vegvisir"));
    assert_eq!(parsed.artifacts.len(), 1);
    assert_eq!(parsed.artifacts[0].kind, "image");
    assert_eq!(parsed.artifacts[0].mime_type, "image/png");
    assert_eq!(parsed.artifacts[0].bytes, png);
}

#[test]
fn generated_artifacts_are_saved_under_workspace_generated_dir() -> anyhow::Result<()> {
    let temp = tempfile::tempdir()?;
    let session = SessionState::new(temp.path(), Vec::new(), Vec::new());
    let artifacts = vec![ProviderGeneratedArtifact {
        kind: "video".to_string(),
        mime_type: "video/mp4".to_string(),
        bytes: b"video bytes".to_vec(),
        suggested_filename: Some("../clip.mp4".to_string()),
    }];

    let attachments = save_generated_artifacts(&session, &artifacts)?;

    assert_eq!(attachments.len(), 1);
    assert_eq!(attachments[0].kind, "video");
    assert_eq!(attachments[0].mime_type.as_deref(), Some("video/mp4"));
    assert_eq!(attachments[0].size_bytes, Some(11));
    let saved_path = PathBuf::from(&attachments[0].path);
    assert!(saved_path.starts_with(temp.path().join(".vegvisir/generated")));
    assert_eq!(fs::read(saved_path)?, b"video bytes");
    Ok(())
}

#[test]
fn anthropic_sse_usage_includes_prompt_cache_tokens() -> anyhow::Result<()> {
    let body = concat!(
        r#"data: {"type":"message_start","message":{"usage":{"input_tokens":10,"cache_creation_input_tokens":20,"cache_read_input_tokens":30}}}"#,
        "

",
        r#"data: {"type":"content_block_delta","delta":{"text":"cached answer"}}"#,
        "

",
        r#"data: {"type":"message_delta","usage":{"output_tokens":7}}"#,
        "

",
        "data: [DONE]

"
    );
    let response = parse_anthropic_sse_response(body)?;

    assert_eq!(response.content, "cached answer");
    assert_eq!(
        response.usage,
        Some(TokenUsage {
            input_tokens: 60,
            output_tokens: 7,
        })
    );
    Ok(())
}

#[test]
fn anthropic_cache_control_applies_only_to_anthropic_payloads() {
    let messages = vec![
        ChatMessage {
            role: "system".to_string(),
            content: "Stable Vegvisir system prompt".to_string(),
            attachments: Vec::new(),
            created_at: chrono::Utc::now(),
        },
        ChatMessage {
            role: "user".to_string(),
            content: "Dynamic turn".to_string(),
            attachments: Vec::new(),
            created_at: chrono::Utc::now(),
        },
    ];
    let model = ModelInfo {
        name: "claude-test".to_string(),
        provider: "anthropic".to_string(),
        display_name: None,
        context_window: Some(200000),
        supports_streaming: true,
        enabled: true,
        metadata: Default::default(),
    };

    let anthropic = anthropic_messages_payload(&messages, &model);
    assert_eq!(
        anthropic.pointer("/system/0/cache_control"),
        Some(&json!({"type": "ephemeral"}))
    );
    assert!(
        anthropic
            .pointer("/messages/0/content/cache_control")
            .is_none()
    );

    let openai = openai_messages(&messages);
    assert!(
        openai
            .iter()
            .all(|message| message.get("cache_control").is_none())
    );
    let responses = responses_payload(&messages, &model);
    assert!(responses.get("cache_control").is_none());
}

#[test]
fn session_fast_mode_minimizes_supported_openai_reasoning() {
    let model = ModelInfo {
        name: "gpt-fast".to_string(),
        provider: "openai".to_string(),
        display_name: None,
        context_window: Some(400000),
        supports_streaming: true,
        enabled: true,
        metadata: BTreeMap::from([
            ("fast_capable".to_string(), json!(true)),
            ("reasoning_level".to_string(), json!("high")),
            ("reasoning_summary".to_string(), json!(true)),
        ]),
    };
    let mut session = SessionState::new("/tmp/workspace", Vec::new(), Vec::new());
    session.fast_mode = true;

    let fast_model = model_with_session_reasoning(&model, &session);

    assert_eq!(
        fast_model
            .metadata
            .get("reasoning_effort")
            .and_then(Value::as_str),
        Some("minimal")
    );
    assert_eq!(fast_model.metadata.get("fast_mode"), Some(&json!(true)));
}

#[test]
fn session_fast_mode_disables_supported_anthropic_thinking() {
    let model = ModelInfo {
        name: "claude-fast".to_string(),
        provider: "anthropic".to_string(),
        display_name: None,
        context_window: Some(200000),
        supports_streaming: true,
        enabled: true,
        metadata: BTreeMap::from([
            ("fast_capable".to_string(), json!(true)),
            ("reasoning_level".to_string(), json!("high")),
        ]),
    };
    let mut session = SessionState::new("/tmp/workspace", Vec::new(), Vec::new());
    session.fast_mode = true;

    let fast_model = model_with_session_reasoning(&model, &session);

    assert!(anthropic_thinking_budget_tokens(&fast_model).is_none());
    assert_eq!(fast_model.metadata.get("fast_mode"), Some(&json!(true)));
}

#[test]
fn openai_responses_payload_requests_reasoning_summary_for_reasoning_models() {
    let model = ModelInfo {
        name: "gpt-5.5".to_string(),
        provider: "openai".to_string(),
        display_name: None,
        context_window: Some(400000),
        supports_streaming: true,
        enabled: true,
        metadata: Default::default(),
    };
    let payload = responses_payload(&[], &model);

    assert_eq!(
        payload
            .pointer("/reasoning/summary")
            .and_then(Value::as_str),
        Some("auto")
    );
}

#[test]
fn session_conversation_messages_includes_manual_context_capsule() {
    let mut session = SessionState::new("/tmp/workspace", Vec::new(), Vec::new());
    session.messages.push(ChatMessage {
        role: "system".to_string(),
        content: "Context Capsule: manual repair\nCurrent Objective:\n- keep working".to_string(),
        attachments: Vec::new(),
        created_at: chrono::Utc::now(),
    });
    session.messages.push(ChatMessage {
        role: "system".to_string(),
        content: "Tool finished: read_file - ok".to_string(),
        attachments: Vec::new(),
        created_at: chrono::Utc::now(),
    });
    session.messages.push(ChatMessage {
        role: "user".to_string(),
        content: "continue".to_string(),
        attachments: Vec::new(),
        created_at: chrono::Utc::now(),
    });

    let provider_messages = session_conversation_messages(&session);

    assert!(provider_messages.iter().any(|message| {
        message.role == "system" && message.content.starts_with("Context Capsule:")
    }));
    assert!(
        provider_messages
            .iter()
            .all(|message| !message.content.starts_with("Tool finished:"))
    );
}

#[test]
fn automatic_compaction_mutates_session_and_keeps_latest_request() -> anyhow::Result<()> {
    let model = ModelInfo {
        name: "gpt-4o".to_string(),
        provider: "openai".to_string(),
        display_name: None,
        context_window: Some(1024),
        supports_streaming: true,
        enabled: true,
        metadata: Default::default(),
    };
    let mut session = SessionState::new("/tmp/workspace", Vec::new(), Vec::new());
    for index in 0..8 {
        session.messages.push(ChatMessage {
            role: if index % 2 == 0 { "user" } else { "assistant" }.to_string(),
            content: format!("old-{index} {}", "context ".repeat(220)),
            attachments: Vec::new(),
            created_at: chrono::Utc::now(),
        });
    }
    session.messages.push(ChatMessage {
        role: "user".to_string(),
        content: "latest request must survive".to_string(),
        attachments: Vec::new(),
        created_at: chrono::Utc::now(),
    });
    let original_count = session.messages.len();

    let decision =
        automatically_compact_session_history(&mut session, &model, "stable system context")?
            .expect("oversized session should compact automatically");

    assert!(matches!(
        decision.action,
        ContextBudgetAction::CompactRecommended | ContextBudgetAction::Block
    ));
    assert!(session.messages.len() < original_count);
    assert!(session.messages.first().is_some_and(|message| {
        message
            .content
            .starts_with("Earlier conversation history was compacted by Vegvisir")
    }));
    assert_eq!(
        session
            .messages
            .last()
            .map(|message| message.content.as_str()),
        Some("latest request must survive")
    );
    Ok(())
}

#[test]
fn session_conversation_messages_uses_recent_bounded_suffix() {
    let mut session = SessionState::new("/tmp/workspace", Vec::new(), Vec::new());
    session.context_limit = 20_000;
    session.messages.push(ChatMessage {
        role: "user".to_string(),
        content: "old request".to_string(),
        attachments: Vec::new(),
        created_at: chrono::Utc::now(),
    });
    session.messages.push(ChatMessage {
        role: "assistant".to_string(),
        content: "x".repeat(60_000),
        attachments: Vec::new(),
        created_at: chrono::Utc::now(),
    });
    session.messages.push(ChatMessage {
        role: "system".to_string(),
        content: "Tool finished: read_file - ok: ".to_string() + &"y".repeat(60_000),
        attachments: Vec::new(),
        created_at: chrono::Utc::now(),
    });
    session.messages.push(ChatMessage {
        role: "user".to_string(),
        content: "latest request".to_string(),
        attachments: Vec::new(),
        created_at: chrono::Utc::now(),
    });

    let provider_messages = session_conversation_messages(&session);
    let total_chars = provider_messages
        .iter()
        .map(|message| message.content.chars().count())
        .sum::<usize>();

    assert!(total_chars <= provider_history_char_budget(&session));
    assert!(provider_messages.first().is_some_and(|message| {
        message.role == "system"
            && message
                .content
                .contains("Earlier conversation history was compacted")
            && message.content.contains("old request")
    }));
    assert!(
        provider_messages[0].content.chars().count()
            <= (provider_history_char_budget(&session) / 5).clamp(1_024, 12_000)
    );
    assert!(
        provider_messages
            .iter()
            .all(|message| !message.content.starts_with("Tool finished: read_file"))
    );
    assert_eq!(
        provider_messages
            .last()
            .map(|message| message.content.as_str()),
        Some("latest request")
    );
}
