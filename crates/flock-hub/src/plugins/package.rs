use super::Spec;
use flock_core::{FlockError, Result};
use flock_installer::InstallerPaths;
use flock_plugin::PROTOCOL;
use serde::{Deserialize, Serialize};
use std::{
    env, fs,
    path::{Path, PathBuf},
};
use uuid::Uuid;

#[derive(Clone)]
pub(super) struct Package {
    pub spec: Spec,
    pub dir: PathBuf,
    pub version: String,
    prefix: PathBuf,
    generation: Option<Uuid>,
}

#[derive(Default, Serialize, Deserialize)]
pub(super) struct Selection {
    pub current: Option<Uuid>,
    pub previous: Option<Uuid>,
    pub disabled: bool,
}

#[derive(Deserialize)]
struct Manifest {
    name: String,
    version: String,
    #[serde(rename = "flockAdapter")]
    protocol: u32,
}

pub(super) fn prefix(paths: &InstallerPaths) -> PathBuf {
    env::var_os("FLOCK_ADAPTER_PREFIX")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .unwrap_or_else(|| paths.flock_home.join("adapters"))
}

impl Spec {
    pub(super) fn selection_path(self, prefix: &Path) -> PathBuf {
        prefix.join("state").join(format!("{}.json", self.slug))
    }

    pub(super) fn selection(self, prefix: &Path) -> Result<Selection> {
        match fs::read(self.selection_path(prefix)) {
            Ok(bytes) => Ok(serde_json::from_slice(&bytes)?),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Selection::default()),
            Err(e) => Err(e.into()),
        }
    }

    pub(super) fn slot(self, prefix: &Path, id: Uuid) -> PathBuf {
        prefix.join("versions").join(self.slug).join(id.to_string())
    }

    pub(super) fn discover(self, prefix: &Path) -> Result<Package> {
        let state = self.selection(prefix)?;
        if state.disabled {
            return Err(FlockError::InvalidRequest(format!(
                "disabled. Run flock adapters enable {}",
                self.slug
            )));
        }
        self.load(prefix, state.current)
    }

    pub(super) fn load(self, prefix: &Path, generation: Option<Uuid>) -> Result<Package> {
        let root = generation
            .map(|id| self.slot(prefix, id))
            .unwrap_or_else(|| prefix.to_owned());
        let dir = root.join("node_modules").join(self.package());
        if !dir.is_dir() {
            return Err(FlockError::NotFound("adapter is not installed".into()));
        }
        let manifest: Manifest = serde_json::from_slice(&fs::read(dir.join("package.json"))?)?;
        if manifest.name != self.package() || manifest.protocol != PROTOCOL {
            return Err(FlockError::InvalidRequest(format!(
                "incompatible adapter package, need protocol {PROTOCOL}"
            )));
        }
        let package = Package {
            spec: self,
            dir,
            version: manifest.version,
            prefix: prefix.to_owned(),
            generation,
        };
        if !package.binary().is_file() {
            return Err(FlockError::InvalidRequest(format!(
                "adapter binary missing for {}-{}",
                env::consts::OS,
                env::consts::ARCH
            )));
        }
        Ok(package)
    }
}

impl Package {
    pub fn binary(&self) -> PathBuf {
        self.dir
            .join("bin")
            .join(format!("{}-{}", env::consts::OS, env::consts::ARCH))
            .join(format!(
                "flock-adapter-{}{}",
                self.spec.slug,
                env::consts::EXE_SUFFIX
            ))
    }

    pub fn ensure_current(&self) -> Result<()> {
        let state = self.spec.selection(&self.prefix)?;
        if state.disabled || state.current != self.generation || !self.binary().is_file() {
            return Err(FlockError::InvalidRequest(format!(
                "{} changed or was disabled. Restart the Hub",
                self.spec.package()
            )));
        }
        Ok(())
    }
}
