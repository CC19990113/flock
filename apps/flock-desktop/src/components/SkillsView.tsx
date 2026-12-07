import React, { useCallback, useEffect, useMemo, useState } from "react";
import {
  AlertTriangle,
  Check,
  Eye,
  FileCode2,
  FolderInput,
  Link2,
  Lock,
  Plus,
  RefreshCw,
  RotateCcw,
  Search,
  Sparkles,
  Trash2,
} from "lucide-react";
import { toast } from "sonner";
import { api, formatDateTime } from "../api";
import { getHarnessMeta, getHarnessShortLabel } from "../harnesses";
import { fmt } from "../i18n";
import { usePreferences } from "../PreferencesContext";
import {
  ASSET_PEERS,
  type AssetMutationResult,
  type DiscoveredSkillGroup,
  type ManagedSkill,
} from "../types";
import {
  AssetMutationPreviewBody,
  inferPeersFromHarnesses,
  PeerToggleMatrix,
  toAssetPeerId,
  togglePeerInList,
} from "./AssetMatrixShared";
import { PeerAvatar } from "./PeerAvatar";
import { ConfirmDialog } from "./ui/AlertDialog";
import { ModalDialog } from "./ui/Dialog";
import { UiTooltip } from "./ui/Tooltip";

interface SkillsViewProps {
  online: boolean;
  peerAvatars?: Record<string, string>;
}

const DEFAULT_SKILL_MD = `---
name: my-skill
description: Describe when agents should apply this skill
---

# Instructions

- Step 1: ...
`;

function shortHash(hash: string): string {
  if (!hash) return "—";
  return hash.length > 10 ? hash.slice(0, 10) : hash;
}

