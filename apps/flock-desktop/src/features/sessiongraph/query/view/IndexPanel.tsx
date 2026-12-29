import { useEffect, useRef, useState } from "react";
import { Database, ExternalLink, RefreshCw, SlidersHorizontal } from "lucide-react";
import { api, formatBytes } from "../../../../api";
import { Badge, Button, ConfirmDialog, ProgressBar } from "../../../../components/ui";
import { usePreferences } from "../../../../PreferencesContext";
import { fmt } from "../../../../i18n";
import { handleExternalLinkClick } from "../../../../lib/externalUrl";
import { useDesktop, useViewState, type LegacyPageProps } from "../../../../runtime";
import type {
  SessionGraphIndexResponse, SessionGraphProgressPayload, SessionGraphStatusResponse,
  SessionGraphWorkspacesResponse,
} from "../../../../types";
import { mergeWarnings } from "../model/feed";
import { validDiagnostics } from "../model/results";
import { SyncReport } from "../../sync/view/SyncReport";
import { syncMessages } from "../../sync/view/messages";
import { validIndexReport } from "../../sync/model";
import { selectProgress } from "../../sync/view";
import { useQueryMessages } from "./messages";
import styles from "./query.module.css";

export type SessionGraphPageProps = LegacyPageProps["sessiongraph"] & {
  progress?: SessionGraphProgressPayload | null;
};

export function useIndexInfo(online: boolean, syncing = false) {
  const [status, setStatus] = useState<SessionGraphStatusResponse | null>(null);
  const [warnings, setWarnings] = useState(() => mergeWarnings(undefined, {}));
  const [workspaces, setWorkspaces] = useState<string[]>([]);
  const [error, setError] = useState<string | null>(null);
  const [revision, setRevision] = useState(0);
  const [busy, setBusy] = useViewState("sessiongraph", "rebuilding", false);
  const [report, setReport] = useState<SessionGraphIndexResponse | null>(null);
  const [failure, setFailure] = useState<string | null>(null);
  const submitting = useRef(false);
  const { m } = useQueryMessages();

  useEffect(() => {
    if (!online || busy) return;
    let active = true;
    async function read() {
      const result = await api.sessionGraphStatus();
      if (!active) return;
      if (result?.operation !== "status" || !validDiagnostics(result) || typeof result.indexed !== "boolean" ||
        (result.digests != null && !Number.isSafeInteger(result.digests)) ||
        (result.indexed && ![result.sessions, result.entries, result.workspaces, result.bytes]
          .every(Number.isSafeInteger))) throw new Error(m.invalidResponse);
      setStatus(result);
      setError(null);
      setWarnings(mergeWarnings(undefined, result));
      setWorkspaces([]);
      if (result.indexed) {
        const data = await api.querySessionGraph<SessionGraphWorkspacesResponse>({
          operation: "workspaces", limit: 50,
        });
        if (data?.operation !== "workspaces" || !validDiagnostics(data) || !Array.isArray(data.workspaces) ||
          !data.workspaces.every(item => typeof item?.workspace === "string")) {
          throw new Error(m.invalidResponse);
        }
        if (!active) return;
        setWorkspaces(data.workspaces.map(item => item.workspace));
        setWarnings(mergeWarnings(result, data));
      }
    }
    void read().catch(reason => { if (active) setError(String(reason)); });
    return () => { active = false; };
  }, [online, syncing, busy, revision, m.invalidResponse]);

  async function rebuild() {
    if (!online || busy || syncing || submitting.current) return;
    submitting.current = true;
    setBusy(true);
    setFailure(null);
    setReport(null);
    try {
      const result = await api.querySessionGraph<SessionGraphIndexResponse>({ operation: "index", node: "local" });
      if (!validIndexReport(result)) {
        throw new Error(m.invalidResponse);
      }
      setReport(result);
    } catch (reason) {
      setFailure(String(reason));
    } finally {
      submitting.current = false;
      setBusy(false);
    }
  }

  return { status, workspaces, warnings, error, refresh: () => setRevision(n => n + 1), busy, report, failure, rebuild };
}

