//! Worktree commands for the Hub API.

use std::{path::Path, time::Duration};

use anyhow::{Context, Result, ensure};
use clap::{Subcommand, ValueEnum};
use flock_core::{
    CreateWorktreeRequest, WorktreeArtifactMode, WorktreeCowBackend, WorktreeGcRequest,
    WorktreeGcResult, WorktreeMergeRequest, WorktreeMergeResult, WorktreeStatusView,
};
use reqwest::{Client, Request, Response, StatusCode, Url};
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ArtifactModeArg {
    Cow,
    Symlink,
    Shared,
    Skip,
}

#[derive(Debug, Clone, Subcommand)]
pub enum WorktreeAction {
    /// Create a worktree and optionally populate its build artifacts
    Create {
        #[arg(long, default_value = ".")]
        repo: String,
        #[arg(long)]
        name: String,
        #[arg(long)]
        branch: Option<String>,
        #[arg(long)]
        base: Option<String>,
        #[arg(long)]
        path: Option<String>,
        /// Include a sparse checkout path (repeat for multiple paths)
        #[arg(long)]
        sparse: Vec<String>,
        #[arg(long, value_enum)]
        artifact_mode: Option<ArtifactModeArg>,
        /// Skip artifacts even if --artifact-mode was supplied
        #[arg(long)]
        no_artifacts: bool,
        #[arg(long)]
        ttl_hours: Option<u64>,
        #[arg(long)]
        room: Option<String>,
        #[arg(long)]
        goal: Option<String>,
        #[arg(long)]
        session: Option<String>,
    },
    /// List worktrees, optionally filtering by repository, room, or goal
    List {
        #[arg(long)]
        repo: Option<String>,
        #[arg(long)]
        room: Option<String>,
        #[arg(long)]
        goal: Option<String>,
    },
    /// Show checkout state, artifacts, and disk usage
    Status {
        id_or_name: String,
        #[arg(long)]
        repo: Option<String>,
    },
    /// Merge the worktree branch into a target branch
    Merge {
        id_or_name: String,
        #[arg(long)]
        into: Option<String>,
        #[arg(long)]
        ff_only: bool,
        #[arg(long)]
        repo: Option<String>,
    },
    /// Remove a worktree and optionally retain its branch
    Remove {
        id_or_name: String,
        #[arg(long)]
        force: bool,
        #[arg(long)]
        keep_branch: bool,
        #[arg(long)]
        repo: Option<String>,
    },
    /// Collect expired worktrees or preview the candidates
    Gc {
        #[arg(long)]
        repo: Option<String>,
        #[arg(long)]
        dry_run: bool,
        #[arg(long)]
        ttl_hours: Option<u64>,
        #[arg(long)]
        merged_only: bool,
    },
}

impl From<ArtifactModeArg> for WorktreeArtifactMode {
    fn from(mode: ArtifactModeArg) -> Self {
        match mode {
            ArtifactModeArg::Cow => Self::Cow,
            ArtifactModeArg::Symlink => Self::Symlink,
            ArtifactModeArg::Shared => Self::Shared,
            ArtifactModeArg::Skip => Self::Skip,
        }
    }
}

#[derive(Deserialize)]
#[serde(untagged)]
enum WorktreeListResponse {
    Wrapped { worktrees: Vec<WorktreeStatusView> },
    Bare(Vec<WorktreeStatusView>),
}

#[derive(Deserialize)]
struct WorktreeRemoveResult {
    #[serde(alias = "id")]
    worktree_id: Option<String>,
    path: Option<String>,
    branch: Option<String>,
    removed: Option<bool>,
    branch_deleted: Option<bool>,
    reclaimed_bytes: Option<u64>,
    #[serde(flatten)]
    extra: serde_json::Map<String, Value>,
}

fn ttl_secs(hours: Option<u64>) -> Result<Option<u64>> {
    hours
        .map(|h| {
            h.checked_mul(3600)
                .with_context(|| format!("--ttl-hours cannot exceed {}", u64::MAX / 3600))
        })
        .transpose()
}

fn absolute_repo(repo: &str) -> Result<String> {
    absolute_path(repo, "--repo")
}

fn absolute_path(value: &str, flag: &str) -> Result<String> {
    ensure!(!value.is_empty(), "{flag} cannot be empty");
    if Path::new(value).is_absolute() {
        return Ok(value.to_owned());
    }
    // Resolve in the CLI process. The Hub may have a different working directory.
    let cwd = std::env::current_dir()
        .with_context(|| format!("cannot resolve {flag} from current directory"))?;
    let path = std::path::absolute(cwd.join(value))?;
    path.to_str()
        .map(str::to_owned)
        .with_context(|| format!("non-UTF-8 {flag} path"))
}

fn absolute_optional_repo(repo: Option<String>) -> Result<Option<String>> {
    repo.as_deref().map(absolute_repo).transpose()
}

enum View {
    List,
    Status,
    Merge { ff_only: bool },
    Remove { force: bool },
    Gc { dry_run: bool },
}

fn endpoint(base_url: &str, segments: &[&str]) -> Result<Url> {
    let mut url = Url::parse(base_url.trim().trim_end_matches('/')).context("invalid Hub URL")?;
    ensure!(
        matches!(url.scheme(), "http" | "https")
            && url.query().is_none()
            && url.fragment().is_none(),
        "expected an HTTP(S) Hub URL without a query or fragment"
    );
    // URL normalization would silently drop dot segments and change the target.
    for segment in segments {
        ensure!(
            !matches!(*segment, "" | "." | "..") && !segment.contains(char::is_control),
            "invalid worktree ID or name"
        );
    }
    url.path_segments_mut()
        .ok()
        .context("invalid Hub URL path")?
        .pop_if_empty()
        .extend(["api", "v1", "worktrees"])
        .extend(segments);
    Ok(url)
}

