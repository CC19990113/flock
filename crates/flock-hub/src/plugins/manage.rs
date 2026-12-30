//! Managed installs are staged in fresh npm prefixes. Switching one small selection file
//! leaves the previous executable usable until the new worker has passed its handshake.
use super::{
    Client, Spec,
    package::{Selection, prefix},
    specs,
};
use flock_core::{
    AdapterCapabilities, FlockError, HarnessTarget, Result, atomic_write_bytes, is_link_path,
};
use flock_installer::InstallerPaths;
use serde_json::{Value, json};
use std::{
    fs,
    path::{Path, PathBuf},
};
use uuid::Uuid;

pub enum Change {
    Install(Option<PathBuf>),
    Enable,
    Disable,
    Rollback,
    Uninstall,
}

fn invalid(msg: impl Into<String>) -> FlockError {
    FlockError::InvalidRequest(msg.into())
}

fn status(spec: Spec, paths: &InstallerPaths, validated: Option<AdapterCapabilities>) -> Value {
    let root = prefix(paths);
    let mut row = json!({
        "adapter": spec.slug, "package": spec.package(), "peer": spec.descriptor.peer_id,
        "source": spec.source(), "target": spec.descriptor.target, "install_hint": spec.hint(),
    });
    let mut probe = || -> Result<(&str, String)> {
        let selected = spec.selection(&root)?;
        if selected.disabled {
            return Ok(("disabled", format!("flock adapters enable {}", spec.slug)));
        }
        let pkg = spec.load(&root, selected.current)?;
        let version = pkg.version.clone();
        let caps = match validated {
            Some(caps) => caps,
            None => Client::new(pkg, paths.clone(), None).capabilities()?,
        };
        row["capabilities"] = json!(caps);
        row["version"] = json!(version);
        row["managed"] = json!(selected.current.is_some());
        Ok(("ready", version))
    };
    let (state, detail) = match probe() {
        Ok(result) => result,
        Err(FlockError::NotFound(_)) => ("missing", spec.hint()),
        Err(err) => ("error", format!("{err}. Reinstall with {}", spec.hint())),
    };
    row["state"] = json!(state);
    row["detail"] = json!(detail);
    row
}

pub fn list() -> Vec<Value> {
    let paths = InstallerPaths::from_env();
    specs().map(|spec| status(spec, &paths, None)).collect()
}

