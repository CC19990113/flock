//! Scheduled tasks managed by the Hub.

use std::time::Duration;

use anyhow::{Context, Result, ensure};
use chrono::{DateTime, SecondsFormat, Utc};
use clap::{Args, Subcommand};
use flock_core::{
    CreateScheduleRequest, ScheduleRoomMode, ScheduleRunRecord, ScheduleRunStatus, ScheduleTrigger,
    ScheduledTask, SessionStrategy, TargetRoute, UpdateScheduleRequest,
};
use reqwest::{Client, Response, StatusCode, Url};
use serde::Deserialize;
use serde_json::Value;

#[derive(Debug, Clone, Subcommand)]
pub enum ScheduleAction {
    /// List scheduled tasks
    List,
    /// Create a task with one trigger and one or more ordered targets
    #[command(group(clap::ArgGroup::new("trigger").required(true).args(["cron", "every_secs", "at"])))]
    Create {
        #[arg(long)]
        name: String,
        #[arg(long)]
        prompt: String,
        /// Repeat for each peer:auto, peer:new[:cwd] or peer:existing:sid[:fallback]
        #[arg(long, required = true, value_name = "SPEC", value_parser = parse_target_spec)]
        target: Vec<TargetRoute>,
        #[arg(long)]
        disabled: bool,
        #[command(flatten)]
        options: ScheduleOptions,
    },
    /// Show task details and recent runs
    Get { id: String },
    /// Change selected fields of a scheduled task
    #[command(group(clap::ArgGroup::new("trigger").args(["cron", "every_secs", "at"])))]
    Update {
        id: String,
        #[arg(long)]
        name: Option<String>,
        #[arg(long)]
        prompt: Option<String>,
        /// Replace all targets in order with peer:auto, peer:new[:cwd] or peer:existing:sid[:fallback]
        #[arg(long, value_name = "SPEC", value_parser = parse_target_spec)]
        target: Option<Vec<TargetRoute>>,
        #[arg(long, conflicts_with = "disabled")]
        enabled: bool,
        #[arg(long)]
        disabled: bool,
        #[arg(long, conflicts_with = "room_id")]
        clear_room_id: bool,
        #[arg(long, conflicts_with = "cwd")]
        clear_cwd: bool,
        #[command(flatten)]
        options: ScheduleOptions,
    },
    /// Enable automatic runs
    Enable { id: String },
    /// Disable automatic runs
    Disable { id: String },
    /// Delete a scheduled task
    Delete { id: String },
    /// Trigger a manual run now
    Run { id: String },
    /// List run history
    Runs {
        id: String,
        /// Maximum number of runs to return (at least 1)
        #[arg(long, default_value_t = 50)]
        limit: usize,
    },
}

#[derive(Debug, Clone, Args)]
pub struct ScheduleOptions {
    /// Cron expression
    #[arg(long, value_name = "EXPR")]
    cron: Option<String>,
    /// Cron timezone (local, UTC or a signed offset such as -05:00)
    #[arg(long, requires = "cron", allow_hyphen_values = true)]
    tz: Option<String>,
    /// Repeat interval in seconds (minimum 10)
    #[arg(long)]
    every_secs: Option<u64>,
    /// Run once at Unix milliseconds or an RFC3339 timestamp
    #[arg(
        long,
        value_name = "TIMESTAMP",
        value_parser = parse_at_ms,
        allow_hyphen_values = true
    )]
    at: Option<i64>,
    /// reuse_bound_room or new_room_per_run
    #[arg(long, value_parser = parse_room_mode)]
    room_mode: Option<ScheduleRoomMode>,
    #[arg(long)]
    room_id: Option<String>,
    /// Default working directory
    #[arg(long, value_name = "PATH")]
    cwd: Option<String>,
}

impl ScheduleOptions {
    fn trigger(&self) -> Result<Option<ScheduleTrigger>> {
        // Clap can waive a required argument when another trigger conflicts with it.
        ensure!(
            self.tz.is_none() || self.cron.is_some(),
            "--tz requires --cron"
        );
        Ok(if let Some(expr) = &self.cron {
            Some(ScheduleTrigger::Cron {
                expr: expr.clone(),
                timezone: self.tz.clone(),
            })
        } else if let Some(every_secs) = self.every_secs {
            Some(ScheduleTrigger::Interval { every_secs })
        } else {
            self.at.map(|run_at_ms| ScheduleTrigger::Once { run_at_ms })
        })
    }
}

