//! Webhook management commands for the Hub API (`/api/webhooks/*`).

use anyhow::{Context, Result, bail};
use clap::{Subcommand, ValueEnum};
use flock_core::{
    CreateInboundWebhookRequest, CreateOutboundWebhookRequest, InboundWebhookAction,
    InboundWebhookSecretResponse, InboundWebhookView, OutboundWebhookView, WebhookDeliveryLog,
    WebhookEventKind, WebhookRetryPolicy, WebhookTestResponse,
};
use reqwest::Client;
use serde_json::Value;
use std::collections::BTreeMap;
use std::io::Write;
use std::str::FromStr;

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum WebhookDirection {
    Outbound,
    Inbound,
    All,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum InboundActionArg {
    SendMessage,
    CreateGoal,
}

impl From<InboundActionArg> for InboundWebhookAction {
    fn from(value: InboundActionArg) -> Self {
        match value {
            InboundActionArg::SendMessage => Self::SendMessage,
            InboundActionArg::CreateGoal => Self::CreateGoal,
        }
    }
}

#[derive(Debug, Clone, Subcommand)]
pub enum WebhookAction {
    /// List outbound and/or inbound webhooks
    List {
        #[arg(long, value_enum, default_value_t = WebhookDirection::All)]
        direction: WebhookDirection,
    },
    /// Create an outbound or inbound webhook
    Add {
        /// Direction: outbound or inbound
        #[arg(long, value_enum, default_value_t = WebhookDirection::Outbound)]
        direction: WebhookDirection,
        #[arg(long)]
        name: String,
        /// Target HTTP(S) URL (required for outbound webhooks)
        #[arg(long)]
        url: Option<String>,
        /// Comma-separated event list for outbound webhooks
        #[arg(long)]
        events: Option<String>,
        /// Optional HMAC-SHA256 signing secret
        #[arg(long)]
        secret: Option<String>,
        /// Max retry attempts for outbound deliveries (0-5)
        #[arg(long)]
        max_retries: Option<u32>,
        /// Custom header in Key=Value format (repeatable, outbound only)
        #[arg(long = "header")]
        headers: Vec<String>,
        /// Action for inbound webhooks: send-message | create-goal
        #[arg(long, value_enum, default_value_t = InboundActionArg::SendMessage)]
        action: InboundActionArg,
        /// Default target peer_id (inbound)
        #[arg(long)]
        peer: Option<String>,
        /// Default target room_id (inbound)
        #[arg(long)]
        room: Option<String>,
        /// Default workspace cwd (inbound)
        #[arg(long)]
        cwd: Option<String>,
        /// Default model override (inbound)
        #[arg(long)]
        model: Option<String>,
        /// Allow caller payload to override model (inbound)
        #[arg(long)]
        allow_model_override: bool,
        /// Create webhook disabled
        #[arg(long)]
        disabled: bool,
    },
    /// Delete an outbound or inbound webhook by id
    Delete {
        id: String,
        #[arg(long, value_enum, default_value_t = WebhookDirection::Outbound)]
        direction: WebhookDirection,
    },
    /// Send a test event to an outbound webhook
    Test {
        id: String,
        /// Exit with code 1 if the test delivery fails
        #[arg(long)]
        strict: bool,
    },
    /// List recent outbound webhook delivery logs
    Deliveries {
        /// Optional outbound webhook id filter
        #[arg(long)]
        webhook_id: Option<String>,
        #[arg(long, default_value_t = 20)]
        limit: usize,
    },
    /// Rotate the bearer token for an inbound webhook
    RotateToken { id: String },
}

pub fn command_label(action: &WebhookAction) -> String {
    match action {
        WebhookAction::List { .. } => "webhook list".to_string(),
        WebhookAction::Add { .. } => "webhook add".to_string(),
        WebhookAction::Delete { .. } => "webhook delete".to_string(),
        WebhookAction::Test { .. } => "webhook test".to_string(),
        WebhookAction::Deliveries { .. } => "webhook deliveries".to_string(),
        WebhookAction::RotateToken { .. } => "webhook rotate-token".to_string(),
    }
}

fn with_auth(req: reqwest::RequestBuilder, token: Option<&str>) -> reqwest::RequestBuilder {
    if let Some(tok) = token {
        req.bearer_auth(tok)
    } else {
        req
    }
}

fn webhook_endpoint(base_url: &str, segments: &[&str]) -> Result<reqwest::Url> {
    let mut url = reqwest::Url::parse(base_url.trim()).context("invalid webhook base URL")?;
    anyhow::ensure!(
        matches!(url.scheme(), "http" | "https")
            && url.query().is_none()
            && url.fragment().is_none(),
        "expected an HTTP base URL without a query or fragment"
    );
    for segment in segments {
        anyhow::ensure!(
            !matches!(*segment, "" | "." | "..") && !segment.chars().any(char::is_control),
            "invalid webhook path segment"
        );
    }
    url.path_segments_mut()
        .ok()
        .context("expected a hierarchical URL")?
        .pop_if_empty()
        .extend(["api", "webhooks"])
        .extend(segments);
    Ok(url)
}

fn parse_events(raw: Option<&str>) -> Result<Vec<WebhookEventKind>> {
    let Some(s) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(Vec::new());
    };
    let mut events = Vec::new();
    for part in s.split(',') {
        let trimmed = part.trim();
        if trimmed.is_empty() {
            continue;
        }
        let kind = WebhookEventKind::from_str(trimmed)
            .with_context(|| format!("invalid event '{trimmed}'"))?;
        if !events.contains(&kind) {
            events.push(kind);
        }
    }
    Ok(events)
}

