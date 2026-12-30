use flock_adapter_codebuddy::*;
use flock_plugin::{Components, Context};
use std::sync::Arc;

fn main() -> flock_core::Result<()> {
    flock_plugin::serve(|ctx: Context| {
        let layout = CodeBuddyLayout::from_installer_paths(&ctx.paths);
        let mut runtime = CodeBuddyRuntimeAdapter::new(CodeBuddyVariant::Cn)
            .with_layout(layout.clone())
            .with_flock_home(ctx.paths.flock_home.clone())
            .with_ui_tx(ctx.ui)
            .with_queue_notify(ctx.notify);
        if let Some(store) = ctx.store {
            runtime = runtime.with_store(store);
        }
        if ctx.paths.path_env.is_none() {
            runtime = runtime.with_binary_override(None, false);
        }
        Components {
            installer: Box::new(CodeBuddyInstallerAdapter::new(CodeBuddyVariant::Cn)),
            assets: Box::new(CodeBuddyAssetProvider::new(CodeBuddyVariant::Cn)),
            scanner: Box::new(CodeBuddySessionScanner::with_layout(layout)),
            runtime: Arc::new(runtime),
            extension: None,
        }
    })
}
