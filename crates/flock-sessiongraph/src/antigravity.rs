//! Scan and parse Antigravity transcript logs:
//! `$GEMINI_HOME/antigravity/brain/<conversation_id>/.system_generated/logs/transcript.jsonl`.

use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::parse::{
    argument_text, extract_text_from_value, fallback_title_from_text, format_tool_result_text,
    number_field, parse_iso_millis, parse_record, push_entry, push_title_entry, string_field,
    strip_tag_blocks, ParseLimits, ParsedSession,
};
use crate::path_identity::{normalize_epoch_millis, PathIdentity};
use crate::scan::{
    file_set_fingerprint_with, mtime_millis, scan_entries, scan_mtime, source_file_metadata,
    source_metadata, DiscoveredPayload,
    DiscoveredSession, DiscoveredWorkspace, FileSetFingerprint, ScanIssue, ScanOutcome,
    SessionSourceScanner,
};
use crate::SessionGraphConfig;

// Reparse unchanged transcripts once. Older entries lack source truncation flags.
pub(crate) const INDEX_PREFIX: &str = "agy-clipped-v1:";

const INJECTED_USER_BLOCKS: [(&str, &str); 3] = [
    ("<ADDITIONAL_METADATA>", "</ADDITIONAL_METADATA>"),
    ("<USER_SETTINGS_CHANGE>", "</USER_SETTINGS_CHANGE>"),
    ("<EXTRAS>", "</EXTRAS>"),
];

/// Built-in scanner for Antigravity conversation transcripts.
#[derive(Debug, Default, Clone, Copy)]
pub struct AntigravityScanner;

impl SessionSourceScanner for AntigravityScanner {
    fn source_id(&self) -> &'static str {
        "antigravity"
    }

    fn display_name(&self) -> &'static str {
        "Antigravity IDE"
    }

    fn root_path(&self, config: &SessionGraphConfig) -> Option<PathBuf> {
        config.antigravity_root.clone()
    }

    fn scan(&self, config: &SessionGraphConfig) -> Vec<DiscoveredSession> {
        self.scan_with_health(config).items
    }

    fn scan_with_health(&self, config: &SessionGraphConfig) -> ScanOutcome<DiscoveredSession> {
        config
            .antigravity_root
            .as_deref()
            .map(scan_antigravity_sessions_with_health)
            .unwrap_or_else(ScanOutcome::unconfigured)
    }

    fn scan_workspaces(&self, config: &SessionGraphConfig) -> Vec<DiscoveredWorkspace> {
        let Some(root) = config.antigravity_root.as_deref() else {
            return Vec::new();
        };
        let Some(gemini_home) = root.parent().and_then(Path::parent) else {
            return Vec::new();
        };
        scan_antigravity_registered_workspaces(&gemini_home.join("config").join("projects"))
    }

    fn parse(
        &self,
        discovered: &DiscoveredSession,
        limits: &ParseLimits,
    ) -> Result<ParsedSession, String> {
        let bytes = transcript_metadata(&discovered.file_path)
            .and_then(|_| fs::read(&discovered.file_path))
            .map_err(|error| format!("read {}: {error}", discovered.file_path.display()))?;
        let brain_dir = discovered.session_dir.as_path();
        Ok(parse_antigravity_bytes(
            &bytes,
            &discovered.id_fallback,
            Some(brain_dir),
            limits,
        ))
    }

    fn read_raw_event(
        &self,
        source_path: &Path,
        seq: i64,
    ) -> crate::Result<Option<Value>> {
        read_antigravity_raw_event(source_path, seq)
    }
}

/// Split before decoding so a torn UTF-8 sequence affects at most one line.
/// Keep original line indices even when skipping invalid JSON and empty lines.
fn transcript_records(bytes: &[u8]) -> impl Iterator<Item = (usize, Value)> + '_ {
    bytes
        .split(|&byte| byte == b'\n')
        .enumerate()
        .filter_map(|(idx, raw)| {
            let line = String::from_utf8_lossy(raw);
            parse_record(line.trim()).map(|record| (idx, record))
        })
}

fn record_time(record: &Value) -> Option<i64> {
    // ISO parsing already returns milliseconds, including dates close to 1970.
    string_field(record, "created_at")
        .and_then(parse_iso_millis)
        .or_else(|| number_field(record, "time").map(normalize_epoch_millis))
}