fn parse_headers(raw: &[String]) -> Result<BTreeMap<String, String>> {
    let mut map = BTreeMap::new();
    for item in raw {
        let Some((k, v)) = item.split_once('=') else {
            bail!("invalid --header '{item}', expected Key=Value");
        };
        map.insert(k.trim().to_string(), v.trim().to_string());
    }
    Ok(map)
}

#[derive(Debug)]
enum WebhookError {
    Http(u16),
    Endpoint,
    Transport,
    Decode,
}

impl std::fmt::Display for WebhookError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Http(status) => write!(f, "webhook API error HTTP {status}"),
            Self::Endpoint => f.write_str("invalid webhook endpoint"),
            Self::Transport => f.write_str("webhook API request failed"),
            Self::Decode => f.write_str("invalid webhook API response"),
        }
    }
}

impl std::error::Error for WebhookError {}

fn check_status(status: reqwest::StatusCode) -> Result<(), WebhookError> {
    if status.is_success() {
        Ok(())
    } else {
        Err(WebhookError::Http(status.as_u16()))
    }
}

fn write_test_result(
    mut stdout: impl Write,
    mut stderr: impl Write,
    result: Result<WebhookTestResponse, WebhookError>,
    strict: bool,
    json_out: bool,
) -> Result<i32> {
    let out: &mut dyn Write = if result.is_err() && !json_out {
        &mut stderr
    } else {
        &mut stdout
    };
    let (message, code) = match result {
        Ok(result) => {
            let d = &result.delivery;
            let message = if json_out {
                serde_json::to_string_pretty(&result)?
            } else {
                format!(
                    "Test delivery {} status={} http={:?} attempts={} duration={}ms{}",
                    d.id,
                    d.status.as_str(),
                    d.http_status,
                    d.attempts,
                    d.duration_ms,
                    d.error_summary
                        .as_deref()
                        .map(|e| format!(" error={e}"))
                        .unwrap_or_default()
                )
            };
            (message, i32::from(strict && d.status.as_str() == "failed"))
        }
        Err(error) if json_out => {
            let mut value = serde_json::json!({ "error": error.to_string() });
            if let WebhookError::Http(status) = error {
                value["http_status"] = status.into();
            }
            (value.to_string(), 1)
        }
        Err(error) => (error.to_string(), 1),
    };
    writeln!(out, "{message}")?;
    out.flush()?;
    Ok(code)
}

