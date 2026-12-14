use super::*;
use std::{
    io::{BufRead, BufReader, Read},
    sync::mpsc,
    thread,
    time::Duration,
};

#[test]
fn events_arrive_before_the_producer_finishes() -> anyhow::Result<()> {
    let server = Server::http("127.0.0.1:0").unwrap();
    let url = format!("http://{}/v1/responses", server.server_addr());
    let (tx, rx) = mpsc::channel();
    let producer = thread::spawn(move || {
        let request = server
            .recv_timeout(Duration::from_secs(10))
            .unwrap()
            .unwrap();
        let mut events = Stream::start(request).unwrap();
        events.event(json!({"delta":"☀\n"})).unwrap();
        // A buffering implementation deadlocks here until the timeout.
        rx.recv_timeout(Duration::from_secs(5)).unwrap();
        events.event(json!({"delta":"second"})).unwrap();
        events.finish().unwrap();
    });
    let response = ureq::get(&url).timeout(Duration::from_secs(10)).call()?;
    assert_eq!(response.header("Content-Type"), Some("text/event-stream"));
    let mut reader = BufReader::new(response.into_reader());
    let mut first = String::new();
    reader.read_line(&mut first)?;
    assert_eq!(first, "data: {\"delta\":\"☀\\n\"}\n");
    tx.send(())?;
    let mut tail = String::new();
    reader.read_to_string(&mut tail)?;
    assert_eq!(tail, "\ndata: {\"delta\":\"second\"}\n\ndata: [DONE]\n\n");
    producer.join().unwrap();
    Ok(())
}

fn post(
    sessions: &mut Sessions,
    options: &CompatServerOptions,
    path: &str,
    body: String,
) -> anyhow::Result<(u16, String)> {
    let server = Server::http("127.0.0.1:0").unwrap();
    let url = format!("http://{}{path}", server.server_addr());
    let client = thread::spawn(move || {
        let result = ureq::post(&url)
            .timeout(Duration::from_secs(20))
            .send_string(&body);
        let response = match result {
            Ok(response) | Err(ureq::Error::Status(_, response)) => response,
            Err(e) => panic!("request failed: {e}"),
        };
        (response.status(), response.into_string().unwrap())
    });
    let request = server.recv_timeout(Duration::from_secs(10))?.unwrap();
    handle_request(request, sessions, options)?;
    Ok(client.join().unwrap())
}

fn options(path: &std::path::Path) -> CompatServerOptions {
    CompatServerOptions {
        host: "127.0.0.1".into(),
        port: 0,
        workspace: path.into(),
        provider: Some("demo".into()),
        model: Some("demo-local".into()),
        agent: None,
        dangerously_bypass_approvals_and_sandbox: false,
    }
}

#[test]
fn invalid_input_returns_json_without_creating_sessions() -> anyhow::Result<()> {
    let root = tempfile::tempdir()?;
    let mut sessions = Sessions::default();
    for (path, body) in [
        ("/chat/completions", "{"),
        ("/v1/chat/completions", r#"{"messages":[]}"#),
        ("/responses", r#"{"input":"  "}"#),
    ] {
        let (code, text) = post(&mut sessions, &options(root.path()), path, body.into())?;
        assert_eq!(code, 400);
        assert_eq!(
            serde_json::from_str::<Value>(&text)?["error"]["type"],
            "invalid_request_error"
        );
    }
    assert!(sessions.apps.is_empty());
    Ok(())
}

#[test]
fn demo_turns_link_responses_and_report_per_turn_usage() -> anyhow::Result<()> {
    let root = tempfile::tempdir()?;
    let opts = options(root.path());
    let mut sessions = Sessions::default();
    let mut app = TuiApplication::with_data_root(root.path(), root.path().join("state"))?;
    app.session.current_provider = "demo".into();
    app.session.current_model = "demo-local".into();
    sessions.apps.insert("thread".into(), app);
    let (status, body) = post(
        &mut sessions,
        &opts,
        "/v1/responses",
        json!({
            "conversation_id":"thread",
            "input":[{"role":"user","content":[{"type":"input_text","text":"hello"}]}]
        })
        .to_string(),
    )?;
    assert_eq!(status, 200);
    let response: Value = serde_json::from_str(&body)?;
    assert!(
        response["output_text"]
            .as_str()
            .unwrap()
            .contains("Demo response")
    );
    let first = response["usage"]["total_tokens"].as_u64().unwrap();
    assert!(first > 0);
    let (_, body) = post(
        &mut sessions,
        &opts,
        "/responses",
        json!({
            "previous_response_id":response["id"],"input":"continue","stream":true
        })
        .to_string(),
    )?;
    let events = frames(&body);
    let completed = &events.last().unwrap()["response"];
    assert_eq!(events[0]["response_id"], completed["id"]);
    assert_eq!(sessions.apps.len(), 1);
    let second = completed["usage"]["total_tokens"].as_u64().unwrap();
    assert_eq!(sessions.apps["thread"].session.tokens_used, first + second);
    let (_, body) = post(
        &mut sessions,
        &opts,
        "/v1/chat/completions",
        json!({
            "conversation_id":"thread","stream":true,"messages":[{"role":"user","content":"hey"}]
        })
        .to_string(),
    )?;
    let events = frames(&body);
    assert!(events.len() >= 2);
    assert!(events.iter().all(|event| event["id"] == events[0]["id"]));
    assert_eq!(
        events.last().unwrap()["choices"][0]["finish_reason"],
        "stop"
    );
    assert!(
        events.last().unwrap()["usage"]["total_tokens"]
            .as_u64()
            .unwrap()
            > 0
    );
    Ok(())
}

fn frames(body: &str) -> Vec<Value> {
    body.strip_suffix("data: [DONE]\n\n")
        .unwrap()
        .lines()
        .filter_map(|line| line.strip_prefix("data: "))
        .map(|text| serde_json::from_str(text).unwrap())
        .collect()
}

#[test]
fn http_10_buffers_events_with_a_content_length() -> anyhow::Result<()> {
    use std::io::Write;
    let server = Server::http("127.0.0.1:0").unwrap();
    let mut client = std::net::TcpStream::connect(server.server_addr().to_ip().unwrap())?;
    client.set_read_timeout(Some(Duration::from_secs(5)))?;
    client.write_all(b"GET / HTTP/1.0\r\nConnection: close\r\n\r\n")?;
    let mut stream = Stream::start(server.recv_timeout(Duration::from_secs(5))?.unwrap())?;
    stream.event(json!({"delta":"hello"}))?;
    stream.finish()?;
    let mut body = String::new();
    client.read_to_string(&mut body)?;
    assert!(body.to_lowercase().contains("content-length:"));
    assert!(body.ends_with("data: {\"delta\":\"hello\"}\n\ndata: [DONE]\n\n"));
    Ok(())
}

#[test]
fn recent_response_lookup_is_bounded_and_preserves_legacy_keys() {
    let mut sessions = Sessions::default();
    for i in 0..1025 {
        sessions.remember(format!("resp_{i}"), "thread".into());
    }
    assert_eq!(sessions.resolve("resp_0"), "resp_0");
    assert_eq!(sessions.resolve("resp_1"), "thread");
    assert_eq!(sessions.resolve("resp_1024"), "thread");
}
