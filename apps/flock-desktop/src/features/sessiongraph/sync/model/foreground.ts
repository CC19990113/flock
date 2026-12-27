import { useSyncExternalStore } from "react";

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

export function useForeground() {
  return useSyncExternalStore(subscribeForeground, inForeground, () => false);
}
