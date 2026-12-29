import React from "react";
import { X } from "lucide-react";
import { Dialog as RadixDialog } from "radix-ui";
import { cn } from "@/lib/utils";
import { IconButton } from "./Controls";
import { guardButtonActivation } from "./keyboard";
import { useDialogFocus } from "./focus";
import { useUiMessages } from "./messages";
import type { DialogProps, DrawerProps } from "./index";

/* Authentic shadcn/ui Dialog primitives (exported as DialogRoot to preserve legacy Dialog) */
function DialogRoot({
  ...props
}: React.ComponentProps<typeof RadixDialog.Root>) {
  return <RadixDialog.Root data-slot="dialog" {...props} />;
}

function DialogTrigger({
  ...props
}: React.ComponentProps<typeof RadixDialog.Trigger>) {
  return <RadixDialog.Trigger data-slot="dialog-trigger" {...props} />;
}

function DialogPortal({
  ...props
}: React.ComponentProps<typeof RadixDialog.Portal>) {
  return <RadixDialog.Portal data-slot="dialog-portal" {...props} />;
}

function DialogClose({
  ...props
}: React.ComponentProps<typeof RadixDialog.Close>) {
  return <RadixDialog.Close data-slot="dialog-close" {...props} />;
}

function DialogOverlay({
  className,
  ...props
}: React.ComponentProps<typeof RadixDialog.Overlay>) {
  return (
    <RadixDialog.Overlay
      data-slot="dialog-overlay"
      className={cn(
        "fixed inset-0 z-[var(--z-modal,1000)] bg-black/55 backdrop-blur-xs",
        className
      )}
      {...props}
    />
  );
}

function DialogContent({
  className,
  children,
  showCloseButton = true,
  ...props
}: React.ComponentProps<typeof RadixDialog.Content> & {
  showCloseButton?: boolean;
}) {
  return (
    <DialogPortal>
      <DialogOverlay />
      <RadixDialog.Content
        data-slot="dialog-content"
        className={cn(
          "fixed top-1/2 left-1/2 z-[var(--z-modal,1000)] grid w-full max-w-[calc(100%-2rem)] -translate-x-1/2 -translate-y-1/2 gap-4 rounded-xl border border-border bg-card p-6 text-card-foreground shadow-xl outline-none sm:max-w-lg",
          className
        )}
        {...props}
      >
        {children}
        {showCloseButton && (
          <RadixDialog.Close
            data-slot="dialog-close"
            className="absolute top-4 right-4 inline-flex size-7 items-center justify-center rounded-md text-muted-foreground opacity-75 transition-opacity hover:bg-accent hover:text-foreground hover:opacity-100 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring cursor-pointer"
          >
            <X className="size-4" />
            <span className="sr-only">Close</span>
          </RadixDialog.Close>
        )}
      </RadixDialog.Content>
    </DialogPortal>
  );
}

function DialogHeader({ className, ...props }: React.ComponentProps<"div">) {
  return (
    <div
      data-slot="dialog-header"
      className={cn("flex flex-col gap-1.5 text-left", className)}
      {...props}
    />
  );
}

function DialogFooter({ className, ...props }: React.ComponentProps<"div">) {
  return (
    <div
      data-slot="dialog-footer"
      className={cn("flex flex-col-reverse gap-2 sm:flex-row sm:justify-end", className)}
      {...props}
    />
  );
}

function DialogTitle({
  className,
  ...props
}: React.ComponentProps<typeof RadixDialog.Title>) {
  return (
    <RadixDialog.Title
      data-slot="dialog-title"
      className={cn("text-base font-semibold leading-none tracking-tight", className)}
      {...props}
    />
  );
}

function DialogDescription({
  className,
  ...props
}: React.ComponentProps<typeof RadixDialog.Description>) {
  return (
    <RadixDialog.Description
      data-slot="dialog-description"
      className={cn("text-sm text-muted-foreground", className)}
      {...props}
    />
  );
}

/* Legacy compatibility wrappers kept during Wave 0–1 migration */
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

export {
  DialogRoot,
  DialogTrigger,
  DialogPortal,
  DialogClose,
  DialogOverlay,
  DialogContent,
  DialogHeader,
  DialogFooter,
  DialogTitle,
  DialogDescription,
};
