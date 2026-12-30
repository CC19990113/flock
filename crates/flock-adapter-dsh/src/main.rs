use flock_adapter_dsh::*;
use flock_plugin::{Components, Context};
use std::sync::Arc;

fn main() -> flock_core::Result<()> {
    flock_plugin::serve(|ctx: Context| {
        let layout = DshLayout::from_installer_paths(&ctx.paths);
        let mut runtime = DshRuntimeAdapter::new(layout.clone(), ctx.ws)
            .with_ui_tx(ctx.ui)
            .with_queue_notify(ctx.notify);
        if let Some(store) = ctx.store {
            runtime = runtime.with_store(store);
        }
        Components {
            installer: Box::new(DshInstallerAdapter::new()),
            assets: Box::new(DshAssetProvider::new()),
            scanner: Box::new(DshSessionScanner::with_layout(layout)),
            runtime: Arc::new(runtime),
            extension: None,
        }
    })
}
