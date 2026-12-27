// Install before importing application modules. Per-test vi.stubGlobal mocks restore
// to these guards, never to Node's real fetch/WebSocket implementations.
Object.assign(globalThis, {
  fetch: async () => { throw new Error("Unmocked HTTP in UI test. Provide a fetch fixture."); },
  WebSocket: class {
    constructor() { throw new Error("Unmocked WebSocket in UI test. Provide a socket fixture."); }
  },
});
