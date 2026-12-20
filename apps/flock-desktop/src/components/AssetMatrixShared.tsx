import React, { useEffect, useState } from "react";
import { FolderSearch, Info, Plus, Trash2 } from "lucide-react";
import { toast } from "sonner";
import { api } from "../api";
import { getHarnessMeta, getHarnessShortLabel } from "../harnesses";
import { fmt, type Messages } from "../i18n";
import {
  ASSET_PEERS,
  type AssetMutationResult,
  type ExternalSourceInfo,
} from "../types";
import { PeerAvatar } from "./PeerAvatar";
import { ModalDialog } from "./ui/Dialog";
import { UiTooltip } from "./ui/Tooltip";

export function isExternalSourceHarness(raw?: string | null): boolean {
  const s = (raw ?? "").trim();
  return s.startsWith("external:") || s.startsWith("custom:");
}

export function formatSourceHarnessLabel(
  t: Messages,
  raw?: string | null
): string {
  const s = (raw ?? "").trim();
  if (s === "external:cursor") return "Cursor";
  if (s === "external:windsurf") return "Windsurf";
  if (s === "external:claude-desktop") return "Claude Desktop";
  if (s === "external:codebuddy") return "CodeBuddy CN";
  if (s === "external:codebuddy-cn") return "CodeBuddy CN";
  if (s === "external:zcode") return "ZCode";
  if (s === "external:qoder") return "Qoder";
  if (s === "external:kimi") return "Kimi Code";
  if (s === "external:vscode") return "VS Code";
  if (s === "external:magpie") return "Magpie";
  if (s === "external:agents") return "~/.agents/skills";
  if (s === "external:xdg-agents") return "~/.config/agents/skills";
  if (s === "external:linked-lib") return t.externalSources.linkedLibLabel;
  if (s.startsWith("custom:")) return s.slice("custom:".length);
  return getHarnessShortLabel(t, s) || s;
}

export function toAssetPeerId(raw?: string | null): string | null {
  const meta = getHarnessMeta(raw);
  if (meta.kind === "remote" || meta.kind === "cloud") return null;
  return meta.defaultPeerId;
}

export function togglePeerInList(peers: string[], peerId: string): string[] {
  const norm = peerId.toLowerCase();
  if (peers.includes(norm)) {
    return peers.filter((p) => p !== norm);
  }
  return ASSET_PEERS.filter((p) => p === norm || peers.includes(p));
}

export function inferPeersFromHarnesses(harnesses: string[]): string[] {
  const set = new Set<string>();
  for (const h of harnesses) {
    const peer = toAssetPeerId(h);
    if (peer) set.add(peer);
  }
  return ASSET_PEERS.filter((p) => set.has(p));
}

interface PeerToggleMatrixProps {
  t: Messages;
  enabledPeers: string[];
  onToggle: (peerId: string) => void;
  disabled?: boolean;
  peerAvatars?: Record<string, string>;
  advisories?: Partial<Record<string, string>>;
  compact?: boolean;
}

/**
 * Renders the per-harness independent toggle matrix with optional per-peer advisory indicators.
 */
export const PeerToggleMatrix: React.FC<PeerToggleMatrixProps> = ({
  t,
  enabledPeers,
  onToggle,
  disabled = false,
  peerAvatars,
  advisories,
  compact = false,
}) => {
  return (
    <div className={`asset-peer-matrix ${compact ? "compact" : ""}`}>
      {ASSET_PEERS.map((peerId) => {
        const active = enabledPeers.includes(peerId);
        const meta = getHarnessMeta(peerId);
        const label = getHarnessShortLabel(t, peerId);
        const advisory = advisories?.[peerId];
        const avatarUrl = peerAvatars?.[peerId] ?? peerAvatars?.[meta.target];

        const btn = (
          <button
            key={peerId}
            type="button"
            disabled={disabled}
            aria-pressed={active}
            className={`asset-peer-pill ${active ? "active" : ""} ${
              advisory ? "has-advisory" : ""
            }`}
            onClick={() => onToggle(peerId)}
          >
            <PeerAvatar
              peerId={peerId}
              harnessKind={meta.kind}
              avatarUrl={avatarUrl}
              size={15}
            />
            <span className="asset-peer-pill-label">{label}</span>
            {advisory && (
              <span className="asset-peer-advisory-dot" aria-label={advisory}>
                <Info size={11} />
              </span>
            )}
          </button>
        );

        return advisory ? (
          <UiTooltip key={peerId} content={advisory} side="top">
            {btn}
          </UiTooltip>
        ) : (
          btn
        );
      })}
    </div>
  );
};

