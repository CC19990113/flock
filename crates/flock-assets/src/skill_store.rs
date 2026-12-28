use crate::mcp_store::{
    load_assets_stash, load_json_or_default, paths_match, save_assets_stash, save_json_atomic,
};
use crate::paths::AssetPaths;
use crate::types::{
    AdoptSkillRequest, AssetActionPreview, AssetMutationResult, AssetScope, DiscoveredSkillGroup,
    DiscoveredSkillInstance, ManagedSkill, OriginalSkillState, RollbackSkillRequest,
    SkillLibraryFile, SkillStashEntry, is_locked_asset_id, is_obsolete_asset_peer,
    normalize_peer_set, validate_asset_id,
};
use chrono::Utc;
use flock_core::{FlockError, Result};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::Read;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

pub fn load_skill_library(paths: &AssetPaths) -> Result<SkillLibraryFile> {
    let mut lib: SkillLibraryFile = load_json_or_default(&paths.skill_library_path())?;
    for skill in lib.skills.values_mut() {
        skill.enabled_peers.retain(|p| !is_obsolete_asset_peer(p));
    }
    Ok(lib)
}

pub fn save_skill_library(paths: &AssetPaths, lib: &SkillLibraryFile) -> Result<()> {
    save_json_atomic(&paths.skill_library_path(), lib, false)
}

pub fn parse_skill_frontmatter(markdown: &str, fallback_name: &str) -> (String, String) {
    let trimmed = markdown.trim_start_matches('\u{feff}');
    let mut name = fallback_name.to_string();
    let mut description = String::new();

    if let Some(rest) = trimmed.strip_prefix("---\n").or_else(|| trimmed.strip_prefix("---\r\n")) {
        let mut lines = rest.lines().peekable();
        while let Some(line) = lines.next() {
            let line_trim = line.trim();
            if line_trim == "---" {
                break;
            }
            if let Some(val) = line.strip_prefix("name:") {
                let cleaned = val.trim().trim_matches('"').trim_matches('\'').trim();
                if !cleaned.is_empty() {
                    name = cleaned.to_string();
                }
            } else if let Some(val) = line.strip_prefix("description:") {
                let raw = val.trim();
                if raw == ">-" || raw == ">" || raw == "|-" || raw == "|" {
                    let mut collected = Vec::new();
                    while let Some(&next_line) = lines.peek() {
                        if next_line.starts_with(' ') || next_line.starts_with('\t') {
                            collected.push(next_line.trim());
                            lines.next();
                        } else {
                            break;
                        }
                    }
                    description = collected.join(" ");
                } else {
                    description = raw.trim_matches('"').trim_matches('\'').trim().to_string();
                }
            }
        }
    }
    (name, description)
}

fn should_skip_skill_walk_entry(name: &str) -> bool {
    matches!(
        name,
        ".DS_Store"
            | ".git"
            | "node_modules"
            | "target"
            | ".venv"
            | "venv"
            | "__pycache__"
            | ".next"
            | "dist"
            | "build"
            | ".codegraph"
            | ".turbo"
            | ".cache"
    )
}

fn dir_stats_and_hash(root: &Path) -> (usize, String, String) {
    const MAX_SKILL_HASH_FILES: usize = 500;
    let mut files: Vec<PathBuf> = Vec::new();
    fn walk(dir: &Path, acc: &mut Vec<PathBuf>) {
        if acc.len() >= MAX_SKILL_HASH_FILES {
            return;
        }
        let Ok(entries) = fs::read_dir(dir) else {
            return;
        };
        let mut sorted: Vec<_> = entries.flatten().collect();
        sorted.sort_by_key(|e| e.file_name());
        for entry in sorted {
            if acc.len() >= MAX_SKILL_HASH_FILES {
                break;
            }
            if should_skip_skill_walk_entry(&entry.file_name().to_string_lossy()) {
                continue;
            }
            let p = entry.path();
            if p.is_dir() {
                walk(&p, acc);
            } else if p.is_file() {
                acc.push(p);
            }
        }
    }
    walk(root, &mut files);

    // Simple FNV-1a 64-bit hash over relative paths + contents for deterministic conflict detection
    let mut hash: u64 = 0xcbf29ce484222325;
    let mut mix = |bytes: &[u8]| {
        for &b in bytes {
            hash ^= b as u64;
            hash = hash.wrapping_mul(0x100000001b3);
        }
    };

    let mut description = String::new();
    for file in &files {
        if let Ok(rel) = file.strip_prefix(root) {
            mix(rel.to_string_lossy().as_bytes());
        }
        if let Ok(bytes) = fs::read(file) {
            mix(&bytes);
            if file.file_name().and_then(|s| s.to_str()) == Some("SKILL.md") {
                let text = String::from_utf8_lossy(&bytes);
                let (_, desc) = parse_skill_frontmatter(&text, "");
                description = desc;
            }
        }
    }

    (files.len(), format!("{hash:016x}"), description)
}

pub(crate) fn is_link_entry(path: &Path) -> bool {
    flock_core::fs_util::is_link_path(path)
}

fn read_link_target(path: &Path) -> Option<PathBuf> {
    fs::read_link(path).ok()
}

fn points_into_dir(link_path: &Path, base_dir: &Path) -> bool {
    if !is_link_entry(link_path) {
        return false;
    }
    let Some(target) = read_link_target(link_path) else {
        return false;
    };
    let resolved_target = if target.is_absolute() {
        target
    } else if let Some(parent) = link_path.parent() {
        parent.join(target)
    } else {
        target
    };
    let norm_target = fs::canonicalize(&resolved_target).unwrap_or(resolved_target);
    let norm_base = fs::canonicalize(base_dir).unwrap_or_else(|_| base_dir.to_path_buf());
    norm_target.starts_with(&norm_base)
}

fn remove_link_only(link_path: &Path) -> Result<()> {
    if !is_link_entry(link_path) {
        return Err(FlockError::InvalidRequest(format!(
            "refusing to unlink non-symlink path `{}`",
            link_path.display()
        )));
    }
    flock_core::fs_util::remove_dir_link(link_path)?;
    Ok(())
}

fn create_dir_link(target: &Path, link: &Path) -> Result<()> {
    flock_core::fs_util::create_dir_link(target, link)
}

