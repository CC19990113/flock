//! Explicit review for divergent, published workspace notes. Revision files
//! live outside the four indexed scope trees and are never Markdown inputs.
use super::*;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReviewRequest {
    pub workspace: String,
    pub action: Action,
    pub id: Option<String>,
    pub revision: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Action {
    Preview,
    Archive,
    Restore,
}

#[derive(Serialize)]
pub struct ReviewReport {
    pub etag: String,
    conflicts: Vec<Vec<VaultNote>>,
    archived: Vec<VaultNote>,
    pub warnings: Vec<String>,
}

pub(super) enum Revision<'a> {
    ImportReceipt(PathBuf, Option<String>, Option<String>),
    Archive(&'a VaultNote),
    Restore(&'a VaultNote, &'a str),
}

fn directory(root: &FsPath, workspace: &str) -> PathBuf {
    root.join(".archive")
        .join(blake3::hash(workspace.as_bytes()).to_hex().as_str())
}

// A colon selects an NTFS alternate data stream. Preserve existing Unix
// archives and the public ETag format while keeping Windows files enumerable.
pub(super) const ARCHIVE_PREFIX: &str = if cfg!(windows) { "sha256-" } else { "sha256:" };

pub(super) fn path(root: &FsPath, note: &VaultNote) -> PathBuf {
    let digest = note.etag.trim_start_matches("sha256:");
    directory(root, note.workspace.as_deref().expect("workspace revision"))
        .join(format!("{ARCHIVE_PREFIX}{digest}.snapshot"))
}

// These keys suggest comparisons and task matches. Never use them for merging, deduplication
// or automatic supersession. Keep command examples out of tool-choice groups.
pub(super) fn rule_topic(content: &str) -> Option<String> {
    let content = content.trim();
    if content.len() > 1280 || content.contains(['\n', '\r']) || content.chars().count() > 320 {
        return None;
    }
    let lower = content
        .trim_end_matches(['。', '.', '!', '！'])
        .to_ascii_lowercase();
    let text = lower.trim_end();
    let decision = ["安装依赖", " to install dependencies", " for dependencies"]
        .iter()
        .find_map(|ending| text.strip_suffix(ending))
        .unwrap_or(text)
        .trim_end();
    let prefix = decision.trim_end_matches(|c: char| c.is_ascii_alphanumeric());
    let choice = &decision[prefix.len()..];
    let prefix = prefix.trim_end();
    if ["用", "改为", "选定", "switch to"]
        .iter()
        .any(|s| prefix.ends_with(s))
        || (prefix.contains("switch from ") && prefix.ends_with(" to"))
        || matches!(
            prefix.split_whitespace().next_back(),
            Some("use" | "prefer")
        )
    {
        match choice {
            "npm" | "pnpm" | "yarn" | "bun" => return Some("package_manager".into()),
            "sqlite" | "postgres" | "postgresql" | "mysql" | "mariadb" => {
                return Some("database".into());
            }
            _ => (),
        }
    }
    if (["中文", "英文", "英语", "汉语"]
        .iter()
        .any(|s| text.contains(s))
        && ["回复", "回答", "答复"].iter().any(|s| text.contains(s)))
        || ["reply in ", "respond in ", "answer in "].iter().any(|s| {
            text.split_once(s).is_some_and(|(_, rest)| {
                matches!(
                    rest.split_whitespace().next(),
                    Some("english" | "chinese" | "mandarin")
                )
            })
        })
    {
        return Some("reply_language".into());
    }
    // Match the same action with an explicit positive or negative directive.
    let action = ["以后", "今后", "从现在起", "always ", "never "]
        .iter()
        .find_map(|prefix| text.strip_prefix(prefix))?
        .trim_start_matches(['，', ',', ' ']);
    let action = ["不要再", "不要", "不再", "禁止", "必须", "别", "do not "]
        .iter()
        .find_map(|prefix| action.strip_prefix(prefix))
        .unwrap_or(action)
        .trim();
    (action.chars().count() >= 2).then(|| format!("action:{action}"))
}

pub(super) fn published_topic(note: &VaultNote, workspace: &str) -> Option<String> {
    if note.workspace.as_deref() != Some(workspace) || note.draft || note.kind == "reference" {
        return None;
    }
    rule_topic(&note.content)
}

fn groups<'a>(notes: &'a Notes, workspace: &str) -> Vec<Vec<&'a VaultNote>> {
    let mut grouped = BTreeMap::new();
    let mut topics = BTreeMap::new();
    for note in sorted(notes) {
        if let Some(topic) = published_topic(note, workspace) {
            topics.entry(topic).or_insert_with(Vec::new).push(note);
        }
        if note.workspace.as_deref() == Some(workspace)
            && !note.draft
            && !note.title.trim().is_empty()
        {
            grouped
                .entry((&note.kind, note.title.trim()))
                .or_insert_with(Vec::new)
                .push(note);
        }
    }
    let mut seen = BTreeSet::new();
    grouped
        .into_values()
        .chain(topics.into_values())
        .filter(|group| group.iter().any(|note| note.content != group[0].content))
        .filter(|group| seen.insert(group.iter().map(|n| &n.id).collect::<Vec<_>>()))
        .collect()
}

