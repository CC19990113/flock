import React from "react";
import { X } from "lucide-react";
import { Dialog } from "radix-ui";

interface ModalDialogProps {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  title: React.ReactNode;
  ariaLabel?: string;
  closeLabel?: string;
  disableClose?: boolean;
  panelClassName?: string;
  bodyStyle?: React.CSSProperties;
  footer?: React.ReactNode;
  footerStyle?: React.CSSProperties;
  children: React.ReactNode;
}

export const ModalDialog: React.FC<ModalDialogProps> = ({
  open,
  onOpenChange,
  title,
  ariaLabel,
  closeLabel = "Close",
  disableClose = false,
  panelClassName,
  bodyStyle,
  footer,
  footerStyle,
  children,
}) => {
  return (
    <Dialog.Root
      open={open}
      onOpenChange={(next) => {
        if (!next && disableClose) return;
        onOpenChange(next);
      }}
    >
      <Dialog.Portal>
        <Dialog.Overlay className="modal-backdrop">
          <Dialog.Content
            className={`modal-panel ${panelClassName ?? ""}`}
            aria-describedby={undefined}
            aria-label={ariaLabel}
            onEscapeKeyDown={(e) => {
              if (disableClose) e.preventDefault();
            }}
            onPointerDownOutside={(e) => {
              if (disableClose) e.preventDefault();
            }}
          >
            <div className="modal-header">
              <Dialog.Title asChild>
                <div className="modal-title-wrap">{title}</div>
              </Dialog.Title>
              {!disableClose && (
                <Dialog.Close asChild>
                  <button
                    type="button"
                    className="btn btn-sm"
                    aria-label={closeLabel}
                  >
                    <X size={14} />
                  </button>
                </Dialog.Close>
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
          </Dialog.Content>
        </Dialog.Overlay>
      </Dialog.Portal>
    </Dialog.Root>
  );
};