// Imported copies omit generated files. Recovery copies must round-trip the entire tree.
fn copy_tree(src: &Path, dst: &Path, recovery: bool) -> Result<()> {
    fs::create_dir_all(dst)?;
    for entry in fs::read_dir(src)? {
        let entry = entry?;
        let name = entry.file_name();
        if !recovery && should_skip_skill_walk_entry(&name.to_string_lossy()) {
            continue;
        }
        let src_path = entry.path();
        let dst_path = dst.join(&name);
        if recovery && is_link_entry(&src_path) {
            let target = fs::read_link(&src_path)?;
            #[cfg(unix)]
            std::os::unix::fs::symlink(target, &dst_path)?;
            #[cfg(windows)]
            if src_path.is_dir() {
                std::os::windows::fs::symlink_dir(target, &dst_path)?;
            } else {
                std::os::windows::fs::symlink_file(target, &dst_path)?;
            }
        } else {
            let meta = fs::metadata(&src_path)?;
            if meta.is_dir() {
                copy_tree(&src_path, &dst_path, recovery)?;
            } else if meta.is_file() {
                fs::copy(&src_path, &dst_path)?;
            } else if recovery {
                return Err(FlockError::InvalidRequest(format!(
                    "cannot back up {}",
                    src_path.display()
                )));
            }
        }
    }
    if recovery {
        fs::set_permissions(dst, fs::metadata(src)?.permissions())?;
    }
    Ok(())
}

pub fn scan_unmanaged_skills(paths: &AssetPaths) -> Result<Vec<DiscoveredSkillGroup>> {
    let flock_skills_root = paths.skills_dir();
    let managed_ids: BTreeSet<String> = load_skill_library(paths)
        .map(|l| l.skills.into_keys().collect())
        .unwrap_or_default();
    let mut grouped: BTreeMap<String, Vec<DiscoveredSkillInstance>> = BTreeMap::new();

    for target in paths.skill_scan_targets() {
        if !target.skills_dir.is_dir() {
            continue;
        }
        let is_external_readonly = !target.takeover_supported
            && (target.harness.starts_with("external:") || target.harness.starts_with("custom:"));
        let Ok(entries) = fs::read_dir(&target.skills_dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let id = entry.file_name().to_string_lossy().to_string();
            if id.starts_with('.') {
                continue;
            }
            let path = entry.path();
            let is_symlink = is_link_entry(&path);
            let symlink_target = if is_symlink {
                read_link_target(&path).map(|p| p.display().to_string())
            } else {
                None
            };

            // Skip entries that are already Flock-managed symlinks pointing into ~/.config/flock/skills
            if is_symlink && points_into_dir(&path, &flock_skills_root) {
                continue;
            }

            // Skip plain non-skill files (like stray .zip archives in ~/.claude/skills)
            if !path.is_dir() && !is_symlink {
                continue;
            }

            if path.is_dir() && !path.join("SKILL.md").is_file() {
                continue;
            }

            if is_external_readonly && managed_ids.contains(&id) {
                continue;
            }

            let lock_reason = is_locked_asset_id(&id).map(str::to_string);
            let locked = lock_reason.is_some();
            let (file_count, content_hash, description) = if path.is_dir() {
                dir_stats_and_hash(&path)
            } else {
                (0, "dangling".to_string(), "Dangling symlink".to_string())
            };

            grouped
                .entry(id)
                .or_default()
                .push(DiscoveredSkillInstance {
                    harness: target.harness.clone(),
                    path: path.display().to_string(),
                    is_symlink,
                    symlink_target,
                    takeover_supported: target.takeover_supported && !locked,
                    description,
                    file_count,
                    content_hash,
                    locked,
                    lock_reason,
                });
        }
    }

    let mut groups = Vec::with_capacity(grouped.len());
    for (id, instances) in grouped {
        let lock_reason = is_locked_asset_id(&id).map(str::to_string);
        let locked = lock_reason.is_some();
        let unique_hashes: BTreeSet<&str> =
            instances.iter().map(|i| i.content_hash.as_str()).collect();
        let has_conflict = unique_hashes.len() > 1;
        let diff_summary = if has_conflict {
            instances
                .iter()
                .map(|i| {
                    format!(
                        "{} ({} files, hash {}): {}",
                        i.harness,
                        i.file_count,
                        &i.content_hash[..8.min(i.content_hash.len())],
                        i.path
                    )
                })
                .collect()
        } else {
            Vec::new()
        };

        groups.push(DiscoveredSkillGroup {
            id,
            instances,
            has_conflict,
            diff_summary,
            locked,
            lock_reason,
        });
    }

    Ok(groups)
}

// Keep displaced directories and links on their original filesystem until metadata commits.
enum Undo {
    Displaced(PathBuf, TempDirCleanup),
    Added(PathBuf),
    File(PathBuf, Option<Vec<u8>>, bool),
}

#[derive(Default)]
struct SkillChanges(Vec<Undo>);

impl SkillChanges {
    fn run<T>(apply: impl FnOnce(&mut Self) -> Result<T>) -> Result<T> {
        let mut changes = Self::default();
        let err = match apply(&mut changes) {
            Ok(value) => return Ok(value),
            Err(e) => e,
        };
        let mut failures = Vec::new();
        for undo in changes.0.into_iter().rev() {
            let result = match undo {
                Undo::Displaced(path, mut dir) => {
                    if let Err(e) = fs::rename(dir.0.join("original"), &path) {
                        failures.push(format!(
                            "restore {} from {}: {e}",
                            path.display(),
                            dir.0.display()
                        ));
                        // Preserve the only remaining original for manual recovery.
                        dir.0.clear();
                    }
                    Ok(())
                }
                Undo::Added(path) => {
                    if is_link_entry(&path) {
                        remove_link_only(&path)
                    } else {
                        fs::remove_dir_all(path).map_err(Into::into)
                    }
                }
                Undo::File(path, Some(bytes), private) => {
                    flock_core::fs_util::atomic_write_bytes(&path, &bytes, None, private)
                }
                Undo::File(path, None, _) => fs::remove_file(path).map_err(Into::into),
            };
            if let Err(e) = result {
                failures.push(e.to_string());
            }
        }
        if failures.is_empty() {
            Err(err)
        } else {
            Err(FlockError::Storage(format!(
                "{err}, recovery failed: {}",
                failures.join(", ")
            )))
        }
    }

