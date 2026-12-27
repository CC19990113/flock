//! [`AntigravitySessionScanner`] implementing [`flock_sessiongraph::SessionSourceScanner`].
//!
//! Scans all 3 Antigravity `<app_data_dir>/brain` roots (`antigravity`, `antigravity-cli`,
//! `antigravity-ide`), enriches sessions with authoritative read-only `conversation_summaries.db`
//! metadata (`title`, `workspace_path`, `parent_session`, `last_modified_time`), and delegates
//! transcript + work-record parsing to the unified [`crate::transcript`] parser.

use crate::layout::{APP_DATA_DIR_NAMES, AntigravityLayout, validate_session_id};
use crate::summaries_db::{
    ConversationSummary, read_registered_workspaces, read_summaries_from_paths,
};
use crate::transcript::{
    TranscriptEventKind, extract_work_record_from_transcript, has_truncated_fields,
    infer_workspace_from_paths, parse_transcript_file,
};
use chrono::DateTime;
use flock_sessiongraph::parse::format_tool_result_text;
use flock_sessiongraph::{
    DiscoveredPayload, DiscoveredSession, DiscoveredWorkspace, ParseLimits, ParsedEntry,
    ParsedSession, SessionGraphConfig, SessionGraphError, SessionSourceScanner, WorkRecordRequest,
    WorkRecordResult,
};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::RwLock;

/// First-class Antigravity scanner for Flock SessionGraph.
#[derive(Debug, Default)]
pub struct AntigravitySessionScanner {
    /// Optional explicit layout (used in hermetic tests or when injecting a custom `$GEMINI_HOME`).
    layout: Option<AntigravityLayout>,
    /// Cached `conversation_summaries.db` entries populated during `scan()` so parallel `parse()`
    /// calls do not re-open SQLite for every transcript file.
    summaries_cache: RwLock<HashMap<String, ConversationSummary>>,
}

impl AntigravitySessionScanner {
    /// Creates a scanner that derives all 3 `<app_data_dir>` roots from [`SessionGraphConfig`].
    pub fn new() -> Self {
        Self::default()
    }

    /// Creates a scanner pinned to an explicit [`AntigravityLayout`].
    pub fn with_layout(layout: AntigravityLayout) -> Self {
        Self {
            layout: Some(layout),
            summaries_cache: RwLock::new(HashMap::new()),
        }
    }

    fn resolve_brain_and_db_roots(
        &self,
        config: &SessionGraphConfig,
    ) -> (Vec<PathBuf>, Vec<PathBuf>) {
        if let Some(ref layout) = self.layout {
            return (layout.brain_dirs(), layout.summaries_db_paths());
        }

        let Some(root) = config.antigravity_root.as_deref() else {
            return (Vec::new(), Vec::new());
        };

        // If `config.antigravity_root` is `<gemini_home>/<app_data_dir>/brain`, expand to all 3
        // `<app_data_dir>` roots (`antigravity`, `antigravity-cli`, `antigravity-ide`).
        if let Some(gemini_home) = detect_gemini_home_from_brain_root(root) {
            let layout = AntigravityLayout::from_gemini_home(gemini_home);
            return (layout.brain_dirs(), layout.summaries_db_paths());
        }

        // Custom standalone brain root (e.g. unit test fixture): scan it directly and check
        // sibling `conversation_summaries.db` in its parent directory.
        let mut dbs = Vec::new();
        if let Some(parent) = root.parent() {
            dbs.push(parent.join("conversation_summaries.db"));
        }
        (vec![root.to_path_buf()], dbs)
    }

    fn lookup_summary(&self, conversation_id: &str, brain_dir: &Path) -> Option<ConversationSummary> {
        if let Ok(cache) = self.summaries_cache.read() {
            if let Some(found) = cache.get(conversation_id) {
                return Some(found.clone());
            }
        }
        // Fallback for direct `parse()` calls without a preceding `scan()`.
        let app_dir = brain_dir.parent().and_then(Path::parent)?;
        let db_path = app_dir.join("conversation_summaries.db");
        let summaries = read_summaries_from_paths(&[db_path]);
        summaries.get(conversation_id).cloned()
    }
}