fn parse_room_mode(value: &str) -> Result<ScheduleRoomMode, String> {
    match value {
        "reuse_bound_room" | "reuse-bound-room" => Ok(ScheduleRoomMode::ReuseBoundRoom),
        "new_room_per_run" | "new-room-per-run" => Ok(ScheduleRoomMode::NewRoomPerRun),
        _ => Err("expected reuse_bound_room or new_room_per_run".into()),
    }
}

fn parse_target_spec(spec: &str) -> Result<TargetRoute, String> {
    const USAGE: &str = "expected peer:auto, peer:new[:cwd] or peer:existing:sid[:fallback]";
    let markers = [":existing:", ":new:"];
    let marker = markers
        .iter()
        .filter_map(|marker| spec.find(marker).map(|index| (index, *marker)))
        .min_by_key(|(index, _)| *index);
    let (peer, session_strategy) = if let Some((index, marker)) = marker {
        let peer = spec[..index].trim();
        let value = &spec[index + marker.len()..];
        if peer.is_empty() {
            return Err("target peer ID cannot be empty".into());
        }
        match marker {
            ":new:" => {
                if value.trim().is_empty() {
                    return Err("target cwd cannot be empty after new:".into());
                }
                (
                    peer,
                    SessionStrategy::New {
                        title: None,
                        cwd: Some(value.into()),
                    },
                )
            }
            ":existing:" => {
                let (session_id, fallback_to_new) = match value.strip_suffix(":fallback") {
                    Some(value) => (value, true),
                    None => (value, false),
                };
                if session_id.trim().is_empty() {
                    return Err("target session ID cannot be empty".into());
                }
                (
                    peer,
                    SessionStrategy::Existing {
                        session_id: session_id.into(),
                        fallback_to_new,
                    },
                )
            }
            _ => unreachable!(),
        }
    } else if let Some(peer) = spec.strip_suffix(":auto") {
        let peer = peer.trim();
        if peer.is_empty() {
            return Err("target peer ID cannot be empty".into());
        }
        (peer, SessionStrategy::Auto)
    } else if let Some(peer) = spec.strip_suffix(":new") {
        let peer = peer.trim();
        if peer.is_empty() {
            return Err("target peer ID cannot be empty".into());
        }
        (
            peer,
            SessionStrategy::New {
                title: None,
                cwd: None,
            },
        )
    } else {
        return Err(USAGE.into());
    };
    Ok(TargetRoute {
        peer_id: peer.into(),
        session_strategy,
        model: None,
    })
}

fn parse_at_ms(value: &str) -> Result<i64, String> {
    let ms = match value.parse::<i64>() {
        Ok(ms) => ms,
        Err(_) => DateTime::parse_from_rfc3339(value)
            .map_err(|_| "expected Unix milliseconds or an RFC3339 timestamp")?
            .timestamp_millis(),
    };
    if ms < 0 {
        return Err("timestamp must be at or after the Unix epoch".into());
    }
    Ok(ms)
}