    fn displace(&mut self, path: &Path) -> Result<()> {
        let dir = TempDirCleanup::new(
            path.parent()
                .ok_or_else(|| FlockError::InvalidRequest("missing skill parent".into()))?,
        )?;
        fs::rename(path, dir.0.join("original"))?;
        self.0.push(Undo::Displaced(path.to_owned(), dir));
        Ok(())
    }

    fn write(
        &mut self,
        path: PathBuf,
        private: bool,
        write: impl FnOnce() -> Result<()>,
    ) -> Result<()> {
        let previous = match fs::read(&path) {
            Ok(bytes) => Some(bytes),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(e) => return Err(e.into()),
        };
        write()?;
        self.0.push(Undo::File(path, previous, private));
        Ok(())
    }

    fn install_tree(&mut self, src: &Path, dest: &Path, recovery: bool) -> Result<()> {
        let dir = TempDirCleanup::new(
            dest.parent()
                .ok_or_else(|| FlockError::InvalidRequest("missing skill parent".into()))?,
        )?;
        let staged = dir.0.join("new");
        copy_tree(src, &staged, recovery)?;
        if dest.try_exists()? || is_link_entry(dest) {
            if recovery {
                return Err(FlockError::InvalidRequest(format!(
                    "recovery target exists: {}",
                    dest.display()
                )));
            }
            self.displace(dest)?;
        }
        fs::rename(&staged, dest)?;
        self.0.push(Undo::Added(dest.to_owned()));
        Ok(())
    }

    fn link(&mut self, target: &Path, link: &Path) -> Result<()> {
        create_dir_link(target, link)?;
        self.0.push(Undo::Added(link.to_owned()));
        Ok(())
    }
}

fn skill_link_plan(
    paths: &AssetPaths,
    skill_id: &str,
    enabled_peers: &BTreeSet<String>,
    taken_over: &BTreeSet<PathBuf>,
) -> Result<Vec<(PathBuf, bool)>> {
    let flock_skills_root = paths.skills_dir();
    let mut plan = Vec::new();

    // Group by canonical skill directory so co-located peers (e.g. GUI + CLI sharing one
    // directory such as `~/.workbuddy/skills` or `~/.codebuddy/skills`) remain linked whenever
    // at least one peer mapped to that directory is enabled.
    let mut dir_groups: Vec<(PathBuf, PathBuf, String, bool)> = Vec::new();
    for harness in crate::types::ALL_ASSET_PEERS {
        let Some(skills_root) = paths.canonical_skill_dir(harness) else {
            continue;
        };
        let canon_root = fs::canonicalize(&skills_root).unwrap_or_else(|_| skills_root.clone());
        let should_enable = enabled_peers.contains(harness);
        if let Some(existing) = dir_groups.iter_mut().find(|(c, ..)| *c == canon_root) {
            existing.3 |= should_enable;
        } else {
            dir_groups.push((canon_root, skills_root, harness.to_string(), should_enable));
        }
    }

    for (_, skills_root, harness, should_enable) in dir_groups {
        let link_path = skills_root.join(skill_id);
        if !taken_over.contains(&link_path)
            && (is_link_entry(&link_path) || link_path.try_exists()?)
        {
            if points_into_dir(&link_path, &flock_skills_root) {
                if !should_enable {
                    plan.push((link_path, false));
                }
                continue;
            }
            if should_enable {
                return Err(FlockError::InvalidRequest(format!(
                    "{harness} skill {skill_id} already exists at {}, adopt it first",
                    link_path.display()
                )));
            }
        } else if should_enable {
            plan.push((link_path, true));
        }
    }
    Ok(plan)
}

fn apply_links(
    changes: &mut SkillChanges,
    canonical: &Path,
    plan: Vec<(PathBuf, bool)>,
) -> Result<()> {
    if !canonical.is_dir() {
        return Err(FlockError::NotFound(format!(
            "managed skill missing at {}",
            canonical.display()
        )));
    }
    for (link, enable) in plan {
        if enable {
            changes.link(canonical, &link)?;
        } else {
            changes.displace(&link)?;
        }
    }
    Ok(())
}

fn safe_backup_subdir(harness: &str, skills_dir: &Path, has_source_note: bool) -> String {
    let sanitized: String = harness
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '-'
            }
        })
        .collect();
    if has_source_note || harness.contains(':') {
        let mut hash: u32 = 0x811c9dc5;
        for &b in skills_dir.to_string_lossy().as_bytes() {
            hash ^= b as u32;
            hash = hash.wrapping_mul(0x01000193);
        }
        format!("{sanitized}-{hash:08x}")
    } else {
        sanitized
    }
}

