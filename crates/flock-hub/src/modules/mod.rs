pub mod existing_data;
pub mod installer;
pub mod manager;
pub mod sidecar;

pub use existing_data::{ExistingDataInfo, detect_existing_data};
pub use installer::{
    DiscoveredBinary, discover_binary, discover_binary_with_env, install_via_github_release,
    install_via_npm, install_with_fallback, module_release_asset_name, npm_bin_path,
    npm_prefix_dir, probe_binary_version, release_bin_path, uninstall_via_npm,
};
pub use manager::ModuleManager;
pub use sidecar::{SidecarEndpoint, SidecarProcess, spawn_sidecar};
