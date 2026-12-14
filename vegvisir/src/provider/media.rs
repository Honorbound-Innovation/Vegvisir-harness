use super::*;

pub(super) fn text_with_attachment_refs(message: &ChatMessage) -> String {
    if message.attachments.is_empty() {
        return message.content.clone();
    }
    let refs = message
        .attachments
        .iter()
        .map(|item| {
            format!(
                "[attachment] {}: {} ({}, {} bytes)",
                item.kind,
                item.name.as_deref().unwrap_or(&item.path),
                item.mime_type.as_deref().unwrap_or("unknown"),
                item.size_bytes.unwrap_or(0)
            )
        })
        .collect::<Vec<_>>()
        .join("\n");
    [message.content.as_str(), refs.as_str()]
        .into_iter()
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join("\n")
}

pub(super) fn data_url(path: &str, mime_type: Option<&str>) -> anyhow::Result<String> {
    let encoded = image_attachment_base64(path)?;
    Ok(format!(
        "data:{};base64,{}",
        mime_type.unwrap_or("application/octet-stream"),
        encoded
    ))
}

pub(super) fn reserve_inline_image_bytes(attachment: &Attachment, used: &mut usize) -> bool {
    let size = attachment
        .size_bytes
        .and_then(|bytes| usize::try_from(bytes).ok())
        .or_else(|| {
            fs::metadata(&attachment.path)
                .ok()
                .and_then(|metadata| usize::try_from(metadata.len()).ok())
        });
    let Some(size) = size else {
        return false;
    };
    if size > MAX_INLINE_IMAGE_BYTES || used.saturating_add(size) > MAX_INLINE_IMAGE_TOTAL_BYTES {
        return false;
    }
    *used = used.saturating_add(size);
    true
}

pub(super) fn image_attachment_base64(path: &str) -> anyhow::Result<String> {
    let file = fs::File::open(path)?;
    let mut bytes = Vec::new();
    file.take((MAX_INLINE_IMAGE_BYTES + 1) as u64)
        .read_to_end(&mut bytes)?;
    if bytes.len() > MAX_INLINE_IMAGE_BYTES {
        anyhow::bail!(
            "Vegvisir refused to inline image attachment {path}: {} bytes exceeds the {} MiB image bound",
            bytes.len(),
            MAX_INLINE_IMAGE_BYTES / (1024 * 1024)
        );
    }
    Ok(STANDARD.encode(bytes))
}

pub(super) fn model_uses_images_generations_api(model: &ModelInfo) -> bool {
    if model
        .metadata
        .get("images_generations_api")
        .or_else(|| model.metadata.get("image_generation_api"))
        .and_then(Value::as_bool)
        .unwrap_or(false)
    {
        return true;
    }
    for key in ["api_endpoint", "endpoint", "output_endpoint"] {
        if model
            .metadata
            .get(key)
            .and_then(Value::as_str)
            .is_some_and(|value| value.contains("images/generations"))
        {
            return true;
        }
    }
    let name = model.name.to_ascii_lowercase();
    name.contains("gpt-image")
        || name.contains("dall-e")
        || name.contains("grok-imagine")
        || name.contains("imagen")
        || name.contains("image-generation")
}

fn image_generation_prompt(messages: &[ChatMessage]) -> anyhow::Result<String> {
    messages
        .iter()
        .rev()
        .find(|message| message.role == "user" && !message.content.trim().is_empty())
        .or_else(|| {
            messages
                .iter()
                .rev()
                .find(|message| !message.content.trim().is_empty())
        })
        .map(text_with_attachment_refs)
        .map(|prompt| prompt.trim().to_string())
        .filter(|prompt| !prompt.is_empty())
        .ok_or_else(|| anyhow::anyhow!("Image generation requires a non-empty prompt."))
}