pub fn adopt_skill(paths: &AssetPaths, req: AdoptSkillRequest) -> Result<AssetMutationResult> {
    let skill_id = validate_asset_id(&req.skill_id)?;
    if let Some(reason) = is_locked_asset_id(&skill_id) {
        return Err(FlockError::InvalidRequest(reason.to_string()));
    }

    let targets = paths.skill_scan_targets();
    let mut found: Vec<(&crate::paths::SkillScanTarget, PathBuf, bool, Option<PathBuf>)> =
        Vec::new();
    for target in &targets {
        let candidate = target.skills_dir.join(&skill_id);
        let is_link = is_link_entry(&candidate);
        if is_link || candidate.is_dir() {
            let link_target = if is_link {
                read_link_target(&candidate)
            } else {
                None
            };
            found.push((target, candidate, is_link, link_target));
        }
    }

    let wanted_path = req
        .source_target_path
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let source_entry = found
        .iter()
        .find(|(t, candidate, ..)| {
            t.harness == req.source_harness
                && wanted_path
                    .is_none_or(|p| paths_match(candidate, p) || paths_match(&t.skills_dir, p))
        })
        .ok_or_else(|| {
            if let Some(p) = wanted_path {
                FlockError::NotFound(format!(
                    "skill `{skill_id}` was not found in source harness `{}` at `{p}`",
                    req.source_harness
                ))
            } else {
                FlockError::NotFound(format!(
                    "skill `{skill_id}` was not found in source harness `{}`",
                    req.source_harness
                ))
            }
        })?;
    let source_dir = source_entry.1.clone();
    let canonical_dest = paths.skills_dir().join(&skill_id);

    let take_over_set: BTreeSet<String> = if req.take_over_harnesses.is_empty() {
        found
            .iter()
            .filter(|(t, ..)| t.takeover_supported)
            .map(|(t, ..)| t.harness.clone())
            .collect()
    } else {
        req.take_over_harnesses.iter().cloned().collect()
    };

    let enabled_peers = if req.enabled_peers.is_empty() {
        found
            .iter()
            .filter(|(t, ..)| {
                t.takeover_supported
                    && crate::types::ALL_ASSET_PEERS.contains(&t.harness.as_str())
            })
            .map(|(t, ..)| t.harness.clone())
            .collect()
    } else {
        normalize_peer_set(&req.enabled_peers)?
    };

    let (file_count, _, desc) = dir_stats_and_hash(&source_dir);
    let skill_md_path = source_dir.join("SKILL.md");
    let (name, parsed_desc) = if skill_md_path.is_file() {
        let raw = fs::read_to_string(&skill_md_path).unwrap_or_default();
        parse_skill_frontmatter(&raw, &skill_id)
    } else {
        (skill_id.clone(), desc)
    };

    let mut actions = vec![AssetActionPreview {
        action: "import_skill".to_string(),
        harness: req.source_harness.clone(),
        path: canonical_dest.display().to_string(),
        summary: format!(
            "Copy `{skill_id}` ({file_count} files) from {} into Flock canonical skill store",
            req.source_harness
        ),
        diff_preview: String::new(),
    }];

    for (target, candidate, is_link, link_target) in &found {
        if !target.takeover_supported || !take_over_set.contains(&target.harness) {
            continue;
        }
        if points_into_dir(candidate, &paths.skills_dir()) {
            continue;
        }
        let is_native = crate::types::ALL_ASSET_PEERS.contains(&target.harness.as_str());
        let summary = if *is_link {
            let link_desc = link_target
                .as_ref()
                .map(|p| p.display().to_string())
                .unwrap_or_else(|| "unknown".to_string());
            if is_native {
                format!(
                    "Record original symlink target ({link_desc}) and replace link with Flock symlink (external target untouched)"
                )
            } else {
                format!(
                    "Record original symlink target ({link_desc}) and remove external symlink (reversible via rollback)"
                )
            }
        } else if is_native {
            format!(
                "Back up {} physical directory to skill-backups and replace with Flock symlink",
                target.harness
            )
        } else {
            format!(
                "Back up {} directory to skill-backups and remove external copy (reversible via rollback)",
                target.harness
            )
        };
        actions.push(AssetActionPreview {
            action: "takeover_symlink_skill".to_string(),
            harness: target.harness.clone(),
            path: candidate.display().to_string(),
            summary,
            diff_preview: String::new(),
        });
    }

    if req.dry_run {
        return Ok(AssetMutationResult {
            dry_run: true,
            actions,
            message: format!("Dry-run preview for adopting skill `{skill_id}`"),
        });
    }

    let now = Utc::now().timestamp();
    let mut lib = load_skill_library(paths)?;
    let mut stash = load_assets_stash(paths)?;
    let mut takeover = BTreeSet::new();
    let mut backups = Vec::new();
    for (target, candidate, is_link, link_target) in &found {
        if !target.takeover_supported
            || !take_over_set.contains(&target.harness)
            || points_into_dir(candidate, &paths.skills_dir())
        {
            continue;
        }
        let target_str = candidate.display().to_string();
        if stash
            .skills
            .iter()
            .any(|e| e.skill_id == skill_id && e.target_path == target_str)
        {
            return Err(FlockError::InvalidRequest(format!(
                "existing backup for {target_str}"
            )));
        }
        let original_state = if *is_link {
            let original = link_target.as_ref().ok_or_else(|| {
                FlockError::InvalidRequest(format!("cannot read original link {target_str}"))
            })?;
            OriginalSkillState::ExternalSymlink {
                original_target: original.display().to_string(),
            }
        } else {
            let backup = paths
                .skill_backups_dir()
                .join(&skill_id)
                .join(safe_backup_subdir(
                    &target.harness,
                    &target.skills_dir,
                    target.source_note.is_some(),
                ));
            if backup.try_exists()? || is_link_entry(&backup) {
                return Err(FlockError::InvalidRequest(format!(
                    "backup already exists: {}",
                    backup.display()
                )));
            }
            backups.push((candidate, backup.clone()));
            OriginalSkillState::PhysicalDir {
                backup_path: backup.display().to_string(),
            }
        };
        takeover.insert(candidate.clone());
        stash.skills.push(SkillStashEntry {
            skill_id: skill_id.clone(),
            harness: target.harness.clone(),
            target_path: target_str,
            original_state,
            stashed_at: now,
        });
    }
    let links = skill_link_plan(paths, &skill_id, &enabled_peers, &takeover)?;
    let same_source = canonical_dest.is_dir()
        && fs::canonicalize(&source_dir)? == fs::canonicalize(&canonical_dest)?;
    if same_source
        && takeover.is_empty()
        && links.is_empty()
        && lib
            .skills
            .get(&skill_id)
            .is_some_and(|s| s.enabled_peers == enabled_peers)
    {
        return Ok(AssetMutationResult {
            dry_run: false,
            actions: vec![],
            message: format!("Skill {skill_id} already adopted"),
        });
    }
    let stashed_harnesses = stash
        .skills
        .iter()
        .filter(|e| e.skill_id == skill_id)
        .map(|e| e.harness.clone())
        .collect();
    lib.skills.insert(
        skill_id.clone(),
        ManagedSkill {
            id: skill_id.clone(),
            scope: AssetScope::Global,
            name,
            description: parsed_desc,
            enabled_peers,
            file_count,
            source_origin: Some(req.source_harness),
            stashed_harnesses,
            updated_at: now,
        },
    );
    SkillChanges::run(|changes| {
        if !same_source {
            changes.install_tree(&source_dir, &canonical_dest, false)?;
        }
        for (src, dest) in backups {
            changes.install_tree(src, &dest, true)?;
        }
        if !takeover.is_empty() {
            changes.write(paths.assets_stash_path(), true, || {
                save_assets_stash(paths, &stash)
            })?;
        }
        for path in takeover {
            changes.displace(&path)?;
        }
        apply_links(changes, &canonical_dest, links)?;
        save_skill_library(paths, &lib)
    })?;

    Ok(AssetMutationResult {
        dry_run: false,
        actions,
        message: format!("Adopted skill `{skill_id}` into Flock skill library"),
    })
}

