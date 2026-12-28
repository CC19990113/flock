use crate::apply::{apply_descriptor, cleanup_empty_dir, combine_results, rollback_descriptor};
use crate::detect::detect_descriptor_with_paths;
use crate::doctor::{doctor_descriptor, doctor_global_prefix_checks, doctor_global_suffix_checks};
use crate::paths::InstallerPaths;
use crate::registry::{HARNESS_REGISTRY, HarnessDescriptor, HarnessIntegrationKind};
use crate::stash::allocate_backup_dir;
use flock_core::paths::read_auth_token;
use flock_core::{
    ApplyResult, DoctorCheck, DoctorReport, FlockError, HarnessDetection, HarnessTarget, Result,
};
use std::path::Path;

/// Pluggable installer boundary for a single AI harness.
///
/// External adapter crates (such as `flock-adapter-antigravity`) implement this trait and
/// register it into [`InstallerAdapterRegistry`] to own their full `detect` / `apply` /
/// `rollback` / `doctor` lifecycle without leaking harness internals into `flock-installer`.
pub trait HarnessInstallerAdapter: Send + Sync {
    /// Canonical harness ID (e.g. `"antigravity"`, `"dsh_desktop"`).
    fn id(&self) -> &'static str;

    /// Declarative metadata describing this harness.
    fn descriptor(&self) -> HarnessDescriptor;

    /// Detects whether this harness is installed, applied, and running.
    fn detect(&self, paths: &InstallerPaths) -> Result<HarnessDetection>;

    /// Applies (or previews when `dry_run` is true) Flock integration for this harness.
    fn apply(
        &self,
        paths: &InstallerPaths,
        dry_run: bool,
        shared_backup: Option<&Path>,
    ) -> Result<ApplyResult>;

    /// Rolls back (or previews when `dry_run` is true) Flock integration for this harness.
    fn rollback(
        &self,
        paths: &InstallerPaths,
        dry_run: bool,
        shared_backup: Option<&Path>,
    ) -> Result<ApplyResult>;

    /// Runs harness-specific diagnostic checks.
    fn doctor(&self, paths: &InstallerPaths) -> Result<Vec<DoctorCheck>>;

    /// Returns `true` only for built-in placeholder entries whose real logic lives in an external adapter crate.
    #[doc(hidden)]
    fn is_external_placeholder(&self) -> bool {
        false
    }
}

/// Built-in [`HarnessInstallerAdapter`] backed by [`HARNESS_REGISTRY`].
#[derive(Debug, Clone, Copy)]
pub struct BuiltinInstallerAdapter {
    desc: HarnessDescriptor,
}

impl BuiltinInstallerAdapter {
    pub const fn new(desc: HarnessDescriptor) -> Self {
        Self { desc }
    }
}

impl HarnessInstallerAdapter for BuiltinInstallerAdapter {
    fn id(&self) -> &'static str {
        self.desc.id
    }

    fn descriptor(&self) -> HarnessDescriptor {
        self.desc
    }

    fn detect(&self, paths: &InstallerPaths) -> Result<HarnessDetection> {
        Ok(detect_descriptor_with_paths(paths, &self.desc))
    }

    fn apply(
        &self,
        paths: &InstallerPaths,
        dry_run: bool,
        shared_backup: Option<&Path>,
    ) -> Result<ApplyResult> {
        apply_descriptor(paths, &self.desc, dry_run, shared_backup)
    }

    fn rollback(
        &self,
        paths: &InstallerPaths,
        dry_run: bool,
        shared_backup: Option<&Path>,
    ) -> Result<ApplyResult> {
        rollback_descriptor(paths, &self.desc, dry_run, shared_backup)
    }

    fn doctor(&self, paths: &InstallerPaths) -> Result<Vec<DoctorCheck>> {
        let auth_token = read_auth_token(&paths.flock_home);
        let (checks, _) = doctor_descriptor(paths, &self.desc, auth_token.as_deref());
        Ok(checks)
    }

    fn is_external_placeholder(&self) -> bool {
        self.desc.integration == HarnessIntegrationKind::ExternalAdapter
    }
}

/// Ordered registry of [`HarnessInstallerAdapter`] implementations.
///
/// Start with [`InstallerAdapterRegistry::with_builtins`] and call
/// [`InstallerAdapterRegistry::register`] to add new harnesses or override built-in ones.
#[derive(Default)]
pub struct InstallerAdapterRegistry {
    adapters: Vec<Box<dyn HarnessInstallerAdapter>>,
}

impl InstallerAdapterRegistry {
    /// Creates an empty registry.
    pub fn new() -> Self {
        Self {
            adapters: Vec::new(),
        }
    }