pub(super) fn image_generation_payload(
    messages: &[ChatMessage],
    model: &ModelInfo,
    config: &ProviderConfig,
) -> anyhow::Result<Value> {
    let mut payload = json!({
        "model": model.name,
        "prompt": image_generation_prompt(messages)?,
    });
    if let Some(size) = model
        .metadata
        .get("image_size")
        .or_else(|| config.metadata.get("image_size"))
        .and_then(Value::as_str)
    {
        payload["size"] = Value::String(size.to_string());
    }
    if let Some(quality) = model
        .metadata
        .get("image_quality")
        .or_else(|| config.metadata.get("image_quality"))
        .and_then(Value::as_str)
    {
        payload["quality"] = Value::String(quality.to_string());
    }
    if let Some(style) = model
        .metadata
        .get("image_style")
        .or_else(|| config.metadata.get("image_style"))
        .and_then(Value::as_str)
    {
        payload["style"] = Value::String(style.to_string());
    }
    if let Some(n) = model
        .metadata
        .get("image_count")
        .or_else(|| config.metadata.get("image_count"))
        .and_then(Value::as_u64)
    {
        payload["n"] = Value::Number(n.into());
    }
    let response_format = model
        .metadata
        .get("image_response_format")
        .or_else(|| config.metadata.get("image_response_format"))
        .and_then(Value::as_str)
        .or_else(|| {
            (config.name == "xai" || config.name == "xai-hbse" || model.provider == "xai")
                .then_some("b64_json")
        });
    if let Some(response_format) = response_format {
        payload["response_format"] = Value::String(response_format.to_string());
    }
    Ok(payload)
}

pub(super) fn image_generation_provider_response(response: &Value) -> ProviderResponse {
    let mut provider_response = ProviderResponse {
        content: response
            .get("created")
            .and_then(Value::as_i64)
            .map(|_| "Image generation completed.".to_string())
            .unwrap_or_default(),
        usage: extract_provider_usage(response),
        artifacts: extract_generated_artifacts(response),
    };
    if let Some(revised_prompt) = response
        .get("data")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|item| item.get("revised_prompt").and_then(Value::as_str))
        .next()
    {
        provider_response.content =
            format!("Image generation completed. Revised prompt: {revised_prompt}");
    }
    provider_response
}

pub(super) fn model_outputs_media(model: &ModelInfo) -> bool {
    if model
        .metadata
        .get("output_media")
        .and_then(Value::as_bool)
        .unwrap_or(false)
    {
        return true;
    }
    let media_value = |value: &Value| -> bool {
        value
            .as_str()
            .map(|text| {
                let text = text.to_ascii_lowercase();
                text.contains("image") || text.contains("video") || text.contains("audio")
            })
            .unwrap_or(false)
    };
    for key in [
        "output_modality",
        "output_modalities",
        "modalities",
        "modality",
        "model_type",
        "type",
    ] {
        if let Some(value) = model.metadata.get(key) {
            if media_value(value) {
                return true;
            }
            if value
                .as_array()
                .map(|items| items.iter().any(media_value))
                .unwrap_or(false)
            {
                return true;
            }
        }
    }
    let name = model.name.to_ascii_lowercase();
    name.contains("gpt-image")
        || name.contains("dall-e")
        || name.contains("imagen")
        || name.contains("image")
        || name.contains("imagine")
        || name.contains("sora")
        || name.contains("video")
}

pub(super) fn save_generated_artifacts(
    session: &SessionState,
    artifacts: &[ProviderGeneratedArtifact],
) -> anyhow::Result<Vec<Attachment>> {
    if artifacts.is_empty() {
        return Ok(Vec::new());
    }
    let output_dir = Path::new(&session.cwd).join(".vegvisir").join("generated");
    fs::create_dir_all(&output_dir)?;
    let timestamp = chrono::Utc::now()
        .format("%Y%m%dT%H%M%S%.3fZ")
        .to_string()
        .replace(':', "");
    artifacts
        .iter()
        .enumerate()
        .map(|(index, artifact)| {
            let fallback = format!(
                "generated-{}-{:02}.{}",
                timestamp,
                index + 1,
                extension_for_mime(&artifact.mime_type)
            );
            let filename = artifact
                .suggested_filename
                .as_deref()
                .map(sanitize_generated_filename)
                .filter(|name| !name.is_empty())
                .unwrap_or(fallback);
            let path = unique_child_path(&output_dir, &filename);
            fs::write(&path, &artifact.bytes)?;
            Ok(Attachment {
                path: path.display().to_string(),
                kind: artifact.kind.clone(),
                mime_type: Some(artifact.mime_type.clone()),
                name: path
                    .file_name()
                    .map(|name| name.to_string_lossy().to_string()),
                size_bytes: Some(artifact.bytes.len() as u64),
            })
        })
        .collect()
}