pub fn set_skill_peers(
    paths: &AssetPaths,
    id: &str,
    peers: BTreeSet<String>,
) -> Result<ManagedSkill> {
    let id = validate_asset_id(id)?;
    let peers = normalize_peer_set(&peers)?;
    let mut lib = load_skill_library(paths)?;
    let skill = lib
        .skills
        .get_mut(&id)
        .ok_or_else(|| FlockError::NotFound(format!("managed skill {id} not found")))?;
    let links = skill_link_plan(paths, &id, &peers, &BTreeSet::new())?;
    if skill.enabled_peers == peers && links.is_empty() && paths.skills_dir().join(&id).is_dir() {
        return Ok(skill.clone());
    }
    skill.enabled_peers = peers;
    skill.updated_at = Utc::now().timestamp();
    let updated = skill.clone();
    SkillChanges::run(|changes| {
        apply_links(changes, &paths.skills_dir().join(&id), links)?;
        save_skill_library(paths, &lib)
    })?;
    Ok(updated)
}

pub fn create_or_update_skill(
    paths: &AssetPaths,
    id: &str,
    skill_md_content: &str,
    enabled_peers: BTreeSet<String>,
) -> Result<ManagedSkill> {
    let id = validate_asset_id(id)?;
    if let Some(reason) = is_locked_asset_id(&id) {
        return Err(FlockError::InvalidRequest(reason.to_string()));
    }
    let peers = normalize_peer_set(&enabled_peers)?;
    let canonical_dir = paths.skills_dir().join(&id);
    let mut lib = load_skill_library(paths)?;
    let stash = load_assets_stash(paths)?;
    let links = skill_link_plan(paths, &id, &peers, &BTreeSet::new())?;
    SkillChanges::run(|changes| {
        if !canonical_dir.try_exists()? {
            fs::create_dir_all(&canonical_dir)?;
            changes.0.push(Undo::Added(canonical_dir.clone()));
        }
        let md = canonical_dir.join("SKILL.md");
        changes.write(md.clone(), false, || {
            flock_core::fs_util::atomic_write_bytes(&md, skill_md_content.as_bytes(), None, false)
        })?;
        apply_links(changes, &canonical_dir, links)?;
        let (file_count, _, _) = dir_stats_and_hash(&canonical_dir);
        let (name, description) = parse_skill_frontmatter(skill_md_content, &id);
        let now = Utc::now().timestamp();
        let stashed_harnesses: Vec<String> = stash
            .skills
            .iter()
            .filter(|e| e.skill_id == id)
            .map(|e| e.harness.clone())
            .collect();

        let source_origin = lib
            .skills
            .get(&id)
            .and_then(|s| s.source_origin.clone())
            .or_else(|| Some("custom".to_string()));
        let skill = ManagedSkill {
            id: id.clone(),
            scope: AssetScope::Global,
            name,
            description,
            enabled_peers: peers,
            file_count,
            source_origin,
            stashed_harnesses,
            updated_at: now,
        };
        lib.skills.insert(id, skill.clone());
        save_skill_library(paths, &lib)?;
        Ok(skill)
    })
}

pub fn read_skill_content(paths: &AssetPaths, id: &str) -> Result<String> {
    let id = validate_asset_id(id)?;
    let md_path = paths.skills_dir().join(&id).join("SKILL.md");
    if !md_path.is_file() {
        return Err(FlockError::NotFound(format!(
            "SKILL.md not found for `{id}` at {}",
            md_path.display()
        )));
    }
    Ok(fs::read_to_string(md_path)?)
}

fn extract_zip_safely(zip_path: &Path, staging_dir: &Path) -> Result<PathBuf> {
    let file = fs::File::open(zip_path)?;
    let mut archive = zip::ZipArchive::new(file)
        .map_err(|e| FlockError::InvalidRequest(format!("invalid zip archive: {e}")))?;
    for i in 0..archive.len() {
        let mut entry = archive
            .by_index(i)
            .map_err(|e| FlockError::InvalidRequest(format!("failed to read zip entry: {e}")))?;
        let rel = entry
            .enclosed_name()
            .ok_or_else(|| {
                FlockError::InvalidRequest("zip entry contains unsafe path traversal".to_string())
            })?
            .to_path_buf();
        if rel
            .components()
            .any(|c| matches!(c, Component::Prefix(_) | Component::RootDir | Component::ParentDir))
        {
            return Err(FlockError::InvalidRequest(
                "zip entry contains invalid path component".to_string(),
            ));
        }
        let first_seg = rel.components().next().map(|c| c.as_os_str().to_string_lossy());
        if matches!(first_seg.as_deref(), Some("__MACOSX")) {
            continue;
        }
        let out_path = staging_dir.join(&rel);
        if entry.is_dir() {
            fs::create_dir_all(&out_path)?;
        } else {
            if let Some(parent) = out_path.parent() {
                fs::create_dir_all(parent)?;
            }
            let mut buf = Vec::new();
            entry.read_to_end(&mut buf)?;
            fs::write(&out_path, &buf)?;
        }
    }

    if staging_dir.join("SKILL.md").is_file() {
        return Ok(staging_dir.to_path_buf());
    }
    let subdirs: Vec<PathBuf> = fs::read_dir(staging_dir)?
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_dir())
        .collect();
    if subdirs.len() == 1 && subdirs[0].join("SKILL.md").is_file() {
        return Ok(subdirs[0].clone());
    }
    Err(FlockError::InvalidRequest(
        "zip archive must contain SKILL.md at root or inside a single top-level directory"
            .to_string(),
    ))
}

