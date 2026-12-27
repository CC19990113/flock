import {
  useCallback, useLayoutEffect, useRef, useState, useSyncExternalStore, type ComponentType,
} from "react";
import { FolderInput, FolderSearch, Plus, RefreshCw, RotateCcw } from "lucide-react";
import { toast } from "sonner";
import { api } from "../../api";
import { AsyncState, Button, Toolbar } from "../../components/ui";
import { fmt } from "../../i18n";
import { usePreferences } from "../../PreferencesContext";
import { useDesktop, type LegacyPageProps, type Resource } from "../../runtime";
import { ASSET_PEERS, type SkillsOverviewResponse } from "../../types";
import { AssetMutationPreviewBody, ExternalSourcesModal } from "../assets/catalog/view";
import { MutationDialog } from "../assets/mutation/view";
import { SkillForm } from "./SkillForm";
import { skillMessages } from "./messages";
import { createSkillGuard, editSkill, skillRequests, type FormDraft, type SkillDraft } from "./model/changes";
import { checkOverview } from "./model/data";
import styles from "./skills.module.css";

export interface SkillCatalogProps {
  overview: SkillsOverviewResponse;
  busy: boolean;
  disabled: boolean;
  peerAvatars?: Record<string, string>;
  open: (draft: SkillDraft) => void;
}

type WorkspaceProps = LegacyPageProps["skills"] & {
  Catalog: ComponentType<SkillCatalogProps>;
  className: string;
};

type Scan = Omit<Resource<SkillsOverviewResponse>, "retry">;

function useOverview(online: boolean, invalid: string) {
  const [scan, setScan] = useState<Scan>({ status: "loading", data: null, refreshing: false, error: null });
  const generation = useRef(0);
  const connected = useRef(false);
  const refresh = useCallback(async () => {
    if (!connected.current) return;
    const token = ++generation.current;
    setScan(prev => prev.data ? { ...prev, refreshing: true }
      : { status: "loading", data: null, refreshing: false, error: null });
    try {
      // Ignore a StrictMode replay or a superseded read before touching the transport.
      await Promise.resolve();
      if (generation.current !== token) return;
      const data = checkOverview(await api.getSkillsOverview(), invalid);
      if (generation.current !== token) return;
      const status = data.managed.length || data.discovered.length ? "ready" : "empty";
      setScan({ status, data, refreshing: false, error: null });
    } catch (cause) {
      if (generation.current !== token) return;
      const error = cause instanceof Error ? cause : new Error(String(cause));
      setScan(prev => ({ ...prev, status: "error", refreshing: false, error }));
    }
  }, [invalid]);

  useLayoutEffect(() => {
    connected.current = online;
    if (online) void refresh();
    return () => {
      connected.current = false;
      generation.current++;
    };
  }, [online, refresh]);

  return { ...scan, retry: refresh };
}

function changed(form: FormDraft | null, data: SkillsOverviewResponse | null) {
  if (!data || !form) return false;
  // A reconnect or failed write may have changed the sources or distribution.
  // Keep the draft available for inspection but never apply it to a new object.
  if (form.kind === "adopt") {
    return JSON.stringify(form.group) !== JSON.stringify(data.discovered.find(item => item.id === form.group.id));
  }
  if (form.kind === "edit" && form.original) {
    return JSON.stringify(form.original) !== JSON.stringify(data.managed.find(item => item.id === form.id));
  }
  return false;
}

export function SkillsWorkspace(props: WorkspaceProps) {
  const desktop = useDesktop();
  return <ScopedSkills key={desktop.scopeId} {...props} online={props.online && desktop.online} />;
}