pub(super) fn response_with_generated_artifact_notice(
    content: String,
    attachments: &[Attachment],
) -> String {
    if attachments.is_empty() {
        return content;
    }
    let mut lines = Vec::new();
    if !content.trim().is_empty() {
        lines.push(content.trim_end().to_string());
    }
    lines.push("Generated media saved by Vegvisir:".to_string());
    lines.extend(attachments.iter().map(|attachment| {
        format!(
            "- {} ({}, {} bytes)",
            attachment.path,
            attachment
                .mime_type
                .as_deref()
                .unwrap_or("application/octet-stream"),
            attachment.size_bytes.unwrap_or(0)
        )
    }));
    lines.join("\n")
}

fn extension_for_mime(mime_type: &str) -> &'static str {
    match mime_type.split(';').next().unwrap_or(mime_type).trim() {
        "image/png" => "png",
        "image/jpeg" | "image/jpg" => "jpg",
        "image/webp" => "webp",
        "image/gif" => "gif",
        "image/svg+xml" => "svg",
        "video/mp4" => "mp4",
        "video/webm" => "webm",
        "video/quicktime" => "mov",
        "audio/mpeg" => "mp3",
        "audio/wav" | "audio/wave" => "wav",
        "audio/ogg" => "ogg",
        _ => "bin",
    }
}

fn sanitize_generated_filename(name: &str) -> String {
    let sanitized = name
        .chars()
        .map(|ch| match ch {
            'a'..='z' | 'A'..='Z' | '0'..='9' | '.' | '-' | '_' => ch,
            _ => '-',
        })
        .collect::<String>()
        .trim_matches(['.', '-'])
        .to_string();
    if sanitized.is_empty() || sanitized == "." || sanitized == ".." {
        String::new()
    } else {
        sanitized
    }
}

fn unique_child_path(dir: &Path, filename: &str) -> PathBuf {
    let path = dir.join(filename);
    if !path.exists() {
        return path;
    }
    let stem = Path::new(filename)
        .file_stem()
        .map(|stem| stem.to_string_lossy().to_string())
        .filter(|stem| !stem.is_empty())
        .unwrap_or_else(|| "generated".to_string());
    let extension = Path::new(filename)
        .extension()
        .map(|extension| extension.to_string_lossy().to_string());
    for counter in 2..10_000 {
        let candidate = match &extension {
            Some(extension) => dir.join(format!("{stem}-{counter}.{extension}")),
            None => dir.join(format!("{stem}-{counter}")),
        };
        if !candidate.exists() {
            return candidate;
        }
    }
    dir.join(format!("{stem}-{}", Uuid::new_v4().simple()))
}

pub(super) fn extract_generated_artifacts(value: &Value) -> Vec<ProviderGeneratedArtifact> {
    let mut artifacts = Vec::new();
    collect_generated_artifacts(value, &mut artifacts);
    artifacts
}

fn collect_generated_artifacts(value: &Value, artifacts: &mut Vec<ProviderGeneratedArtifact>) {
    match value {
        Value::Array(items) => {
            for item in items {
                collect_generated_artifacts(item, artifacts);
            }
        }
        Value::Object(object) => {
            if let Some(artifact) = generated_artifact_from_object(object) {
                artifacts.push(artifact);
                return;
            }
            for child in object.values() {
                collect_generated_artifacts(child, artifacts);
            }
        }
        _ => {}
    }
}