pub fn import_skill_from_path(
    paths: &AssetPaths,
    source_path: &Path,
    id_override: Option<&str>,
    enabled_peers: BTreeSet<String>,
) -> Result<ManagedSkill> {
    if !source_path.exists() {
        return Err(FlockError::NotFound(format!(
            "skill source path not found: {}",
            source_path.display()
        )));
    }
    let peers = normalize_peer_set(&enabled_peers)?;
    let temp_unpack;
    let (source_dir, default_id) = if source_path.is_file()
        && source_path
            .extension()
            .and_then(|s| s.to_str())
            .is_some_and(|ext| ext.eq_ignore_ascii_case("zip"))
    {
        temp_unpack = TempDirCleanup::new(paths.flock_home())?;
        let unpacked = extract_zip_safely(source_path, &temp_unpack.0)?;
        let stem = source_path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("imported-skill")
            .to_string();
        (unpacked, stem)
    } else if source_path.is_dir() {
        if !source_path.join("SKILL.md").is_file() {
            return Err(FlockError::InvalidRequest(format!(
                "directory `{}` does not contain SKILL.md",
                source_path.display()
            )));
        }
        let stem = source_path
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("imported-skill")
            .to_string();
        (source_path.to_path_buf(), stem)
    } else {
        return Err(FlockError::InvalidRequest(
            "import path must be a skill directory containing SKILL.md or a .zip archive"
                .to_string(),
        ));
    };

    let skill_id = validate_asset_id(id_override.unwrap_or(&default_id))?;
    if let Some(reason) = is_locked_asset_id(&skill_id) {
        return Err(FlockError::InvalidRequest(reason.to_string()));
    }

    let canonical_dest = paths.skills_dir().join(&skill_id);
    let mut lib = load_skill_library(paths)?;
    let stash = load_assets_stash(paths)?;
    let links = skill_link_plan(paths, &skill_id, &peers, &BTreeSet::new())?;
    SkillChanges::run(|changes| {
        if !canonical_dest.is_dir()
            || fs::canonicalize(&source_dir)? != fs::canonicalize(&canonical_dest)?
        {
            changes.install_tree(&source_dir, &canonical_dest, false)?;
        }
        apply_links(changes, &canonical_dest, links)?;
        let (file_count, _, _) = dir_stats_and_hash(&canonical_dest);
        let raw_md = fs::read_to_string(canonical_dest.join("SKILL.md"))?;
        let (name, description) = parse_skill_frontmatter(&raw_md, &skill_id);
        let now = Utc::now().timestamp();

        let skill = ManagedSkill {
            id: skill_id.clone(),
            scope: AssetScope::Global,
            name,
            description,
            enabled_peers: peers,
            file_count,
            source_origin: Some(format!("import:{}", source_path.display())),
            stashed_harnesses: stash
                .skills
                .iter()
                .filter(|e| e.skill_id == skill_id)
                .map(|e| e.harness.clone())
                .collect(),
            updated_at: now,
        };
        lib.skills.insert(skill_id, skill.clone());
        save_skill_library(paths, &lib)?;
        Ok(skill)
    })
}

struct TempDirCleanup(PathBuf);
impl TempDirCleanup {
    fn new(parent: &Path) -> Result<Self> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        fs::create_dir_all(parent)?;
        loop {
            let seq = NEXT.fetch_add(1, Ordering::Relaxed);
            let path = parent.join(format!(".flock-stage-{}-{seq}", std::process::id()));
            match fs::create_dir(&path) {
                Ok(()) => return Ok(Self(path)),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(e.into()),
            }
        }
    }
}

