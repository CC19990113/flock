type FailureKind = "render" | "rejection" | "window" | "request" | "invoke" | "startup";

export interface FrontendReport {
  kind: FailureKind;
  category: string;
  frames: number[][];
  status?: number;
}

type Transport = (report: FrontendReport) => Promise<void>;

export function createReporter(send: Transport) {
  let windowStart = Date.now();
  let count = 0;
  let inFlight = 0;
  return (kind: FailureKind, reason: unknown, status?: number) => {
    try {
      const now = Date.now();
      if (now - windowStart >= 1000 || now < windowStart) {
        windowStart = now;
        count = 0;
      }
      if (count++ >= 10 || inFlight >= 10) return;
      const error = reason instanceof Error ? reason : null;
      const category = status ? "Http"
        : kind === "request" && error instanceof TypeError ? "Network"
        : error && ["TypeError", "SyntaxError", "ReferenceError", "RangeError"].includes(error.name)
          ? error.name : "Error";
      // Never forward raw JS messages, URLs, function arguments or stack text.
      const frames = (error?.stack ?? "").slice(0, 4096).split("\n").slice(1, 9).flatMap(line => {
        const match = /:(\d{1,9}):(\d{1,9})\)?\s*$/.exec(line);
        return match ? [[Number(match[1]), Number(match[2])]] : [];
      });
      const pending = send({ kind, category, frames, ...(status ? { status } : {}) });
      inFlight++;
      void pending.catch(() => {}).finally(() => { inFlight--; });
    } catch {
      // A broken bridge or hostile error getter must never trigger another report.
    }
  };
}

let transport: Transport = async () => {};
export const reportFailure = createReporter(report => transport(report));

export function installReporting(send: Transport) {
  transport = send;
  const error = (event: ErrorEvent) => reportFailure("window", event.error);
  const rejection = (event: PromiseRejectionEvent) => reportFailure("rejection", event.reason);
  window.addEventListener("error", error);
  window.addEventListener("unhandledrejection", rejection);
  return () => {
    window.removeEventListener("error", error);
    window.removeEventListener("unhandledrejection", rejection);
  };
}