interface AssetMutationPreviewBodyProps {
  result: AssetMutationResult;
  actionsHeading: string;
  emptyMessage: string;
  t: Messages;
}

/**
 * Renders dry-run file actions and diff previews returned by MCP/Skill adopt & rollback endpoints.
 */
export const AssetMutationPreviewBody: React.FC<AssetMutationPreviewBodyProps> = ({
  result,
  actionsHeading,
  emptyMessage,
  t,
}) => {
  return (
    <>
      <div style={{ fontSize: "var(--text-base)", fontWeight: 500 }}>
        {result.message}
      </div>
      <div className="field-label">{actionsHeading}</div>
      {result.actions.length === 0 ? (
        <div
          className="path-well"
          style={{ color: "var(--text-muted)", fontSize: "var(--text-sm)" }}
        >
          {emptyMessage}
        </div>
      ) : (
        <div className="asset-preview-list">
          {result.actions.map((act, idx) => (
            <div
              key={`${act.harness}-${act.path}-${idx}`}
              className="asset-preview-item"
            >
              <div className="asset-preview-head">
                <div style={{ display: "flex", alignItems: "center", gap: 6, flexWrap: "wrap" }}>
                  <span className="pill accent">{act.action}</span>
                  <span className="pill slate">
                    {formatSourceHarnessLabel(t, act.harness)}
                  </span>
                </div>
                <span className="mono" style={{ color: "var(--text-muted)" }}>
                  {act.path}
                </span>
              </div>
              {act.summary && (
                <div style={{ fontSize: "var(--text-sm)", color: "var(--text-secondary)" }}>
                  {act.summary}
                </div>
              )}
              {act.diff_preview && (
                <pre className="diff-box" style={{ margin: 0 }}>
                  {act.diff_preview}
                </pre>
              )}
            </div>
          ))}
        </div>
      )}
    </>
  );
};

interface ExternalSourcesModalProps {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  kind: "mcp" | "skill";
  t: Messages;
  onChanged: () => void | Promise<void>;
}

