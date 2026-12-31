//! Standalone CLI and HTTP sidecar entrypoint for `flock-memory`.

use clap::{Parser, Subcommand};
use flock_memory_module::MODULE_VERSION;
use flock_memory_module::server::{ServeConfig, serve};
use flock_memory_module::vault::conflicts::{Action as ReviewAction, ReviewRequest};
use flock_memory_module::vault::learning::{Action, LearningRequest};
use flock_memory_module::vault::{
    ConsolidateRequest, ContextQuery, VaultListQuery, VaultStore, VaultUpsertRequest,
};
use std::io::{self, Read};
use std::path::PathBuf;
use std::process::ExitCode;

#[derive(Debug, Parser)]
#[command(
    name = "flock-memory",
    version = MODULE_VERSION,
    about = "Flock Memory v2 Markdown Vault CLI and loopback HTTP sidecar"
)]
struct Cli {
    /// Override the Markdown Vault root directory (defaults to $FLOCK_HOME/memory or ~/.config/flock/memory).
    #[arg(long, global = true, env = "FLOCK_MEMORY_DIR")]
    memory_dir: Option<PathBuf>,

    /// Existing SQLite index. For the home Vault, use the home index when available.
    #[arg(long, global = true, env = "FLOCK_SESSIONGRAPH_DB")]
    sessiongraph_db: Option<PathBuf>,

    /// Override Flock home directory (defaults to $FLOCK_HOME or ~/.config/flock).
    #[arg(long, global = true, env = "FLOCK_HOME")]
    flock_home: Option<PathBuf>,

    #[command(subcommand)]
    command: Commands,
}

