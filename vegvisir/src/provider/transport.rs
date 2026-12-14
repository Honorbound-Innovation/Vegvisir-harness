use super::*;

pub(super) fn bounded_json_request_body(
    payload: &Value,
    provider_name: &str,
) -> anyhow::Result<String> {
    let body = serde_json::to_string(payload)?;
    if body.len() > MAX_PROVIDER_REQUEST_BYTES {
        anyhow::bail!(
            "Vegvisir blocked an oversized {provider_name} provider request: {} bytes exceeds the {} MiB request bound",
            body.len(),
            MAX_PROVIDER_REQUEST_BYTES / (1024 * 1024)
        );
    }
    Ok(body)
}

pub(super) fn send_provider_json(
    request: ureq::Request,
    payload: Value,
    provider_name: &str,
) -> anyhow::Result<ureq::Response> {
    let body = bounded_json_request_body(&payload, provider_name)?;
    match request.send_string(&body) {
        Ok(response) => Ok(response),
        Err(ureq::Error::Status(code, response)) => {
            let mut detail = String::new();
            let _ = response
                .into_reader()
                .take(4 * 1024)
                .read_to_string(&mut detail);
            let detail = detail.chars().take(400).collect::<String>();
            anyhow::bail!("{provider_name} request failed: {code} {detail}")
        }
        Err(error) => Err(error.into()),
    }
}

pub(super) fn read_bounded_json_response(
    response: ureq::Response,
    provider_name: &str,
) -> anyhow::Result<Value> {
    let mut body = String::new();
    let mut reader = response
        .into_reader()
        .take((MAX_PROVIDER_RESPONSE_BODY_BYTES + 1) as u64);
    reader.read_to_string(&mut body)?;
    if body.len() > MAX_PROVIDER_RESPONSE_BODY_BYTES {
        anyhow::bail!(
            "Vegvisir rejected an oversized {provider_name} provider response body: {} bytes exceeds the {} MiB response bound",
            body.len(),
            MAX_PROVIDER_RESPONSE_BODY_BYTES / (1024 * 1024)
        );
    }
    Ok(serde_json::from_str(&body)?)
}

const MAX_PROVIDER_STREAM_ATTEMPTS: usize = 2;
const PROVIDER_STREAM_RETRY_DELAY: Duration = Duration::from_millis(75);

fn is_retryable_chunk_decode_error(error: &anyhow::Error) -> bool {
    error.chain().any(|cause| {
        let message = cause.to_string().to_ascii_lowercase();
        message.contains("decoding chunks")
            || message.contains("chunk decode")
            || message.contains("chunked encoding")
    })
}

pub(super) fn stream_ureq_response_with_retry<T, Send, Parse>(
    mut send: Send,
    mut parse: Parse,
    on_delta: &mut dyn FnMut(&str),
) -> anyhow::Result<T>
where
    Send: FnMut() -> anyhow::Result<ureq::Response>,
    Parse: FnMut(ureq::Response, &mut dyn FnMut(&str)) -> anyhow::Result<T>,
{
    // A stream can fail after already yielding visible text. If the retry
    // starts from the beginning, suppress the prefix we already displayed so
    // the user sees one continuous answer rather than duplicated text.
    let mut displayed_prefix = String::new();
    let mut displayed_prefix_truncated = false;
    let mut replay_offset = 0;
    for attempt in 0..MAX_PROVIDER_STREAM_ATTEMPTS {
        let response = send()?;
        let result = {
            let mut emit = |delta: &str| {
                if attempt == 0 {
                    if !displayed_prefix_truncated {
                        let remaining =
                            MAX_PROVIDER_RESPONSE_TEXT_BYTES.saturating_sub(displayed_prefix.len());
                        let end = safe_provider_prefix_boundary(delta, remaining);
                        displayed_prefix.push_str(&delta[..end]);
                        if end < delta.len() {
                            displayed_prefix_truncated = true;
                        }
                    }
                    on_delta(delta);
                } else {
                    emit_replayed_stream_delta(
                        delta,
                        &displayed_prefix,
                        &mut replay_offset,
                        on_delta,
                    );
                }
            };
            parse(response, &mut emit)
        };
        match result {
            Ok(value) => return Ok(value),
            Err(error)
                if attempt + 1 < MAX_PROVIDER_STREAM_ATTEMPTS
                    && !displayed_prefix_truncated
                    && is_retryable_chunk_decode_error(&error) =>
            {
                thread::sleep(PROVIDER_STREAM_RETRY_DELAY);
            }
            Err(error) => return Err(error),
        }
    }
    unreachable!("provider stream retry loop must return from every attempt")
}