impl SessionSourceScanner for AntigravitySessionScanner {
    fn source_id(&self) -> &'static str {
        "antigravity"
    }

    fn display_name(&self) -> &'static str {
        "Antigravity"
    }

    fn read_raw_event(
        &self,
        source_path: &Path,
        seq: i64,
    ) -> flock_sessiongraph::Result<Option<serde_json::Value>> {
        read_raw_event_from_source(source_path, seq)
    }

    fn root_path(&self, config: &SessionGraphConfig) -> Option<PathBuf> {
        if let Some(ref layout) = self.layout {
            return Some(layout.gemini_home.join("antigravity").join("brain"));
        }
        config.antigravity_root.clone()
    }

    fn scan(&self, config: &SessionGraphConfig) -> Vec<DiscoveredSession> {
        let (brain_roots, db_paths) = self.resolve_brain_and_db_roots(config);
        if brain_roots.is_empty() {
            return Vec::new();
        }

        let summaries = read_summaries_from_paths(&db_paths);
        if let Ok(mut cache) = self.summaries_cache.write() {
            *cache = summaries.clone();
        }

        let mut by_id: HashMap<String, DiscoveredSession> = HashMap::new();
        for brain_root in brain_roots {
            for discovered in scan_brain_root(&brain_root, &summaries) {
                match by_id.get(&discovered.id_fallback) {
                    Some(existing) if existing.mtime >= discovered.mtime => {}
                    _ => {
                        by_id.insert(discovered.id_fallback.clone(), discovered);
                    }
                }
            }
        }

        let mut out: Vec<DiscoveredSession> = by_id.into_values().collect();
        out.sort_by(|a, b| a.id_fallback.cmp(&b.id_fallback));
        out
    }

    fn scan_workspaces(&self, config: &SessionGraphConfig) -> Vec<DiscoveredWorkspace> {
        let projects_dir = if let Some(ref layout) = self.layout {
            layout.projects_dir()
        } else if let Some(root) = config.antigravity_root.as_deref() {
            if let Some(gemini_home) = detect_gemini_home_from_brain_root(root) {
                AntigravityLayout::from_gemini_home(gemini_home).projects_dir()
            } else {
                return Vec::new();
            }
        } else {
            return Vec::new();
        };

        read_registered_workspaces(&projects_dir)
            .into_iter()
            .map(|ws| DiscoveredWorkspace {
                source: "antigravity",
                workspace: ws.workspace_path,
                name: ws.name,
                updated_at: ws.updated_at_ms,
            })
            .collect()
    }

    fn parse(
        &self,
        discovered: &DiscoveredSession,
        limits: &ParseLimits,
    ) -> Result<ParsedSession, String> {
        let parsed = parse_transcript_file(&discovered.file_path)?;
        let brain_dir = discovered.session_dir.as_path();
        let summary = self.lookup_summary(&discovered.id_fallback, brain_dir);

        let mut entries: Vec<ParsedEntry> = Vec::new();
        let mut current_turn = 0i64;
        let mut last_event_time = 0i64;

        for event in &parsed.events {
            if let Some(ts) = event.time_ms {
                if ts > last_event_time {
                    last_event_time = ts;
                }
            }
            let event_time = event.time_ms.unwrap_or(last_event_time);

            match &event.kind {
                TranscriptEventKind::UserInput { text } => {
                    current_turn += 1;
                    push_entry(
                        &mut entries,
                        "user",
                        text.clone(),
                        event.step_index,
                        event_time,
                        Some(current_turn),
                        limits.max_entry_chars,
                    );
                }
                TranscriptEventKind::PlannerResponse {
                    tool_calls,
                    content,
                    ..
                } => {
                    let turn_num = if current_turn == 0 {
                        current_turn = 1;
                        1
                    } else {
                        current_turn
                    };
                    if let Some(c) = content {
                        if !c.trim().is_empty() {
                            push_entry(
                                &mut entries,
                                "assistant",
                                c.clone(),
                                event.step_index,
                                event_time,
                                Some(turn_num),
                                limits.max_entry_chars,
                            );
                        }
                    }
                    for call in tool_calls {
                        let tool_text = if call.args_text.is_empty() {
                            call.name.clone()
                        } else {
                            format!("{} {}", call.name, call.args_text)
                        };
                        if !tool_text.trim().is_empty() {
                            push_entry(
                                &mut entries,
                                "tool",
                                tool_text,
                                event.step_index,
                                event_time,
                                Some(turn_num),
                                limits.tool_call_chars,
                            );
                        }
                    }
                }
                TranscriptEventKind::ToolResult {
                    tool_name,
                    output,
                    is_error,
                    ..
                } => {
                    let turn_num = if current_turn == 0 {
                        current_turn = 1;
                        1
                    } else {
                        current_turn
                    };
                    let text = format_tool_result_text(
                        tool_name.as_deref(),
                        None,
                        *is_error,
                        output,
                    );
                    if !text.is_empty() {
                        push_entry(
                            &mut entries,
                            "tool_result",
                            text,
                            event.step_index,
                            event_time,
                            Some(turn_num),
                            limits.tool_call_chars,
                        );
                    }
                }
                TranscriptEventKind::Ignored => {}
            }
        }

        let summary_mtime = summary
            .as_ref()
            .map(|s| s.last_modified_time)
            .filter(|&t| t > 0);
        let fallback_mtime = (discovered.mtime > 0).then_some(discovered.mtime);

        let mut created_at = parsed.created_at;
        let mut last_at = parsed.last_at;

        if let Some(sum_t) = summary_mtime {
            if last_at < sum_t {
                last_at = sum_t;
            }
            if created_at == 0 {
                created_at = sum_t;
            }
        }
        if let Some(file_t) = fallback_mtime {
            if last_at == 0 {
                last_at = file_t;
            }
            if created_at == 0 {
                created_at = file_t;
            }
        }
        if last_at < created_at {
            last_at = created_at;
        }

        // Authoritative enrichment order:
        // 1. `conversation_summaries.db` primary_workspace
        // 2. Explicit transcript `cwd`
        // 3. Git-root inference from tool-call paths
        // 4. Fallback `"antigravity"`
        let cwd = summary
            .as_ref()
            .and_then(|s| s.primary_workspace.clone())
            .or(parsed.explicit_cwd)
            .or_else(|| infer_workspace_from_paths(&parsed.inferred_paths))
            .unwrap_or_else(|| "antigravity".to_owned());

        // Authoritative title priority:
        // 1. `conversation_summaries.db` title
        // 2. Explicit transcript title
        // 3. `task.md` / `implementation_plan.md` heading
        // 4. First user message fallback
        let title = summary
            .as_ref()
            .and_then(|s| s.title.clone())
            .or(parsed.explicit_title)
            .or_else(|| read_brain_title(brain_dir))
            .or_else(|| {
                parsed
                    .first_user_text
                    .as_deref()
                    .and_then(fallback_title_from_text)
            });

        let parent_session = summary
            .as_ref()
            .and_then(|s| s.parent_conversation_id.clone());

        if let Some(ref title_text) = title {
            if !title_text.trim().is_empty() {
                push_entry(
                    &mut entries,
                    "title",
                    title_text.clone(),
                    0,
                    last_at,
                    None,
                    limits.max_entry_chars,
                );
            }
        }

        Ok(ParsedSession {
            id: discovered.id_fallback.clone(),
            cwd,
            created_at,
            last_at,
            title,
            parent_session,
            origin: Some("antigravity".to_owned()),
            agent_preset: None,
            turns: parsed.turns.len() as i64,
            entries,
        })
    }

    fn locate_session_log(&self, config: &SessionGraphConfig, session_id: &str) -> Option<PathBuf> {
        if !validate_session_id(session_id) {
            return None;
        }
        let (brain_roots, _) = self.resolve_brain_and_db_roots(config);
        let mut best: Option<(PathBuf, i64)> = None;
        for root in brain_roots {
            let Some(candidate) = AntigravityLayout::transcript_path_in(&root, session_id) else {
                continue;
            };
            let Ok(meta) = fs::metadata(&candidate) else {
                continue;
            };
            if !meta.is_file() {
                continue;
            }
            let mtime = mtime_millis(&meta);
            if best.as_ref().is_none_or(|(_, best_m)| mtime >= *best_m) {
                best = Some((candidate, mtime));
            }
        }
        best.map(|(p, _)| p)
    }

    fn extract_work_record(
        &self,
        source_path: &Path,
        req: &WorkRecordRequest,
    ) -> flock_sessiongraph::Result<Option<WorkRecordResult>> {
        extract_work_record_from_transcript(source_path, req)
    }
}

