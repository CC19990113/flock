import { useLayoutEffect, useRef, useState } from "react";
import { toast } from "sonner";
import { api } from "../../api";
import { getHarnessRestartNotice } from "../../harnesses";
import { usePreferences } from "../../PreferencesContext";
import type { LegacyPageProps } from "../../runtime";
import type { DoctorReport, PeerProfile } from "../../types";
import { createMutationGuard, MutationDialog, type MutationSnapshot } from "../assets/mutation/view";
import { integrationRequests, reviewRequests, type Change } from "./changes";
import { harnessMessages } from "./messages";
import { useHarnessList } from "./useHarnessList";

export function useHarnessOperations(props: LegacyPageProps["harnesses"]) {
  const { online, peers, onSavePeer } = props;
  const { t, resolvedLocale } = usePreferences();
  const m = harnessMessages[resolvedLocale];
  const resource = useHarnessList(props, m.invalid);
  const list = resource.data ?? [];
  const [doctor, setDoctor] = useState<DoctorReport | null>(null);
  const [checking, setChecking] = useState(false);
  const diagnostic = useRef(0);
  const [draft, setDraft] = useState<{ change: Change; source: typeof list } | null>(null);
  const change = draft?.change;
  const opener = useRef<HTMLElement | null>(null);
  const active = useRef(false);
  const save = useRef(onSavePeer);
  const [guard] = useState(() => createMutationGuard<PeerProfile>({
    applyHarness: (target, dry) => api.applyHarness(target, dry),
    rollbackHarness: (target, dry) => api.rollbackHarness(target, dry),
    isCurrent: () => active.current,
    confirm: ({ params }) => {
      if (!save.current) throw new Error("Peer editor unavailable");
      return save.current(params);
    },
  }));

  useLayoutEffect(() => { save.current = onSavePeer; }, [onSavePeer]);
  useLayoutEffect(() => {
    // Loss of connection must stop the rest of a batch, even if the socket
    // reconnects before the in-flight item settles.
    if (guard.getSnapshot().status !== "writing") active.current = online;
    if (!online) {
      active.current = false;
      setChecking(false);
      setDoctor(null);
    }
    return () => {
      active.current = false;
      diagnostic.current++;
    };
  }, [online, guard]);
  useLayoutEffect(() => () => {
    // A StrictMode mount replay has no outstanding operation.
    if (guard.getSnapshot().status !== "idle") guard.dispose();
  }, [guard]);

  const blocked = !online || resource.status !== "ready" || resource.refreshing;
  const busy = !!change || checking;
  const disabled = busy || blocked;
  const apply = integrationRequests({ action: "applyHarness" }, list);
  const rollback = integrationRequests({ action: "rollbackHarness" }, list);

  function review(next: Change, trigger: HTMLElement | null) {
    if (disabled || !active.current || guard.getSnapshot().status !== "idle") return;
    if ((next.action === "skip" || next.action === "dispatch") && !onSavePeer) return;
    const requests = reviewRequests(next, list, peers, t, m);
    if (!requests.length) return;
    opener.current = trigger;
    setDraft({ change: next, source: list });
    void guard.prepare(requests);
  }

  function completed(result: MutationSnapshot<PeerProfile>) {
    if (!online) return;
    for (const item of result.items) {
      const data = item.result;
      if (data && "target" in data && data.needs_restart) {
        toast.warning(t.harnesses.restartRequired, {
          description: getHarnessRestartNotice(t, data.target), duration: 7000,
        });
      }
    }
    // Also re-read after an uncertain or partial write. Never replay the batch.
    if (result.items.some(item => item.request.action !== "confirm")) void resource.retry();
  }

  const requests = change ? reviewRequests(change, list, peers, t, m) : [];
  // Detection details can change under the same target (for example, a
  // different config path). Running/idle transitions alone are harmless.
  const moved = draft && draft.source !== list && requests.some(request => {
    if (request.action !== "applyHarness" && request.action !== "rollbackHarness") return false;
    const before = draft.source.find(h => h.id === request.target);
    const now = list.find(h => h.id === request.target);
    return before?.details !== now?.details || before?.applied !== now?.applied ||
      before?.installed !== now?.installed;
  });
  const unavailable = blocked || !!moved ||
    (!onSavePeer && (change?.action === "skip" || change?.action === "dispatch"));
  const snapshot = guard.getSnapshot();
  const stale = (snapshot.status === "ready" || snapshot.status === "previewing" ||
    snapshot.status === "unchanged") && (unavailable || !guard.matches(snapshot, requests));
  const dialog = change && (
    <MutationDialog
      guard={guard}
      requests={requests}
      disabled={unavailable}
      returnFocusRef={opener}
      confirmLabel={change.action === "applyHarness" ? t.harnesses.confirmApply :
        change.action === "rollbackHarness" ? t.harnesses.confirmRollback : undefined}
      onClose={() => {
        if (online && stale) toast.info(m.changed);
        active.current = online;
        setDraft(null);
      }}
      onResult={completed}
    />
  );

  async function check() {
    if (!online || busy) return;
    const ticket = ++diagnostic.current;
    setChecking(true);
    try {
      const report = await api.doctorHarnesses();
      if (ticket !== diagnostic.current) return;
      if (!Array.isArray(report?.checks) || !report.checks.every(c => c &&
        typeof c.ok === "boolean" && typeof c.name === "string" &&
        typeof c.message === "string" && (c.target == null || typeof c.target === "string"))) {
        throw new Error(m.invalidDoctor);
      }
      setDoctor(report);
    } catch (err) {
      if (ticket === diagnostic.current) toast.error(err instanceof Error ? err.message : String(err));
    } finally {
      if (ticket === diagnostic.current) setChecking(false);
    }
  }

  return {
    resource, list, dialog, review, busy, disabled, doctor, check, checking,
    closeDoctor: () => setDoctor(null),
    canApply: apply.length > 0, canRollback: rollback.length > 0,
    hasPending: integrationRequests({ action: "applyHarness", onlyNew: true }, list).length > 0,
  };
}