export const ExternalSourcesModal: React.FC<ExternalSourcesModalProps> = ({
  open,
  onOpenChange,
  kind,
  t,
  onChanged,
}) => {
  const [sources, setSources] = useState<ExternalSourceInfo[]>([]);
  const [loading, setLoading] = useState(false);
  const [label, setLabel] = useState("");
  const [path, setPath] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const loadSources = async () => {
    setLoading(true);
    try {
      const all = await api.listAssetSources();
      setSources(all.filter((s) => s.kind === kind));
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setLoading(false);
    }
  };

  useEffect(() => {
    if (open) {
      setError(null);
      void loadSources();
    }
  }, [open, kind]);

  const handleAdd = async (e: React.FormEvent) => {
    e.preventDefault();
    if (!label.trim() || !path.trim()) return;
    setBusy(true);
    setError(null);
    try {
      const created = await api.addAssetSource({
        kind,
        label: label.trim(),
        path: path.trim(),
      });
      toast.success(fmt(t.externalSources.addedToast, { label: created.label }));
      setLabel("");
      setPath("");
      await loadSources();
      await onChanged();
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setBusy(false);
    }
  };

  const handleRemove = async (id: string) => {
    setBusy(true);
    setError(null);
    try {
      await api.removeAssetSource(kind, id);
      toast.success(fmt(t.externalSources.removedToast, { id }));
      await loadSources();
      await onChanged();
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setBusy(false);
    }
  };

  const autoSources = sources.filter((s) => !s.custom);
  const customSources = sources.filter((s) => s.custom);

  return (
    <ModalDialog
      open={open}
      onOpenChange={onOpenChange}
      title={kind === "mcp" ? t.externalSources.modalTitleMcp : t.externalSources.modalTitleSkill}
      panelClassName="modal-panel asset-modal-lg"
    >
      <div style={{ fontSize: "var(--text-sm)", color: "var(--text-muted)" }}>
        {t.externalSources.modalDesc}
      </div>
      {error && <div className="form-error">{error}</div>}

        <div className="field">
          <span className="field-label">{t.externalSources.autoHeading}</span>
          {autoSources.length === 0 && !loading ? (
            <div className="path-well" style={{ color: "var(--text-muted)", fontSize: "var(--text-sm)" }}>
              {t.externalSources.emptyAuto}
            </div>
          ) : (
            <div className="asset-instance-list">
              {autoSources.map((s) => (
                <div key={`${s.id}-${s.path}`} className="asset-instance-item">
                  <div className="asset-instance-top">
                    <div style={{ display: "flex", alignItems: "center", gap: 6 }}>
                      <FolderSearch size={14} />
                      <span style={{ fontWeight: 600, fontSize: "var(--text-sm)" }}>{s.label}</span>
                      <span className="pill slate">{t.externalSources.autoBadge}</span>
                    </div>
                  </div>
                  <div className="mono" style={{ color: "var(--text-muted)", marginTop: 3, overflowWrap: "anywhere" }}>
                    {s.path}
                  </div>
                </div>
              ))}
            </div>
          )}
        </div>

        <div className="field">
          <span className="field-label">{t.externalSources.customHeading}</span>
          {customSources.length === 0 ? (
            <div className="path-well" style={{ color: "var(--text-muted)", fontSize: "var(--text-sm)" }}>
              {t.externalSources.emptyCustom}
            </div>
          ) : (
            <div className="asset-instance-list">
              {customSources.map((s) => (
                <div key={s.id} className="asset-instance-item">
                  <div className="asset-instance-top">
                    <div style={{ display: "flex", alignItems: "center", gap: 6 }}>
                      <FolderSearch size={14} />
                      <span style={{ fontWeight: 600, fontSize: "var(--text-sm)" }}>{s.label}</span>
                      <span className="pill blue">{t.externalSources.customBadge}</span>
                    </div>
                    <button
                      type="button"
                      className="btn btn-danger btn-xs"
                      disabled={busy}
                      onClick={() => void handleRemove(s.id)}
                    >
                      <Trash2 size={11} />
                      {t.externalSources.removeBtn}
                    </button>
                  </div>
                  <div className="mono" style={{ color: "var(--text-muted)", marginTop: 3, overflowWrap: "anywhere" }}>
                    {s.path}
                  </div>
                </div>
              ))}
            </div>
          )}
        </div>

        <form onSubmit={(e) => void handleAdd(e)} className="field" style={{ marginTop: 4 }}>
          <div className="asset-form-grid">
            <label className="field">
              <span className="field-label">{t.externalSources.labelField}</span>
              <input
                type="text"
                className="input"
                placeholder={t.externalSources.labelPlaceholder}
                value={label}
                onChange={(e) => setLabel(e.target.value)}
                required
              />
            </label>
            <label className="field">
              <span className="field-label">
                {kind === "mcp" ? t.externalSources.pathFieldMcp : t.externalSources.pathFieldSkill}
              </span>
              <input
                type="text"
                className="input mono"
                placeholder={
                  kind === "mcp"
                    ? t.externalSources.pathPlaceholderMcp
                    : t.externalSources.pathPlaceholderSkill
                }
                value={path}
                onChange={(e) => setPath(e.target.value)}
                required
              />
            </label>
          </div>
          <div style={{ display: "flex", justifyContent: "flex-end", marginTop: 6 }}>
            <button
              type="submit"
              className="btn btn-primary btn-sm"
              disabled={busy || !label.trim() || !path.trim()}
            >
              <Plus size={13} />
              {t.externalSources.addBtn}
            </button>
          </div>
        </form>
    </ModalDialog>
  );
};