fn prepare(
    client: &Client,
    base_url: &str,
    token: Option<&str>,
    action: WorktreeAction,
) -> Result<(Request, View)> {
    let url = |segments: &[&str]| endpoint(base_url, segments);
    let (builder, view) = match action {
        WorktreeAction::Create {
            repo,
            name,
            branch,
            base,
            path,
            sparse,
            artifact_mode,
            no_artifacts,
            ttl_hours,
            room,
            goal,
            session,
        } => {
            let body = CreateWorktreeRequest {
                repo_root: absolute_repo(&repo)?,
                name,
                branch,
                base_ref: base,
                path: path
                    .as_deref()
                    .map(|p| absolute_path(p, "--path"))
                    .transpose()?,
                sparse_paths: sparse,
                artifact_mode: if no_artifacts {
                    Some(WorktreeArtifactMode::Skip)
                } else {
                    artifact_mode.map(Into::into)
                },
                no_artifacts,
                ttl_secs: ttl_secs(ttl_hours)?,
                room_id: room,
                goal_id: goal,
                session_id: session,
            };
            (client.post(url(&[])?).json(&body), View::Status)
        }
        WorktreeAction::List { repo, room, goal } => (
            client.get(url(&[])?).query(&[
                ("repo_root", absolute_optional_repo(repo)?),
                ("room_id", room),
                ("goal_id", goal),
            ]),
            View::List,
        ),
        WorktreeAction::Status { id_or_name, repo } => (
            client
                .get(url(&[&id_or_name])?)
                .query(&[("repo_root", absolute_optional_repo(repo)?)]),
            View::Status,
        ),
        WorktreeAction::Merge {
            id_or_name,
            into,
            ff_only,
            repo,
        } => {
            let body = WorktreeMergeRequest {
                into_branch: into,
                ff_only,
            };
            (
                client
                    .post(url(&[&id_or_name, "merge"])?)
                    .query(&[("repo_root", absolute_optional_repo(repo)?)])
                    .json(&body),
                View::Merge { ff_only },
            )
        }
        WorktreeAction::Remove {
            id_or_name,
            force,
            keep_branch,
            repo,
        } => (
            client
                .delete(url(&[&id_or_name])?)
                .query(&[("force", force), ("keep_branch", keep_branch)])
                .query(&[("repo_root", absolute_optional_repo(repo)?)]),
            View::Remove { force },
        ),
        WorktreeAction::Gc {
            repo,
            dry_run,
            ttl_hours,
            merged_only,
        } => {
            let body = WorktreeGcRequest {
                repo_root: absolute_optional_repo(repo)?,
                dry_run,
                ttl_secs: ttl_secs(ttl_hours)?,
                merged_only,
            };
            (client.post(url(&["gc"])?).json(&body), View::Gc { dry_run })
        }
    };
    let builder = match token.map(str::trim).filter(|t| !t.is_empty()) {
        Some(token) => builder.bearer_auth(token),
        None => builder,
    };
    Ok((builder.build()?, view))
}

fn transport_error(base_url: &str, error: reqwest::Error) -> anyhow::Error {
    let base_url = base_url.trim();
    let mut message = if error.is_timeout() {
        format!("Request to the Hub at {base_url} timed out")
    } else if error.is_connect() {
        format!("Cannot connect to the Hub at {base_url}")
    } else {
        format!("Failed to contact the Hub worktree API at {base_url}")
    };
    if error.is_connect() {
        message
            .push_str(". Start it with `flock daemon` or `flock service start`, or check --url.");
    }
    anyhow::Error::new(error.without_url()).context(message)
}

const MAX_ERROR_BYTES: usize = 4096;

async fn response_payload(mut response: Response, view: &View) -> Result<Value> {
    let status = response.status();
    if status.is_success() {
        return response
            .json()
            .await
            .context("invalid JSON in Hub worktree response");
    }

    // Preserve the HTTP status even if the Hub closes the connection mid-body.
    let mut bytes = Vec::new();
    while let Ok(Some(chunk)) = response.chunk().await {
        let take = chunk.len().min(MAX_ERROR_BYTES - bytes.len());
        bytes.extend_from_slice(&chunk[..take]);
        if bytes.len() == MAX_ERROR_BYTES {
            break;
        }
    }
    // A byte limit can split the last UTF-8 character.
    if let Err(error) = str::from_utf8(&bytes)
        && error.error_len().is_none()
    {
        bytes.truncate(error.valid_up_to());
    }
    Err(view.http_error(status, &String::from_utf8_lossy(&bytes)))
}

pub async fn handle_worktree_command(
    action: WorktreeAction,
    base_url: &str,
    token: Option<&str>,
    json_out: bool,
) -> anyhow::Result<()> {
    let client = Client::builder()
        .connect_timeout(Duration::from_secs(5))
        .redirect(reqwest::redirect::Policy::none())
        .build()?;
    let (request, view) = prepare(&client, base_url, token, action)?;
    let response = client
        .execute(request)
        .await
        .map_err(|error| transport_error(base_url, error))?;
    let payload = response_payload(response, &view).await?;
    println!("{}", view.render(payload, json_out)?);
    Ok(())
}

fn fmt_bytes(bytes: u64) -> String {
    const KB: u64 = 1024;
    const MB: u64 = 1024 * KB;
    const GB: u64 = 1024 * MB;
    if bytes < KB {
        format!("{bytes} B")
    } else if bytes < MB {
        format!("{:.1} KB", bytes as f64 / KB as f64)
    } else if bytes < GB {
        format!("{:.1} MB", bytes as f64 / MB as f64)
    } else {
        format!("{:.2} GB", bytes as f64 / GB as f64)
    }
}