impl Drop for TempDirCleanup {
    fn drop(&mut self) {
        if self.0.exists() {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
}

pub fn delete_skill(paths: &AssetPaths, id: &str) -> Result<bool> {
    let id = validate_asset_id(id)?;
    if let Some(reason) = is_locked_asset_id(&id) {
        return Err(FlockError::InvalidRequest(reason.to_string()));
    }
    let flock_skills_root = paths.skills_dir();
    for harness in crate::types::ALL_ASSET_PEERS {
        if let Some(dir) = paths.canonical_skill_dir(harness) {
            let link_path = dir.join(&id);
            if is_link_entry(&link_path) && points_into_dir(&link_path, &flock_skills_root) {
                let _ = remove_link_only(&link_path);
            }
        }
    }
    let canonical_dir = flock_skills_root.join(&id);
    if canonical_dir.exists() {
        fs::remove_dir_all(&canonical_dir)?;
    }
    let mut lib = load_skill_library(paths)?;
    let removed = lib.skills.remove(&id).is_some();
    if removed {
        save_skill_library(paths, &lib)?;
    }
    Ok(removed)
}

// Different harness links can point to the same skill. Resolve only the parent.
fn rollback_entry_path(path: &Path) -> PathBuf {
    let Some(name) = path.file_name() else {
        return path.to_owned();
    };
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    fs::canonicalize(parent)
        .map(|dir| dir.join(name))
        .unwrap_or_else(|_| path.to_owned())
}

pub fn rollback_skill(
    paths: &AssetPaths,
    req: RollbackSkillRequest,
) -> Result<AssetMutationResult> {
    if let Some(ref sid) = req.skill_id {
        validate_asset_id(sid)?;
    }
    let mut stash = load_assets_stash(paths)?;
    let mut matching_indices = Vec::new();
    let wanted_path = req
        .source_target_path
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|p| rollback_entry_path(Path::new(p)));
    for (idx, entry) in stash.skills.iter().enumerate() {
        let match_skill = req
            .skill_id
            .as_ref()
            .is_none_or(|sid| sid == &entry.skill_id);
        let match_harness = req.harness.as_ref().is_none_or(|h| h == &entry.harness);
        let match_path = wanted_path
            .as_deref()
            .is_none_or(|p| rollback_entry_path(Path::new(&entry.target_path)) == p);
        if match_skill && match_harness && match_path {
            matching_indices.push(idx);
        }
    }

    if matching_indices.is_empty() {
        return Ok(AssetMutationResult {
            dry_run: req.dry_run,
            actions: Vec::new(),
            message: "No stashed Skill takeover entries matched rollback filter".to_string(),
        });
    }

    // Restore PhysicalDir backups before ExternalSymlink entries so symlink targets exist first.
    matching_indices.sort_by_key(|&idx| match stash.skills[idx].original_state {
        OriginalSkillState::PhysicalDir { .. } => 0u8,
        OriginalSkillState::ExternalSymlink { .. } => 1u8,
        OriginalSkillState::DidNotExist => 2u8,
    });

    let mut actions = Vec::new();
    for &idx in &matching_indices {
        let entry = &stash.skills[idx];
        let detail = match &entry.original_state {
            OriginalSkillState::PhysicalDir { backup_path } => format!(
                "Remove Flock symlink and restore original directory from {backup_path}"
            ),
            OriginalSkillState::ExternalSymlink { original_target } => format!(
                "Remove Flock symlink and restore original external symlink -> {original_target}"
            ),
            OriginalSkillState::DidNotExist => "Remove Flock symlink".to_string(),
        };
        actions.push(AssetActionPreview {
            action: "rollback_restore_skill".to_string(),
            harness: entry.harness.clone(),
            path: entry.target_path.clone(),
            summary: detail,
            diff_preview: String::new(),
        });
    }

    if req.dry_run {
        let count = actions.len();
        return Ok(AssetMutationResult {
            dry_run: true,
            actions,
            message: format!("Dry-run preview for rolling back {count} skill entry(s)"),
        });
    }

    let mut lib = load_skill_library(paths)?;
    let mut targets = BTreeSet::new();
    let mut links = BTreeSet::new();
    let mut backups = BTreeSet::new();
    let mut rolled_back_pairs = Vec::new();
    // Validate the whole batch while every link, backup and stash entry is intact.
    for &idx in &matching_indices {
        let entry = &stash.skills[idx];
        let target = PathBuf::from(&entry.target_path);
        let managed = paths.skills_dir().join(&entry.skill_id);
        if !targets.insert(target.clone()) {
            return Err(FlockError::InvalidRequest(format!(
                "duplicate rollback target {}",
                target.display()
            )));
        }
        if let OriginalSkillState::PhysicalDir { backup_path } = &entry.original_state {
            let backup = PathBuf::from(backup_path);
            if !backup.is_dir() || !backups.insert(backup) {
                return Err(FlockError::InvalidRequest(format!(
                    "missing or duplicate backup {backup_path}"
                )));
            }
        }
        if is_link_entry(&target) && points_into_dir(&target, &managed) {
            links.insert(target.clone());
        } else if is_link_entry(&target) || target.try_exists()? {
            return Err(FlockError::InvalidRequest(format!(
                "rollback target already exists: {}",
                target.display()
            )));
        }
        if let Some(root) = paths.canonical_skill_dir(&entry.harness) {
            let link = root.join(&entry.skill_id);
            if points_into_dir(&link, &managed) {
                links.insert(link);
            }
        }
        rolled_back_pairs.push((entry.skill_id.clone(), entry.harness.clone()));
    }

    SkillChanges::run(|changes| {
        for link in links {
            changes.displace(&link)?;
        }
        for &idx in &matching_indices {
            let entry = &stash.skills[idx];
            let target = Path::new(&entry.target_path);
            match &entry.original_state {
                OriginalSkillState::PhysicalDir { backup_path } => {
                    changes.install_tree(Path::new(backup_path), target, true)?;
                }
                OriginalSkillState::ExternalSymlink { original_target } => {
                    changes.link(Path::new(original_target), target)?;
                }
                OriginalSkillState::DidNotExist => {}
            }
        }

        let match_set: BTreeSet<usize> = matching_indices.into_iter().collect();
        let mut idx = 0usize;
        stash.skills.retain(|_| {
            let keep = !match_set.contains(&idx);
            idx += 1;
            keep
        });
        let mut changed = false;
        for (skill_id, harness) in rolled_back_pairs {
            if let Some(sk) = lib.skills.get_mut(&skill_id) {
                let mut entry_changed = false;
                if sk.enabled_peers.remove(&harness) {
                    entry_changed = true;
                }
                let next_stashed: Vec<String> = stash
                    .skills
                    .iter()
                    .filter(|e| e.skill_id == skill_id)
                    .map(|e| e.harness.clone())
                    .collect();
                if sk.stashed_harnesses != next_stashed {
                    sk.stashed_harnesses = next_stashed;
                    entry_changed = true;
                }
                if entry_changed {
                    sk.updated_at = Utc::now().timestamp();
                    changed = true;
                }
            }
        }
        if changed {
            changes.write(paths.skill_library_path(), false, || {
                save_skill_library(paths, &lib)
            })?;
        }
        save_assets_stash(paths, &stash)
    })?;
    // The stash is committed. Cleanup failures must not invite a second rollback.
    let mut warnings = Vec::new();
    for backup in backups {
        if let Err(err) = fs::remove_dir_all(&backup) {
            warnings.push(format!("{}: {err}", backup.display()));
        }
    }

    Ok(AssetMutationResult {
        dry_run: false,
        actions,
        message: if warnings.is_empty() {
            "Rolled back skill entries cleanly".to_string()
        } else {
            format!(
                "Rolled back skill entries. Could not remove backups: {}",
                warnings.join(", ")
            )
        },
    })
}

#[cfg(test)]
mod audit_skills {
    use super::*;

    fn setup() -> (tempfile::TempDir, AssetPaths) {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let paths = AssetPaths::for_sandbox(
            root.join("home"),
            root.join("flock"),
            root.join("dsh"),
            root.join("gemini"),
            root.join("repo"),
        );
        (tmp, paths)
    }

    fn adopt(paths: &AssetPaths) -> Result<AssetMutationResult> {
        adopt_skill(
            paths,
            AdoptSkillRequest {
                skill_id: "demo".into(),
                source_harness: "dsh".into(),
                source_target_path: None,
                enabled_peers: BTreeSet::new(),
                take_over_harnesses: vec![],
                dry_run: false,
            },
        )
    }

    fn original(paths: &AssetPaths) -> PathBuf {
        let dir = paths.canonical_skill_dir("dsh").unwrap().join("demo");
        fs::create_dir_all(dir.join("dist")).unwrap();
        fs::write(dir.join("SKILL.md"), "original").unwrap();
        fs::write(dir.join("dist/output"), "keep").unwrap();
        dir
    }

    #[test]
    fn backup_roundtrip_preserves_filtered_files() {
        let (_tmp, paths) = setup();
        let dir = original(&paths);
        adopt(&paths).unwrap();
        rollback_skill(&paths, RollbackSkillRequest::default()).unwrap();
        assert_eq!(fs::read(dir.join("dist/output")).unwrap(), b"keep");
    }

    #[test]
    fn rollback_path_selects_one_of_two_links_to_the_same_skill() {
        let (_tmp, paths) = setup();
        let first = original(&paths);
        let second = paths
            .canonical_skill_dir("antigravity")
            .unwrap()
            .join("demo");
        fs::create_dir_all(&second).unwrap();
        fs::write(second.join("SKILL.md"), "second").unwrap();
        adopt(&paths).unwrap();
        assert!(is_link_entry(&first) && is_link_entry(&second));

        let request = RollbackSkillRequest {
            source_target_path: Some(first.display().to_string()),
            ..Default::default()
        };
        rollback_skill(&paths, request).unwrap();
        assert!(!is_link_entry(&first));
        assert!(is_link_entry(&second));
        let stash = load_assets_stash(&paths).unwrap();
        assert_eq!(stash.skills.len(), 1);
        assert_eq!(stash.skills[0].harness, "antigravity");
    }