/// Reads one raw event from an Antigravity `transcript.jsonl` file at `seq` (`step_index`,
/// falling back to 0-based line index), lazily hydrating `truncated_fields` from sibling
/// `transcript_full.jsonl` when present.
pub fn read_raw_event_from_source(
    source_path: &Path,
    seq: i64,
) -> flock_sessiongraph::Result<Option<Value>> {
    if seq < 0 || !source_path.is_file() {
        return Ok(None);
    }
    let text = fs::read_to_string(source_path)
        .map_err(|e| SessionGraphError::Io(format!("read {}: {e}", source_path.display())))?;

    let mut matched: Option<(usize, Value)> = None;
    for (idx, raw_line) in text.split('\n').enumerate() {
        let line = raw_line.trim();
        if line.is_empty() {
            continue;
        }
        let Ok(compact) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        if !compact.is_object() {
            continue;
        }
        let step_index = json_i64(&compact, "step_index").unwrap_or(idx as i64);
        if step_index == seq {
            matched = Some((idx, compact));
            break;
        }
    }

    let Some((line_idx, compact)) = matched else {
        return Ok(None);
    };

    let hydrated = if has_truncated_fields(&compact) {
        hydrate_from_transcript_full(source_path, seq, line_idx, compact)
    } else {
        compact
    };

    let event_seq = json_i64(&hydrated, "step_index").unwrap_or(seq);
    let event_time = hydrated
        .get("created_at")
        .and_then(Value::as_str)
        .and_then(|s| DateTime::parse_from_rfc3339(s.trim()).ok())
        .map(|dt| dt.timestamp_millis())
        .or_else(|| json_i64(&hydrated, "time"))
        .unwrap_or(0);
    let event_type = hydrated
        .get("type")
        .and_then(Value::as_str)
        .unwrap_or("event")
        .to_owned();

    Ok(Some(json!({
        "seq": event_seq,
        "time": event_time,
        "type": event_type,
        "record": hydrated,
    })))
}

