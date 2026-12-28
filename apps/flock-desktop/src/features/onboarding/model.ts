function validStep(step: number | undefined | null, total: number): step is number {
  return typeof step === "number" && Number.isInteger(step) && step >= 0 && step < total;
}

export function guideStep(saved: number | null, resume: number | undefined, total: number) {
  if (validStep(saved, total)) return saved;
  return validStep(resume, total) ? resume : 0;
}

export function moveStep(step: number, delta: -1 | 1, total: number) {
  return Math.max(0, Math.min(total - 1, step + delta));
}

export type ExitReason = "dismiss" | "skip" | "complete";

export function exitGuide(reason: ExitReason, step: number) {
  return { reason, saved: reason === "dismiss" ? step : 0 };
}

// The original host supplies zero for both the initial snapshot and an empty scan.
export function displayCount(value: number, ready?: boolean) {
  if (!Number.isSafeInteger(value) || value < 0 || ready === false || (!value && ready !== true)) return null;
  return value;
}