fn emit_replayed_stream_delta(
    delta: &str,
    displayed_prefix: &str,
    replay_offset: &mut usize,
    on_delta: &mut dyn FnMut(&str),
) {
    if delta.is_empty() {
        return;
    }
    if *replay_offset < displayed_prefix.len() {
        let remaining = &displayed_prefix[*replay_offset..];
        if remaining.starts_with(delta) {
            *replay_offset += delta.len();
            return;
        }
        if let Some(suffix) = delta.strip_prefix(remaining) {
            *replay_offset = displayed_prefix.len();
            if !suffix.is_empty() {
                on_delta(suffix);
            }
            return;
        }
        // The provider did not replay the same prefix. Do not hide a new
        // response; forward it rather than risking a truncated answer.
        *replay_offset = displayed_prefix.len();
    }
    on_delta(delta);
}

pub(super) fn append_bounded_provider_text(output: &mut String, delta: &str) -> String {
    if delta.is_empty() || output.len() >= MAX_PROVIDER_RESPONSE_TEXT_BYTES {
        return String::new();
    }
    let marker = PROVIDER_RESPONSE_TRUNCATION_MARKER;
    let content_budget = MAX_PROVIDER_RESPONSE_TEXT_BYTES
        .saturating_sub(marker.len())
        .saturating_sub(output.len());
    if delta.len() <= content_budget {
        output.push_str(delta);
        return delta.to_string();
    }

    let end = safe_provider_prefix_boundary(delta, content_budget);
    let mut emitted = delta[..end].to_string();
    output.push_str(&delta[..end]);
    let marker_budget = MAX_PROVIDER_RESPONSE_TEXT_BYTES.saturating_sub(output.len());
    let marker_end = safe_provider_prefix_boundary(marker, marker_budget);
    output.push_str(&marker[..marker_end]);
    emitted.push_str(&marker[..marker_end]);
    emitted
}

fn safe_provider_prefix_boundary(text: &str, max_bytes: usize) -> usize {
    let mut end = max_bytes.min(text.len());
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    end
}

pub(super) fn read_bounded_stream_line<R: BufRead>(
    reader: &mut R,
    line: &mut String,
) -> anyhow::Result<bool> {
    let mut bytes = Vec::new();
    loop {
        let chunk = reader.fill_buf()?;
        if chunk.is_empty() {
            break;
        }
        if let Some(newline) = chunk.iter().position(|byte| *byte == b'\n') {
            let end = newline + 1;
            if bytes.len().saturating_add(end) > MAX_PROVIDER_STREAM_LINE_BYTES {
                anyhow::bail!(
                    "Vegvisir rejected an oversized provider stream line exceeding {} MiB",
                    MAX_PROVIDER_STREAM_LINE_BYTES / (1024 * 1024)
                );
            }
            bytes.extend_from_slice(&chunk[..end]);
            reader.consume(end);
            break;
        }
        if bytes.len().saturating_add(chunk.len()) > MAX_PROVIDER_STREAM_LINE_BYTES {
            anyhow::bail!(
                "Vegvisir rejected an oversized provider stream line exceeding {} MiB",
                MAX_PROVIDER_STREAM_LINE_BYTES / (1024 * 1024)
            );
        }
        let consumed = chunk.len();
        bytes.extend_from_slice(chunk);
        reader.consume(consumed);
    }
    if bytes.is_empty() {
        return Ok(false);
    }
    *line = String::from_utf8_lossy(&bytes).into_owned();
    Ok(true)
}

pub(super) fn read_ureq_stream_body_with_retry<Send>(mut send: Send) -> anyhow::Result<String>
where
    Send: FnMut() -> anyhow::Result<ureq::Response>,
{
    for attempt in 0..MAX_PROVIDER_STREAM_ATTEMPTS {
        let response = send()?;
        let mut body = String::new();
        let mut reader = response
            .into_reader()
            .take((MAX_PROVIDER_RESPONSE_BODY_BYTES + 1) as u64);
        match reader.read_to_string(&mut body) {
            Ok(_) if body.len() > MAX_PROVIDER_RESPONSE_BODY_BYTES => {
                anyhow::bail!(
                    "Vegvisir rejected an oversized provider response body: {} bytes exceeds the {} MiB response bound",
                    body.len(),
                    MAX_PROVIDER_RESPONSE_BODY_BYTES / (1024 * 1024)
                );
            }
            Ok(_) => return Ok(body),
            Err(error) => {
                let error = anyhow::Error::from(error);
                if attempt + 1 < MAX_PROVIDER_STREAM_ATTEMPTS
                    && is_retryable_chunk_decode_error(&error)
                {
                    thread::sleep(PROVIDER_STREAM_RETRY_DELAY);
                    continue;
                }
                return Err(error);
            }
        }
    }
    unreachable!("provider stream retry loop must return from every attempt")
}
