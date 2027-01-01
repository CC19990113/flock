import { renderToStaticMarkup } from "react-dom/server";
import { describe, expect, it, vi } from "vitest";
import { PreferencesProvider } from "../../src/PreferencesContext";
import { getMessages } from "../../src/i18n";
import { NAV_TABS } from "../../src/contracts/desktop";
import {
  buildSigningSecretPatch,
  copyTextToClipboard,
  createWebhookLoader,
  DeliveryRows,
  formatHeadersText,
  initialWebhookState,
  parseHeadersText,
  SectionStatus,
  WebhooksView,
} from "../../src/components/WebhooksView";
import type { InboundWebhookView, OutboundWebhookView, WebhookDeliveryLog } from "../../src/types";

function delivery(id: string, source: string): WebhookDeliveryLog {
  return {
    id,
    webhook_id: source,
    event: "room.message.created",
    status: "delivered",
    http_status: 200,
    attempts: 1,
    duration_ms: 12,
    created_at: 1000,
  };
}

function deferred<T>() {
  let resolve!: (value: T) => void;
  let reject!: (reason: Error) => void;
  const promise = new Promise<T>((done, fail) => {
    resolve = done;
    reject = fail;
  });
  return { promise, resolve, reject };
}

const garden = { id: "orchard", name: "Garden" } as OutboundWebhookView;
const farm = { id: "farm", name: "Farm" } as OutboundWebhookView;
const basket = { id: "basket", name: "Basket" } as InboundWebhookView;

function setup() {
  const client = {
    deleteOutboundWebhook: vi.fn(async (_id: string): Promise<void> => undefined),
    listOutboundWebhooks: vi.fn(async () => [garden, farm]),
    listInboundWebhooks: vi.fn(async () => [basket]),
    listAllWebhookDeliveries: vi.fn(async (_limit?: number) => [delivery("apple", garden.id)]),
    listOutboundDeliveries: vi.fn(async (id: string, _limit?: number) => [delivery("pear", id)]),
  };
  let state = initialWebhookState;
  const filter = { current: state.deliveryFilter };
  const loader = createWebhookLoader((change) => {
    state = change(state);
  }, client, filter);
  return {
    client,
    loader,
    get state() { return state; },
  };
}

