// React decides whether to use native input events once, at client import.
// Some dependencies (including React Aria) import the client before the test
// has mounted its own Node host. Prime only those suites and leave no DOM
// globals behind when their application modules load.
if (typeof window === "undefined" && typeof document === "undefined") {
  const doc = { oninput: null, createElement: () => ({ style: {} }) };
  Object.assign(globalThis, {
    document: doc,
    window: Object.assign(new EventTarget(), { document: doc, location: { protocol: "http:" } }),
  });
  try {
    await import("react-dom/client");
  } finally {
    Reflect.deleteProperty(globalThis, "document");
    Reflect.deleteProperty(globalThis, "window");
  }
}

export {};
