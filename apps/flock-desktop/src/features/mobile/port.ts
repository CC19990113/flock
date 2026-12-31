import type { GoalControlRequest, ResolveRoomApprovalRequest } from "../../types";
import type { AnswerTarget, ApprovalTarget, MobileProject } from "./project";

export interface MobileOnline {
  state: "online";
  project: MobileProject;
  /** Monotonic per room. Advance on reconnect and on any data, access or grant change. */
  revision: number;
  /** Absolute Unix milliseconds, including each narrower action deadline. */
  expiresAt: number;
  grants: readonly { target: AnswerTarget | ApprovalTarget; expiresAt: number }[];
}

export type MobileUpdate = MobileOnline | { state: "offline" | "unauthorized" | "revoked" };

type Answer = Required<Pick<GoalControlRequest, "task_id" | "text">> & { action: "answer" };
type ApproveOnce = {
  decision: Extract<ResolveRoomApprovalRequest["decision"], "approve">;
  scope: Extract<ResolveRoomApprovalRequest["scope"], "once">;
};

export type MobileCommand = { revision: number } & (
  | { target: AnswerTarget; request: Answer }
  | { target: ApprovalTarget; request: ApproveOnce }
);

export type MobileReceipt = "applied" | "stale" | "expired" | "denied";

/**
 * Injected by the authenticated host. read() is a synchronous, immutable mirror.
 * commit() MUST atomically recheck caller, revocation, room, target, revision,
 * deadline and payload, consume the pending request once across all clients,
 * and publish the authoritative result. Client checks only protect the UI.
 */
export interface TrustedMobilePort {
  read(): MobileUpdate;
  subscribe(changed: () => void): () => void;
  commit(command: MobileCommand): Promise<MobileReceipt>;
}
