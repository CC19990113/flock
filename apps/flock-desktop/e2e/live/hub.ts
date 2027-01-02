import { spawn, type ChildProcess } from "node:child_process";
import { once } from "node:events";
import { access, mkdir, mkdtemp, readFile, rm, writeFile } from "node:fs/promises";
import { createServer } from "node:net";
import { tmpdir } from "node:os";
import { delimiter, join, resolve } from "node:path";
import { setTimeout as delay } from "node:timers/promises";
import { fileURLToPath } from "node:url";
import { expect, test as base, type Page } from "@playwright/test";
import type { SessionGraphQueryRequest } from "../../src/types";
import { seedTranscript } from "./transcript";

export const graph = "/api/v1/sessiongraph";
const dist = fileURLToPath(new URL("../../dist/", import.meta.url));

interface Hub {
  home: string;
  request<T>(path: string, body?: object, ifMatch?: string): Promise<T>;
}

async function loopbackAddress() {
  const socket = createServer();
  socket.listen(0, "127.0.0.1");
  await once(socket, "listening");
  const address = socket.address();
  await new Promise<void>((done, reject) => socket.close(err => err ? reject(err) : done()));
  if (!address || typeof address === "string" || address.port === 47200) {
    throw new Error("Expected a non-default ephemeral loopback port");
  }
  return "127.0.0.1:" + address.port;
}

function environment(profile: string, home: string, address: string): NodeJS.ProcessEnv {
  // Do not inherit user harness locations, auth overrides, proxies or peer state.
  const { SystemRoot, WINDIR, ComSpec, PATHEXT } = process.env;
  return {
    SystemRoot, WINDIR, ComSpec, PATHEXT,
    PATH: process.platform === "win32" ? join(SystemRoot!, "System32") : "/usr/bin:/bin",
    HOME: profile, USERPROFILE: profile, APPDATA: profile, LOCALAPPDATA: profile,
    TEMP: profile, TMP: profile, TMPDIR: profile,
    XDG_CONFIG_HOME: profile, XDG_DATA_HOME: profile, XDG_CACHE_HOME: profile,
    CODEX_HOME: join(profile, ".codex"), CLAUDE_CONFIG_DIR: join(home, "claude"),
    FLOCK_HOME: home, FLOCK_ADDR: address, FLOCK_WEB_DIST_DIR: dist,
  };
}

async function connect(home: string, origin: string, child: ChildProcess): Promise<Hub> {
  // Check ownership after releasing the ephemeral socket and before sending credentials.
  await expect.poll(async () => {
    if (child.exitCode !== null || child.signalCode !== null) {
      throw new Error(`flock daemon exited early (${child.exitCode ?? child.signalCode})`);
    }
    const res = await fetch(origin + "/healthz", {
      redirect: "error", signal: AbortSignal.timeout(1000),
    }).catch(() => undefined);
    return res?.ok && (await res.json()).pid;
  }, { timeout: 15_000 }).toBe(child.pid);
  const token = (await readFile(join(home, "admin.token"), "utf8")).trim();
  if (!token) throw new Error("Daemon did not initialize admin authentication");
  return {
    home,
    async request<T>(path: string, body?: object, ifMatch?: string): Promise<T> {
      const url = new URL(path, origin);
      if (url.origin !== origin) throw new Error("Refusing a request outside this test's Hub");
      const res = await fetch(url, {
        method: body ? "POST" : "GET",
        headers: {
          Authorization: "Bearer " + token, "Content-Type": "application/json",
          ...(ifMatch ? { "If-Match": ifMatch } : {}),
        },
        body: JSON.stringify(body), redirect: "error", signal: AbortSignal.timeout(5000),
      });
      if (!res.ok) throw new Error(`${path} returned HTTP ${res.status}`);
      return res.json();
    },
  };
}

export async function indexTranscript(hub: Hub) {
  const run = await hub.request<{ started: boolean; run_id: string }>(graph + "/sync", {
    sources: ["claude"], force: true, save_setup: true,
  });
  expect(run.started).toBe(true);
  await expect.poll(async () => {
    const state = await hub.request<{ syncing: boolean; progress?: { phase: string; run_id: string } }>(
      graph + "/sync-status",
    );
    if (state.progress?.phase === "error") throw new Error(JSON.stringify(state));
    return state;
  }, { timeout: 15_000 }).toMatchObject({
    syncing: false, progress: { run_id: run.run_id, phase: "done" },
  });
}

