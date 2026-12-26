import { useLayoutEffect, useRef } from "react";

type Notify = (height: number, previousHeight: number) => void;

// Only report changes to a mounted row. Initial placement and scroll policy belong
// to the timeline. Ignore a queued notification from an observer after unmount.
export function observeHeight(element: HTMLElement, notify: Notify) {
  let previous = element.getBoundingClientRect().height;
  let active = true;
  const observer = new ResizeObserver(([entry]) => {
    if (!active) return;
    // A large history produces many initial notifications. Prefer the measured
    // border box over a second synchronous layout read for each row.
    const height = entry.borderBoxSize?.[0]?.blockSize ?? element.getBoundingClientRect().height;
    if (height === previous) return;
    const before = previous;
    previous = height;
    notify(height, before);
  });
  observer.observe(element, { box: "border-box" });
  return () => {
    active = false;
    observer.disconnect();
  };
}

export function useRecordHeight(notify?: Notify) {
  const root = useRef<HTMLDivElement>(null);
  const latest = useRef(notify);
  const fallback = useRef<number>(undefined);
  const enabled = Boolean(notify);

  useLayoutEffect(() => {
    latest.current = notify;
    if (!notify) {
      fallback.current = undefined;
    } else if (typeof ResizeObserver === "undefined" && root.current) {
      const height = root.current.getBoundingClientRect().height;
      const previous = fallback.current;
      fallback.current = height;
      if (previous !== undefined && previous !== height) notify(height, previous);
    }
  });

  useLayoutEffect(() => {
    if (!enabled || !root.current || typeof ResizeObserver === "undefined") return;
    return observeHeight(root.current, (height, before) => latest.current?.(height, before));
  }, [enabled]);

  return root;
}
