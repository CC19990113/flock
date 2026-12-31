use crate::{Result, WorktreeArtifactMode as Mode, WorktreeError};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fs,
    io::ErrorKind,
    path::{Component, Path},
};

const DEFAULTS: &[&str] = &[
    "target",
    "node_modules",
    ".venv",
    "venv",
    ".next",
    ".nuxt",
    ".turbo",
    ".build",
    ".gradle",
    "dist",
];

/// Optional repository-local .flock-worktree.toml. The artifacts table extends
/// discovery and overrides individual directories, including automatic ones.
///
/// ```toml
///     base_ref = "main"
///     artifact_mode = "cow"  # cow (default), symlink, shared or skip
///     [artifacts]
///     target = "skip"
///     "out/cache" = "shared"
///     "apps/ui/node_modules" = "symlink"
/// ```
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct WorktreeConfig {
    pub artifact_mode: Mode,
    pub base_ref: Option<String>,
    pub artifacts: BTreeMap<String, Mode>,
}

pub fn validate_name(name: &str) -> Result<()> {
    if name.is_empty()
        || matches!(name, "." | "..")
        || !name
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"._-".contains(&c))
    {
        return Err(WorktreeError::InvalidName(name.into()));
    }
    Ok(())
}

fn validate_relative(rel: &str) -> Result<()> {
    if rel.contains('\\') {
        return Err(WorktreeError::InvalidPath(rel.into()));
    }
    validate_sparse_path(rel)
}

// A backslash in a Unix sparse path is a literal filename character.
pub(crate) fn validate_sparse_path(rel: &str) -> Result<()> {
    let path = Path::new(rel);
    if (!cfg!(unix) && rel.contains('\\'))
        || rel.contains(['\0', '\n', '\r'])
        || rel
            .split('/')
            .any(|p| matches!(p, "" | "." | "..") || p.eq_ignore_ascii_case(".git"))
        || path
            .components()
            .any(|p| !matches!(p, Component::Normal(_)))
    {
        return Err(WorktreeError::InvalidPath(path.into()));
    }
    Ok(())
}

/// Only descend through actual directories, including every parent component.
pub(crate) fn real_dir(root: &Path, rel: &Path) -> Result<bool> {
    let mut path = root.to_owned();
    for part in rel {
        path.push(part);
        match path.symlink_metadata() {
            Ok(meta) if meta.is_dir() && !crate::cow::is_link_or_junction(&meta) => {}
            Ok(_) => return Ok(false),
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(false),
            Err(e) => return Err(e.into()),
        }
    }
    Ok(true)
}

#[cfg(any(windows, test))]
pub(crate) fn windows_default(rel: &str) -> Mode {
    match rel {
        "target" => Mode::Skip,
        ".venv" | "node_modules" => Mode::Symlink,
        _ if rel.ends_with("/node_modules") => Mode::Symlink,
        _ => Mode::Cow,
    }
}

#[derive(Clone, Copy)]
pub(crate) struct ArtifactPlan {
    pub mode: Mode,
    #[cfg(any(windows, test))]
    pub junction: bool,
}

impl WorktreeConfig {
    pub fn load(root: &Path) -> Result<Self> {
        Ok(Self::load_with_mode(root)?.0)
    }

    // An explicit "cow" must keep isolated writes even when Cow is the default.
    pub(crate) fn load_with_mode(root: &Path) -> Result<(Self, bool)> {
        let path = root.join(".flock-worktree.toml");
        match path.symlink_metadata() {
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok((Self::default(), false)),
            Err(e) => return Err(e.into()),
            Ok(meta) if !meta.is_file() => return Err(WorktreeError::InvalidPath(path)),
            Ok(_) => {}
        }
        let table: toml::Table = toml::from_str(&fs::read_to_string(path)?)?;
        let explicit = table.contains_key("artifact_mode");
        let config: Self = table.try_into()?;
        for rel in config.artifacts.keys() {
            validate_relative(rel)?;
        }
        Ok((config, explicit))
    }

