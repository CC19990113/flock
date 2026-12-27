import { useEffect, useLayoutEffect, useRef, useState, useSyncExternalStore } from "react";
import { api } from "../../../../api";
import { usePreferences } from "../../../../PreferencesContext";
import { useDesktop, type LegacyOverlayProps } from "../../../../runtime";
import type { SessionGraphSourceDiscovery } from "../../../../types";
import { selectProgress } from "../model";
import { syncMessages } from "./messages";

function subscribeForeground(notify: () => void) {
  document.addEventListener("visibilitychange", notify);
  window.addEventListener("focus", notify);
  window.addEventListener("blur", notify);
  return () => {
    document.removeEventListener("visibilitychange", notify);
    window.removeEventListener("focus", notify);
    window.removeEventListener("blur", notify);
  };
}

function inForeground() {
  return !document.hidden && document.hasFocus();
}

// The modal can scroll the orbit out of view while the user reads the log.
export function useOrbitVisibility(animate: boolean) {
  const [element, ref] = useState<HTMLDivElement | null>(null);
  const [visible, setVisible] = useState(false);
  useEffect(() => {
    if (!element || typeof IntersectionObserver === "undefined") return;
    const observer = new IntersectionObserver(([entry]) => setVisible(entry.isIntersecting));
    observer.observe(element);
    return () => observer.disconnect();
  }, [element]);
  return { ref, moving: animate && visible };
}

export function selectedSourcesFor(
  rows: SessionGraphSourceDiscovery[],
  setup: LegacyOverlayProps["sync"]["initialSetup"],
  draft: string[] | null,
) {
  const wanted = draft ?? (setup?.initialized && setup.enabled_sources.length ? setup.enabled_sources : null);
  return rows.filter(row => row.available && (wanted
    ? wanted.includes(row.source)
    : row.session_count > 0 || row.source === "flock_rooms"));
}

function describeError(reason: unknown) {
  return reason instanceof Error ? reason.message : String(reason);
}

// Both presentations mount this hook only for an open wizard. The shell owns
// polling and WS delivery. A new POST must not reuse the previous run's result.
export function useSyncWizard({ isOpen, syncing, progress: latest, initialSetup, onSyncStarted }: LegacyOverlayProps["sync"]) {
  const { online } = useDesktop();
  const { reducedMotion, resolvedLocale } = usePreferences();
  const messages = syncMessages[resolvedLocale];
  const foreground = useSyncExternalStore(subscribeForeground, inForeground, () => false);
  const [previousRun, setPreviousRun] = useState<string>();
  const progress = latest?.run_id === previousRun ? null : latest;
  const status = selectProgress({ syncing, progress }, {
    foreground: foreground && online, visible: isOpen, reducedMotion,
  });
  const [editing, setEditing] = useState(!syncing && !status.terminal);
  const selecting = editing && !status.running;
  const [scan, setScan] = useState(0);
  const [discovered, setDiscovered] = useState<SessionGraphSourceDiscovery[]>([]);
  const [scanning, setScanning] = useState(true);
  const [discoverError, setDiscoverError] = useState<string | null>(null);
  const [draft, setDraft] = useState<string[] | null>(null);
  const [starting, setStarting] = useState(false);
  const [startError, setStartError] = useState<string | null>(null);
  const pending = useRef(false);
  const mounted = useRef(false);
  const terminalRun = useRef<string | undefined>(undefined);

  useLayoutEffect(() => {
    mounted.current = true;
    return () => { mounted.current = false; };
  }, []);
  useLayoutEffect(() => {
    terminalRun.current = status.terminal ? progress?.run_id : undefined;
    if (status.running) setEditing(false);
  }, [progress?.run_id, status.running, status.terminal]);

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
  const canStart = selecting && online && !syncing && !starting && !scanning && !discoverError && selected.length > 0;

  function runDiscovery() {
    if (pending.current || status.running) return;
    setStartError(null);
    setScanning(true);
    setEditing(true);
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
    pending.current = true;
    setStarting(true);
    setStartError(null);
    try {
      const result = await api.startSessionGraphSync({
        sources: selectedSources, force: Boolean(initialSetup?.initialized), save_setup: true,
      });
      if (!mounted.current) return;
      if (!result?.started || !result.run_id) throw new Error(messages.startFailed);
      setEditing(false);
      if (latest && latest.run_id !== result.run_id) setPreviousRun(latest.run_id);
      // A fast run can finish over WS before its start request resolves.
      if (terminalRun.current !== result.run_id) onSyncStarted(result.run_id);
    } catch (reason) {
      if (mounted.current) setStartError(describeError(reason));
    } finally {
      pending.current = false;
      if (mounted.current) setStarting(false);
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
