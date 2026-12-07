import React from "react";
import { AlertDialog } from "radix-ui";

interface ConfirmDialogProps {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  title: React.ReactNode;
  description: React.ReactNode;
  confirmLabel: string;
  cancelLabel: string;
  destructive?: boolean;
  busy?: boolean;
  onConfirm: () => void | Promise<void>;
}

export const ConfirmDialog: React.FC<ConfirmDialogProps> = ({
  open,
  onOpenChange,
  title,
  description,
  confirmLabel,
  cancelLabel,
  destructive = false,
  busy = false,
  onConfirm,
}) => {
  return (
    <AlertDialog.Root
      open={open}
      onOpenChange={(next) => {
        if (!next && busy) return;
        onOpenChange(next);
      }}
    >
      <AlertDialog.Portal>
        <AlertDialog.Overlay className="modal-backdrop">
          <AlertDialog.Content className="modal-panel ui-alert-panel">
            <div className="modal-header">
              <AlertDialog.Title asChild>
                <div className="modal-title-wrap">{title}</div>
              </AlertDialog.Title>
            </div>
            <div className="modal-body">
              <AlertDialog.Description
                style={{
                  margin: 0,
                  fontSize: "var(--text-base)",
                  color: "var(--text-secondary)",
                  lineHeight: 1.55,
                }}
              >
                {description}
              </AlertDialog.Description>
            </div>
            <div className="modal-footer">
              <AlertDialog.Cancel asChild>
                <button type="button" className="btn" disabled={busy}>
                  {cancelLabel}
                </button>
              </AlertDialog.Cancel>
              <AlertDialog.Action asChild>
                <button
                  type="button"
                  className={`btn ${destructive ? "btn-danger" : "btn-primary"}`}
                  disabled={busy}
                  onClick={(e) => {
                    e.preventDefault();
                    void onConfirm();
                  }}
                >
                  {confirmLabel}
                </button>
              </AlertDialog.Action>
            </div>
          </AlertDialog.Content>
        </AlertDialog.Overlay>
      </AlertDialog.Portal>
    </AlertDialog.Root>
  );
};