fn format_cow_backend(backend: WorktreeCowBackend) -> &'static str {
    match backend {
        WorktreeCowBackend::ApfsClonefile => "apfs_clonefile",
        WorktreeCowBackend::LinuxReflink => "linux_reflink",
        WorktreeCowBackend::WindowsBlockClone => "windows_block_clone",
        WorktreeCowBackend::FallbackCopy => "fallback_copy",
    }
}

fn format_artifact_mode(mode: WorktreeArtifactMode) -> &'static str {
    match mode {
        WorktreeArtifactMode::Cow => "cow",
        WorktreeArtifactMode::Symlink => "symlink",
        WorktreeArtifactMode::Shared => "shared",
        WorktreeArtifactMode::Skip => "skip",
    }
}

fn show(value: Option<impl ToString>) -> String {
    value.map(|v| v.to_string()).unwrap_or_else(|| "-".into())
}

fn bytes(value: Option<u64>) -> String {
    value.map(fmt_bytes).unwrap_or_else(|| "-".into())
}

fn format_status_summary(status: WorktreeStatusView) -> String {
    let record = status.record;
    let disk = status.disk;
    let mut lines = vec![
        format!(
            "worktree={} name={} exists={} dirty={} merged={}",
            record.id, record.name, status.exists, status.dirty, status.is_merged
        ),
        format!("  repo={} path={}", record.repo_root, record.path),
        format!(
            "  branch={} current_branch={} base={} head={}",
            record.branch,
            show(status.current_branch),
            record.base_ref,
            show(status.head_oid)
        ),
        format!(
            "  logical={} physical={} estimated_saved={}",
            fmt_bytes(disk.logical_bytes),
            fmt_bytes(disk.physical_bytes),
            fmt_bytes(disk.estimated_saved_bytes)
        ),
        format!(
            "  cow_backend={} artifacts={}",
            format_cow_backend(record.cow_backend),
            record.artifacts.len()
        ),
    ];
    for artifact in record.artifacts {
        lines.push(format!(
            "    {} mode={} logical={} physical={}",
            artifact.rel_path,
            format_artifact_mode(artifact.mode),
            fmt_bytes(artifact.logical_bytes),
            fmt_bytes(artifact.physical_bytes)
        ));
    }
    if record.room_id.is_some() || record.goal_id.is_some() || record.session_id.is_some() {
        lines.push(format!(
            "  room={} goal={} session={}",
            show(record.room_id),
            show(record.goal_id),
            show(record.session_id)
        ));
    }
    lines.push(format!(
        "  ttl_secs={} created_at={} last_used_at={}",
        show(record.ttl_secs),
        record.created_at,
        record.last_used_at
    ));
    lines.join("\n")
}

