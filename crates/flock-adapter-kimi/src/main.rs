use flock_adapter_kimi::*;
use flock_plugin::{Components, Context};
use std::sync::Arc;

fn main() -> flock_core::Result<()> {
    flock_plugin::serve(|ctx: Context| {
        let layout = KimiLayout::from_installer_paths(&ctx.paths);
        let mut runtime = KimiRuntimeAdapter::new()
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
            installer: Box::new(KimiInstallerAdapter::new()),
            assets: Box::new(KimiAssetProvider::new()),
            scanner: Box::new(KimiSessionScanner::with_layout(layout)),
            runtime: Arc::new(runtime),
            extension: None,
        }
    })
}