/// Read a single raw event from an Antigravity `transcript.jsonl` by `seq` (`step_index` or
/// 1-based line ordinal fallback), hydrating `truncated_fields` from sibling
/// `transcript_full.jsonl` when present.
pub fn read_antigravity_raw_event(source_path: &Path, seq: i64) -> crate::Result<Option<Value>> {
    if transcript_metadata(source_path).is_err() {
        return Ok(None);
    }
    let bytes = fs::read(source_path).map_err(|error| {
        crate::SessionGraphError::Io(format!("read {}: {error}", source_path.display()))
    })?;
    let mut matched: Option<(i64, i64, String, Value)> = None;
    for (idx, record) in transcript_records(&bytes) {
        let event_seq = number_field(&record, "step_index")
            .or_else(|| number_field(&record, "seq"))
            .unwrap_or((idx + 1) as i64);
        if event_seq != seq {
            continue;
        }
        let time = record_time(&record).unwrap_or(0);
        let event_type = string_field(&record, "type").unwrap_or("event").to_owned();
        matched = Some((event_seq, time, event_type, record));
        break;
    }

    let Some((event_seq, mut time, mut event_type, mut record)) = matched else {
        return Ok(None);
    };

    if has_truncated_fields(&record)
        && let Some(full_record) = find_antigravity_full_record(source_path, event_seq)
    {
        if let Some(full_time) = record_time(&full_record) {
            time = full_time;
        }
        if let Some(full_type) = string_field(&full_record, "type") {
            event_type = full_type.to_owned();
        }
        record = full_record;
    }

    let mut map = serde_json::Map::new();
    map.insert("seq".to_owned(), serde_json::json!(event_seq));
    map.insert("time".to_owned(), serde_json::json!(time));
    map.insert("type".to_owned(), serde_json::json!(event_type));
    if let Some(data) = record.get("data") {
        map.insert("data".to_owned(), data.clone());
    } else {
        map.insert("record".to_owned(), record);
    }
    Ok(Some(Value::Object(map)))
}

/// Returns `true` if the parsed JSON transcript record indicates truncated fields.
pub fn has_truncated_fields(record: &Value) -> bool {
    match record.get("truncated_fields") {
        Some(Value::Array(arr)) => !arr.is_empty(),
        Some(Value::Object(map)) => !map.is_empty(),
        Some(Value::Bool(b)) => *b,
        Some(Value::String(s)) => !s.trim().is_empty(),
        _ => false,
    }
}

fn find_antigravity_full_record(source_path: &Path, seq: i64) -> Option<Value> {
    let full_path = source_path.parent()?.join("transcript_full.jsonl");
    if transcript_metadata(&full_path).is_err() {
        return None;
    }
    let bytes = fs::read(&full_path).ok()?;
    for (idx, record) in transcript_records(&bytes) {
        let event_seq = number_field(&record, "step_index")
            .or_else(|| number_field(&record, "seq"))
            .unwrap_or((idx + 1) as i64);
        if event_seq == seq {
            return Some(record);
        }
    }
    None
}

/// Discover registered workspaces from `<gemini_home>/config/projects/*.json` strictly read-only.
pub fn scan_antigravity_registered_workspaces(projects_dir: &Path) -> Vec<DiscoveredWorkspace> {
    let entries = match source_metadata(projects_dir, 1).and_then(|_| fs::read_dir(projects_dir)) {
        Ok(entries) => entries,
        Err(_) => return Vec::new(),
    };
    let mut out = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("json") {
            continue;
        }
        let Ok(meta) = source_file_metadata(&path, 2) else {
            continue;
        };
        let mtime = mtime_millis(&meta);
        let Ok(raw) = fs::read_to_string(&path) else {
            continue;
        };
        let Ok(val) = serde_json::from_str::<Value>(&raw) else {
            continue;
        };
        let name = val
            .get("name")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let mut paths = Vec::new();
        if let Some(res) = val.get("projectResources") {
            collect_uri_paths(res, &mut paths);
        }
        for key in ["workspaceUri", "workspacePath", "rootPath", "path", "cwd"] {
            if let Some(s) = val.get(key).and_then(Value::as_str)
                && let Some(decoded) = workspace_identity(s)
            {
                paths.push(decoded);
            }
        }
        for path in paths {
            if is_scratch_workspace(path.as_str()) || !seen.insert(path.canonical_key().to_owned())
            {
                continue;
            }
            out.push(DiscoveredWorkspace {
                source: "antigravity",
                workspace: path.to_string(),
                name: name.clone(),
                updated_at: mtime,
            });
        }
    }
    out.sort_by(|a, b| a.workspace.cmp(&b.workspace));
    out
}

