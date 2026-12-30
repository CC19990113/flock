use super::{Missing, process::Client};
use flock_assets::{
    AssetPaths, HarnessAssetProvider, McpScanTarget, McpTransport, SkillScanTarget,
};
use flock_core::{ApplyResult, DoctorCheck, HarnessDetection, Result};
use flock_installer::{HarnessDescriptor, HarnessInstallerAdapter, InstallerPaths};
use flock_plugin::Op;
use flock_sessiongraph::{
    self as sg, DiscoveredSession, DiscoveredWorkspace, ParseLimits, ParsedSession, ScanHealth,
    ScanIssue, ScanOutcome, SessionGraphConfig, SessionGraphError, SessionSourceScanner,
    WorkRecordRequest, WorkRecordResult,
};
use serde_json::Value;
use std::{
    path::{Path, PathBuf},
    sync::Arc,
};

pub(super) struct Provider(pub Arc<Client>);

impl HarnessInstallerAdapter for Provider {
    fn id(&self) -> &'static str {
        self.descriptor().id
    }
    fn descriptor(&self) -> HarnessDescriptor {
        self.0.spec().descriptor
    }
    fn detect(&self, paths: &InstallerPaths) -> Result<HarnessDetection> {
        self.0
            .for_paths(paths)
            .sync(Op::Detect)
            .or_else(|err| Missing(self.0.spec(), err.to_string()).detect(paths))
    }
    fn apply(&self, paths: &InstallerPaths, dry: bool, dir: Option<&Path>) -> Result<ApplyResult> {
        self.0
            .for_paths(paths)
            .sync(Op::Apply(dry, dir.map(Path::to_owned)))
    }
    fn rollback(
        &self,
        paths: &InstallerPaths,
        dry: bool,
        dir: Option<&Path>,
    ) -> Result<ApplyResult> {
        self.0
            .for_paths(paths)
            .sync(Op::Rollback(dry, dir.map(Path::to_owned)))
    }
    fn doctor(&self, paths: &InstallerPaths) -> Result<Vec<DoctorCheck>> {
        self.0.for_paths(paths).sync(Op::Doctor)
    }
}

impl HarnessAssetProvider for Provider {
    fn peer_id(&self) -> &'static str {
        self.0.spec().descriptor.peer_id
    }
    fn mcp_targets(&self, paths: &AssetPaths) -> Vec<McpScanTarget> {
        self.0
            .for_paths(&paths.installer)
            .sync(Op::McpTargets)
            .unwrap_or_default()
    }
    fn skill_targets(&self, paths: &AssetPaths) -> Vec<SkillScanTarget> {
        self.0
            .for_paths(&paths.installer)
            .sync(Op::SkillTargets)
            .unwrap_or_default()
    }
    fn canonical_skill_dir(&self, paths: &AssetPaths) -> Option<PathBuf> {
        self.0
            .for_paths(&paths.installer)
            .sync(Op::SkillDir)
            .unwrap_or_default()
    }
    fn is_host_bound_mcp(&self, transport: &McpTransport, raw: Option<&Value>) -> bool {
        self.0
            .sync(Op::HostBound(transport.clone(), raw.cloned()))
            .unwrap_or(true)
    }
}

impl SessionSourceScanner for Provider {
    fn source_id(&self) -> &'static str {
        self.0.spec().source()
    }
    fn display_name(&self) -> &'static str {
        self.0.spec().descriptor.name
    }
    fn root_path(&self, cfg: &SessionGraphConfig) -> Option<PathBuf> {
        self.0.sync(Op::Root(cfg.clone())).unwrap_or_default()
    }
    fn scan(&self, cfg: &SessionGraphConfig) -> Vec<DiscoveredSession> {
        self.scan_with_health(cfg).items
    }
    fn scan_with_health(&self, cfg: &SessionGraphConfig) -> ScanOutcome<DiscoveredSession> {
        self.scan_for_index(cfg, None)
    }
    fn scan_for_index(
        &self,
        cfg: &SessionGraphConfig,
        previous: Option<&sg::write::ExistingIndex>,
    ) -> ScanOutcome<DiscoveredSession> {
        let previous = previous.map(|index| {
            index
                .iter()
                .filter(|(_, row)| row.source == self.source_id())
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect()
        });
        // Failure is incomplete discovery. Never reconcile an unavailable adapter as an empty index.
        self.0
            .sync(Op::Scan(cfg.clone(), previous))
            .unwrap_or_else(|err| {
                ScanOutcome::from_parts(
                    vec![],
                    vec![ScanIssue {
                        path: PathBuf::new(),
                        health: ScanHealth::Disconnected,
                        message: err.to_string(),
                    }],
                    None,
                )
            })
    }
    fn scan_workspaces(&self, cfg: &SessionGraphConfig) -> Vec<DiscoveredWorkspace> {
        self.0.sync(Op::Workspaces(cfg.clone())).unwrap_or_default()
    }
    fn parse(
        &self,
        item: &DiscoveredSession,
        limits: &ParseLimits,
    ) -> std::result::Result<ParsedSession, String> {
        self.0
            .sync(Op::Parse(item.clone(), *limits))
            .map_err(|e| e.to_string())
    }
    fn locate_session_log(&self, cfg: &SessionGraphConfig, id: &str) -> Option<PathBuf> {
        self.0
            .sync(Op::Locate(cfg.clone(), id.into()))
            .unwrap_or_default()
    }
    fn extract_work_record(
        &self,
        path: &Path,
        req: &WorkRecordRequest,
    ) -> sg::Result<Option<WorkRecordResult>> {
        self.0
            .sync(Op::WorkRecord(path.to_owned(), req.clone()))
            .map_err(|e| SessionGraphError::Io(e.to_string()))
    }
    fn read_raw_event(&self, path: &Path, seq: i64) -> sg::Result<Option<Value>> {
        self.0
            .sync(Op::Raw(path.to_owned(), seq))
            .map_err(|e| SessionGraphError::Io(e.to_string()))
    }
}
