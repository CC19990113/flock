//! [`ZCodeSessionScanner`] implementing [`flock_sessiongraph::SessionSourceScanner`].
//!
//! Reads sessions strictly read-only from `<zcode_home>/cli/db/db.sqlite` under
//! unified `source_id = "zcode"`. Uses `DiscoveredPayload::Preparsed(ParsedSession)`
//! with synthetic `source_path = "<db_path>#<session_id>"` so multi-session SQLite
//! updates increment cleanly and `extract_work_record` can load per-turn steps directly
//! by `req.session_id`.

use crate::layout::{
    ZCODE_SESSIONGRAPH_DISPLAY_NAME, ZCODE_SESSIONGRAPH_SOURCE_ID, ZCodeLayout, validate_session_id,
};
use crate::session_log::{
    extract_work_record_from_zcode_db, read_zcode_db_snapshot, read_zcode_session_data,
    to_parsed_session, zcode_db_has_session,
};
use flock_sessiongraph::{
    DiscoveredPayload, DiscoveredSession, ParseLimits, ParsedSession, SessionGraphConfig,
    SessionSourceScanner, WorkRecordRequest, WorkRecordResult,
};
use std::path::{Path, PathBuf};

/// SessionGraph scanner for ZCode (`source_id = "zcode"`).
#[derive(Debug, Default)]
pub struct ZCodeSessionScanner {
    /// Optional explicit layout (used in hermetic tests or custom `$ZCODE_HOME`).
    layout: Option<ZCodeLayout>,
}

impl ZCodeSessionScanner {
    /// Creates a scanner resolving `$ZCODE_HOME` / `~/.zcode` from environment variables.
    pub fn new() -> Self {
        Self::default()
    }

    /// Creates a scanner pinned to an explicit [`ZCodeLayout`].
    pub fn with_layout(layout: ZCodeLayout) -> Self {
        Self {
            layout: Some(layout),
        }
    }

    fn resolve_layout(&self) -> ZCodeLayout {
        self.layout.clone().unwrap_or_else(ZCodeLayout::from_env)
    }
}

impl SessionSourceScanner for ZCodeSessionScanner {
    fn source_id(&self) -> &'static str {
        ZCODE_SESSIONGRAPH_SOURCE_ID
    }

    fn display_name(&self) -> &'static str {
        ZCODE_SESSIONGRAPH_DISPLAY_NAME
    }

    fn root_path(&self, _config: &SessionGraphConfig) -> Option<PathBuf> {
        Some(self.resolve_layout().cli_db_path())
    }

    fn scan(&self, _config: &SessionGraphConfig) -> Vec<DiscoveredSession> {
        let layout = self.resolve_layout();
        scan_zcode_sessions_with_layout(&layout)
    }

    fn parse(
        &self,
        discovered: &DiscoveredSession,
        limits: &ParseLimits,
    ) -> Result<ParsedSession, String> {
        if let DiscoveredPayload::Preparsed(ref session) = discovered.payload {
            let layout = self.resolve_layout();
            if let Ok(parsed) = read_zcode_session_data(&layout.cli_db_path(), &discovered.id_fallback)
            {
                return Ok(to_parsed_session(&parsed, limits));
            }
            return Ok(session.clone());
        }

        let layout = self.resolve_layout();
        let parsed = read_zcode_session_data(&layout.cli_db_path(), &discovered.id_fallback)?;
        Ok(to_parsed_session(&parsed, limits))
    }

    fn locate_session_log(&self, _config: &SessionGraphConfig, session_id: &str) -> Option<PathBuf> {
        if !validate_session_id(session_id) {
            return None;
        }
        let layout = self.resolve_layout();
        locate_zcode_session_db(&layout, session_id)
    }

    fn extract_work_record(
        &self,
        source_path: &Path,
        req: &WorkRecordRequest,
    ) -> flock_sessiongraph::Result<Option<WorkRecordResult>> {
        extract_work_record_from_zcode_db(source_path, req)
    }
}

/// Scans `<zcode_home>/cli/db/db.sqlite` strictly read-only for SessionGraph indexing.
pub fn scan_zcode_sessions(zcode_home: &Path) -> Vec<DiscoveredSession> {
    let layout = ZCodeLayout::from_roots(
        zcode_home.parent().unwrap_or(zcode_home),
        zcode_home,
    );
    scan_zcode_sessions_with_layout(&layout)
}

/// Scans `<layout.zcode_home>/cli/db/db.sqlite` strictly read-only.
pub fn scan_zcode_sessions_with_layout(layout: &ZCodeLayout) -> Vec<DiscoveredSession> {
    let db_path = layout.cli_db_path();
    let snap = read_zcode_db_snapshot(&db_path);
    if snap.sessions.is_empty() {
        return Vec::new();
    }

    let parse_limits = ParseLimits {
        max_entry_chars: 16_384,
        tool_call_chars: 1_024,
    };
    let db_parent = db_path
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| layout.zcode_home.clone());

    let mut found = Vec::with_capacity(snap.sessions.len());
    for s in snap.sessions {
        if !validate_session_id(&s.id) {
            continue;
        }
        let parsed_session = match read_zcode_session_data(&db_path, &s.id) {
            Ok(data) => to_parsed_session(&data, &parse_limits),
            Err(_) => continue,
        };
        let mtime = parsed_session
            .last_at
            .max(s.time_updated)
            .max(snap.mtime_ms);
        let size = (parsed_session.entries.len() as i64 * 128).max(1);
        found.push(DiscoveredSession {
            source: ZCODE_SESSIONGRAPH_SOURCE_ID,
            source_path: format!("{}#{}", db_path.display(), s.id),
            session_dir: db_parent.clone(),
            file_path: db_path.clone(),
            workspace_fallback: parsed_session.cwd.clone(),
            id_fallback: s.id,
            mtime,
            size,
            payload: DiscoveredPayload::Preparsed(parsed_session),
        });
    }
    found
}

/// Locates `<zcode_home>/cli/db/db.sqlite` if it contains an active session matching `session_id`.
pub fn locate_zcode_session_db(layout: &ZCodeLayout, session_id: &str) -> Option<PathBuf> {
    if !validate_session_id(session_id) {
        return None;
    }
    let db_path = layout.cli_db_path();
    zcode_db_has_session(&db_path, session_id).then_some(db_path)
}
