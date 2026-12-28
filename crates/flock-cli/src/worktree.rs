//! Worktree commands for the Hub API.

use std::time::Duration;

use anyhow::{Context, Result, ensure};
use clap::{Subcommand, ValueEnum};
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

// Wave 1 mirror structs. Wave 2 alignment with flock-core::types adds nested
// record+disk, removed/skipped/pruned_git_entries/freed_estimated_bytes, and
// no_artifacts: bool.
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum WorktreeArtifactMode {
    Cow,
    Symlink,
    Shared,
    Skip,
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

#[derive(Serialize)]
struct CreateWorktreeRequest {
    repo_root: String,
    name: String,
    branch: Option<String>,
    base_ref: Option<String>,
    path: Option<String>,
    sparse_paths: Vec<String>,
    artifact_mode: Option<WorktreeArtifactMode>,
    ttl_secs: Option<u64>,
    room_id: Option<String>,
    goal_id: Option<String>,
    session_id: Option<String>,
}

#[derive(Serialize)]
struct WorktreeMergeRequest {
    into_branch: Option<String>,
    ff_only: bool,
    repo_root: Option<String>,
}

#[derive(Serialize)]
struct WorktreeGcRequest {
    repo_root: Option<String>,
    dry_run: bool,
    ttl_secs: Option<u64>,
    merged_only: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum WorktreeCowBackend {
    ApfsClonefile,
    LinuxReflink,
    FallbackCopy,
    #[serde(other)]
    Unknown,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct WorktreeArtifactRecord {
    rel_path: Option<String>,
    mode: Option<WorktreeArtifactMode>,
    logical_bytes: Option<u64>,
    physical_bytes: Option<u64>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct WorktreeDiskUsage {
    logical_bytes: Option<u64>,
    physical_bytes: Option<u64>,
    estimated_saved_bytes: Option<u64>,
}

// A partial status must not report a clean checkout or zero usage by default.
#[derive(Default, Deserialize)]
#[serde(default)]
struct WorktreeStatusView {
    id: Option<String>,
    name: Option<String>,
    repo_root: Option<String>,
    path: Option<String>,
    branch: Option<String>,
    base_ref: Option<String>,
    head_oid: Option<String>,
    exists: Option<bool>,
    dirty: Option<bool>,
    is_merged: Option<bool>,
    cow_backend: Option<WorktreeCowBackend>,
    artifact_mode: Option<WorktreeArtifactMode>,
    artifacts: Option<Vec<WorktreeArtifactRecord>>,
    disk_usage: Option<WorktreeDiskUsage>,
    room_id: Option<String>,
    goal_id: Option<String>,
    session_id: Option<String>,
    ttl_secs: Option<u64>,
    created_at_ms: Option<i64>,
    expires_at_ms: Option<i64>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum WorktreeListResponse {
    Wrapped { worktrees: Vec<WorktreeStatusView> },
    Bare(Vec<WorktreeStatusView>),
}

// The Hub may add outcome fields during Wave 1. Keep e.g. skip reasons
// and per-item errors visible in summaries as well as in raw JSON.
#[derive(Deserialize)]
struct WorktreeGcEntry {
    #[serde(alias = "id")]
    worktree_id: Option<String>,
    path: Option<String>,
    reason: Option<String>,
    reclaimed_bytes: Option<u64>,
    #[serde(flatten)]
    extra: serde_json::Map<String, Value>,
}

#[derive(Deserialize)]
struct WorktreeGcResult {
    dry_run: Option<bool>,
    #[serde(alias = "total_reclaimed_bytes")]
    reclaimed_bytes: Option<u64>,
    entries: Option<Vec<WorktreeGcEntry>>,
    #[serde(flatten)]
    extra: serde_json::Map<String, Value>,
}

#[derive(Deserialize)]
struct WorktreeMergeResult {
    #[serde(alias = "id")]
    worktree_id: Option<String>,
    branch: Option<String>,
    into_branch: Option<String>,
    merged: Option<bool>,
    #[serde(alias = "new_head_oid")]
    head_oid: Option<String>,
    #[serde(flatten)]
    extra: serde_json::Map<String, Value>,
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
                repo_root: repo,
                name,
                branch,
                base_ref: base,
                path,
                sparse_paths: sparse,
                artifact_mode: if no_artifacts {
                    Some(WorktreeArtifactMode::Skip)
                } else {
                    artifact_mode.map(Into::into)
                },
                ttl_secs: ttl_secs(ttl_hours)?,
                room_id: room,
                goal_id: goal,
                session_id: session,
            };
            (client.post(url(&[])?).json(&body), View::Status)
        }
        WorktreeAction::List { repo, room, goal } => (
            client.get(url(&[])?).query(&[
                ("repo_root", repo),
                ("room_id", room),
                ("goal_id", goal),
            ]),
            View::List,
        ),
        WorktreeAction::Status { id_or_name, repo } => (
            client
                .get(url(&[&id_or_name])?)
                .query(&[("repo_root", repo)]),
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
                repo_root: repo,
            };
            (
                client.post(url(&[&id_or_name, "merge"])?).json(&body),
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
                .query(&[("repo_root", repo)]),
            View::Remove { force },
        ),
        WorktreeAction::Gc {
            repo,
            dry_run,
            ttl_hours,
            merged_only,
        } => {
            let body = WorktreeGcRequest {
                repo_root: repo,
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

impl std::fmt::Display for WorktreeCowBackend {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::ApfsClonefile => "apfs_clonefile",
            Self::LinuxReflink => "linux_reflink",
            Self::FallbackCopy => "fallback_copy",
            Self::Unknown => "unknown",
        })
    }
}

impl std::fmt::Display for WorktreeArtifactMode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Cow => "cow",
            Self::Symlink => "symlink",
            Self::Shared => "shared",
            Self::Skip => "skip",
        })
    }
}