    #[cfg(unix)]
    #[test]
    fn backup_cleanup_failure_keeps_rollback_committed() {
        use std::os::unix::fs::PermissionsExt;

        let (_tmp, paths) = setup();
        let dir = original(&paths);
        adopt(&paths).unwrap();
        let stash = load_assets_stash(&paths).unwrap();
        let OriginalSkillState::PhysicalDir { backup_path } = &stash.skills[0].original_state
        else {
            panic!("expected backup");
        };
        let backup = Path::new(backup_path);
        let parent = backup.parent().unwrap();
        let permissions = fs::metadata(parent).unwrap().permissions();
        fs::set_permissions(parent, fs::Permissions::from_mode(0o555)).unwrap();
        let result = rollback_skill(&paths, RollbackSkillRequest::default());
        fs::set_permissions(parent, permissions).unwrap();

        let result = result.unwrap();
        // Privileged users may still be able to delete the backup.
        if backup.exists() {
            assert!(result.message.contains(backup_path.as_str()));
        }
        assert_eq!(fs::read(dir.join("dist/output")).unwrap(), b"keep");
        assert!(load_assets_stash(&paths).unwrap().skills.is_empty());
    }

    #[test]
    fn missing_backup_and_unmanaged_conflict_are_non_destructive() {
        let (_tmp, paths) = setup();
        let dir = original(&paths);
        adopt(&paths).unwrap();
        let stash = load_assets_stash(&paths).unwrap();
        let OriginalSkillState::PhysicalDir { backup_path } = &stash.skills[0].original_state
        else {
            panic!("expected backup");
        };
        let backup = Path::new(backup_path);
        let moved = backup.with_extension("moved");
        fs::rename(backup, &moved).unwrap();
        assert!(rollback_skill(&paths, RollbackSkillRequest::default()).is_err());
        assert!(is_link_entry(&dir));
        fs::rename(&moved, backup).unwrap();
        remove_link_only(&dir).unwrap();
        fs::create_dir(&dir).unwrap();
        fs::write(dir.join("user"), "keep").unwrap();
        assert!(rollback_skill(&paths, RollbackSkillRequest::default()).is_err());
        assert_eq!(fs::read(dir.join("user")).unwrap(), b"keep");
        assert!(backup.is_dir());
        assert_eq!(load_assets_stash(&paths).unwrap().skills.len(), 1);
    }

    #[test]
    fn repeated_adoption_and_self_import_keep_content() {
        let (_tmp, paths) = setup();
        let dir = original(&paths);
        adopt(&paths).unwrap();
        adopt(&paths).unwrap();
        import_skill_from_path(&paths, &dir, None, BTreeSet::from(["dsh".into()])).unwrap();
        assert_eq!(read_skill_content(&paths, "demo").unwrap(), "original");
        assert_eq!(load_assets_stash(&paths).unwrap().skills.len(), 1);
        rollback_skill(&paths, RollbackSkillRequest::default()).unwrap();
        assert!(
            rollback_skill(&paths, RollbackSkillRequest::default())
                .unwrap()
                .actions
                .is_empty()
        );
        assert_eq!(fs::read(dir.join("dist/output")).unwrap(), b"keep");
    }

    #[test]
    fn toggle_conflict_and_invalid_metadata_leave_files_unchanged() {
        let (_tmp, paths) = setup();
        let dir = original(&paths);
        adopt(&paths).unwrap();
        let other = paths
            .canonical_skill_dir("antigravity")
            .unwrap()
            .join("demo");
        fs::create_dir_all(&other).unwrap();
        let peers = BTreeSet::from(["antigravity".into()]);
        assert!(set_skill_peers(&paths, "demo", peers).is_err());
        assert!(is_link_entry(&dir));
        fs::write(paths.skill_library_path(), "{").unwrap();
        assert!(create_or_update_skill(&paths, "demo", "replace", BTreeSet::new()).is_err());
        assert_eq!(read_skill_content(&paths, "demo").unwrap(), "original");
        assert!(is_link_entry(&dir));
    }

    #[test]
    fn parallel_import_staging_is_exclusive() {
        let (_tmp, paths) = setup();
        let first = TempDirCleanup::new(paths.flock_home()).unwrap();
        let second = TempDirCleanup::new(paths.flock_home()).unwrap();
        assert_ne!(first.0, second.0);
        let path = first.0.clone();
        drop(first);
        assert!(!path.exists());
        assert!(second.0.is_dir());
    }

    #[test]
    fn interrupted_restore_can_retry_the_whole_batch() {
        let (_tmp, paths) = setup();
        let dir = original(&paths);
        let second = paths
            .canonical_skill_dir("antigravity")
            .unwrap()
            .join("demo");
        fs::create_dir_all(&second).unwrap();
        fs::write(second.join("SKILL.md"), "second").unwrap();
        adopt(&paths).unwrap();
        let stash = load_assets_stash(&paths).unwrap();
        let OriginalSkillState::PhysicalDir { backup_path } = &stash.skills[1].original_state
        else {
            panic!("expected backup");
        };
        let backup = Path::new(backup_path);
        let moved = backup.with_extension("moved");
        fs::rename(backup, &moved).unwrap();
        assert!(rollback_skill(&paths, RollbackSkillRequest::default()).is_err());
        assert!(is_link_entry(&dir) && is_link_entry(&second));
        assert_eq!(load_assets_stash(&paths).unwrap().skills.len(), 2);
        fs::rename(&moved, backup).unwrap();
        rollback_skill(&paths, RollbackSkillRequest::default()).unwrap();
        assert_eq!(fs::read(dir.join("dist/output")).unwrap(), b"keep");
        assert_eq!(fs::read(second.join("SKILL.md")).unwrap(), b"second");
    }

    #[test]
    fn late_failure_reverts_content_and_links() {
        let (_tmp, paths) = setup();
        let dir = original(&paths);
        adopt(&paths).unwrap();
        let md = paths.skills_dir().join("demo/SKILL.md");
        let result: Result<()> = SkillChanges::run(|changes| {
            changes.displace(&dir)?;
            changes.write(md.clone(), false, || {
                flock_core::fs_util::atomic_write_bytes(&md, b"new", None, false)
            })?;
            Err(FlockError::Storage("simulated save failure".into()))
        });
        assert!(result.is_err());
        assert!(is_link_entry(&dir));
        assert_eq!(fs::read(dir.join("SKILL.md")).unwrap(), b"original");
    }
}
