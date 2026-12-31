//! A bounded Markdown memory vault rooted at `<flock_home>/memory`.
//!
//! The module deliberately has no YAML dependency.  Frontmatter uses a small,
//! deterministic YAML subset whose scalar and list values are JSON quoted.

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::redact;

/// Stable for a lexical absolute path. Never collapse unrelated repositories
/// sharing a basename. Explicit named partitions remain supported for aliases.
pub fn project_id(path: &str) -> Option<String> {
    if path.chars().any(char::is_control) {
        return None;
    }
    let path = crate::path_identity::PathIdentity::parse(path)?;
    path.is_absolute().then(|| {
        format!(
            "project-{}",
            &sha256_hex(path.canonical_key().as_bytes())[..32]
        )
    })
}

pub const PUBLISH_JOURNAL: &str = ".flock-undo-v1.json";
pub const INDEX_MAX_LINES: usize = 200;
pub const INDEX_MAX_BYTES: usize = 25_000;
pub const HEADER_SCAN_LINES: usize = 30;
pub const HEADER_SCAN_FILES: usize = 200;
// A single unterminated line must not make a header scan read an entire note.
const HEADER_MAX_BYTES: usize = 1024 * 1024;
pub const MAX_COMPONENT_BYTES: usize = 240;
const DAY_MS: u64 = 86_400_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MemoryScope {
    Global,
    Workspace,
    Agent,
    Shared,
}

impl MemoryScope {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Global => "global",
            Self::Workspace => "workspace",
            Self::Agent => "agent",
            Self::Shared => "shared",
        }
    }

    fn directory(self) -> &'static str {
        match self {
            Self::Global => "global",
            Self::Workspace => "workspaces",
            Self::Agent => "agents",
            Self::Shared => "shared",
        }
    }

    fn needs_key(self) -> bool {
        matches!(self, Self::Workspace | Self::Agent)
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "global" => Some(Self::Global),
            "workspace" => Some(Self::Workspace),
            "agent" => Some(Self::Agent),
            "shared" => Some(Self::Shared),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MemoryType {
    User,
    Feedback,
    Project,
    Reference,
}

impl MemoryType {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::User => "user",
            Self::Feedback => "feedback",
            Self::Project => "project",
            Self::Reference => "reference",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "user" => Some(Self::User),
            "feedback" => Some(Self::Feedback),
            "project" => Some(Self::Project),
            "reference" => Some(Self::Reference),
            _ => None,
        }
    }
}

/// Stable secondary pass for a constrained startup context. A transport
/// decides whether the entire note fits, including its own framing costs.
pub fn adaptive_context_rank(
    scope: &str,
    kind: &str,
    stale: bool,
    fits: impl FnOnce() -> bool,
) -> u8 {
    if scope == "workspace" && matches!(kind, "project" | "feedback") && !stale {
        u8::from(!fits())
    } else {
        2
    }
}

/// The Memory sidecar must account for the same escaping, IDs and framing
/// as the Hub before discarding any notes at the MCP count limit.
pub struct McpContextNote<'a> {
    pub id: &'a str,
    pub scope: &'a str,
    pub kind: &'a str,
    pub title: &'a str,
    pub content: &'a str,
}

impl McpContextNote<'_> {
    pub fn append_to(&self, context: &mut String, budget: usize) {
        context.push_str(&format!("[{}/{}] ", self.scope, self.kind));
        if !self.title.is_empty() {
            context.extend(self.title.chars().take(budget));
            context.push_str(": ");
        }
        context.extend(self.content.chars().take(budget.saturating_add(1)));
    }

    pub fn fits(&self, budget: usize, more: bool) -> bool {
        if self.content.len() > budget || self.title.len() > budget {
            return false;
        }
        let mut context = String::new();
        self.append_to(&mut context, budget);
        let mut value = serde_json::json!({
            "context": context, "noteIds": [self.id], "tokens": 0, "truncated": more
        });
        measure_mcp_context(&mut value).is_ok_and(|size| size <= budget)
    }
}

