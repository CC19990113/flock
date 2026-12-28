import { useLayoutEffect, useRef, useState } from "react";
import { toast } from "sonner";
import { api } from "../../api";
import { getHarnessRestartNotice } from "../../harnesses";
import { usePreferences } from "../../PreferencesContext";
import type { LegacyPageProps } from "../../runtime";
import type { HarnessTarget, PeerProfile } from "../../types";
import { createMutationGuard, MutationDialog, type MutationSnapshot } from "../assets/mutation/view";
import { integrationRequests, reviewRequests, type Change } from "./changes";
import { normalizeDoctor, type DoctorState } from "./doctor";
import { unchangedTarget } from "./integration";
import { createReadGate } from "./reads";
import { harnessMessages } from "./messages";
import { useHarnessList } from "./useHarnessList";

export function useHarnessOperations(props: LegacyPageProps["harnesses"]) {
  const { online, peers, onSavePeer } = props;
  const { t, resolvedLocale } = usePreferences();
  const m = harnessMessages[resolvedLocale];
  const resource = useHarnessList(props, m.invalid);
  const list = resource.data ?? [];
  const [doctor, setDoctor] = useState<DoctorState | null>(null);
  const checking = !!doctor?.checking;
  const [diagnostic] = useState(createReadGate);
  const [draft, setDraft] = useState<{ change: Change; source: typeof list } | null>(null);
  const change = draft?.change;
  const opener = useRef<HTMLElement | null>(null);
  const active = useRef(false);
  const blocked = !online || resource.status !== "ready" || resource.refreshing;
  const live = useRef({ list, draft, blocked, onSavePeer, peers, m });
  useLayoutEffect(() => {
    live.current = { list, draft, blocked, onSavePeer, peers, m };
  });

  function closeDoctor() {
    diagnostic.invalidate();
    setDoctor(null);
  }

  function invalidateDoctor() {
    diagnostic.invalidate();
    setDoctor(prev => prev && { ...prev, checking: false, stale: true });
  }

  // A different detection snapshot can invalidate an otherwise successful report.
  const previousList = useRef(resource.data);
  useLayoutEffect(() => {
    if (previousList.current !== resource.data) {
      previousList.current = resource.data;
      setDoctor(prev => prev?.report && !prev.checking ? { ...prev, stale: true } : prev);
    }
  }, [resource.data]);

  function verifyWrite(target: HarnessTarget) {
    const current = live.current;
    const source = current.draft?.source;
    if (current.blocked || !source || !unchangedTarget(target, source, current.list)) {
      throw new Error(current.m.changed);
    }
    invalidateDoctor();
  }

  const [guard] = useState(() => createMutationGuard<PeerProfile>({
    applyHarness: (target, dry) => {
      if (!dry) verifyWrite(target);
      return api.applyHarness(target, dry);
    },
    rollbackHarness: (target, dry) => {
      if (!dry) verifyWrite(target);
      return api.rollbackHarness(target, dry);
    },
    isCurrent: () => active.current,
    confirm: async ({ params }) => {
      const current = live.current;
      if (!current.onSavePeer || current.blocked) throw new Error(current.m.changed);
      invalidateDoctor();
      await current.onSavePeer(params);
      if (!active.current) return;
      const saved = live.current.peers?.find(peer => peer.id === params.id);
      if (!saved || saved.permissions.skip_permissions !== params.permissions.skip_permissions ||
          saved.permissions.dispatch_preference !== params.permissions.dispatch_preference) {
        toast.info(live.current.m.awaitPeer);
      }
    },
  }));

  useLayoutEffect(() => {
    // Loss of connection must stop the rest of a batch, even if the socket
    // reconnects before the in-flight item settles.
    if (guard.getSnapshot().status !== "writing") active.current = online;
    if (!online) {
      active.current = false;
      closeDoctor();
    }
    return () => {
      active.current = false;
      diagnostic.invalidate();
    };
  }, [online, guard, diagnostic]);
  useLayoutEffect(() => () => {
    // A StrictMode mount replay has no outstanding operation.
    if (guard.getSnapshot().status !== "idle") guard.dispose();
  }, [guard]);

  const busy = !!change || checking;
  const disabled = busy || blocked;
  const apply = integrationRequests({ action: "applyHarness" }, list);
  const rollback = integrationRequests({ action: "rollbackHarness" }, list);

  function review(next: Change, trigger: HTMLElement | null) {
    if (disabled || diagnostic.busy || !active.current || guard.getSnapshot().status !== "idle") return;
    if ((next.action === "skip" || next.action === "dispatch") && !onSavePeer) return;
    const requests = reviewRequests(next, list, peers, t, m);
    if (!requests.length) return;
    opener.current = trigger;
    setDraft({ change: next, source: list });
    void guard.prepare(requests);
  }

  function completed(result: MutationSnapshot<PeerProfile>) {
    for (const item of result.items) {
      const data = item.result;
      if (data && "target" in data && data.needs_restart) {
        toast.warning(t.harnesses.restartRequired, {
          description: getHarnessRestartNotice(t, data.target), duration: 7000,
        });
      }
    }
    // Also re-read after an uncertain or partial write. Never replay the batch.
    if (result.items.some(item => item.request.action !== "confirm")) void resource.refreshAfterWrite();
  }

  const requests = change ? reviewRequests(change, list, peers, t, m) : [];
  // Detection details can change under the same target (for example, a
  // different config path). Running/idle transitions alone are harmless.
  const moved = draft && draft.source !== list && requests.some(request => {
    if (request.action !== "applyHarness" && request.action !== "rollbackHarness") return false;
    return !unchangedTarget(request.target, draft.source, list);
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

  function check() {
    if (!online || busy || diagnostic.busy || !active.current || guard.getSnapshot().status !== "idle") return;
    setDoctor(prev => ({ report: prev?.report, checking: true, stale: !!prev?.report }));
    return diagnostic.read(async () => {
      const report = await api.doctorHarnesses();
      try {
        return normalizeDoctor(report);
      } catch {
        throw new Error(m.invalidDoctor);
      }
    }, report => setDoctor({ report, checking: false, stale: false }), false, reason => {
      const error = reason instanceof Error ? reason.message : String(reason);
      setDoctor(prev => ({ report: prev?.report, checking: false, stale: !!prev?.report, error: error || m.invalidDoctor }));
    });
  }

  return {
    resource, list, dialog, review, busy, disabled, doctor, check, checking,
    closeDoctor,
    canApply: apply.length > 0, canRollback: rollback.length > 0,
    hasPending: integrationRequests({ action: "applyHarness", onlyNew: true }, list).length > 0,
  };
}