export function IndexPanel({ info, online, syncing = false, progress, onOpenWizard }:
  SessionGraphPageProps & { info: ReturnType<typeof useIndexInfo> }) {
  const { sg, m, resolvedLocale } = useQueryMessages();
  const { t, reducedMotion } = usePreferences();
  const { sleeping } = useDesktop();
  const sync = selectProgress({ syncing, progress }, { foreground: !sleeping, visible: true, reducedMotion });
  const [confirm, setConfirm] = useState(false);
  const trigger = useRef<HTMLButtonElement>(null);
  const { status, report, busy, error, failure, warnings } = info;
  const blocked = !online || busy || syncing;
  useEffect(() => {
    if ((!online || syncing) && !busy) setConfirm(false);
  }, [online, syncing, busy]);
  return (
    <section className={styles.stack} aria-label={m.index}>
      <div className={styles.between}>
        <div className={styles.line}><Database size={16} aria-hidden /><strong>{m.index}</strong></div>
        <a
          className={styles.docsLink}
          href={resolvedLocale === "zh-CN"
            ? "https://cc19990113.github.io/flock/docs/memory/sessiongraph-v7/"
            : "https://cc19990113.github.io/flock/docs/en/memory/sessiongraph-v7/"}
          target="_blank"
          rel="noopener noreferrer"
          onClick={handleExternalLinkClick}
        >
          <ExternalLink size={12} aria-hidden />
          <span>{resolvedLocale === "zh-CN" ? "v7 文档" : "v7 Docs"}</span>
        </a>
      </div>
      {online && !status && !error && <span role="status">{sg.loadingMoreBtn}</span>}
      {status && <div className={styles.meta}>
        {status.indexed ? fmt(sg.statsIndexed, {
          sessions: status.sessions, entries: status.entries, workspaces: status.workspaces,
          size: formatBytes(status.bytes),
        }) : sg.statsNotIndexed}
        {status.digests != null && <> · {fmt(m.stats, { count: status.digests })}</>}
      </div>}
      {(warnings.degraded || warnings.degradedReason) && (
        <div role="status">{warnings.degradedReason || sg.degradedBadge}</div>
      )}
      {warnings.unavailableNodes.map(node => (
        <div key={node.hubId} role="status">{node.displayName || node.hubId} · {node.reason}</div>
      ))}
      {warnings.remoteErrors.map(node => (
        <div key={node.hubId} role="alert">{node.displayName || node.hubId} · {node.error}</div>
      ))}
      {error && <div role="alert" className={styles.problem}>
        {status && m.stale} {error}
        <Button disabled={!online || busy} onClick={info.refresh}>{m.retry}</Button>
      </div>}
      {sync.running && <>
        <span role="status">{t.wizard.phaseLabels[sync.phase ?? ""] ?? m.syncing}
          {sync.value != null && " " + sync.value + "%"}</span>
        <ProgressBar aria-label={m.syncing} value={sync.value} />
      </>}
      {sync.phase === "error" && <div role="alert" className={styles.problem}>{sync.error || m.syncingError}</div>}
      {sync.phase === "cancelled" && <div role="status">{syncMessages[resolvedLocale].cancelled}</div>}
      {sync.terminal && progress?.report && !report && <SyncReport progress={progress} />}
      <div className={styles.line}>
        {onOpenWizard && <Button onClick={onOpenWizard} disabled={!online || busy}>
          <SlidersHorizontal size={15} aria-hidden />{sync.running ? m.syncing : sg.setupSourcesBtn}
        </Button>}
        <Button ref={trigger} disabled={blocked} busy={busy} onClick={() => setConfirm(true)}>
          <RefreshCw size={15} aria-hidden />{busy ? sg.reindexing : sg.reindexBtn}
        </Button>
      </div>
      {failure && <div role="alert" className={styles.problem}>{failure}</div>}
      {report && <div role="status" className={styles.meta}>
        {fmt(sg.reindexDone, {
          discovered: report.discovered, added: report.added, updated: report.updated,
          skipped: report.skipped, elapsed: report.elapsedMs,
        })}
        {report.failed.length > 0 && <details>
          <summary><Badge tone="warning">{fmt(m.failedFiles, { count: report.failed.length })}</Badge></summary>
          {report.failed.map((file, index) => <div key={index}>{file.path} · {file.reason}</div>)}
        </details>}
      </div>}
      <ConfirmDialog open={confirm && (busy || (online && !syncing))}
        onOpenChange={setConfirm} title={sg.reindexBtn} description={m.rebuild} busy={busy}
        confirmLabel={sg.reindexBtn} cancelLabel={m.cancel} returnFocusRef={trigger} onConfirm={info.rebuild} />
    </section>
  );
}
