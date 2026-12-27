import React, { useRef, useState } from "react";
import { AlertDialog } from "radix-ui";
import { Button } from "./Controls";
import { useDialogFocus } from "./focus";
import { useUiMessages } from "./messages";

interface ConfirmDialogProps {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  title: React.ReactNode;
  description: React.ReactNode;
  confirmLabel: string;
  cancelLabel: string;
  destructive?: boolean;
  busy?: boolean;
  returnFocusRef?: React.RefObject<HTMLElement | null>;
  onConfirm: () => void | Promise<void>;
}

export function ConfirmDialog(props: ConfirmDialogProps) {
  return props.open ? <OpenConfirmation {...props} /> : null;
}

function OpenConfirmation({
  onOpenChange,
  title,
  description,
  confirmLabel,
  cancelLabel,
  destructive = false,
  busy = false,
  returnFocusRef,
  onConfirm,
}: ConfirmDialogProps) {
  const t = useUiMessages();
  const submitting = useRef(false);
  const [pending, setPending] = useState(false);
  const [error, setError] = useState("");
  const locked = busy || pending;
  const focus = useDialogFocus(locked, returnFocusRef);

  async function confirm() {
    if (busy || submitting.current) return;
    submitting.current = true;
    setPending(true);
    setError("");
    try {
      await onConfirm();
    } catch (reason) {
      setError(reason instanceof Error && reason.message ? reason.message : t.actionFailed);
    } finally {
      submitting.current = false;
      setPending(false);
    }
  }

  return (
    <AlertDialog.Root
      open
      onOpenChange={(next) => {
        if (!next && (locked || submitting.current)) return;
        onOpenChange(next);
      }}
    >
      <AlertDialog.Portal>
        <AlertDialog.Overlay className="modal-backdrop ui-overlay">
          <AlertDialog.Content
            {...focus}
            aria-busy={locked || undefined}
            aria-modal="true"
            className="modal-panel ui-alert-panel"
          >
            <div className="modal-header">
              <AlertDialog.Title asChild>
                <div className="modal-title-wrap">{title}</div>
              </AlertDialog.Title>
            </div>
            <div className="modal-body">
              <AlertDialog.Description asChild>
                <div className="ui-confirm-description">{description}</div>
              </AlertDialog.Description>
              {error && <div role="alert" className="ui-error">{error}</div>}
            </div>
            <div className="modal-footer">
              <AlertDialog.Cancel asChild>
                <Button disabled={locked}>
                  {cancelLabel}
                </Button>
              </AlertDialog.Cancel>
              <AlertDialog.Action asChild>
                <Button
                  variant={destructive ? "danger" : "primary"}
                  busy={locked}
                  onClick={(e) => {
                    e.preventDefault();
                    void confirm();
                  }}
                >
                  {confirmLabel}
                </Button>
              </AlertDialog.Action>
            </div>
          </AlertDialog.Content>
        </AlertDialog.Overlay>
      </AlertDialog.Portal>
    </AlertDialog.Root>
  );
}
