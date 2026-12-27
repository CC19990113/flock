// New rooms, connections, sync wizard and operations are opt-in; VITE_FLOCK_UI_SHELL=0 selects the legacy shell.
export const features = Object.freeze({
  shell: (import.meta.env.VITE_FLOCK_UI_SHELL ?? "1") === "1",
  rooms: import.meta.env.VITE_FLOCK_UI_ROOMS === "1",
  goals: import.meta.env.VITE_FLOCK_UI_GOALS === "1",
  connections: import.meta.env.VITE_FLOCK_UI_CONNECTIONS === "1",
  sessiongraph: (import.meta.env.VITE_FLOCK_UI_SESSIONGRAPH ?? "1") === "1",
  syncWizard: import.meta.env.VITE_FLOCK_UI_SYNC_WIZARD === "1",
  operations: import.meta.env.VITE_FLOCK_UI_OPERATIONS === "1",
});

// Operations is a shell-level bundle. Every operations page and its overlay
// must use this one gate so an explicit operations build cannot leak into the
// legacy shell.
export const operationsEnabled = features.shell && features.operations;

export type Feature = keyof typeof features;
