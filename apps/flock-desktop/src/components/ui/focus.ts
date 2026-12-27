import { useRef, type RefObject } from "react";
import { composing } from "./keyboard";

const modalSelector = 'dialog[open], [role="dialog"][aria-modal="true"], [role="alertdialog"][aria-modal="true"]';

function restoreFocus(target: HTMLElement | null, opener: HTMLElement | null) {
  const doc = target?.ownerDocument ?? opener?.ownerDocument;
  if (!doc) return;
  // Radix defers restoration. A newly opened modal may already own focus.
  const active = doc.activeElement;
  const scope = active?.closest(modalSelector);
  if (scope && !scope.contains(target) && !scope.contains(opener)) return;
  function focus(element: HTMLElement | null) {
    if (!element?.isConnected || element === doc?.body || element.closest("[hidden], [inert], [aria-hidden=true]")) return false;
    element.focus({ preventScroll: true });
    return element === doc?.activeElement;
  }
  if (focus(target) || focus(opener) || (active && active !== doc.body)) return;
  const root = doc.querySelector(modalSelector) ?? doc;
  if (focus(root.querySelector<HTMLElement>("[data-dialog-fallback]"))) return;
  for (const candidate of root.querySelectorAll<HTMLElement>(
    "button:enabled, input:enabled, a[href], [tabindex='0']"
  )) {
    if (focus(candidate)) break;
  }
}

// Dialog, AlertDialog and Popover share Radix's DismissableLayer / FocusScope
// stack. Do not register a second document listener or a parallel focus trap.
export function useDialogFocus(busy: boolean, returnFocusRef?: RefObject<HTMLElement | null>) {
  const opener = useRef<HTMLElement | null>(null);

  return {
    onOpenAutoFocus() {
      const active = document.activeElement;
      opener.current = active instanceof HTMLElement ? active : null;
    },
    onEscapeKeyDown(event: KeyboardEvent) {
      if (event.defaultPrevented) return;
      event.stopPropagation();
      if (busy || event.repeat || composing(event)) event.preventDefault();
    },
    onCloseAutoFocus(event: Event) {
      event.preventDefault();
      restoreFocus(returnFocusRef?.current ?? opener.current, opener.current);
    },
  };
}