fn hydrate_from_transcript_full(
    transcript_path: &Path,
    target_step: i64,
    target_line_idx: usize,
    compact: Value,
) -> Value {
    let full_path = AntigravityLayout::transcript_full_path_for(transcript_path);
    let Ok(full_text) = fs::read_to_string(&full_path) else {
        return compact;
    };
    let mut by_line_idx: Option<Value> = None;
    for (idx, raw_line) in full_text.split('\n').enumerate() {
        let line = raw_line.trim();
        if line.is_empty() {
            continue;
        }
        let Ok(val) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        if !val.is_object() {
            continue;
        }
        if json_i64(&val, "step_index") == Some(target_step) {
            return val;
        }
        if idx == target_line_idx {
            by_line_idx = Some(val);
        }
    }
    by_line_idx.unwrap_or(compact)
}

fn json_i64(val: &Value, key: &str) -> Option<i64> {
    val.get(key).and_then(|v| {
        v.as_i64()
            .or_else(|| v.as_u64().and_then(|u| i64::try_from(u).ok()))
            .or_else(|| v.as_f64().filter(|f| f.is_finite()).map(|f| f as i64))
    })
}

fn detect_gemini_home_from_brain_root(root: &Path) -> Option<PathBuf> {
    if root.file_name().and_then(|n| n.to_str()) != Some("brain") {
        return None;
    }
    let app_dir = root.parent()?;
    let app_name = app_dir.file_name().and_then(|n| n.to_str())?;
    if !APP_DATA_DIR_NAMES.contains(&app_name) {
        return None;
    }
    app_dir.parent().map(Path::to_path_buf)
}

