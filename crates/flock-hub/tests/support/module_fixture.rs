use flock_core::{ModuleId, ModulesConfig, save_modules_config};
use flock_hub::HubState;
use std::{
    process::Command,
    sync::{Arc, OnceLock},
};

/// Build each real sidecar once per suite, even when only Hub tests were selected.
pub fn binary(id: ModuleId) -> &'static std::path::PathBuf {
    static MEMORY: OnceLock<std::path::PathBuf> = OnceLock::new();
    static WORKTREE: OnceLock<std::path::PathBuf> = OnceLock::new();
    static IROH: OnceLock<std::path::PathBuf> = OnceLock::new();
    let (cache, package) = match id {
        ModuleId::Memory => (&MEMORY, "flock-memory-module"),
        ModuleId::Worktree => (&WORKTREE, "flock-worktree-cli"),
        ModuleId::Iroh => (&IROH, "flock-iroh-gateway"),
    };
    cache.get_or_init(|| {
        let executable = std::env::current_exe().unwrap();
        let mut cargo = Command::new(env!("CARGO"));
        cargo.args([
            "build",
            "--locked",
            "--jobs=1",
            "--message-format=json-render-diagnostics",
            "-p",
            package,
        ]);
        if executable.ancestors().any(|path| path.ends_with("release")) {
            cargo.arg("--release");
        }
        let output = cargo.output().unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let path = String::from_utf8_lossy(&output.stdout)
            .lines()
            .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
            .filter(|message| message["reason"] == "compiler-artifact")
            .filter_map(|message| message["executable"].as_str().map(std::path::PathBuf::from))
            .find(|path| path.file_name() == Some(std::ffi::OsStr::new(id.binary_filename())))
            .expect("Cargo did not report the sidecar executable");
        assert!(path.is_file(), "missing sidecar {}", path.display());
        path
    })
}

pub async fn enable(state: &Arc<HubState>, id: ModuleId) {
    let binary = binary(id);
    let mut config = ModulesConfig::default();
    config.entry_mut(id).binary_path = Some(binary.to_string_lossy().into_owned());
    save_modules_config(state.modules.config_path(), &config).unwrap();
    state.modules.reload_config().await.unwrap();
    let snapshot = state.modules.enable_module(state, id).await.unwrap();
    if id == ModuleId::Iroh {
        // Iroh startup is delegated to the supervisor; the caller waits for a direct URL.
        assert!(
            snapshot.enabled && snapshot.installed,
            "{:?}",
            snapshot.last_error
        );
    } else {
        assert!(snapshot.running, "{:?}", snapshot.last_error);
    }
}
