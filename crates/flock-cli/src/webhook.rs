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
    Test { id: String },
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

async fn check_status(resp: reqwest::Response) -> Result<reqwest::Response> {
    if resp.status().is_success() {
        return Ok(resp);
    }
    let status = resp.status();
    let body = resp.text().await.unwrap_or_default();
    bail!("webhook API error HTTP {status}: {body}");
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
                let resp = check_status(
                    with_auth(client.get(format!("{base}/api/webhooks/outbound")), token)
                        .send()
                        .await?,
                )
                .await?;
                resp.json().await?
            } else {
                Vec::new()
            };
            let inbound: Vec<InboundWebhookView> = if matches!(
                direction,
                WebhookDirection::Inbound | WebhookDirection::All
            ) {
                let resp = check_status(
                    with_auth(client.get(format!("{base}/api/webhooks/inbound")), token)
                        .send()
                        .await?,
                )
                .await?;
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
                let resp = check_status(
                    with_auth(client.post(format!("{base}/api/webhooks/outbound")), token)
                        .json(&body)
                        .send()
                        .await?,
                )
                .await?;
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
                let resp = check_status(
                    with_auth(client.post(format!("{base}/api/webhooks/inbound")), token)
                        .json(&body)
                        .send()
                        .await?,
                )
                .await?;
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
            let resp = check_status(
                with_auth(
                    client.delete(format!("{base}/api/webhooks/{segment}/{id}")),
                    token,
                )
                .send()
                .await?,
            )
            .await?;
            let val: Value = resp.json().await?;
            if json_out {
                println!("{}", serde_json::to_string_pretty(&val)?);
            } else {
                println!("Deleted {segment} webhook {id}");
            }
            Ok(())
        }
        WebhookAction::Test { id } => {
            let resp = check_status(
                with_auth(
                    client.post(format!("{base}/api/webhooks/outbound/{id}/test")),
                    token,
                )
                .send()
                .await?,
            )
            .await?;
            let result: WebhookTestResponse = resp.json().await?;
            if json_out {
                println!("{}", serde_json::to_string_pretty(&result)?);
            } else {
                let d = &result.delivery;
                println!(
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
                );
            }
            Ok(())
        }
        WebhookAction::Deliveries { webhook_id, limit } => {
            let url = if let Some(ref wid) = webhook_id {
                format!("{base}/api/webhooks/outbound/{wid}/deliveries?limit={limit}")
            } else {
                format!("{base}/api/webhooks/deliveries?limit={limit}")
            };
            let resp = check_status(with_auth(client.get(url), token).send().await?).await?;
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
            let resp = check_status(
                with_auth(
                    client.post(format!("{base}/api/webhooks/inbound/{id}/rotate-token")),
                    token,
                )
                .send()
                .await?,
            )
            .await?;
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
