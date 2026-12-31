import { useLayoutEffect, useMemo, useRef, useState } from "react";
import { Inbox as InboxIcon } from "lucide-react";
import { Popover } from "radix-ui";
import { toast } from "sonner";
import { api } from "../../api";
import type { Navigate } from "../../contracts/desktop";
import { getScopeId } from "../../runtime/scope";
import type { Room } from "../../types";
import { createInboxWriter, type InboxModel } from "./actions";
import { InboxPanel } from "./InboxPanel";
import type { SubmitDecision } from "./InboxReview";
import { inboxMessages, type InboxLocale } from "./messages";
import { selectInbox } from "./model";

interface DesktopInbox extends InboxModel {
  rooms: readonly Room[];
  desktop: { scopeId: number };
  deliveryLock: object;
  navigate: Navigate;
  refreshAll: () => Promise<void>;
}

// The controller's lock outlives the popover and is replaced on scope changes.
const writers = new WeakMap<object, ReturnType<typeof createInboxWriter>>();

export function Inbox({ model, locale }: { model: DesktopInbox; locale: InboxLocale }) {
  const [open, setOpen] = useState(false);
  const { approvals, approvalAlerts, deliveries, goals, sessions } = model;
  const items = useMemo(() => selectInbox({ approvals, approvalAlerts, deliveries, goals, sessions }),
    [approvals, approvalAlerts, deliveries, goals, sessions]);
  const t = inboxMessages[locale];
  const latest = useRef<DesktopInbox | undefined>(undefined);
  useLayoutEffect(() => {
    latest.current = model;
    return () => { latest.current = undefined; };
  }, [model]);

  const submit: SubmitDecision = async (decision, input) => {
    const current = () => getScopeId() === model.desktop.scopeId ? latest.current : undefined;
    const writer = writers.get(model.deliveryLock) ?? createInboxWriter();
    writers.set(model.deliveryLock, writer);
    const result = await writer.submit(decision, input, current, api);
    if (getScopeId() === model.desktop.scopeId && (result === "unconfirmed" || result === "failed")) {
      toast.error(t[result]);
    }
    return result;
  };

  return (
    <Popover.Root open={open} onOpenChange={setOpen}>
      <Popover.Trigger asChild>
        <button type="button" title={t.title} aria-label={`${t.title} · ${items.length}`}
          className="inline-flex h-7 cursor-pointer items-center gap-1 rounded-full border border-border bg-card px-2 text-[11px] font-medium text-foreground hover:bg-accent focus-visible:ring-2 focus-visible:ring-ring">
          <InboxIcon className="size-3.5" aria-hidden />
          {items.length > 0 && <span className="tabular-nums">{items.length}</span>}
        </button>
      </Popover.Trigger>
      <Popover.Portal>
        <Popover.Content align="end" sideOffset={8} collisionPadding={12} aria-label={t.title}
          className="z-[1100] flex max-h-[min(32rem,var(--radix-popover-content-available-height))] w-[380px] max-w-[calc(100vw-24px)] flex-col overflow-hidden rounded-xl border border-border bg-popover text-popover-foreground shadow-xl">
          <InboxPanel model={model} items={items} locale={locale} onSubmit={submit}
            onRefresh={() => void model.refreshAll().catch(() => toast.error(t.stale))}
            onOpen={target => {
              model.navigate(target);
              setOpen(false);
            }} />
        </Popover.Content>
      </Popover.Portal>
    </Popover.Root>
  );
}