fn is_scratch_workspace(path: &str) -> bool {
    let lower = path.trim().replace('\\', "/").trim_end_matches('/').to_ascii_lowercase();
    (lower.contains("/.gemini/antigravity/brain/")
        || lower.contains("/.gemini/antigravity-cli/brain/")
        || lower.contains("/.gemini/antigravity-ide/brain/"))
        && lower.ends_with("/scratch")
}

fn collect_uri_paths(val: &Value, out: &mut Vec<PathIdentity>) {
    match val {
        Value::Array(arr) => {
            for item in arr {
                collect_uri_paths(item, out);
            }
        }
        Value::Object(map) => {
            for (k, v) in map {
                let lower = k.to_ascii_lowercase();
                if matches!(
                    lower.as_str(),
                    "uri" | "folderuri" | "folder_uri" | "path" | "rootpath" | "workspaceuri" | "cwd"
                ) && let Some(s) = v.as_str()
                    && let Some(decoded) = workspace_identity(s)
                {
                    out.push(decoded);
                } else if v.is_array() || v.is_object() {
                    collect_uri_paths(v, out);
                }
            }
        }
        _ => {}
    }
}

fn workspace_identity(raw: &str) -> Option<PathIdentity> {
    PathIdentity::parse(raw.trim()).filter(PathIdentity::is_absolute)
}

/// Check the same application directory and brain root as discovery, including
/// custom layouts, then the conversation, generated logs and regular file.
pub fn transcript_metadata(path: &Path) -> std::io::Result<fs::Metadata> {
    source_file_metadata(path, 5)
}

fn transcript_path(brain_dir: &Path) -> PathBuf {
    brain_dir
        .join(".system_generated")
        .join("logs")
        .join("transcript.jsonl")
}

/// Fingerprint one conversation directory, including its optional full transcript.
pub fn antigravity_session_fingerprint(brain_dir: &Path) -> std::io::Result<FileSetFingerprint> {
    antigravity_transcript_fingerprint(&transcript_path(brain_dir))
}

/// Fingerprint the primary transcript and its sibling when present. An unreadable
/// full transcript causes fingerprinting to fail.
pub fn antigravity_transcript_fingerprint(
    transcript: &Path,
) -> std::io::Result<FileSetFingerprint> {
    let full = transcript.with_file_name("transcript_full.jsonl");
    let validate = |p: &Path| transcript_metadata(p).map(|_| ());
    match transcript_metadata(&full) {
        Ok(_) => file_set_fingerprint_with([transcript, full.as_path()], validate),
        Err(e) if e.kind() == ErrorKind::NotFound => {
            file_set_fingerprint_with([transcript], validate)
        }
        Err(e) => Err(e),
    }
}

/// Discover `<brain_root>/<conversation_id>/.system_generated/logs/transcript.jsonl`.
pub fn scan_antigravity_sessions(brain_root: &Path) -> Vec<DiscoveredSession> {
    scan_antigravity_sessions_with_health(brain_root).items
}

pub fn scan_antigravity_sessions_with_health(brain_root: &Path) -> ScanOutcome<DiscoveredSession> {
    let mut found = Vec::new();
    let mut issues = Vec::new();
    if let Err(error) = source_metadata(brain_root, 1) {
        issues.push(ScanIssue::io(brain_root, error));
        return ScanOutcome::from_parts(found, issues, Some(brain_root.to_owned()));
    }
    for entry in scan_entries(brain_root, fs::FileType::is_dir, &mut issues) {
        let brain_dir = entry.path();
        let conversation_id = entry.file_name().to_string_lossy().into_owned();
        let transcript = transcript_path(&brain_dir);
        let metadata = match transcript_metadata(&transcript) {
            Ok(meta) => meta,
            // Conversation directories can exist before the first transcript write.
            Err(error) if error.kind() == ErrorKind::NotFound => continue,
            Err(error) => {
                issues.push(ScanIssue::metadata(&transcript, error));
                continue;
            }
        };
        found.push(DiscoveredSession {
            source: "antigravity",
            source_path: transcript.to_string_lossy().into_owned(),
            session_dir: brain_dir,
            file_path: transcript.clone(),
            workspace_fallback: "antigravity".to_owned(),
            id_fallback: conversation_id,
            mtime: scan_mtime(&transcript, &metadata, &mut issues),
            size: metadata.len() as i64,
            payload: DiscoveredPayload::File(transcript),
        });
    }
    found.sort_by(|a, b| a.id_fallback.cmp(&b.id_fallback));
    ScanOutcome::from_parts(found, issues, Some(brain_root.to_owned()))
}

