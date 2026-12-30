//! The package name is independent of the peer, installer and history identifiers.
use flock_core::{
    ApplyResult, DoctorCheck, FlockError, HarnessDetection, HarnessKind, HarnessTarget, Result,
};
use flock_installer::{
    HarnessDescriptor, HarnessInstallerAdapter, HarnessIntegrationKind, InstallerAdapterRegistry,
    InstallerPaths,
};
use std::path::Path;

pub(crate) const DISPATCH_UNCERTAIN: &str =
    "adapter delivery unconfirmed; check the client history before sending again";

#[derive(Clone, Copy)]
struct Spec {
    slug: &'static str,
    kind: HarnessKind,
    descriptor: HarnessDescriptor,
}

impl Spec {
    fn package(self) -> String {
        format!("@flock-hub/adapter-{}", self.slug)
    }

    fn hint(self) -> String {
        format!("flock adapters install {}", self.slug)
    }

    fn source(self) -> &'static str {
        crate::sessiongraph_source_for_harness(self.kind).expect("local harness")
    }
}

fn specs() -> impl Iterator<Item = Spec> {
    use HarnessKind::*;
    [
        ("antigravity", Antigravity, HarnessTarget::Antigravity),
        ("dsh", DshDesktop, HarnessTarget::DshDesktop),
        ("codex", ChatGpt, HarnessTarget::ChatGpt),
        ("claude", Claude, HarnessTarget::Claude),
        ("grok", Grok, HarnessTarget::Grok),
        ("codebuddy", CodeBuddyCn, HarnessTarget::CodeBuddyCn),
        ("zcode", ZCode, HarnessTarget::ZCode),
        ("qoder", Qoder, HarnessTarget::Qoder),
        ("kimi", Kimi, HarnessTarget::Kimi),
        ("pi", Pi, HarnessTarget::Pi),
    ]
    .into_iter()
    .map(|(slug, kind, target)| {
        // Codex has never been in the legacy built-in installer table.
        let descriptor = if kind == ChatGpt {
            HarnessDescriptor {
                id: "chatgpt",
                peer_id: "chatgpt",
                name: "ChatGPT",
                target,
                cli_binary: Some("codex"),
                cli_binary_aliases: &["codex", "chatgpt"],
                supports_gui: true,
                supports_cli: true,
                integration: HarnessIntegrationKind::ExternalAdapter,
            }
        } else {
            *HarnessDescriptor::find_by_target(target).expect("known installer")
        };
        Spec {
            slug,
            kind,
            descriptor,
        }
    })
}

struct Missing(Spec, String);

impl Missing {
    fn error(&self) -> FlockError {
        FlockError::ModuleRequired {
            module: self.0.package(),
            message: self.1.clone(),
            install_hint: self.0.hint(),
        }
    }
}

impl HarnessInstallerAdapter for Missing {
    fn id(&self) -> &'static str {
        self.0.descriptor.id
    }
    fn descriptor(&self) -> HarnessDescriptor {
        self.0.descriptor
    }
    fn is_external_placeholder(&self) -> bool {
        true
    }

    fn detect(&self, _: &InstallerPaths) -> Result<HarnessDetection> {
        let desc = self.descriptor();
        Ok(HarnessDetection {
            id: desc.id.into(),
            name: desc.name.into(),
            installed: false,
            applied: false,
            running: false,
            running_gui: false,
            running_cli: false,
            phase2: false,
            supports_gui: desc.supports_gui,
            supports_cli: desc.supports_cli,
            details: self.error().to_string(),
        })
    }

    fn apply(&self, _: &InstallerPaths, _: bool, _: Option<&Path>) -> Result<ApplyResult> {
        Err(self.error())
    }

    fn rollback(&self, _: &InstallerPaths, _: bool, _: Option<&Path>) -> Result<ApplyResult> {
        Err(self.error())
    }

    fn doctor(&self, _: &InstallerPaths) -> Result<Vec<DoctorCheck>> {
        Ok(vec![])
    }
}

pub(crate) mod antigravity;
mod manage;
pub use manage::{Change, change, list};
mod package;
mod process;
mod providers;
mod runtime;

use flock_assets::AssetPaths;
use flock_core::HarnessRuntimeAdapter;
use flock_sessiongraph::{
    FlockRoomsScanner, SessionGraphConfig, SessionGraphEngine, SessionSourceScanner,
};
use package::{Package, prefix};
use process::Client;
pub(crate) use process::Hooks;
use providers::Provider;
use std::{collections::HashMap, sync::Arc};

pub fn default_installer_registry() -> InstallerAdapterRegistry {
    let paths = InstallerPaths::from_env();
    let mut registry = InstallerAdapterRegistry::new();
    for spec in specs() {
        match spec.discover(&prefix(&paths)) {
            Ok(pkg) => registry.register(Box::new(Provider(Client::new(pkg, paths.clone(), None)))),
            Err(e) => registry.register(Box::new(Missing(spec, e.to_string()))),
        }
    }
    registry
}

pub fn new_sessiongraph_engine(cfg: SessionGraphConfig) -> Arc<SessionGraphEngine> {
    let mut scanners: Vec<Box<dyn SessionSourceScanner>> = vec![Box::new(FlockRoomsScanner)];
    if cfg.flock_db_path.is_some()
        && cfg.dsh_sessions_root.is_some()
        && cfg.antigravity_root.is_some()
    {
        let paths = InstallerPaths::from_env();
        for spec in specs() {
            if let Ok(pkg) = spec.discover(&prefix(&paths)) {
                scanners.push(Box::new(Provider(Client::new(pkg, paths.clone(), None))));
            }
        }
    }
    Arc::new(SessionGraphEngine::with_scanners(cfg, scanners))
}

pub(crate) fn load(
    paths: &mut AssetPaths,
    hooks: Hooks,
    runtimes: &mut HashMap<HarnessKind, Arc<dyn HarnessRuntimeAdapter>>,
) -> antigravity::AntigravityRuntimeAdapter {
    let mut ag = antigravity::AntigravityRuntimeAdapter::default();
    if paths.installer.path_env.is_none() {
        return ag;
    }
    for spec in specs() {
        let Ok(pkg) = spec.discover(&prefix(&paths.installer)) else {
            continue;
        };
        let client = Client::new(pkg, paths.installer.clone(), Some(hooks.clone()));
        match client.capabilities() {
            Ok(caps) => {
                if paths.provider_for(spec.descriptor.peer_id).is_none() {
                    paths.register_provider(Arc::new(Provider(client.clone())));
                }
                if spec.kind == HarnessKind::Antigravity {
                    ag.0 = Some(client.clone());
                }
                runtimes.insert(spec.kind, Arc::new(runtime::Runtime { client, caps }));
            }
            Err(err) => tracing::warn!(adapter = spec.slug, %err, "adapter unavailable"),
        }
    }
    ag
}

pub(crate) fn missing_hint(kind: HarnessKind) -> Option<String> {
    specs().find(|s| s.kind == kind).map(|s| {
        format!(
            "adapter unavailable: {}. Run {} and restart the Hub",
            s.package(),
            s.hint()
        )
    })
}
