use flock_core::{ModuleId, ModulesConfig, save_modules_config};
use flock_hub::HubState;
use std::{
    process::Command,
    sync::{Arc, OnceLock},
};

/// Each integration test executable uses one real sidecar package. Build once
/// per suite, including when cargo test only selected the Hub package.
pub async fn enable(state: &Arc<HubState>, id: ModuleId) {
    static BIN: OnceLock<std::path::PathBuf> = OnceLock::new();
    let binary = BIN.get_or_init(|| {
        let profile = std::env::current_exe()
            .unwrap()
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .to_owned();
        let package = match id {
            ModuleId::Memory => "flock-memory-module",
            ModuleId::Worktree => "flock-worktree-cli",
            _ => unreachable!(),
        };
        let mut cargo = Command::new(env!("CARGO"));
        cargo.args(["build", "--locked", "-p", package]);
        if profile.ends_with("release") {
            cargo.arg("--release");
        }
        assert!(cargo.status().unwrap().success());
        let path = profile.join(id.binary_filename());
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
