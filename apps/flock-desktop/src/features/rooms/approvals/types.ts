import type { ResolveRoomApprovalRequest, RoomApproval } from "@/types";

export type {
  ResolveRoomApprovalRequest,
  RoomApproval,
  RoomApprovalDecision,
  RoomApprovalKind,
  RoomApprovalScope,
  RoomApprovalSource,
  RoomApprovalStatus,
} from "@/types";

export type ResolveApprovalInput = ResolveRoomApprovalRequest;

export type ResolveApprovalHandler = (
  id: string,
  body: ResolveApprovalInput,
) => Promise<RoomApproval | void>;