fn generated_artifact_from_object(
    object: &Map<String, Value>,
) -> Option<ProviderGeneratedArtifact> {
    let (bytes, declared_mime) = if let Some(encoded) = encoded_media_from_object(object) {
        let (declared_mime, encoded) = split_optional_data_url(encoded);
        (STANDARD.decode(encoded).ok()?, declared_mime)
    } else {
        (bytes_from_media_url_object(object)?, None)
    };
    let mime_type = declared_mime
        .or_else(|| object_mime_type(object))
        .or_else(|| infer_mime_type_from_bytes(&bytes).map(str::to_string))
        .or_else(|| default_mime_type_for_generated_object(object))?;
    if !is_generated_media_mime(&mime_type) {
        return None;
    }
    let kind = media_kind_from_mime(&mime_type).to_string();
    let mut artifact = ProviderGeneratedArtifact::new(kind, mime_type, bytes);
    artifact.suggested_filename = object
        .get("filename")
        .or_else(|| object.get("file_name"))
        .or_else(|| object.get("name"))
        .and_then(Value::as_str)
        .map(str::to_string);
    Some(artifact)
}

fn bytes_from_media_url_object(object: &Map<String, Value>) -> Option<Vec<u8>> {
    let url = object.get("url")?.as_str()?;
    if let Some((_, encoded)) = url
        .strip_prefix("data:")
        .and_then(|rest| rest.split_once(','))
    {
        return STANDARD.decode(encoded).ok();
    }
    if !url.starts_with("https://") {
        return None;
    }
    let response = ureq::get(url)
        .set("Accept", "image/*,video/*,audio/*")
        .call()
        .ok()?;
    if response.status() >= 400 {
        return None;
    }
    let mut reader = response.into_reader().take(64 * 1024 * 1024);
    let mut bytes = Vec::new();
    reader.read_to_end(&mut bytes).ok()?;
    (!bytes.is_empty()).then_some(bytes)
}

fn encoded_media_from_object(object: &Map<String, Value>) -> Option<&str> {
    object
        .get("b64_json")
        .or_else(|| object.get("base64"))
        .or_else(|| object.get("bytes_base64"))
        .or_else(|| object.get("body_base64"))
        .or_else(|| object.get("data"))
        .or_else(|| {
            matches!(
                object.get("type").and_then(Value::as_str),
                Some("image_generation_call") | Some("video_generation_call")
            )
            .then(|| object.get("result"))
            .flatten()
        })
        .and_then(Value::as_str)
}

fn split_optional_data_url(encoded: &str) -> (Option<String>, &str) {
    let Some(rest) = encoded.strip_prefix("data:") else {
        return (None, encoded);
    };
    let Some((metadata, body)) = rest.split_once(',') else {
        return (None, encoded);
    };
    let mime = metadata
        .split(';')
        .next()
        .filter(|mime| mime.contains('/'))
        .map(str::to_string);
    (mime, body)
}

fn infer_mime_type_from_bytes(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some("image/png")
    } else if bytes.starts_with(b"\xff\xd8\xff") {
        Some("image/jpeg")
    } else if bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WEBP") {
        Some("image/webp")
    } else if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        Some("image/gif")
    } else if bytes.get(4..8) == Some(b"ftyp") {
        Some("video/mp4")
    } else {
        None
    }
}

fn default_mime_type_for_generated_object(object: &Map<String, Value>) -> Option<String> {
    match object.get("type").and_then(Value::as_str) {
        Some("image_generation_call") => Some("image/png".to_string()),
        Some("video_generation_call") => Some("video/mp4".to_string()),
        _ if object.contains_key("b64_json") => Some("image/png".to_string()),
        _ => None,
    }
}

fn object_mime_type(object: &Map<String, Value>) -> Option<String> {
    object
        .get("mime_type")
        .or_else(|| object.get("mimeType"))
        .or_else(|| object.get("content_type"))
        .or_else(|| object.get("contentType"))
        .and_then(Value::as_str)
        .map(str::to_string)
        .or_else(|| {
            object
                .get("type")
                .and_then(Value::as_str)
                .filter(|value| value.contains('/'))
                .map(str::to_string)
        })
        .or_else(|| {
            object
                .get("media_type")
                .and_then(Value::as_str)
                .map(str::to_string)
        })
}

fn is_generated_media_mime(mime_type: &str) -> bool {
    matches!(media_kind_from_mime(mime_type), "image" | "video" | "audio")
}

fn media_kind_from_mime(mime_type: &str) -> &'static str {
    match mime_type.split('/').next().unwrap_or_default() {
        "image" => "image",
        "video" => "video",
        "audio" => "audio",
        _ => "file",
    }
}
