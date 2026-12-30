mod merge;
mod registry;
mod server;

use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand, ValueEnum};
use flock_worktree::{
    CreateWorktreeRequest, WorktreeArtifactMode, WorktreeRemoveResult,
    git::{self, CheckoutGuard},
};
use merge::merge_with_strategy;
use registry::{Registry, registry_path};
use std::path::PathBuf;

#[derive(Debug, Parser)]
#[command(
    name = "flock-worktree",
    version,
    about = "Standalone Git worktree CLI with copy-on-write artifacts and HTTP sidecar mode"
)]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum ArtifactModeArg {
    Cow,
    Symlink,
    Shared,
    Skip,
}

impl From<ArtifactModeArg> for WorktreeArtifactMode {
    fn from(value: ArtifactModeArg) -> Self {
        match value {
            ArtifactModeArg::Cow => WorktreeArtifactMode::Cow,
            ArtifactModeArg::Symlink => WorktreeArtifactMode::Symlink,
            ArtifactModeArg::Shared => WorktreeArtifactMode::Shared,
            ArtifactModeArg::Skip => WorktreeArtifactMode::Skip,
        }
    }
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum MergeStrategyArg {
    Merge,
    Squash,
    Ff,
}

impl MergeStrategyArg {
    fn as_str(self) -> &'static str {
        match self {
            MergeStrategyArg::Merge => "merge",
            MergeStrategyArg::Squash => "squash",
            MergeStrategyArg::Ff => "ff",
        }
    }
}