describe("Webhook requests", () => {
  it("invalidates requests when going offline and reloads after reconnecting", async () => {
    const view = setup();
    const old = deferred<WebhookDeliveryLog[]>();
    view.client.listAllWebhookDeliveries.mockReturnValueOnce(old.promise);
    const pending = view.loader.loadAll();
    view.loader.setOnline(false);
    old.reject(new Error("offline"));
    await pending;
    await view.loader.loadAll();
    expect(view.client.listOutboundWebhooks).toHaveBeenCalledTimes(1);
    expect(view.client.listInboundWebhooks).toHaveBeenCalledTimes(1);
    expect(view.client.listAllWebhookDeliveries).toHaveBeenCalledTimes(1);
    expect(view.state.outbound.items).toEqual([]);
    expect(view.state.inbound.items).toEqual([]);
    expect(view.state.deliveries.error).toBeNull();
    view.loader.setOnline(true);
    await view.loader.loadAll();
    expect(view.state.deliveries.items[0].id).toBe("apple");
    expect(view.state.deliveries.loading).toBe(false);
  });

  it("clears the old error and ignores an earlier request for the same filter", async () => {
    const view = setup();
    view.client.listAllWebhookDeliveries.mockRejectedValueOnce(new Error("unavailable"));
    await view.loader.loadAll();
    expect(view.state.deliveries.error).toBe("unavailable");

    const old = deferred<WebhookDeliveryLog[]>();
    const recent = deferred<WebhookDeliveryLog[]>();
    view.client.listOutboundDeliveries
      .mockReturnValueOnce(old.promise)
      .mockReturnValueOnce(recent.promise);
    view.loader.selectFilter(garden.id);
    expect(view.state.deliveries.error).toBeNull();
    const first = view.loader.loadDeliveries(garden.id);
    view.loader.selectFilter(farm.id);
    await view.loader.loadDeliveries(garden.id);
    view.loader.selectFilter(garden.id);
    const last = view.loader.loadDeliveries(garden.id);
    old.reject(new Error("late"));
    await first;
    expect(view.state.deliveries).toEqual({ items: [], loading: true, error: null });
    recent.resolve([delivery("pear", garden.id)]);
    await last;
    expect(view.state.deliveries.items).toEqual([delivery("pear", garden.id)]);
  });

  it("resets a selection made after deletion started and ignores late deliveries", async () => {
    const view = setup();
    await view.loader.loadAll();
    const removal = deferred<void>();
    view.client.deleteOutboundWebhook.mockReturnValueOnce(removal.promise);
    const pending = view.loader.deleteOutbound(garden.id);
    view.loader.selectFilter(garden.id);
    const old = deferred<WebhookDeliveryLog[]>();
    view.client.listOutboundDeliveries.mockReturnValueOnce(old.promise);
    const first = view.loader.loadDeliveries(garden.id);
    view.client.listOutboundWebhooks.mockRejectedValueOnce(new Error("unavailable"));
    removal.resolve();
    await pending;
    old.resolve([delivery("pear", garden.id)]);
    await first;
    expect(view.state.deliveryFilter).toBe("all");
    expect(view.state.deliveries.items).toEqual([]);
  });

  it("only resets a missing selection on the latest successful outbound list", async () => {
    const view = setup();
    await view.loader.loadAll();
    view.loader.selectFilter(garden.id);
    await view.loader.loadDeliveries(garden.id);
    const old = deferred<OutboundWebhookView[]>();
    view.client.listOutboundWebhooks.mockReturnValueOnce(old.promise);
    const outdated = view.loader.loadLists();
    view.client.listOutboundWebhooks.mockRejectedValueOnce(new Error("unavailable"));
    await view.loader.loadLists();
    old.resolve([farm]);
    await outdated;
    expect(view.state.deliveryFilter).toBe(garden.id);
    expect(view.state.outbound.error).toBe("unavailable");
    expect(view.state.deliveries.items).toEqual([delivery("pear", garden.id)]);

    const late = deferred<WebhookDeliveryLog[]>();
    view.client.listOutboundDeliveries.mockReturnValueOnce(late.promise);
    view.client.listOutboundWebhooks.mockResolvedValueOnce([farm]);
    const pending = view.loader.loadAll();
    await Promise.resolve();
    expect(view.state.deliveryFilter).toBe("all");
    expect(view.state.deliveries.items).toEqual([]);
    await view.loader.loadDeliveries(view.state.deliveryFilter);
    late.reject(new Error("gone"));
    await pending;
    expect(view.state.deliveries.error).toBeNull();
    expect(view.state.deliveries.items).toEqual([delivery("apple", garden.id)]);
    expect(view.client.listAllWebhookDeliveries).toHaveBeenCalledTimes(2);
  });

  it("resets the current filter after deletion even when refreshing the list fails", async () => {
    const view = setup();
    await view.loader.loadAll();
    view.loader.selectFilter(garden.id);
    await view.loader.loadDeliveries(garden.id);
    const old = deferred<WebhookDeliveryLog[]>();
    view.client.listOutboundDeliveries.mockReturnValueOnce(old.promise);
    const pending = view.loader.loadDeliveries(garden.id);
    view.client.listOutboundWebhooks.mockRejectedValueOnce(new Error("offline"));
    await view.loader.deleteOutbound(garden.id);
    expect(view.state.outbound.items).toEqual([farm]);
    expect(view.state.deliveryFilter).toBe("all");
    expect(view.state.deliveries.items).toEqual([]);
    expect(view.client.listOutboundDeliveries).toHaveBeenCalledTimes(2);
    expect(view.client.listAllWebhookDeliveries).toHaveBeenCalledTimes(1);
    await view.loader.loadDeliveries(view.state.deliveryFilter);
    old.resolve([delivery("plum", garden.id)]);
    await pending;
    expect(view.client.listAllWebhookDeliveries).toHaveBeenCalledTimes(2);
    expect(view.state.deliveries.items[0].id).toBe("apple");
  });

  it("keeps a different selection made while deletion is pending", async () => {
    const view = setup();
    await view.loader.loadAll();
    view.loader.selectFilter(garden.id);
    const removal = deferred<void>();
    view.client.deleteOutboundWebhook.mockReturnValueOnce(removal.promise);
    const pending = view.loader.deleteOutbound(garden.id);
    view.loader.selectFilter(farm.id);
    await view.loader.loadDeliveries(farm.id);
    view.client.listOutboundWebhooks.mockResolvedValueOnce([farm]);
    removal.resolve();
    await pending;
    expect(view.state.deliveryFilter).toBe(farm.id);
    expect(view.state.deliveries.items).toEqual([delivery("pear", farm.id)]);
    expect(view.client.listOutboundDeliveries).toHaveBeenCalledTimes(1);
    expect(view.client.listAllWebhookDeliveries).toHaveBeenCalledTimes(1);
  });

  it("keeps each section's previous data and distinct errors on a failed refresh", async () => {
    const view = setup();
    await view.loader.loadAll();
    const before = view.state;
    view.client.listOutboundWebhooks.mockRejectedValueOnce(new Error("north"));
    view.client.listInboundWebhooks.mockRejectedValueOnce(new Error("south"));
    view.client.listAllWebhookDeliveries.mockRejectedValueOnce(new Error("west"));
    await view.loader.loadAll();
    expect(view.state.outbound).toEqual({ ...before.outbound, error: "north" });
    expect(view.state.inbound).toEqual({ ...before.inbound, error: "south" });
    expect(view.state.deliveries).toEqual({ ...before.deliveries, error: "west" });
    await view.loader.loadAll();
    expect(view.state).toEqual(before);
  });

  it.each(["resolve", "reject"])("ignores a late %s after switching filters", async (result) => {
    const view = setup();
    await view.loader.loadAll();
    const old = deferred<WebhookDeliveryLog[]>();
    const recent = deferred<WebhookDeliveryLog[]>();
    view.client.listOutboundDeliveries
      .mockReturnValueOnce(old.promise)
      .mockReturnValueOnce(recent.promise);
    view.loader.selectFilter(garden.id);
    expect(view.state.deliveries.items).toEqual([]);
    const first = view.loader.loadDeliveries(view.state.deliveryFilter);
    view.loader.selectFilter(farm.id);
    const second = view.loader.loadDeliveries(view.state.deliveryFilter);
    expect(view.client.listOutboundDeliveries.mock.calls).toEqual([[garden.id, 50], [farm.id, 50]]);
    expect(view.client.listOutboundWebhooks).toHaveBeenCalledTimes(1);
    expect(view.client.listInboundWebhooks).toHaveBeenCalledTimes(1);
    recent.resolve([delivery("pear", farm.id)]);
    await second;
    if (result === "resolve") old.resolve([delivery("plum", garden.id)]);
    else old.reject(new Error("late"));
    await first;
    expect(view.state.deliveries).toEqual({
      items: [delivery("pear", farm.id)], error: null, loading: false,
    });
  });

  it.each(["outbound", "inbound", "deliveries"] as const)(
    "keeps successful sections visible when %s fails",
    async (failed) => {
      const view = setup();
      const queries = {
        outbound: view.client.listOutboundWebhooks,
        inbound: view.client.listInboundWebhooks,
        deliveries: view.client.listAllWebhookDeliveries,
      };
      queries[failed].mockRejectedValueOnce(new Error("unavailable"));
      await view.loader.loadAll();
      for (const key of ["outbound", "inbound", "deliveries"] as const) {
        const section = view.state[key];
        expect(section.loading).toBe(false);
        expect(section.error).toBe(key === failed ? "unavailable" : null);
        expect(section.items.length > 0).toBe(key !== failed);
      }
      const html = renderToStaticMarkup(
        <SectionStatus section={view.state[failed]} label={failed}>empty</SectionStatus>
      );
      expect(html).toContain('role="alert"');
      expect(html).toContain(failed);
      expect(html).toContain("unavailable");
      expect(html).not.toContain("empty");
    }
  );

  it("publishes both fast sections before the slow section finishes", async () => {
    const view = setup();
    const slow = deferred<InboundWebhookView[]>();
    view.client.listInboundWebhooks.mockReturnValueOnce(slow.promise);
    const pending = view.loader.loadAll();
    await Promise.resolve();
    expect(view.state.outbound.items).toEqual([garden, farm]);
    expect(view.state.deliveries.items[0].id).toBe("apple");
    expect(view.client.listAllWebhookDeliveries).toHaveBeenCalledWith(50);
    expect(view.state.inbound.loading).toBe(true);
    slow.resolve([basket]);
    await pending;
    expect(view.state.inbound.items).toEqual([basket]);
  });
});