/// Count the digits of the byte count itself in the pretty-printed envelope.
pub fn measure_mcp_context(value: &mut serde_json::Value) -> serde_json::Result<usize> {
    loop {
        let bytes = serde_json::to_vec_pretty(value)?.len();
        if value["tokens"] == bytes {
            return Ok(bytes);
        }
        value["tokens"] = serde_json::json!(bytes);
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemoryMetadata {
    pub id: String,
    pub title: String,
    pub scope: MemoryScope,
    pub scope_key: Option<String>,
    pub memory_type: MemoryType,
    pub tags: Vec<String>,
    pub created_at_ms: u64,
    pub updated_at_ms: u64,
    pub staleness_days: Option<u64>,
    pub source_refs: Vec<String>,
    #[serde(default)]
    pub draft: bool,
}

impl MemoryMetadata {
    pub fn new(
        id: impl Into<String>,
        title: impl Into<String>,
        scope: MemoryScope,
        scope_key: Option<impl Into<String>>,
        memory_type: MemoryType,
        now_ms: u64,
    ) -> Self {
        Self {
            id: id.into(),
            title: title.into(),
            scope,
            scope_key: scope_key.map(Into::into),
            memory_type,
            tags: Vec::new(),
            created_at_ms: now_ms,
            updated_at_ms: now_ms,
            staleness_days: None,
            draft: false,
            source_refs: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemoryNote {
    pub metadata: MemoryMetadata,
    pub body: String,
    pub etag: String,
    pub path: PathBuf,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemoryNoteInput {
    pub metadata: MemoryMetadata,
    pub body: String,
}

impl MemoryNoteInput {
    pub fn new(metadata: MemoryMetadata, body: impl Into<String>) -> Self {
        Self {
            metadata,
            body: body.into(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemoryHeader {
    pub metadata: MemoryMetadata,
    pub path: PathBuf,
    pub age_days: u64,
    pub is_stale: bool,
    pub staleness_notice: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeleteResult {
    pub path: PathBuf,
    pub propagates_remote: bool,
    pub removed_etag: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConsolidationReport {
    pub dry_run: bool,
    pub scanned: usize,
    pub stale: usize,
    pub duplicate_groups: usize,
    pub removed: usize,
    pub rewritten_index: bool,
    pub actions: Vec<String>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum SecretPolicy {
    #[default]
    Reject,
    Redact,
}

#[derive(Debug, thiserror::Error)]
pub enum VaultError {
    #[error("invalid vault path: {0}")]
    InvalidPath(String),
    #[error("invalid scope: {0}")]
    InvalidScope(String),
    #[error("frontmatter error: {0}")]
    Frontmatter(String),
    #[error("vault I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("note not found: {0}")]
    NotFound(PathBuf),
    #[error("etag conflict: expected {expected:?}, actual {actual:?}")]
    Conflict {
        expected: Option<String>,
        actual: Option<String>,
    },
    #[error("memory index limit exceeded: {lines} lines and {bytes} bytes")]
    IndexLimit { lines: usize, bytes: usize },
    #[error("content rejected by the vault policy")]
    SecretDetected,
}

pub type Result<T> = std::result::Result<T, VaultError>;
pub type Vault = MemoryVault;

impl VaultError {
    pub fn status_code(&self) -> u16 {
        match self {
            Self::Conflict { .. } => 412,
            Self::NotFound(_) => 404,
            Self::InvalidPath(_) | Self::InvalidScope(_) | Self::Frontmatter(_) => 400,
            Self::IndexLimit { .. } => 413,
            Self::SecretDetected => 422,
            Self::Io(err) if is_file_conflict(err) => 409,
            Self::Io(_) => 500,
        }
    }
}

/// Delegates recognition to the existing deterministic redactor.  The return
/// value only indicates whether the input would be changed.
pub fn scan_for_secrets(input: &str) -> bool {
    redact::redact_text(input).as_ref() != input
}

type Redactor = fn(&str) -> Cow<'_, str>;

impl SecretPolicy {
    pub fn apply(self, input: &str) -> Result<String> {
        self.apply_with(input, redact::redact_text)
    }

    fn apply_with(self, input: &str, redact: Redactor) -> Result<String> {
        let output = redact(input);
        if self == Self::Reject && output != input {
            return Err(VaultError::SecretDetected);
        }
        Ok(output.into_owned())
    }

    fn prepare_note(
        self,
        metadata: &MemoryMetadata,
        body: &str,
        redact: Redactor,
    ) -> Result<MemoryNoteInput> {
        validate_metadata(metadata)?;
        // Redacting a path component could silently overwrite a different note.
        if redact(&metadata.id) != metadata.id
            || metadata
                .scope_key
                .as_deref()
                .is_some_and(|key| redact(key) != key)
        {
            return Err(VaultError::SecretDetected);
        }
        let mut metadata = metadata.clone();
        for value in std::iter::once(&mut metadata.title)
            .chain(&mut metadata.tags)
            .chain(&mut metadata.source_refs)
        {
            *value = self.apply_with(value, redact)?;
        }
        let body = self.apply_with(&normalize_newlines(body), redact)?;
        Ok(MemoryNoteInput { metadata, body })
    }
}

#[derive(Debug, Clone)]
pub struct MemoryVault {
    root: PathBuf,
    secret_policy: SecretPolicy,
}

impl MemoryVault {
    pub fn new(root: impl AsRef<Path>) -> Result<Self> {
        let root = root.as_ref();
        reject_link(root)?;
        fs::create_dir_all(root)?;
        let root = fs::canonicalize(root)?;
        Ok(Self {
            root,
            secret_policy: SecretPolicy::default(),
        })
    }

    // Indexing must never create a missing vault and interpret it as an empty one.
    pub(crate) fn open_existing(root: &Path) -> Result<Option<Self>> {
        if !reject_link(root)? {
            return Ok(None);
        }
        Ok(Some(Self {
            root: fs::canonicalize(root)?,
            secret_policy: SecretPolicy::default(),
        }))
    }

    pub fn with_secret_policy(mut self, policy: SecretPolicy) -> Self {
        self.secret_policy = policy;
        self
    }

    pub fn set_secret_policy(&mut self, policy: SecretPolicy) {
        self.secret_policy = policy;
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn scope_dir(&self, scope: MemoryScope, scope_key: Option<&str>) -> Result<PathBuf> {
        let path = self.scope_dir_unchecked(scope, scope_key)?;
        self.ensure_existing_within_root(&path)?;
        if let Some(key) = scope_key {
            check_new_component(key, "scope_key", &path)?;
        }
        Ok(path)
    }

    pub fn note_path(
        &self,
        scope: MemoryScope,
        scope_key: Option<&str>,
        memory_type: MemoryType,
        id: &str,
    ) -> Result<PathBuf> {
        validate_segment(id, "id")?;
        let scope_dir = self.scope_dir(scope, scope_key)?;
        let path = scope_dir
            .join(memory_type.as_str())
            .join(format!("{id}.md"));
        self.ensure_existing_within_root(&path)?;
        check_new_component(id, "id", &path)?;
        Ok(path)
    }

    pub fn save(
        &self,
        metadata: &MemoryMetadata,
        body: &str,
        expected_etag: Option<&str>,
    ) -> Result<MemoryNote> {
        let MemoryNoteInput { metadata, body } =
            self.secret_policy
                .prepare_note(metadata, body, redact::redact_text)?;
        let frontmatter = serialize_frontmatter(&metadata)?;
        if scan_for_secrets(&frontmatter) {
            return Err(VaultError::SecretDetected);
        }
        let content = canonical_content(&frontmatter, &body);
        let _guard = self.lock_writes()?;
        let path = self.note_path(
            metadata.scope,
            metadata.scope_key.as_deref(),
            metadata.memory_type,
            &metadata.id,
        )?;
        let old = read_optional_bytes(&path)?;
        let actual = old.as_deref().map(etag_for_bytes);
        check_etag(expected_etag, actual.as_deref())?;
        if let Some(bytes) = &old {
            let (existing, _) = parse_note_bytes(bytes)?;
            self.check_note_location(&existing, &path)?;
        }
        self.check_index_target(metadata.scope, metadata.scope_key.as_deref())?;
        atomic_write(&self.root, &path, content.as_bytes(), old.as_deref())?;
        if let Err(error) = self.rebuild_index_locked(
            metadata.scope,
            metadata.scope_key.as_deref(),
            current_time_ms(),
        ) {
            self.ensure_existing_within_root(&path)?;
            if let Some(original) = old {
                atomic_write(&self.root, &path, &original, Some(content.as_bytes()))?;
            } else {
                publish_change(&self.root, &path, Some(content.as_bytes()), || {
                    fs::remove_file(&path)
                })?;
            }
            return Err(error);
        }
        Ok(MemoryNote {
            metadata,
            body,
            etag: etag_for_bytes(content.as_bytes()),
            path,
        })
    }

    pub fn save_note(
        &self,
        note: &MemoryNoteInput,
        expected_etag: Option<&str>,
    ) -> Result<MemoryNote> {
        self.save(&note.metadata, &note.body, expected_etag)
    }

    pub fn load(
        &self,
        scope: MemoryScope,
        scope_key: Option<&str>,
        memory_type: MemoryType,
        id: &str,
    ) -> Result<MemoryNote> {
        let path = self.note_path(scope, scope_key, memory_type, id)?;
        self.load_path(path)
    }

    pub(crate) fn projection_prefix(&self) -> String {
        format!(
            "vault:v1:{}/",
            sha256_hex(self.root().as_os_str().as_encoded_bytes())
        )
    }
    pub(crate) fn projection_id(&self, m: &MemoryMetadata) -> String {
        format!(
            "{}{}/{}/{}",
            self.projection_prefix(),
            m.scope.as_str(),
            m.scope_key.as_deref().unwrap_or_default(),
            m.id
        )
        .to_lowercase()
    }
    pub(crate) fn load_path(&self, path: PathBuf) -> Result<MemoryNote> {
        let bytes =
            read_optional_bytes(&path)?.ok_or_else(|| VaultError::NotFound(path.clone()))?;
        let (metadata, body) = parse_note_bytes(&bytes)?;
        self.check_note_location(&metadata, &path)?;
        Ok(MemoryNote {
            metadata,
            body,
            etag: etag_for_bytes(&bytes),
            path,
        })
    }

    pub fn read(
        &self,
        scope: MemoryScope,
        scope_key: Option<&str>,
        memory_type: MemoryType,
        id: &str,
    ) -> Result<MemoryNote> {
        self.load(scope, scope_key, memory_type, id)
    }

    pub fn delete(
        &self,
        scope: MemoryScope,
        scope_key: Option<&str>,
        memory_type: MemoryType,
        id: &str,
        expected_etag: Option<&str>,
    ) -> Result<DeleteResult> {
        let _guard = self.lock_writes()?;
        let path = self.note_path(scope, scope_key, memory_type, id)?;
        let Some(old) = read_optional_bytes(&path)? else {
            check_etag(expected_etag, None)?;
            return Err(VaultError::NotFound(path));
        };
        let actual = etag_for_bytes(&old);
        check_etag(expected_etag, Some(&actual))?;
        let (metadata, _) = parse_note_bytes(&old)?;
        self.check_note_location(&metadata, &path)?;
        self.remove_and_reindex(scope, scope_key, current_time_ms(), &[(&path, old)])?;
        Ok(DeleteResult {
            path,
            propagates_remote: false,
            removed_etag: actual,
        })
    }

    // Called under the writer lock. Keep the original bytes until the index is
    // replaced so a later removal or index failure can be rolled back.
    fn remove_and_reindex(
        &self,
        scope: MemoryScope,
        scope_key: Option<&str>,
        now_ms: u64,
        notes: &[(&Path, Vec<u8>)],
    ) -> Result<PathBuf> {
        self.check_index_target(scope, scope_key)?;
        let mut removed = 0;
        let mut result = (|| {
            for (path, prior) in notes {
                publish_change(&self.root, path, Some(prior), || fs::remove_file(path))?;
                removed += 1;
            }
            self.rebuild_index_locked(scope, scope_key, now_ms)
        })();
        if result.is_err() {
            for (path, bytes) in &notes[..removed] {
                if let Err(err) = self
                    .ensure_existing_within_root(path)
                    .and_then(|()| atomic_write(&self.root, path, bytes, None))
                {
                    result = Err(err);
                }
            }
        }
        result
    }

    // Imported vaults can lack a lock file. Never create one on the read path.
    pub(crate) fn lock_for_index(&self) -> Result<Option<File>> {
        let path = self.root.join(".vault.lock");
        // Recheck the root even for an empty scan after a directory swap.
        self.check_publish_state()?;
        if !reject_link(&self.root)? || !reject_link(&path)? {
            return Ok(None);
        }
        let file = File::open(path)?;
        file.try_lock_shared().map_err(std::io::Error::from)?;
        self.check_publish_state()?;
        Ok(Some(file))
    }

    /// Read all bodies, including imports beyond HEADER_SCAN_FILES. A caller
    /// may infer deletions only after this entire traversal succeeds.
    pub(crate) fn scan_for_index(&self) -> Result<Vec<MemoryNote>> {
        self.index_paths()?
            .into_iter()
            .map(|path| {
                self.ensure_existing_within_root(&path)?;
                self.load_path(path)
            })
            .collect()
    }

    // Editors may ignore .vault.lock. Check membership as well as content,
    // including notes restored after the first scan reported them missing.
    pub(crate) fn matches_index<'a>(
        &self,
        notes: impl Iterator<Item = &'a MemoryNote>,
    ) -> Result<bool> {
        let mut paths = self.index_paths()?;
        for note in notes {
            if !paths.remove(&note.path) {
                return Ok(false);
            }
            self.ensure_existing_within_root(&note.path)?;
            if etag_for_bytes(&fs::read(&note.path)?) != note.etag {
                return Ok(false);
            }
        }
        Ok(paths.is_empty())
    }

    fn index_paths(&self) -> Result<BTreeSet<PathBuf>> {
        let mut paths = BTreeSet::new();
        for scope in [
            MemoryScope::Global,
            MemoryScope::Shared,
            MemoryScope::Workspace,
            MemoryScope::Agent,
        ] {
            let dir = self.root.join(scope.directory());
            if !reject_link(&dir)? {
                continue;
            }
            if scope.needs_key() {
                for entry in fs::read_dir(dir)? {
                    let entry = entry?;
                    let path = entry.path();
                    reject_link(&path)?;
                    if entry.file_type()?.is_dir() {
                        self.scan_scope_for_index(&path, &mut paths)?;
                    } else if entry.file_name() != "MEMORY.md" {
                        return Err(VaultError::InvalidPath("expected a scope directory".into()));
                    }
                }
            } else {
                self.scan_scope_for_index(&dir, &mut paths)?;
            }
        }
        // Missing subdirectories are normal, a vanished root is not.
        if !reject_link(&self.root)? || !fs::metadata(&self.root)?.is_dir() {
            return Err(VaultError::InvalidPath("expected a vault directory".into()));
        }
        Ok(paths)
    }

    fn scan_scope_for_index(&self, dir: &Path, paths: &mut BTreeSet<PathBuf>) -> Result<()> {
        for entry in fs::read_dir(dir)? {
            let entry = entry?;
            let path = entry.path();
            reject_link(&path)?;
            if entry
                .file_name()
                .to_str()
                .and_then(MemoryType::parse)
                .is_none()
            {
                if entry.file_type()?.is_dir()
                    || (entry.file_name() != "MEMORY.md"
                        && path
                            .extension()
                            .is_some_and(|ext| ext.eq_ignore_ascii_case("md")))
                {
                    return Err(VaultError::InvalidPath("unexpected vault layout".into()));
                }
                continue;
            }
            for file in fs::read_dir(path)? {
                let file = file?;
                let path = file.path();
                if path
                    .extension()
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("md"))
                {
                    if !file.file_type()?.is_file() {
                        return Err(VaultError::InvalidPath("expected a note file".into()));
                    }
                    paths.insert(path);
                }
            }
        }
        Ok(())
    }

    pub fn scan_memory_headers(
        &self,
        scope: MemoryScope,
        scope_key: Option<&str>,
    ) -> Result<Vec<MemoryHeader>> {
        self.scan_memory_headers_at(scope, scope_key, current_time_ms())
    }

    pub fn scan_memory_headers_at(
        &self,
        scope: MemoryScope,
        scope_key: Option<&str>,
        now_ms: u64,
    ) -> Result<Vec<MemoryHeader>> {
        let scope_dir = self.scope_dir(scope, scope_key)?;
        self.collect_headers(&scope_dir, now_ms, false)
    }

    fn collect_headers(
        &self,
        scope_dir: &Path,
        now_ms: u64,
        rebuilding: bool,
    ) -> Result<Vec<MemoryHeader>> {
        // Keep only the first paths in stable order, even for a large imported vault.
        let mut paths = BTreeSet::new();
        let mut headers = Vec::new();
        for memory_type in [
            MemoryType::User,
            MemoryType::Feedback,
            MemoryType::Project,
            MemoryType::Reference,
        ] {
            let dir = scope_dir.join(memory_type.as_str());
            self.ensure_existing_within_root(&dir)?;
            let entries = match fs::read_dir(&dir) {
                Ok(entries) => entries,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                Err(e) => return Err(e.into()),
            };
            for entry in entries {
                let entry = entry?;
                let path = entry.path();
                if path.extension().and_then(|v| v.to_str()) != Some("md") {
                    continue;
                }
                let file_type = entry.file_type()?;
                if file_type.is_symlink() {
                    return Err(VaultError::InvalidPath("linked note".to_owned()));
                }
                if !file_type.is_file() {
                    continue;
                }
                if rebuilding {
                    // Only valid notes consume the index budget. An invalid file
                    // sorted before entry 200 must not hide a valid overflow.
                    if let Some(header) = self.read_header(path, now_ms)? {
                        headers.push(header);
                        if headers.len() > INDEX_MAX_LINES {
                            return Ok(headers);
                        }
                    }
                } else {
                    paths.insert(path);
                    if paths.len() > HEADER_SCAN_FILES {
                        paths.pop_last();
                    }
                }
            }
        }
        for path in paths {
            if let Some(header) = self.read_header(path, now_ms)? {
                headers.push(header);
            }
        }
        Ok(headers)
    }

    fn read_header(&self, path: PathBuf, now_ms: u64) -> Result<Option<MemoryHeader>> {
        self.ensure_existing_within_root(&path)?;
        let file = retry_sharing(|| File::open(&path))?;
        let mut reader =
            BufReader::new(file.take((HEADER_MAX_BYTES + HEADER_SCAN_LINES + 1) as u64));
        let mut bytes = Vec::new();
        for line in 0..HEADER_SCAN_LINES {
            let start = bytes.len();
            if reader.read_until(b'\n', &mut bytes)? == 0 {
                break;
            }
            // The byte budget applies to the same LF form as the writer and ETag.
            if bytes.ends_with(b"\r\n") {
                bytes.truncate(bytes.len() - 2);
                bytes.push(b'\n');
            }
            if line > 0 && matches!(&bytes[start..], b"---\n" | b"---") {
                break;
            }
        }
        // A bad import stays on disk for explicit repair. Link checks and real
        // I/O errors above still fail closed, and load() remains strict.
        if bytes.len() > HEADER_MAX_BYTES {
            return Ok(None);
        }
        let Ok((metadata, _)) = parse_note_bytes(&bytes) else {
            return Ok(None);
        };
        self.check_note_location(&metadata, &path)?;
        let (age_days, is_stale, notice) = stale_state(&metadata, now_ms);
        Ok(Some(MemoryHeader {
            metadata,
            path,
            age_days,
            is_stale,
            staleness_notice: notice,
        }))
    }

    fn check_index_target(&self, scope: MemoryScope, key: Option<&str>) -> Result<PathBuf> {
        let path = self.scope_dir(scope, key)?.join("MEMORY.md");
        self.ensure_existing_within_root(&path)?;
        check_replaceable(&path)?;
        Ok(path)
    }

    pub fn rebuild_index(
        &self,
        scope: MemoryScope,
        scope_key: Option<&str>,
        now_ms: u64,
    ) -> Result<PathBuf> {
        let _guard = self.lock_writes()?;
        self.rebuild_index_locked(scope, scope_key, now_ms)
    }

    fn rebuild_index_locked(
        &self,
        scope: MemoryScope,
        scope_key: Option<&str>,
        now_ms: u64,
    ) -> Result<PathBuf> {
        let scope_dir = self.scope_dir(scope, scope_key)?;
        let path = self.check_index_target(scope, scope_key)?;
        let prior = read_optional_bytes(&path)?;
        let headers = self.collect_headers(&scope_dir, now_ms, true)?;
        let mut lines = Vec::with_capacity(headers.len());
        for header in headers.into_iter().filter(|h| !h.metadata.draft) {
            let relative = header
                .path
                .strip_prefix(&scope_dir)
                .unwrap_or(&header.path)
                .to_string_lossy()
                .replace('\\', "/");
            let title = self.secret_policy.apply(&header.metadata.title)?;
            let stale = if header.is_stale { " | stale" } else { "" };
            lines.push(format!(
                "- {} | {} | {} | {}{}",
                header.metadata.id,
                title,
                header.metadata.memory_type.as_str(),
                relative,
                stale
            ));
        }
        lines.sort();
        let index = if lines.is_empty() {
            String::new()
        } else {
            format!("{}\n", lines.join("\n"))
        };
        check_index_limits(&index)?;
        if scan_for_secrets(&index) {
            return Err(VaultError::SecretDetected);
        }
        self.ensure_existing_within_root(&path)?;
        atomic_write(&self.root, &path, index.as_bytes(), prior.as_deref())?;
        Ok(path)
    }

    pub fn consolidate(
        &self,
        scope: MemoryScope,
        scope_key: Option<&str>,
        dry_run: bool,
    ) -> Result<ConsolidationReport> {
        self.consolidate_at(scope, scope_key, dry_run, current_time_ms())
    }

    pub fn consolidate_at(
        &self,
        scope: MemoryScope,
        scope_key: Option<&str>,
        dry_run: bool,
        now_ms: u64,
    ) -> Result<ConsolidationReport> {
        let _guard = if dry_run {
            None
        } else {
            Some(self.lock_writes()?)
        };
        let headers = self.scan_memory_headers_at(scope, scope_key, now_ms)?;
        let mut groups: BTreeMap<(MemoryType, String), Vec<&MemoryHeader>> = BTreeMap::new();
        let mut stale = 0;
        for header in &headers {
            if header.is_stale {
                stale += 1;
            }
            let title = normalize_title(&header.metadata.title);
            groups
                .entry((header.metadata.memory_type, title))
                .or_default()
                .push(header);
        }
        let mut actions = Vec::new();
        let mut duplicate_groups = 0;
        let mut duplicates = Vec::new();
        for ((_kind, title), mut group) in groups {
            if group.len() < 2 || title.is_empty() {
                continue;
            }
            // A matching title alone is insufficient to discard a note. Retain
            // the newest equivalent copy, with stable path order breaking ties.
            group.sort_by_key(|header| std::cmp::Reverse(header.metadata.updated_at_ms));
            let mut seen = BTreeSet::new();
            let mut has_duplicates = false;
            for header in group {
                self.ensure_existing_within_root(&header.path)?;
                let bytes = retry_sharing(|| fs::read(&header.path))?;
                let Ok((metadata, body)) = parse_note_bytes(&bytes) else {
                    // Phase one deliberately does not decode the body.
                    continue;
                };
                self.check_note_location(&metadata, &header.path)?;
                let content = (
                    etag_for_bytes(body.as_bytes()),
                    metadata.tags,
                    metadata.source_refs,
                    metadata.staleness_days,
                    metadata.draft,
                );
                if !seen.insert(content) {
                    has_duplicates = true;
                    actions.push(format!("remove duplicate {}", header.path.display()));
                    if !dry_run {
                        duplicates.push((header.path.as_path(), bytes));
                    }
                }
            }
            duplicate_groups += usize::from(has_duplicates);
        }
        for header in &headers {
            if header.is_stale {
                actions.push(format!(
                    "stale {} age_days={}",
                    header.path.display(),
                    header.age_days
                ));
            }
        }
        if dry_run {
            return Ok(ConsolidationReport {
                dry_run,
                scanned: headers.len(),
                stale,
                duplicate_groups,
                removed: 0,
                rewritten_index: false,
                actions,
            });
        }
        let index = self.remove_and_reindex(scope, scope_key, now_ms, &duplicates)?;
        Ok(ConsolidationReport {
            dry_run,
            scanned: headers.len(),
            stale,
            duplicate_groups,
            removed: duplicates.len(),
            rewritten_index: true,
            actions: {
                let mut out = actions;
                out.push(format!("rebuilt index {}", index.display()));
                out
            },
        })
    }
}

fn validate_metadata(metadata: &MemoryMetadata) -> Result<()> {
    validate_segment(&metadata.id, "id")?;
    validate_inline(&metadata.title, "title")?;
    if metadata.scope.needs_key() {
        let key = metadata.scope_key.as_deref().ok_or_else(|| {
            VaultError::InvalidScope("a keyed scope requires scope_key".to_owned())
        })?;
        validate_segment(key, "scope_key")?;
    } else if metadata.scope_key.is_some() {
        return Err(VaultError::InvalidScope(
            "global and shared scopes do not accept scope_key".to_owned(),
        ));
    }
    for tag in &metadata.tags {
        validate_inline(tag, "tag")?;
    }
    for source in &metadata.source_refs {
        validate_inline(source, "source_ref")?;
    }
    Ok(())
}

fn is_line_break_or_control(ch: char) -> bool {
    ch.is_control() || matches!(ch, '\u{2028}' | '\u{2029}')
}

fn validate_inline(value: &str, field: &str) -> Result<()> {
    if value.chars().any(is_line_break_or_control) {
        return Err(VaultError::Frontmatter(format!(
            "{field} contains a control character"
        )));
    }
    Ok(())
}

fn component_too_long(field: &str) -> VaultError {
    VaultError::InvalidPath(format!("{field} exceeds {MAX_COMPONENT_BYTES} UTF-8 bytes"))
}

// Keep native names created before the portable limit readable and editable.
// Only check existence after the caller has excluded links and aliases.
fn check_new_component(value: &str, field: &str, path: &Path) -> Result<()> {
    if value.len() > MAX_COMPONENT_BYTES && !path.try_exists()? {
        return Err(component_too_long(field));
    }
    Ok(())
}

fn validate_segment(value: &str, field: &str) -> Result<()> {
    if value.len() > MAX_COMPONENT_BYTES {
        let available = if field == "id" { 252 } else { 255 };
        #[cfg(windows)]
        let length = value.encode_utf16().take(available + 1).count();
        #[cfg(not(windows))]
        let length = value.len();
        if length > available {
            return Err(component_too_long(field));
        }
    }
    if !crate::scan::is_safe_source_segment(value) {
        return Err(VaultError::InvalidPath(format!("{field} is unsafe")));
    }
    Ok(())
}

impl MemoryVault {
    fn scope_dir_unchecked(&self, scope: MemoryScope, scope_key: Option<&str>) -> Result<PathBuf> {
        if scope.needs_key() {
            let key = scope_key.ok_or_else(|| {
                VaultError::InvalidScope("a keyed scope requires scope_key".to_owned())
            })?;
            validate_segment(key, "scope_key")?;
        } else if scope_key.is_some() {
            return Err(VaultError::InvalidScope(
                "global and shared scopes do not accept scope_key".to_owned(),
            ));
        }
        let path = if let Some(key) = scope_key {
            self.root.join(scope.directory()).join(key)
        } else {
            self.root.join(scope.directory())
        };
        Ok(path)
    }

    // Keep the same lock file across atomic renames and independent vault handles.
    // The OS releases the exclusive lock when the handle closes, including on exit.
    pub fn lock_writes(&self) -> Result<File> {
        let lock = self.lock_for_recovery()?;
        self.check_publish_state()?;
        Ok(lock)
    }
    pub fn check_publish_state(&self) -> Result<()> {
        if reject_link(&self.root.join(PUBLISH_JOURNAL))? {
            return Err(io::Error::new(
                io::ErrorKind::WouldBlock,
                "interrupted vault publish; run flock-memory recover",
            )
            .into());
        }
        Ok(())
    }
    pub fn lock_for_recovery(&self) -> Result<File> {
        let path = self.root.join(".vault.lock");
        self.ensure_existing_within_root(&path)?;
        let file = OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(path)?;
        file.lock()?;
        Ok(file)
    }

    fn check_note_location(&self, metadata: &MemoryMetadata, path: &Path) -> Result<()> {
        let expected = self
            .scope_dir_unchecked(metadata.scope, metadata.scope_key.as_deref())?
            .join(metadata.memory_type.as_str())
            .join(format!("{}.md", metadata.id));
        if path != expected {
            return Err(VaultError::Frontmatter(
                "metadata does not match note path".to_owned(),
            ));
        }
        Ok(())
    }

    fn ensure_existing_within_root(&self, path: &Path) -> Result<()> {
        check_vault_path(&self.root, path)
    }
}

/// Check from the root outwards. On Windows a different spelling can resolve to
/// the same file, or to the same scope directory even for a brand new note.
pub fn check_vault_path(root: &Path, path: &Path) -> Result<()> {
    let relative = path
        .strip_prefix(root)
        .map_err(|_| VaultError::InvalidPath("path escapes the vault root".to_owned()))?;
    let mut current = root.to_owned();
    reject_link(&current)?;
    for component in relative.components() {
        let std::path::Component::Normal(name) = component else {
            return Err(VaultError::InvalidPath("invalid vault component".into()));
        };
        current.push(name);
        if !reject_link(&current)? {
            break;
        }
        #[cfg(windows)]
        if retry_sharing(|| fs::canonicalize(&current))?.file_name() != Some(name) {
            return Err(io::Error::new(
                io::ErrorKind::WouldBlock,
                "vault path differs in spelling or case",
            )
            .into());
        }
    }
    Ok(())
}

// Inspect each existing component without following links, including dangling
// links and Windows junctions. Missing components may be created by the writer.
fn reject_link(path: &Path) -> Result<bool> {
    let info = match fs::symlink_metadata(path) {
        Ok(info) => info,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(e.into()),
    };
    #[cfg(windows)]
    let linked = {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
        info.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
    };
    #[cfg(not(windows))]
    let linked = info.file_type().is_symlink();
    if linked {
        return Err(VaultError::InvalidPath(
            "links are not allowed in the vault".to_owned(),
        ));
    }
    Ok(true)
}

fn serialize_frontmatter(metadata: &MemoryMetadata) -> Result<String> {
    validate_metadata(metadata)?;
    let mut lines = vec!["---".to_owned()];
    lines.push(format!("id: {}", json_string(&metadata.id)?));
    lines.push(format!("title: {}", json_string(&metadata.title)?));
    lines.push(format!("scope: {}", json_string(metadata.scope.as_str())?));
    lines.push(format!(
        "scope_key: {}",
        match metadata.scope_key.as_deref() {
            Some(value) => json_string(value)?,
            None => "null".to_owned(),
        }
    ));
    lines.push(format!(
        "memory_type: {}",
        json_string(metadata.memory_type.as_str())?
    ));
    lines.push(format!("tags: {}", json_array(&metadata.tags)?));
    lines.push(format!("created_at_ms: {}", metadata.created_at_ms));
    lines.push(format!("updated_at_ms: {}", metadata.updated_at_ms));
    lines.push(format!(
        "staleness_days: {}",
        metadata
            .staleness_days
            .map(|value| value.to_string())
            .unwrap_or_else(|| "null".to_owned())
    ));
    lines.push(format!(
        "source_refs: {}",
        json_array(&metadata.source_refs)?
    ));
    if metadata.draft {
        lines.push("draft: true".to_owned());
    }
    lines.push("---".to_owned());
    let header = lines.join("\n");
    if header.len() + 1 > HEADER_MAX_BYTES {
        return Err(VaultError::Frontmatter(format!(
            "frontmatter exceeds 1 MiB ({HEADER_MAX_BYTES} UTF-8 bytes)"
        )));
    }
    Ok(header)
}

fn parse_note_bytes(bytes: &[u8]) -> Result<(MemoryMetadata, String)> {
    let text = std::str::from_utf8(bytes)
        .map_err(|_| VaultError::Frontmatter("note is not valid UTF-8".to_owned()))?;
    parse_note(text)
}

/// Serialize a note for a caller publishing a group of files under the vault lock.
pub fn encode_note(metadata: &MemoryMetadata, body: &str) -> Result<String> {
    let prepared = SecretPolicy::Reject.prepare_note(metadata, body, redact::redact_text)?;
    let frontmatter = serialize_frontmatter(&prepared.metadata)?;
    if scan_for_secrets(&frontmatter) {
        return Err(VaultError::SecretDetected);
    }
    Ok(canonical_content(&frontmatter, &prepared.body))
}

pub fn parse_note(text: &str) -> Result<(MemoryMetadata, String)> {
    let text = normalize_newlines(text);
    let mut lines = text.split('\n');
    if lines.next() != Some("---") {
        return Err(VaultError::Frontmatter(
            "missing opening delimiter".to_owned(),
        ));
    }
    let mut fields = BTreeMap::<String, String>::new();
    let mut closed = false;
    for line in lines.by_ref() {
        if line == "---" {
            closed = true;
            break;
        }
        if line.trim().is_empty() || line.trim_start().starts_with('#') {
            continue;
        }
        let (key, value) = line
            .split_once(':')
            .ok_or_else(|| VaultError::Frontmatter("expected a key and value".to_owned()))?;
        let key = key.trim();
        if !matches!(
            key,
            "id" | "title"
                | "scope"
                | "scope_key"
                | "memory_type"
                | "tags"
                | "created_at_ms"
                | "updated_at_ms"
                | "staleness_days"
                | "source_refs"
                | "draft"
        ) {
            return Err(VaultError::Frontmatter("unknown or empty key".to_owned()));
        }
        if fields
            .insert(key.to_owned(), value.trim().to_owned())
            .is_some()
        {
            return Err(VaultError::Frontmatter("duplicate key".to_owned()));
        }
    }
    if !closed {
        return Err(VaultError::Frontmatter(
            "missing closing delimiter".to_owned(),
        ));
    }
    let body = lines.collect::<Vec<_>>().join("\n");
    let id = parse_string_field(&fields, "id")?;
    let title = parse_string_field(&fields, "title")?;
    let scope_text = parse_string_field(&fields, "scope")?;
    let scope = MemoryScope::parse(&scope_text)
        .ok_or_else(|| VaultError::Frontmatter("unknown scope".to_owned()))?;
    let scope_key = parse_optional_string_field(&fields, "scope_key")?;
    let memory_type_text = parse_string_field(&fields, "memory_type")?;
    let memory_type = MemoryType::parse(&memory_type_text)
        .ok_or_else(|| VaultError::Frontmatter("unknown memory_type".to_owned()))?;
    let tags = parse_array_field(&fields, "tags")?;
    let source_refs = parse_array_field(&fields, "source_refs")?;
    let created_at_ms = parse_u64_field(&fields, "created_at_ms")?;
    let updated_at_ms = parse_u64_field(&fields, "updated_at_ms")?;
    let staleness_days = parse_optional_u64_field(&fields, "staleness_days")?;
    let metadata = MemoryMetadata {
        id,
        title,
        scope,
        scope_key,
        memory_type,
        tags,
        created_at_ms,
        updated_at_ms,
        staleness_days,
        source_refs,
        draft: match fields.get("draft").map(String::as_str) {
            None | Some("false") => false,
            Some("true") => true,
            _ => return Err(VaultError::Frontmatter("invalid draft flag".into())),
        },
    };
    validate_metadata(&metadata)?;
    Ok((metadata, body))
}

fn parse_string_field(fields: &BTreeMap<String, String>, name: &str) -> Result<String> {
    let raw = fields
        .get(name)
        .ok_or_else(|| VaultError::Frontmatter(format!("missing {name}")))?;
    let value: String = serde_json::from_str(raw)
        .map_err(|_| VaultError::Frontmatter(format!("{name} must be a quoted string")))?;
    validate_inline(&value, name)?;
    Ok(value)
}

fn parse_optional_string_field(
    fields: &BTreeMap<String, String>,
    name: &str,
) -> Result<Option<String>> {
    let raw = fields
        .get(name)
        .ok_or_else(|| VaultError::Frontmatter(format!("missing {name}")))?;
    if raw == "null" {
        return Ok(None);
    }
    parse_string_field(fields, name).map(Some)
}

fn parse_u64_field(fields: &BTreeMap<String, String>, name: &str) -> Result<u64> {
    fields
        .get(name)
        .ok_or_else(|| VaultError::Frontmatter(format!("missing {name}")))?
        .parse()
        .map_err(|_| VaultError::Frontmatter(format!("{name} must be an integer")))
}

fn parse_optional_u64_field(fields: &BTreeMap<String, String>, name: &str) -> Result<Option<u64>> {
    let raw = fields
        .get(name)
        .ok_or_else(|| VaultError::Frontmatter(format!("missing {name}")))?;
    if raw == "null" {
        Ok(None)
    } else {
        raw.parse()
            .map(Some)
            .map_err(|_| VaultError::Frontmatter(format!("{name} must be an integer or null")))
    }
}

fn parse_array_field(fields: &BTreeMap<String, String>, name: &str) -> Result<Vec<String>> {
    let raw = fields
        .get(name)
        .ok_or_else(|| VaultError::Frontmatter(format!("missing {name}")))?;
    let values: Vec<String> = serde_json::from_str(raw)
        .map_err(|_| VaultError::Frontmatter(format!("{name} must be a string array")))?;
    for value in &values {
        validate_inline(value, name)?;
    }
    Ok(values)
}

fn json_string(value: &str) -> Result<String> {
    serde_json::to_string(value).map_err(|error| VaultError::Frontmatter(error.to_string()))
}

fn json_array(values: &[String]) -> Result<String> {
    serde_json::to_string(values).map_err(|error| VaultError::Frontmatter(error.to_string()))
}

fn canonical_content(frontmatter: &str, body: &str) -> String {
    format!(
        "{}\n{}",
        normalize_newlines(frontmatter),
        normalize_newlines(body)
    )
}

fn normalize_newlines(value: &str) -> String {
    value.replace("\r\n", "\n").replace('\r', "\n")
}

fn current_time_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

fn stale_state(metadata: &MemoryMetadata, now_ms: u64) -> (u64, bool, Option<String>) {
    let age_days = now_ms.saturating_sub(metadata.updated_at_ms) / DAY_MS;
    match metadata.staleness_days {
        Some(limit) if now_ms >= metadata.updated_at_ms && age_days >= limit => (
            age_days,
            true,
            Some(format!(
                "entry is stale: age_days={age_days}, staleness_days={limit}"
            )),
        ),
        _ => (age_days, false, None),
    }
}

fn normalize_title(value: &str) -> String {
    value
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

fn check_index_limits(index: &str) -> Result<()> {
    let lines = if index.is_empty() {
        0
    } else {
        index.lines().count()
    };
    let bytes = index.len();
    if lines > INDEX_MAX_LINES || bytes > INDEX_MAX_BYTES {
        return Err(VaultError::IndexLimit { lines, bytes });
    }
    Ok(())
}

fn check_etag(expected: Option<&str>, actual: Option<&str>) -> Result<()> {
    if let Some(expected) = expected
        && Some(expected) != actual
    {
        return Err(VaultError::Conflict {
            expected: Some(expected.to_owned()),
            actual: actual.map(str::to_owned),
        });
    }
    Ok(())
}

fn read_optional_bytes(path: &Path) -> Result<Option<Vec<u8>>> {
    match retry_sharing(|| fs::read(path)) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(VaultError::Io(error)) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

pub fn is_file_conflict(err: &io::Error) -> bool {
    err.kind() == io::ErrorKind::WouldBlock
        || (cfg!(windows) && matches!(err.raw_os_error(), Some(32 | 33)))
}

fn with_backoff<T>(mut operation: impl FnMut() -> Result<T>) -> Result<T> {
    #[cfg(windows)]
    for delay in [5, 10, 20, 40, 80, 160] {
        match operation() {
            Err(VaultError::Io(err)) if matches!(err.raw_os_error(), Some(32 | 33)) => {
                std::thread::sleep(std::time::Duration::from_millis(delay));
            }
            result => return result,
        }
    }
    operation()
}

/// Retry only Windows sharing and lock violations, never generic ACL failures.
pub fn retry_sharing<T>(mut operation: impl FnMut() -> io::Result<T>) -> Result<T> {
    with_backoff(|| Ok(operation()?))
}

#[cfg(windows)]
fn replacement_error(path: &Path, error: io::Error) -> io::Error {
    use std::os::windows::fs::OpenOptionsExt;
    // Rename may return ACCESS_DENIED for a reader lacking FILE_SHARE_DELETE.
    // Request DELETE access without deleting anything. Only a confirmed
    // sharing violation changes the classification of the original failure.
    const DELETE: u32 = 0x0001_0000;
    const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
    if error.raw_os_error() == Some(5)
        && let Err(probe) = OpenOptions::new()
            .access_mode(DELETE)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
            .open(path)
        && matches!(probe.raw_os_error(), Some(32 | 33))
    {
        return probe;
    }
    error
}

/// Call under the writer lock. Check again on every attempt, including
/// rollback, since an external editor may write while we wait for a handle.
pub fn publish_change(
    root: &Path,
    path: &Path,
    expected: Option<&[u8]>,
    mut operation: impl FnMut() -> io::Result<()>,
) -> Result<()> {
    with_backoff(|| {
        check_vault_path(root, path)?;
        check_replaceable(path)?;
        let unchanged = match fs::read(path) {
            Ok(current) => expected == Some(current.as_slice()),
            Err(err) if err.kind() == io::ErrorKind::NotFound => expected.is_none(),
            Err(err) => return Err(err.into()),
        };
        if !unchanged {
            return Err(io::Error::new(
                io::ErrorKind::WouldBlock,
                "vault changed on disk, reload and retry",
            )
            .into());
        }
        let result = operation();
        #[cfg(windows)]
        let result = result.map_err(|err| replacement_error(path, err));
        Ok(result?)
    })
}

fn check_replaceable(path: &Path) -> io::Result<()> {
    match fs::symlink_metadata(path) {
        Ok(meta) if !meta.is_file() || meta.permissions().readonly() => Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "vault target is not a writable file",
        )),
        Ok(_) => Ok(()),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(err),
    }
}

fn atomic_write(root: &Path, path: &Path, bytes: &[u8], prior: Option<&[u8]>) -> Result<()> {
    check_replaceable(path)?;
    let parent = path
        .parent()
        .ok_or_else(|| VaultError::InvalidPath("target has no parent".to_owned()))?;
    fs::create_dir_all(parent)?;
    let suffix = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or_default();
    let tmp = parent.join(format!(".vault.tmp-{}-{suffix}", std::process::id()));
    let mut file = OpenOptions::new().write(true).create_new(true).open(&tmp)?;
    // A failed replacement must leave the existing file in place.
    let result = (|| {
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        publish_change(root, path, prior, || fs::rename(&tmp, path))
    })();
    if result.is_err() {
        let _ = retry_sharing(|| fs::remove_file(&tmp));
    }
    result
}

pub fn etag_for_bytes(bytes: &[u8]) -> String {
    if bytes.contains(&b'\r')
        && let Ok(text) = std::str::from_utf8(bytes)
    {
        return etag_for_content(text);
    }
    format!("sha256:{}", sha256_hex(bytes))
}

pub fn etag_for_content(content: &str) -> String {
    format!(
        "sha256:{}",
        sha256_hex(normalize_newlines(content).as_bytes())
    )
}

pub(crate) fn sha256_hex(input: &[u8]) -> String {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];
    let mut state = [
        0x6a09e667u32,
        0xbb67ae85,
        0x3c6ef372,
        0xa54ff53a,
        0x510e527f,
        0x9b05688c,
        0x1f83d9ab,
        0x5be0cd19,
    ];
    let bit_len = (input.len() as u64).wrapping_mul(8);
    let mut data = input.to_vec();
    data.push(0x80);
    while !(data.len() + 8).is_multiple_of(64) {
        data.push(0);
    }
    data.extend_from_slice(&bit_len.to_be_bytes());
    for chunk in data.as_chunks::<64>().0 {
        let mut words = [0u32; 64];
        for (index, word) in words[..16].iter_mut().enumerate() {
            let offset = index * 4;
            *word = u32::from_be_bytes([
                chunk[offset],
                chunk[offset + 1],
                chunk[offset + 2],
                chunk[offset + 3],
            ]);
        }
        for index in 16..64 {
            let s0 = words[index - 15].rotate_right(7)
                ^ words[index - 15].rotate_right(18)
                ^ (words[index - 15] >> 3);
            let s1 = words[index - 2].rotate_right(17)
                ^ words[index - 2].rotate_right(19)
                ^ (words[index - 2] >> 10);
            words[index] = words[index - 16]
                .wrapping_add(s0)
                .wrapping_add(words[index - 7])
                .wrapping_add(s1);
        }
        let mut a = state[0];
        let mut b = state[1];
        let mut c = state[2];
        let mut d = state[3];
        let mut e = state[4];
        let mut f = state[5];
        let mut g = state[6];
        let mut h = state[7];
        for index in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = h
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[index])
                .wrapping_add(words[index]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);
            h = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }
        state[0] = state[0].wrapping_add(a);
        state[1] = state[1].wrapping_add(b);
        state[2] = state[2].wrapping_add(c);
        state[3] = state[3].wrapping_add(d);
        state[4] = state[4].wrapping_add(e);
        state[5] = state[5].wrapping_add(f);
        state[6] = state[6].wrapping_add(g);
        state[7] = state[7].wrapping_add(h);
    }
    let mut out = String::with_capacity(64);
    for word in state {
        out.push_str(&format!("{word:08x}"));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::tempdir;

    fn vault() -> (tempfile::TempDir, MemoryVault) {
        let dir = tempdir().expect("tempdir");
        let vault = MemoryVault::new(dir.path().join("memory")).expect("vault");
        (dir, vault)
    }

    fn metadata(
        scope: MemoryScope,
        scope_key: Option<&str>,
        memory_type: MemoryType,
        id: &str,
        title: &str,
        now: u64,
    ) -> MemoryMetadata {
        MemoryMetadata {
            id: id.to_owned(),
            title: title.to_owned(),
            scope,
            scope_key: scope_key.map(str::to_owned),
            memory_type,
            tags: vec!["example_marker".to_owned()],
            created_at_ms: now,
            updated_at_ms: now,
            staleness_days: None,
            draft: false,
            source_refs: vec!["local-note".to_owned()],
        }
    }

    #[test]
    fn all_scope_and_type_paths_are_isolated() {
        let (_dir, vault) = vault();
        for (scope, key, dir) in [
            (MemoryScope::Global, None, "global"),
            (MemoryScope::Workspace, Some("work-a"), "workspaces/work-a"),
            (MemoryScope::Agent, Some("agent-a"), "agents/agent-a"),
            (MemoryScope::Shared, None, "shared"),
        ] {
            for (memory_type, kind) in [
                (MemoryType::User, "user"),
                (MemoryType::Feedback, "feedback"),
                (MemoryType::Project, "project"),
                (MemoryType::Reference, "reference"),
            ] {
                let note = metadata(scope, key, memory_type, "entry", "标题", 10);
                let saved = vault.save(&note, "正文", None).expect("save");
                assert_eq!(
                    saved.path,
                    vault.root().join(dir).join(kind).join("entry.md")
                );
                assert_eq!(
                    vault
                        .load(scope, key, memory_type, "entry")
                        .expect("load")
                        .body,
                    "正文"
                );
            }
        }
        assert_eq!(
            vault
                .scan_memory_headers(MemoryScope::Workspace, Some("work-a"))
                .unwrap()
                .len(),
            4
        );
    }

    #[test]
    fn unsafe_segments_and_reserved_names_are_rejected() {
        let (_dir, vault) = vault();
        for bad in [
            "..",
            ".",
            "",
            "a/b",
            "a\\b",
            "../file",
            "/file",
            "file/",
            "x//y",
            r"\file",
            r"file\",
            r"C:\file",
            "x:y",
            r"\\host\dir",
            "a\0b",
            "a\u{7f}b",
            "a\nb",
            "a\u{2028}b",
            "a|b",
            "CON",
            "CON.txt",
            "prn",
            "Aux.bak",
            "nul .md",
            "name.",
            "name ",
        ] {
            assert!(matches!(
                vault.note_path(MemoryScope::Global, None, MemoryType::User, bad),
                Err(VaultError::InvalidPath(_))
            ));
            assert!(matches!(
                vault.scope_dir(MemoryScope::Workspace, Some(bad)),
                Err(VaultError::InvalidPath(_))
            ));
        }
        for prefix in ["CoM", "lpT"] {
            for n in 1..=9 {
                for suffix in ["", ".txt.md"] {
                    assert!(
                        vault
                            .scope_dir(MemoryScope::Agent, Some(&format!("{prefix}{n}{suffix}")))
                            .is_err()
                    );
                }
            }
        }
        assert!(vault.scope_dir(MemoryScope::Agent, Some("COM10")).is_ok());
        assert!(vault.scope_dir(MemoryScope::Workspace, None).is_err());
        assert!(vault.scope_dir(MemoryScope::Global, Some("x")).is_err());
    }

    #[test]
    fn linked_scope_cannot_create_or_read_outside_the_vault() {
        let (dir, vault) = vault();
        let outside = dir.path().join("outside");
        fs::create_dir(&outside).unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(&outside, vault.root().join("workspaces")).unwrap();
        #[cfg(windows)]
        {
            // A directory junction also works on systems without symlink privileges.
            use std::os::windows::process::CommandExt;
            let result = std::process::Command::new("cmd.exe")
                .current_dir(dir.path())
                .args(["/D", "/C", "mklink", "/J", r"memory\workspaces", "outside"])
                .creation_flags(0x08000000)
                .output()
                .unwrap();
            assert!(result.status.success(), "{result:?}");
        }
        let note = metadata(
            MemoryScope::Workspace,
            Some("work"),
            MemoryType::User,
            "entry",
            "title",
            1,
        );
        assert!(matches!(
            vault.save(&note, "body", None),
            Err(VaultError::InvalidPath(_))
        ));
        assert!(matches!(
            vault.rebuild_index(note.scope, Some("work"), 1),
            Err(VaultError::InvalidPath(_))
        ));
        assert!(vault.scan_memory_headers(note.scope, Some("work")).is_err());
        assert!(
            vault
                .load(note.scope, Some("work"), note.memory_type, &note.id)
                .is_err()
        );
        assert!(
            vault
                .delete(note.scope, Some("work"), note.memory_type, &note.id, None)
                .is_err()
        );
        assert_eq!(fs::read_dir(outside).unwrap().count(), 0);
    }

    #[test]
    fn frontmatter_round_trip_preserves_unicode_and_lists() {
        let (_dir, vault) = vault();
        let mut note = metadata(
            MemoryScope::Workspace,
            Some("中文工作区"),
            MemoryType::Project,
            "中文条目",
            "标题含中文",
            100,
        );
        note.title = r#"标题: "引用" # --- [a] \ *name"#.to_owned();
        note.tags = vec!["一个".to_owned(), "two: three".to_owned()];
        note.source_refs = vec!["来源 A".to_owned()];
        note.staleness_days = Some(3);
        let front = serialize_frontmatter(&note).unwrap();
        assert_eq!(
            front,
            serialize_frontmatter(&parse_note(&front).unwrap().0).unwrap()
        );
        let saved = vault.save(&note, "第一行\r\n第二行", None).expect("save");
        let loaded = vault
            .load(
                MemoryScope::Workspace,
                Some("中文工作区"),
                MemoryType::Project,
                "中文条目",
            )
            .expect("load");
        assert_eq!(loaded.metadata, note);
        assert_eq!(loaded.body, "第一行\n第二行");
        assert_eq!(loaded.etag, saved.etag);
    }

    #[test]
    fn frontmatter_rejects_injection_and_invalid_fields() {
        let mut note = metadata(
            MemoryScope::Global,
            None,
            MemoryType::User,
            "entry",
            "title",
            1,
        );
        let front = serialize_frontmatter(&note).unwrap();
        for bad in [
            front.replace("title:", "id: \"other\"\ntitle:"),
            front.replace("title:", "extra: true\ntitle:"),
            front.replace("\"title\"", "\"title\\n---\""),
            front.replace("\"title\"", "unquoted"),
            front.replace("updated_at_ms: 1", "updated_at_ms: -1"),
            front.replace("tags: [", "tags: [0,"),
            front.trim_end_matches("---").to_owned(),
            "no header".to_owned(),
        ] {
            assert!(matches!(parse_note(&bad), Err(VaultError::Frontmatter(_))));
        }
        note.tags.push("break\u{2029}here".into());
        assert!(serialize_frontmatter(&note).is_err());
        note.tags.clear();
        note.source_refs.push("bad\rref".into());
        assert!(serialize_frontmatter(&note).is_err());
        note.source_refs.clear();
        note.title = "line\n---".into();
        assert!(serialize_frontmatter(&note).is_err());
    }

    #[test]
    fn index_rejects_the_201st_note_without_changing_the_scope() {
        let (_dir, vault) = vault();
        let mut note = metadata(
            MemoryScope::Global,
            None,
            MemoryType::Reference,
            "entry",
            "short",
            1,
        );
        let dir = vault.root().join("global/reference");
        fs::create_dir_all(&dir).unwrap();
        for i in 0..INDEX_MAX_LINES {
            note.id = format!("n{i:03}");
            fs::write(
                dir.join(format!("{}.md", note.id)),
                serialize_frontmatter(&note).unwrap(),
            )
            .unwrap();
        }
        let index = vault.rebuild_index(note.scope, None, 1).unwrap();
        let before = fs::read_to_string(&index).unwrap();
        assert_eq!(before.lines().count(), INDEX_MAX_LINES);
        assert!(before.len() <= INDEX_MAX_BYTES);
        note.id = "overflow".into();
        let error = vault.save(&note, "body", None).unwrap_err();
        assert!(matches!(error, VaultError::IndexLimit { lines: 201, .. }));
        assert!(!dir.join("overflow.md").exists());
        assert_eq!(fs::read_to_string(&index).unwrap(), before);
        // A malformed 201st file must not be opened by the phase-one scan.
        fs::write(dir.join("z.md"), [0xff]).unwrap();
        let headers = vault.scan_memory_headers(note.scope, None).unwrap();
        assert_eq!(headers.len(), HEADER_SCAN_FILES);
        assert_eq!(headers.last().unwrap().metadata.id, "n199");
    }

    #[test]
    fn index_counts_utf8_bytes_and_rolls_back_an_oversized_update() {
        let (_dir, vault) = vault();
        let mut note = metadata(
            MemoryScope::Shared,
            None,
            MemoryType::Feedback,
            "entry",
            "",
            1,
        );
        let saved = vault.save(&note, "original", None).unwrap();
        let index = vault.root().join("shared/MEMORY.md");
        let available = INDEX_MAX_BYTES - fs::read(&index).unwrap().len();
        note.title = "文".repeat(available / 3) + &"a".repeat(available % 3);
        let full = vault.save(&note, "fits", Some(&saved.etag)).unwrap();
        let before = fs::read_to_string(&index).unwrap();
        assert_eq!(before.len(), INDEX_MAX_BYTES);
        note.title.push('文');
        let error = vault.save(&note, "too long", Some(&full.etag)).unwrap_err();
        assert!(matches!(
            error,
            VaultError::IndexLimit {
                lines: 1,
                bytes: 25_003
            }
        ));
        assert_eq!(fs::read_to_string(index).unwrap(), before);
        assert_eq!(
            vault
                .load(note.scope, None, note.memory_type, &note.id)
                .unwrap(),
            full
        );
    }

    #[test]
    fn scan_stops_at_the_delimiter_or_the_thirtieth_line() {
        let (_dir, vault) = vault();
        let note = metadata(
            MemoryScope::Global,
            None,
            MemoryType::User,
            "MEMORY",
            "title",
            1,
        );
        let saved = vault.save(&note, "body", None).unwrap();
        let front = serialize_frontmatter(&note).unwrap();
        let pad = HEADER_SCAN_LINES - front.lines().count();
        for extra in [0, 1] {
            let padded = front.replacen(
                "---\n",
                &format!("---\n{}", "# comment\n".repeat(pad + extra)),
                1,
            );
            assert_eq!(padded.lines().count(), HEADER_SCAN_LINES + extra);
            fs::write(&saved.path, padded).unwrap();
            let result = vault.scan_memory_headers(note.scope, None);
            if extra == 0 {
                assert_eq!(result.unwrap()[0].metadata, note);
            } else {
                assert!(result.unwrap().is_empty());
            }
        }
        // Neither a long body nor a decoding error after the delimiter belongs to phase one.
        let mut bytes = format!("{front}\n").into_bytes();
        bytes.push(0xff);
        fs::write(&saved.path, bytes).unwrap();
        assert_eq!(
            vault.scan_memory_headers(note.scope, None).unwrap().len(),
            1
        );
        assert!(
            vault
                .load(note.scope, None, note.memory_type, &note.id)
                .is_err()
        );
    }

    #[test]
    fn staleness_uses_the_updated_time_at_the_exact_day_boundary() {
        let (_dir, vault) = vault();
        let mut note = metadata(
            MemoryScope::Global,
            None,
            MemoryType::User,
            "stale",
            "old",
            1,
        );
        note.updated_at_ms = 10 * DAY_MS;
        note.staleness_days = Some(2);
        vault.save(&note, "body", None).unwrap();
        for (now, days, stale) in [
            (1, 0, false),
            (12 * DAY_MS - 1, 1, false),
            (12 * DAY_MS, 2, true),
        ] {
            let headers = vault.scan_memory_headers_at(note.scope, None, now).unwrap();
            let header = &headers[0];
            assert_eq!(header.age_days, days);
            assert_eq!(header.is_stale, stale);
            assert_eq!(header.staleness_notice.is_some(), stale);
            let index = vault.rebuild_index(note.scope, None, now).unwrap();
            assert_eq!(
                fs::read_to_string(index).unwrap().contains(" | stale"),
                stale
            );
        }
        note.staleness_days = None;
        assert_eq!(stale_state(&note, 12 * DAY_MS), (2, false, None));
        note.staleness_days = Some(0);
        assert!(!stale_state(&note, 1).1);
        assert!(stale_state(&note, note.updated_at_ms).1);
    }

    #[test]
    fn etag_precondition_blocks_silent_overwrite() {
        let (_dir, vault) = vault();
        let note = metadata(
            MemoryScope::Global,
            None,
            MemoryType::User,
            "etag",
            "etag",
            1,
        );
        let saved = vault.save(&note, "one", None).expect("save");
        let updated = vault.save(&note, "two", Some(&saved.etag)).expect("update");
        assert_ne!(saved.etag, updated.etag);
        let error = vault
            .save(&note, "three", Some(&saved.etag))
            .expect_err("conflict");
        assert!(matches!(error, VaultError::Conflict { .. }));
        assert_eq!(error.status_code(), 412);
    }

    #[test]
    fn if_match_normalizes_newlines_and_handles_missing_and_deleted_notes() {
        let (_dir, vault) = vault();
        let note = metadata(
            MemoryScope::Global,
            None,
            MemoryType::User,
            "line",
            "title",
            1,
        );
        let saved = vault.save(&note, "one\r\ntwo\rthree", None).unwrap();
        assert_eq!(saved.body, "one\ntwo\nthree");
        let crlf = fs::read_to_string(&saved.path)
            .unwrap()
            .replace('\n', "\r\n");
        fs::write(&saved.path, &crlf).unwrap();
        assert_eq!(etag_for_content(&crlf), saved.etag);
        assert_eq!(
            vault
                .load(note.scope, None, note.memory_type, &note.id)
                .unwrap(),
            saved
        );
        let updated = vault.save(&note, "new", Some(&saved.etag)).unwrap();
        let remove =
            |expected| vault.delete(note.scope, None, note.memory_type, &note.id, expected);
        assert!(matches!(
            remove(Some(&saved.etag)),
            Err(VaultError::Conflict { .. })
        ));
        assert!(updated.path.exists());
        assert_eq!(
            remove(Some(&updated.etag)).unwrap().removed_etag,
            updated.etag
        );
        assert!(matches!(remove(None), Err(VaultError::NotFound(_))));
        for error in [
            remove(Some(&updated.etag)).unwrap_err(),
            vault.save(&note, "old", Some(&updated.etag)).unwrap_err(),
        ] {
            assert!(matches!(error, VaultError::Conflict { actual: None, .. }));
            assert_eq!(error.status_code(), 412);
        }
        assert!(!saved.path.exists());
    }

    #[test]
    fn concurrent_if_match_allows_only_one_writer() {
        use std::sync::Barrier;
        let (_dir, vault) = vault();
        let note = metadata(
            MemoryScope::Agent,
            Some("work"),
            MemoryType::Project,
            "item",
            "title",
            1,
        );
        let first = vault.save(&note, "original", None).unwrap();
        let barrier = Barrier::new(2);
        let results = std::thread::scope(|threads| {
            let write = |body| {
                let other = MemoryVault::new(vault.root()).unwrap();
                barrier.wait();
                other.save(&note, body, Some(&first.etag))
            };
            let left = threads.spawn(move || write("left"));
            let right = threads.spawn(move || write("right"));
            [left.join().unwrap(), right.join().unwrap()]
        });
        assert_eq!(results.iter().filter(|r| r.is_ok()).count(), 1);
        let winner = vault
            .load(note.scope, Some("work"), note.memory_type, &note.id)
            .unwrap();
        for result in results {
            match result {
                Ok(saved) => assert_eq!(winner, saved),
                Err(VaultError::Conflict { actual, .. }) => {
                    assert_eq!(actual.as_ref(), Some(&winner.etag))
                }
                Err(error) => panic!("{error}"),
            }
        }
    }

    #[test]
    fn failed_replacement_cleans_up_and_failed_index_restores_note() {
        let (_dir, vault) = vault();
        let note = metadata(
            MemoryScope::Global,
            None,
            MemoryType::User,
            "item",
            "title",
            1,
        );
        let saved = vault.save(&note, "original", None).unwrap();
        let scope = vault.root().join("global");
        let index = scope.join("MEMORY.md");
        fs::remove_file(&index).unwrap();
        fs::create_dir(&index).unwrap();
        assert!(matches!(
            vault.delete(note.scope, None, note.memory_type, &note.id, None),
            Err(VaultError::Io(_))
        ));
        assert_eq!(
            vault
                .load(note.scope, None, note.memory_type, &note.id)
                .unwrap(),
            saved
        );
        assert!(index.is_dir());
        assert_eq!(fs::read_dir(scope).unwrap().count(), 2);
    }

    #[test]
    fn dry_run_without_a_scope_does_not_create_any_files() {
        let (_dir, vault) = vault();
        let plan = vault
            .consolidate(MemoryScope::Agent, Some("unused"), true)
            .unwrap();
        assert_eq!(plan.scanned, 0);
        assert!(plan.actions.is_empty());
        assert!(!plan.rewritten_index);
        assert_eq!(fs::read_dir(vault.root()).unwrap().count(), 0);
    }

    #[test]
    fn consolidate_dry_run_is_read_only_and_real_run_removes_duplicate() {
        let (_dir, vault) = vault();
        let first = metadata(
            MemoryScope::Global,
            None,
            MemoryType::Project,
            "first",
            "same title",
            1,
        );
        let second = metadata(
            MemoryScope::Global,
            None,
            MemoryType::Project,
            "second",
            "same   title",
            1,
        );
        let a = vault.save(&first, "one", None).expect("save");
        let b = vault.save(&second, "one", None).expect("save");
        let mut third = first.clone();
        third.id = "third".into();
        let c = vault.save(&third, "two", None).unwrap();
        let mut fourth = first.clone();
        fourth.id = "fourth".into();
        fourth.source_refs.push("other-source".into());
        let d = vault.save(&fourth, "one", None).unwrap();
        let index_path = vault.root().join("global/MEMORY.md");
        let snapshot = || {
            [&index_path, &a.path, &b.path, &c.path, &d.path].map(|path| {
                (
                    fs::read(path).unwrap(),
                    fs::metadata(path).unwrap().modified().unwrap(),
                )
            })
        };
        let before = snapshot();
        let report = vault
            .consolidate(MemoryScope::Global, None, true)
            .expect("dry run");
        assert!(report.dry_run);
        assert_eq!(report.removed, 0);
        assert_eq!(report.duplicate_groups, 1);
        assert!(!report.rewritten_index);
        assert_eq!(report.actions.len(), 1);
        assert_eq!(snapshot(), before);
        let report = vault
            .consolidate(MemoryScope::Global, None, false)
            .expect("run");
        assert_eq!(report.removed, 1);
        assert!(a.path.exists());
        assert_eq!(
            vault
                .load(third.scope, None, third.memory_type, &third.id)
                .unwrap(),
            c
        );
        assert_eq!(
            vault
                .load(fourth.scope, None, fourth.memory_type, &fourth.id)
                .unwrap(),
            d
        );
        assert!(
            vault
                .load(MemoryScope::Global, None, MemoryType::Project, "second")
                .is_err()
        );
    }

    #[test]
    fn consolidate_restores_all_duplicates_if_index_replacement_fails() {
        let (_dir, vault) = vault();
        let copies = ["a", "b", "c"].map(|id| {
            let note = metadata(MemoryScope::Global, None, MemoryType::User, id, "same", 1);
            vault.save(&note, "body", None).unwrap()
        });
        let index = vault.root().join("global/MEMORY.md");
        fs::remove_file(&index).unwrap();
        fs::create_dir(&index).unwrap();
        assert!(matches!(
            vault.consolidate(MemoryScope::Global, None, false),
            Err(VaultError::Io(_))
        ));
        for copy in copies {
            assert_eq!(
                vault
                    .load(
                        MemoryScope::Global,
                        None,
                        MemoryType::User,
                        &copy.metadata.id
                    )
                    .unwrap(),
                copy
            );
        }
    }

    #[test]
    fn delete_is_non_cascading() {
        let (_dir, vault) = vault();
        let note = metadata(
            MemoryScope::Workspace,
            Some("work"),
            MemoryType::User,
            "delete-me",
            "delete",
            1,
        );
        let saved = vault.save(&note, "body", None).expect("save");
        let mut related = note.clone();
        related.id = "keep".to_owned();
        related.source_refs.push(note.id.clone());
        let kept = vault.save(&related, "related", None).unwrap();
        let mut other = note.clone();
        other.scope_key = Some("another".into());
        let separate = vault.save(&other, "separate", None).unwrap();
        let other_index = vault.root().join("workspaces/another/MEMORY.md");
        let before = fs::read(&other_index).unwrap();
        let result = vault
            .delete(
                MemoryScope::Workspace,
                Some("work"),
                MemoryType::User,
                "delete-me",
                Some(&saved.etag),
            )
            .expect("delete");
        assert!(!result.propagates_remote);
        assert!(!vault.root().join("global").exists());
        assert_eq!(saved.etag, result.removed_etag);
        assert_eq!(
            vault
                .load(note.scope, Some("work"), note.memory_type, &related.id)
                .unwrap(),
            kept
        );
        assert_eq!(
            vault
                .load(note.scope, Some("another"), note.memory_type, &note.id)
                .unwrap(),
            separate
        );
        assert_eq!(fs::read(other_index).unwrap(), before);
        let current = fs::read_to_string(vault.root().join("workspaces/work/MEMORY.md")).unwrap();
        assert!(current.contains("user/keep.md"));
        assert!(!current.contains("delete-me"));
        assert!(
            vault
                .load(
                    MemoryScope::Workspace,
                    Some("work"),
                    MemoryType::User,
                    "delete-me"
                )
                .is_err()
        );
    }

    #[test]
    fn secret_policy_keeps_plain_marker_path_available() {
        assert!(!scan_for_secrets("example_marker"));
        assert_eq!(
            SecretPolicy::Reject
                .apply("example_marker")
                .expect("policy"),
            "example_marker"
        );
        assert_eq!(
            SecretPolicy::Redact
                .apply("example_marker")
                .expect("policy"),
            "example_marker"
        );
    }

    #[test]
    fn shared_policy_rejects_or_redacts_plain_words_in_body_and_metadata() {
        fn replace_word(input: &str) -> Cow<'_, str> {
            Cow::Owned(input.replace("violet", "flower"))
        }
        let (_dir, mut vault) = vault();
        assert_eq!(vault.secret_policy, SecretPolicy::Reject);
        let mut note = metadata(
            MemoryScope::Shared,
            None,
            MemoryType::User,
            "garden",
            "title",
            1,
        );
        assert!(matches!(
            vault
                .secret_policy
                .prepare_note(&note, "violet", replace_word),
            Err(VaultError::SecretDetected)
        ));
        note.title = "a violet".into();
        note.tags.push("violet".into());
        note.source_refs.push("violet garden".into());
        assert!(matches!(
            vault
                .secret_policy
                .prepare_note(&note, "plain", replace_word),
            Err(VaultError::SecretDetected)
        ));
        assert_eq!(fs::read_dir(vault.root()).unwrap().count(), 0);
        vault.set_secret_policy(SecretPolicy::Redact);
        let clean = vault
            .secret_policy
            .prepare_note(&note, "violet", replace_word)
            .unwrap();
        assert_eq!(clean.metadata.title, "a flower");
        assert_eq!(clean.metadata.tags.last().unwrap(), "flower");
        assert_eq!(clean.metadata.source_refs.last().unwrap(), "flower garden");
        assert_eq!(clean.body, "flower");
        let saved = vault.save_note(&clean, None).unwrap();
        for path in [saved.path, vault.root().join("shared/MEMORY.md")] {
            let text = fs::read_to_string(path).unwrap();
            assert!(text.contains("flower"));
            assert!(!text.contains("violet"));
        }
        note.id = "violet".into();
        assert!(matches!(
            vault
                .secret_policy
                .prepare_note(&note, "plain", replace_word),
            Err(VaultError::SecretDetected)
        ));
        note.id = "garden".into();
        note.scope = MemoryScope::Agent;
        note.scope_key = Some("violet".into());
        assert!(matches!(
            vault
                .secret_policy
                .prepare_note(&note, "plain", replace_word),
            Err(VaultError::SecretDetected)
        ));
    }

    #[test]
    fn sha256_etag_is_deterministic() {
        let expected = [
            0xba7816bfu32,
            0x8f01cfea,
            0x414140de,
            0x5dae2223,
            0xb00361a3,
            0x96177a9c,
            0xb410ff61,
            0xf20015ad,
        ]
        .map(|word| format!("{word:08x}"))
        .join("");
        assert_eq!(etag_for_content("abc"), format!("sha256:{expected}"));
    }
}
