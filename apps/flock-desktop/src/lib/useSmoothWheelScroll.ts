import { useEffect, type RefObject } from "react";

export interface WheelCheckInput {
  deltaMode: number;
  deltaX: number;
  deltaY: number;
  ctrlKey: boolean;
  metaKey: boolean;
  elapsedMs: number;
  reducedMotion?: boolean;
}

/**
 * Decide whether a wheel event looks like a discrete mouse-wheel tick that
 * benefits from software spring smoothing (vs. a high-frequency macOS trackpad
 * stream which should stay 100% native).
 */
export function shouldSmoothWheelEvent(input: WheelCheckInput): boolean {
  if (input.reducedMotion) return false;
  if (input.ctrlKey || input.metaKey) return false;
  if (input.deltaY === 0) return false;
  if (Math.abs(input.deltaX) > Math.abs(input.deltaY)) return false;

  // Line (1) or page (2) scroll modes are always discrete wheel/step devices.
  if (input.deltaMode === 1 || input.deltaMode === 2) return true;

  // Pixel mode (0): fractional deltaY means continuous trackpad/precision wheel.
  if (!Number.isInteger(input.deltaY)) return false;

  // High-frequency small integer deltas (< 48px, < 32ms apart) indicate trackpad stream.
  if (Math.abs(input.deltaY) < 48 && input.elapsedMs < 32) return false;

  return true;
}

function isReducedMotionActive(): boolean {
  if (typeof window === "undefined" || typeof document === "undefined") return false;
  if (document.documentElement.dataset.motion === "reduce") return true;
  return Boolean(window.matchMedia?.("(prefers-reduced-motion: reduce)").matches);
}

function hasScrollableDescendant(
  target: EventTarget | null,
  container: HTMLElement,
  deltaY: number,
): boolean {
  let node = target instanceof HTMLElement ? target : null;
  while (node && node !== container) {
    const style = window.getComputedStyle(node);
    const overflowY = style.overflowY;
    const isScrollable = overflowY === "auto" || overflowY === "scroll" || overflowY === "overlay";
    if (isScrollable && node.scrollHeight > node.clientHeight + 1) {
      if (deltaY < 0 && node.scrollTop > 0) return true;
      if (deltaY > 0 && node.scrollTop < node.scrollHeight - node.clientHeight - 1) return true;
    }
    node = node.parentElement;
  }
  return false;
}

/**
 * Adds damped exponential smoothing for discrete mouse-wheel ticks inside
 * WKWebView/Tauri without interfering with native macOS trackpad momentum
 * or programmatic scroll jumps.
 */
export function useSmoothWheelScroll(
  ref: RefObject<HTMLElement | null>,
  enabled = true,
): void {
  useEffect(() => {
    const el = ref.current;
    if (!enabled || !el || typeof window === "undefined") return;

    let rafId = 0;
    let targetTop = el.scrollTop;
    let lastAnimatedTop = el.scrollTop;
    let lastFrameTime = 0;
    let lastWheelTime = 0;
    let animating = false;

    const cancel = () => {
      if (rafId) {
        window.cancelAnimationFrame(rafId);
        rafId = 0;
      }
      animating = false;
      targetTop = el.scrollTop;
      lastAnimatedTop = el.scrollTop;
    };

    const tick = (now: number) => {
      rafId = 0;
      if (!animating) return;

      // Abort immediately if external code jumped scrollTop.
      if (Math.abs(el.scrollTop - lastAnimatedTop) > 2) {
        cancel();
        return;
      }

      const maxScroll = Math.max(0, el.scrollHeight - el.clientHeight);
      if (targetTop > maxScroll) targetTop = maxScroll;
      if (targetTop < 0) targetTop = 0;

      const dt = Math.min(0.05, Math.max(0.004, (now - lastFrameTime) / 1000));
      lastFrameTime = now;

      const current = el.scrollTop;
      const diff = targetTop - current;
      if (Math.abs(diff) < 0.5) {
        el.scrollTop = targetTop;
        lastAnimatedTop = el.scrollTop;
        animating = false;
        return;
      }

      const alpha = 1 - Math.exp(-14 * dt);
      const next = current + diff * alpha;
      el.scrollTop = next;
      lastAnimatedTop = el.scrollTop;
      rafId = window.requestAnimationFrame(tick);
    };

    const onWheel = (event: WheelEvent) => {
      const now = performance.now();
      const elapsedMs = lastWheelTime > 0 ? now - lastWheelTime : 1000;
      lastWheelTime = now;

      if (
        !shouldSmoothWheelEvent({
          deltaMode: event.deltaMode,
          deltaX: event.deltaX,
          deltaY: event.deltaY,
          ctrlKey: event.ctrlKey,
          metaKey: event.metaKey,
          elapsedMs,
          reducedMotion: isReducedMotionActive(),
        })
      ) {
        if (animating) cancel();
        return;
      }

      if (hasScrollableDescendant(event.target, el, event.deltaY)) {
        if (animating) cancel();
        return;
      }

      const maxScroll = Math.max(0, el.scrollHeight - el.clientHeight);
      if (maxScroll <= 0) return;

      const pixelDelta =
        event.deltaMode === 1
          ? event.deltaY * 36
          : event.deltaMode === 2
            ? event.deltaY * el.clientHeight * 0.85
            : event.deltaY;

      // Let native overscroll handle boundary attempts when already resting at an edge.
      const base = animating ? targetTop : el.scrollTop;
      if ((pixelDelta < 0 && base <= 0) || (pixelDelta > 0 && base >= maxScroll)) {
        return;
      }

      event.preventDefault();
      targetTop = Math.max(0, Math.min(maxScroll, base + pixelDelta));

      if (!animating) {
        animating = true;
        lastAnimatedTop = el.scrollTop;
        lastFrameTime = now;
        rafId = window.requestAnimationFrame(tick);
      }
    };

    const onKeyDown = (event: KeyboardEvent) => {
      if (
        event.key === "ArrowUp" ||
        event.key === "ArrowDown" ||
        event.key === "PageUp" ||
        event.key === "PageDown" ||
        event.key === "Home" ||
        event.key === "End" ||
        event.key === " "
      ) {
        cancel();
      }
    };

    el.addEventListener("wheel", onWheel, { passive: false });
    el.addEventListener("pointerdown", cancel, { passive: true });
    el.addEventListener("touchstart", cancel, { passive: true });
    el.addEventListener("keydown", onKeyDown, { passive: true });

    return () => {
      cancel();
      el.removeEventListener("wheel", onWheel);
      el.removeEventListener("pointerdown", cancel);
      el.removeEventListener("touchstart", cancel);
      el.removeEventListener("keydown", onKeyDown);
    };
  }, [ref, enabled]);
}