fn show(value: Option<impl ToString>) -> String {
    value.map(|v| v.to_string()).unwrap_or_else(|| "-".into())
}

fn bytes(value: Option<u64>) -> String {
    value.map(fmt_bytes).unwrap_or_else(|| "-".into())
}

impl WorktreeStatusView {
    fn summary(self) -> String {
        let disk = self.disk_usage.unwrap_or_default();
        let mut lines = vec![
            format!(
                "worktree={} name={} exists={} dirty={} merged={}",
                show(self.id),
                show(self.name),
                show(self.exists),
                show(self.dirty),
                show(self.is_merged)
            ),
            format!("  repo={} path={}", show(self.repo_root), show(self.path)),
            format!(
                "  branch={} base={} head={}",
                show(self.branch),
                show(self.base_ref),
                show(self.head_oid)
            ),
            format!(
                "  logical={} physical={} estimated_saved={}",
                bytes(disk.logical_bytes),
                bytes(disk.physical_bytes),
                bytes(disk.estimated_saved_bytes)
            ),
            format!(
                "  cow_backend={} artifact_mode={} artifacts={}",
                show(self.cow_backend),
                show(self.artifact_mode),
                show(self.artifacts.as_ref().map(Vec::len))
            ),
        ];
        for artifact in self.artifacts.unwrap_or_default() {
            lines.push(format!(
                "    {} mode={} logical={} physical={}",
                show(artifact.rel_path),
                show(artifact.mode),
                bytes(artifact.logical_bytes),
                bytes(artifact.physical_bytes)
            ));
        }
        if self.room_id.is_some() || self.goal_id.is_some() || self.session_id.is_some() {
            lines.push(format!(
                "  room={} goal={} session={}",
                show(self.room_id),
                show(self.goal_id),
                show(self.session_id)
            ));
        }
        if self.ttl_secs.is_some() || self.created_at_ms.is_some() || self.expires_at_ms.is_some() {
            lines.push(format!(
                "  ttl_secs={} created_at_ms={} expires_at_ms={}",
                show(self.ttl_secs),
                show(self.created_at_ms),
                show(self.expires_at_ms)
            ));
        }
        lines.join("\n")
    }
}