fn scan_brain_root(
    brain_root: &Path,
    summaries: &HashMap<String, ConversationSummary>,
) -> Vec<DiscoveredSession> {
    let entries = match fs::read_dir(brain_root) {
        Ok(entries) => entries,
        Err(e) if e.kind() == ErrorKind::NotFound => return Vec::new(),
        Err(_) => return Vec::new(),
    };

    let mut found = Vec::new();
    for entry in entries.flatten() {
        let is_dir = entry.file_type().map(|t| t.is_dir()).unwrap_or(false);
        if !is_dir {
            continue;
        }
        let brain_dir = entry.path();
        let conversation_id = entry.file_name().to_string_lossy().into_owned();
        if !validate_session_id(&conversation_id) {
            continue;
        }
        let transcript = brain_dir
            .join(".system_generated")
            .join("logs")
            .join("transcript.jsonl");
        let metadata = match fs::metadata(&transcript) {
            Ok(meta) if meta.is_file() => meta,
            _ => continue,
        };
        let file_mtime = mtime_millis(&metadata);
        let summary_mtime = summaries
            .get(&conversation_id)
            .map(|s| s.last_modified_time)
            .unwrap_or(0);
        let workspace_fallback = summaries
            .get(&conversation_id)
            .and_then(|s| s.primary_workspace.clone())
            .unwrap_or_else(|| "antigravity".to_owned());

        found.push(DiscoveredSession {
            source: "antigravity",
            source_path: transcript.to_string_lossy().into_owned(),
            session_dir: brain_dir,
            file_path: transcript.clone(),
            workspace_fallback,
            id_fallback: conversation_id,
            mtime: file_mtime.max(summary_mtime),
            size: metadata.len() as i64,
            payload: DiscoveredPayload::File(transcript),
        });
    }
    found
}

fn read_brain_title(brain_dir: &Path) -> Option<String> {
    for candidate in ["task.md", "implementation_plan.md"] {
        let path = brain_dir.join(candidate);
        let Ok(content) = fs::read_to_string(path) else {
            continue;
        };
        for line in content.lines() {
            let trimmed = line.trim();
            if let Some(heading) = trimmed.strip_prefix("# ") {
                let heading = heading.trim();
                if !heading.is_empty() && !heading.eq_ignore_ascii_case("task") {
                    return Some(heading.to_owned());
                }
            }
        }
    }
    None
}

fn push_entry(
    entries: &mut Vec<ParsedEntry>,
    kind: &'static str,
    text: String,
    seq: i64,
    time: i64,
    turn: Option<i64>,
    max_units: usize,
) {
    let (clipped_text, clipped) = clip_utf16(&text, max_units);
    entries.push(ParsedEntry {
        seq,
        time,
        turn,
        kind,
        text: clipped_text,
        clipped,
    });
}