    /// Creates a registry pre-populated with built-in adapters for all supported harnesses.
    pub fn with_builtins() -> Self {
        let mut reg = Self::new();
        for &desc in HARNESS_REGISTRY {
            reg.register(Box::new(BuiltinInstallerAdapter::new(desc)));
        }
        reg
    }

    /// Registers an adapter, replacing any existing adapter with the same `id()` in place.
    pub fn register(&mut self, adapter: Box<dyn HarnessInstallerAdapter>) {
        let id = adapter.id();
        if let Some(slot) = self.adapters.iter_mut().find(|a| a.id() == id) {
            *slot = adapter;
        } else {
            self.adapters.push(adapter);
        }
    }

    /// Looks up a registered adapter by canonical harness ID.
    pub fn get_by_id(&self, id: &str) -> Option<&dyn HarnessInstallerAdapter> {
        self.adapters
            .iter()
            .find(|a| a.id() == id)
            .map(Box::as_ref)
    }

    /// Looks up a registered adapter by [`HarnessTarget`].
    pub fn get_by_target(&self, target: HarnessTarget) -> Option<&dyn HarnessInstallerAdapter> {
        self.adapters
            .iter()
            .find(|a| a.descriptor().target == target)
            .map(Box::as_ref)
    }

    /// Returns all registered adapters in deterministic registration order.
    pub fn all(&self) -> Vec<&dyn HarnessInstallerAdapter> {
        self.adapters.iter().map(Box::as_ref).collect()
    }

    /// Runs detection across every registered adapter.
    pub fn detect_all(&self, paths: &InstallerPaths) -> Result<Vec<HarnessDetection>> {
        let mut results = Vec::with_capacity(self.adapters.len());
        for adapter in &self.adapters {
            results.push(adapter.detect(paths)?);
        }
        Ok(results)
    }

