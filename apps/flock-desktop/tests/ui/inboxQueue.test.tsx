import { renderToStaticMarkup } from "react-dom/server";
import { expect, it, vi } from "vitest";
import type { ComponentProps, ReactNode } from "react";
import { Queue } from "../../src/app/Queue";
import { approval, empty, goal, task } from "./inboxFixtures";

vi.mock("../../src/api", () => ({ api: {} }));
vi.mock("../../src/i18n", () => ({ fmt: (_text: string, values: { count: number }) => "Queued " + values.count }));
vi.mock("../../src/PreferencesContext", () => ({
  usePreferences: () => ({
    resolvedLocale: "en",
    t: {
      app: {
        queueTooltip: "Queue", queuedCount: "Queued", queuePopoverTitle: "Delivery queue",
        queueRefresh: "Refresh queue", queueOpenRoom: "Locate delivery", queueCancel: "Cancel", queueRetry: "Retry",
      },
      rooms: { deliveryStatus: { queued: "Queued", failed: "Failed" } },
    },
  }),
}));
vi.mock("radix-ui", () => {
  const pass = ({ children }: { children: ReactNode }) => children;
  return { Popover: { Root: pass, Trigger: pass, Portal: pass, Content: pass } };
});

const clicks = vi.hoisted(() => new Map<string, () => void>());
vi.mock("../../src/components/ui/button", () => ({
  Button: ({ children, onClick, disabled }: ComponentProps<"button">) => {
    const label = (Array.isArray(children) ? children : [children]).find(child => typeof child === "string");
    if (label && onClick && !disabled) clicks.set(label, () => onClick({} as never));
    return <button disabled={disabled}>{children}</button>;
  },
}));

it("mounts the inbox beside delivery controls and routes both back to the right source", () => {
  const delivery = { room_id: "room", message_id: "message", from_peer: "a", target_peer: "b" };
  const navigate = vi.fn();
  const refreshAll = vi.fn(async () => {});
  const run = vi.fn(async () => {});
  const handleCancelDelivery = vi.fn();
  const handleRetryDelivery = vi.fn();
  const model = {
    ...empty, navigate, refreshAll, online: true, sleeping: false, rooms: [], failedReads: [], desktop: { scopeId: 0 },
    approvals: [approval], goals: [goal([{ ...task("needs_input"), dispatch_message_id: "dispatch" }])],
    pendingDeliveriesCount: 1, handleCancelDelivery, handleRetryDelivery,
    queueAttentionDeliveries: [
      { ...delivery, id: "waiting", status: "queued" }, { ...delivery, id: "failed", status: "failed" },
    ],
    deliveryLock: { run, subscribe: vi.fn(), getSnapshot: () => new Set() },
  } as unknown as ComponentProps<typeof Queue>["model"];
  const html = renderToStaticMarkup(<Queue model={model} />);
  expect(html).toContain("Queued 1");
  expect(html).toContain("Inbox · 2");
  clicks.get("Open goal")!();
  clicks.get("Open message")!();
  clicks.get("Open room")!();
  clicks.get("Locate delivery")!();
  expect(navigate.mock.calls).toEqual([
    [{ tab: "goals", goalId: "goal", taskId: "needs_input" }],
    [{ tab: "rooms", roomId: "room", messageId: "dispatch" }],
    [{ tab: "rooms", roomId: "room" }],
    [{ tab: "rooms", roomId: "room", messageId: "message" }],
  ]);
  clicks.get("Refresh queue")!();
  expect(refreshAll).toHaveBeenCalledTimes(1);
  clicks.get("Cancel")!();
  clicks.get("Retry")!();
  expect(run.mock.calls).toEqual([["waiting", handleCancelDelivery], ["failed", handleRetryDelivery]]);
  expect(handleCancelDelivery).not.toHaveBeenCalled();
  expect(handleRetryDelivery).not.toHaveBeenCalled();
});
