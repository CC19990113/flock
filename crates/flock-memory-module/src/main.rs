//! Standalone CLI and HTTP sidecar entrypoint for `flock-memory`.

use clap::{Parser, Subcommand};
use flock_memory_module::embed::{
    self, EmbeddingConfigUpdate, EmbeddingProviderKind, ModelCatalog, ModelManager,
};
use flock_memory_module::refiner::{
    FlockAgentConfig, LocalModelConfig, MemoryRefiner, RefinerConfigUpdate, RefinerMode,
};
use flock_memory_module::semantic::{self, VectorBackend};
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
use serde::Serialize;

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
    /// Show embedding provider, credential, model and progress status.
    EmbedStatus {
        #[arg(long)]
        json: bool,
    },
    /// List supported embedding models and mirrors.
    EmbedCatalog {
        #[arg(long)]
        json: bool,
    },
    /// Download or import an embedding model.
    EmbedDownload {
        #[arg(long)]
        model: String,
        #[arg(long)]
        mirror_url: Option<String>,
        #[arg(long, alias = "local-dir")]
        local_dir: Option<PathBuf>,
        #[arg(long)]
        json: bool,
    },
    /// View or update embedding configuration.
    EmbedConfig {
        #[arg(long)]
        provider: Option<String>,
        #[arg(long)]
        model: Option<String>,
        #[arg(long)]
        dimensions: Option<usize>,
        #[arg(long)]
        endpoint: Option<String>,
        #[arg(long)]
        mirror_url: Option<String>,
        #[arg(long, alias = "local-dir")]
        local_dir: Option<PathBuf>,
        #[arg(long)]
        minimum_cosine: Option<f64>,
        #[arg(long)]
        context_minimum_cosine: Option<f64>,
        #[arg(long)]
        all_history_workspaces: bool,
        #[arg(long = "history-workspace")]
        history_workspaces: Vec<String>,
        #[arg(long)]
        background: Option<bool>,
        #[arg(long)]
        clear_api_key: bool,
        #[arg(long)]
        api_key_env: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// View or update refiner configuration.
    RefinerConfig {
        #[arg(long)]
        mode: Option<String>,
        #[arg(long = "enable-feature")]
        enable_features: Vec<String>,
        #[arg(long = "disable-feature")]
        disable_features: Vec<String>,
        #[arg(long)]
        endpoint: Option<String>,
        #[arg(long)]
        model: Option<String>,
        #[arg(long)]
        peer_id: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// Test the configured refiner backend.
    RefinerTest {
        #[arg(long)]
        json: bool,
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

#[derive(Debug, Serialize)]
struct CliEmbeddingStatus {
    config: embed::EmbeddingConfig,
    has_api_key: bool,
    api_key_hint: Option<String>,
    degraded: bool,
    degraded_reason: Option<String>,
    download: embed::DownloadProgress,
    vault: semantic::VaultProgress,
    history: semantic::HistoryProgress,
}

fn embedding_status(home: &std::path::Path, memory_dir: &std::path::Path) -> Result<CliEmbeddingStatus, String> {
    let config = embed::load_config(memory_dir).map_err(|e| e.to_string())?;
    let (has_api_key, api_key_hint) = if config.provider == EmbeddingProviderKind::Http {
        embed::http::credential_status(home, &config).map_err(|e| e.to_string())?
    } else {
        (false, None)
    };
    let runtime = inference_runtime()?;
    let backend = runtime.block_on(semantic::EmbedProviderBackend::load(home, &config));
    let (degraded, degraded_reason, vault, history) = match backend {
        Ok(backend) => {
            let progress = semantic::embedding_progress_with_backend(
                &VaultStore::new(memory_dir),
                backend.as_ref(),
            );
            (
                backend.degraded_reason().is_some(),
                backend.degraded_reason().map(str::to_owned),
                progress.vault,
                progress.history,
            )
        }
        Err(error) => {
            let progress = semantic::embedding_progress(&VaultStore::new(memory_dir));
            (true, Some(error), progress.vault, progress.history)
        }
    };
    Ok(CliEmbeddingStatus {
        config,
        has_api_key,
        api_key_hint,
        degraded,
        degraded_reason,
        download: ModelManager::new(home).progress(),
        vault,
        history,
    })
}

fn parse_embedding_provider(value: &str) -> Result<EmbeddingProviderKind, String> {
    match value.to_ascii_lowercase().as_str() {
        "hash" => Ok(EmbeddingProviderKind::Hash),
        "onnx" => Ok(EmbeddingProviderKind::Onnx),
        "http" => Ok(EmbeddingProviderKind::Http),
        _ => Err("provider must be hash, onnx or http".into()),
    }
}

fn cli_refiner(memory_dir: &std::path::Path) -> MemoryRefiner {
    let refiner = MemoryRefiner::new(memory_dir.to_owned(), memory_dir.to_owned());
    let Some(raw) = std::env::var_os("FLOCK_ADDR") else {
        return refiner;
    };
    let raw = raw.to_string_lossy();
    let base = if raw.contains("://") {
        raw.into_owned()
    } else {
        format!("http://{raw}")
    };
    refiner.clone().with_flockd_url(&base).unwrap_or(refiner)
}

fn parse_refiner_mode(value: &str) -> Result<RefinerMode, String> {
    match value.to_ascii_lowercase().as_str() {
        "off" => Ok(RefinerMode::Off),
        "local_model" | "local-model" => Ok(RefinerMode::LocalModel),
        "flock_agent" | "flock-agent" => Ok(RefinerMode::FlockAgent),
        _ => Err("mode must be off, local_model or flock_agent".into()),
    }
}

fn set_refiner_feature(
    features: &mut flock_memory_module::refiner::RefinerFeatures,
    name: &str,
    enabled: bool,
) -> Result<(), String> {
    match name.to_ascii_lowercase().as_str() {
        "learn" => features.learn = enabled,
        "summarize" => features.summarize = enabled,
        "conflicts" => features.conflicts = enabled,
        "consolidate" => features.consolidate = enabled,
        _ => return Err(format!("unknown refiner feature: {name}")),
    }
    Ok(())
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
        Commands::EmbedStatus { json } => {
            let status = embedding_status(&home, &memory_dir)?;
            if json {
                print_json(&status)?;
            } else {
                println!(
                    "provider={:?} model={} dimensions={} ready={} degraded={}",
                    status.config.provider,
                    status.config.model,
                    status.config.dimensions,
                    !status.degraded,
                    status.degraded
                );
                println!(
                    "api_key={} vault={}/{} history={}/{}",
                    if status.has_api_key { "configured" } else { "missing" },
                    status.vault.embedded,
                    status.vault.total,
                    status.history.embedded,
                    status.history.total
                );
            }
            Ok(())
        }
        Commands::EmbedCatalog { json } => {
            let manager = ModelManager::new(&home);
            let catalog = ModelCatalog::default();
            let mut models = catalog.entries().to_vec();
            manager
                .populate_installed(&mut models)
                .map_err(|e| e.to_string())?;
            let value = serde_json::json!({
                "models": models,
                "mirrors": embed::mirror_presets(),
            });
            if json {
                print_json(&value)
            } else {
                for model in models {
                    println!(
                        "{}\t{}\t{} MB\t{}",
                        model.id,
                        model.name,
                        model.size_mb,
                        if model.installed { "installed" } else { "available" }
                    );
                }
                Ok(())
            }
        }
        Commands::EmbedDownload {
            model,
            mirror_url,
            local_dir,
            json,
        } => {
            let manager = ModelManager::new(&home);
            let request = embed::DownloadRequest {
                model_id: model,
                mirror_url,
                local_model_dir: local_dir,
                sha256: None,
            };
            let installed = inference_runtime()?.block_on(manager.install(
                &ModelCatalog::default(),
                &request,
            ))
            .map_err(|e| e.to_string())?;
            if json {
                print_json(&serde_json::json!({"installed": installed}))
            } else {
                println!("Installed embedding model at {}", installed.display());
                Ok(())
            }
        }
        Commands::EmbedConfig {
            provider,
            model,
            dimensions,
            endpoint,
            mirror_url,
            local_dir,
            minimum_cosine,
            context_minimum_cosine,
            all_history_workspaces,
            history_workspaces,
            background,
            clear_api_key,
            api_key_env,
            json,
        } => {
            let current = embed::load_config(&memory_dir).map_err(|e| e.to_string())?;
            let api_key = match api_key_env {
                Some(name) => Some(
                    std::env::var(&name)
                        .map_err(|_| format!("environment variable {name} is not set"))?,
                ),
                None => None,
            };
            let update = EmbeddingConfigUpdate {
                provider: provider
                    .as_deref()
                    .map(parse_embedding_provider)
                    .transpose()?,
                model,
                dimensions,
                endpoint,
                mirror_url,
                local_model_dir: local_dir,
                minimum_cosine,
                context_minimum_cosine,
                all_history_workspaces: all_history_workspaces.then_some(true),
                history_workspaces: (!history_workspaces.is_empty()).then_some(history_workspaces),
                background,
                api_key,
                clear_api_key,
                ..Default::default()
            };
            let next = current
                .updated(&update, &ModelCatalog::default())
                .map_err(|e| e.to_string())?;
            embed::http::update_credentials(&home, &next, &update)
                .map_err(|e| e.to_string())?;
            embed::save_config(&memory_dir, &next).map_err(|e| e.to_string())?;
            let status = embedding_status(&home, &memory_dir)?;
            if json {
                print_json(&status)
            } else {
                println!("Embedding configuration saved for {:?}/{}", next.provider, next.model);
                Ok(())
            }
        }
        Commands::RefinerConfig {
            mode,
            enable_features,
            disable_features,
            endpoint,
            model,
            peer_id,
            json,
        } => {
            let refiner = cli_refiner(&memory_dir);
            let runtime = inference_runtime()?;
            let current = runtime
                .block_on(refiner.load_config())
                .map_err(|e| e.to_string())?;
            let changed = mode.is_some()
                || !enable_features.is_empty()
                || !disable_features.is_empty()
                || endpoint.is_some()
                || model.is_some()
                || peer_id.is_some();
            let view = if changed {
                let mut features = current.features;
                for feature in &enable_features {
                    set_refiner_feature(&mut features, feature, true)?;
                }
                for feature in &disable_features {
                    set_refiner_feature(&mut features, feature, false)?;
                }
                runtime
                    .block_on(refiner.save_config(RefinerConfigUpdate {
                        mode: mode
                            .as_deref()
                            .map(parse_refiner_mode)
                            .transpose()?
                            .unwrap_or(current.mode),
                        features,
                        local_model: LocalModelConfig {
                            endpoint: endpoint.unwrap_or(current.local_model.endpoint),
                            model: model.unwrap_or(current.local_model.model),
                            timeout_secs: 30,
                        },
                        flock_agent: FlockAgentConfig {
                            peer_id: peer_id.unwrap_or(current.flock_agent.peer_id),
                            timeout_secs: current.flock_agent.timeout_secs,
                        },
                        ..Default::default()
                    }))
                    .map_err(|e| e.to_string())?
            } else {
                current
            };
            if json {
                print_json(&view)
            } else {
                println!("mode={:?}", view.mode);
                println!(
                    "features=learn:{} summarize:{} conflicts:{} consolidate:{}",
                    view.features.learn,
                    view.features.summarize,
                    view.features.conflicts,
                    view.features.consolidate
                );
                Ok(())
            }
        }
        Commands::RefinerTest { json } => {
            let result = inference_runtime()?.block_on(cli_refiner(&memory_dir).test_connection());
            if json {
                print_json(&result)
            } else {
                println!("{}: {} ({} ms)", if result.ok { "ok" } else { "failed" }, result.detail, result.latency_ms);
                Ok(())
            }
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
