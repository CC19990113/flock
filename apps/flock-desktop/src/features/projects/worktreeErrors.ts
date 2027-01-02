function errorBody(error: unknown): { error?: unknown; module?: unknown } | undefined {
  if (!error || typeof error !== "object" || !("body" in error) || typeof error.body !== "string") return;
  try { return JSON.parse(error.body); } catch { return; }
}

export function isWorktreeRequired(error: unknown) {
  if (!error || typeof error !== "object" || !("status" in error) || error.status !== 503) return false;
  const body = errorBody(error);
  return body?.error === "module_required" && body.module === "worktree";
}

// Never surface Git stderr, filesystem paths or arbitrary Hub errors in the UI.
export function creationError(error: unknown, name: string) {
  if (isWorktreeRequired(error)) return "moduleRequired";
  const status = (error as { status?: number } | null)?.status;
  if (status === 403) return "denied";
  const detail = errorBody(error)?.error;
  if (typeof detail === "string") {
    // Older Hubs report Git's explicit refusal to create an existing branch as a 500.
    if ((status === 400 || status === 500) && /^(?:internal error|invalid request): git worktree failed in /.test(detail)
      && detail.includes("fatal: a branch named 'flock/" + name + "' already exists")) return "nameTaken";
    if (status === 400 && detail.includes("already registered in this repository")) return "nameTaken";
    if (status === 400 && detail.includes("unsafe or invalid path")) {
      return detail.includes(".flock-worktrees") ? "destinationTaken" : "checkRoot";
    }
    if ((status === 400 && detail.includes("git rev-parse failed")) ||
      (status === 404 && detail.includes("resolve path at"))) return "checkRoot";
  }
  if (status && status >= 400 && status < 500 && status !== 408) return "createFailed";
  // A missing or ambiguous response must never cause another write.
  return "unconfirmed";
}
