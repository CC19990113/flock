import { useCallback, useLayoutEffect, useMemo, useRef, useState, useSyncExternalStore, type ReactNode } from "react";
import { api } from "../../../api";
import { AsyncState, Button } from "../../../components/ui";
import { fmt } from "../../../i18n";
import { usePreferences } from "../../../PreferencesContext";
import { useDesktop, type LegacyPageProps } from "../../../runtime";
import type { DiscoveredMcpGroup, ManagedMcpServer, UpsertMcpServerRequest } from "../../../types";
import {
  AssetMutationPreviewBody, ExternalSourcesModal, togglePeerInList, type AssetSnapshot,
} from "../../assets/catalog/view";
import { MutationDialog } from "../../assets/mutation/view";
import { mcpMessages } from "../messages";
import { adoptionRequest, changeAdoption, initialAdoption, type Adoption } from "../model/adoption";
import { createMcpGuard, type McpReview } from "../model/operations";
import { validateOverview } from "../model/overview";
import { useMcpRead } from "../model/useMcpRead";
import { AdoptionDialog } from "./AdoptionDialog";
import { McpEditor } from "./McpEditor";
import { ToolInspector } from "./ToolInspector";
import styles from "../mcp.module.css";

export interface McpControls {
  snapshot: Extract<AssetSnapshot, { kind: "mcp" }>;
  peerAvatars?: Record<string, string>;
  busy: boolean;
  disabled: boolean;
  refreshing: boolean;
  refresh: () => Promise<void>;
  edit: (server?: ManagedMcpServer) => void;
  remove: (id: string) => void;
  togglePeer: (server: ManagedMcpServer, peer: string) => void;
  keepAlive: (server: ManagedMcpServer, enabled: boolean) => void;
  inspect: (id: string) => void;
  adopt: (group: DiscoveredMcpGroup) => void;
  sources: () => void;
}

type Overlay =
  | { kind: "adopt"; group: DiscoveredMcpGroup; draft: Adoption }
  | { kind: "edit"; server?: ManagedMcpServer }
  | { kind: "inspect"; id: string }
  | { kind: "sources" };

type Props = LegacyPageProps["mcp"] & { children: (controls: McpControls) => ReactNode };

// Both views mount this owner, never each other. The fallback and new catalog
// share one MCP guard. The shared external sources dialog owns its own writes.
export function McpWorkspace(props: Props) {
  const { scopeId, online } = useDesktop();
  return <ScopedWorkspace key={scopeId} {...props} online={props.online && online} />;
}