async function openDesktop(page: Page, hub: Hub, origin: string) {
  const cdp = await page.context().newCDPSession(page);
  await cdp.send("Network.enable");
  await cdp.send("Network.setBlockedURLs", {
    urlPatterns: [
      { urlPattern: origin + "/*", block: false },
      { urlPattern: "http://*:*/*", block: true },
      { urlPattern: "https://*:*/*", block: true },
    ],
    urls: ["*:47200/*"],
  });
  await page.addInitScript(() => {
    localStorage.setItem("flock.desktop.onboardingCompleted.v1", "1");
    localStorage.setItem("flock.desktop.preferences.v1", JSON.stringify({ locale: "en" }));
  });
  const login = await hub.request<{ url: string }>("/api/v1/ui/session", {});
  if (new URL(login.url).origin !== origin) throw new Error("Unexpected web login origin");
  const [exchange, document] = await Promise.all([
    page.waitForResponse(origin + "/api/v1/ui/exchange"),
    page.goto(login.url),
  ]);
  expect(exchange.status()).toBe(200);
  // Embedded assets take precedence over FLOCK_WEB_DIST_DIR in an older binary.
  expect(await document?.text()).toBe(await readFile(join(dist, "index.html"), "utf8"));
}

export const test = base.extend<{ hub: Hub; startIndexed: boolean; startWorktree: boolean; startMemory: boolean }>({
  startIndexed: [true, { option: true }],
  startMemory: [false, { option: true }],
  startWorktree: [false, { option: true }],
  hub: async ({ page, startIndexed, startWorktree, startMemory }, use) => {
    const target = process.env.CARGO_TARGET_DIR;
    if (!target) throw new Error("Set CARGO_TARGET_DIR to the directory used for cargo build");
    const binary = resolve(target, "debug", process.platform === "win32" ? "flock.exe" : "flock");
    await access(binary);
    await access(join(dist, "index.html"));
    const address = await loopbackAddress();
    const origin = "http://" + address;
    const root = await mkdtemp(join(tmpdir(), "flock-live-"));
    const home = join(root, "data");
    const profile = join(root, "profile");
    try {
      await mkdir(profile);
      await seedTranscript(home);
      const env = environment(profile, home, address);
      const modules: string[] = [];
      for (const [name, enabled] of [["worktree", startWorktree], ["memory", startMemory]] as const) {
        if (!enabled) continue;
        const sidecar = resolve(target, "debug", "flock-" + name + (process.platform === "win32" ? ".exe" : ""));
        await access(sidecar);
        modules.push('[modules.' + name + ']\nenabled = true\nauto_start = true\nbinary_path = ' + JSON.stringify(sidecar) + '\n');
      }
      if (modules.length) await writeFile(join(home, "modules.toml"), modules.join("\n"));
      if (startWorktree) {
        env.GIT_CONFIG_NOSYSTEM = "1";
        const gitDir = process.env.FLOCK_TEST_GIT_DIR ??
          (process.platform === "win32" ? "C:/Program Files/Git/cmd" : undefined);
        if (gitDir) env.PATH += delimiter + gitDir;
      }
      const child = spawn(binary, ["daemon", "--addr", address], {
        env, cwd: root, windowsHide: true, stdio: "ignore",
      });
      const closed = new Promise<void>(done => child.once("close", () => done()));
      try {
        await once(child, "spawn");
        const hub = await connect(home, origin, child);
        if (startWorktree) {
          await expect.poll(() => hub.request("/api/v1/modules/worktree"), { timeout: 15_000 })
            .toMatchObject({ enabled: true, running: true });
        }
        if (startMemory) {
          await expect.poll(() => hub.request("/api/v1/modules/memory"), { timeout: 15_000 })
            .toMatchObject({ enabled: true, running: true });
        }
        if (startIndexed) await indexTranscript(hub);
        const invalidBudgets: SessionGraphQueryRequest[] = [];
        const unexpected: string[] = [];
        page.on("websocket", ws => {
          const url = new URL(ws.url());
          if (url.origin !== "ws://" + address) unexpected.push(url.origin);
        });
        page.on("request", req => {
          const url = new URL(req.url());
          if (url.protocol.startsWith("http") && url.origin !== origin) unexpected.push(url.origin);
          if (url.pathname === graph + "/query" && req.method() === "POST") {
            const query: SessionGraphQueryRequest = req.postDataJSON();
            if (query.max_chars !== undefined && (!Number.isSafeInteger(query.max_chars) || query.max_chars <= 0)) {
              invalidBudgets.push(query);
            }
          }
        });
        await openDesktop(page, hub, origin);
        await use(hub);
        await page.close();
        expect(unexpected).toEqual([]);
        expect(invalidBudgets).toEqual([]);
      } finally {
        if (child.exitCode === null && child.signalCode === null) child.kill();
        await Promise.race([closed, delay(2000, undefined, { ref: false })]);
        if (child.exitCode === null && child.signalCode === null) child.kill("SIGKILL");
        await closed;
      }
    } finally {
      await rm(root, { recursive: true, force: true, maxRetries: 6, retryDelay: 150 });
    }
  },
});
export { expect };