pub async fn handle_webhook_command(
    action: WebhookAction,
    client: &Client,
    base_url: &str,
    token: Option<&str>,
    json_out: bool,
) -> Result<()> {
    let base = base_url.trim_end_matches('/');
    match action {
        WebhookAction::List { direction } => {
            let outbound: Vec<OutboundWebhookView> = if matches!(
                direction,
                WebhookDirection::Outbound | WebhookDirection::All
            ) {
                let resp = with_auth(client.get(format!("{base}/api/webhooks/outbound")), token)
                    .send()
                    .await?;
                check_status(resp.status())?;
                resp.json().await?
            } else {
                Vec::new()
            };
            let inbound: Vec<InboundWebhookView> = if matches!(
                direction,
                WebhookDirection::Inbound | WebhookDirection::All
            ) {
                let resp = with_auth(client.get(format!("{base}/api/webhooks/inbound")), token)
                    .send()
                    .await?;
                check_status(resp.status())?;
                resp.json().await?
            } else {
                Vec::new()
            };

            if json_out {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&serde_json::json!({
                        "outbound": outbound,
                        "inbound": inbound,
                    }))?
                );
                return Ok(());
            }

            if matches!(direction, WebhookDirection::Outbound | WebhookDirection::All) {
                println!("Outbound webhooks ({}):", outbound.len());
                for hook in &outbound {
                    let events = if hook.events.is_empty() {
                        "all".to_string()
                    } else {
                        hook.events
                            .iter()
                            .map(WebhookEventKind::as_str)
                            .collect::<Vec<_>>()
                            .join(",")
                    };
                    println!(
                        "  - {}  {}  enabled={}  url={}  events={}  hmac={}",
                        hook.id,
                        hook.name,
                        hook.enabled,
                        hook.url,
                        events,
                        hook.has_signing_secret
                    );
                }
            }
            if matches!(direction, WebhookDirection::Inbound | WebhookDirection::All) {
                println!("Inbound webhooks ({}):", inbound.len());
                for hook in &inbound {
                    println!(
                        "  - {}  {}  enabled={}  action={}  prefix={}  endpoint={}  model_override={}",
                        hook.id,
                        hook.name,
                        hook.enabled,
                        hook.action.as_str(),
                        hook.token_prefix,
                        hook.endpoint_path,
                        hook.allow_model_override
                    );
                }
            }
            Ok(())
        }
        WebhookAction::Add {
            direction,
            name,
            url,
            events,
            secret,
            max_retries,
            headers,
            action,
            peer,
            room,
            cwd,
            model,
            allow_model_override,
            disabled,
        } => match direction {
            WebhookDirection::Outbound => {
                let Some(url) = url else {
                    bail!("--url is required for outbound webhooks");
                };
                let retry_policy = max_retries.map(|m| WebhookRetryPolicy {
                    max_retries: m,
                    ..WebhookRetryPolicy::default()
                });
                let body = CreateOutboundWebhookRequest {
                    name,
                    url,
                    enabled: !disabled,
                    events: parse_events(events.as_deref())?,
                    signing_secret: secret,
                    headers: parse_headers(&headers)?,
                    retry_policy,
                };
                let resp = with_auth(client.post(format!("{base}/api/webhooks/outbound")), token)
                    .json(&body)
                    .send()
                    .await?;
                check_status(resp.status())?;
                let created: OutboundWebhookView = resp.json().await?;
                if json_out {
                    println!("{}", serde_json::to_string_pretty(&created)?);
                } else {
                    println!(
                        "Created outbound webhook {} ({}) -> {}",
                        created.id, created.name, created.url
                    );
                }
                Ok(())
            }
            WebhookDirection::Inbound => {
                let body = CreateInboundWebhookRequest {
                    name,
                    enabled: !disabled,
                    signing_secret: secret,
                    action: action.into(),
                    default_peer_id: peer,
                    default_room_id: room,
                    default_cwd: cwd,
                    default_session_strategy: None,
                    default_model: model,
                    allow_model_override,
                };
                let resp = with_auth(client.post(format!("{base}/api/webhooks/inbound")), token)
                    .json(&body)
                    .send()
                    .await?;
                check_status(resp.status())?;
                let created: InboundWebhookSecretResponse = resp.json().await?;
                if json_out {
                    println!("{}", serde_json::to_string_pretty(&created)?);
                } else {
                    println!(
                        "Created inbound webhook {} ({})",
                        created.webhook.id, created.webhook.name
                    );
                    println!("Endpoint: {}{}", base, created.webhook.endpoint_path);
                    println!(
                        "Token (shown once): {}",
                        created.token
                    );
                }
                Ok(())
            }
            WebhookDirection::All => {
                bail!("--direction must be 'outbound' or 'inbound' for add");
            }
        },
        WebhookAction::Delete { id, direction } => {
            let segment = match direction {
                WebhookDirection::Outbound => "outbound",
                WebhookDirection::Inbound => "inbound",
                WebhookDirection::All => {
                    bail!("--direction must be 'outbound' or 'inbound' for delete");
                }
            };
            let resp = with_auth(
                client.delete(webhook_endpoint(base, &[segment, &id])?),
                token,
            )
            .send()
            .await?;
            check_status(resp.status())?;
            let val: Value = resp.json().await?;
            if json_out {
                println!("{}", serde_json::to_string_pretty(&val)?);
            } else {
                println!("Deleted {segment} webhook {id}");
            }
            Ok(())
        }
        WebhookAction::Test { id, strict } => {
            let result = async {
                let url = webhook_endpoint(base, &["outbound", &id, "test"])
                    .map_err(|_| WebhookError::Endpoint)?;
                let resp = with_auth(client.post(url), token)
                    .send()
                    .await
                    .map_err(|_| WebhookError::Transport)?;
                check_status(resp.status())?;
                resp.json().await.map_err(|_| WebhookError::Decode)
            }
            .await;
            let code = write_test_result(
                std::io::stdout().lock(),
                std::io::stderr().lock(),
                result,
                strict,
                json_out,
            )?;
            // The result is already flushed. Returning an error would print a second diagnostic.
            if code != 0 {
                std::process::exit(code);
            }
            Ok(())
        }
        WebhookAction::Deliveries { webhook_id, limit } => {
            let mut url = if let Some(ref wid) = webhook_id {
                webhook_endpoint(base, &["outbound", wid, "deliveries"])?
            } else {
                webhook_endpoint(base, &["deliveries"])?
            };
            url.query_pairs_mut()
                .append_pair("limit", &limit.to_string());
            let resp = with_auth(client.get(url), token).send().await?;
            check_status(resp.status())?;
            let logs: Vec<WebhookDeliveryLog> = resp.json().await?;
            if json_out {
                println!("{}", serde_json::to_string_pretty(&logs)?);
            } else if logs.is_empty() {
                println!("No webhook deliveries recorded.");
            } else {
                for d in &logs {
                    println!(
                        "  - {}  hook={}  event={}  status={}  http={:?}  attempts={}  {}ms{}",
                        d.id,
                        d.webhook_id,
                        d.event,
                        d.status.as_str(),
                        d.http_status,
                        d.attempts,
                        d.duration_ms,
                        d.error_summary
                            .as_deref()
                            .map(|e| format!(" error={e}"))
                            .unwrap_or_default()
                    );
                }
            }
            Ok(())
        }
        WebhookAction::RotateToken { id } => {
            let resp = with_auth(
                client.post(webhook_endpoint(base, &["inbound", &id, "rotate-token"])?),
                token,
            )
            .send()
            .await?;
            check_status(resp.status())?;
            let rotated: InboundWebhookSecretResponse = resp.json().await?;
            if json_out {
                println!("{}", serde_json::to_string_pretty(&rotated)?);
            } else {
                println!(
                    "Rotated token for inbound webhook {} ({})",
                    rotated.webhook.id, rotated.webhook.name
                );
                println!("New token (shown once): {}", rotated.token);
            }
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{
        WebhookAction, WebhookError, WebhookTestResponse, check_status, webhook_endpoint,
        write_test_result,
    };
    use clap::Parser;
    use serde_json::{Value, json};

    fn render(
        result: Result<WebhookTestResponse, WebhookError>,
        strict: bool,
        json_out: bool,
    ) -> (i32, String, String) {
        let mut out = Vec::new();
        let mut err = Vec::new();
        let code = write_test_result(&mut out, &mut err, result, strict, json_out).unwrap();
        (
            code,
            String::from_utf8(out).unwrap(),
            String::from_utf8(err).unwrap(),
        )
    }

    #[test]
    fn test_management_failure() {
        check_status(reqwest::StatusCode::OK).unwrap();
        for status in [400, 503] {
            let message = format!("webhook API error HTTP {status}");
            for strict in [false, true] {
                for json_out in [false, true] {
                    let error = check_status(reqwest::StatusCode::from_u16(status).unwrap())
                        .unwrap_err();
                    let (code, out, err) = render(Err(error), strict, json_out);
                    assert_eq!(code, 1);
                    if json_out {
                        assert!(err.is_empty());
                        assert_eq!(
                            serde_json::from_str::<Value>(&out).unwrap(),
                            json!({"error": message, "http_status": status})
                        );
                    } else {
                        assert!(out.is_empty());
                        assert_eq!(err, format!("{message}\n"));
                    }
                }
            }
        }
    }

    #[test]
    fn test_request_errors_single_json() {
        for (error, message) in [
            (WebhookError::Endpoint, "invalid webhook endpoint"),
            (WebhookError::Transport, "webhook API request failed"),
            (WebhookError::Decode, "invalid webhook API response"),
        ] {
            let (code, out, err) = render(Err(error), false, true);
            assert_eq!(code, 1);
            assert!(err.is_empty());
            assert_eq!(
                serde_json::from_str::<Value>(&out).unwrap(),
                json!({"error": message})
            );
        }
    }

    fn delivery(status: &str) -> WebhookTestResponse {
        serde_json::from_value(json!({
            "delivery": {
                "id": "sample",
                "webhook_id": "example",
                "event": "test",
                "status": status,
                "http_status": 200,
                "attempts": 1,
                "duration_ms": 3,
                "created_at": 1
            }
        }))
        .unwrap()
    }

    #[test]
    fn test_delivery_success() {
        for status in ["delivered", "pending"] {
            for strict in [false, true] {
                let (code, out, err) = render(Ok(delivery(status)), strict, true);
                assert_eq!(code, 0);
                assert!(err.is_empty());
                assert_eq!(
                    serde_json::from_str::<Value>(&out).unwrap(),
                    json!(delivery(status))
                );
            }
        }
    }

    #[test]
    fn test_failed_delivery_default() {
        assert_eq!(render(Ok(delivery("failed")), false, true).0, 0);
    }

    #[test]
    fn test_failed_delivery_strict() {
        assert_eq!(render(Ok(delivery("failed")), true, true).0, 1);
    }

    #[test]
    fn test_output_modes() {
        for strict in [false, true] {
            let (_, out, err) = render(Ok(delivery("failed")), strict, true);
            assert!(err.is_empty());
            assert_eq!(
                serde_json::from_str::<Value>(&out).unwrap(),
                json!(delivery("failed"))
            );

            let (code, out, err) = render(Ok(delivery("failed")), strict, false);
            assert_eq!(code, i32::from(strict));
            assert!(err.is_empty());
            assert_eq!(
                out,
                "Test delivery sample status=failed http=Some(200) attempts=1 duration=3ms\n"
            );
        }
    }

    #[test]
    fn test_strict_flag() {
        #[derive(Parser)]
        struct Args {
            #[command(subcommand)]
            action: WebhookAction,
        }

        for strict in [false, true] {
            let mut args = vec!["webhook", "test", "sample"];
            if strict {
                args.push("--strict");
            }
            let parsed = Args::try_parse_from(args).unwrap();
            assert!(matches!(
                parsed.action,
                WebhookAction::Test { id, strict: value } if id == "sample" && value == strict
            ));
        }
    }

    #[test]
    fn webhook_endpoint_keeps_an_id_in_one_segment() {
        let mut url = webhook_endpoint(
            "https://example.invalid/prefix/",
            &["outbound", "one/two ?#%", "deliveries"],
        )
        .unwrap();
        assert_eq!(
            url.path(),
            "/prefix/api/webhooks/outbound/one%2Ftwo%20%3F%23%25/deliveries"
        );
        assert!(url.fragment().is_none());
        assert!(url.query().is_none());
        url.query_pairs_mut().append_pair("limit", "5");
        assert_eq!(url.query(), Some("limit=5"));
    }

    #[test]
    fn webhook_endpoint_rejects_invalid_segments_and_bases() {
        for id in ["", ".", "..", "two\nlines"] {
            assert!(webhook_endpoint("https://example.invalid", &["inbound", id]).is_err());
        }
        for base in [
            "file:///tmp",
            "https://example.invalid/?a=1",
            "https://example.invalid/#b",
        ] {
            assert!(webhook_endpoint(base, &["deliveries"]).is_err());
        }
    }
}
