use flock_core::{ModuleId, ModulesConfig, save_modules_config};
use flock_hub::HubState;
use serde_json::Value;
use std::{
    path::PathBuf,
    process::Command,
    sync::{Arc, OnceLock},
};

/// Each integration test executable uses one real sidecar package. Build once
/// per suite, including when cargo test only selected the Hub package.
pub async fn enable(state: &Arc<HubState>, id: ModuleId) {
    static BIN: OnceLock<PathBuf> = OnceLock::new();
    let binary = BIN.get_or_init(|| {
        let package = match id {
            ModuleId::Memory => "flock-memory-module",
            ModuleId::Worktree => "flock-worktree-cli",
            _ => unreachable!(),
        };
        let mut cargo = Command::new(env!("CARGO"));
        cargo.args([
            "build",
            "--locked",
            "--message-format=json-render-diagnostics",
            "-p",
            package,
        ]);
        if !cfg!(debug_assertions) {
            cargo.arg("--release");
        }
        // The test runner can live in build/<hash>/out rather than deps.
        // Ask Cargo for the actual executable, including any target overrides.
        let output = cargo.output().expect("start sidecar build");
        assert!(
            output.status.success(),
            "{package} build failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let target = id.descriptor().binary_name;
        let path = output
            .stdout
            .split(|&b| b == b'\n')
            .filter_map(|line| serde_json::from_slice::<Value>(line).ok())
            .find_map(|item| {
                if item["reason"] == "compiler-artifact" && item["target"]["name"] == target {
                    item["executable"].as_str().map(PathBuf::from)
                } else {
                    None
                }
            })
            .unwrap_or_else(|| panic!("Cargo did not report an executable for {target}"));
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
