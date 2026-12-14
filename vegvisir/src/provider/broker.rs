use super::*;

pub(super) fn hbse_provider_http(
    config: &ProviderConfig,
    accept: &str,
    body: String,
) -> anyhow::Result<Value> {
    let base_url = config
        .base_url
        .as_deref()
        .ok_or_else(|| anyhow::anyhow!("Provider {} has no base_url", config.name))?;
    hbse_provider_http_with_url(
        config,
        &format!("{}/chat/completions", base_url.trim_end_matches('/')),
        accept,
        body,
    )
}

pub(super) fn hbse_provider_http_with_url(
    config: &ProviderConfig,
    url: &str,
    accept: &str,
    body: String,
) -> anyhow::Result<Value> {
    hbse_provider_http_with_url_and_purpose(config, url, accept, body, None)
}

pub(super) fn hbse_provider_http_with_url_and_purpose(
    config: &ProviderConfig,
    url: &str,
    accept: &str,
    body: String,
    purpose_override: Option<&str>,
) -> anyhow::Result<Value> {
    hbse_provider_http_with_url_and_headers_and_purpose(
        config,
        url,
        accept,
        body,
        json!({
            "Content-Type": "application/json",
            "Accept": accept,
        }),
        purpose_override,
    )
}

pub(super) fn hbse_provider_http_with_url_and_headers(
    config: &ProviderConfig,
    url: &str,
    accept: &str,
    body: String,
    headers: Value,
) -> anyhow::Result<Value> {
    hbse_provider_http_with_url_and_headers_and_purpose(config, url, accept, body, headers, None)
}

fn hbse_provider_http_with_url_and_headers_and_purpose(
    config: &ProviderConfig,
    url: &str,
    _accept: &str,
    body: String,
    headers: Value,
    purpose_override: Option<&str>,
) -> anyhow::Result<Value> {
    if body.len() > MAX_PROVIDER_REQUEST_BYTES {
        anyhow::bail!(
            "Vegvisir blocked an oversized {} HBSE provider request: {} bytes exceeds the {} MiB request bound",
            config.name,
            body.len(),
            MAX_PROVIDER_REQUEST_BYTES / (1024 * 1024)
        );
    }
    let socket_path = hbse_socket_path(config);
    let secret_ref = hbse_secret_ref(config)?;
    let consumer = config
        .metadata
        .get("hbse_consumer")
        .and_then(Value::as_str)
        .map(str::to_string)
        .unwrap_or_else(|| format!("vegvisir.provider.{}", config.name));
    let purpose = purpose_override.unwrap_or_else(|| {
        config
            .metadata
            .get("hbse_purpose")
            .and_then(Value::as_str)
            .unwrap_or("model.chat")
    });
    let payload = json!({
        "command": "provider_http",
        "secret_ref": secret_ref,
        "consumer": consumer,
        "purpose": purpose,
        "method": "POST",
        "url": url,
        "headers": headers,
        "body": body,
        "credential_header": config.metadata.get("credential_header").and_then(Value::as_str).unwrap_or("Authorization"),
        "credential_prefix": config.metadata.get("credential_prefix").and_then(Value::as_str).unwrap_or("Bearer "),
        "timeout_seconds": 120,
    });
    let mut stream = UnixStream::connect(&socket_path)
        .map_err(|error| anyhow::anyhow!("HBSE broker unavailable: {error}"))?;
    stream.write_all(serde_json::to_string(&payload)?.as_bytes())?;
    stream.write_all(b"\n")?;
    let response = read_json_line(&mut stream)?;
    if !response.get("ok").and_then(Value::as_bool).unwrap_or(false) {
        let message = response
            .get("error")
            .and_then(|error| error.get("message"))
            .and_then(Value::as_str)
            .map(str::to_string)
            .or_else(|| response.get("error").map(Value::to_string))
            .unwrap_or_else(|| "unknown HBSE broker error".to_string());
        anyhow::bail!("HBSE broker denied provider request: {message}");
    }
    Ok(response)
}

fn hbse_socket_path(config: &ProviderConfig) -> PathBuf {
    hbse_default_or_configured_socket(config)
}

pub fn hbse_default_or_configured_socket(config: &ProviderConfig) -> PathBuf {
    if let Some(path) = config.metadata.get("hbse_socket").and_then(Value::as_str) {
        return PathBuf::from(path);
    }
    if let Some(path) = std::env::var_os("HBSE_BROKER_SOCKET") {
        return PathBuf::from(path);
    }
    if let Some(runtime_dir) = std::env::var_os("XDG_RUNTIME_DIR") {
        return PathBuf::from(runtime_dir).join("hbse").join("broker.sock");
    }
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
        .join(".local")
        .join("share")
        .join("hbse")
        .join("broker.sock")
}

fn hbse_secret_ref(config: &ProviderConfig) -> anyhow::Result<String> {
    config
        .metadata
        .get("hbse_secret_ref")
        .and_then(Value::as_str)
        .map(str::to_string)
        .or_else(|| std::env::var("HBSE_PROVIDER_SECRET_REF").ok())
        .ok_or_else(|| {
            anyhow::anyhow!(
                "Set HBSE_PROVIDER_SECRET_REF or provider metadata hbse_secret_ref to use HBSE-routed providers."
            )
        })
}

pub(super) fn provider_http_json_body(
    provider_name: &str,
    response: Value,
) -> anyhow::Result<Value> {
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
            "{provider_name} request failed through HBSE: {status} {}",
            body.chars().take(400).collect::<String>()
        );
    }
    Ok(serde_json::from_str(&body)?)
}

fn read_json_line(stream: &mut UnixStream) -> anyhow::Result<Value> {
    let mut bytes = Vec::new();
    let mut buffer = [0_u8; 4096];
    loop {
        let n = stream.read(&mut buffer)?;
        if n == 0 {
            break;
        }
        bytes.extend_from_slice(&buffer[..n]);
        if bytes.len() > MAX_PROVIDER_RESPONSE_BODY_BYTES {
            anyhow::bail!(
                "Vegvisir rejected an oversized HBSE provider response: more than {} MiB before the JSON line terminator",
                MAX_PROVIDER_RESPONSE_BODY_BYTES / (1024 * 1024)
            );
        }
        if buffer[..n].contains(&b'\n') {
            break;
        }
    }
    let line = bytes.split(|byte| *byte == b'\n').next().unwrap_or(&bytes);
    Ok(serde_json::from_slice(line)?)
}