/// Parse an Antigravity `transcript.jsonl` document into a normalized session.
pub fn parse_antigravity_lines(
    text: &str,
    conversation_id: &str,
    brain_dir: Option<&Path>,
    limits: &ParseLimits,
) -> ParsedSession {
    parse_antigravity_bytes(text.as_bytes(), conversation_id, brain_dir, limits)
}

/// Parse transcript bytes without requiring the entire file to be valid UTF-8.
pub fn parse_antigravity_bytes(
    bytes: &[u8],
    conversation_id: &str,
    brain_dir: Option<&Path>,
    limits: &ParseLimits,
) -> ParsedSession {
    let mut entries = Vec::new();
    let mut first_at: Option<i64> = None;
    let mut last_at: Option<i64> = None;
    let mut turns = 0i64;
    let mut explicit_cwd: Option<String> = None;
    let mut explicit_title: Option<String> = None;
    let mut first_user_text: Option<String> = None;
    let mut inferred_paths: Vec<String> = Vec::new();

    for (line_idx, record) in transcript_records(bytes) {
        if explicit_cwd.is_none()
            && let Some(cwd) = string_field(&record, "cwd")
                .or_else(|| string_field(&record, "workspace"))
                .filter(|s| !s.trim().is_empty())
        {
            explicit_cwd = PathIdentity::parse(cwd.trim()).map(|path| path.to_string());
        }
        if explicit_title.is_none()
            && let Some(t) = string_field(&record, "title").filter(|s| !s.trim().is_empty())
        {
            explicit_title = Some(t.trim().to_owned());
        }

        let seq = number_field(&record, "step_index").unwrap_or(line_idx as i64);
        let time = record_time(&record);
        if let Some(ts) = time {
            first_at = Some(first_at.map_or(ts, |first| first.min(ts)));
            last_at = Some(last_at.map_or(ts, |last| last.max(ts)));
        }
        let event_time = time.or(last_at).unwrap_or(0);

        let kind = string_field(&record, "type").unwrap_or("");
        let source = string_field(&record, "source").unwrap_or("");

        let start = entries.len();
        match kind {
            "USER_INPUT" if source == "USER_EXPLICIT" || record.get("source").is_none() => {
                if let Some(content) = string_field(&record, "content") {
                    let clean = clean_user_input(content);
                    if !clean.is_empty() {
                        turns += 1;
                        if first_user_text.is_none() {
                            first_user_text = Some(clean.clone());
                        }
                        push_entry(
                            &mut entries,
                            "user",
                            clean,
                            seq,
                            event_time,
                            Some(turns),
                            limits.max_entry_chars,
                        );
                    }
                }
            }
            "PLANNER_RESPONSE" => {
                if let Some(content) =
                    string_field(&record, "content").filter(|s| !s.trim().is_empty())
                {
                    push_entry(
                        &mut entries,
                        "assistant",
                        content.to_owned(),
                        seq,
                        event_time,
                        Some(turns),
                        limits.max_entry_chars,
                    );
                }
                if let Some(calls) = record.get("tool_calls").and_then(Value::as_array) {
                    for call in calls {
                        let name = string_field(call, "name").unwrap_or_default();
                        let args_val = call.get("args").or_else(|| call.get("arguments"));
                        if explicit_cwd.is_none() {
                            collect_candidate_paths(args_val, &mut inferred_paths);
                        }
                        let args = argument_text(args_val);
                        let tool_text = if args.is_empty() {
                            name.to_owned()
                        } else {
                            format!("{name} {args}")
                        };
                        if !tool_text.trim().is_empty() {
                            push_entry(
                                &mut entries,
                                "tool",
                                tool_text,
                                seq,
                                event_time,
                                Some(turns),
                                limits.tool_call_chars,
                            );
                        }
                    }
                }
            }
            _ if source == "USER_EXPLICIT" => {
                if let Some(content) = string_field(&record, "content") {
                    let clean = clean_user_input(content);
                    if !clean.is_empty() {
                        turns += 1;
                        if first_user_text.is_none() {
                            first_user_text = Some(clean.clone());
                        }
                        push_entry(
                            &mut entries,
                            "user",
                            clean,
                            seq,
                            event_time,
                            Some(turns),
                            limits.max_entry_chars,
                        );
                    }
                }
            }
            _ if source != "SYSTEM"
                && (matches!(kind, "GENERIC" | "TOOL_RESULT" | "tool_response")
                    || result_status(kind).is_some()) =>
            {
                let output = record
                    .get("output")
                    .or_else(|| record.get("content"))
                    .or_else(|| record.get("result"))
                    .or_else(|| record.get("error"))
                    .or_else(|| record.get("message"))
                    .or_else(|| record.get("error_message"))
                    .map(extract_text_from_value)
                    .unwrap_or_default();
                let tool_name =
                    string_field(&record, "name").or_else(|| string_field(&record, "tool_name"));
                let explicit = string_field(&record, "status")
                    .map(str::trim)
                    .filter(|s| !s.is_empty());
                let status = explicit
                    .map(|s| result_status(s).unwrap_or(s))
                    .or_else(|| result_status(kind));
                // A specific failure or cancellation takes priority over a generic error flag.
                let is_error = record
                    .get("is_error")
                    .and_then(Value::as_bool)
                    .filter(|_| !matches!(status, Some("failed" | "cancelled")));
                let text = format_tool_result_text(tool_name, status, is_error, &output);
                if !text.is_empty() {
                    push_entry(
                        &mut entries,
                        "tool_result",
                        text,
                        seq,
                        event_time,
                        Some(turns),
                        limits.tool_call_chars,
                    );
                }
            }
            _ => {}
        }
        // The built-in indexer reads compact records. Raw-event hydration
        // elsewhere cannot make these stored prefixes complete.
        if has_truncated_fields(&record) {
            for entry in &mut entries[start..] {
                entry.clipped = true;
            }
        }
    }

    let created_at = first_at.unwrap_or(0);
    let last_at = last_at.unwrap_or(created_at);

    let cwd = explicit_cwd
        .or_else(|| infer_workspace_from_paths(&inferred_paths))
        .unwrap_or_else(|| "antigravity".to_owned());

    let title = explicit_title
        .or_else(|| brain_dir.and_then(read_brain_title))
        .or_else(|| first_user_text.as_deref().and_then(fallback_title_from_text));

    push_title_entry(&mut entries, &title, 0, last_at, limits.max_entry_chars);

    ParsedSession {
        id: conversation_id.to_owned(),
        cwd,
        created_at,
        last_at,
        title,
        parent_session: None,
        origin: Some("antigravity".to_owned()),
        agent_preset: None,
        turns,
        entries,
    }
}

