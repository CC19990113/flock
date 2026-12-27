// Rebuild with VITE_FLOCK_UI_ROOMS=0 to roll back rooms, or VITE_FLOCK_UI_SHELL=0 for the legacy shell.
export const features = Object.freeze({
  shell: (import.meta.env.VITE_FLOCK_UI_SHELL ?? "1") === "1",
  rooms: (import.meta.env.VITE_FLOCK_UI_ROOMS ?? "1") === "1",
  goals: import.meta.env.VITE_FLOCK_UI_GOALS === "1",
  connections: (import.meta.env.VITE_FLOCK_UI_CONNECTIONS ?? "1") === "1",
  sessiongraph: (import.meta.env.VITE_FLOCK_UI_SESSIONGRAPH ?? "1") === "1",
  operations: (import.meta.env.VITE_FLOCK_UI_OPERATIONS ?? "1") === "1",
});

// Operations is a shell-level bundle. Every operations page and its overlay
// must use this one gate so an explicit operations build cannot leak into the
// legacy shell.
export const operationsEnabled = features.shell && features.operations;

export type Feature = keyof typeof features;
