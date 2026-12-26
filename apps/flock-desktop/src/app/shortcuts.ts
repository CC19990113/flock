import { useCallback, useEffect, useState, useSyncExternalStore } from "react";

const SIDEBAR_COLLAPSED_KEY = "flock.desktop.sidebarCollapsed.v1";
const railQuery = "(max-width: 1040px)";
const matchesRail = () => Boolean(window.matchMedia?.(railQuery).matches);
function observeRail(listener: () => void) {
  const query = window.matchMedia?.(railQuery);
  query?.addEventListener?.("change", listener);
  return () => query?.removeEventListener?.("change", listener);
}

export function isSidebarShortcut(event: KeyboardEvent, modalOpen: boolean): boolean {
  if (modalOpen || event.defaultPrevented || event.repeat || event.isComposing ||
      event.altKey || event.shiftKey || !(event.ctrlKey || event.metaKey) ||
      event.key.toLowerCase() !== "b") return false;
  const target = event.target as HTMLElement | null;
  return !target?.isContentEditable && !target?.closest?.(
    'input, textarea, select, [contenteditable="true"], [role="textbox"], [role="combobox"], ' +
    '[role="dialog"], [role="alertdialog"], [role="menu"], [role="listbox"]'
  );
}

export function useSidebar(workspace: boolean) {
  const narrow = useSyncExternalStore(observeRail, matchesRail, () => false);
  const [manual, setManual] = useState(() => {
    try { return window.localStorage.getItem(SIDEBAR_COLLAPSED_KEY) === "1"; }
    catch { return false; }
  });
  const [expanded, setExpanded] = useState(false);
  const auto = workspace && narrow;
  useEffect(() => {
    if (!auto) setExpanded(false);
  }, [auto]);
  const toggle = useCallback(() => {
    if (auto) {
      setExpanded((previous) => !previous);
      return;
    }
    setManual(!manual);
    try { window.localStorage.setItem(SIDEBAR_COLLAPSED_KEY, manual ? "0" : "1"); }
    catch { /* This window can still use the new layout. */ }
  }, [auto, manual]);
  useEffect(() => {
    function onKey(event: KeyboardEvent) {
      const modalOpen = Boolean(document.querySelector(
        'dialog[open], [role="dialog"]:not([data-state="closed"]), [role="alertdialog"], ' +
        '[aria-modal="true"], [role="menu"][data-state="open"], [role="listbox"][data-state="open"]'
      ));
      if (!isSidebarShortcut(event, modalOpen)) return;
      event.preventDefault();
      toggle();
    }
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [toggle]);
  return { collapsed: auto ? !expanded : manual, toggle };
}