fn result_status(status: &str) -> Option<&'static str> {
    if status.eq_ignore_ascii_case("ERROR_MESSAGE") || status.eq_ignore_ascii_case("ERROR") {
        Some("error")
    } else if status.eq_ignore_ascii_case("FAILED") {
        Some("failed")
    } else if status.eq_ignore_ascii_case("CANCELLED") || status.eq_ignore_ascii_case("CANCELED") {
        Some("cancelled")
    } else {
        None
    }
}

fn clean_user_input(raw: &str) -> String {
    let stripped = strip_tag_blocks(raw, &INJECTED_USER_BLOCKS);
    let trimmed = stripped.trim();
    if let Some(rest) = trimmed.strip_prefix("<USER_REQUEST>") {
        if let Some(inner) = rest.strip_suffix("</USER_REQUEST>") {
            return inner.trim().to_owned();
        }
        if let Some(pos) = rest.find("</USER_REQUEST>") {
            return rest[..pos].trim().to_owned();
        }
        return rest.trim().to_owned();
    }
    trimmed.to_owned()
}

fn read_brain_title(brain_dir: &Path) -> Option<String> {
    for candidate in ["task.md", "implementation_plan.md"] {
        let path = brain_dir.join(candidate);
        let Ok(content) = source_file_metadata(&path, 3).and_then(|_| fs::read_to_string(path))
        else {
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

fn is_abs_fs_path(s: &str) -> bool {
    if s.starts_with('/') {
        return true;
    }
    let bytes = s.as_bytes();
    bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && (bytes[2] == b'\\' || bytes[2] == b'/')
}

fn contains_gemini_dir(s: &str) -> bool {
    let lower = s.to_ascii_lowercase();
    lower.contains("/.gemini/") || lower.contains("\\.gemini\\")
}

fn collect_candidate_paths(args: Option<&Value>, out: &mut Vec<String>) {
    let Some(obj) = args.and_then(Value::as_object) else {
        return;
    };
    for key in ["Path", "Directory", "SearchDirectory", "Cwd", "TargetFile", "cwd", "path"] {
        if let Some(raw) = obj.get(key).and_then(Value::as_str) {
            let unquoted = raw.trim().trim_matches('"').trim();
            if is_abs_fs_path(unquoted) && !contains_gemini_dir(unquoted) {
                out.push(unquoted.to_owned());
            }
        }
    }
}

/// Walk from the filesystem root down so a workspace hint never requires
/// looking up a child of a linked directory. Prefer the closest repository.
pub fn infer_workspace_from_paths(paths: &[String]) -> Option<String> {
    for raw in paths {
        let path = Path::new(raw);
        if !path.is_absolute() || !crate::scan::is_local_workspace_hint(raw) {
            continue;
        }
        let mut repo = None;
        let mut dir = PathBuf::new();
        for component in path.components() {
            dir.push(component);
            if !matches!(component, std::path::Component::Normal(_)) {
                continue;
            }
            if !source_metadata(&dir, 0).is_ok_and(|meta| meta.is_dir()) {
                break;
            }
            if source_metadata(&dir.join(".git"), 0).is_ok() {
                repo = Some(dir.to_string_lossy().into_owned());
            }
        }
        if repo.is_some() {
            return repo;
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    const LIMITS: ParseLimits = ParseLimits {
        max_entry_chars: 4_000,
        tool_call_chars: 2_000,
    };

    #[test]
    fn reports_partial_metadata_failure_without_losing_other_sessions() {
        let temp = tempfile::tempdir().unwrap();
        let good = transcript_path(&temp.path().join("good"));
        let invalid = transcript_path(&temp.path().join("invalid"));
        fs::create_dir_all(good.parent().unwrap()).unwrap();
        fs::write(&good, b"{}").unwrap();
        fs::create_dir_all(&invalid).unwrap();
        let outcome = scan_antigravity_sessions_with_health(temp.path());
        assert_eq!(outcome.health, crate::scan::ScanHealth::Partial);
        assert_eq!(outcome.items.len(), 1);
        assert_eq!(outcome.items[0].file_path, good);
        assert_eq!(outcome.issues[0].path, invalid);
        assert_eq!(
            outcome.issues[0].health,
            crate::scan::ScanHealth::MetadataFailed
        );
    }

    #[test]
    fn scanner_and_raw_events_tolerate_invalid_utf8_crlf_and_no_final_newline() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path().join("conversation");
        let path = transcript_path(&dir);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let mut log =
            r#"{"type":"USER_INPUT","step_index":1,"time":1700000000,"content":"开始🌱"}"#
                .as_bytes()
                .to_vec();
        log.extend_from_slice(
            b"\r\n{\"type\":\"PLANNER_RESPONSE\",\"step_index\":2,\"content\":\"a\xffb\"}\r\n",
        );
        log.extend_from_slice(b"\xff\r\n");
        log.extend_from_slice(r#"{"type":"PLANNER_RESPONSE","step_index":4,"content":"完成🚀","truncated_fields":["content"]}"#.as_bytes());
        fs::write(&path, log).unwrap();
        let sessions = scan_antigravity_sessions(temp.path());
        let parsed = AntigravityScanner.parse(&sessions[0], &LIMITS).unwrap();
        assert_eq!(parsed.entries[0].text, "开始🌱");
        assert_eq!(parsed.entries[1].text, "a\u{fffd}b");
        assert_eq!(parsed.entries[2].text, "完成🚀");
        let first = read_antigravity_raw_event(&path, 1).unwrap().unwrap();
        assert_eq!(first["time"], 1_700_000_000_000i64);
        assert_eq!(first["record"]["content"], "开始🌱");

        let mut full = b"invalid\xff\r\n".to_vec();
        full.extend_from_slice(r#"{"type":"PLANNER_RESPONSE","step_index":4,"time":1700000000123456789,"content":"完整🚀"}"#.as_bytes());
        fs::write(path.with_file_name("transcript_full.jsonl"), full).unwrap();
        let last = read_antigravity_raw_event(&path, 4).unwrap().unwrap();
        assert_eq!(last["time"], 1_700_000_000_123i64);
        assert_eq!(last["record"]["content"], "完整🚀");
    }

    #[test]
    fn normalizes_seconds_through_nanos_and_preserves_iso_milliseconds() {
        let log = [
            r#"{"type":"USER_INPUT","time":1700000000,"content":"a"}"#,
            r#"{"type":"PLANNER_RESPONSE","time":1700000000123,"content":"b"}"#,
            r#"{"type":"PLANNER_RESPONSE","time":1700000000234567,"content":"c"}"#,
            r#"{"type":"PLANNER_RESPONSE","time":1700000000345678901,"content":"d"}"#,
            r#"{"type":"PLANNER_RESPONSE","time":1700000001,"created_at":"1970-01-01T00:00:00.123Z","content":"e"}"#,
        ].join("\n");
        let parsed = parse_antigravity_lines(&log, "timeline", None, &LIMITS);
        let times: Vec<_> = parsed
            .entries
            .iter()
            .take(5)
            .map(|entry| entry.time)
            .collect();
        assert_eq!(
            times,
            [
                1_700_000_000_000,
                1_700_000_000_123,
                1_700_000_000_234,
                1_700_000_000_345,
                123
            ]
        );
        assert_eq!(parsed.created_at, 123);
        assert_eq!(parsed.last_at, 1_700_000_000_345);
        let early = parse_antigravity_lines(
            r#"{"type":"USER_INPUT","time":-10,"content":"early"}"#,
            "early",
            None,
            &LIMITS,
        );
        assert_eq!((early.created_at, early.last_at), (-10_000, -10_000));
    }

    #[test]
    fn full_transcript_membership_and_edits_change_session_fingerprint() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path();
        let path = transcript_path(dir);
        let full = path.with_file_name("transcript_full.jsonl");
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        assert!(antigravity_session_fingerprint(dir).is_err());
        fs::write(&path, b"log").unwrap();
        let single = antigravity_session_fingerprint(dir).unwrap();
        assert_eq!(single.files.len(), 1);
        fs::write(&full, b"one").unwrap();
        let both = antigravity_transcript_fingerprint(&path).unwrap();
        assert_eq!(both.files.len(), 2);
        assert_ne!(single.digest, both.digest);
        fs::write(&full, b"two").unwrap();
        assert_ne!(
            both.digest,
            antigravity_session_fingerprint(dir).unwrap().digest
        );
        fs::remove_file(&full).unwrap();
        assert_eq!(single, antigravity_session_fingerprint(dir).unwrap());
    }

    #[test]
    fn explicit_status_distinguishes_failure_and_cancellation_from_error() {
        let log = [
            r#"{"type":"error_message","content":"one"}"#,
            r#"{"type":"ERROR_MESSAGE","status":"FAILED","error":"two","is_error":true}"#,
            r#"{"type":"TOOL_RESULT","status":"FaILeD","output":"three"}"#,
            r#"{"type":"GENERIC","status":"CANCELLED","output":"four"}"#,
            r#"{"type":"ERROR_MESSAGE","status":"cAnCeLeD","output":"five","is_error":true}"#,
            r#"{"type":"TOOL_RESULT","status":" CANCELED ","name":"run","output":"six"}"#,
        ]
        .join("\n");
        let parsed = parse_antigravity_lines(&log, "status", None, &LIMITS);
        assert_eq!(
            parsed
                .entries
                .iter()
                .map(|e| e.text.as_str())
                .collect::<Vec<_>>(),
            [
                "[error] one",
                "[failed] two",
                "[failed] three",
                "[cancelled] four",
                "[cancelled] five",
                "[run cancelled] six",
            ]
        );
    }

    #[test]
    fn workspace_uris_are_normalized_deduplicated_and_checked_for_scratch() {
        let temp = tempfile::tempdir().unwrap();
        fs::write(
            temp.path().join("project.json"),
            serde_json::json!({
                "projectResources": [
                    {"folderUri":"file:///c:/Work%20Space/%E4%B8%AD%E6%96%87"},
                    {"folderUri":"file://Host/share/project"},
                    {"folderUri":"file:///%ff"},
                    {"folderUri":"file:///users/me/.gemini/antigravity/brain/conv/scratch/"},
                ],
                "cwd":r"C:\WORK SPACE\中文\",
            })
            .to_string(),
        )
        .unwrap();
        let workspaces = scan_antigravity_registered_workspaces(temp.path());
        assert_eq!(workspaces.len(), 2);
        assert_eq!(workspaces[0].workspace, "//Host/share/project");
        assert_eq!(workspaces[1].workspace, "C:/Work Space/中文");
        let parsed = parse_antigravity_lines(
            r#"{"type":"USER_INPUT","cwd":"file://localhost/C:/path/a/../b","content":"ok"}"#,
            "workspace",
            None,
            &LIMITS,
        );
        assert_eq!(parsed.cwd, "C:/path/b");
    }

    #[test]
    fn user_input_excludes_synthetic_sources_but_keeps_legacy_records() {
        let log = [
            r#"{"type":"USER_INPUT","source":"SYSTEM","content":"injected"}"#,
            r#"{"type":"USER_INPUT","source":"MODEL","content":"generated"}"#,
            r#"{"type":"USER_INPUT","source":"USER_IMPLICIT","content":"inferred"}"#,
            r#"{"type":"USER_INPUT","source":"USER","content":"unspecified"}"#,
            r#"{"type":"USER_INPUT","content":"legacy"}"#,
        ]
        .join("\n");
        let parsed = parse_antigravity_lines(&log, "source", None, &LIMITS);
        assert_eq!(parsed.turns, 1);
        assert_eq!(
            parsed
                .entries
                .iter()
                .find(|e| e.kind == "user")
                .unwrap()
                .text,
            "legacy"
        );
    }

    #[test]
    fn extracts_user_assistant_tools_and_title() {
        let log = [
            r#"{"step_index":0,"source":"SYSTEM","type":"SYSTEM_MESSAGE","created_at":"2026-12-03T08:00:00Z","content":"ignored system"}"#,
            r#"{"step_index":1,"source":"USER_EXPLICIT","type":"USER_INPUT","created_at":"2026-12-03T08:00:01Z","cwd":"/Users/dev/flock","content":"<USER_REQUEST>\n实现会话检索\n</USER_REQUEST>\n<ADDITIONAL_METADATA>\nnow\n</ADDITIONAL_METADATA>"}"#,
            r#"{"step_index":2,"source":"MODEL","type":"PLANNER_RESPONSE","created_at":"2026-12-03T08:00:02Z","thinking":"hidden","content":"好的，我来检查代码。","tool_calls":[{"name":"read_file","args":{"Path":"\"/Users/dev/flock/Cargo.toml\""}}]}"#,
        ]
        .join("\n");

        let parsed = parse_antigravity_lines(&log, "conv-123", None, &LIMITS);
        assert_eq!(parsed.id, "conv-123");
        assert_eq!(parsed.cwd, "/Users/dev/flock");
        assert_eq!(parsed.title.as_deref(), Some("实现会话检索"));
        assert_eq!(parsed.turns, 1);
        let kinds: Vec<(&str, &str)> = parsed
            .entries
            .iter()
            .map(|e| (e.kind, e.text.as_str()))
            .collect();
        assert_eq!(
            kinds,
            vec![
                ("user", "实现会话检索"),
                ("assistant", "好的，我来检查代码。"),
                ("tool", r#"read_file {"Path":"\"/Users/dev/flock/Cargo.toml\""}"#),
                ("title", "实现会话检索"),
            ]
        );
    }

    #[test]
    fn collects_windows_drive_paths_and_skips_gemini_dir() {
        let mut out = Vec::new();
        let args = serde_json::json!({
            "Path": r"C:\Users\dev\.gemini\antigravity\brain\abc\task.md",
            "TargetFile": r"C:\Users\dev\flock\Cargo.toml",
            "cwd": r"D:/work/repo",
        });
        collect_candidate_paths(Some(&args), &mut out);
        assert_eq!(out, vec![r"C:\Users\dev\flock\Cargo.toml".to_owned(), r"D:/work/repo".to_owned()]);
    }

    #[test]
    fn captures_generic_tool_result_and_error_message() {
        let log = [
            r#"{"step_index":1,"source":"USER_EXPLICIT","type":"USER_INPUT","created_at":"2026-12-03T08:00:01Z","content":"run tests"}"#,
            r#"{"step_index":2,"source":"MODEL","type":"GENERIC","status":"DONE","created_at":"2026-12-03T08:00:02Z","name":"run_command","content":"42 passed"}"#,
            r#"{"step_index":3,"source":"MODEL","type":"TOOL_RESULT","created_at":"2026-12-03T08:00:03Z","tool_name":"read_file","is_error":true,"output":"not found"}"#,
            r#"{"step_index":4,"source":"MODEL","type":"ERROR_MESSAGE","created_at":"2026-12-03T08:00:04Z","error":"rate limited"}"#,
        ]
        .join("\n");

        let parsed = parse_antigravity_lines(&log, "conv-tr", None, &LIMITS);
        let kinds: Vec<(&str, &str)> = parsed
            .entries
            .iter()
            .map(|e| (e.kind, e.text.as_str()))
            .collect();
        assert_eq!(
            kinds,
            vec![
                ("user", "run tests"),
                ("tool_result", "[run_command] 42 passed"),
                ("tool_result", "[read_file error] not found"),
                ("tool_result", "[error] rate limited"),
                ("title", "run tests"),
            ]
        );
    }
}
