import { existsSync } from "node:fs";
import { resolve } from "node:path";
import { test as base, expect, type BrowserContext, type Page, type WebSocketRoute } from "@playwright/test";
import type { AppPreferences } from "../../src/preferences";
import type { WsUiEvent } from "../../src/types";
import { commandPage, federation, goal, harness, message, peer, room, status } from "../../tests/ui/shared/data";

// All transports terminate inside this context. Never fall through to a live service.
const origin = "http://flock.test";
const testBuild = process.env.FLOCK_UI_TEST_BUILD;
if (testBuild !== undefined && !/^[\w-]+$/.test(testBuild)) {
  throw new Error("FLOCK_UI_TEST_BUILD must name a single folder under qa/ui/output");
}
const dist = testBuild ? resolve("qa/ui/output", testBuild, "dist") : resolve("dist");
type Reply = { status?: number; json: unknown };
type Handler = (url: URL, body: string | null) => Reply | Promise<Reply>;
type Options = {
  preferences?: Partial<AppPreferences> & { density?: "comfortable" | "compact" };
  onboarding?: boolean;
  web?: "locked" | "unlocked";
};

const reads: Record<string, unknown> = {
  "/healthz": { ok: true, version: "0.3.7-beta.1", pid: 42, paused: false },
  "/api/v1/status": status,
  "/api/v1/rooms": { rooms: [room] },
  "/api/v1/rooms/room-a/channels": { channels: [] },
  "/api/v1/rooms/room-a/messages": { messages: [message] },
  "/api/v1/deliveries": [],
  "/api/v1/goals": [goal],
  "/api/v1/peers": [peer],
  "/api/v1/peers/observer/sessions": [],
  "/api/v1/harnesses": [harness],
  "/api/v1/federation/status": federation,
  "/api/v1/federation/pair/requests": { incoming: [], outgoing: [] },
  "/api/v1/federation/invites": [],
  "/api/v1/sessiongraph/setup": {
    initialized: true, enabled_sources: [], updated_at: room.updated_at, syncing: false,
  },
  "/api/v1/sessiongraph/status": {
    operation: "status", indexed: true, indexPath: "/demo", sessions: 2,
    liveSessions: 0, entries: 7, workspaces: 1, bytes: 2048,
  },
  "/api/v1/mcp/overview": { managed: [], discovered: [] },
  "/api/v1/skills/overview": { managed: [], discovered: [] },
  "/api/v1/assets/sources": [],
  "/api/v1/workspaces/storage": {
    root_path: "/demo", blob_cache_path: "/demo/cache", blob_cache_bytes: 0,
    total_sandbox_bytes: 0, total_bytes: 0, quota_total_bytes: 4096, items: [],
  },
  "/api/v1/logs/daemon": { log_path: "/demo/daemon.log", lines: ["INFO ready"], total_lines: 1 },
};

const nativeDefaults: Record<string, unknown> = {
  database_location: {
    path: "/demo/flock.db", defaultPath: "/demo/flock.db", pendingPath: null, source: "home",
    initialized: true, fallbackReason: null, migrationError: null, unavailable: null,
  },
  get_daemon_urls: {
    httpUrl: origin, wsUrl: "ws://flock.test/ws/ui", authToken: "fixture", isAdminToken: true,
  },
  get_peer_avatars: {},
  sync_app_preferences: null,
  run_post_update_sync: { ran: false },
  check_app_update: {
    currentVersion: "0.3.7-beta.1", latestVersion: "0.3.7-beta.1",
    hasUpdate: false, canInstallInApp: false, releaseUrl: "",
  },
};

export class Desktop {
  readonly requests: string[] = [];
  readonly commands: string[] = [];
  readonly errors: string[] = [];
  readonly sockets = new Set<WebSocketRoute>();
  socketOpens = 0;
  peakSockets = 0;
  readonly http = new Map<string, Handler>();
  readonly native = new Map<string, (args: unknown) => unknown>();
  constructor(readonly page: Page) {
    this.http.set("GET /api/v1/logs/commands", url => ({ json: commandPage(url.searchParams) }));
    this.http.set("POST /api/v1/sessiongraph/query", (_, body) => {
      const { operation } = JSON.parse(body ?? "{}");
      if (operation === "timeline") {
        return { json: { operation, sessions: [], truncated: false } };
      }
      if (operation !== "workspaces") {
        throw new Error("Unmocked SessionGraph query");
      }
      return { json: {
        operation: "workspaces", total: 1, workspaces: [{
          workspace: "/demo", sessions: 2, entries: 7, firstAt: room.created_at, lastAt: room.updated_at,
        }],
      } };
    });
  }

