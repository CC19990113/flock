import React from "react";
import { X } from "lucide-react";
import { Dialog as RadixDialog } from "radix-ui";
import { IconButton } from "./Controls";
import { guardButtonActivation } from "./keyboard";
import { useDialogFocus } from "./focus";
import { useUiMessages } from "./messages";
import type { DialogProps, DrawerProps } from "./index";

interface ModalDialogProps extends DialogProps {
  ariaLabel?: string;
  closeLabel?: string;
  disableClose?: boolean;
  panelClassName?: string;
  bodyStyle?: React.CSSProperties;
  footerStyle?: React.CSSProperties;
}

function Panel({
  drawer,
  open,
  onOpenChange,
  title,
  ariaLabel,
  closeLabel,
  busy = false,
  returnFocusRef,
  disableClose = false,
  panelClassName,
  bodyStyle,
  footer,
  footerStyle,
  children,
}: ModalDialogProps & { drawer?: boolean }) {
  const t = useUiMessages();
  const locked = busy || disableClose;
  const focus = useDialogFocus(locked, returnFocusRef);
  return (
    <RadixDialog.Root
      open={open}
      onOpenChange={(next) => {
        if (!next && locked) return;
        onOpenChange(next);
      }}
    >
      <RadixDialog.Portal>
        <RadixDialog.Overlay className="modal-backdrop ui-overlay" data-drawer={drawer || undefined}>
          <RadixDialog.Content
            {...focus}
            className={`modal-panel ${panelClassName ?? ""}`}
            aria-describedby={undefined}
            aria-label={ariaLabel}
            aria-busy={busy || undefined}
            aria-modal="true"
            onKeyDownCapture={guardButtonActivation}
            onPointerDownOutside={(e) => {
              if (locked) e.preventDefault();
            }}
          >
            <div className="modal-header">
              <RadixDialog.Title asChild>
                <div className="modal-title-wrap">{title}</div>
              </RadixDialog.Title>
              {!disableClose && (
                <RadixDialog.Close asChild>
                  <IconButton variant="ghost" disabled={busy} aria-label={closeLabel ?? t.close}>
                    <X size={16} aria-hidden="true" />
                  </IconButton>
                </RadixDialog.Close>
              )}
            </div>
            <div className="modal-body" style={bodyStyle}>
              {children}
            </div>
            {footer !== undefined && footer !== null && (
              <div className="modal-footer" style={footerStyle}>
                {footer}
              </div>
            )}
          </RadixDialog.Content>
        </RadixDialog.Overlay>
      </RadixDialog.Portal>
    </RadixDialog.Root>
  );
}

export function ModalDialog(props: ModalDialogProps) {
  return <Panel {...props} />;
}

export function Dialog(props: DialogProps) {
  return <Panel {...props} />;
}

export function Drawer(props: DrawerProps) {
  return <Panel {...props} drawer />;
}