impl WorktreeListResponse {
    fn table(self) -> String {
        let worktrees = match self {
            Self::Wrapped { worktrees } | Self::Bare(worktrees) => worktrees,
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
        for w in worktrees {
            let disk = w.disk_usage.unwrap_or_default();
            let row = [
                show(w.id),
                show(w.name),
                show(w.branch),
                show(w.dirty),
                show(w.is_merged),
                bytes(disk.logical_bytes),
                bytes(disk.physical_bytes),
                bytes(disk.estimated_saved_bytes),
                show(w.cow_backend),
                show(w.artifacts.as_ref().map(Vec::len)),
                show(w.path),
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
}

fn details(fields: serde_json::Map<String, Value>) -> String {
    let mut suffix = String::new();
    for (key, value) in fields {
        suffix.push_str(&format!(" {key}={value}"));
    }
    suffix
}

impl WorktreeGcResult {
    fn summary(self, dry_run: bool) -> String {
        let (title, label) = if dry_run || self.dry_run == Some(true) {
            ("GC dry run", "would_reclaim")
        } else {
            ("GC", "reclaimed")
        };
        let mut lines = vec![format!(
            "{title} entries={} {label}={}{}",
            show(self.entries.as_ref().map(Vec::len)),
            bytes(self.reclaimed_bytes),
            details(self.extra)
        )];
        for entry in self.entries.unwrap_or_default() {
            lines.push(format!(
                "  worktree={} path={} reason={} {label}={}{}",
                show(entry.worktree_id),
                show(entry.path),
                show(entry.reason),
                bytes(entry.reclaimed_bytes),
                details(entry.extra)
            ));
        }
        lines.join("\n")
    }
}

impl WorktreeMergeResult {
    fn summary(self) -> String {
        format!(
            "Merge worktree={} branch={} into={} merged={} head={}{}",
            show(self.worktree_id),
            show(self.branch),
            show(self.into_branch),
            show(self.merged),
            show(self.head_oid),
            details(self.extra)
        )
    }
}

impl WorktreeRemoveResult {
    fn summary(self) -> String {
        format!(
            "Remove worktree={} path={} branch={} removed={} branch_deleted={} reclaimed={}{}",
            show(self.worktree_id),
            show(self.path),
            show(self.branch),
            show(self.removed),
            show(self.branch_deleted),
            bytes(self.reclaimed_bytes),
            details(self.extra)
        )
    }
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
        // Render the original payload so unknown fields, absent keys, and bare
        // lists survive without a round trip through the Wave 1 mirrors.
        if json_out {
            return Ok(serde_json::to_string_pretty(&payload)?);
        }
        let summary = match self {
            Self::Status => {
                WorktreeStatusView::deserialize(&payload).map(WorktreeStatusView::summary)
            }
            Self::List => {
                WorktreeListResponse::deserialize(&payload).map(WorktreeListResponse::table)
            }
            Self::Merge { .. } => {
                WorktreeMergeResult::deserialize(&payload).map(WorktreeMergeResult::summary)
            }
            Self::Remove { .. } => {
                WorktreeRemoveResult::deserialize(&payload).map(WorktreeRemoveResult::summary)
            }
            Self::Gc { dry_run } => {
                WorktreeGcResult::deserialize(&payload).map(|gc| gc.summary(dry_run))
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
                "repo_root": ".", "name": "topic", "branch": "feature/topic", "base_ref": "main",
                "path": "../topic", "sparse_paths": ["src", "docs"], "artifact_mode": "skip",
                "ttl_secs": 7200, "room_id": "room", "goal_id": "goal", "session_id": "session"
            })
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
    fn merge_posts_target_and_fast_forward_policy() {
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
        assert_eq!(
            body(&r),
            json!({"into_branch":"main", "ff_only":true, "repo_root":"/r"})
        );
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

    #[test]
    fn artifact_modes_round_trip_and_null_artifacts_keep_a_readable_status() {
        for mode in ["cow", "symlink", "shared", "skip"] {
            let payload = body(&request(&[
                "create",
                "--name",
                "topic",
                "--artifact-mode",
                mode,
            ]));
            assert_eq!(payload["artifact_mode"], mode);
            let status = View::Status
                .render(
                    json!({
                        "id": "w1", "artifact_mode": payload["artifact_mode"], "artifacts": null
                    }),
                    false,
                )
                .unwrap();
            assert!(
                status.contains(&format!("artifact_mode={mode} artifacts=-")),
                "{status}"
            );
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
        let view: WorktreeStatusView = serde_json::from_value(json!({
            "id": "w1", "name": "test", "repo_root": "/repo", "path": "/tree",
            "branch": "topic", "base_ref": "main", "head_oid": "abc",
            "dirty": false, "is_merged": true, "exists": true,
            "cow_backend": "apfs_clonefile", "artifact_mode": "cow",
            "artifacts": [{"rel_path": "target", "mode": "cow", "logical_bytes": 2048,
                "physical_bytes": 512}],
            "disk_usage": {"logical_bytes": 2048, "physical_bytes": 512,
                "estimated_saved_bytes": 1536}, "room_id": "r1", "ttl_secs": 3600
        }))
        .unwrap();
        let summary = view.summary();
        for field in [
            "branch=topic",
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
        ] {
            assert!(summary.contains(field), "missing {field} in {summary}");
        }
    }

    #[test]
    fn wrapped_and_bare_lists_render_identically_with_partial_rows() {
        let rows = json!([{"name":"topic","cow_backend":"future_backend"},
            {"id":"worktree-2","dirty":true,"disk_usage":{"logical_bytes":1024}}]);
        let wrapped = json!({"worktrees":rows, "extra":42});
        let table = |value| {
            serde_json::from_value::<WorktreeListResponse>(value)
                .unwrap()
                .table()
        };
        let output = table(rows);
        assert_eq!(output, table(wrapped));
        assert_eq!(output.lines().count(), 3);
        assert!(output.contains("topic") && output.contains("unknown"));
        assert!(output.contains("1.0 KB") && !output.contains("false"));
        assert_eq!(table(json!([])), "No worktrees.");
    }

    #[test]
    fn mutation_summaries_keep_the_hub_outcome() {
        let merge = View::Merge { ff_only: false }
            .render(
                json!({
                    "worktree_id":"w1", "branch":"dev", "into_branch":"main",
                    "merged":false, "conflicts":["src/lib.rs"]
                }),
                false,
            )
            .unwrap();
        assert!(merge.contains("branch=dev") && merge.contains("into=main"));
        assert!(merge.contains("merged=false") && merge.contains("src/lib.rs"));

        let remove = View::Remove { force: false }
            .render(
                json!({
                    "id":"w1", "removed":true, "branch_deleted":false,
                    "path":"/tree", "reclaimed_bytes":1024
                }),
                false,
            )
            .unwrap();
        assert!(remove.contains("path=/tree") && remove.contains("branch_deleted=false"));
        assert!(remove.contains("removed=true") && remove.contains("reclaimed=1.0 KB"));
        assert_eq!(
            View::Remove { force: false }
                .render(json!(true), false)
                .unwrap(),
            "true"
        );
    }

    #[test]
    fn gc_distinguishes_estimates_from_reclaimed_bytes() {
        let value = json!({"reclaimed_bytes":2048, "entries":[{
            "worktree_id":"w1","path":"/tree","reason":"expired","reclaimed_bytes":2048
        }]});
        let gc: WorktreeGcResult = serde_json::from_value(value.clone()).unwrap();
        let preview = gc.summary(true);
        assert!(preview.contains("dry run") && preview.contains("would_reclaim=2.0 KB"));
        assert!(!preview.contains("reclaimed="));
        let gc: WorktreeGcResult = serde_json::from_value(value).unwrap();
        let report = gc.summary(false);
        assert!(report.contains("reclaimed=2.0 KB") && report.contains("expired"));
        assert!(report.contains("w1") && report.contains("/tree"));
    }

    #[test]
    fn json_output_preserves_unknown_fields_and_list_shape() {
        for value in [
            json!([{"id":"w1","new_field":null}]),
            json!({"worktrees":[{"name":"topic"}],"page":2}),
            json!({"worktrees":[],"unknown":true}),
        ] {
            let expected = serde_json::to_string_pretty(&value).unwrap();
            assert_eq!(View::List.render(value, true).unwrap(), expected);
        }
    }
}
