use super::{LocalModelConfig, RefinerError, client, request_json};
#[cfg(not(test))]
use flock_sessiongraph::vault::scan_for_secrets;
use serde::Deserialize;
use serde_json::json;
use std::time::Duration;

// The transport envelope allows provider metadata. The draft inside content
// has its own strict, operation-specific schema.
#[derive(Deserialize)]
struct Completion {
    choices: Vec<Choice>,
}

#[derive(Deserialize)]
struct Choice {
    message: Message,
    finish_reason: Option<String>,
}

#[derive(Deserialize)]
struct Message {
    content: String,
}

pub(super) enum Request<'a> {
    Probe,
    Draft(&'a str),
}

pub(super) async fn complete(
    config: &LocalModelConfig,
    api_key: Option<&str>,
    purpose: Request<'_>,
    #[cfg(test)] scan_for_secrets: fn(&str) -> bool,
) -> Result<String, RefinerError> {
    let (prompt, max_tokens) = match purpose {
        Request::Probe => ("ping", 8),
        Request::Draft(prompt) => (prompt, 2048),
    };
    // Apply exactly the same outbound policy to HTTPS and local HTTP models.
    if scan_for_secrets(prompt) || scan_for_secrets(&config.model) {
        return Err(RefinerError::SecretDetected);
    }
    let mut request = client(Duration::from_secs(config.timeout_secs))?
        .post(config.url()?)
        .json(&json!({
            "model": config.model,
            "messages": [{"role":"user", "content":prompt}],
            "max_tokens": max_tokens,
            "stream": false,
        }));
    if let Some(key) = api_key {
        request = request.bearer_auth(key);
    }
    let response: Completion = request_json(request).await?;
    let choice = response
        .choices
        .into_iter()
        .next()
        .ok_or(RefinerError::InvalidResponse)?;
    let reason = choice.finish_reason.as_deref();
    let finished = match purpose {
        Request::Probe => matches!(reason, Some("stop" | "length")),
        Request::Draft(_) => matches!(reason, Some("stop") | None),
    };
    if !finished || choice.message.content.trim().is_empty() {
        return Err(RefinerError::InvalidResponse);
    }
    Ok(choice.message.content)
}
