//! [`CodexSessionScanner`] implementing [`flock_sessiongraph::SessionSourceScanner`].
//!
//! Discovers Codex rollout logs (`rollout-*.jsonl` and `rollout-*.jsonl.zst`) from:
//! - `<codex_home>/archived_sessions/` (depth 0)
//! - `<codex_home>/sessions/<yyyy>/<mm>/<dd>/` (depth 3)
//! - Running WSL distributions' `<wsl_home>/.codex/` on Windows (when `should_probe_wsl` holds)
//!
//! Enriches titles from `<codex_home>/session_index.jsonl`, supports safe `locate_session_log`,
//! and delegates both indexing and on-demand `WorkRecordResult` extraction to [`crate::session_log`].

use crate::layout::{
    CHATGPT_PEER_ID, CodexLayout, running_wsl_codex_homes, should_probe_wsl, validate_session_id,
};
use crate::session_log::{
    codex_fallback_id, extract_work_record_from_codex_log, is_codex_rollout, parse_codex_log_file,
    read_codex_titles, to_parsed_session,
};
use flock_sessiongraph::{
    DiscoveredPayload, DiscoveredSession, ParseLimits, ParsedSession, SessionGraphConfig,
    SessionSourceScanner, WorkRecordRequest, WorkRecordResult,
};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::RwLock;

/// First-class OpenAI Codex scanner for Flock SessionGraph.
#[derive(Debug, Default)]
pub struct CodexSessionScanner {
    /// Optional explicit layout (used in hermetic tests or custom `$CODEX_HOME`).
    layout: Option<CodexLayout>,
    /// Cached `session_index.jsonl` title entries populated during `scan()` so parallel `parse()`
    /// calls do not re-read `session_index.jsonl` for every rollout file.
    titles_cache: RwLock<HashMap<String, String>>,
}

impl CodexSessionScanner {
    /// Creates a scanner resolving `$CODEX_HOME` from environment variables.
    pub fn new() -> Self {
        Self::default()
    }

    /// Creates a scanner pinned to an explicit [`CodexLayout`].
    pub fn with_layout(layout: CodexLayout) -> Self {
        Self {
            layout: Some(layout),
            titles_cache: RwLock::new(HashMap::new()),
        }
    }

    fn resolve_codex_roots(&self) -> Vec<PathBuf> {
        let primary = self
            .layout
            .as_ref()
            .map(|l| l.codex_home.clone())
            .unwrap_or_else(|| CodexLayout::from_env().codex_home);
        let mut roots = vec![primary.clone()];
        if should_probe_wsl(&primary) {
            for wsl_codex in running_wsl_codex_homes() {
                if !roots.contains(&wsl_codex) {
                    roots.push(wsl_codex);
                }
            }
        }
        roots
    }

    fn lookup_titles(&self, file_path: &Path) -> HashMap<String, String> {
        if let Ok(cache) = self.titles_cache.read()
            && !cache.is_empty()
        {
            return cache.clone();
        }
        // Fallback when `parse()` is invoked directly without a prior `scan()`.
        for ancestor in file_path.ancestors().skip(1).take(5) {
            if ancestor.join("session_index.jsonl").is_file() {
                return read_codex_titles(ancestor);
            }
        }
        HashMap::new()
    }
}

impl SessionSourceScanner for CodexSessionScanner {
    fn source_id(&self) -> &'static str {
        CHATGPT_PEER_ID
    }

    fn display_name(&self) -> &'static str {
        "ChatGPT"
    }

    fn root_path(&self, _config: &SessionGraphConfig) -> Option<PathBuf> {
        Some(
            self.layout
                .as_ref()
                .map(|l| l.codex_home.clone())
                .unwrap_or_else(|| CodexLayout::from_env().codex_home),
        )
    }

    fn scan(&self, _config: &SessionGraphConfig) -> Vec<DiscoveredSession> {
        let roots = self.resolve_codex_roots();
        let mut all_titles = HashMap::new();
        let mut found = Vec::new();

        for root in &roots {
            all_titles.extend(read_codex_titles(root));
            found.extend(scan_codex_sessions(root));
        }

        if let Ok(mut cache) = self.titles_cache.write() {
            *cache = all_titles;
        }

        found.sort_by(|a, b| a.file_path.cmp(&b.file_path));
        found
    }

    fn parse(
        &self,
        discovered: &DiscoveredSession,
        limits: &ParseLimits,
    ) -> Result<ParsedSession, String> {
        let parsed = parse_codex_log_file(&discovered.file_path)?;
        let titles = self.lookup_titles(&discovered.file_path);
        Ok(to_parsed_session(
            &parsed,
            &discovered.id_fallback,
            &discovered.workspace_fallback,
            discovered.mtime,
            &titles,
            limits,
        ))
    }

    fn locate_session_log(&self, _config: &SessionGraphConfig, session_id: &str) -> Option<PathBuf> {
        if !validate_session_id(session_id) {
            return None;
        }
        for root in self.resolve_codex_roots() {
            if let Some(p) = locate_codex_session_log(&root, session_id) {
                return Some(p);
            }
        }
        None
    }

    fn extract_work_record(
        &self,
        source_path: &Path,
        req: &WorkRecordRequest,
    ) -> flock_sessiongraph::Result<Option<WorkRecordResult>> {
        extract_work_record_from_codex_log(source_path, req)
    }
}