pub fn change(target: HarnessTarget, change: Change) -> Result<Value> {
    let spec = specs()
        .find(|s| s.descriptor.target == target)
        .ok_or_else(|| invalid("select one adapter"))?;
    let paths = InstallerPaths::from_env();
    let root = prefix(&paths);
    let state_file = spec.selection_path(&root);
    fs::create_dir_all(root.join("state"))?;
    let lock = fs::File::options()
        .write(true)
        .create(true)
        .truncate(false)
        .open(state_file.with_extension("lock"))?;
    lock.try_lock()
        .map_err(|_| invalid("another adapter change is in progress. Retry shortly"))?;
    let mut state = spec.selection(&root)?;
    let old = [state.current, state.previous];
    let mut staged = None;
    let uninstall = matches!(change, Change::Uninstall);
    match change {
        Change::Install(from) => {
            if root.join("node_modules").join(spec.package()).exists() {
                return Err(invalid(format!(
                    "already installed via npm. Manage {} with npm --prefix {}",
                    spec.package(),
                    root.display()
                )));
            }
            let id = Uuid::new_v4();
            let slot = spec.slot(&root, id);
            let parent = slot.parent().unwrap();
            fs::create_dir_all(parent)?;
            let stage = tempfile::Builder::new()
                .prefix("install-")
                .tempdir_in(parent)?;
            let program = if cfg!(windows) { "npm.cmd" } else { "npm" };
            let mut npm = flock_core::subprocess::background_command(program);
            npm.args([
                "install",
                "--no-audit",
                "--no-fund",
                "--ignore-scripts",
                "--no-save",
                "--package-lock=false",
                "--prefix",
            ])
            .arg(stage.path());
            if let Some(path) = from {
                if !path.is_file() || path.extension().is_none_or(|s| s != "tgz") {
                    return Err(invalid("--from must point to a local npm .tgz"));
                }
                npm.arg("--offline").arg(path.canonicalize()?);
            } else {
                npm.arg(format!("{}@{}", spec.package(), flock_plugin::VERSION));
            }
            let output = npm
                .output()
                .map_err(|err| invalid(format!("could not launch npm: {err}")))?;
            if !output.status.success() {
                return Err(invalid(format!(
                    "npm failed to install {} ({}). Check the package and npm configuration",
                    spec.package(),
                    output.status
                )));
            }
            fs::write(stage.path().join(".flock-adapter"), spec.slug)?;
            fs::rename(stage.path(), &slot)?;
            staged = Some(Slot { path: slot });
            state.previous = state.current;
            state.current = Some(id);
            state.disabled = false;
        }
        Change::Enable => state.disabled = false,
        Change::Disable => {
            if state.current.is_none() && !root.join("node_modules").join(spec.package()).exists() {
                return Err(invalid(spec.hint()));
            }
            state.disabled = true;
        }
        Change::Rollback => {
            if state.previous.is_none() {
                return Err(invalid("no previous managed version"));
            }
            std::mem::swap(&mut state.current, &mut state.previous);
            state.disabled = false;
        }
        Change::Uninstall => {
            if state.current.is_none() {
                return Err(invalid(format!(
                    "no managed install. For a direct install use npm uninstall --prefix {} {}",
                    root.display(),
                    spec.package()
                )));
            }
            state = Selection::default();
        }
    }
    let validated = if !state.disabled && !uninstall {
        let pkg = spec.load(&root, state.current)?;
        let caps = Client::new(pkg, paths.clone(), None).probe().map_err(|e| {
            invalid(format!(
                "{} startup failed: {e}. Previous selection unchanged",
                spec.package()
            ))
        })?;
        Some(caps)
    } else {
        None
    };
    let obsolete = old
        .into_iter()
        .flatten()
        .filter(|id| Some(*id) != state.current && Some(*id) != state.previous)
        .map(|id| spec.slot(&root, id))
        .collect::<Vec<_>>();
    if spec.slug == "dsh" && !obsolete.is_empty() {
        // Both paths may pass through aliases (including /var on macOS and
        // verbatim paths on Windows). Compare them in the same namespace.
        match paths.dsh_node_modules_link().canonicalize() {
            Ok(link) => {
                for dir in &obsolete {
                    if dir.try_exists()? && link.starts_with(dir.canonicalize()?) {
                        return Err(invalid(
                            "DSH is linked to this version. Run flock rollback dsh before removing it",
                        ));
                    }
                }
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => return Err(err.into()),
        }
    }
    atomic_write_bytes(&state_file, &serde_json::to_vec(&state)?, None, false)?;
    if let Some(slot) = staged {
        slot.keep();
    }
    let mut result = status(spec, &paths, validated);
    result["restart_required"] = json!(true);
    for dir in obsolete {
        if let Err(e) = remove_slot(&root, spec, &dir) {
            result["cleanup_warning"] = json!(format!("{}: {e}", dir.display()));
        }
    }
    Ok(result)
}

struct Slot {
    path: PathBuf,
}
impl Slot {
    fn keep(mut self) {
        self.path.clear();
    }
}
impl Drop for Slot {
    fn drop(&mut self) {
        if !self.path.as_os_str().is_empty() {
            let _ = fs::remove_dir_all(&self.path);
        }
    }
}

fn remove_slot(root: &Path, spec: Spec, dir: &Path) -> Result<()> {
    if !dir.exists() {
        return Ok(());
    }
    if is_link_path(dir)
        || is_link_path(&root.join("versions"))
        || is_link_path(&root.join("versions").join(spec.slug))
        || fs::read_to_string(dir.join(".flock-adapter"))? != spec.slug
    {
        return Err(invalid("refusing to remove an unmanaged adapter directory"));
    }
    fs::remove_dir_all(dir)?;
    Ok(())
}