fn clip_utf16(text: &str, max_units: usize) -> (String, bool) {
    if max_units == 0 {
        return (String::new(), !text.is_empty());
    }
    let mut units = 0usize;
    let mut end = 0usize;
    for (idx, ch) in text.char_indices() {
        let ch_units = ch.len_utf16();
        if units + ch_units > max_units {
            return (text[..end].to_owned(), true);
        }
        units += ch_units;
        end = idx + ch.len_utf8();
    }
    (text.to_owned(), false)
}

fn fallback_title_from_text(text: &str) -> Option<String> {
    let first_line = text
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty() && !line.starts_with('<'))?;
    let (clipped, was_clipped) = clip_utf16(first_line, 80);
    if was_clipped {
        Some(format!("{clipped}…"))
    } else {
        Some(clipped)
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use tempfile::TempDir;

    #[test]
    fn parse_captures_tool_result_with_prefix_and_cap() {
        let tmp = TempDir::new().unwrap();
        let brain_dir = tmp.path().join("antigravity").join("brain").join("conv-tr");
        let logs = brain_dir.join(".system_generated").join("logs");
        fs::create_dir_all(&logs).unwrap();
        let transcript = logs.join("transcript.jsonl");
        let lines = [
            r#"{"step_index":1,"source":"USER_EXPLICIT","type":"USER_INPUT","created_at":"2026-12-08T10:00:01Z","content":"check build"}"#,
            r#"{"step_index":2,"source":"MODEL","type":"PLANNER_RESPONSE","created_at":"2026-12-08T10:00:02Z","tool_calls":[{"id":"c1","name":"run_command","args":{"CommandLine":"cargo test"}}],"content":"running"}"#,
            r#"{"step_index":3,"source":"MODEL","type":"GENERIC","created_at":"2026-12-08T10:00:03Z","call_id":"c1","name":"run_command","status":"FAILED","content":"exit code 101: compile failed"}"#,
        ];
        fs::write(&transcript, format!("{}\n", lines.join("\n"))).unwrap();

        let scanner = AntigravitySessionScanner::new();
        let discovered = DiscoveredSession {
            source: "antigravity",
            source_path: transcript.to_string_lossy().into_owned(),
            session_dir: brain_dir,
            file_path: transcript,
            workspace_fallback: "antigravity".to_owned(),
            id_fallback: "conv-tr".to_owned(),
            mtime: 1,
            size: 1,
            payload: DiscoveredPayload::File(PathBuf::new()),
        };
        let limits = ParseLimits {
            max_entry_chars: 500,
            tool_call_chars: 30,
        };
        let parsed = scanner.parse(&discovered, &limits).unwrap();
        let tool_results: Vec<_> = parsed
            .entries
            .iter()
            .filter(|e| e.kind == "tool_result")
            .collect();
        assert_eq!(tool_results.len(), 1);
        assert_eq!(tool_results[0].turn, Some(1));
        assert_eq!(tool_results[0].text, "[run_command error] exit code ");
        assert!(tool_results[0].clipped);
    }

    #[test]
    fn hydrates_truncated_tool_result_and_folds_via_sessiongraph_engine() {
        let tmp = TempDir::new().unwrap();
        let gemini_home = tmp.path().join("gemini");
        let brain_dir = gemini_home
            .join("antigravity")
            .join("brain")
            .join("conv-ag-fold");
        let logs = brain_dir.join(".system_generated").join("logs");
        fs::create_dir_all(&logs).unwrap();

        let full_err = format!(
            "Compiling flock-sessiongraph\n\
             error[E0308]: mismatched types in crates/flock-sessiongraph/src/query.rs:88\n\
             {}\n\
             Command exited with code 101",
            "  note: compiler detail line\n".repeat(12)
        );
        let compact_lines = [
            r#"{"step_index":1,"source":"USER_EXPLICIT","type":"USER_INPUT","created_at":"2026-12-26T02:00:01Z","cwd":"/Users/dev/flock","content":"<USER_REQUEST>\n排查 Antigravity ToolResult 折叠\n</USER_REQUEST><ADDITIONAL_METADATA>meta</ADDITIONAL_METADATA>"}"#.to_owned(),
            r#"{"step_index":2,"source":"MODEL","type":"PLANNER_RESPONSE","created_at":"2026-12-26T02:00:02Z","tool_calls":[{"id":"c1","name":"run_command","args":{"CommandLine":"cargo test"}}],"content":"运行检查。"}"#.to_owned(),
            r#"{"step_index":3,"source":"MODEL","type":"GENERIC","created_at":"2026-12-26T02:00:03Z","call_id":"c1","name":"run_command","status":"FAILED","truncated_fields":["content"],"content":"truncated..."}"#.to_owned(),
            r#"{"step_index":4,"source":"MODEL","type":"TOOL_RESULT","created_at":"2026-12-26T02:00:04Z","call_id":"c2","name":"read_file","output":"ok"}"#.to_owned(),
        ];
        let full_lines = [
            compact_lines[0].clone(),
            compact_lines[1].clone(),
            serde_json::json!({
                "step_index": 3,
                "source": "MODEL",
                "type": "GENERIC",
                "created_at": "2026-12-26T02:00:03Z",
                "call_id": "c1",
                "name": "run_command",
                "status": "FAILED",
                "content": full_err
            })
            .to_string(),
            compact_lines[3].clone(),
        ];

        fs::write(logs.join("transcript.jsonl"), format!("{}\n", compact_lines.join("\n"))).unwrap();
        fs::write(logs.join("transcript_full.jsonl"), format!("{}\n", full_lines.join("\n"))).unwrap();

        let index_path = tmp.path().join("sessiongraph.db");
        let mut cfg = SessionGraphConfig::isolated(&index_path);
        cfg.antigravity_root = Some(gemini_home.join("antigravity").join("brain"));
        let mut engine = flock_sessiongraph::SessionGraphEngine::new(cfg);
        engine.replace_scanner(Box::new(AntigravitySessionScanner::new()));

        let report = engine
            .index(flock_sessiongraph::IndexRequest::default())
            .unwrap();
        assert_eq!(report.sessions, 1);

        // L3 session with default fold_tools=true folds heavy seq 3 while keeping short seq 4 raw
        let folded = engine
            .query(flock_sessiongraph::SessionGraphQuery {
                operation: Some("session".to_owned()),
                session_id: Some("conv-ag-fold".to_owned()),
                ..Default::default()
            })
            .unwrap();
        let entries = folded["entries"].as_array().unwrap();
        let tr_heavy = entries
            .iter()
            .find(|e| e["kind"] == "tool_result" && e["eventSeq"] == 3)
            .unwrap();
        assert_eq!(tr_heavy["folded"], true);
        assert_eq!(tr_heavy["eventSeq"], 3);
        assert_eq!(tr_heavy["toolSummary"]["toolName"], "run_command");
        assert_eq!(tr_heavy["toolSummary"]["status"], "error");
        assert_eq!(tr_heavy["toolSummary"]["exitCode"], 101);
        assert!(tr_heavy["toolSummary"]["errorHint"]
            .as_str()
            .unwrap()
            .contains("error[E0308]"));

        let tr_short = entries
            .iter()
            .find(|e| e["kind"] == "tool_result" && e["eventSeq"] == 4)
            .unwrap();
        assert!(tr_short.get("folded").is_none());
        assert_eq!(tr_short["text"], "[read_file] ok");

        // fold_tools=false preserves hydrated full output
        let unfolded = engine
            .query(flock_sessiongraph::SessionGraphQuery {
                operation: Some("session".to_owned()),
                session_id: Some("conv-ag-fold".to_owned()),
                fold_tools: Some(false),
                ..Default::default()
            })
            .unwrap();
        let raw_tr = unfolded["entries"]
            .as_array()
            .unwrap()
            .iter()
            .find(|e| e["kind"] == "tool_result" && e["eventSeq"] == 3)
            .unwrap();
        assert!(raw_tr.get("folded").is_none());
        assert!(raw_tr["text"]
            .as_str()
            .unwrap()
            .contains("note: compiler detail line"));
    }

    #[test]
    fn zero_interference_guards_reject_config_json_and_dsh_sessiongraph_index() {
        let tmp = TempDir::new().unwrap();
        let home = tmp.path().join("home");
        let gemini = home.join(".gemini");
        let layout = AntigravityLayout::from_roots(&home, &gemini);
        assert!(layout.is_forbidden_path(&gemini.join("config").join("config.json")));
        assert!(!layout.is_forbidden_path(&layout.global_mcp_config_path()));

        let dsh_home = tmp.path().join("custom-dsh");
        fs::create_dir_all(dsh_home.join("sessions")).unwrap();
        for name in ["index.db", "index.db-wal", "index.db-shm"] {
            let forbidden = dsh_home.join("sessiongraph").join(name);
            let mut cfg = SessionGraphConfig::isolated(&forbidden);
            cfg.dsh_sessions_root = Some(dsh_home.join("sessions"));
            let mut engine = flock_sessiongraph::SessionGraphEngine::new(cfg);
            engine.replace_scanner(Box::new(AntigravitySessionScanner::new()));

            let err = engine
                .index(flock_sessiongraph::IndexRequest::default())
                .unwrap_err();
            assert_eq!(err.code(), "SESSIONGRAPH_INVALID_REQUEST");
            assert!(!forbidden.exists());
        }
    }

    #[test]
    fn read_raw_event_from_source_hydrates_transcript_full_and_handles_missing_seq() {
        let tmp = TempDir::new().unwrap();
        let logs = tmp.path().join(".system_generated").join("logs");
        fs::create_dir_all(&logs).unwrap();
        let transcript = logs.join("transcript.jsonl");
        let full_transcript = logs.join("transcript_full.jsonl");

        let compact = [
            r#"{"step_index":1,"source":"USER_EXPLICIT","type":"USER_INPUT","created_at":"2026-12-26T03:00:01Z","content":"run build"}"#,
            r#"{"step_index":3,"source":"MODEL","type":"GENERIC","created_at":"2026-12-26T03:00:03Z","name":"run_command","status":"FAILED","truncated_fields":["content"],"content":"truncated..."}"#,
        ];
        let full = [
            compact[0],
            r#"{"step_index":3,"source":"MODEL","type":"GENERIC","created_at":"2026-12-26T03:00:03Z","name":"run_command","status":"FAILED","content":"full untruncated compiler error output"}"#,
        ];
        fs::write(&transcript, format!("{}\n", compact.join("\n"))).unwrap();
        fs::write(&full_transcript, format!("{}\n", full.join("\n"))).unwrap();

        let ev1 = read_raw_event_from_source(&transcript, 1).unwrap().unwrap();
        assert_eq!(ev1["seq"], 1);
        assert_eq!(ev1["type"], "USER_INPUT");
        assert!(ev1["time"].as_i64().unwrap() > 0);
        assert_eq!(ev1["record"]["content"], "run build");

        let ev3 = read_raw_event_from_source(&transcript, 3).unwrap().unwrap();
        assert_eq!(ev3["seq"], 3);
        assert_eq!(ev3["type"], "GENERIC");
        assert_eq!(
            ev3["record"]["content"],
            "full untruncated compiler error output"
        );

        assert!(read_raw_event_from_source(&transcript, 99).unwrap().is_none());
        assert!(read_raw_event_from_source(&transcript, -1).unwrap().is_none());
        assert!(
            read_raw_event_from_source(&tmp.path().join("missing.jsonl"), 1)
                .unwrap()
                .is_none()
        );
    }
}