pub(super) struct ArchiveEntry<'a> {
    root: &'a FsPath,
    workspace: &'a str,
    file: &'a FsPath,
    raw: &'a [u8],
}

impl ArchiveEntry<'_> {
    pub(super) fn parse(&self, now: i64) -> Result<VaultNote> {
        let text = std::str::from_utf8(self.raw)
            .map_err(|_| MemoryError::conflict("invalid archive text"))?;
        let n = VaultNote::parse(text, now)?;
        if n.draft
            || n.workspace.as_deref() != Some(self.workspace)
            || self.file != path(self.root, &n)
        {
            return Err(MemoryError::conflict("invalid workspace revision"));
        }
        Ok(n)
    }

    // Include the location, not just the contents. A valid revision moved
    // into a different workspace or renamed must be checked again.
    pub(super) fn fingerprint(&self) -> [u8; 32] {
        *blake3::Hasher::new()
            .update(self.workspace.as_bytes())
            .update(b"\0")
            .update(self.file.as_os_str().as_encoded_bytes())
            .update(b"\0")
            .update(self.raw)
            .finalize()
            .as_bytes()
    }
}

pub(super) fn visit_archive(
    root: &FsPath,
    workspace: &str,
    mut visit: impl FnMut(ArchiveEntry<'_>) -> Result<()>,
) -> Result<()> {
    let dir = directory(root, workspace);
    check_path(root, &dir)?;
    if directory_exists(&dir)? {
        for entry in fs::read_dir(&dir)? {
            let file = entry?.path();
            if file.extension().is_none_or(|ext| ext != "snapshot") {
                continue;
            }
            if !metadata(&file)?.is_some_and(|m| m.is_file()) {
                return Err(MemoryError::conflict("invalid workspace archive file"));
            }
            let raw = read_vault_file(root, &file)?;
            visit(ArchiveEntry {
                root,
                workspace,
                file: &file,
                raw: &raw,
            })?;
        }
    }
    Ok(())
}

fn archived(root: &FsPath, workspace: &str, now: i64) -> Result<Vec<VaultNote>> {
    let mut notes = Vec::new();
    visit_archive(root, workspace, |entry| {
        notes.push(entry.parse(now)?);
        Ok(())
    })?;
    Ok(notes)
}

impl VaultStore {
    fn review_report(
        &self,
        image: &Image,
        workspace: &str,
        mut archived: Vec<VaultNote>,
    ) -> ReviewReport {
        archived.sort_by(|a, b| b.updated_at.cmp(&a.updated_at).then(a.etag.cmp(&b.etag)));
        let versions: Vec<_> = archived.iter().map(|n| &n.etag).collect();
        let groups = groups(&image.notes, workspace);
        let compared: Vec<_> = groups
            .iter()
            .map(|g| g.iter().map(|n| &n.id).collect::<Vec<_>>())
            .collect();
        let manifest = json!([workspace, image.etag(&self.root), versions, compared]);
        let conflicts = groups
            .into_iter()
            .map(|group| group.into_iter().cloned().collect())
            .collect();
        ReviewReport {
            etag: blake3::hash(manifest.to_string().as_bytes())
                .to_hex()
                .to_string(),
            conflicts,
            archived,
            warnings: image.warnings.clone(),
        }
    }

    pub fn review_conflicts(
        &self,
        mut req: ReviewRequest,
        condition: Option<&str>,
    ) -> Result<ReviewReport> {
        if let Some(key) = vault::project_id(&req.workspace) {
            req.workspace = key;
        }
        component(&req.workspace, "workspace")?;
        let workspace = req.workspace.as_str();
        if matches!(req.action, Action::Preview) {
            if req.id.is_some() || req.revision.is_some() || condition.is_some() {
                return Err(MemoryError::bad("preview takes only a workspace"));
            }
            return self.with_image(false, |image| {
                Ok(self.review_report(
                    &image,
                    workspace,
                    archived(&self.root, workspace, image.scanned_at)?,
                ))
            });
        }
        let expected = IfMatch::parse(condition.ok_or_else(|| {
            MemoryError::new(
                StatusCode::PRECONDITION_REQUIRED,
                "preview and pass its ETag in If-Match",
            )
        })?)?;
        let mut vector_delete_keys = Vec::new();
        let mut report = self.with_image(true, |old| {
            let history = archived(&self.root, workspace, old.scanned_at)?;
            let current = self.review_report(&old, workspace, history);
            if !matches!(expected, IfMatch::Tags(tags) if tags.as_slice() == [current.etag.as_str()]) {
                return Err(MemoryError::new(
                    StatusCode::PRECONDITION_FAILED,
                    "conflict preview changed",
                ));
            }
            let mut notes = old.notes.clone();
            let mut survivors = Vec::new();
            let mut remaining = current.archived;
            let restored;
            let raw;
            let revision = match (&req.action, req.id.as_deref(), req.revision.as_deref()) {
                (Action::Archive, Some(id), None) => {
                    let group = current.conflicts.iter()
                        .find(|g| g.iter().any(|n| n.id == id))
                        .ok_or_else(|| MemoryError::conflict("note is not in a conflict"))?;
                    let note = group.iter().find(|n| n.id == id).unwrap();
                    survivors.extend(group.iter().filter(|n| n.id != id));
                    vector_delete_keys.push(note.key());
                    notes.remove(&note.key());
                    remaining.push(note.clone());
                    Revision::Archive(note)
                }
                (Action::Restore, None, Some(version)) => {
                    let index = remaining.iter().position(|n| n.etag == version)
                        .ok_or_else(|| MemoryError::conflict("unknown workspace revision"))?;
                    restored = remaining.swap_remove(index);
                    let note = &restored;
                    if notes.insert(note.key(), note.clone()).is_some() {
                        return Err(MemoryError::conflict("note id already in use"));
                    }
                    old.check_aliases(&notes)?;
                    // Reapply today's write policy, retaining the original bytes.
                    note.render()?;
                    raw = String::from_utf8(read_vault_file(&self.root, &path(&self.root, note))?)
                        .map_err(|_| MemoryError::conflict("invalid archive text"))?;
                    if vault::etag_for_content(&raw) != note.etag || vault::scan_for_secrets(&raw) {
                        return Err(MemoryError::conflict("revision changed or unsafe"));
                    }
                    Revision::Restore(note, &raw)
                }
                _ => return Err(MemoryError::bad("archive requires id, restore requires revision")),
            };
            let indexes = self.indexes(&old, &notes, false)?;
            let next = Image {
                notes,
                indexes,
                scanned_at: old.scanned_at,
                warnings: old.warnings.clone(),
                ..Default::default()
            };
            let result = self.review_report(&next, workspace, remaining);
            self.save(&old, &next.notes, next.indexes, survivors, &[revision])?;
            Ok(result)
        })?;
        self.delete_note_vectors(vector_delete_keys);
        self.sync_after_publish(&mut report.warnings);
        Ok(report)
    }
}

pub(super) async fn handler(
    State(state): State<Arc<MemoryState>>,
    headers: HeaderMap,
    payload: Payload<ReviewRequest>,
) -> Result<Response> {
    let Json(req) = payload.map_err(invalid_json)?;
    let tag = condition(&headers)?;
    let store_state = Arc::clone(&state);
    let report =
        blocking(move || VaultStore::from_state(&store_state).review_conflicts(req, tag.as_deref()))
            .await?;
    let notes = report
        .conflicts
        .iter()
        .flatten()
        .map(|note| refiner::RefineNote {
            id: note.id.clone(),
            content: note.content.clone(),
        })
        .collect();
    let outcome = super::refiner_for(&state)
        .refine_conflicts(
            &refiner::ConflictsRefineInput { notes },
            refiner::ConflictAdviceResponse::default,
        )
        .await;
    let mut body = serde_json::to_value(&report)
        .map_err(|_| MemoryError::internal("could not serialize conflict report"))?;
    if let Some(advisory) = super::keep_refiner_advisory(outcome) {
        body["refiner"] = serde_json::to_value(advisory)
            .map_err(|_| MemoryError::internal("could not serialize refiner advice"))?;
    }
    Ok(tagged(&report.etag, &body))
}