/// Scans `<codex_root>/archived_sessions/` (depth 0) and `<codex_root>/sessions/` (depth 3)
/// for Codex rollout logs (`rollout-*.jsonl` and `rollout-*.jsonl.zst`).
pub fn scan_codex_sessions(codex_root: &Path) -> Vec<DiscoveredSession> {
    let mut raw_files = Vec::new();
    collect_codex_logs(&codex_root.join("archived_sessions"), 0, &mut raw_files);
    collect_codex_logs(&codex_root.join("sessions"), 3, &mut raw_files);

    let mut found: Vec<DiscoveredSession> = raw_files
        .into_iter()
        .map(|(session_dir, file_path, mtime, size)| {
            let id_fallback = codex_fallback_id(&file_path);
            DiscoveredSession {
                source: CHATGPT_PEER_ID,
                source_path: file_path.to_string_lossy().into_owned(),
                session_dir,
                file_path: file_path.clone(),
                workspace_fallback: CHATGPT_PEER_ID.to_owned(),
                id_fallback,
                mtime,
                size,
                payload: DiscoveredPayload::File(file_path),
            }
        })
        .collect();

    found.sort_by(|left, right| left.file_path.cmp(&right.file_path));
    found
}

/// Locates a Codex rollout log file for `session_id` under `codex_root` (`sessions/` & `archived_sessions/`).
pub fn locate_codex_session_log(codex_root: &Path, session_id: &str) -> Option<PathBuf> {
    if !validate_session_id(session_id) {
        return None;
    }
    let trimmed = session_id.trim();
    for (dir, depth) in [
        (codex_root.join("sessions"), 3u32),
        (codex_root.join("archived_sessions"), 0u32),
    ] {
        if let Some(found) = walk_codex_for_session(&dir, depth, trimmed) {
            return Some(found);
        }
    }
    None
}

fn walk_codex_for_session(dir: &Path, depth: u32, session_id: &str) -> Option<PathBuf> {
    let entries = fs::read_dir(dir).ok()?;
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if file_type.is_dir() {
            if depth > 0
                && let Some(found) = walk_codex_for_session(&path, depth - 1, session_id)
            {
                return Some(found);
            }
            continue;
        }
        if !file_type.is_file() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        if is_codex_rollout(&name).is_none() {
            continue;
        }
        if codex_fallback_id(&path) == session_id || name.contains(session_id) {
            return Some(path);
        }
    }
    None
}

fn collect_codex_logs(directory: &Path, depth: u32, out: &mut Vec<(PathBuf, PathBuf, i64, i64)>) {
    let entries = match fs::read_dir(directory) {
        Ok(entries) => entries,
        Err(_) => return,
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if file_type.is_dir() {
            if depth > 0 {
                collect_codex_logs(&path, depth - 1, out);
            }
            continue;
        }
        if !file_type.is_file() {
            continue;
        }
        if is_codex_rollout(&entry.file_name().to_string_lossy()).is_none() {
            continue;
        }
        let Ok(metadata) = fs::metadata(&path) else {
            continue;
        };
        out.push((
            directory.to_path_buf(),
            path,
            mtime_millis(&metadata),
            metadata.len() as i64,
        ));
    }
}

fn mtime_millis(metadata: &fs::Metadata) -> i64 {
    metadata
        .modified()
        .ok()
        .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|duration| duration.as_millis() as i64)
        .unwrap_or(0)
}
