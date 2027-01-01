//! Infer reviewable workspace notes from explicit requests in the local index.
//! Automatic capture writes unpublished drafts. Manual previews remain read-only.
use super::*;
use flock_sessiongraph::query::{self, LearningInput};

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LearningRequest {
    pub source_workspace: String,
    pub workspace: String,
    pub action: Action,
    pub id: Option<String>,
    pub replace_ids: Option<Vec<String>>,
    #[serde(alias = "maxTokens")]
    pub max_tokens: Option<usize>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Action {
    Preview,
    Approve,
    Replace,
    Dismiss,
}

#[derive(Serialize)]
pub struct Evidence {
    source: String,
    session_id: String,
    seq: i64,
}

#[derive(Serialize)]
pub struct Candidate {
    id: String,
    #[serde(rename = "type")]
    kind: MemoryType,
    content: String,
    evidence: Vec<Evidence>,
    #[serde(skip_serializing_if = "Option::is_none")]
    topic: Option<String>,
    startup: Startup,
    adaptive_startup: Startup,
}

#[derive(Serialize)]
#[serde(rename_all = "snake_case")]
enum Startup {
    Full,
    Partial,
    Omitted,
}

#[derive(Serialize)]
struct RelatedRule {
    #[serde(flatten)]
    note: VaultNote,
    source_refs: Vec<String>,
}

#[derive(Serialize)]
pub struct LearningReport {
    pub etag: String,
    candidates: Vec<Candidate>,
    related: BTreeMap<String, Vec<RelatedRule>>,
    scanned: usize,
    truncated: bool,
    published: Option<String>,
    replaced: Vec<String>,
    warnings: Vec<String>,
}

// Each forecast inserts one candidate into the same published notes. Only
// the cumulative bytes ahead of its insertion point affect its visibility.
struct StartupOrder<'a> {
    entries: Vec<(u8, &'a VaultNote, usize)>,
    limit: usize,
    budget: usize,
    adaptive: bool,
}

impl<'a> StartupOrder<'a> {
    fn new(selected: &[&'a VaultNote], limit: usize, budget: usize, adaptive: bool) -> Self {
        let mut entries: Vec<_> = selected
            .iter()
            .take(if adaptive { selected.len() } else { limit })
            .map(|&n| {
                let priority = if adaptive {
                    ContextBudget::Text(budget).rank(n)
                } else {
                    0
                };
                (priority, n, 0)
            })
            .collect();
        // When there is no pressure both orders fit in full. Otherwise this
        // is the same stable second pass as select_context.
        if adaptive {
            entries.sort_by_key(|&(priority, _, _)| priority);
        }
        entries.truncate(limit);
        let mut bytes = 0;
        for (_, note, end) in &mut entries {
            bytes += note.context_size();
            *end = bytes;
        }
        Self {
            entries,
            limit,
            budget,
            adaptive,
        }
    }

    fn visibility(&self, note: &VaultNote) -> Startup {
        let priority = if self.adaptive {
            ContextBudget::Text(self.budget).rank(note)
        } else {
            0
        };
        let rank = (priority, note.context_rank());
        let pos = self.entries.partition_point(|&(p, n, _)| {
            (p, n.context_rank())
                .cmp(&rank)
                .then_with(|| n.key().cmp(&note.key()))
                .is_lt()
        });
        let used = if pos == 0 { 0 } else { self.entries[pos - 1].2 };
        if pos >= self.limit || used >= self.budget {
            Startup::Omitted
        } else if note.context_size() > self.budget - used {
            Startup::Partial
        } else {
            Startup::Full
        }
    }
}

impl LearningReport {
    // Store each prior rule only once, even if many candidates concern it.
    fn compare(&mut self, notes: &Notes, workspace: &str) {
        self.related.clear();
        let topics: BTreeSet<_> = self
            .candidates
            .iter()
            .filter_map(|c| c.topic.as_deref())
            .collect();
        if topics.is_empty() {
            return;
        }
        for note in notes.values() {
            let Some(topic) = conflicts::published_topic(note, workspace) else {
                continue;
            };
            if topics.contains(topic.as_str()) {
                let mut note = note.clone();
                let source_refs = std::mem::take(&mut note.source_refs);
                self.related
                    .entry(topic)
                    .or_default()
                    .push(RelatedRule { note, source_refs });
            }
        }
    }

    // Simulate inserting each candidate independently for the unfiltered
    // workspace REST/CLI context. MCP has a different serialization budget.
    fn predict(&mut self, req: &LearningRequest, notes: &Notes, now: i64) -> Result<()> {
        self.compare(notes, &req.workspace);
        if self.candidates.is_empty() {
            return Ok(());
        }
        let query = ContextQuery {
            workspace: Some(req.workspace.clone()),
            ..Default::default()
        };
        let selected = context_notes_for(notes, &query, false);
        let budget = context_budget(req.max_tokens);
        let limit = checked_limit(None)?;
        let default = StartupOrder::new(&selected, limit, budget, false);
        let adaptive = StartupOrder::new(&selected, limit, budget, true);
        for c in &mut self.candidates {
            let note = c.as_note(&req.workspace, now, false)?;
            c.startup = default.visibility(&note);
            c.adaptive_startup = adaptive.visibility(&note);
        }
        Ok(())
    }

    fn version(&mut self, req: &LearningRequest, vault_etag: &str) {
        let manifest = json!([
            &req.source_workspace,
            &req.workspace,
            context_budget(req.max_tokens),
            vault_etag,
            &self.candidates,
            &self.related
        ]);
        self.etag = blake3::hash(manifest.to_string().as_bytes())
            .to_hex()
            .to_string();
    }
}

fn quoted_instruction(rest: &str) -> bool {
    let rest = rest
        .trim_start()
        .trim_start_matches([':', '：'])
        .trim_start();
    // Keep the existing guard for an opening quote, even if it never closes.
    // Embedded quotes around a term in a real conditional rule are fine.
    [
        ('`', '`'),
        ('“', '”'),
        ('「', '」'),
        ('『', '』'),
        ('"', '"'),
        ('‘', '’'),
        ('\'', '\''),
    ]
    .into_iter()
    .any(|(open, close)| {
        rest.split_once(open).is_some_and(|(intro, body)| {
            let intro = intro.trim_end_matches([' ', ':', '：']);
            intro.is_empty()
                || (body.contains(close)
                    && ["说", "说过", "写道", "表示", "转述", " said"]
                        .iter()
                        .any(|verb| intro.ends_with(verb)))
        })
    })
}

// Preserve the user's instruction. Never complete a fragment or infer a
// lasting preference from a bare complaint, quoted turn, or project name.
fn extract(text: &str) -> Option<(MemoryType, String)> {
    if text.contains(['<', '>', '？', '?', '\u{2028}', '\u{2029}'])
        || text.chars().any(char::is_control)
        || vault::scan_for_secrets(text)
    {
        return None;
    }
    let text = text.trim();
    let text = ["不对，", "错了，", "不对,", "错了,"]
        .iter()
        .find_map(|prefix| text.strip_prefix(prefix))
        .unwrap_or(text);
    let content = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let content = content.trim_end_matches(['。', '！', '!']);
    let lower = content.to_ascii_lowercase();
    if [
        "redacted",
        "这次",
        "这一次",
        "本次",
        "暂时",
        "临时",
        "再说",
        "能不能",
        "要不要",
        "是否",
        "我偏好什么",
        "我偏好哪",
        "可能会",
        "仅今天",
        "只在今天",
        "撤回刚才",
        "算了",
        "是引用",
        "是转述",
        "的原话",
        "这是原话",
        "原话是",
        "只是引用",
        "this time",
        "for now",
        "temporarily",
        "just once",
        "this once",
        "for this task",
        "for this session",
        "scratch that",
        "never mind",
        "ask me later",
        "remember to quote ",
    ]
    .iter()
    .any(|s| lower.contains(s))
        || lower.ends_with('吗')
        || lower
            .split(|c: char| !c.is_ascii_alphabetic())
            .any(|word| word == "today")
    {
        return None;
    }
    // A bare deferral is different from a rule naming a concrete trigger.
    let compact = lower.replace([' ', '，', ','], "");
    if ["以后", "今后", "从现在起"].iter().any(|prefix| {
        compact.strip_prefix(prefix).is_some_and(|rest| {
            ["如果需要", "有需要", "需要时", "如果有需要"]
                .iter()
                .any(|s| {
                    rest.strip_prefix(s)
                        .is_some_and(|action| matches!(action, "再问我" | "再联系我" | "再告诉我"))
                })
        })
    }) {
        return None;
    }
    // Match the longest applicable prefix so e.g. "always use" cannot fall
    // back to "always" and turn a quoted example into a rule.
    let starts = |prefixes: &[&str]| {
        prefixes
            .iter()
            .find_map(|prefix| lower.strip_prefix(prefix))
            .is_some_and(|rest| {
                rest.trim_start_matches([' ', ':', '：']).chars().count() >= 2
                    && !quoted_instruction(rest)
            })
    };
    let conditional = lower.starts_with("if ")
        && lower.split_once(',').is_some_and(|(_, action)| {
            let action = action.trim_start();
            ["always ", "never "].iter().any(|prefix| {
                action
                    .strip_prefix(prefix)
                    .is_some_and(|s| s.trim().len() >= 2)
            })
        });
    let kind = if starts(&[
        "我偏好",
        "我的偏好是",
        "我习惯",
        "i prefer ",
        "my preference is ",
    ]) {
        MemoryType::User
    } else if starts(&[
        "这个项目决定",
        "这个仓库决定",
        "项目决定",
        "项目约定",
        "约定",
        "规范是",
        "我们决定",
        "本项目采用",
        "we decided to ",
    ]) {
        MemoryType::Project
    } else if starts(&[
        "以后都",
        "以后",
        "今后",
        "请记住",
        "记住",
        "记一下",
        "帮我记住",
        "帮我记一下",
        "帮我记",
        "默认用",
        "不要再",
        "从现在起",
        "这个项目统一",
        "这个仓库统一",
        "这个项目用",
        "这个仓库用",
        "always use ",
        "always ",
        "never ",
        "remember that ",
        "remember to ",
        "from now on ",
        "from now on, ",
    ]) || conditional
    {
        MemoryType::Feedback
    } else {
        return None;
    };
    Some((kind, content.to_owned()))
}

impl Candidate {
    fn fingerprints(&self) -> impl Iterator<Item = String> + '_ {
        self.evidence.iter().map(|e| {
            let key = json!([self.id, e.source, e.session_id]).to_string();
            blake3::hash(key.as_bytes()).to_hex().to_string()
        })
    }

    fn as_note(&self, workspace: &str, now: i64, draft: bool) -> Result<VaultNote> {
        let mut note = VaultNote {
            id: self.id.clone(),
            scope: "workspace".into(),
            workspace: Some(workspace.into()),
            agent: None,
            kind: self.kind.as_str().into(),
            title: if self.content.chars().count() <= 28 {
                self.content.clone()
            } else {
                format!(
                    "{}… · {}",
                    self.content.chars().take(20).collect::<String>(),
                    &self.id[6..14]
                )
            },
            content: self.content.clone(),
            tags: vec!["learned".into()],
            draft,
            stale: false,
            staleness_days: DEFAULT_STALENESS_DAYS,
            created_at_ms: now.max(0) as u64,
            updated_at: now,
            etag: String::new(),
            source_refs: self
                .evidence
                .iter()
                .map(|e| format!("{}:{}#{}", e.source, e.session_id, e.seq))
                .collect(),
        };
        note.refresh()?;
        Ok(note)
    }
}

// Only session fingerprints are retained for dismissed suggestions. A new
// independent source can reopen one, but another turn in the same session cannot.
struct Dismissals {
    path: PathBuf,
    prior: Option<Vec<u8>>,
    seen: BTreeSet<String>,
}

impl Dismissals {
    fn read(root: &FsPath, req: &LearningRequest) -> Result<Self> {
        let pair = json!([req.source_workspace, req.workspace]).to_string();
        let name = format!(".dismissed-{}.json", blake3::hash(pair.as_bytes()));
        let path = root.join(name);
        let prior = if let Some(m) = metadata(&path)? {
            if !m.is_file() || m.len() > 4_000_000 {
                return Err(MemoryError::conflict("invalid learning history"));
            }
            Some(read_vault_file(root, &path)?)
        } else {
            None
        };
        let seen = serde_json::from_slice(prior.as_deref().unwrap_or(b"[]"))
            .map_err(|_| MemoryError::conflict("invalid learning history"))?;
        Ok(Self { path, prior, seen })
    }

    fn dismiss(mut self, root: &FsPath, item: &Candidate) -> Result<()> {
        self.seen.extend(item.fingerprints());
        let data = serde_json::to_string(&self.seen)
            .map_err(|_| MemoryError::internal("learning history"))?;
        if data.len() > 4_000_000 {
            return Err(MemoryError::conflict("learning history is full"));
        }
        let staged = stage(root, &self.path, data.as_bytes())?;
        publish(
            root,
            vec![Change {
                path: self.path,
                prior: self.prior,
                staged: Some(staged),
                replacement: Some(data),
            }],
            [],
        )
    }
}

type Fingerprint = [u8; 32];

fn fingerprint(s: &str) -> Fingerprint {
    *blake3::hash(s.as_bytes()).as_bytes()
}

fn known_content(n: &VaultNote) -> Option<Fingerprint> {
    if n.content.len() > 4096 {
        return None;
    }
    extract(n.content.trim()).map(|(_, text)| fingerprint(&text))
}

#[derive(Clone, Copy)]
struct ArchivedMatch {
    id: Fingerprint,
    content: Option<Fingerprint>,
}

// Bound the process cache to one recent scan. Always reread the files and
// validate changed bytes. Never cache text, paths or candidate decisions.
fn exclude_archived(
    root: &FsPath,
    workspace: &str,
    now: i64,
    candidates: &mut Vec<Candidate>,
) -> Result<()> {
    const CAP: usize = 2048;
    static CACHE: Mutex<BTreeMap<Fingerprint, ArchivedMatch>> = Mutex::new(BTreeMap::new());
    let mut previous = CACHE.lock().unwrap_or_else(|err| err.into_inner());
    let mut current = BTreeMap::new();
    let mut ids: BTreeSet<_> = candidates.iter().map(|c| fingerprint(&c.id)).collect();
    let mut contents: BTreeSet<_> = candidates.iter().map(|c| fingerprint(&c.content)).collect();
    conflicts::visit_archive(root, workspace, |entry| {
        let key = entry.fingerprint();
        let summary = if let Some(&hit) = previous.get(&key) {
            hit
        } else {
            let note = entry.parse(now)?;
            ArchivedMatch {
                id: fingerprint(&note.id),
                content: known_content(&note),
            }
        };
        if current.len() < CAP {
            current.insert(key, summary);
        }
        ids.remove(&summary.id);
        if let Some(content) = summary.content {
            contents.remove(&content);
        }
        Ok(())
    })?;
    *previous = current;
    candidates.retain(|c| {
        ids.contains(&fingerprint(&c.id)) && contents.contains(&fingerprint(&c.content))
    });
    Ok(())
}

impl VaultStore {
    fn learning_inputs(&self, workspace: &str) -> Result<Vec<LearningInput>> {
        let path = self
            .index_path
            .as_ref()
            .ok_or_else(|| MemoryError::bad("session index required"))?;
        match &self.room_db {
            Some(db) => query::recent_learning_inputs_with_rooms(path, workspace, db),
            None => query::recent_learning_inputs(path, workspace),
        }
        .map_err(|e| MemoryError::conflict(e.to_string()))
    }

    fn candidates(req: &LearningRequest, inputs: Vec<LearningInput>) -> Vec<Candidate> {
        let mut groups = BTreeMap::new();
        // Inputs arrive newest first within each session. An explicit undo
        // can remove one source of support, never a published note.
        let mut undo = None;
        for LearningInput {
            source,
            session_id,
            seq,
            next_user_seq,
            text,
        } in inputs.into_iter().take(500)
        {
            if undo
                .take()
                .is_some_and(|(id, turn)| id == session_id && Some(turn) == next_user_seq)
            {
                continue;
            }
            if matches!(
                text.trim()
                    .trim_end_matches(['。', '.', '!', '！'])
                    .to_ascii_lowercase()
                    .as_str(),
                "撤回上一条"
                    | "撤销上一条"
                    | "撤回刚才那条"
                    | "scratch that"
                    | "ignore my last message"
            ) {
                undo = Some((session_id, seq));
                continue;
            }
            if [&source, &session_id].iter().any(|s| {
                s.is_empty()
                    || s.len() > 256
                    || s.chars().any(char::is_control)
                    || vault::scan_for_secrets(s)
            }) {
                continue;
            }
            let Some((kind, content)) = extract(&text) else {
                continue;
            };
            let key = json!([req.source_workspace, req.workspace, content]).to_string();
            let id = format!("learn-{}", &blake3::hash(key.as_bytes()).to_hex()[..24]);
            let item = groups.entry(id.clone()).or_insert_with(|| Candidate {
                id,
                kind,
                topic: conflicts::rule_topic(&content),
                content,
                evidence: Vec::new(),
                startup: Startup::Omitted,
                adaptive_startup: Startup::Omitted,
            });
            if !item.evidence.iter().any(|e| e.session_id == session_id) {
                item.evidence.push(Evidence {
                    source,
                    session_id,
                    seq,
                });
            }
        }
        groups.into_values().collect()
    }

    fn filter_candidates(
        &self,
        req: &LearningRequest,
        image: &Image,
        ignored: &Dismissals,
        candidates: &mut Vec<Candidate>,
    ) -> Result<()> {
        let known: BTreeSet<_> = image
            .notes
            .values()
            .filter(|n| n.workspace.as_deref() == Some(&req.workspace) && !n.draft)
            .filter_map(known_content)
            .collect();
        candidates.retain(|c| {
            !c.fingerprints().all(|fp| ignored.seen.contains(&fp))
                && !image
                    .notes
                    .contains_key(&note_key("workspace", Some(&req.workspace), &c.id))
                && !known.contains(&fingerprint(&c.content))
        });
        if candidates.is_empty() {
            return Ok(());
        }
        exclude_archived(&self.root, &req.workspace, image.scanned_at, candidates)?;
        candidates.sort_by_key(|c| std::cmp::Reverse(c.evidence.len()));
        Ok(())
    }

    /// Read SQLite outside the vault lock. Recheck every exclusion under the
    /// writer lock and publish only new files through the normal undo journal.
    pub fn run_auto_capture_once(&self) -> Result<usize> {
        let Some(path) = self.index_path.as_ref().filter(|path| path.is_file()) else {
            return Ok(0);
        };
        let workspaces = query::recent_learning_workspaces(path)
            .map_err(|e| MemoryError::conflict(e.to_string()))?;
        let mut batches = Vec::new();
        for source_workspace in workspaces {
            let Some(workspace) = vault::project_id(&source_workspace) else {
                continue;
            };
            let inputs = self.learning_inputs(&source_workspace)?;
            let req = LearningRequest {
                source_workspace,
                workspace,
                action: Action::Preview,
                id: None,
                replace_ids: None,
                max_tokens: None,
            };
            let candidates = Self::candidates(&req, inputs);
            if !candidates.is_empty() {
                batches.push((req, candidates));
            }
        }
        if batches.is_empty() {
            return Ok(0);
        }
        self.with_image(true, |image| {
            let mut next = image.notes.clone();
            let mut seen = BTreeSet::new();
            for note in image.notes.values().filter(|n| n.draft) {
                if let (Some(ws), Some(key)) = (&note.workspace, known_content(note)) {
                    seen.insert((ws.clone(), key));
                }
            }
            for (req, mut candidates) in batches {
                let ignored = Dismissals::read(&self.root, &req)?;
                self.filter_candidates(&req, &image, &ignored, &mut candidates)?;
                // Cap new writes, not examined candidates. Existing drafts
                // with custom IDs must not starve lower-ranked suggestions.
                for candidate in candidates
                    .into_iter()
                    .filter(|candidate| {
                        seen.insert((req.workspace.clone(), fingerprint(&candidate.content)))
                    })
                    .take(4)
                {
                    let note = candidate.as_note(&req.workspace, image.scanned_at, true)?;
                    next.entry(note.key()).or_insert(note);
                }
            }
            let count = next.len() - image.notes.len();
            if count > 0 {
                image.check_aliases(&next)?;
                // Drafts are absent from MEMORY.md and published FTS/context.
                self.save(&image, &next, Indexes::new(), [], &[])?;
            }
            Ok(count)
        })
    }

    fn learning_plan(
        &self,
        req: &LearningRequest,
        image: &Image,
        ignored: &Dismissals,
    ) -> Result<LearningReport> {
        let inputs = self.learning_inputs(&req.source_workspace)?;
        let scanned = inputs.len().min(500);
        let truncated = inputs.len() > scanned;
        let mut candidates = Self::candidates(req, inputs);
        self.filter_candidates(req, image, ignored, &mut candidates)?;
        let mut report = LearningReport {
            etag: String::new(),
            candidates,
            related: BTreeMap::new(),
            scanned,
            truncated,
            published: None,
            replaced: Vec::new(),
            warnings: Vec::new(),
        };
        report.predict(req, &image.notes, image.scanned_at)?;
        report.version(req, &image.etag(&self.root));
        Ok(report)
    }

    pub fn learn(
        &self,
        mut req: LearningRequest,
        condition: Option<&str>,
    ) -> Result<LearningReport> {
        if let Some(key) = vault::project_id(&req.workspace) {
            req.workspace = key;
        }
        component(&req.workspace, "workspace")?;
        if req.source_workspace.trim().is_empty() || req.source_workspace.len() > 4096 {
            return Err(MemoryError::bad("invalid source workspace"));
        }
        let targets = match (&req.action, req.replace_ids.as_deref()) {
            (Action::Replace, Some(ids))
                if !ids.is_empty() && ids.iter().collect::<BTreeSet<_>>().len() == ids.len() =>
            {
                ids
            }
            (Action::Replace, _) | (_, Some(_)) => {
                return Err(MemoryError::bad(
                    "only replace takes a nonempty list of distinct replace_ids",
                ));
            }
            (_, None) => &[],
        };
        if matches!(req.action, Action::Preview) {
            if req.id.is_some() || condition.is_some() {
                return Err(MemoryError::bad(
                    "preview takes no candidate id or If-Match",
                ));
            }
            return self.with_image(false, |image| {
                self.learning_plan(&req, &image, &Dismissals::read(&self.root, &req)?)
            });
        }
        let id = req
            .id
            .as_deref()
            .ok_or_else(|| MemoryError::bad("candidate id required"))?;
        let expected = condition.ok_or_else(|| {
            MemoryError::new(
                StatusCode::PRECONDITION_REQUIRED,
                "preview and pass its ETag in If-Match",
            )
        })?;
        let expected = IfMatch::parse(expected)?;
        let mut vector_delete_keys = Vec::new();
        let mut report = self.with_image(true, |image| {
            let ignored = Dismissals::read(&self.root, &req)?;
            let mut report = self.learning_plan(&req, &image, &ignored)?;
            if !matches!(expected, IfMatch::Tags(tags) if tags.as_slice() == [report.etag.as_str()])
            {
                return Err(MemoryError::new(
                    StatusCode::PRECONDITION_FAILED,
                    "learning preview changed, review it again",
                ));
            }
            let pos = report
                .candidates
                .iter()
                .position(|c| c.id == id)
                .ok_or_else(|| MemoryError::conflict("unknown learning candidate"))?;
            let candidate = report.candidates.remove(pos);
            if matches!(req.action, Action::Dismiss) {
                ignored.dismiss(&self.root, &candidate)?;
                report.compare(&image.notes, &req.workspace);
                report.version(&req, &image.etag(&self.root));
                return Ok(report);
            }
            let note = candidate.as_note(&req.workspace, image.scanned_at, false)?;
            let mut next = image.notes.clone();
            let mut revisions = Vec::new();
            let related = candidate
                .topic
                .as_ref()
                .and_then(|topic| report.related.get(topic));
            for target in targets {
                let prior = related
                    .and_then(|rules| rules.iter().find(|rule| rule.note.id == *target))
                    .ok_or_else(|| {
                        MemoryError::conflict("replacement must be in the reviewed topic")
                    })?;
                let key = prior.note.key();
                vector_delete_keys.push(key.clone());
                next.remove(&key);
                revisions.push(conflicts::Revision::Archive(&image.notes[&key]));
            }
            if next.insert(note.key(), note.clone()).is_some() {
                return Err(MemoryError::conflict("note already exists"));
            }
            image.check_aliases(&next)?;
            report.predict(&req, &next, image.scanned_at.saturating_add(1))?;
            let saved = self.commit_note(&image, next, note, &revisions)?;
            report.version(&req, &saved.etag);
            report.warnings = saved.warnings;
            report.published = Some(candidate.id);
            report.replaced = targets.to_vec();
            Ok(report)
        })?;
        self.delete_note_vectors(vector_delete_keys);
        if report.published.is_some() {
            self.sync_after_publish(&mut report.warnings);
        }
        Ok(report)
    }
}

pub(super) async fn handler(
    State(state): State<Arc<MemoryState>>,
    headers: HeaderMap,
    payload: Payload<LearningRequest>,
) -> Result<Response> {
    let Json(req) = payload.map_err(invalid_json)?;
    let tag = condition(&headers)?;
    let store_state = Arc::clone(&state);
    let report =
        blocking(move || VaultStore::from_state(&store_state).learn(req, tag.as_deref())).await?;
    let text = report
        .candidates
        .iter()
        .map(|candidate| candidate.content.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    let fallback = || refiner::LearnDraftResponse {
        candidates: report
            .candidates
            .iter()
            .map(|candidate| refiner::LearnCandidate {
                memory_type: candidate.kind,
                content: candidate.content.clone(),
                rationale: None,
                topic: candidate.topic.clone(),
            })
            .collect(),
    };
    let outcome = super::refiner_for(&state)
        .refine_learn(&refiner::LearnRefineInput { text }, fallback)
        .await;
    let mut body = serde_json::to_value(&report)
        .map_err(|_| MemoryError::internal("could not serialize learning report"))?;
    if let Some(advisory) = super::keep_refiner_advisory(outcome) {
        body["refiner"] = serde_json::to_value(advisory)
            .map_err(|_| MemoryError::internal("could not serialize refiner advice"))?;
    }
    Ok(tagged(&report.etag, &body))
}