describe("WebhooksView", () => {
  it("registers webhooks in desktop navigation and i18n bundles", () => {
    expect(NAV_TABS).toContain("webhooks");
    const en = getMessages("en");
    const zh = getMessages("zh-CN");
    expect(en.app.tabs.webhooks.nav).toBe("Webhooks");
    expect(zh.app.tabs.webhooks.nav).toBe("Webhooks");
    expect(en.webhooks.tabOutbound).toBeTruthy();
    expect(zh.webhooks.tabInbound).toBeTruthy();
    expect(en.webhooks.tokenOnceDesc).toMatch(/SHA-256/i);
  });

  it("renders outbound and inbound tabs and delivery log section", () => {
    const html = renderToStaticMarkup(
      <PreferencesProvider>
        <WebhooksView online={false} peers={[]} rooms={[]} />
      </PreferencesProvider>
    );
    expect(html).toContain('role="tablist"');
    expect(html).toMatch(/Outbound|出站推送/);
    expect(html).toMatch(/Inbound|入站触发/);
    expect(html).toMatch(/Recent Deliveries|最近投递记录/);
    expect(html).toMatch(/New Outbound|新建出站 Webhook/);
  });

  it("shows the source name or missing source ID alongside each global delivery ID", () => {
    const html = renderToStaticMarkup(
      <PreferencesProvider>
        <DeliveryRows
          outbound={[{ id: "orchard", name: "Garden" }]}
          deliveries={[delivery("apple", "orchard"), delivery("pear", "market")]}
          showSource
        />
      </PreferencesProvider>
    );
    expect(html).toMatch(/>Garden<.*>apple<.*>market<.*>pear</);
    expect(html).not.toContain(">orchard<");
    expect(html).toContain("room.message.created");
    expect(html).toContain("12ms");
  });

  it("rejects malformed custom header lines instead of dropping them", () => {
    expect(() => parseHeadersText("X-Env=ci\n\ninvalid-line\nX-Team=core=1\n")).toThrow(
      /must contain an equals sign/i
    );
  });

  it("parses and formats valid custom header key=value lines cleanly", () => {
    const parsed = parseHeadersText("X-Env=ci\nX-Team=core=1\n");
    expect(parsed).toEqual({ "X-Env": "ci", "X-Team": "core=1" });
    expect(formatHeadersText({ "X-Env": "ci", "X-Source": "flock" })).toBe(
      "X-Env=ci\nX-Source=flock"
    );
  });

  it("matches backend custom header validation rules", () => {
    expect(() => parseHeadersText(" X-Demo=alpha")).toThrow(/surrounding whitespace/i);
    expect(() => parseHeadersText("X-Demo =alpha")).toThrow(/surrounding whitespace/i);
    expect(() => parseHeadersText("X Demo=alpha")).toThrow(/invalid custom header name/i);
    expect(() => parseHeadersText("X-Demo=bad\0value")).toThrow(/control characters/i);
    expect(() => parseHeadersText("X-Demo=alpha\nx-demo=beta")).toThrow(/duplicate/i);
    expect(() => parseHeadersText("user-agent=demo")).toThrow(/reserved header/i);

    const tooManyHeaders = Array.from({ length: 33 }, (_, index) => `X-Demo-${index}=alpha`).join("\n");
    expect(() => parseHeadersText(tooManyHeaders)).toThrow(/max 32/i);
  });

  it("encodes signing material keep, replace, and clear states safely", () => {
    expect(buildSigningSecretPatch(undefined, "replace", " demo-hmac-phrase ")).toEqual({
      signing_secret: "demo-hmac-phrase",
    });
    expect(buildSigningSecretPatch(undefined, "replace", "  ")).toEqual({});
    expect(buildSigningSecretPatch("hook-1", "keep", "")).toEqual({});
    expect(buildSigningSecretPatch("hook-1", "clear", "")).toEqual({ signing_secret: "" });
    expect(buildSigningSecretPatch("hook-1", "replace", " demo-hmac-phrase ")).toEqual({
      signing_secret: "demo-hmac-phrase",
    });
    expect(() => buildSigningSecretPatch("hook-1", "replace", "  ")).toThrow(/cannot be empty/i);
  });

  it("reports clipboard success, missing API, and rejected writes", async () => {
    const writes: string[] = [];
    await expect(
      copyTextToClipboard("demo-hmac-phrase", { writeText: async (value) => writes.push(value) })
    ).resolves.toBeUndefined();
    expect(writes).toEqual(["demo-hmac-phrase"]);
    await expect(copyTextToClipboard("demo-hmac-phrase", null)).rejects.toThrow(/unavailable/i);
    await expect(
      copyTextToClipboard("demo-hmac-phrase", {
        writeText: async () => {
          throw new Error("write rejected");
        },
      })
    ).rejects.toThrow("write rejected");
  });
});
