use anyhow::{Context, Result, bail};
use flock_worktree::{
    CreateWorktreeRequest, WorktreeInfo,
    git::{self, CheckoutGuard},
};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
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
    /// Lock a stable sibling: saving replaces the registry inode by rename.
    pub fn lock(path: &Path) -> Result<fs::File> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let lock = fs::File::options()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(path.with_extension("lock"))?;
        lock.lock().context("lock worktree registry")?;
        Ok(lock)
    }

    pub fn load_from(path: &Path) -> Result<Self> {
        match fs::read_to_string(path) {
            Ok(content) => {
                let registry: Self = serde_json::from_str(&content)
                    .with_context(|| format!("invalid registry JSON at {}", path.display()))?;
                let mut ids = HashSet::new();
                let mut paths = HashSet::new();
                let mut names = HashSet::new();
                for entry in &registry.entries {
                    let info = &entry.info;
                    flock_worktree::validate_name(&info.name)?;
                    if entry.id.is_empty()
                        || !info.path.is_absolute()
                        || !info.repo_root.is_absolute()
                        || info.branch.is_empty()
                        || !ids.insert(&entry.id)
                        || !paths.insert(&info.path)
                        || !names.insert((&info.repo_root, &info.name))
                    {
                        bail!(
                            "invalid or duplicate worktree registration at {}",
                            path.display()
                        );
                    }
                }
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
        if let Err(err) =
            fs::write(&tmp_path, format!("{encoded}\n")).and_then(|_| fs::rename(&tmp_path, path))
        {
            let _ = fs::remove_file(&tmp_path);
            return Err(err).with_context(|| format!("commit registry {}", path.display()));
        }
        Ok(())
    }

    pub fn create(&mut self, path: &Path, req: &CreateWorktreeRequest) -> Result<RegistryEntry> {
        if self
            .list_filtered(Some(&req.repo_root))
            .iter()
            .any(|e| e.info.name == req.name)
        {
            bail!(
                "worktree {:?} already registered for this repository",
                req.name
            );
        }
        let (info, oid) = git::create_with_head(req)?;
        let entry = RegistryEntry {
            id: Uuid::new_v4().simple().to_string()[..12].to_string(),
            info,
        };
        let saved = if self.entries.iter().any(|e| e.info.path == entry.info.path) {
            Err(anyhow::anyhow!("worktree path already registered"))
        } else {
            self.entries.push(entry.clone());
            self.save_to(path).inspect_err(|_| {
                self.entries.pop();
            })
        };
        if let Err(err) = saved {
            let guard = CheckoutGuard::registered(&entry.info, Some(oid));
            if let Err(cleanup) = git::remove_checked(&entry.info.path, &guard, false, false) {
                bail!("registration failed: {err:#}. Cleanup failed: {cleanup}");
            }
            return Err(err);
        }
        Ok(entry)
    }

    pub fn list_filtered(&self, repo_filter: Option<&Path>) -> Vec<&RegistryEntry> {
        let canon_filter = repo_filter.and_then(|p| p.canonicalize().ok());
        self.entries
            .iter()
            .filter(|e| match (repo_filter, &canon_filter) {
                (None, _) => true,
                (Some(raw), Some(canon)) => {
                    e.info.repo_root == raw
                        || e.info.repo_root.canonicalize().is_ok_and(|r| &r == canon)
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
        let scoped = self.list_filtered(repo_filter);
        if let Some(entry) = scoped.iter().find(|e| e.id == key) {
            return Ok(entry);
        }
        let canonical = Path::new(key).canonicalize().ok();
        let matches: Vec<&RegistryEntry> = scoped
            .into_iter()
            .filter(|e| {
                e.info.name == key
                    || e.info.path == Path::new(key)
                    || canonical.as_ref().is_some_and(|p| {
                        *p == e.info.path || e.info.path.canonicalize().is_ok_and(|r| &r == p)
                    })
            })
            .collect();
        match matches.len() {
            0 => bail!("worktree {key:?} not found in registry"),
            1 => Ok(matches[0]),
            _ => bail!("multiple worktrees named {key:?}; pass --repo <dir> or use an id"),
        }
    }
}
