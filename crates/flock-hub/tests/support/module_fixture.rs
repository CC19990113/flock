use flock_core::{ModuleId, ModulesConfig, save_modules_config};
use flock_hub::HubState;
use std::{
    path::PathBuf,
    process::Command,
    sync::{Arc, OnceLock},
};

/// Each integration test executable uses one real sidecar package. Build once
/// per suite, including when cargo test only selected the Hub package.
pub async fn enable(state: &Arc<HubState>, id: ModuleId) {
    static MEMORY: OnceLock<PathBuf> = OnceLock::new();
    static WORKTREE: OnceLock<PathBuf> = OnceLock::new();
    let (package, bin) = match id {
        ModuleId::Memory => ("flock-memory-module", &MEMORY),
        ModuleId::Worktree => ("flock-worktree-cli", &WORKTREE),
        _ => unreachable!(),
    };
    let binary = bin.get_or_init(|| {
        // Cargo may put tests under deps/ or build/<package>/<hash>/out/.
        // Ask it for the binary artifact rather than guessing a sibling path.
        let mut cargo = Command::new(env!("CARGO"));
        cargo.args([
            "build",
            "--locked",
            "--message-format=json-render-diagnostics",
            "-p",
            package,
        ]);
        if std::env::current_exe()
            .unwrap()
            .ancestors()
            .any(|p| p.ends_with("release"))
        {
            cargo.arg("--release");
        }
        let output = cargo.output().unwrap();
        assert!(
            output.status.success(),
            "building {package}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let path = output
            .stdout
            .split(|&b| b == b'\n')
            .filter_map(|line| serde_json::from_slice::<serde_json::Value>(line).ok())
            .filter(|msg| msg["reason"] == "compiler-artifact")
            .filter_map(|msg| msg["executable"].as_str().map(PathBuf::from))
            .find(|path| path.ends_with(id.binary_filename()))
            .unwrap_or_else(|| panic!("Cargo did not produce {}", id.binary_filename()));
        assert!(path.is_file(), "missing sidecar {}", path.display());
        path
    });
    let mut config = ModulesConfig::default();
    config.entry_mut(id).binary_path = Some(binary.to_string_lossy().into_owned());
    save_modules_config(state.modules.config_path(), &config).unwrap();
    state.modules.reload_config().await.unwrap();
    let snapshot = state.modules.enable_module(state, id).await.unwrap();
    assert!(snapshot.running, "{:?}", snapshot.last_error);
}