#[derive(Debug, Subcommand)]
enum Commands {
    /// Resolve a full SessionGraph path to a deterministic Vault partition.
    ProjectId { path: String },
    /// Roll back an interrupted publish and reconcile the associated SQLite index.
    Recover,
    /// Compare workspace notes and archived versions. Preview unless a revision is selected.
    Conflicts {
        #[arg(long)]
        workspace: String,
        /// Archive a conflicting published note by ID.
        #[arg(long, requires = "if_match", conflicts_with = "restore")]
        archive: Option<String>,
        /// Restore an archived note by its revision ETag.
        #[arg(long, requires = "if_match")]
        restore: Option<String>,
        #[arg(long)]
        if_match: Option<String>,
    },
    /// Preview local suggestions as JSON. Approve or dismiss one with the preview ETag.
    Learn {
        /// Exact workspace string from the local SessionGraph index.
        #[arg(long)]
        source_workspace: String,
        /// Destination workspace name in the Markdown Vault.
        #[arg(long)]
        workspace: String,
        /// Compare default and adaptive REST/CLI startup at this byte budget.
        #[arg(long)]
        max_tokens: Option<usize>,
        #[arg(long, requires = "if_match", conflicts_with = "dismiss")]
        approve: Option<String>,
        /// Archive a related published note with this approval. Repeat for multiple IDs.
        #[arg(long = "replace", requires = "approve")]
        replace_ids: Option<Vec<String>>,
        #[arg(long, requires = "if_match")]
        dismiss: Option<String>,
        #[arg(long)]
        if_match: Option<String>,
    },
    /// Preview, apply or roll back a local OpenViking memory export bundle.
    ImportViking {
        bundle: PathBuf,
        /// Compare the export and current Vault without writing either.
        #[arg(long, group = "migration_action")]
        compare: bool,
        /// Insert missing notes as drafts using the reviewed bundle ETag.
        #[arg(long, group = "migration_action")]
        apply: Option<String>,
        /// After review, publish only unchanged drafts created by this batch.
        #[arg(long, group = "migration_action")]
        publish: Option<String>,
        /// Delete only unchanged notes created by this batch.
        #[arg(long, group = "migration_action")]
        rollback: Option<String>,
    },
    /// Prepare one batch of missing vectors for the configured local model.
    EmbedBackfill {
        /// Process only the exact history workspaces listed in embedding.json.
        #[arg(long)]
        history: bool,
    },
    /// Search published notes in the current Vault project/agent context.
    Search {
        query: String,
        /// Also return historical evidence from this exact local workspace.
        #[arg(long, requires = "workspace")]
        history: bool,
        #[arg(long)]
        workspace: Option<String>,
        #[arg(long)]
        agent: Option<String>,
        #[arg(long)]
        limit: Option<usize>,
    },
    /// List notes in the Markdown Vault.
    List {
        #[arg(long)]
        id: Option<String>,
        #[arg(long)]
        scope: Option<String>,
        #[arg(long = "type")]
        kind: Option<String>,
        #[arg(long)]
        workspace: Option<String>,
        #[arg(long)]
        agent: Option<String>,
        #[arg(long)]
        query: Option<String>,
        #[arg(long)]
        stale_only: bool,
        #[arg(long)]
        staleness_days: Option<u64>,
        #[arg(long)]
        offset: Option<usize>,
        #[arg(long)]
        limit: Option<usize>,
        #[arg(long)]
        json: bool,
    },
    /// Save (create or update) a note in the Markdown Vault.
    Save {
        #[arg(long)]
        id: Option<String>,
        #[arg(long)]
        scope: String,
        #[arg(long = "type")]
        kind: String,
        #[arg(long, default_value = "")]
        title: String,
        #[arg(long, alias = "body", conflicts_with = "stdin")]
        content: Option<String>,
        /// Read note content from stdin.
        #[arg(long)]
        stdin: bool,
        #[arg(long)]
        workspace: Option<String>,
        #[arg(long)]
        agent: Option<String>,
        #[arg(long = "tag")]
        tags: Vec<String>,
        #[arg(long)]
        draft: bool,
        #[arg(long)]
        staleness_days: Option<u64>,
        #[arg(long)]
        if_match: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// Delete a note from the Markdown Vault.
    Delete {
        id: String,
        #[arg(long)]
        scope: Option<String>,
        #[arg(long)]
        workspace: Option<String>,
        #[arg(long)]
        agent: Option<String>,
        #[arg(long)]
        if_match: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// Consolidate duplicate notes and compact MEMORY.md derived indexes.
    Consolidate {
        #[arg(long)]
        scope: Option<String>,
        #[arg(long = "type")]
        kind: Option<String>,
        #[arg(long)]
        workspace: Option<String>,
        #[arg(long)]
        agent: Option<String>,
        #[arg(long)]
        query: Option<String>,
        #[arg(long)]
        id: Option<String>,
        #[arg(long)]
        stale_only: bool,
        #[arg(long)]
        staleness_days: Option<u64>,
        #[arg(long)]
        prune_stale: bool,
        #[arg(long)]
        dry_run: bool,
        #[arg(long)]
        if_match: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// Build bounded startup context from non-draft Vault notes.
    Context {
        #[arg(long)]
        workspace: Option<String>,
        #[arg(long)]
        agent: Option<String>,
        #[arg(long)]
        query: Option<String>,
        #[arg(long)]
        limit: Option<usize>,
        #[arg(long)]
        max_tokens: Option<usize>,
        /// Match workspace task labels and prioritize decisions and corrections under pressure.
        #[arg(long)]
        adaptive: bool,
        #[arg(long)]
        json: bool,
    },
    /// Run as a loopback-only authenticated HTTP sidecar managed by stdin EOF.
    Serve {
        /// Loopback port to bind (`0` chooses an ephemeral free port).
        #[arg(long, default_value_t = 0)]
        port: u16,
        /// Bearer token required on every request (or set FLOCK_MODULE_TOKEN).
        #[arg(long, env = "FLOCK_MODULE_TOKEN")]
        token: Option<String>,
    },
}

fn default_flock_home() -> PathBuf {
    if let Some(home) = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")) {
        return PathBuf::from(home).join(".config").join("flock");
    }
    PathBuf::from(".config").join("flock")
}

fn resolve_home(cli: &Cli) -> PathBuf {
    cli.flock_home.clone().unwrap_or_else(default_flock_home)
}

fn resolve_memory_dir(cli: &Cli, home: &std::path::Path) -> PathBuf {
    cli.memory_dir
        .clone()
        .unwrap_or_else(|| home.join("memory"))
}

fn cli_store(memory_dir: PathBuf, sessiongraph_db: Option<PathBuf>) -> VaultStore {
    let sync_db = sessiongraph_db.filter(|p| p.exists());
    VaultStore::with_root_and_index(memory_dir, sync_db)
}

fn print_json<T: serde::Serialize>(value: &T) -> Result<(), String> {
    let text = serde_json::to_string_pretty(value).map_err(|e| e.to_string())?;
    println!("{text}");
    Ok(())
}

const SKIPPED_SYNC: &str = "SQLite sync skipped. No existing index is associated with this Vault. Search may be stale. \
    Run consolidate --dry-run with the same --memory-dir and --sessiongraph-db <existing-db>, \
    then apply the reviewed plan to refresh the index.";

fn inference_runtime() -> Result<tokio::runtime::Runtime, String> {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| e.to_string())
}

fn run(cli: Cli) -> Result<(), String> {
    let home = resolve_home(&cli);
    let memory_dir = resolve_memory_dir(&cli, &home);
    let sessiongraph_db = cli.sessiongraph_db;
    // Only the home Vault has an implicit association with the home index.
    let review_store = || {
        let default_vault = memory_dir == home.join("memory");
        let db = sessiongraph_db
            .clone()
            .or_else(|| default_vault.then(|| home.join("sessiongraph.db")))
            .filter(|path| path.is_file());
        let skipped = db.is_none() && (!default_vault || sessiongraph_db.is_some());
        (
            VaultStore::with_root_and_index(memory_dir.clone(), db),
            skipped,
        )
    };

    match cli.command {
        Commands::ImportViking {
            bundle,
            compare,
            apply,
            publish,
            rollback,
        } => {
            use flock_memory_module::vault::migration::ImportAction;
            let action = if compare {
                ImportAction::Compare
            } else if let Some(tag) = &publish {
                ImportAction::Publish(tag)
            } else if let Some(tag) = &apply {
                ImportAction::Apply(tag)
            } else if let Some(tag) = &rollback {
                ImportAction::Rollback(tag)
            } else {
                ImportAction::Preview
            };
            let (store, _) = review_store();
            print_json(
                &store
                    .import_viking(&bundle, action)
                    .map_err(|e| e.to_string())?,
            )
        }
        Commands::EmbedBackfill { history } => {
            let (store, _) = review_store();
            print_json(
                &inference_runtime()?
                    .block_on(flock_memory_module::semantic::backfill(store, history))?,
            )
        }
        Commands::Search {
            query,
            history,
            workspace,
            agent,
            limit,
        } => {
            let (store, _) = review_store();
            let semantic = inference_runtime()?.block_on(flock_memory_module::semantic::query(
                store.root(),
                Some(&query),
            ));
            print_json(
                &store
                    .search_ranked(
                        &ContextQuery {
                            workspace,
                            agent,
                            limit,
                            query: Some(query),
                            max_tokens: None,
                        },
                        semantic.as_ref(),
                        history,
                    )
                    .map_err(|e| e.to_string())?,
            )
        }
        Commands::ProjectId { path } => {
            let key = flock_sessiongraph::vault::project_id(&path)
                .ok_or("expected an absolute workspace path")?;
            print_json(&serde_json::json!({"workspace":key}))
        }
        Commands::Recover => {
            let (store, _) = review_store();
            let recovered = store.recover().map_err(|e| e.to_string())?;
            print_json(
                &serde_json::json!({"rolled_back":recovered,"sync_skipped":!store.has_index()}),
            )
        }
        Commands::Conflicts {
            workspace,
            archive,
            restore,
            if_match,
        } => {
            let action = if archive.is_some() {
                ReviewAction::Archive
            } else if restore.is_some() {
                ReviewAction::Restore
            } else {
                ReviewAction::Preview
            };
            let preview = matches!(action, ReviewAction::Preview);
            let req = ReviewRequest {
                workspace,
                action,
                id: archive,
                revision: restore,
            };
            let (store, skipped) = review_store();
            let mut report = store
                .review_conflicts(req, if_match.as_deref())
                .map_err(|e| e.to_string())?;
            if !preview && skipped {
                report.warnings.push(SKIPPED_SYNC.into());
            }
            print_json(&report)
        }
        Commands::Learn {
            source_workspace,
            workspace,
            max_tokens,
            approve,
            replace_ids,
            dismiss,
            if_match,
        } => {
            let (action, id) = match (approve, dismiss) {
                (Some(id), None) if replace_ids.is_some() => (Action::Replace, Some(id)),
                (Some(id), None) => (Action::Approve, Some(id)),
                (None, Some(id)) => (Action::Dismiss, Some(id)),
                (None, None) if if_match.is_none() => (Action::Preview, None),
                _ => return Err("use --if-match with exactly one review action".into()),
            };
            let db = sessiongraph_db.unwrap_or_else(|| home.join("sessiongraph.db"));
            let store = VaultStore::with_root_and_index(memory_dir, Some(db));
            let req = LearningRequest {
                source_workspace,
                workspace,
                max_tokens,
                replace_ids,
                action,
                id,
            };
            let result = store
                .learn(req, if_match.as_deref())
                .map_err(|e| e.to_string())?;
            print_json(&result)
        }
        Commands::List {
            id,
            scope,
            kind,
            workspace,
            agent,
            query,
            stale_only,
            staleness_days,
            offset,
            limit,
            json,
        } => {
            let store = cli_store(memory_dir, None);
            let snap = store
                .snapshot(&VaultListQuery {
                    id,
                    offset,
                    scope,
                    kind,
                    workspace,
                    agent,
                    query,
                    stale_only,
                    staleness_days,
                    limit,
                })
                .map_err(|e| e.to_string())?;
            if json {
                print_json(&snap)?;
            } else if snap.notes.is_empty() {
                println!("No vault notes found.");
            } else {
                for n in &snap.notes {
                    let scope_label = match (&n.workspace, &n.agent) {
                        (Some(ws), _) => format!("{}:{ws}", n.scope),
                        (_, Some(ag)) => format!("{}:{ag}", n.scope),
                        _ => n.scope.clone(),
                    };
                    let draft_flag = if n.draft { " [draft]" } else { "" };
                    let stale_flag = if n.stale { " [stale]" } else { "" };
                    let title = if n.title.is_empty() { &n.id } else { &n.title };
                    println!(
                        "{}\t{}\t{}\t{}{}{}",
                        n.id, scope_label, n.kind, title, draft_flag, stale_flag
                    );
                }
            }
            Ok(())
        }
        Commands::Save {
            id,
            scope,
            kind,
            title,
            content,
            stdin,
            workspace,
            agent,
            tags,
            draft,
            staleness_days,
            if_match,
            json,
        } => {
            let body = if stdin {
                let mut buf = String::new();
                io::stdin()
                    .read_to_string(&mut buf)
                    .map_err(|e| format!("failed to read stdin: {e}"))?;
                buf
            } else {
                content.unwrap_or_default()
            };
            let req = VaultUpsertRequest {
                id: id.unwrap_or_else(|| uuid::Uuid::new_v4().to_string()),
                scope,
                kind,
                title,
                content: body,
                workspace,
                agent,
                tags,
                draft,
                staleness_days,
            };
            let (store, _) = review_store();
            let saved = store
                .upsert_with_snapshot(req, if_match.as_deref())
                .map_err(|e| e.to_string())?;
            if json {
                print_json(&saved)?;
            } else {
                println!("Saved {} (etag: {})", saved.note.id, saved.etag);
                for w in &saved.warnings {
                    eprintln!("warning: {w}");
                }
            }
            Ok(())
        }
        Commands::Delete {
            id,
            scope,
            workspace,
            agent,
            if_match,
            json,
        } => {
            let selector = match (scope.as_deref(), workspace.as_deref(), agent.as_deref()) {
                (None | Some("workspace"), Some(name), None) => Some(("workspace", Some(name))),
                (None | Some("agent"), None, Some(name)) => Some(("agent", Some(name))),
                (s, None, None) => s.map(|v| (v, None)),
                _ => return Err("inconsistent vault scope selector".to_owned()),
            };
            let (store, _) = review_store();
            let saved = store
                .delete_with_snapshot(&id, selector, if_match.as_deref())
                .map_err(|e| e.to_string())?;
            if json {
                print_json(&serde_json::json!({
                    "deleted": true,
                    "id": saved.note.id,
                    "etag": saved.etag,
                    "warnings": saved.warnings,
                }))?;
            } else {
                println!("Deleted {} (etag: {})", saved.note.id, saved.etag);
                for w in &saved.warnings {
                    eprintln!("warning: {w}");
                }
            }
            Ok(())
        }
        Commands::Consolidate {
            scope,
            kind,
            workspace,
            agent,
            query,
            id,
            stale_only,
            staleness_days,
            prune_stale,
            dry_run,
            if_match,
            json,
        } => {
            let req = ConsolidateRequest {
                scope,
                kind,
                workspace,
                agent,
                query,
                id,
                stale_only,
                staleness_days,
                dry_run,
                prune_stale,
            };
            let (store, skipped) = review_store();
            let mut report = store
                .consolidate_if_match(&req, if_match.as_deref())
                .map_err(|e| e.to_string())?
                .for_response();
            if !req.dry_run && skipped {
                report.warnings.push(SKIPPED_SYNC.into());
            }
            if json {
                print_json(&report)?;
            } else {
                let mode = if report.dry_run { "Dry run" } else { "Applied" };
                println!(
                    "{mode}: scanned={}, duplicates={}, removed={}, stale_removed={}, index={} lines/{} bytes",
                    report.scanned,
                    report.duplicates,
                    report.removed,
                    report.stale_removed,
                    report.index_lines,
                    report.index_bytes
                );
                if report.dry_run {
                    println!("Plan ETag: {}", report.etag);
                    for path in &report.would_remove {
                        println!("Would remove: {}", path.display());
                    }
                }
                for w in &report.warnings {
                    eprintln!("warning: {w}");
                }
            }
            Ok(())
        }
        Commands::Context {
            workspace,
            agent,
            query,
            limit,
            max_tokens,
            adaptive,
            json,
        } => {
            let store = cli_store(memory_dir, None);
            let semantic = if adaptive {
                inference_runtime()?.block_on(flock_memory_module::semantic::context_query(
                    store.root(),
                    query.as_deref(),
                ))
            } else {
                None
            };
            let ctx = store
                .context_ranked(
                    &ContextQuery {
                        workspace,
                        agent,
                        query,
                        limit,
                        max_tokens,
                    },
                    adaptive,
                    semantic.as_ref(),
                )
                .map_err(|e| e.to_string())?;
            if json {
                print_json(&ctx)?;
            } else {
                print!("{}", ctx.context);
            }
            Ok(())
        }
        Commands::Serve { port, token } => {
            let token = token.unwrap_or_default();
            if token.trim().is_empty() {
                return Err(
                    "missing bearer token: pass --token <token> or set FLOCK_MODULE_TOKEN"
                        .to_owned(),
                );
            }
            let db_path = sessiongraph_db.unwrap_or_else(|| home.join("sessiongraph.db"));
            let cfg = ServeConfig {
                port,
                token,
                flock_home: home,
                memory_dir,
                sessiongraph_db: db_path,
            };
            let rt = tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .build()
                .map_err(|e| format!("failed to start tokio runtime: {e}"))?;
            rt.block_on(serve(cfg))
        }
    }
}

fn main() -> ExitCode {
    tracing_subscriber::fmt()
        .with_writer(io::stderr)
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("warn")),
        )
        .init();

    let cli = Cli::parse();
    match run(cli) {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("flock-memory: {err}");
            ExitCode::FAILURE
        }
    }
}
