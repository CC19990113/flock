import { useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState } from "react";
import { toast } from "sonner";
import { api } from "../../../../api";
import { usePreferences } from "../../../../PreferencesContext";
import { createResourceStore, useDesktop, useViewState, type LegacyPageProps, type Resource } from "../../../../runtime";
import type { FederationStatusResponse } from "../../../../types";
import { selectPairQueue } from "../model";
import { pairMessages } from "./messages";
import { checkInvites, checkPairs, networkPatch, resolveSection, type Section, type NetworkDraft } from "./state";

export type FederationPageProps = LegacyPageProps["federation"];
export type ReadyProps = FederationPageProps & { status: FederationStatusResponse };
export type Controller = ReturnType<typeof useFederation>;

function useFeed<T>(read: () => Promise<T>, online: boolean, snapshot: FederationStatusResponse) {
  const [resource, setResource] = useState<Resource<T>>({
    status: "loading", data: null, refreshing: false, error: null, retry: async () => {},
  });
  const feed = useRef<ReturnType<typeof createResourceStore<T>> | null>(null);
  const last = useRef<T | null>(null);
  useLayoutEffect(() => {
    if (!online) return;
    const store = createResourceStore(read, () => false);
    feed.current = store;
    if (last.current !== null) store.replace("list", last.current);
    const unsubscribe = store.subscribe("list", () => {
      const next = store.getSnapshot("list");
      last.current = next.data;
      setResource(next);
    });
    return () => {
      unsubscribe();
      store.dispose();
      feed.current = null;
    };
  }, [read, online]);

  useLayoutEffect(() => {
    if (online) void feed.current?.refresh("list");
  }, [snapshot, online, read]);

  // Join any outstanding pre-write read, then read back the committed result.
  const readBack = useCallback(async () => {
    const store = feed.current;
    if (!store) return;
    const value = store.getSnapshot("list");
    if (value.refreshing || value.status === "loading") await store.refresh("list");
    if (store === feed.current) await store.refresh("list");
  }, []);
  return { resource, readBack };
}

export function useFederation(props: ReadyProps, classic = false) {
  const desktop = useDesktop();
  const { resolvedLocale, t: { federation: f } } = usePreferences();
  const m = pairMessages[resolvedLocale];
  const { status, onRefresh } = props;
  const node = status.config.node_id;
  const online = props.online && desktop.online;
  const route = desktop.route.tab === "federation" ? desktop.route : undefined;
  const [section, setSection] = useViewState<Section>("federation", ["section", node], "computers");
  const [hubId, setHubId] = useState<string | null>(null);
  const [changes, setChanges] = useState<NetworkDraft>({});
  const [leaving, setLeaving] = useState<Section | null>(null);
  const activeTab = useRef<HTMLElement | null>(null);
  const [cloudBusy, setCloudBusy] = useState(false);
  const [writing, setWriting] = useState(false);
  const [refreshing, setRefreshing] = useState(false);
  const lock = useRef(false);
  const mounted = useRef(false);
  const busy = writing || cloudBusy;
  const blocked = busy || !online;
  const dirty = Object.keys(changes).length > 0;

  const readPairs = useCallback(async () => checkPairs(await api.listPairRequests(), m.invalid), [m]);
  const readInvites = useCallback(async () => checkInvites(await api.listFederationInvites(), m.invalid), [m]);
  const pairs = useFeed(readPairs, online, status);
  const invites = useFeed(readInvites, online, status);
  const [clock, setClock] = useState(Date.now);
  const queue = useMemo(() => selectPairQueue(
    pairs.resource.data ?? { incoming: [], outgoing: [] }, status, Math.max(clock, Date.now())
  ), [pairs.resource.data, status, clock]);

  useLayoutEffect(() => {
    mounted.current = true;
    return () => { mounted.current = false; };
  }, []);

  useEffect(() => {
    const deadlines = queue.filter(row => row.status === "pending").map(row => row.expiresAt);
    const now = Date.now();
    for (const invite of invites.resource.data ?? []) if (invite.expires_at > now) deadlines.push(invite.expires_at);
    if (!deadlines.length) return;
    const timer = window.setTimeout(() => setClock(Date.now()), Math.min(2147483647, Math.max(1, Math.min(...deadlines) - now)));
    return () => window.clearTimeout(timer);
  }, [queue, invites.resource.data]);

  const checked = useRef(false);
  useEffect(() => {
    if (!online) { checked.current = false; return; }
    if (checked.current) return;
    checked.current = true;
    void onRefresh({ checkUpdate: true }).catch(() => { if (mounted.current) toast.error(m.unavailable); });
  }, [online, onRefresh, m]);

  function switchSection(next: Section) {
    if (busy || lock.current || next === section) return;
    if (dirty) setLeaving(next);
    else setSection(next);
  }

  const handledRoute = useRef<typeof route>(undefined);
  useLayoutEffect(() => {
    if (!route || route === handledRoute.current || busy || lock.current) return;
    handledRoute.current = route;
    if (!route.hubId && !route.section) return;
    const next = resolveSection(route.section, route.hubId);
    switchSection(classic && next === "workspace" ? "advanced" : next);
    if (route.hubId) setHubId(route.hubId);
  }, [route, busy, classic]);

  async function refresh() {
    if (blocked || refreshing) return;
    setRefreshing(true);
    try {
      await Promise.all([onRefresh({ checkUpdate: true }), pairs.resource.retry(), invites.resource.retry()]);
    } catch {
      if (mounted.current) toast.error(m.unavailable);
    } finally {
      if (mounted.current) setRefreshing(false);
    }
  }

  // Lock before invoking the API, including two clicks before React re-renders.
  async function run<T>(write: () => Promise<T>, success: (result: T) => void,
    readBack?: () => Promise<void>) {
    if (blocked || lock.current || !mounted.current) return;
    lock.current = true;
    setWriting(true);
    try {
      const result = await write();
      if (!mounted.current) return;
      success(result);
      await Promise.all([onRefresh(), readBack?.()]);
    } catch (err) {
      if (mounted.current) toast.error(err instanceof Error ? err.message : String(err));
    } finally {
      lock.current = false;
      if (mounted.current) setWriting(false);
    }
  }

  function finishChanges() {
    setChanges({});
    activeTab.current = null;
    if (leaving) setSection(leaving);
    setLeaving(null);
  }

  function saveNetwork() {
    if (!dirty || changes.display_name?.trim() === "") return;
    const patch = networkPatch(changes);
    return run(() => api.updateFederationConfig(patch), saved => {
      if (saved?.node_id !== node) throw new Error(m.invalid);
      finishChanges();
      toast.success(f.configSavedToast);
    });
  }

  async function copy(text: string) {
    try {
      await navigator.clipboard.writeText(text);
      toast.success(f.copiedToast);
    } catch {
      toast.error(m.copyError);
    }
  }

  return {
    f, m, locale: resolvedLocale, status, props, online, busy, blocked, refreshing, refresh, run, copy,
    section: classic && section === "workspace" ? "advanced" as const : section, activeTab,
    switchSection, hubId, setHubId, pairs, invites, queue, clock, setCloudBusy,
    dirty, changes, setChanges, saveNetwork, leaving, setLeaving, finishChanges,
    navigate: desktop.navigate,
  };
}
