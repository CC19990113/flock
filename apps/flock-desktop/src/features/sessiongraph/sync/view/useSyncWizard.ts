import { useEffect, useLayoutEffect, useRef, useState } from "react";
import { api } from "../../../../api";
import { usePreferences } from "../../../../PreferencesContext";
import { useDesktop, type LegacyOverlayProps } from "../../../../runtime";
import type { SessionGraphSourceDiscovery } from "../../../../types";
import { selectProgress, UNCONFIRMED_STOP, validRunId } from "../model";
import { useForeground } from "../model/foreground";
import { syncMessages } from "./messages";

// The modal can scroll the orbit out of view while the user reads the log.
export function useOrbitVisibility(animate: boolean) {
  const [element, ref] = useState<HTMLDivElement | null>(null);
  const [visible, setVisible] = useState<HTMLDivElement | null>(null);
  useEffect(() => {
    setVisible(null);
    if (!element || typeof IntersectionObserver !== "function") return;
    let current = true;
    const observer = new IntersectionObserver(([entry]) => {
      if (current) setVisible(entry?.isIntersecting ? element : null);
    });
    observer.observe(element);
    return () => { current = false; observer.disconnect(); };
  }, [element]);
  return { ref, moving: animate && !!element && visible === element };
}

export function selectedSourcesFor(
  rows: SessionGraphSourceDiscovery[],
  setup: LegacyOverlayProps["sync"]["initialSetup"],
  draft: string[] | null,
) {
  const wanted = draft ?? (setup?.initialized && setup.enabled_sources.length ? setup.enabled_sources : null);
  return rows.filter(row => row.available && (wanted
    ? wanted.includes(row.source)
    : row.session_count > 0 || row.source === "flock_rooms" || row.source === "chatgpt"));
}

function describeError(reason: unknown) {
  return reason instanceof Error ? reason.message : String(reason);
}

// Both presentations mount this hook only for an open wizard. The shell owns
// polling and WS delivery. A new POST must not reuse the previous run's result.
export function useSyncWizard({
  isOpen, syncing, progress: latest, expectedRunId, pollError, initialSetup, onSyncPending, onSyncStarted,
}: LegacyOverlayProps["sync"]) {
  const { online } = useDesktop();
  const { reducedMotion, resolvedLocale } = usePreferences();
  const messages = syncMessages[resolvedLocale];
  const foreground = useForeground();
  const progress = validRunId(expectedRunId) && latest?.run_id === expectedRunId ? latest : null;
  const status = selectProgress({ syncing, progress }, {
    foreground: foreground && online, visible: isOpen, reducedMotion,
  });
  const unconfirmed = status.running && pollError === UNCONFIRMED_STOP;
  const [editing, setEditing] = useState<"select" | "retry" | null>(
    !syncing && !status.terminal ? "select" : null,
  );
  // A matching frame supersedes manual recovery, including a fast terminal.
  const selecting = editing === "retry" ? unconfirmed : editing === "select" && !status.running;
  const [scan, setScan] = useState(0);
  const [discovered, setDiscovered] = useState<SessionGraphSourceDiscovery[]>([]);
  const [scanning, setScanning] = useState(true);
  const [discoverError, setDiscoverError] = useState<string | null>(null);
  const [draft, setDraft] = useState<string[] | null>(null);
  const [starting, setStarting] = useState(false);
  const [startError, setStartError] = useState<string | null>(null);
  const pending = useRef<(() => void) | null>(null);

  useLayoutEffect(() => () => pending.current?.(), []);
  useLayoutEffect(() => {
    if (editing && !selecting) setEditing(null);
  }, [editing, selecting]);

  useEffect(() => {
    if (!selecting || !online) return;
    let current = true;
    setScanning(true);
    setDiscoverError(null);
    void Promise.resolve().then(async () => {
      if (!current) return;
      try {
        const rows = await api.discoverSessionGraph();
        if (current) setDiscovered(rows);
      } catch (reason) {
        if (current) setDiscoverError(describeError(reason));
      } finally {
        if (current) setScanning(false);
      }
    });
    return () => { current = false; };
  }, [selecting, online, scan]);

  const selected = selectedSourcesFor(discovered, initialSetup, draft);
  const selectedSources = selected.map(row => row.source);
  const selectedSummary = {
    count: selected.length,
    sessions: selected.reduce((sum, row) => sum + row.session_count, 0),
    bytes: selected.reduce((sum, row) => sum + row.total_bytes, 0),
  };
  const canStart = selecting && online && (!syncing || unconfirmed) &&
    !starting && !scanning && !discoverError && selected.length > 0;

  function runDiscovery() {
    if (pending.current || (status.running && !unconfirmed)) return;
    setStartError(null);
    setScanning(true);
    setEditing(unconfirmed ? "retry" : "select");
    setScan(version => version + 1);
  }

  function setSelectedSources(next: string[]) {
    if (pending.current) return;
    setStartError(null);
    setDraft(next);
  }

  function toggleSource(source: string) {
    setSelectedSources(selectedSources.includes(source)
      ? selectedSources.filter(id => id !== source)
      : [...selectedSources, source]);
  }

  async function handleStartSync() {
    if (!canStart || pending.current) return;
    // The POST has no abort signal. Bound the UI wait and discard any late
    // acknowledgement without assuming the server cancelled its work.
    let cancelled = false;
    let timer: ReturnType<typeof setTimeout> | undefined;
    const deadline = new Promise<never>((_, reject) => {
      const expire = () => reject(new Error(messages.startFailed));
      timer = setTimeout(expire, 30_000);
      pending.current = () => {
        cancelled = true;
        clearTimeout(timer);
        onSyncPending(false);
        expire();
      };
    });
    onSyncPending(true);
    setStarting(true);
    setStartError(null);
    try {
      const result = await Promise.race([deadline, api.startSessionGraphSync({
        sources: selectedSources, force: Boolean(initialSetup?.initialized), save_setup: true,
      })]);
      if (cancelled) return;
      if (!result?.started || !validRunId(result.run_id)) throw new Error(messages.startFailed);
      onSyncStarted(result.run_id);
      setEditing(null);
    } catch (reason) {
      if (!cancelled) setStartError(describeError(reason));
    } finally {
      clearTimeout(timer);
      pending.current = null;
      if (!cancelled) {
        onSyncPending(false);
        setStarting(false);
      }
    }
  }

  const stage = selecting
    ? (scanning && online && !discovered.length ? "discovering" : "select")
    : status.phase === "done" ? "done" : "syncing";

  return {
    messages, online, stage, status, progress, scanning, discovered, discoverError,
    runDiscovery, selectedSources, selectedSummary, setSelectedSources, toggleSource,
    starting, startError, canStart, handleStartSync,
  };
}

export type Wizard = ReturnType<typeof useSyncWizard>;
