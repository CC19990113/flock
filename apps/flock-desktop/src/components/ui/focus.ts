import { useRef, type RefObject } from "react";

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
      event.stopPropagation();
      if (busy || event.repeat) event.preventDefault();
    },
    onCloseAutoFocus(event: Event) {
      event.preventDefault();
      const target = returnFocusRef?.current ?? opener.current;
      const doc = target?.ownerDocument;
      // Radix defers restoration. A newly opened modal may already own focus.
      if (!doc || !target?.isConnected || target === doc.body) return;
      const active = doc.activeElement;
      if (active && active !== doc.body && active !== target &&
          active.closest('[role="dialog"], [role="alertdialog"]') !==
            target.closest('[role="dialog"], [role="alertdialog"]')) return;
      target.focus({ preventScroll: true });
    },
  };
}
