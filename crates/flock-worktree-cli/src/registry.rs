use anyhow::{Context, Result, bail};
use flock_worktree::WorktreeInfo;
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};
use uuid::Uuid;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RegistryEntry {
    pub id: String,
    #[serde(flatten)]
    pub info: WorktreeInfo,
}

#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Registry {
    #[serde(default)]
    pub entries: Vec<RegistryEntry>,
}

pub fn default_home_dir() -> Result<PathBuf> {
    if let Ok(custom) = std::env::var("FLOCK_WORKTREE_HOME") {
        let trimmed = custom.trim();
        if !trimmed.is_empty() {
            return Ok(PathBuf::from(trimmed));
        }
    }
    let home = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
        .context("unable to determine home directory; set FLOCK_WORKTREE_HOME")?;
    Ok(home.join(".config").join("flock-worktree"))
}

pub fn registry_path() -> Result<PathBuf> {
    Ok(default_home_dir()?.join("registry.json"))
}

impl Registry {
    pub fn load_from(path: &Path) -> Result<Self> {
        match fs::read_to_string(path) {
            Ok(content) if content.trim().is_empty() => Ok(Self::default()),
            Ok(content) => {
                let registry: Self = serde_json::from_str(&content)
                    .with_context(|| format!("invalid registry JSON at {}", path.display()))?;
                Ok(registry)
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(err) => Err(err).with_context(|| format!("read registry {}", path.display())),
        }
    }

    pub fn save_to(&self, path: &Path) -> Result<()> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)
                .with_context(|| format!("create registry dir {}", parent.display()))?;
        }
        let encoded = serde_json::to_string_pretty(self).context("serialize registry")?;
        let tmp_name = format!(
            ".{}.tmp-{}-{}",
            path.file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("registry.json"),
            std::process::id(),
            Uuid::new_v4().simple()
        );
        let tmp_path = path.with_file_name(tmp_name);
        fs::write(&tmp_path, format!("{encoded}\n"))
            .with_context(|| format!("write temp registry {}", tmp_path.display()))?;
        if let Err(err) = fs::rename(&tmp_path, path) {
            let _ = fs::remove_file(&tmp_path);
            return Err(err).with_context(|| format!("commit registry {}", path.display()));
        }
        Ok(())
    }

    pub fn record_created(&mut self, info: WorktreeInfo) -> RegistryEntry {
        self.entries
            .retain(|e| e.info.path != info.path && !(e.info.repo_root == info.repo_root && e.info.name == info.name));
        let entry = RegistryEntry {
            id: Uuid::new_v4().simple().to_string()[..12].to_string(),
            info,
        };
        self.entries.push(entry.clone());
        entry
    }

    pub fn remove_by_path(&mut self, path: &Path) {
        let canon = path.canonicalize().ok();
        self.entries.retain(|e| {
            if e.info.path == path {
                return false;
            }
            if let (Some(target), Ok(existing)) = (&canon, e.info.path.canonicalize()) {
                if &existing == target {
                    return false;
                }
            }
            true
        });
    }

    pub fn list_filtered(&self, repo_filter: Option<&Path>) -> Vec<&RegistryEntry> {
        let canon_filter = repo_filter.and_then(|p| p.canonicalize().ok());
        self.entries
            .iter()
            .filter(|e| match (repo_filter, &canon_filter) {
                (None, _) => true,
                (Some(raw), Some(canon)) => {
                    e.info.repo_root == raw
                        || e.info
                            .repo_root
                            .canonicalize()
                            .is_ok_and(|r| &r == canon)
                }
                (Some(raw), None) => e.info.repo_root == raw,
            })
            .collect()
    }

    pub fn resolve(&self, id_or_name: &str, repo_filter: Option<&Path>) -> Result<&RegistryEntry> {
        let key = id_or_name.trim();
        if key.is_empty() {
            bail!("worktree id or name cannot be empty");
        }
        if let Some(entry) = self.entries.iter().find(|e| e.id == key) {
            return Ok(entry);
        }
        let scoped = self.list_filtered(repo_filter);
        let matches: Vec<&RegistryEntry> = scoped
            .into_iter()
            .filter(|e| e.info.name == key || e.info.path == Path::new(key))
            .collect();
        match matches.len() {
            0 => bail!("worktree {key:?} not found in registry"),
            1 => Ok(matches[0]),
            _ => bail!(
                "multiple worktrees named {key:?}; pass --repo <dir> or use an id"
            ),
        }
    }
}