function ScopedWorkspace({ online, harnesses, peerAvatars, children }: Props) {
  const { t, resolvedLocale } = usePreferences();
  const m = t.mcp;
  const labels = mcpMessages[resolvedLocale];
  const load = useCallback(async () => validateOverview(await api.getMcpOverview(), labels.invalid), [labels]);
  // A reconnect read may have started before the write finished. Begin a new
  // generation after each result instead of joining an older pending request.
  const [revision, setRevision] = useState(0);
  const resource = useMcpRead(online, "mcp", load, revision);
  const overview = resource.data;
  const [overlay, setOverlay] = useState<Overlay | null>(null);
  const [confirmation, setConfirmation] = useState<McpReview | null>(null);
  const available = online && resource.status === "ready" && !resource.refreshing;
  const active = useRef(false);
  const returnFocus = useRef<HTMLElement | null>(null);
  const invalid = useRef(labels.invalid);
  useLayoutEffect(() => { invalid.current = labels.invalid; }, [labels]);
  const [guard] = useState(() => createMcpGuard(api, () => active.current, () => invalid.current));
  const review = useSyncExternalStore(guard.subscribe, guard.getSnapshot, guard.getSnapshot);
  const writing = review.status === "writing";
  const busy = review.status !== "idle";
  const disabled = !available || busy;

  const snapshot = useMemo(() => overview && ({
    kind: "mcp" as const, overview, harnesses,
  }), [overview, harnesses]);

  // Reconnects and post-write reloads must not silently rebase a live draft.
  const changed = useMemo(() => {
    if (!overview) return false;
    if (overlay?.kind === "adopt") {
      const latest = overview.discovered.find(item => item.id === overlay.group.id);
      return JSON.stringify(latest) !== JSON.stringify(overlay.group);
    }
    if (overlay?.kind === "edit" && overlay.server) {
      const latest = overview.managed.find(item => item.server.id === overlay.server?.id);
      return JSON.stringify(latest?.server) !== JSON.stringify(overlay.server);
    }
    return false;
  }, [overlay, overview]);

  useLayoutEffect(() => {
    active.current = available && !changed;
    return () => { active.current = false; };
  }, [available, changed]);
  useLayoutEffect(() => () => { guard.cancel(); }, [guard]);

  const adoption = overlay?.kind === "adopt" ? adoptionRequest(overlay.group, overlay.draft) : null;
  const request = overlay?.kind === "adopt" ? adoption : confirmation;

  function prepare(next: McpReview | null) {
    if (!active.current || !next || guard.getSnapshot().status !== "idle") return;
    const opener = document.activeElement;
    returnFocus.current = opener instanceof HTMLElement ? opener : null;
    if (next.action === "confirm") setConfirmation(next);
    void guard.prepare([next]);
  }

  function invalidate() {
    if (!guard.invalidate()) return false;
    setConfirmation(null);
    return true;
  }

  function closeOverlay() {
    if (invalidate()) setOverlay(null);
  }

  function save(payload: UpsertMcpServerRequest) {
    prepare({
      action: "confirm", operation: m.saveServerBtn, target: payload.id,
      impact: fmt(labels.save, {
        transport: payload.transport.type, peers: payload.enabled_peers.join(", ") || labels.noPeers,
        keepAlive: payload.keep_alive ? labels.on : labels.off,
      }),
      params: { kind: "save", payload },
    });
  }

  const notice = !online ? <div role="status">{t.app.daemonOffline}</div>
    : resource.error ? <div className={styles.error} role="alert">
      {resource.error.message}
      <Button busy={resource.refreshing} onClick={() => void resource.retry()}>{m.refreshScan}</Button>
    </div>
    : changed ? <div className={styles.error} role="alert">{labels.stale}</div> : null;
  const common = { peerAvatars, disabled: disabled || changed, notice, writing, onClose: closeOverlay };
  const taken = (id: string) => !!overview?.managed.some(item => item.server.id === id);

  return (
    <div className={styles.workspace}>
      {!online && <div role="status">{t.app.daemonOffline}</div>}
      {(online || overview) && <AsyncState resource={resource}>
        {() => snapshot && children({
          snapshot, peerAvatars, busy, disabled, refreshing: resource.refreshing,
          refresh: resource.retry,
          sources: () => setOverlay({ kind: "sources" }),
          inspect: id => setOverlay({ kind: "inspect", id }),
          edit: server => setOverlay({ kind: "edit", server }),
          adopt: group => {
            if (!group.locked) setOverlay({ kind: "adopt", group, draft: initialAdoption(group) });
          },
          remove: id => prepare({
            action: "confirm", operation: "deleteMcp", target: id, impact: fmt(m.deleteConfirm, { id }),
            params: { kind: "delete", id },
          }),
          togglePeer: (server, peer) => {
            const peers = togglePeerInList(server.enabled_peers, peer);
            prepare({
              action: "confirm", operation: m.peerAccessLabel, target: server.id,
              impact: fmt(labels.peers, { peers: peers.join(", ") || labels.noPeers }),
              params: { kind: "peers", id: server.id, peers },
            });
          },
          keepAlive: (server, enabled) => save({
            id: server.id, description: server.description, transport: server.transport,
            enabled_peers: server.enabled_peers, keep_alive: enabled,
            idle_timeout_secs: server.idle_timeout_secs, call_timeout_secs: server.call_timeout_secs,
          }),
        })}
      </AsyncState>}
      {overlay?.kind === "edit" && (
        <McpEditor {...common} server={overlay.server} taken={taken} onEdit={invalidate} onReview={save} />
      )}
      {overlay?.kind === "inspect" && <ToolInspector server={overlay.id} online={online} onClose={closeOverlay} />}
      {overlay?.kind === "adopt" && (
        <AdoptionDialog {...common} group={overlay.group} draft={overlay.draft} replacing={taken(overlay.group.id)}
          onEdit={patch => {
            const draft = changeAdoption(guard, overlay.draft, patch);
            if (draft) setOverlay({ ...overlay, draft });
          }}
          onPreview={() => prepare(adoption)} />
      )}
      <ExternalSourcesModal kind="mcp" t={t} open={overlay?.kind === "sources"}
        onOpenChange={open => { if (!open) closeOverlay(); }} onChanged={resource.retry} />
      <MutationDialog guard={guard} requests={request ? [request] : []} disabled={!available || changed}
        returnFocusRef={returnFocus}
        confirmLabel={adoption ? m.adoptConfirmBtn : undefined}
        onResult={() => setRevision(value => value + 1)}
        onClose={() => {
          setConfirmation(null);
          if (review.status === "succeeded") setOverlay(null);
        }}>
        {preview => (
          <AssetMutationPreviewBody result={preview} actionsHeading={fmt(m.mutationPreviewActions, { count: preview.actions.length })}
            emptyMessage={labels.empty} t={t} />
        )}
      </MutationDialog>
    </div>
  );
}