function ScopedSkills({ online, peerAvatars, Catalog, className }: WorkspaceProps) {
  const { t, resolvedLocale } = usePreferences();
  const s = t.skills;
  const m = skillMessages[resolvedLocale];
  const scan = useOverview(online, m.invalid);
  const [sources, setSources] = useState(false);
  const [draft, setDraft] = useState<SkillDraft | null>(null);
  const form = draft?.kind === "edit" || draft?.kind === "import" || draft?.kind === "adopt" ? draft : null;
  const heading = useRef<HTMLHeadingElement>(null);
  const opener = useRef<HTMLElement | null>(null);
  const current = useRef(false);
  const invalid = useRef(m.invalid);
  const importedId = useRef<string | null>(null);
  const [guard] = useState(() => createSkillGuard(
    api, () => current.current, () => invalid.current,
    id => { importedId.current = id; },
  ));
  const review = useSyncExternalStore(guard.subscribe, guard.getSnapshot, guard.getSnapshot);
  const writing = review.status === "writing";
  const blocked = !online ? t.app.daemonOffline : scan.refreshing || scan.status === "loading" ? s.refreshScan
    : scan.error ? scan.error.message || m.invalid : changed(form, scan.data) ? m.changed : null;
  const disabled = !!blocked || writing;
  const requests = skillRequests(draft, s, m);

  useLayoutEffect(() => {
    current.current = !blocked;
    invalid.current = m.invalid;
    return () => { current.current = false; };
  }, [blocked, m.invalid]);
  useLayoutEffect(() => () => { guard.invalidate(); }, [guard]);

  function open(next: SkillDraft) {
    if (!current.current || draft || sources || guard.getSnapshot().status !== "idle") return;
    opener.current = document.activeElement instanceof HTMLElement ? document.activeElement : null;
    setDraft(next);
    if (next.kind === "delete" || next.kind === "peers" || next.kind === "rollback") {
      void guard.prepare(skillRequests(next, s, m));
    }
  }

  const change = useCallback((next: FormDraft) => {
    if (guard.invalidate()) setDraft(next);
  }, [guard]);

  const catalog = scan.data && <Catalog overview={scan.data} busy={writing}
    disabled={disabled} open={open} peerAvatars={peerAvatars} />;

  return (
    <div className={className}>
      <header className={styles.header}>
        <div className={styles.stack}>
          <h2 tabIndex={-1} ref={heading}>{s.headerTitle}</h2>
          <div className={styles.note}>{s.headerDesc}</div>
        </div>
        <Toolbar aria-label={s.colActions}>
          <Button variant="primary" disabled={disabled} onClick={() => open(editSkill())}>
            <Plus size={16} aria-hidden />{s.newSkill}
          </Button>
          <Button disabled={disabled} onClick={() => open({ kind: "import", id: "", path: "", peers: [...ASSET_PEERS] })}>
            <FolderInput size={16} aria-hidden />{s.importSkill}
          </Button>
          <Button disabled={disabled} onClick={() => setSources(true)}>
            <FolderSearch size={16} aria-hidden />{s.externalSourcesBtn}
          </Button>
          <Button disabled={!online || writing || scan.refreshing || scan.status === "loading"}
            onClick={() => void scan.retry()}>
            <RefreshCw size={16} aria-hidden />{s.refreshScan}
          </Button>
          <Button disabled={disabled || !scan.data?.managed.some(item => item.stashed_harnesses.length)}
            onClick={() => open({ kind: "rollback", id: null })}>
            <RotateCcw size={16} aria-hidden />{s.globalRollback}
          </Button>
        </Toolbar>
      </header>

      {!online ? <>
        <div className={styles.notice} role="status">{t.app.daemonOffline} {scan.data && m.stale}</div>
        {catalog}
      </> : scan.status === "empty" && !scan.refreshing ? catalog : (
        <AsyncState resource={scan} empty={catalog}>{() => catalog}</AsyncState>
      )}

      {form && (
        <SkillForm draft={form} peerAvatars={peerAvatars} online={online} writing={writing}
          blocked={blocked} retry={online && scan.error && !scan.refreshing ? scan.retry : undefined}
          change={change} close={() => { if (guard.cancel()) setDraft(null); }}
          submit={() => {
            if (current.current && guard.getSnapshot().status === "idle") void guard.prepare(requests);
          }}
        />
      )}
      {draft && (
        <MutationDialog
          guard={guard} requests={requests} disabled={!!blocked}
          returnFocusRef={form && review.status !== "succeeded" ? undefined : opener}
          confirmLabel={draft.kind === "adopt" ? s.adoptConfirmBtn : draft.kind === "rollback" ? s.rollbackConfirmBtn
            : draft.kind === "delete" ? s.deleteBtn : draft.kind === "edit" ? s.saveSkillBtn
            : draft.kind === "import" ? s.importConfirmBtn : undefined}
          onClose={() => {
            if (!form || review.status === "succeeded") {
              if (!opener.current?.isConnected || opener.current.matches(":disabled")) opener.current = heading.current;
              setDraft(null);
            }
          }}
          onResult={result => {
            void scan.retry();
            if (draft.kind === "import" && result.status === "succeeded" && importedId.current) {
              toast.success(fmt(s.importedToast, { id: importedId.current }));
            }
            importedId.current = null;
          }}
        >
          {(preview, request) => (
            <AssetMutationPreviewBody result={preview} t={t}
              actionsHeading={fmt(s.mutationPreviewActions, { count: preview.actions.length })}
              emptyMessage={request.action === "rollbackSkill" ? s.rollbackNoActions : m.noChanges} />
          )}
        </MutationDialog>
      )}
      <ExternalSourcesModal open={sources} kind="skill" t={t} onOpenChange={setSources} onChanged={scan.retry} />
    </div>
  );
}
