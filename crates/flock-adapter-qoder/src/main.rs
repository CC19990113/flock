use flock_adapter_qoder::*;
use flock_plugin::{Components, Context};
use std::sync::Arc;

fn main() -> flock_core::Result<()> {
    flock_plugin::serve(|ctx: Context| {
        let layout = QoderLayout::from_installer_paths(&ctx.paths);
        let mut runtime = QoderRuntimeAdapter::new()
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
            installer: Box::new(QoderInstallerAdapter::new()),
            assets: Box::new(QoderAssetProvider::new()),
            scanner: Box::new(QoderSessionScanner::with_layout(layout)),
            runtime: Arc::new(runtime),
            extension: None,
        }
    })
}