fn format_list_table(response: WorktreeListResponse) -> String {
    let worktrees = match response {
        WorktreeListResponse::Wrapped { worktrees } | WorktreeListResponse::Bare(worktrees) => {
            worktrees
        }
    };
    if worktrees.is_empty() {
        return "No worktrees.".into();
    }

    let header = [
        "ID",
        "NAME",
        "BRANCH",
        "DIRTY",
        "MERGED",
        "LOGICAL",
        "PHYSICAL",
        "SAVED",
        "COW BACKEND",
        "ARTIFACTS",
        "PATH",
    ];
    let mut widths = header.map(str::len);
    let mut rows = vec![header.map(String::from)];
    for status in worktrees {
        let record = status.record;
        let disk = status.disk;
        let row = [
            record.id,
            record.name,
            status.current_branch.unwrap_or(record.branch),
            status.dirty.to_string(),
            status.is_merged.to_string(),
            fmt_bytes(disk.logical_bytes),
            fmt_bytes(disk.physical_bytes),
            fmt_bytes(disk.estimated_saved_bytes),
            format_cow_backend(record.cow_backend).to_owned(),
            record.artifacts.len().to_string(),
            record.path,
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

fn details(fields: serde_json::Map<String, Value>) -> String {
    let mut suffix = String::new();
    for (key, value) in fields {
        suffix.push_str(&format!(" {key}={value}"));
    }
    suffix
}

fn format_gc_summary(gc: WorktreeGcResult, dry_run: bool) -> String {
    let (title, action, label) = if dry_run || gc.dry_run {
        ("GC dry run", "would_remove", "would_reclaim")
    } else {
        ("GC", "removed", "reclaimed")
    };
    let mut lines = vec![format!(
        "{title} {action}={} skipped={} pruned_git_entries={} {label}={} (estimated)",
        gc.removed.len(),
        gc.skipped.len(),
        gc.pruned_git_entries,
        fmt_bytes(gc.freed_estimated_bytes)
    )];
    for id in gc.removed {
        lines.push(format!("  {action} worktree={id}"));
    }
    for skipped in gc.skipped {
        lines.push(format!(
            "  skipped worktree={} path={} reason={}",
            skipped.id, skipped.path, skipped.reason
        ));
    }
    lines.join("\n")
}

fn format_merge_summary(result: WorktreeMergeResult) -> String {
    format!(
        "Merge worktree={} into={} merged={} head={} message={}",
        result.id, result.into_branch, result.merged, result.head_oid, result.message
    )
}

fn format_remove_summary(result: WorktreeRemoveResult) -> String {
    format!(
        "Remove worktree={} path={} branch={} removed={} branch_deleted={} reclaimed={}{}",
        show(result.worktree_id),
        show(result.path),
        show(result.branch),
        show(result.removed),
        show(result.branch_deleted),
        bytes(result.reclaimed_bytes),
        details(result.extra)
    )
}

fn error_detail(body: &str) -> String {
    let body = body.trim();
    let Ok(Value::Object(fields)) = serde_json::from_str(body) else {
        return body.to_owned();
    };
    let mut parts = Vec::new();
    for key in ["error", "message", "detail", "reason"] {
        match fields.get(key) {
            Some(Value::String(text)) => {
                let text = text.trim();
                if !text.is_empty() {
                    parts.push(text.to_owned());
                }
            }
            Some(value @ Value::Object(map)) if !map.is_empty() => {
                parts.push(format!("{key}={value}"));
            }
            Some(value @ Value::Array(items)) if !items.is_empty() => {
                parts.push(format!("{key}={value}"));
            }
            Some(value @ (Value::Bool(_) | Value::Number(_))) => {
                parts.push(format!("{key}={value}"));
            }
            _ => {}
        }
    }
    if let Some(conflicts @ Value::Array(paths)) = fields.get("conflicts")
        && !paths.is_empty()
    {
        parts.push(format!("conflicts={conflicts}"));
    }
    for key in ["dirty", "is_merged"] {
        if let Some(flag) = fields.get(key).and_then(Value::as_bool) {
            parts.push(format!("{key}={flag}"));
        }
    }
    if parts.is_empty() {
        return body.to_owned();
    }
    parts.join("\n")
}

impl View {
    fn http_error(&self, status: StatusCode, body: &str) -> anyhow::Error {
        if status == StatusCode::SERVICE_UNAVAILABLE
            && let Ok(payload) = serde_json::from_str::<flock_core::ModuleRequiredPayload>(body.trim())
            && payload.error == "module_required"
        {
            let module = if payload.module.trim().is_empty() {
                "worktree"
            } else {
                payload.module.trim()
            };
            let hint = if payload.install_hint.trim().is_empty() {
                format!(
                    "flock module install {module} (or npm i -g @flock-hub/{module})"
                )
            } else {
                payload.install_hint.trim().to_owned()
            };
            let detail = if payload.message.trim().is_empty() {
                format!("Optional module '{module}' is not installed or enabled.")
            } else {
                payload.message.trim().to_owned()
            };
            return anyhow::anyhow!(
                "Hub worktree API returned HTTP {status} (module_required: {module})\n{detail}\nInstall hint: {hint}"
            );
        }
        let mut message = format!("Hub worktree API returned HTTP {status}");
        let detail = error_detail(body);
        if !detail.is_empty() {
            message.push_str(&format!("\n{detail}"));
        }
        let hint = match status {
            StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => {
                "Check the Hub authentication configuration."
            }
            StatusCode::NOT_FOUND => {
                "Check the worktree ID or name and --repo, or run `flock worktree list`."
            }
            StatusCode::SERVICE_UNAVAILABLE => {
                "If the worktree module is not installed or enabled, run `flock module install worktree` or `npm i -g @flock-hub/worktree`."
            }
            StatusCode::CONFLICT | StatusCode::UNPROCESSABLE_ENTITY => match self {
                Self::Remove { force: false } => {
                    "Use --force only if it is safe to discard local changes or unmerged work."
                }
                Self::Merge { ff_only: true } => {
                    "Resolve conflicts or omit --ff-only to allow a merge commit."
                }
                Self::Merge { ff_only: false } => "Resolve conflicts before retrying the merge.",
                _ => "",
            },
            _ => "",
        };
        if !hint.is_empty() {
            message.push_str(&format!("\n{hint}"));
        }
        anyhow::anyhow!(message)
    }

    fn render(self, payload: Value, json_out: bool) -> Result<String> {
        // Preserve unknown fields, absent keys, and bare lists in JSON output.
        if json_out {
            return Ok(serde_json::to_string_pretty(&payload)?);
        }
        let summary = match self {
            Self::Status => WorktreeStatusView::deserialize(&payload).map(format_status_summary),
            Self::List => WorktreeListResponse::deserialize(&payload).map(format_list_table),
            Self::Merge { .. } => {
                WorktreeMergeResult::deserialize(&payload).map(format_merge_summary)
            }
            Self::Remove { .. } => {
                WorktreeRemoveResult::deserialize(&payload).map(format_remove_summary)
            }
            Self::Gc { dry_run } => {
                WorktreeGcResult::deserialize(&payload).map(|gc| format_gc_summary(gc, dry_run))
            }
        };
        // Some Hub versions can return an unstructured result (e.g. a boolean).
        Ok(summary.or_else(|_| serde_json::to_string_pretty(&payload))?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;
    use serde_json::json;

    async fn status_error(code: u16, body: &str, json_out: bool) -> String {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let serve = async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut buf = [0_u8; 2048];
            let mut n = 0;
            while !buf[..n].windows(4).any(|w| w == b"\r\n\r\n") {
                let read = stream.read(&mut buf[n..]).await.unwrap();
                assert_ne!(read, 0);
                n += read;
            }
            let location = if code == 302 {
                "Location: /other\r\n"
            } else {
                ""
            };
            let response = format!(
                "HTTP/1.1 {code} Error\r\n{location}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            stream.write_all(response.as_bytes()).await.unwrap();
        };
        let call = handle_worktree_command(parse(&["status", "topic"]), &base, None, json_out);
        let (_, result) =
            tokio::time::timeout(Duration::from_secs(5), async { tokio::join!(serve, call) })
                .await
                .unwrap();
        result.unwrap_err().to_string()
    }

    #[tokio::test]
    async fn http_errors_preserve_hub_details_even_in_json_mode() {
        for (code, detail) in [
            (409, "dirty checkout"),
            (422, "cannot merge"),
            (404, "no such tree"),
        ] {
            let body = json!({"message": detail}).to_string();
            for json_out in [false, true] {
                let error = status_error(code, &body, json_out).await;
                assert!(
                    error.contains(&code.to_string()) && error.contains(detail),
                    "{error}"
                );
            }
        }
    }

    #[tokio::test]
    async fn validation_errors_keep_structured_details_alongside_the_message() {
        let body = json!({
            "message": "invalid worktree",
            "error": {"reason": "invalid input"},
            "detail": [{"field": "name", "message": "required"}],
            "dirty": null,
            "conflicts": []
        });
        let error = status_error(422, &body.to_string(), true).await;
        for field in [
            "422",
            "invalid worktree",
            "invalid input",
            "name",
            "required",
        ] {
            assert!(error.contains(field), "missing {field} in {error}");
        }
        assert!(!error.contains("dirty") && !error.contains("conflicts"));
    }

    #[tokio::test]
    async fn redirects_report_the_original_non_success_status() {
        let error = status_error(302, "unexpected redirect", false).await;
        assert!(
            error.contains("302") && error.contains("unexpected redirect"),
            "{error}"
        );
    }

    #[tokio::test]
    async fn long_error_body_stops_at_a_utf8_boundary() {
        let body = "雪".repeat(2000);
        let error = status_error(500, &body, false).await;
        assert!(error.contains("500"));
        assert_eq!(error.matches('雪').count(), 4096 / '雪'.len_utf8());
        assert!(!error.contains(char::REPLACEMENT_CHARACTER));
    }

    #[tokio::test]
    async fn offline_hub_suggests_starting_the_daemon() {
        let address = std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap();
        let base = format!("http://{address}");
        let error = tokio::time::timeout(
            std::time::Duration::from_secs(7),
            handle_worktree_command(parse(&["list"]), &base, None, false),
        )
        .await
        .unwrap()
        .unwrap_err()
        .to_string();
        for expected in [&base[..], "flock daemon", "flock service start", "--url"] {
            assert!(error.contains(expected), "{error}");
        }
    }

    #[test]
    fn trims_hub_url_and_bearer_value() {
        let (request, _) = prepare(
            &Client::new(),
            "  http://localhost/hub///  ",
            Some(" abc "),
            parse(&["list"]),
        )
        .unwrap();
        assert_eq!(
            request.url().as_str(),
            "http://localhost/hub/api/v1/worktrees"
        );
        assert_eq!(
            request.headers()[reqwest::header::AUTHORIZATION],
            "Bearer abc"
        );
    }

    #[tokio::test]
    async fn timeout_identifies_the_hub() {
        // Keep the socket open without sending a response.
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let error = Client::new()
            .get(&base)
            .timeout(Duration::from_millis(100))
            .send()
            .await
            .unwrap_err();
        let message = transport_error(&base, error).to_string();
        assert!(
            message.contains("timed out") && message.contains(&base),
            "{message}"
        );
    }

    #[derive(Parser)]
    struct Cli {
        #[command(subcommand)]
        action: WorktreeAction,
    }

    fn parse(args: &[&str]) -> WorktreeAction {
        Cli::try_parse_from(std::iter::once("worktree").chain(args.iter().copied()))
            .unwrap()
            .action
    }

    fn request(args: &[&str]) -> Request {
        let (request, _) = prepare(
            &Client::new(),
            "http://localhost/hub/",
            Some("  "),
            parse(args),
        )
        .unwrap();
        assert!(
            !request
                .headers()
                .contains_key(reqwest::header::AUTHORIZATION)
        );
        request
    }

    fn formatted_error(args: &[&str], status: StatusCode, body: &str) -> String {
        let (_, view) = prepare(&Client::new(), "http://localhost", None, parse(args)).unwrap();
        view.http_error(status, body).to_string()
    }

    #[test]
    fn remove_conflict_reports_checkout_state_and_only_suggests_force_once() {
        let body = json!({
            "error": "cannot remove", "dirty": true, "is_merged": false,
            "conflicts": ["src/a.rs", "src/b.rs"], "detail": "local edits", "reason": "unmerged"
        })
        .to_string();
        let message = formatted_error(&["remove", "topic"], StatusCode::CONFLICT, &body);
        for field in [
            "409",
            "cannot remove",
            "local edits",
            "unmerged",
            "dirty=true",
            "is_merged=false",
            "src/a.rs",
            "src/b.rs",
            "--force",
        ] {
            assert!(message.contains(field), "missing {field} in {message}");
        }
        let forced = formatted_error(
            &["remove", "topic", "--force"],
            StatusCode::UNPROCESSABLE_ENTITY,
            r#"{"message":"worktree in use"}"#,
        );
        assert!(forced.contains("422") && forced.contains("worktree in use"));
        assert!(!forced.contains("--force"));
    }

    #[test]
    fn merge_conflicts_respect_fast_forward_policy() {
        let message = formatted_error(
            &["merge", "topic", "--ff-only"],
            StatusCode::UNPROCESSABLE_ENTITY,
            "  cannot fast-forward \n",
        );
        assert!(message.contains("\ncannot fast-forward\n"), "{message}");
        assert!(message.contains("Resolve conflicts") && message.contains("--ff-only"));
        let regular = formatted_error(
            &["merge", "topic"],
            StatusCode::CONFLICT,
            r#"{"error":"merge failed","conflicts":["README.md"]}"#,
        );
        for field in ["409", "merge failed", "README.md", "Resolve conflicts"] {
            assert!(regular.contains(field), "{regular}");
        }
        assert!(!regular.contains("--ff-only") && !regular.contains("--force"));
    }

    #[test]
    fn status_errors_omit_empty_bodies_and_mutation_hints() {
        for status in [StatusCode::CONFLICT, StatusCode::UNPROCESSABLE_ENTITY] {
            for body in ["", "   \r\n"] {
                let message = formatted_error(&["status", "topic"], status, body);
                assert_eq!(message, format!("Hub worktree API returned HTTP {status}"));
            }
            let message = formatted_error(
                &["status", "topic"],
                status,
                r#"{"message":"busy","dirty":false}"#,
            );
            assert!(message.contains("busy") && message.contains("dirty=false"));
            assert!(!message.contains("is_merged") && !message.contains("--"));
        }
    }

    #[test]
    fn authentication_and_missing_worktree_errors_suggest_next_steps() {
        for status in [StatusCode::UNAUTHORIZED, StatusCode::FORBIDDEN] {
            let message = formatted_error(&["remove", "topic"], status, "access denied");
            assert!(
                message.contains("Hub auth") && message.contains("access denied"),
                "{message}"
            );
            assert!(!message.contains("--force"));
        }
        let message = formatted_error(&["status", "topic"], StatusCode::NOT_FOUND, "");
        for field in ["404", "ID", "name", "--repo", "flock worktree list"] {
            assert!(message.contains(field), "{message}");
        }
    }

    fn body(request: &Request) -> Value {
        serde_json::from_slice(request.body().unwrap().as_bytes().unwrap()).unwrap()
    }

    #[test]
    fn create_sends_options_and_no_artifacts_takes_precedence() {
        let action = parse(&[
            "create",
            "--name",
            "topic",
            "--branch",
            "feature/topic",
            "--base",
            "main",
            "--path",
            "../topic",
            "--sparse",
            "src",
            "--sparse",
            "docs",
            "--artifact-mode",
            "cow",
            "--no-artifacts",
            "--ttl-hours",
            "2",
            "--room",
            "room",
            "--goal",
            "goal",
            "--session",
            "session",
        ]);
        let (request, _) = prepare(&Client::new(), "http://localhost///", None, action).unwrap();
        assert_eq!(request.method(), reqwest::Method::POST);
        assert_eq!(request.url().as_str(), "http://localhost/api/v1/worktrees");
        assert_eq!(
            body(&request),
            json!({
                "repo_root": std::env::current_dir().unwrap(), "name": "topic", "branch": "feature/topic", "base_ref": "main",
                "path": std::path::absolute("../topic").unwrap(), "sparse_paths": ["src", "docs"], "artifact_mode": "skip",
                "no_artifacts": true, "ttl_secs": 7200, "room_id": "room", "goal_id": "goal",
                "session_id": "session"
            })
        );
    }

    #[test]
    fn relative_repo_is_resolved_by_the_cli_for_queries_and_bodies() {
        let cwd = std::env::current_dir().unwrap();
        let expected = cwd.join("repo name");
        for args in [
            &["list"][..],
            &["status", "w"],
            &["merge", "w"],
            &["remove", "w"],
        ] {
            let mut args = args.to_vec();
            args.extend(["--repo", "./repo name"]);
            let req = request(&args);
            let (_, repo) = req
                .url()
                .query_pairs()
                .find(|(key, _)| key == "repo_root")
                .unwrap();
            assert_eq!(Path::new(repo.as_ref()), expected);
        }
        assert_eq!(
            body(&request(&["gc", "--repo", "repo name"]))["repo_root"],
            json!(expected)
        );
        assert_eq!(
            body(&request(&["create", "--name", "w", "--repo", "."]))["repo_root"],
            json!(cwd)
        );
    }

    #[test]
    fn list_encodes_supplied_filters_and_preserves_prefix() {
        let filtered = request(&[
            "list",
            "--repo",
            "/a b/雪?#%",
            "--room",
            "a+b&c",
            "--goal",
            "dev=1",
        ]);
        assert_eq!(filtered.method(), reqwest::Method::GET);
        assert_eq!(
            filtered.url().as_str(),
            "http://localhost/hub/api/v1/worktrees?repo_root=%2Fa+b%2F%E9%9B%AA%3F%23%25&room_id=a%2Bb%26c&goal_id=dev%3D1"
        );
        assert_eq!(
            request(&["list"]).url().as_str(),
            "http://localhost/hub/api/v1/worktrees"
        );
    }

    #[test]
    fn status_uses_one_encoded_segment_and_optional_repo() {
        let r = request(&["status", "a b/雪?#%", "--repo", "/tmp/a b"]);
        assert_eq!(r.method(), reqwest::Method::GET);
        assert_eq!(
            r.url().as_str(),
            "http://localhost/hub/api/v1/worktrees/a%20b%2F%E9%9B%AA%3F%23%25?repo_root=%2Ftmp%2Fa+b"
        );
        assert_eq!(
            request(&["status", "%2F"]).url().path(),
            "/hub/api/v1/worktrees/%252F"
        );
        assert_eq!(request(&["status", "id"]).url().query(), None);
        for id in ["", ".", ".."] {
            assert!(
                prepare(
                    &Client::new(),
                    "http://localhost",
                    None,
                    parse(&["status", id])
                )
                .is_err()
            );
        }
    }

    #[test]
    fn merge_queries_repo_and_posts_target_and_fast_forward_policy() {
        let r = request(&[
            "merge",
            "feat/one",
            "--into",
            "main",
            "--ff-only",
            "--repo",
            "/r",
        ]);
        assert_eq!(r.method(), reqwest::Method::POST);
        assert_eq!(r.url().path(), "/hub/api/v1/worktrees/feat%2Fone/merge");
        assert_eq!(r.url().query(), Some("repo_root=%2Fr"));
        assert_eq!(body(&r), json!({"into_branch":"main", "ff_only":true}));
        assert_eq!(request(&["merge", "topic"]).url().query(), None);
    }

    #[test]
    fn remove_sends_explicit_flags_and_optional_repo() {
        let r = request(&[
            "remove",
            "test#1",
            "--force",
            "--keep-branch",
            "--repo",
            "/r",
        ]);
        assert_eq!(r.method(), reqwest::Method::DELETE);
        assert_eq!(
            r.url().as_str(),
            "http://localhost/hub/api/v1/worktrees/test%231?force=true&keep_branch=true&repo_root=%2Fr"
        );
        assert_eq!(
            request(&["remove", "id"]).url().query(),
            Some("force=false&keep_branch=false")
        );
    }

    #[test]
    fn gc_posts_selection_and_checked_ttl() {
        let r = request(&[
            "gc",
            "--repo",
            "/r",
            "--dry-run",
            "--merged-only",
            "--ttl-hours",
            "3",
        ]);
        assert_eq!(r.method(), reqwest::Method::POST);
        assert_eq!(r.url().path(), "/hub/api/v1/worktrees/gc");
        assert_eq!(
            body(&r),
            json!({
                "repo_root": "/r", "dry_run": true, "ttl_secs": 10800, "merged_only": true
            })
        );
        assert_eq!(ttl_secs(None).unwrap(), None);
        assert_eq!(ttl_secs(Some(0)).unwrap(), Some(0));
        let max = u64::MAX / 3600;
        assert_eq!(ttl_secs(Some(max)).unwrap(), Some(max * 3600));
        let overflow = (max + 1).to_string();
        assert!(
            ttl_secs(Some(max + 1))
                .unwrap_err()
                .to_string()
                .contains(&max.to_string())
        );
        for args in [
            &["gc", "--ttl-hours", &overflow][..],
            &["create", "--name", "a", "--ttl-hours", &overflow][..],
        ] {
            assert!(prepare(&Client::new(), "http://localhost", None, parse(args)).is_err());
        }
    }

    fn status_payload() -> Value {
        json!({
            "record": {
                "id": "w1", "name": "test", "repo_root": "/repo", "path": "/tree",
                "branch": "topic", "base_ref": "main", "cow_backend": "apfs_clonefile",
                "sparse_paths": ["src"],
                "artifacts": [{"rel_path": "target", "mode": "cow", "logical_bytes": 2048,
                    "physical_bytes": 512}],
                "room_id": "r1", "goal_id": null, "session_id": null,
                "ttl_secs": 3600, "created_at": 100, "last_used_at": 200
            },
            "exists": true, "dirty": false, "current_branch": "dev", "head_oid": "abc",
            "is_merged": true,
            "disk": {"logical_bytes": 2048, "physical_bytes": 512, "estimated_saved_bytes": 1536}
        })
    }

    #[test]
    fn artifact_modes_round_trip_through_create_and_status() {
        for mode in ["cow", "symlink", "shared", "skip"] {
            let payload = body(&request(&[
                "create",
                "--name",
                "topic",
                "--artifact-mode",
                mode,
            ]));
            assert_eq!(payload["artifact_mode"], mode);
            assert_eq!(payload["no_artifacts"], false);
            let mut response = status_payload();
            response["record"]["artifacts"][0]["mode"] = payload["artifact_mode"].clone();
            let status = View::Status.render(response, false).unwrap();
            assert!(status.contains(&format!("target mode={mode} ")), "{status}");
        }
        assert!(body(&request(&["create", "--name", "topic"]))["artifact_mode"].is_null());
    }

    #[test]
    fn byte_units_match_workspace_boundaries() {
        for (bytes, expected) in [
            (0, "0 B"),
            (1023, "1023 B"),
            (1024, "1.0 KB"),
            (1536, "1.5 KB"),
            (1 << 20, "1.0 MB"),
            (1 << 30, "1.00 GB"),
            (5 << 28, "1.25 GB"),
        ] {
            assert_eq!(fmt_bytes(bytes), expected);
        }
    }

    #[test]
    fn status_reports_checkout_and_artifact_savings() {
        let summary = View::Status.render(status_payload(), false).unwrap();
        for field in [
            "worktree=w1",
            "exists=true",
            "branch=topic",
            "current_branch=dev",
            "head=abc",
            "path=/tree",
            "dirty=false",
            "merged=true",
            "apfs_clonefile",
            "logical=2.0 KB",
            "physical=512 B",
            "saved=1.5 KB",
            "artifacts=1",
            "target",
            "mode=cow",
            "room=r1",
            "ttl_secs=3600",
            "created_at=100",
            "last_used_at=200",
        ] {
            assert!(summary.contains(field), "missing {field} in {summary}");
        }
    }

    #[test]
    fn missing_checkout_shows_recorded_branch_without_inventing_a_head() {
        let mut payload = status_payload();
        payload["record"]["cow_backend"] = json!("fallback_copy");
        payload["record"]["artifacts"] = json!([]);
        payload["exists"] = json!(false);
        payload["current_branch"] = Value::Null;
        payload["head_oid"] = Value::Null;
        let summary = View::Status.render(payload, false).unwrap();
        assert!(summary.contains("exists=false"));
        assert!(summary.contains("branch=topic current_branch=-"));
        assert!(summary.contains("head=-"));
        assert!(summary.contains("cow_backend=fallback_copy artifacts=0"));
    }

    #[test]
    fn wrapped_and_bare_lists_show_current_or_recorded_branch() {
        let mut second = status_payload();
        second["record"]["id"] = json!("w2");
        second["record"]["cow_backend"] = json!("linux_reflink");
        second["record"]["artifacts"] = json!([]);
        second["current_branch"] = Value::Null;
        second["dirty"] = json!(true);
        let rows = json!([status_payload(), second]);
        let wrapped = json!({"worktrees":rows, "extra":42});
        let table = |value| View::List.render(value, false).unwrap();
        let output = table(rows);
        assert_eq!(output, table(wrapped));
        assert_eq!(output.lines().count(), 3);
        assert!(output.contains("dev") && output.contains("topic"));
        assert!(output.contains("apfs_clonefile") && output.contains("linux_reflink"));
        let mut windows = status_payload();
        windows["record"]["cow_backend"] = json!("windows_block_clone");
        assert!(table(json!([windows])).contains("windows_block_clone"));
        assert!(output.contains("2.0 KB") && output.contains("1.5 KB"));
        assert_eq!(table(json!([])), "No worktrees.");
    }

    #[test]
    fn unrecognized_status_preserves_the_payload_instead_of_guessing_state() {
        let mut payload = status_payload();
        payload["record"]["cow_backend"] = json!("future_backend");
        for value in [payload, json!({"record": {"id": "w1", "artifacts": null}})] {
            let expected = serde_json::to_string_pretty(&value).unwrap();
            assert_eq!(View::Status.render(value, false).unwrap(), expected);
        }
    }

    #[test]
    fn mutation_summaries_keep_the_hub_outcome() {
        let merge = View::Merge { ff_only: false }
            .render(
                json!({
                    "id":"w1", "merged":false, "into_branch":"main",
                    "head_oid":"abc", "message":"conflict in src/lib.rs"
                }),
                false,
            )
            .unwrap();
        assert!(merge.contains("worktree=w1") && merge.contains("into=main"));
        assert!(merge.contains("merged=false") && merge.contains("head=abc"));
        assert!(merge.contains("message=conflict in src/lib.rs"));

        let remove = View::Remove { force: false }
            .render(
                json!({
                    "id":"w1", "removed":true, "branch_deleted":false,
                    "path":"/tree", "reclaimed_bytes":1024, "kept_branch":"topic"
                }),
                false,
            )
            .unwrap();
        assert!(remove.contains("path=/tree") && remove.contains("branch_deleted=false"));
        assert!(remove.contains("removed=true") && remove.contains("reclaimed=1.0 KB"));
        assert!(remove.contains(r#"kept_branch="topic""#));
        assert_eq!(
            View::Remove { force: false }
                .render(json!(true), false)
                .unwrap(),
            "true"
        );
    }

    #[test]
    fn gc_distinguishes_previews_and_reports_skipped_worktrees() {
        let mut value = json!({
            "dry_run": false, "removed": ["w1"],
            "skipped": [{"id": "w2", "path": "/tree", "reason": "dirty"}],
            "pruned_git_entries": false, "freed_estimated_bytes": 2048
        });
        let preview = View::Gc { dry_run: true }
            .render(value.clone(), false)
            .unwrap();
        assert!(preview.contains("dry run") && preview.contains("would_reclaim=2.0 KB"));
        assert!(preview.contains("would_remove=1") && !preview.contains("reclaimed="));
        value["dry_run"] = json!(true);
        assert_eq!(
            View::Gc { dry_run: false }
                .render(value.clone(), false)
                .unwrap(),
            preview
        );

        value["dry_run"] = json!(false);
        value["pruned_git_entries"] = json!(true);
        let report = View::Gc { dry_run: false }.render(value, false).unwrap();
        for field in [
            "removed=1",
            "skipped=1",
            "pruned_git_entries=true",
            "reclaimed=2.0 KB (estimated)",
            "worktree=w1",
            "skipped worktree=w2 path=/tree reason=dirty",
        ] {
            assert!(report.contains(field), "missing {field} in {report}");
        }
    }

    #[test]
    fn json_output_preserves_unknown_fields_and_list_shape() {
        let mut status = status_payload();
        status["record"]["new_field"] = Value::Null;
        for value in [
            json!([status]),
            json!({"worktrees":[status],"page":2}),
            json!({"worktrees":[],"unknown":true}),
        ] {
            let expected = serde_json::to_string_pretty(&value).unwrap();
            assert_eq!(View::List.render(value, true).unwrap(), expected);
        }
    }

    #[test]
    fn http_503_module_required_surfaces_install_hints() {
        let payload = json!({
            "error": "module_required",
            "module": "worktree",
            "message": "worktree module is disabled",
            "install_hint": "flock module install worktree (or npm i -g @flock-hub/worktree)"
        });
        let err = View::List.http_error(StatusCode::SERVICE_UNAVAILABLE, &payload.to_string());
        let text = err.to_string();
        assert!(text.contains("HTTP 503"), "missing 503: {text}");
        assert!(text.contains("module_required"), "missing code: {text}");
        assert!(text.contains("worktree module is disabled"), "missing msg: {text}");
        assert!(text.contains("flock module install worktree"), "missing cli hint: {text}");
        assert!(text.contains("npm i -g @flock-hub/worktree"), "missing npm hint: {text}");

        let fallback = json!({
            "error": "module_required",
            "module": "worktree",
            "message": "",
            "install_hint": ""
        });
        let fallback_text = View::Status
            .http_error(StatusCode::SERVICE_UNAVAILABLE, &fallback.to_string())
            .to_string();
        assert!(fallback_text.contains("flock module install worktree"));
        assert!(fallback_text.contains("npm i -g @flock-hub/worktree"));
    }
}