enum View {
    List,
    Task(&'static str),
    Detail,
    Delete,
    Run,
    Runs,
}

fn endpoint(base_url: &str, segments: &[&str]) -> Result<Url> {
    let mut url = Url::parse(base_url.trim().trim_end_matches('/')).context("invalid Hub URL")?;
    ensure!(
        matches!(url.scheme(), "http" | "https")
            && url.query().is_none()
            && url.fragment().is_none(),
        "expected an HTTP(S) Hub URL without a query or fragment"
    );
    for segment in segments {
        ensure!(
            !matches!(*segment, "" | "." | "..") && !segment.contains(char::is_control),
            "invalid schedule ID"
        );
    }
    url.path_segments_mut()
        .ok()
        .context("invalid Hub URL path")?
        .pop_if_empty()
        .extend(["api", "v1", "schedules"])
        .extend(segments);
    Ok(url)
}

fn update_payload(body: UpdateScheduleRequest) -> Result<Value> {
    body.validate()?;
    ensure!(
        body != UpdateScheduleRequest::default(),
        "specify at least one field to update"
    );
    // The core type serializes absent options and unset clear flags. Keep enabled=false.
    let mut payload = serde_json::to_value(body)?;
    if let Some(fields) = payload.as_object_mut() {
        fields.retain(|key, value| {
            !value.is_null() && !(key.starts_with("clear_") && value.as_bool() == Some(false))
        });
    }
    Ok(payload)
}

pub async fn handle_schedule_command(
    action: ScheduleAction,
    base_url: &str,
    token: Option<&str>,
    json_out: bool,
) -> Result<()> {
    let client = Client::builder()
        .connect_timeout(Duration::from_secs(5))
        .redirect(reqwest::redirect::Policy::none())
        .build()?;
    let url = |segments: &[&str]| endpoint(base_url, segments);
    let patch = |id: &str, body| -> Result<_> {
        Ok(client.patch(url(&[id])?).json(&update_payload(body)?))
    };
    let set_enabled = |id: &str, enabled| {
        patch(
            id,
            UpdateScheduleRequest {
                enabled: Some(enabled),
                ..Default::default()
            },
        )
    };
    let (request, view) = match action {
        ScheduleAction::List => (client.get(url(&[])?), View::List),
        ScheduleAction::Create {
            name,
            prompt,
            target,
            disabled,
            options,
        } => {
            let body = CreateScheduleRequest {
                name,
                enabled: !disabled,
                trigger: options
                    .trigger()?
                    .context("specify --cron, --every-secs or --at")?,
                prompt,
                targets: target,
                room_mode: options.room_mode.unwrap_or_default(),
                room_id: options.room_id,
                default_cwd: options.cwd,
            };
            body.validate()?;
            (client.post(url(&[])?).json(&body), View::Task("Created"))
        }
        ScheduleAction::Get { id } => (client.get(url(&[&id])?), View::Detail),
        ScheduleAction::Update {
            id,
            name,
            prompt,
            target,
            enabled,
            disabled,
            clear_room_id,
            clear_cwd,
            options,
        } => {
            let body = UpdateScheduleRequest {
                name,
                enabled: (enabled || disabled).then_some(enabled),
                trigger: options.trigger()?,
                prompt,
                targets: target,
                room_mode: options.room_mode,
                room_id: options.room_id,
                clear_room_id,
                default_cwd: options.cwd,
                clear_default_cwd: clear_cwd,
            };
            (patch(&id, body)?, View::Task("Updated"))
        }
        ScheduleAction::Enable { id } => (set_enabled(&id, true)?, View::Task("Enabled")),
        ScheduleAction::Disable { id } => (set_enabled(&id, false)?, View::Task("Disabled")),
        ScheduleAction::Delete { id } => (client.delete(url(&[&id])?), View::Delete),
        ScheduleAction::Run { id } => (client.post(url(&[&id, "run"])?), View::Run),
        ScheduleAction::Runs { id, limit } => {
            ensure!(limit >= 1, "--limit must be at least 1");
            (
                client.get(url(&[&id, "runs"])?).query(&[("limit", limit)]),
                View::Runs,
            )
        }
    };
    let request = match token.map(str::trim).filter(|t| !t.is_empty()) {
        Some(token) => request.bearer_auth(token),
        None => request,
    };
    let response = request.send().await.map_err(transport_error)?;
    let payload = response_payload(response).await?;
    if json_out {
        println!("{}", serde_json::to_string_pretty(&payload)?);
    } else {
        println!("{}", view.render(&payload)?);
    }
    Ok(())
}

fn transport_error(error: reqwest::Error) -> anyhow::Error {
    let message = if error.is_timeout() {
        "Request to the Hub timed out. Check --url and the Hub status."
    } else if error.is_connect() {
        "Cannot connect to the Hub. Start it with `flock daemon` or check --url."
    } else {
        "Failed to contact the Hub schedule API"
    };
    anyhow::Error::new(error.without_url()).context(message)
}

const MAX_ERROR_BYTES: usize = 4096;

async fn response_payload(mut response: Response) -> Result<Value> {
    let status = response.status();
    if status.is_success() {
        return response
            .json()
            .await
            .context("invalid JSON in Hub schedule response");
    }

    // Keep the status even if the connection closes while reading the error.
    let mut bytes = Vec::new();
    while let Ok(Some(chunk)) = response.chunk().await {
        let take = chunk.len().min(MAX_ERROR_BYTES - bytes.len());
        bytes.extend_from_slice(&chunk[..take]);
        if bytes.len() == MAX_ERROR_BYTES {
            break;
        }
    }
    if let Err(error) = str::from_utf8(&bytes)
        && error.error_len().is_none()
    {
        bytes.truncate(error.valid_up_to());
    }
    let mut message = format!("Hub schedule API returned HTTP {status}");
    let body = String::from_utf8_lossy(&bytes);
    if !body.trim().is_empty() {
        message.push('\n');
        message.push_str(body.trim());
    }
    match status {
        StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => {
            message.push_str(
                "\nCheck the Hub authentication token in FLOCK_ADMIN_TOKEN or admin.token.",
            );
        }
        StatusCode::NOT_FOUND => {
            message.push_str("\nSchedule not found. Check the ID with `flock schedule list`.");
        }
        StatusCode::BAD_REQUEST | StatusCode::UNPROCESSABLE_ENTITY => {
            message.push_str("\nSchedule validation failed. Check the trigger and target options.");
        }
        _ => {}
    }
    Err(anyhow::anyhow!(message))
}

impl View {
    fn render(self, payload: &Value) -> Result<String> {
        let task = || ScheduledTask::deserialize(&payload["schedule"]);
        let runs = |key: &str| Vec::<ScheduleRunRecord>::deserialize(&payload[key]);
        Ok(match self {
            Self::List => {
                let items = payload.get("schedules").unwrap_or(payload);
                format_table(Vec::<ScheduledTask>::deserialize(items)?)
            }
            Self::Task(action) => {
                let task = ScheduledTask::deserialize(payload)?;
                format!("{action} {}", summary(&task))
            }
            Self::Detail => {
                let task = task()?;
                let mut lines = vec![
                    summary(&task),
                    format!("Prompt  {}", task.prompt),
                    format!(
                        "Room    {}  {}",
                        room_mode(task.room_mode),
                        task.room_id.as_deref().unwrap_or("-")
                    ),
                    format!("Cwd     {}", task.default_cwd.as_deref().unwrap_or("-")),
                    format!("Last    {}", timestamp(task.last_run_at)),
                ];
                if let Some(room_id) = task.last_room_id {
                    lines.push(format!("Last room  {room_id}"));
                }
                if let Some(message_id) = task.last_message_id {
                    lines.push(format!("Last msg   {message_id}"));
                }
                if let Some(error) = task.last_error {
                    lines.push(format!("Error   {error}"));
                }
                lines.push("Targets".into());
                lines.extend(task.targets.iter().map(format_target));
                lines.push("Recent runs".into());
                lines.push(format_runs(&runs("recent_runs")?));
                lines.join("\n")
            }
            Self::Delete => {
                let id = payload["id"]
                    .as_str()
                    .context("missing deleted schedule ID")?;
                ensure!(
                    payload["deleted"] == true,
                    "Hub did not delete schedule {id}"
                );
                format!("Deleted schedule {id}")
            }
            Self::Run => {
                let run = ScheduleRunRecord::deserialize(&payload["run"])?;
                format!("{}\n{}", summary(&task()?), format_run(&run))
            }
            Self::Runs => format_runs(&runs("runs")?),
        })
    }
}

fn format_target(target: &TargetRoute) -> String {
    let peer = &target.peer_id;
    match &target.session_strategy {
        SessionStrategy::Auto => format!("  {peer}:auto"),
        SessionStrategy::New { title, cwd } => {
            let mut spec = format!("  {peer}:new");
            if let Some(cwd) = cwd {
                spec.push(':');
                spec.push_str(cwd);
            }
            if let Some(title) = title {
                spec.push_str(&format!(" ({title})"));
            }
            spec
        }
        SessionStrategy::Existing {
            session_id,
            fallback_to_new,
        } => {
            let suffix = if *fallback_to_new { ":fallback" } else { "" };
            format!("  {peer}:existing:{session_id}{suffix}")
        }
    }
}

fn timestamp(ms: Option<i64>) -> String {
    let Some(ms) = ms else {
        return "-".into();
    };
    DateTime::<Utc>::from_timestamp_millis(ms)
        .map(|t| t.to_rfc3339_opts(SecondsFormat::AutoSi, true))
        .unwrap_or_else(|| ms.to_string())
}

fn room_mode(mode: ScheduleRoomMode) -> &'static str {
    match mode {
        ScheduleRoomMode::ReuseBoundRoom => "reuse_bound_room",
        ScheduleRoomMode::NewRoomPerRun => "new_room_per_run",
    }
}

