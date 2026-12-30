use flock_adapter_codex::*;
use flock_plugin::{Components, Context};
use std::sync::Arc;

fn main() -> flock_core::Result<()> {
    flock_plugin::serve(|ctx: Context| {
        let layout = CodexLayout::from_installer_paths(&ctx.paths);
        let mut runtime = CodexRuntimeAdapter::new()
            .with_layout(layout.clone())
            .with_interactive_approval(ctx.approval)
            .with_ui_tx(ctx.ui)
            .with_queue_notify(ctx.notify);
        if let Some(store) = ctx.store {
            runtime = runtime.with_store(store);
        }
        if ctx.paths.path_env.is_none() {
            runtime = runtime.with_binary_override(None, false);
        }
        Components {
            installer: Box::new(CodexInstallerAdapter::new()),
            assets: Box::new(CodexAssetProvider::new()),
            scanner: Box::new(CodexSessionScanner::with_layout(layout)),
            runtime: Arc::new(runtime),
            extension: None,
        }
    })
}