export const SkillsView: React.FC<SkillsViewProps> = ({
  online,
  peerAvatars,
}) => {
  const { preferences, resolvedLocale: locale, t } = usePreferences();
  const uiStyle = preferences.uiStyle;

  const [managed, setManaged] = useState<ManagedSkill[]>([]);
  const [discovered, setDiscovered] = useState<DiscoveredSkillGroup[]>([]);
  const [loading, setLoading] = useState(false);
  const [busyKey, setBusyKey] = useState<string | null>(null);
  const [query, setQuery] = useState("");
  const [filterMode, setFilterMode] = useState<"all" | "managed" | "unmanaged">("all");

  // New / Edit SKILL.md Modal
  const [editorOpen, setEditorOpen] = useState(false);
  const [editorIsEdit, setEditorIsEdit] = useState(false);
  const [editorId, setEditorId] = useState("");
  const [editorContent, setEditorContent] = useState(DEFAULT_SKILL_MD);
  const [editorPeers, setEditorPeers] = useState<string[]>([...ASSET_PEERS]);
  const [editorLoading, setEditorLoading] = useState(false);
  const [editorError, setEditorError] = useState<string | null>(null);

  // Import Folder / .zip Modal
  const [importOpen, setImportOpen] = useState(false);
  const [importPath, setImportPath] = useState("");
  const [importId, setImportId] = useState("");
  const [importPeers, setImportPeers] = useState<string[]>([...ASSET_PEERS]);
  const [importError, setImportError] = useState<string | null>(null);

  // Adopt & Take Over Modal
  const [adoptGroup, setAdoptGroup] = useState<DiscoveredSkillGroup | null>(null);
  const [adoptSourceHarness, setAdoptSourceHarness] = useState("");
  const [adoptPeers, setAdoptPeers] = useState<string[]>([]);
  const [adoptTakeOverHarnesses, setAdoptTakeOverHarnesses] = useState<string[]>([]);
  const [adoptPreview, setAdoptPreview] = useState<AssetMutationResult | null>(null);

  // Rollback Dry-Run Modal
  const [rollbackTarget, setRollbackTarget] = useState<{
    skillId: string | null;
    result: AssetMutationResult;
  } | null>(null);

  // Delete Confirm Modal
  const [deleteTargetId, setDeleteTargetId] = useState<string | null>(null);

  const loadOverview = useCallback(async () => {
    setLoading(true);
    try {
      const ov = await api.getSkillsOverview();
      setManaged(ov.managed);
      setDiscovered(ov.discovered);
    } catch (err) {
      toast.error(err instanceof Error ? err.message : String(err));
    } finally {
      setLoading(false);
    }
  }, []);

  useEffect(() => {
    if (online) {
      void loadOverview();
    }
  }, [online, loadOverview]);

  const queryNorm = query.trim().toLowerCase();

  const filteredManaged = useMemo(() => {
    if (!queryNorm) return managed;
    return managed.filter((sk) => {
      const hay = [sk.id, sk.name, sk.description, sk.source_origin ?? ""]
        .join(" ")
        .toLowerCase();
      return hay.includes(queryNorm);
    });
  }, [managed, queryNorm]);

  const filteredDiscovered = useMemo(() => {
    if (!queryNorm) return discovered;
    return discovered.filter((g) => {
      const hay = [
        g.id,
        ...g.instances.map((i) => `${i.harness} ${i.description} ${i.path}`),
      ]
        .join(" ")
        .toLowerCase();
      return hay.includes(queryNorm);
    });
  }, [discovered, queryNorm]);

  const showManagedSection =
    uiStyle !== "graphite" || filterMode === "all" || filterMode === "managed";
  const showDiscoveredSection =
    uiStyle !== "graphite" || filterMode === "all" || filterMode === "unmanaged";

  const totalDistributedLinks = useMemo(
    () => managed.reduce((sum, sk) => sum + sk.enabled_peers.length, 0),
    [managed]
  );

  const conflictCount = useMemo(
    () => discovered.filter((g) => g.has_conflict).length,
    [discovered]
  );

  const hasAnyStashed = useMemo(
    () => managed.some((sk) => sk.stashed_harnesses.length > 0),
    [managed]
  );

  const buildAdvisories = (enabledPeers: string[]) => {
    if (enabledPeers.includes("claude") && !enabledPeers.includes("opencode")) {
      return { opencode: t.skills.opencodeClaudeAdvisory };
    }
    return undefined;
  };

  // New / Edit SKILL.md
  const openNewSkillModal = () => {
    setEditorIsEdit(false);
    setEditorId("");
    setEditorContent(DEFAULT_SKILL_MD);
    setEditorPeers([...ASSET_PEERS]);
    setEditorError(null);
    setEditorLoading(false);
    setEditorOpen(true);
  };

  const openEditSkillModal = async (skill: ManagedSkill) => {
    setEditorIsEdit(true);
    setEditorId(skill.id);
    setEditorContent("");
    setEditorPeers([...skill.enabled_peers]);
    setEditorError(null);
    setEditorLoading(true);
    setEditorOpen(true);
    try {
      const res = await api.getSkillContent(skill.id);
      setEditorContent(res.content);
    } catch (err) {
      setEditorError(err instanceof Error ? err.message : String(err));
    } finally {
      setEditorLoading(false);
    }
  };

  const handleSaveSkill = async (e: React.FormEvent) => {
    e.preventDefault();
    setEditorError(null);
    if (!editorId.trim()) {
      setEditorError(t.skills.validationIdRequired);
      return;
    }
    if (!editorContent.trim()) {
      setEditorError(t.skills.validationContentRequired);
      return;
    }
    setBusyKey("save-skill");
    try {
      const saved = await api.upsertSkill({
        id: editorId.trim(),
        content: editorContent,
        enabled_peers: editorPeers,
      });
      toast.success(fmt(t.skills.savedToast, { id: saved.id }));
      setEditorOpen(false);
      await loadOverview();
    } catch (err) {
      setEditorError(err instanceof Error ? err.message : String(err));
    } finally {
      setBusyKey(null);
    }
  };

  // Import Folder / .zip
  const openImportModal = () => {
    setImportPath("");
    setImportId("");
    setImportPeers([...ASSET_PEERS]);
    setImportError(null);
    setImportOpen(true);
  };

  const handleImportSkill = async (e: React.FormEvent) => {
    e.preventDefault();
    setImportError(null);
    if (!importPath.trim()) {
      setImportError(t.skills.validationPathRequired);
      return;
    }
    setBusyKey("import-skill");
    try {
      const saved = await api.importSkill({
        source_path: importPath.trim(),
        id: importId.trim() ? importId.trim() : null,
        enabled_peers: importPeers,
      });
      toast.success(fmt(t.skills.importedToast, { id: saved.id }));
      setImportOpen(false);
      await loadOverview();
    } catch (err) {
      setImportError(err instanceof Error ? err.message : String(err));
    } finally {
      setBusyKey(null);
    }
  };

  const handleTogglePeer = async (
    skillId: string,
    currentPeers: string[],
    peerId: string
  ) => {
    const nextPeers = togglePeerInList(currentPeers, peerId);
    setBusyKey(`peer:${skillId}`);
    try {
      const saved = await api.setSkillPeers(skillId, nextPeers);
      setManaged((prev) =>
        prev.map((sk) => (sk.id === skillId ? saved : sk))
      );
    } catch (err) {
      toast.error(err instanceof Error ? err.message : String(err));
    } finally {
      setBusyKey(null);
    }
  };

  const handleDeleteSkill = async () => {
    if (!deleteTargetId) return;
    const id = deleteTargetId;
    setBusyKey(`delete:${id}`);
    try {
      await api.deleteSkill(id);
      toast.success(fmt(t.skills.deletedToast, { id }));
      setDeleteTargetId(null);
      await loadOverview();
    } catch (err) {
      toast.error(err instanceof Error ? err.message : String(err));
    } finally {
      setBusyKey(null);
    }
  };

  // Adopt & Take Over
  const openAdoptModal = (group: DiscoveredSkillGroup) => {
    const preferredSource =
      group.instances.find((i) => i.takeover_supported && !i.locked)?.harness ??
      group.instances[0]?.harness ??
      "";
    const takeOverDefaults = group.instances
      .filter((i) => i.takeover_supported && !i.locked)
      .map((i) => i.harness);
    const inferredPeers = inferPeersFromHarnesses(
      group.instances.map((i) => i.harness)
    );
    setAdoptGroup(group);
    setAdoptSourceHarness(preferredSource);
    setAdoptPeers(inferredPeers.length > 0 ? inferredPeers : [...ASSET_PEERS]);
    setAdoptTakeOverHarnesses(takeOverDefaults);
    setAdoptPreview(null);
  };

  const handleAdoptDryRun = async () => {
    if (!adoptGroup || !adoptSourceHarness) return;
    setBusyKey(`adopt:dry:${adoptGroup.id}`);
    try {
      const res = await api.adoptSkill({
        skill_id: adoptGroup.id,
        source_harness: adoptSourceHarness,
        enabled_peers: adoptPeers,
        take_over_harnesses: adoptTakeOverHarnesses,
        dry_run: true,
      });
      setAdoptPreview(res);
    } catch (err) {
      toast.error(err instanceof Error ? err.message : String(err));
    } finally {
      setBusyKey(null);
    }
  };

  const handleAdoptConfirm = async () => {
    if (!adoptGroup || !adoptSourceHarness) return;
    setBusyKey(`adopt:exec:${adoptGroup.id}`);
    try {
      const res = await api.adoptSkill({
        skill_id: adoptGroup.id,
        source_harness: adoptSourceHarness,
        enabled_peers: adoptPeers,
        take_over_harnesses: adoptTakeOverHarnesses,
        dry_run: false,
      });
      toast.success(res.message);
      setAdoptGroup(null);
      setAdoptPreview(null);
      await loadOverview();
    } catch (err) {
      toast.error(err instanceof Error ? err.message : String(err));
    } finally {
      setBusyKey(null);
    }
  };

  // Rollback (Dry-Run -> Confirm)
  const handleRollbackDryRun = async (skillId: string | null) => {
    setBusyKey(`rollback:dry:${skillId ?? "all"}`);
    try {
      const result = await api.rollbackSkill({
        skill_id: skillId,
        dry_run: true,
      });
      setRollbackTarget({ skillId, result });
    } catch (err) {
      toast.error(err instanceof Error ? err.message : String(err));
    } finally {
      setBusyKey(null);
    }
  };

  const handleRollbackConfirm = async () => {
    if (!rollbackTarget) return;
    setBusyKey(`rollback:exec:${rollbackTarget.skillId ?? "all"}`);
    try {
      const result = await api.rollbackSkill({
        skill_id: rollbackTarget.skillId,
        dry_run: false,
      });
      toast.success(result.message);
      setRollbackTarget(null);
      await loadOverview();
    } catch (err) {
      toast.error(err instanceof Error ? err.message : String(err));
    } finally {
      setBusyKey(null);
    }
  };

  const renderManagedBadges = (sk: ManagedSkill) => {
    const fileLabel =
      sk.file_count === 1
        ? fmt(t.skills.fileCountSingular, { count: sk.file_count })
        : fmt(t.skills.fileCount, { count: sk.file_count });
    return (
      <div className="harness-badges">
        <span className="pill blue">{fileLabel}</span>
        {sk.stashed_harnesses.length > 0 && (
          <span className="pill slate">
            {fmt(t.skills.stashedBadge, { count: sk.stashed_harnesses.length })}
          </span>
        )}
      </div>
    );
  };

  const renderManagedActions = (sk: ManagedSkill) => (
    <div className="asset-card-actions">
      <button
        type="button"
        className="btn btn-sm"
        disabled={!online || busyKey !== null}
        onClick={() => void openEditSkillModal(sk)}
      >
        <FileCode2 size={12} />
        {t.skills.editSkillMd}
      </button>
      {sk.stashed_harnesses.length > 0 && (
        <button
          type="button"
          className="btn btn-sm"
          disabled={!online || busyKey !== null}
          onClick={() => void handleRollbackDryRun(sk.id)}
        >
          <RotateCcw size={12} />
          {t.skills.rollback}
        </button>
      )}
      <button
        type="button"
        className="btn btn-danger btn-sm"
        disabled={!online || busyKey !== null}
        onClick={() => setDeleteTargetId(sk.id)}
      >
        <Trash2 size={12} />
        {t.skills.deleteBtn}
      </button>
    </div>
  );

  return (
    <div className="page-scroll">
      {/* Ledger KPI Strip */}
      {uiStyle === "ledger" && (
        <div className="ledger-kpi-strip">
          <div className="ledger-kpi-cell">
            <div className="ledger-kpi-num">{String(managed.length).padStart(2, "0")}</div>
            <div className="ledger-kpi-label">{t.skills.kpiManaged}</div>
          </div>
          <div className="ledger-kpi-cell">
            <div className="ledger-kpi-num is-live">
              {String(totalDistributedLinks).padStart(2, "0")}
            </div>
            <div className="ledger-kpi-label">{t.skills.kpiDistributed}</div>
          </div>
          <div className="ledger-kpi-cell">
            <div className="ledger-kpi-num">{String(discovered.length).padStart(2, "0")}</div>
            <div className="ledger-kpi-label">{t.skills.kpiDiscovered}</div>
          </div>
          <div className="ledger-kpi-cell">
            <div className="ledger-kpi-num">{String(conflictCount).padStart(2, "0")}</div>
            <div className="ledger-kpi-label">{t.skills.kpiConflicts}</div>
          </div>
        </div>
      )}

      {/* Header Toolbar */}
      <div className="card asset-header-bar">
        <div style={{ minWidth: 0 }}>
          <div style={{ fontSize: "var(--text-lg)", fontWeight: 650 }}>
            {t.skills.headerTitle}
          </div>
          <div style={{ color: "var(--text-muted)", fontSize: "var(--text-sm)" }}>
            {t.skills.headerDesc}
          </div>
        </div>

        <div className="harness-toolbar-actions">
          {uiStyle === "graphite" && (
            <div className="harness-segmented" role="group">
              <button
                type="button"
                className={`harness-seg-btn ${filterMode === "all" ? "active" : ""}`}
                onClick={() => setFilterMode("all")}
              >
                {fmt(t.skills.filterAll, { count: managed.length + discovered.length })}
              </button>
              <button
                type="button"
                className={`harness-seg-btn ${filterMode === "managed" ? "active" : ""}`}
                onClick={() => setFilterMode("managed")}
              >
                {fmt(t.skills.filterManaged, { count: managed.length })}
              </button>
              <button
                type="button"
                className={`harness-seg-btn ${filterMode === "unmanaged" ? "active" : ""}`}
                onClick={() => setFilterMode("unmanaged")}
              >
                {fmt(t.skills.filterUnmanaged, { count: discovered.length })}
              </button>
            </div>
          )}

          <div className="asset-search-wrap">
            <Search size={13} className="asset-search-icon" />
            <input
              type="text"
              className="input asset-search-input"
              placeholder={t.skills.searchPlaceholder}
              value={query}
              onChange={(e) => setQuery(e.target.value)}
            />
          </div>

          <button
            type="button"
            className="btn btn-sm"
            disabled={!online || loading}
            onClick={() => void loadOverview()}
          >
            <RefreshCw size={13} className={loading ? "spin" : ""} />
            {t.skills.refreshScan}
          </button>

          <button
            type="button"
            className="btn btn-primary btn-sm"
            disabled={!online || busyKey !== null}
            onClick={openNewSkillModal}
          >
            <Plus size={13} />
            {t.skills.newSkill}
          </button>

          <button
            type="button"
            className="btn btn-sm"
            disabled={!online || busyKey !== null}
            onClick={openImportModal}
          >
            <FolderInput size={13} />
            {t.skills.importSkill}
          </button>

          <button
            type="button"
            className="btn btn-danger btn-sm"
            disabled={!online || busyKey !== null || !hasAnyStashed}
            onClick={() => void handleRollbackDryRun(null)}
          >
            <RotateCcw size={13} />
            {t.skills.globalRollback}
          </button>
        </div>
      </div>

      {/* Section 1: Managed Skills Library */}
      {showManagedSection && (
        <section className="asset-section">
          <div className="asset-section-title">
            <Sparkles size={15} />
            <span>{fmt(t.skills.managedHeading, { count: filteredManaged.length })}</span>
          </div>

          {!loading && filteredManaged.length === 0 ? (
            <div className="card empty-state" style={{ padding: "28px 20px" }}>
              <div style={{ fontWeight: 650, fontSize: "var(--text-md)", color: "var(--text-primary)" }}>
                {t.skills.managedEmptyTitle}
              </div>
              <div style={{ fontSize: "var(--text-base)" }}>{t.skills.managedEmptyDesc}</div>
            </div>
          ) : uiStyle === "ledger" ? (
            <div className="ledger-table">
              <div className="asset-ledger-head">
                <span>{t.skills.colSkill}</span>
                <span>{t.skills.colMeta}</span>
                <span>{t.skills.colPeersMatrix}</span>
                <span style={{ textAlign: "right" }}>{t.skills.colActions}</span>
              </div>
              {filteredManaged.map((sk) => (
                <div key={sk.id} className="asset-ledger-row">
                  <div style={{ minWidth: 0 }}>
                    <div style={{ fontWeight: 650, fontSize: "var(--text-md)" }}>
                      {sk.name || sk.id}
                    </div>
                    {sk.name && sk.name !== sk.id && (
                      <div className="mono" style={{ color: "var(--text-muted)" }}>
                        {sk.id}
                      </div>
                    )}
                    {sk.description && (
                      <div style={{ fontSize: "var(--text-xs)", color: "var(--text-secondary)", marginTop: 3 }}>
                        {sk.description}
                      </div>
                    )}
                  </div>

                  <div style={{ display: "flex", flexDirection: "column", gap: 6, minWidth: 0 }}>
                    {renderManagedBadges(sk)}
                    {sk.source_origin && (
                      <div className="mono" style={{ color: "var(--text-muted)", overflowWrap: "anywhere" }}>
                        {fmt(t.skills.sourceOriginLabel, { origin: sk.source_origin })}
                      </div>
                    )}
                    {sk.updated_at > 0 && (
                      <div style={{ fontSize: "var(--text-xs)", color: "var(--text-muted)" }}>
                        {formatDateTime(sk.updated_at, locale)}
                      </div>
                    )}
                  </div>

                  <div>
                    <PeerToggleMatrix
                      t={t}
                      compact
                      enabledPeers={sk.enabled_peers}
                      peerAvatars={peerAvatars}
                      advisories={buildAdvisories(sk.enabled_peers)}
                      disabled={!online || busyKey !== null}
                      onToggle={(peerId) =>
                        void handleTogglePeer(sk.id, sk.enabled_peers, peerId)
                      }
                    />
                  </div>

                  <div className="asset-ledger-actions">{renderManagedActions(sk)}</div>
                </div>
              ))}
            </div>
          ) : uiStyle === "instrument" ? (
            <div className="harness-matrix-instrument">
              {filteredManaged.map((sk) => (
                <article key={sk.id} className="inst-card">
                  <div className="inst-head">
                    <div style={{ minWidth: 0 }}>
                      <div style={{ fontWeight: 650, fontSize: "var(--text-md)" }}>
                        {sk.name || sk.id}
                      </div>
                      {sk.name && sk.name !== sk.id && (
                        <div className="mono" style={{ color: "var(--text-muted)", marginTop: 2 }}>
                          {sk.id}
                        </div>
                      )}
                    </div>
                    {renderManagedBadges(sk)}
                  </div>

                  <div className="kv-table">
                    {sk.description && (
                      <div style={{ fontSize: "var(--text-sm)", color: "var(--text-secondary)", lineHeight: 1.45 }}>
                        {sk.description}
                      </div>
                    )}
                    {sk.source_origin && (
                      <div className="mono" style={{ color: "var(--text-muted)", overflowWrap: "anywhere" }}>
                        {fmt(t.skills.sourceOriginLabel, { origin: sk.source_origin })}
                      </div>
                    )}
                    <div className="asset-matrix-block">
                      <span className="kv-key">{t.skills.peerAccessLabel}</span>
                      <PeerToggleMatrix
                        t={t}
                        compact
                        enabledPeers={sk.enabled_peers}
                        peerAvatars={peerAvatars}
                        advisories={buildAdvisories(sk.enabled_peers)}
                        disabled={!online || busyKey !== null}
                        onToggle={(peerId) =>
                          void handleTogglePeer(sk.id, sk.enabled_peers, peerId)
                        }
                      />
                    </div>
                  </div>

                  <div className="inst-foot">{renderManagedActions(sk)}</div>
                </article>
              ))}
            </div>
          ) : (
            <div className="harness-matrix-graphite">
              {filteredManaged.map((sk) => (
                <article key={sk.id} className="card graphite-card">
                  <div style={{ display: "flex", alignItems: "flex-start", justifyContent: "space-between", gap: 10 }}>
                    <div style={{ minWidth: 0 }}>
                      <div style={{ fontWeight: 650, fontSize: "var(--text-md)" }}>
                        {sk.name || sk.id}
                      </div>
                      {sk.name && sk.name !== sk.id && (
                        <div className="mono" style={{ color: "var(--text-muted)", marginTop: 2 }}>
                          {sk.id}
                        </div>
                      )}
                    </div>
                    {renderManagedBadges(sk)}
                  </div>

                  {(sk.description || sk.source_origin) && (
                    <div className="path-well">
                      {sk.description && (
                        <div style={{ fontSize: "var(--text-sm)", color: "var(--text-secondary)" }}>
                          {sk.description}
                        </div>
                      )}
                      {sk.source_origin && (
                        <div
                          className="mono"
                          style={{
                            color: "var(--text-muted)",
                            marginTop: sk.description ? 6 : 0,
                            overflowWrap: "anywhere",
                          }}
                        >
                          {fmt(t.skills.sourceOriginLabel, { origin: sk.source_origin })}
                        </div>
                      )}
                    </div>
                  )}

                  <div className="asset-matrix-block">
                    <span className="field-label">{t.skills.peerAccessLabel}</span>
                    <PeerToggleMatrix
                      t={t}
                      enabledPeers={sk.enabled_peers}
                      peerAvatars={peerAvatars}
                      advisories={buildAdvisories(sk.enabled_peers)}
                      disabled={!online || busyKey !== null}
                      onToggle={(peerId) =>
                        void handleTogglePeer(sk.id, sk.enabled_peers, peerId)
                      }
                    />
                  </div>

                  <div className="graphite-foot">{renderManagedActions(sk)}</div>
                </article>
              ))}
            </div>
          )}
        </section>
      )}

      {/* Section 2: Discovered Unmanaged Skills */}
      {showDiscoveredSection && (
        <section className="asset-section">
          <div className="asset-section-title">
            <Search size={15} />
            <span>
              {fmt(t.skills.discoveredHeading, { count: filteredDiscovered.length })}
            </span>
          </div>

          {!loading && filteredDiscovered.length === 0 ? (
            <div className="card empty-state" style={{ padding: "24px 20px" }}>
              <div style={{ fontWeight: 650, fontSize: "var(--text-md)", color: "var(--text-primary)" }}>
                {t.skills.discoveredEmptyTitle}
              </div>
              <div style={{ fontSize: "var(--text-base)" }}>{t.skills.discoveredEmptyDesc}</div>
            </div>
          ) : (
            <div
              className={
                uiStyle === "instrument"
                  ? "harness-matrix-instrument"
                  : uiStyle === "graphite"
                    ? "harness-matrix-graphite"
                    : "asset-discovered-stack"
              }
            >
              {filteredDiscovered.map((group) => (
                <article
                  key={group.id}
                  className={
                    uiStyle === "instrument" ? "inst-card" : "card graphite-card"
                  }
                >
                  <div
                    className={uiStyle === "instrument" ? "inst-head" : ""}
                    style={
                      uiStyle === "instrument"
                        ? undefined
                        : {
                            display: "flex",
                            alignItems: "flex-start",
                            justifyContent: "space-between",
                            gap: 10,
                          }
                    }
                  >
                    <div style={{ fontWeight: 650, fontSize: "var(--text-md)" }}>
                      {group.id}
                    </div>
                    <div className="harness-badges">
                      {group.has_conflict && (
                        <span className="pill amber">
                          <AlertTriangle size={11} />
                          {t.skills.conflictBadge}
                        </span>
                      )}
                      {group.locked && (
                        <UiTooltip content={group.lock_reason ?? undefined} side="top">
                          <span className="pill slate">
                            <Lock size={11} />
                            {t.skills.lockedBadge}
                          </span>
                        </UiTooltip>
                      )}
                    </div>
                  </div>

                  <div
                    className={uiStyle === "instrument" ? "kv-table" : ""}
                    style={{ display: "flex", flexDirection: "column", gap: 8, flex: 1 }}
                  >
                    {group.lock_reason && group.locked && (
                      <div style={{ fontSize: "var(--text-xs)", color: "var(--text-muted)" }}>
                        {group.lock_reason}
                      </div>
                    )}

                    <div className="asset-instance-list">
                      {group.instances.map((inst, idx) => {
                        const meta = getHarnessMeta(inst.harness);
                        const fileLabel =
                          inst.file_count === 1
                            ? fmt(t.skills.fileCountSingular, { count: inst.file_count })
                            : fmt(t.skills.fileCount, { count: inst.file_count });
                        return (
                          <div
                            key={`${inst.harness}-${inst.path}-${idx}`}
                            className="asset-instance-item"
                          >
                            <div className="asset-instance-top">
                              <div style={{ display: "flex", alignItems: "center", gap: 7, minWidth: 0, flexWrap: "wrap" }}>
                                <PeerAvatar
                                  peerId={inst.harness}
                                  harnessKind={meta.kind}
                                  avatarUrl={peerAvatars?.[meta.defaultPeerId]}
                                  size={18}
                                />
                                <span style={{ fontWeight: 600, fontSize: "var(--text-sm)" }}>
                                  {getHarnessShortLabel(t, inst.harness) || inst.harness}
                                </span>
                                <span className="pill blue">{fileLabel}</span>
                                <span className="pill slate mono">
                                  {fmt(t.skills.hashLabel, {
                                    hash: shortHash(inst.content_hash),
                                  })}
                                </span>
                              </div>
                              <div style={{ display: "flex", gap: 4, flexWrap: "wrap" }}>
                                {inst.is_symlink && inst.symlink_target && (
                                  <UiTooltip content={inst.symlink_target} side="top">
                                    <span className="pill teal mono">
                                      <Link2 size={10} />
                                      {fmt(t.skills.symlinkBadge, {
                                        target: inst.symlink_target,
                                      })}
                                    </span>
                                  </UiTooltip>
                                )}
                                {!inst.takeover_supported && (
                                  <span className="pill slate">{t.skills.readOnlyBadge}</span>
                                )}
                                {inst.locked && (
                                  <UiTooltip content={inst.lock_reason ?? undefined} side="top">
                                    <span className="pill slate">
                                      <Lock size={10} />
                                      {t.skills.lockedBadge}
                                    </span>
                                  </UiTooltip>
                                )}
                              </div>
                            </div>
                            {inst.description && (
                              <div style={{ fontSize: "var(--text-xs)", color: "var(--text-secondary)", marginTop: 4 }}>
                                {inst.description}
                              </div>
                            )}
                            <div
                              className="mono"
                              style={{ color: "var(--text-muted)", marginTop: 3, overflowWrap: "anywhere" }}
                            >
                              {inst.path}
                            </div>
                          </div>
                        );
                      })}
                    </div>

                    {group.diff_summary.length > 0 && (
                      <div className={`asset-diff-callout ${group.has_conflict ? "conflict" : ""}`}>
                        {group.diff_summary.map((line, i) => (
                          <div key={i} className="mono">
                            {line}
                          </div>
                        ))}
                      </div>
                    )}
                  </div>

                  <div
                    className={
                      uiStyle === "instrument" ? "inst-foot" : "graphite-foot"
                    }
                    style={{ display: "flex", justifyContent: "flex-end" }}
                  >
                    <button
                      type="button"
                      className="btn btn-primary btn-sm"
                      disabled={!online || busyKey !== null || group.locked}
                      onClick={() => openAdoptModal(group)}
                    >
                      <Sparkles size={12} />
                      {t.skills.adoptBtn}
                    </button>
                  </div>
                </article>
              ))}
            </div>
          )}
        </section>
      )}

      {/* New / Edit SKILL.md Modal */}
      <ModalDialog
        open={editorOpen}
        onOpenChange={(open) => {
          if (!open && busyKey !== "save-skill") setEditorOpen(false);
        }}
        closeLabel={t.skills.close}
        title={
          editorIsEdit
            ? fmt(t.skills.editorEditTitle, { id: editorId })
            : t.skills.editorNewTitle
        }
        footer={
          <>
            <button
              type="button"
              className="btn"
              disabled={busyKey === "save-skill"}
              onClick={() => setEditorOpen(false)}
            >
              {t.skills.cancel}
            </button>
            <button
              type="submit"
              form="skill-editor-form"
              className="btn btn-primary"
              disabled={busyKey === "save-skill" || editorLoading}
            >
              {busyKey === "save-skill" ? t.skills.savingBtn : t.skills.saveSkillBtn}
            </button>
          </>
        }
      >
        {editorError && <div className="asset-form-error">{editorError}</div>}
        <form
          id="skill-editor-form"
          onSubmit={(e) => void handleSaveSkill(e)}
          style={{ display: "flex", flexDirection: "column", gap: 12 }}
        >
          <div className="field">
            <label className="field-label" htmlFor="skill-id-input">
              {t.skills.skillIdLabel}
            </label>
            <input
              id="skill-id-input"
              type="text"
              className="input mono"
              disabled={editorIsEdit}
              placeholder={t.skills.skillIdPlaceholder}
              value={editorId}
              onChange={(e) => setEditorId(e.target.value)}
            />
          </div>

          <div className="field">
            <label className="field-label" htmlFor="skill-md-input">
              {t.skills.skillMdLabel}
            </label>
            {editorLoading ? (
              <div className="empty-state" style={{ padding: 20 }}>
                {t.skills.loadingContent}
              </div>
            ) : (
              <textarea
                id="skill-md-input"
                className="input mono asset-textarea"
                rows={13}
                placeholder={t.skills.skillMdPlaceholder}
                value={editorContent}
                onChange={(e) => setEditorContent(e.target.value)}
              />
            )}
          </div>

          <div className="field">
            <span className="field-label">{t.skills.peerAccessLabel}</span>
            <PeerToggleMatrix
              t={t}
              enabledPeers={editorPeers}
              peerAvatars={peerAvatars}
              advisories={buildAdvisories(editorPeers)}
              onToggle={(peerId) =>
                setEditorPeers((prev) => togglePeerInList(prev, peerId))
              }
            />
          </div>
        </form>
      </ModalDialog>

      {/* Import Local Folder / .zip Modal */}
      <ModalDialog
        open={importOpen}
        onOpenChange={(open) => {
          if (!open && busyKey !== "import-skill") setImportOpen(false);
        }}
        closeLabel={t.skills.close}
        title={t.skills.importModalTitle}
        footer={
          <>
            <button
              type="button"
              className="btn"
              disabled={busyKey === "import-skill"}
              onClick={() => setImportOpen(false)}
            >
              {t.skills.cancel}
            </button>
            <button
              type="submit"
              form="skill-import-form"
              className="btn btn-primary"
              disabled={busyKey === "import-skill"}
            >
              <FolderInput size={13} />
              {t.skills.importConfirmBtn}
            </button>
          </>
        }
      >
        {importError && <div className="asset-form-error">{importError}</div>}
        <form
          id="skill-import-form"
          onSubmit={(e) => void handleImportSkill(e)}
          style={{ display: "flex", flexDirection: "column", gap: 12 }}
        >
          <div className="field">
            <label className="field-label" htmlFor="skill-import-path">
              {t.skills.importPathLabel}
            </label>
            <input
              id="skill-import-path"
              type="text"
              className="input mono"
              placeholder={t.skills.importPathPlaceholder}
              value={importPath}
              onChange={(e) => setImportPath(e.target.value)}
            />
            <div style={{ fontSize: "var(--text-xs)", color: "var(--text-muted)" }}>
              {t.skills.importPathHint}
            </div>
          </div>

          <div className="field">
            <label className="field-label" htmlFor="skill-import-id">
              {t.skills.importOverrideIdLabel}
            </label>
            <input
              id="skill-import-id"
              type="text"
              className="input mono"
              placeholder={t.skills.importOverrideIdPlaceholder}
              value={importId}
              onChange={(e) => setImportId(e.target.value)}
            />
          </div>

          <div className="field">
            <span className="field-label">{t.skills.peerAccessLabel}</span>
            <PeerToggleMatrix
              t={t}
              enabledPeers={importPeers}
              peerAvatars={peerAvatars}
              advisories={buildAdvisories(importPeers)}
              onToggle={(peerId) =>
                setImportPeers((prev) => togglePeerInList(prev, peerId))
              }
            />
          </div>
        </form>
      </ModalDialog>

      {/* Adopt & Take Over Skill Modal */}
      <ModalDialog
        open={adoptGroup !== null}
        onOpenChange={(open) => {
          if (!open) {
            setAdoptGroup(null);
            setAdoptPreview(null);
          }
        }}
        closeLabel={t.skills.close}
        title={adoptGroup ? fmt(t.skills.adoptTitle, { id: adoptGroup.id }) : ""}
        footer={
          adoptGroup ? (
            adoptPreview ? (
              <>
                <button
                  type="button"
                  className="btn"
                  disabled={busyKey !== null}
                  onClick={() => setAdoptPreview(null)}
                >
                  {t.skills.back}
                </button>
                <button
                  type="button"
                  className="btn btn-primary"
                  disabled={busyKey !== null}
                  onClick={() => void handleAdoptConfirm()}
                >
                  <Check size={13} />
                  {t.skills.adoptConfirmBtn}
                </button>
              </>
            ) : (
              <>
                <button
                  type="button"
                  className="btn"
                  disabled={busyKey !== null}
                  onClick={() => setAdoptGroup(null)}
                >
                  {t.skills.cancel}
                </button>
                <button
                  type="button"
                  className="btn btn-primary"
                  disabled={busyKey !== null || !adoptSourceHarness}
                  onClick={() => void handleAdoptDryRun()}
                >
                  <Eye size={13} />
                  {t.skills.adoptPreviewBtn}
                </button>
              </>
            )
          ) : null
        }
      >
        {adoptGroup &&
          (adoptPreview ? (
            <AssetMutationPreviewBody
              result={adoptPreview}
              actionsHeading={fmt(t.skills.mutationPreviewActions, {
                count: adoptPreview.actions.length,
              })}
              emptyMessage={t.skills.discoveredEmptyDesc}
              t={t}
            />
          ) : (
            <>
              {(adoptGroup.has_conflict || adoptGroup.diff_summary.length > 0) && (
                <div className="asset-diff-callout conflict">
                  <div style={{ fontWeight: 650, display: "flex", alignItems: "center", gap: 6, marginBottom: 4 }}>
                    <AlertTriangle size={13} />
                    {t.skills.adoptConflictTitle}
                  </div>
                  {adoptGroup.diff_summary.map((line, i) => (
                    <div key={i} className="mono">
                      {line}
                    </div>
                  ))}
                </div>
              )}

              <div className="field">
                <span className="field-label">{t.skills.adoptSourceLabel}</span>
                <div className="asset-radio-list">
                  {adoptGroup.instances.map((inst) => {
                    const selected = adoptSourceHarness === inst.harness;
                    const meta = getHarnessMeta(inst.harness);
                    const fileLabel =
                      inst.file_count === 1
                        ? fmt(t.skills.fileCountSingular, { count: inst.file_count })
                        : fmt(t.skills.fileCount, { count: inst.file_count });
                    return (
                      <label
                        key={`${inst.harness}-${inst.path}`}
                        className={`asset-radio-card ${selected ? "selected" : ""}`}
                      >
                        <input
                          type="radio"
                          name="skill-adopt-source"
                          checked={selected}
                          onChange={() => setAdoptSourceHarness(inst.harness)}
                        />
                        <div style={{ flex: 1, minWidth: 0 }}>
                          <div style={{ display: "flex", alignItems: "center", gap: 6, flexWrap: "wrap" }}>
                            <PeerAvatar
                              peerId={inst.harness}
                              harnessKind={meta.kind}
                              avatarUrl={peerAvatars?.[meta.defaultPeerId]}
                              size={16}
                            />
                            <span style={{ fontWeight: 600 }}>
                              {getHarnessShortLabel(t, inst.harness) || inst.harness}
                            </span>
                            <span className="pill blue">{fileLabel}</span>
                            <span className="pill slate mono">
                              {fmt(t.skills.hashLabel, {
                                hash: shortHash(inst.content_hash),
                              })}
                            </span>
                            {inst.is_symlink && inst.symlink_target && (
                              <span className="pill teal mono">
                                <Link2 size={10} />
                                {fmt(t.skills.symlinkBadge, {
                                  target: inst.symlink_target,
                                })}
                              </span>
                            )}
                            {!inst.takeover_supported && (
                              <span className="pill slate">{t.skills.readOnlyBadge}</span>
                            )}
                          </div>
                          {inst.description && (
                            <div style={{ fontSize: "var(--text-xs)", color: "var(--text-secondary)", marginTop: 4 }}>
                              {inst.description}
                            </div>
                          )}
                          <div className="mono" style={{ color: "var(--text-muted)", marginTop: 2 }}>
                            {inst.path}
                          </div>
                        </div>
                      </label>
                    );
                  })}
                </div>
              </div>

              <div className="field">
                <span className="field-label">{t.skills.adoptPeersLabel}</span>
                <PeerToggleMatrix
                  t={t}
                  enabledPeers={adoptPeers}
                  peerAvatars={peerAvatars}
                  advisories={buildAdvisories(adoptPeers)}
                  onToggle={(peerId) =>
                    setAdoptPeers((prev) => togglePeerInList(prev, peerId))
                  }
                />
              </div>

              <div className="field">
                <span className="field-label">{t.skills.adoptTakeOverLabel}</span>
                <div style={{ fontSize: "var(--text-xs)", color: "var(--text-muted)" }}>
                  {t.skills.adoptTakeOverHint}
                </div>
                <div className="asset-checkbox-grid">
                  {adoptGroup.instances.map((inst) => {
                    const supported = inst.takeover_supported && !inst.locked;
                    const checked = adoptTakeOverHarnesses.includes(inst.harness);
                    const peerId = toAssetPeerId(inst.harness);
                    return (
                      <label
                        key={`takeover-${inst.harness}-${inst.path}`}
                        className="toggle-row"
                        style={{ opacity: supported ? 1 : 0.6 }}
                      >
                        <div style={{ display: "flex", alignItems: "center", gap: 8, minWidth: 0 }}>
                          <input
                            type="checkbox"
                            disabled={!supported}
                            checked={checked}
                            onChange={(e) => {
                              const on = e.target.checked;
                              setAdoptTakeOverHarnesses((prev) =>
                                on
                                  ? Array.from(new Set([...prev, inst.harness]))
                                  : prev.filter((h) => h !== inst.harness)
                              );
                            }}
                          />
                          <span style={{ fontWeight: 600 }}>
                            {getHarnessShortLabel(t, peerId ?? inst.harness) || inst.harness}
                          </span>
                        </div>
                        {!inst.takeover_supported && (
                          <span className="pill slate">{t.skills.readOnlyBadge}</span>
                        )}
                      </label>
                    );
                  })}
                </div>
              </div>
            </>
          ))}
      </ModalDialog>

      {/* Rollback Dry-Run Preview Modal */}
      <ModalDialog
        open={rollbackTarget !== null}
        onOpenChange={(open) => {
          if (!open && busyKey === null) setRollbackTarget(null);
        }}
        closeLabel={t.skills.close}
        title={
          rollbackTarget
            ? rollbackTarget.skillId
              ? fmt(t.skills.rollbackSingleTitle, { id: rollbackTarget.skillId })
              : t.skills.rollbackGlobalTitle
            : t.skills.rollbackGlobalTitle
        }
        footer={
          rollbackTarget ? (
            <>
              <button
                type="button"
                className="btn"
                disabled={busyKey !== null}
                onClick={() => setRollbackTarget(null)}
              >
                {rollbackTarget.result.actions.length > 0
                  ? t.skills.cancel
                  : t.skills.close}
              </button>
              {rollbackTarget.result.actions.length > 0 && (
                <button
                  type="button"
                  className="btn btn-danger"
                  disabled={busyKey !== null}
                  onClick={() => void handleRollbackConfirm()}
                >
                  <RotateCcw size={13} />
                  {t.skills.rollbackConfirmBtn}
                </button>
              )}
            </>
          ) : null
        }
      >
        {rollbackTarget && (
          <AssetMutationPreviewBody
            result={rollbackTarget.result}
            actionsHeading={fmt(t.skills.mutationPreviewActions, {
              count: rollbackTarget.result.actions.length,
            })}
            emptyMessage={t.skills.rollbackNoActions}
            t={t}
          />
        )}
      </ModalDialog>

      {/* Delete Confirmation */}
      <ConfirmDialog
        open={deleteTargetId !== null}
        onOpenChange={(open) => {
          if (!open) setDeleteTargetId(null);
        }}
        title={t.skills.deleteTitle}
        description={
          deleteTargetId
            ? fmt(t.skills.deleteConfirm, { id: deleteTargetId })
            : ""
        }
        confirmLabel={t.skills.deleteBtn}
        cancelLabel={t.skills.cancel}
        destructive
        busy={deleteTargetId !== null && busyKey === `delete:${deleteTargetId}`}
        onConfirm={handleDeleteSkill}
      />
    </div>
  );
};
