//! Reviewable OpenViking import from a local, explicitly mapped export bundle.
use super::*;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Bundle {
    version: u8,
    notes: Vec<SourceNote>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SourceNote {
    uri: String,
    project_path: Option<String>,
    agent: Option<String>,
    kind: String,
    title: String,
    content: String,
    created_at_ms: u64,
    updated_at_ms: u64,
}

pub enum ImportAction<'a> {
    Preview,
    Compare,
    Apply(&'a str),
    Publish(&'a str),
    Rollback(&'a str),
}
const MAX_BUNDLE: u64 = 64 * 1024 * 1024;

impl VaultStore {
    pub fn import_viking(
        &self,
        path: &FsPath,
        action: ImportAction<'_>,
    ) -> Result<serde_json::Value> {
        if !metadata(path)?.is_some_and(|m| m.is_file() && m.len() <= MAX_BUNDLE) {
            return Err(MemoryError::bad(
                "expected OpenViking bundle file up to 64 MiB",
            ));
        }
        let mut bytes = Vec::new();
        fs::File::open(path)?
            .take(MAX_BUNDLE + 1)
            .read_to_end(&mut bytes)?;
        if bytes.len() as u64 > MAX_BUNDLE {
            return Err(MemoryError::bad("OpenViking bundle too large"));
        }
        let bundle: Bundle = serde_json::from_slice(&bytes).map_err(|e| {
            MemoryError::bad(format!(
                "invalid OpenViking bundle at line {} column {}",
                e.line(),
                e.column()
            ))
        })?;
        if bundle.version != 1 || bundle.notes.is_empty() || bundle.notes.len() > 20000 {
            return Err(MemoryError::bad(
                "expected version 1 bundle of 1 to 20,000 notes",
            ));
        }
        let manifest = vault::etag_for_content(
            &json!([
                "openviking-import-v1",
                blake3::hash(&bytes).to_hex().as_str(),
                self.root.to_string_lossy()
            ])
            .to_string(),
        );
        if let ImportAction::Apply(tag) | ImportAction::Publish(tag) | ImportAction::Rollback(tag) =
            &action
            && *tag != manifest
        {
            return Err(MemoryError::new(
                StatusCode::PRECONDITION_FAILED,
                "OpenViking bundle or destination changed since preview",
            ));
        }
        let mut incoming = Notes::new();
        let mut seen = BTreeSet::new();
        for source in bundle.notes {
            if !source.uri.starts_with("viking://")
                || source.uri.len() > 2048
                || source.uri.chars().any(char::is_control)
                || !source.uri.contains("/memories/")
                || !seen.insert(source.uri.clone())
            {
                return Err(MemoryError::bad("invalid or duplicate viking memory URI"));
            }
            if source.uri.starts_with("viking://agent/") && source.agent.is_none() {
                return Err(MemoryError::bad(
                    "agent memories require an explicit agent partition",
                ));
            }
            let (scope, workspace, agent) = match (source.project_path, source.agent) {
                (Some(path), None) => (
                    "workspace",
                    Some(
                        vault::project_id(&path)
                            .ok_or_else(|| MemoryError::bad("project_path must be absolute"))?,
                    ),
                    None,
                ),
                (None, Some(agent)) => ("agent", None, Some(agent)),
                (None, None) => ("global", None, None),
                _ => {
                    return Err(MemoryError::bad(
                        "select exactly one project or agent partition",
                    ));
                }
            };
            if source.content.trim().is_empty()
                || source.content.len() > 1024 * 1024
                || source.created_at_ms > source.updated_at_ms
                || source.updated_at_ms > i64::MAX as u64
            {
                return Err(MemoryError::bad(
                    "invalid OpenViking note size or timestamps",
                ));
            }
            let id = format!("ov-{}", blake3::hash(source.uri.as_bytes()).to_hex());
            validate_note(
                &id,
                scope,
                &source.kind,
                workspace.as_deref(),
                agent.as_deref(),
            )?;
            let mut note = VaultNote {
                id,
                scope: scope.into(),
                kind: source.kind,
                title: source.title,
                content: source.content,
                workspace,
                agent,
                tags: vec![],
                draft: true,
                updated_at: source.updated_at_ms as i64,
                created_at_ms: source.created_at_ms,
                source_refs: vec![source.uri],
                staleness_days: DEFAULT_STALENESS_DAYS,
                stale: false,
                etag: String::new(),
            };
            note.refresh()?;
            incoming.insert(note.key(), note);
        }
        let write = !matches!(action, ImportAction::Preview | ImportAction::Compare);
        let rollback = matches!(action, ImportAction::Rollback(_));
        let publish = matches!(action, ImportAction::Publish(_));
        let mut report = self.with_image(write, |image| {
            // Membership is persisted in the same atomic publish as the notes.
            // An equal ETag alone doesn't establish which batch created a note.
            let receipt = self
                .root
                .join(".imports")
                .join(format!("{}.json", &manifest[7..]));
            check_path(&self.root, &receipt)?;
            let before = if metadata(&receipt)?.is_some() {
                Some(read_vault_file(&self.root, &receipt)?)
            } else {
                None
            };
            let mut owned: BTreeMap<String, String> = match &before {
                Some(bytes) => serde_json::from_slice(bytes)
                    .map_err(|_| MemoryError::conflict("invalid import receipt"))?,
                None => BTreeMap::new(),
            };
            let mut next = image.notes.clone();
            let (mut insert, mut removed, mut unchanged) = (0, 0, 0);
            let (mut matched, mut missing, mut changed, mut published) = (0, 0, 0, 0);
            let mut targets = Vec::new();
            for (key, mut note) in incoming {
                let relative = note
                    .path(&self.root)
                    .strip_prefix(&self.root)
                    .unwrap()
                    .to_owned();
                let current = image.notes.get(&key);
                let owner = owned.get(&key);
                if current.is_some_and(|n| !n.draft) {
                    note.draft = false;
                    note.refresh()?;
                }
                let matches = current.is_some_and(|old| old.etag == note.etag);
                if matches {
                    matched += 1
                } else if current.is_none() {
                    missing += 1
                } else {
                    changed += 1
                }
                let status = match current {
                    _ if matches!(action, ImportAction::Compare) => {
                        if matches {
                            "matched"
                        } else if current.is_some() {
                            "changed"
                        } else {
                            "missing"
                        }
                    }
                    _ if rollback && owner.is_none() => {
                        unchanged += 1;
                        "unowned"
                    }
                    Some(_) if !matches || owner.is_some_and(|etag| etag != &note.etag) => {
                        return Err(MemoryError::conflict(
                            "import target has changed; existing note preserved",
                        ));
                    }
                    Some(_) if rollback => {
                        next.remove(&key);
                        removed += 1;
                        "remove"
                    }
                    Some(_) if publish && owner.is_some() && note.draft => {
                        if vault::scan_for_secrets(&note.content) {
                            return Err(MemoryError::conflict(
                                "review sensitive content before publishing",
                            ));
                        }
                        note.draft = false;
                        note.refresh()?;
                        owned.insert(key.clone(), note.etag.clone());
                        next.insert(key.clone(), note.clone());
                        published += 1;
                        "publish"
                    }
                    Some(_) => {
                        unchanged += 1;
                        "unchanged"
                    }
                    None if rollback => {
                        unchanged += 1;
                        "absent"
                    }
                    None if publish || owner.is_some() => {
                        return Err(MemoryError::conflict(
                            "previously imported note is missing; refusing to recreate it",
                        ));
                    }
                    None => {
                        insert += 1;
                        owned.insert(key.clone(), note.etag.clone());
                        next.insert(key.clone(), note.clone());
                        "insert"
                    }
                };
                targets.push(json!({
                    "uri": note.source_refs[0], "id": note.id, "etag": note.etag,
                    "path": relative, "action": status, "draft": note.draft,
                    "owned": owned.contains_key(&key)
                }));
            }
            image.check_aliases(&next)?;
            if write && (insert + published > 0 || (rollback && before.is_some())) {
                // Compact the derived index without consolidating note contents.
                let indexes = self.indexes(&image, &next, true)?;
                let updated = (!rollback).then(|| json!(owned).to_string());
                let revision = conflicts::Revision::ImportReceipt(
                    receipt,
                    before.as_deref().map(vault::etag_for_bytes),
                    updated,
                );
                self.save(&image, &next, indexes, [], &[revision])?;
            }
            Ok(json!({
                "etag": manifest, "preview": !write, "insert": insert, "matched": matched,
                "changed": changed, "missing": missing, "published": published,
                "unchanged": unchanged, "removed": removed, "targets": targets
            }))
        })?;
        if write {
            let mut warnings = vec![];
            self.sync_after_publish(&mut warnings);
            report["warnings"] = json!(warnings);
        }
        Ok(report)
    }
}