#[derive(Debug, Subcommand)]
enum Commands {
    /// Create a linked Git worktree with copy-on-write artifacts.
    Create {
        #[arg(long)]
        repo: PathBuf,
        #[arg(long)]
        name: String,
        #[arg(long)]
        branch: Option<String>,
        #[arg(long)]
        base: Option<String>,
        #[arg(long)]
        path: Option<PathBuf>,
        #[arg(long = "sparse")]
        sparse_paths: Vec<String>,
        #[arg(long = "artifact-mode", value_enum)]
        artifact_mode: Option<ArtifactModeArg>,
        #[arg(long = "no-artifacts")]
        no_artifacts: bool,
        #[arg(long = "ttl-hours")]
        ttl_hours: Option<u64>,
        #[arg(long)]
        room: Option<String>,
        #[arg(long)]
        goal: Option<String>,
        #[arg(long)]
        session: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// List registered worktrees.
    List {
        #[arg(long)]
        repo: Option<PathBuf>,
        #[arg(long)]
        json: bool,
    },
    /// Inspect a worktree by id, name, or path.
    #[command(visible_alias = "inspect")]
    Status {
        target: String,
        #[arg(long)]
        repo: Option<PathBuf>,
        #[arg(long)]
        json: bool,
    },
    /// Merge a worktree branch into a target branch.
    Merge {
        target_worktree: String,
        #[arg(long)]
        repo: Option<PathBuf>,
        #[arg(long)]
        target: Option<String>,
        #[arg(long, value_enum, default_value_t = MergeStrategyArg::Merge)]
        strategy: MergeStrategyArg,
        #[arg(long)]
        json: bool,
    },
    /// Remove a linked worktree and optionally delete its branch.
    #[command(visible_alias = "remove")]
    Rm {
        target: String,
        #[arg(long)]
        repo: Option<PathBuf>,
        #[arg(long)]
        force: bool,
        #[arg(long = "keep-branch")]
        keep_branch: bool,
        #[arg(long)]
        json: bool,
    },
    /// Garbage-collect clean merged or expired linked worktrees.
    Gc {
        #[arg(long)]
        repo: Option<PathBuf>,
        #[arg(long = "dry-run")]
        dry_run: bool,
        /// Require a merge and expiry of any configured TTL.
        #[arg(long)]
        merged_only: bool,
        /// Override the lifetime recorded at creation, in seconds.
        #[arg(long)]
        ttl_secs: Option<u64>,
        #[arg(long)]
        json: bool,
    },
    /// Run as a loopback HTTP sidecar controlled over stdin/stdout.
    Serve {
        #[arg(long, default_value_t = 0)]
        port: u16,
        #[arg(long, env = "FLOCK_MODULE_TOKEN")]
        token: Option<String>,
    },
}

fn print_json<T: serde::Serialize>(value: &T) -> Result<()> {
    println!("{}", serde_json::to_string_pretty(value)?);
    Ok(())
}

#[tokio::main]
async fn main() -> Result<()> {
    let cli = Cli::parse();
    match cli.command {
        Commands::Create {
            repo,
            name,
            branch,
            base,
            path,
            sparse_paths,
            artifact_mode,
            no_artifacts,
            ttl_hours,
            room,
            goal,
            session,
            json,
        } => {
            let ttl_secs = ttl_hours.map(|h| h.saturating_mul(3600));
            let req = CreateWorktreeRequest {
                repo_root: repo,
                name,
                branch,
                base_ref: base,
                path,
                sparse_paths,
                artifact_mode: artifact_mode.map(Into::into),
                no_artifacts,
                ttl_secs,
                room_id: room,
                goal_id: goal,
                session_id: session,
            };
            let reg_path = registry_path()?;
            let _lock = Registry::lock(&reg_path)?;
            let mut reg = Registry::load_from(&reg_path)?;
            let entry = reg.create(&reg_path, &req)?;
            if json {
                print_json(&entry)?;
            } else {
                println!(
                    "created {} ({}) at {} [branch: {}]",
                    entry.info.name,
                    entry.id,
                    entry.info.path.display(),
                    entry.info.branch
                );
            }
        }
        Commands::List { repo, json } => {
            let reg_path = registry_path()?;
            let reg = Registry::load_from(&reg_path)?;
            let entries = reg.list_filtered(repo.as_deref());
            if json {
                print_json(&entries)?;
            } else if entries.is_empty() {
                println!("no registered worktrees");
            } else {
                for e in entries {
                    println!(
                        "{}\t{}\t{}\t{}",
                        e.id,
                        e.info.name,
                        e.info.branch,
                        e.info.path.display()
                    );
                }
            }
        }
        Commands::Status { target, repo, json } => {
            let reg_path = registry_path()?;
            let reg = Registry::load_from(&reg_path)?;
            let (path, base_ref, entry_id) = match reg.resolve(&target, repo.as_deref()) {
                Ok(entry) => (
                    entry.info.path.clone(),
                    Some(entry.info.base_ref.clone()),
                    Some(entry.id.clone()),
                ),
                Err(_) if PathBuf::from(&target).exists() => (PathBuf::from(&target), None, None),
                Err(err) => return Err(err),
            };
            let status = flock_worktree::inspect_worktree(&path, base_ref.as_deref())?;
            if json {
                print_json(&serde_json::json!({
                    "id": entry_id,
                    "path": path,
                    "exists": status.exists,
                    "dirty": status.dirty,
                    "current_branch": status.current_branch,
                    "head_oid": status.head_oid,
                    "is_merged": status.is_merged,
                    "disk": status.disk,
                }))?;
            } else {
                println!(
                    "path={} exists={} dirty={} merged={} branch={}",
                    path.display(),
                    status.exists,
                    status.dirty,
                    status.is_merged,
                    status.current_branch.as_deref().unwrap_or("(detached)")
                );
            }
        }
        Commands::Merge {
            target_worktree,
            repo,
            target,
            strategy,
            json,
        } => {
            let reg_path = registry_path()?;
            let reg = Registry::load_from(&reg_path)?;
            let (wt_path, default_target) = match reg.resolve(&target_worktree, repo.as_deref()) {
                Ok(entry) => (entry.info.path.clone(), Some(entry.info.base_ref.clone())),
                Err(_) if PathBuf::from(&target_worktree).exists() => {
                    (PathBuf::from(&target_worktree), None)
                }
                Err(err) => return Err(err),
            };
            let into_branch = target
                .or(default_target)
                .context("specify --target <branch> when worktree has no recorded base_ref")?;
            let res = merge_with_strategy(&wt_path, &into_branch, strategy.as_str())?;
            if json {
                print_json(&res)?;
            } else {
                println!(
                    "merged={} into={} head={} {}",
                    res.merged, res.into_branch, res.head_oid, res.message
                );
            }
        }
        Commands::Rm {
            target,
            repo,
            force,
            keep_branch,
            json,
        } => {
            let reg_path = registry_path()?;
            let _lock = Registry::lock(&reg_path)?;
            let mut reg = Registry::load_from(&reg_path)?;
            let res = match reg.resolve(&target, repo.as_deref()) {
                Ok(entry) => {
                    let info = &entry.info;
                    if force
                        && info
                            .path
                            .symlink_metadata()
                            .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
                    {
                        WorktreeRemoveResult {
                            removed: true,
                            path: info.path.clone(),
                            branch: Some(info.branch.clone()),
                            branch_deleted: false,
                        }
                    } else {
                        git::remove_checked(
                            &info.path,
                            &CheckoutGuard::registered(info, None),
                            force,
                            keep_branch,
                        )?
                    }
                }
                Err(_) if repo.is_none() && PathBuf::from(&target).is_dir() => {
                    flock_worktree::remove_worktree(&target, force, keep_branch)?
                }
                Err(err) => return Err(err),
            };
            reg.entries.retain(|e| e.info.path != res.path);
            reg.save_to(&reg_path)?;
            if json {
                print_json(&res)?;
            } else {
                println!(
                    "removed={} path={} branch_deleted={}",
                    res.removed,
                    res.path.display(),
                    res.branch_deleted
                );
            }
        }
        Commands::Gc {
            repo,
            dry_run,
            merged_only,
            ttl_secs,
            json,
        } => {
            let reg_path = registry_path()?;
            let _lock = Registry::lock(&reg_path)?;
            let mut reg = Registry::load_from(&reg_path)?;
            let res = git::gc_registered(
                reg.list_filtered(repo.as_deref())
                    .into_iter()
                    .map(|e| &e.info),
                dry_run,
                ttl_secs,
                merged_only,
            );
            if !res.removed.is_empty() {
                reg.entries.retain(|e| !res.removed.contains(&e.info.path));
                reg.save_to(&reg_path)?;
            }
            if json {
                print_json(&res)?;
            } else {
                println!(
                    "dry_run={} removed={} would_remove={} skipped={}",
                    res.dry_run,
                    res.removed.len(),
                    res.would_remove.len(),
                    res.skipped.len()
                );
            }
        }
        Commands::Serve { port, token } => {
            let Some(token) = token else {
                bail!("--token or FLOCK_MODULE_TOKEN is required");
            };
            server::serve(port, token).await?;
        }
    }
    Ok(())
}