    pub(crate) fn discover_for_create(
        &self,
        root: &Path,
        request: Option<Mode>,
        explicit: bool,
        default: fn(&str) -> Mode,
    ) -> Result<BTreeMap<String, ArtifactPlan>> {
        let mut plans = BTreeMap::new();
        for (rel, discovered) in self.discover(root)? {
            let manual = self
                .artifacts
                .get(&rel)
                .copied()
                .or(request)
                .or(explicit.then_some(discovered));
            let mode = manual.unwrap_or_else(|| default(&rel));
            plans.insert(
                rel,
                ArtifactPlan {
                    mode,
                    #[cfg(any(windows, test))]
                    junction: manual.is_none() && mode == Mode::Symlink,
                },
            );
        }
        Ok(plans)
    }

    /// Return only existing directories in deterministic relative-path order.
    pub fn discover(&self, root: &Path) -> Result<BTreeMap<String, Mode>> {
        let mut candidates: BTreeMap<_, _> = DEFAULTS
            .iter()
            .map(|s| (s.to_string(), self.artifact_mode))
            .collect();
        for group in ["apps", "packages"] {
            if !real_dir(root, Path::new(group))? {
                continue;
            }
            for entry in fs::read_dir(root.join(group))? {
                let entry = entry?;
                if !entry.file_type()?.is_dir() {
                    continue;
                }
                if let Some(name) = entry.file_name().to_str() {
                    let path = format!("{group}/{name}/node_modules");
                    if validate_relative(&path).is_ok() {
                        candidates.insert(path, self.artifact_mode);
                    }
                }
            }
        }
        // Different spellings can name one directory. Process explicit entries
        // last so their modes take precedence over automatic discovery.
        let mut found = BTreeMap::new();
        for (rel, mode) in candidates.into_iter().chain(self.artifacts.clone()) {
            validate_relative(&rel)?;
            let path = Path::new(&rel);
            if real_dir(root, path)? {
                found.insert(root.join(path).canonicalize()?, (rel, mode));
            }
        }
        for path in found.keys() {
            if path.ancestors().skip(1).any(|p| found.contains_key(p)) {
                return Err(WorktreeError::InvalidPath(path.clone()));
            }
        }
        Ok(found.into_values().collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn explicit_artifact_overrides_case_alias_of_default() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        fs::create_dir(root.join("Dist")).unwrap();
        let mut config = WorktreeConfig::default();
        config.artifacts.insert("Dist".into(), Mode::Skip);
        assert_eq!(config.discover(root).unwrap(), config.artifacts);
    }
}

#[cfg(test)]
mod artifact_policy_tests {
    use super::*;

    #[test]
    fn automatic_modes_never_override_manual_choices() {
        let d = tempfile::tempdir().unwrap();
        let root = d.path();
        for rel in [
            "target",
            ".venv",
            "node_modules",
            "apps/ui/node_modules",
            "packages/ui/node_modules",
            "dist",
            "venv",
        ] {
            fs::create_dir_all(root.join(rel)).unwrap();
        }
        let file = root.join(".flock-worktree.toml");
        let modes = |request| {
            let (config, explicit) = WorktreeConfig::load_with_mode(root).unwrap();
            config
                .discover_for_create(root, request, explicit, windows_default)
                .unwrap()
        };
        fs::write(
            &file,
            "[artifacts]\nnode_modules='cow'\n'packages/ui/node_modules'='shared'",
        )
        .unwrap();
        let found = modes(None);
        assert_eq!(found["target"].mode, Mode::Skip);
        assert!(found[".venv"].junction);
        assert!(!found["node_modules"].junction);
        assert!(!modes(Some(Mode::Symlink))[".venv"].junction);
        assert_eq!(found[".venv"].mode, Mode::Symlink);
        assert_eq!(found["apps/ui/node_modules"].mode, Mode::Symlink);
        assert_eq!(found["packages/ui/node_modules"].mode, Mode::Shared);
        for name in ["node_modules", "dist", "venv"] {
            assert_eq!(found[name].mode, Mode::Cow);
        }
        assert_eq!(modes(Some(Mode::Cow))["target"].mode, Mode::Cow);
        assert_eq!(modes(Some(Mode::Skip))["node_modules"].mode, Mode::Cow);
        fs::write(&file, "artifact_mode='cow'").unwrap();
        assert!(modes(None).values().all(|v| v.mode == Mode::Cow));
        assert!(
            modes(Some(Mode::Skip))
                .values()
                .all(|v| v.mode == Mode::Skip)
        );
        fs::remove_file(file).unwrap();
        assert_eq!(modes(None)["node_modules"].mode, Mode::Symlink);
    }
}
