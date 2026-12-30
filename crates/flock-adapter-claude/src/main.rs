use flock_adapter_claude::*;
use flock_plugin::{Components, Context};
use std::sync::Arc;

fn main() -> flock_core::Result<()> {
    flock_plugin::serve(|ctx: Context| {
        let layout = ClaudeLayout::from_installer_paths(&ctx.paths);
        let mut runtime = ClaudeRuntimeAdapter::new()
            .with_layout(layout.clone())
            .with_ui_tx(ctx.ui)
            .with_queue_notify(ctx.notify);
        if let Some(store) = ctx.store {
            runtime = runtime.with_store(store);
        }
        if ctx.paths.path_env.is_none() {
            runtime = runtime.with_binary_override(None, false);
        }
        Components {
            installer: Box::new(ClaudeInstallerAdapter::new()),
            assets: Box::new(ClaudeAssetProvider::new()),
            scanner: Box::new(ClaudeSessionScanner::with_layout(layout)),
            runtime: Arc::new(runtime),
            extension: None,
        }
    })
}