  async intercept(context: BrowserContext) {
    context.on("weberror", event => this.errors.push(event.error().message));
    await context.routeWebSocket(/.*/, socket => {
      const url = new URL(socket.url());
      // The legacy web build hardcodes this URL. No connectToServer() is ever used.
      if (!["ws://flock.test", "ws://127.0.0.1:47200"].includes(url.origin) ||
          url.pathname !== "/ws/ui") {
        this.errors.push("Unexpected WebSocket " + url.pathname);
        return socket.close();
      }
      this.sockets.add(socket);
      this.socketOpens++;
      this.peakSockets = Math.max(this.peakSockets, this.sockets.size);
      socket.onClose(() => { this.sockets.delete(socket); });
    });
    await context.route(/.*/, async route => {
      const request = route.request();
      const url = new URL(request.url());
      const key = request.method() + " " + url.pathname;
      if (url.origin === origin) {
        if (request.method() === "GET" && /^\/(?:assets\/[\w.-]+\.(?:js|css|png|svg|woff2?)|favicon\.png)?$/.test(url.pathname)) {
          return route.fulfill({ path: resolve(dist, url.pathname.slice(1) || "index.html") });
        }
        this.requests.push(key);
        const handler = this.http.get(key);
        if (handler) return route.fulfill(await handler(url, request.postData()));
        if (request.method() === "GET" && Object.hasOwn(reads, url.pathname)) {
          return route.fulfill({ json: reads[url.pathname] });
        }
      }
      this.errors.push("Unexpected HTTP " + key);
      await route.abort("blockedbyclient");
    });
    await this.page.exposeFunction("__fixtureInvoke", (command: string, args: unknown) => {
      this.commands.push(command);
      const handler = this.native.get(command);
      if (handler) return handler(args);
      if (Object.hasOwn(nativeDefaults, command)) return nativeDefaults[command];
      this.errors.push("Unexpected IPC " + command);
      throw new Error("Unmocked IPC " + command);
    });
  }

  async open(options: Options = {}) {
    if (!existsSync(resolve(dist, "index.html"))) throw new Error(`Missing desktop build in ${dist}`);
    await this.page.addInitScript(({ preferences, web, onboarding }: Options) => {
      if (!localStorage.getItem("flock.desktop.preferences.v1")) {
        localStorage.setItem("flock.desktop.preferences.v1", JSON.stringify({
          theme: "light", locale: "en", uiStyle: "graphite", ...preferences,
        }));
      }
      if (!onboarding) localStorage.setItem("flock.desktop.onboardingCompleted.v1", "1");
      if (web) {
        if (web === "unlocked") sessionStorage.setItem("flock.web.adminToken", "fixture");
        return;
      }
      const callbacks = new Map<number, (event: unknown) => void>();
      const listeners = new Map<number, string>();
      let id = 0;
      const invoke = (window as unknown as {
        __fixtureInvoke: (name: string, args: unknown) => Promise<unknown>;
      }).__fixtureInvoke;
      Object.assign(window, {
        __TAURI_INTERNALS__: {
          transformCallback(fn: (event: unknown) => void) {
            callbacks.set(++id, fn);
            return id;
          },
          async invoke(name: string, args: { event: string; handler: number; eventId: number }) {
            if (name === "plugin:event|listen") {
              listeners.set(args.handler, args.event);
              return args.handler;
            }
            if (name === "plugin:event|unlisten") {
              listeners.delete(args.eventId);
              return;
            }
            return invoke(name, args);
          },
        },
        __TAURI_EVENT_PLUGIN_INTERNALS__: {
          unregisterListener: (_event: string, id: number) => callbacks.delete(id),
        },
        __fixtureEmit(event: string, payload: unknown) {
          for (const [id, name] of listeners) {
            if (name === event) callbacks.get(id)?.({ id, event, payload });
          }
        },
      });
    }, options);
    await this.page.goto(origin);
    if (options.web !== "locked") {
      await expect(this.page.locator("#desktop-content")).toBeVisible();
      await expect.poll(() => this.sockets.size).toBe(1);
    }
  }

  async disconnect() {
    const [socket] = this.sockets;
    if (!socket || this.sockets.size !== 1) throw new Error("Expected a single mock socket");
    await socket.close();
    // Server-initiated closure does not require a close frame from the page.
    this.sockets.delete(socket);
  }

  send(event: WsUiEvent) {
    if (!this.sockets.size) throw new Error("No mock socket connected");
    for (const socket of this.sockets) socket.send(JSON.stringify(event));
  }

  async emit(event: string, payload: unknown) {
    await this.page.evaluate(([name, data]) => {
      (window as unknown as { __fixtureEmit: (name: string, payload: unknown) => void })
        .__fixtureEmit(name, data);
    }, [event, payload] as const);
  }
}

export const test = base.extend<{ desktop: Desktop }>({
  desktop: [async ({ context, page }, use) => {
    const desktop = new Desktop(page);
    await desktop.intercept(context);
    await use(desktop);
    expect(desktop.errors, "Unhandled transport or page error").toEqual([]);
  }, { auto: true }],
});
export { expect };