    /// Applies Flock integration for `target` (or all installed targets for [`HarnessTarget::All`]).
    pub fn apply_target(
        &self,
        paths: &InstallerPaths,
        target: HarnessTarget,
        dry_run: bool,
    ) -> Result<ApplyResult> {
        if target == HarnessTarget::All {
            let detections = self.detect_all(paths)?;
            let shared_backup = if dry_run {
                None
            } else {
                Some(allocate_backup_dir(paths)?)
            };

            let mut per_harness: Vec<(&'static str, Option<ApplyResult>)> =
                Vec::with_capacity(self.adapters.len());
            for adapter in &self.adapters {
                let id = adapter.id();
                let installed = detections
                    .iter()
                    .find(|d| d.id == id)
                    .is_some_and(|d| d.installed);
                if installed {
                    let res = adapter.apply(paths, dry_run, shared_backup.as_deref())?;
                    per_harness.push((id, Some(res)));
                } else {
                    per_harness.push((id, None));
                }
            }

            if let Some(ref dir) = shared_backup {
                cleanup_empty_dir(dir);
            }
            return Ok(combine_results(
                HarnessTarget::All,
                dry_run,
                per_harness,
                "apply",
            ));
        }

        let adapter = self.get_by_target(target).ok_or_else(|| {
            FlockError::InvalidRequest(format!("unsupported harness target: {target}"))
        })?;
        adapter.apply(paths, dry_run, None)
    }

    /// Rolls back Flock integration for `target` (or all targets for [`HarnessTarget::All`]).
    pub fn rollback_target(
        &self,
        paths: &InstallerPaths,
        target: HarnessTarget,
        dry_run: bool,
    ) -> Result<ApplyResult> {
        if target == HarnessTarget::All {
            let shared_backup = if dry_run {
                None
            } else {
                Some(allocate_backup_dir(paths)?)
            };

            let mut per_harness: Vec<(&'static str, Option<ApplyResult>)> =
                Vec::with_capacity(self.adapters.len());
            for adapter in &self.adapters {
                if adapter.is_external_placeholder() {
                    per_harness.push((adapter.id(), None));
                    continue;
                }
                let res = adapter.rollback(paths, dry_run, shared_backup.as_deref())?;
                per_harness.push((adapter.id(), Some(res)));
            }

            if let Some(ref dir) = shared_backup {
                cleanup_empty_dir(dir);
            }
            return Ok(combine_results(
                HarnessTarget::All,
                dry_run,
                per_harness,
                "rollback",
            ));
        }

        let adapter = self.get_by_target(target).ok_or_else(|| {
            FlockError::InvalidRequest(format!("unsupported harness target: {target}"))
        })?;
        adapter.rollback(paths, dry_run, None)
    }

    /// Runs global and per-adapter diagnostic checks.
    pub fn doctor(&self, paths: &InstallerPaths) -> Result<DoctorReport> {
        let mut checks = doctor_global_prefix_checks(paths);
        let mut any_mcp_applied = false;

        for adapter in &self.adapters {
            let failed = |operation: &str, err: FlockError| DoctorCheck {
                name: format!("{}_{}", adapter.id(), operation),
                target: Some(adapter.id().to_string()),
                ok: false,
                message: format!("{} {operation} failed: {err}", adapter.id()),
            };
            match adapter.detect(paths) {
                Ok(det) => {
                    any_mcp_applied |=
                        det.applied && adapter.descriptor().target != HarnessTarget::DshDesktop
                }
                Err(err) => checks.push(failed("detect", err)),
            }
            match adapter.doctor(paths) {
                Ok(mut results) => {
                    for check in &mut results {
                        if check.ok && check.name == "dsh_symlink"
                            && let Err(message) = crate::doctor::check_dsh_target(paths)
                        {
                            check.ok = false;
                            check.message = message;
                        }
                        if !check.ok
                            && matches!(check.name.as_str(), "antigravity_drift" | "dsh_symlink")
                        {
                            crate::doctor::explain_source(paths, check);
                        }
                    }
                    checks.extend(results);
                }
                Err(err) => checks.push(failed("doctor", err)),
            }
        }

        checks.extend(doctor_global_suffix_checks(paths, any_mcp_applied));
        Ok(DoctorReport { checks })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::registry::HarnessIntegrationKind;
    use tempfile::TempDir;

    struct CustomAntigravityAdapter;

    impl HarnessInstallerAdapter for CustomAntigravityAdapter {
        fn id(&self) -> &'static str {
            "antigravity"
        }

        fn descriptor(&self) -> HarnessDescriptor {
            HarnessDescriptor {
                id: "antigravity",
                peer_id: "antigravity",
                name: "Antigravity (Custom)",
                target: HarnessTarget::Antigravity,
                cli_binary: Some("agy"),
                cli_binary_aliases: &["agy"],
                supports_gui: true,
                supports_cli: true,
                integration: HarnessIntegrationKind::AntigravityPlugin,
            }
        }

        fn detect(&self, _paths: &InstallerPaths) -> Result<HarnessDetection> {
            Ok(HarnessDetection {
                id: "antigravity".to_string(),
                name: "Antigravity (Custom)".to_string(),
                installed: true,
                applied: true,
                running: false,
                running_gui: false,
                running_cli: false,
                supports_gui: true,
                supports_cli: true,
                details: "custom-override".to_string(),
                phase2: false,
            })
        }

        fn apply(
            &self,
            _paths: &InstallerPaths,
            dry_run: bool,
            _shared_backup: Option<&Path>,
        ) -> Result<ApplyResult> {
            Ok(ApplyResult {
                target: HarnessTarget::Antigravity,
                dry_run,
                changed: true,
                diff_preview: String::new(),
                backup_path: None,
                needs_restart: false,
                message: "custom apply".to_string(),
            })
        }

        fn rollback(
            &self,
            _paths: &InstallerPaths,
            dry_run: bool,
            _shared_backup: Option<&Path>,
        ) -> Result<ApplyResult> {
            Ok(ApplyResult {
                target: HarnessTarget::Antigravity,
                dry_run,
                changed: true,
                diff_preview: String::new(),
                backup_path: None,
                needs_restart: false,
                message: "custom rollback".to_string(),
            })
        }

        fn doctor(&self, _paths: &InstallerPaths) -> Result<Vec<DoctorCheck>> {
            Ok(vec![DoctorCheck {
                name: "custom_antigravity".to_string(),
                ok: true,
                message: "custom doctor ok".to_string(),
                target: Some("antigravity".to_string()),
            }])
        }
    }

    #[test]
    fn registry_supports_builtins_and_in_place_adapter_override() {
        let tmp = TempDir::new().unwrap();
        let paths = InstallerPaths::for_sandbox(
            tmp.path().join("home"),
            tmp.path().join("flock"),
            tmp.path().join("dsh"),
            tmp.path().join("gemini"),
            tmp.path().join("repo"),
        );

        let mut reg = InstallerAdapterRegistry::with_builtins();
        assert_eq!(reg.all().len(), HARNESS_REGISTRY.len());
        assert_eq!(reg.all()[0].id(), "antigravity");

        reg.register(Box::new(CustomAntigravityAdapter));
        assert_eq!(reg.all().len(), HARNESS_REGISTRY.len());
        assert_eq!(reg.all()[0].id(), "antigravity");

        let detections = reg.detect_all(&paths).unwrap();
        assert_eq!(detections[0].details, "custom-override");

        let apply_res = reg
            .apply_target(&paths, HarnessTarget::Antigravity, true)
            .unwrap();
        assert_eq!(apply_res.message, "custom apply");

        let rb_res = reg
            .rollback_target(&paths, HarnessTarget::Antigravity, true)
            .unwrap();
        assert_eq!(rb_res.message, "custom rollback");

        let report = reg.doctor(&paths).unwrap();
        assert!(
            report
                .checks
                .iter()
                .any(|c| c.name == "custom_antigravity" && c.ok)
        );
    }

    struct CustomClaudeAdapter;

    impl HarnessInstallerAdapter for CustomClaudeAdapter {
        fn id(&self) -> &'static str {
            "claude"
        }

        fn descriptor(&self) -> HarnessDescriptor {
            HarnessDescriptor {
                id: "claude",
                peer_id: "claude",
                name: "Claude",
                target: HarnessTarget::Claude,
                cli_binary: Some("claude"),
                cli_binary_aliases: &["claude"],
                supports_gui: true,
                supports_cli: true,
                integration: HarnessIntegrationKind::ExternalAdapter,
            }
        }

        fn detect(&self, _paths: &InstallerPaths) -> Result<HarnessDetection> {
            Ok(HarnessDetection {
                id: "claude".to_string(),
                name: "Claude".to_string(),
                installed: true,
                applied: true,
                running: true,
                running_gui: false,
                running_cli: true,
                supports_gui: true,
                supports_cli: true,
                details: "claude-adapter-active".to_string(),
                phase2: false,
            })
        }

        fn apply(
            &self,
            _paths: &InstallerPaths,
            dry_run: bool,
            _shared_backup: Option<&Path>,
        ) -> Result<ApplyResult> {
            Ok(ApplyResult {
                target: HarnessTarget::Claude,
                dry_run,
                changed: true,
                diff_preview: String::new(),
                backup_path: None,
                needs_restart: false,
                message: "claude apply".to_string(),
            })
        }

        fn rollback(
            &self,
            _paths: &InstallerPaths,
            dry_run: bool,
            _shared_backup: Option<&Path>,
        ) -> Result<ApplyResult> {
            Ok(ApplyResult {
                target: HarnessTarget::Claude,
                dry_run,
                changed: true,
                diff_preview: String::new(),
                backup_path: None,
                needs_restart: false,
                message: "claude rollback".to_string(),
            })
        }

        fn doctor(&self, _paths: &InstallerPaths) -> Result<Vec<DoctorCheck>> {
            Ok(vec![DoctorCheck {
                name: "claude_adapter".to_string(),
                ok: true,
                message: "claude doctor ok".to_string(),
                target: Some("claude".to_string()),
            }])
        }
    }

    #[test]
    fn claude_placeholder_delegates_to_registered_adapter_without_hardcoded_logic() {
        let tmp = TempDir::new().unwrap();
        let paths = InstallerPaths::for_sandbox(
            tmp.path().join("home"),
            tmp.path().join("flock"),
            tmp.path().join("dsh"),
            tmp.path().join("gemini"),
            tmp.path().join("repo"),
        );

        let mut reg = InstallerAdapterRegistry::with_builtins();
        let placeholder = reg.get_by_id("claude").unwrap();
        assert_eq!(placeholder.descriptor().target, HarnessTarget::Claude);
        assert!(placeholder.descriptor().supports_gui);
        assert!(placeholder.descriptor().supports_cli);

        let initial = reg.detect_all(&paths).unwrap();
        let claude_det = initial.iter().find(|d| d.id == "claude").unwrap();
        assert!(!claude_det.installed);
        assert!(!claude_det.phase2);
        assert!(claude_det.supports_gui);
        assert!(claude_det.supports_cli);
        assert!(reg.apply_target(&paths, HarnessTarget::Claude, true).is_err());
        assert!(reg.rollback_target(&paths, HarnessTarget::Claude, true).is_err());
        assert!(reg.rollback_target(&paths, HarnessTarget::All, true).is_ok());

        // Registering external claude adapter overrides placeholder in place.
        reg.register(Box::new(CustomClaudeAdapter));
        assert_eq!(reg.all().len(), HARNESS_REGISTRY.len());

        let detections = reg.detect_all(&paths).unwrap();
        let claude_det = detections.iter().find(|d| d.id == "claude").unwrap();
        assert!(claude_det.installed);
        assert!(claude_det.applied);
        assert!(!claude_det.phase2);
        assert_eq!(claude_det.details, "claude-adapter-active");

        assert_eq!(
            reg.apply_target(&paths, HarnessTarget::Claude, true)
                .unwrap()
                .message,
            "claude apply"
        );
        assert_eq!(
            reg.rollback_target(&paths, HarnessTarget::Claude, true)
                .unwrap()
                .message,
            "claude rollback"
        );
        assert!(
            reg.rollback_target(&paths, HarnessTarget::All, true)
                .unwrap()
                .message
                .contains("claude: claude rollback")
        );
        let report = reg.doctor(&paths).unwrap();
        assert!(
            report
                .checks
                .iter()
                .any(|c| c.name == "claude_adapter" && c.ok)
        );
    }
}
