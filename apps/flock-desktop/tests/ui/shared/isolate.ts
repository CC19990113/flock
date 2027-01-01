// Only room_joint_demo may connect to its own temporary loopback Hub.
// All ordinary test globals below stay blocked, including during this test.
const nativeFetch = globalThis.fetch;
const NativeSocket = globalThis.WebSocket;
export function jointDemoTransport() {
  const base = new URL(process.env.FLOCK_TEST_HUB_URL!);
  if (base.protocol !== "http:" || base.hostname !== "127.0.0.1" || !base.port ||
      base.username || base.password || process.env.FLOCK_TEST_DESKTOP !== "1") {
    throw new Error("Expected the isolated room_joint_demo loopback server");
  }
  return {
    http(url: URL, init: RequestInit) {
      if (url.origin !== base.origin || !url.pathname.startsWith("/api/v1/")) {
        throw new Error("Unexpected room demo endpoint");
      }
      return nativeFetch(url, { ...init, redirect: "error" });
    },
    connect(url: URL) {
      if (url.protocol !== "ws:" || url.host !== base.host || url.pathname !== "/ws/ui") {
        throw new Error("Unexpected room demo socket");
      }
      return new NativeSocket(url);
    },
  };
}

// Install before importing application modules. Per-test vi.stubGlobal mocks restore
// to these guards, never to Node's real fetch/WebSocket implementations.
Object.assign(globalThis, {
  fetch: async () => { throw new Error("Unmocked HTTP in UI test. Provide a fetch fixture."); },
  WebSocket: class {
    constructor() { throw new Error("Unmocked WebSocket in UI test. Provide a socket fixture."); }
  },
});