fn status(status: ScheduleRunStatus) -> &'static str {
    match status {
        ScheduleRunStatus::Succeeded => "succeeded",
        ScheduleRunStatus::Partial => "partial",
        ScheduleRunStatus::Failed => "failed",
        ScheduleRunStatus::SkippedPaused => "skipped_paused",
    }
}

fn trigger(trigger: &ScheduleTrigger) -> String {
    match trigger {
        ScheduleTrigger::Once { run_at_ms } => format!("once {}", timestamp(Some(*run_at_ms))),
        ScheduleTrigger::Interval { every_secs } => format!("every {every_secs}s"),
        ScheduleTrigger::Cron { expr, timezone } => {
            format!("cron {expr} {}", timezone.as_deref().unwrap_or("local"))
        }
    }
}

fn summary(task: &ScheduledTask) -> String {
    format!(
        "{} ({})  {}  {}  Targets  {}\nNext    {}  Last status  {}  Runs  {}",
        task.name,
        task.id,
        if task.enabled { "enabled" } else { "disabled" },
        trigger(&task.trigger),
        task.targets.len(),
        timestamp(task.next_run_at),
        task.last_run_status.map(status).unwrap_or("-"),
        task.run_count,
    )
}

fn format_table(tasks: Vec<ScheduledTask>) -> String {
    if tasks.is_empty() {
        return "No schedules.".into();
    }
    let header = [
        "ID",
        "NAME",
        "ENABLED",
        "TRIGGER",
        "TARGETS",
        "ROOM MODE",
        "NEXT RUN",
        "LAST STATUS",
        "RUNS",
    ];
    let mut widths = header.map(str::len);
    let mut rows = vec![header.map(String::from)];
    for task in tasks {
        let row = [
            task.id,
            task.name,
            task.enabled.to_string(),
            trigger(&task.trigger),
            task.targets.len().to_string(),
            room_mode(task.room_mode).into(),
            timestamp(task.next_run_at),
            task.last_run_status.map(status).unwrap_or("-").into(),
            task.run_count.to_string(),
        ];
        for (width, cell) in widths.iter_mut().zip(&row) {
            *width = (*width).max(cell.chars().count());
        }
        rows.push(row);
    }
    rows.into_iter()
        .map(|row| {
            row.into_iter()
                .zip(widths)
                .map(|(cell, width)| format!("{cell:<width$}"))
                .collect::<Vec<_>>()
                .join("  ")
                .trim_end()
                .to_owned()
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn format_run(run: &ScheduleRunRecord) -> String {
    let mut line = format!(
        "{}  {}  {}  {}  {}/{} dispatched  room {}",
        run.id,
        timestamp(Some(run.triggered_at)),
        if run.manual { "manual" } else { "scheduled" },
        status(run.status),
        run.dispatched_count,
        run.target_count,
        run.room_id.as_deref().unwrap_or("-"),
    );
    if let Some(error) = &run.error {
        line.push_str(&format!("  {error}"));
    }
    line
}

fn format_runs(runs: &[ScheduleRunRecord]) -> String {
    if runs.is_empty() {
        return "No runs.".into();
    }
    runs.iter().map(format_run).collect::<Vec<_>>().join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn targets_preserve_drive_letters_and_colons_in_session_ids() {
        let route = |spec: &str| parse_target_spec(spec).unwrap().session_strategy;
        assert_eq!(route("a:auto"), SessionStrategy::Auto);
        assert_eq!(
            route("a:new"),
            SessionStrategy::New {
                title: None,
                cwd: None
            }
        );
        assert_eq!(
            route(r"a:new:C:\repo"),
            SessionStrategy::New {
                title: None,
                cwd: Some(r"C:\repo".into()),
            }
        );
        for (spec, fallback_to_new) in [
            ("a:existing:org:sid", false),
            ("a:existing:org:sid:fallback", true),
        ] {
            let target = parse_target_spec(spec).unwrap();
            assert_eq!(target.peer_id, "a");
            assert_eq!(
                target.session_strategy,
                SessionStrategy::Existing {
                    session_id: "org:sid".into(),
                    fallback_to_new,
                }
            );
        }
    }

    #[test]
    fn targets_preserve_colon_containing_peer_ids_and_values() {
        assert_eq!(
            parse_target_spec("win:chatgpt:auto").unwrap(),
            TargetRoute {
                peer_id: "win:chatgpt".into(),
                session_strategy: SessionStrategy::Auto,
                model: None,
            }
        );
        assert_eq!(
            parse_target_spec("win:zcode:new").unwrap(),
            TargetRoute {
                peer_id: "win:zcode".into(),
                session_strategy: SessionStrategy::New {
                    title: None,
                    cwd: None,
                },
                model: None,
            }
        );
        assert_eq!(
            parse_target_spec(r"chong-macbook-pro:chatgpt:new:C:\repo").unwrap(),
            TargetRoute {
                peer_id: "chong-macbook-pro:chatgpt".into(),
                session_strategy: SessionStrategy::New {
                    title: None,
                    cwd: Some(r"C:\repo".into()),
                },
                model: None,
            }
        );
        assert_eq!(
            parse_target_spec("win:chatgpt:existing:org:sid:fallback").unwrap(),
            TargetRoute {
                peer_id: "win:chatgpt".into(),
                session_strategy: SessionStrategy::Existing {
                    session_id: "org:sid".into(),
                    fallback_to_new: true,
                },
                model: None,
            }
        );
        assert_eq!(
            parse_target_spec("a:existing:foo:auto")
                .unwrap()
                .session_strategy,
            SessionStrategy::Existing {
                session_id: "foo:auto".into(),
                fallback_to_new: false,
            }
        );
        assert_eq!(
            parse_target_spec("a:new:/tmp/foo:auto")
                .unwrap()
                .session_strategy,
            SessionStrategy::New {
                title: None,
                cwd: Some("/tmp/foo:auto".into()),
            }
        );
    }

    #[test]
    fn targets_reject_incomplete_and_unknown_strategies() {
        for spec in [
            "",
            ":auto",
            " :auto",
            "a",
            "a:",
            "a:other",
            "a:auto:extra",
            "a:new:",
            "a:new: ",
            "a:existing",
            "a:existing:",
            "a:existing::fallback",
            "a:existing: :fallback",
            "win:chatgpt:new:",
            ":new",
        ] {
            assert!(parse_target_spec(spec).is_err(), "{spec:?}");
        }
    }

    #[test]
    fn at_supports_epoch_millis_and_rfc3339_offsets() {
        assert_eq!(parse_at_ms("0").unwrap(), 0);
        for at in [
            "1735689600000",
            "2025-01-01T00:00:00Z",
            "2025-01-01T08:00:00+08:00",
            "2024-12-31T19:00:00-05:00",
        ] {
            assert_eq!(parse_at_ms(at).unwrap(), 1_735_689_600_000, "{at}");
        }
        assert_eq!(parse_at_ms("1970-01-01T00:00:00.123Z").unwrap(), 123);
        for at in [
            "",
            "noon",
            "-1",
            "9223372036854775808",
            "2025-01-01",
            "1969-12-31T23:59:59Z",
        ] {
            assert!(parse_at_ms(at).is_err(), "{at:?}");
        }
    }

    #[test]
    fn endpoint_rejects_invalid_hubs_and_unsafe_segments() {
        for base in [
            "file:///tmp",
            "ftp://hub",
            "http://hub?a",
            "http://hub#f",
            "invalid",
        ] {
            assert!(endpoint(base, &[]).is_err(), "{base:?}");
        }
        for id in ["", ".", "..", "a\nb", "\t", "a\u{7f}"] {
            assert!(endpoint("http://hub", &[id, "runs"]).is_err(), "{id:?}");
        }
        let url = endpoint("https://hub/prefix/", &["a/b ?#%", "run"]).unwrap();
        assert_eq!(
            url.as_str(),
            "https://hub/prefix/api/v1/schedules/a%2Fb%20%3F%23%25/run"
        );
    }
}
