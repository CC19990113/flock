import type { api } from "../../../api";
import type { UpsertMcpServerRequest } from "../../../types";
import { createMutationGuard, type MutationRequest } from "../../assets/mutation/view";

export type McpChange =
  | { kind: "save"; payload: UpsertMcpServerRequest }
  | { kind: "peers"; id: string; peers: string[] }
  | { kind: "delete"; id: string };

export type McpReview = MutationRequest<McpChange>;
type Operations = Pick<typeof api, "adoptMcp" | "upsertMcpServer" | "setMcpServerPeers" | "deleteMcpServer">;

export function createMcpGuard(ops: Operations, isCurrent: () => boolean, invalid: () => string) {
  return createMutationGuard<McpChange>({
    isCurrent,
    adoptMcp: body => ops.adoptMcp(body),
    async confirm({ params, target }) {
      if (target !== (params.kind === "save" ? params.payload.id : params.id)) throw new Error(invalid());
      if (params.kind === "delete") {
        const result = await ops.deleteMcpServer(params.id);
        if (result?.deleted !== true || result.id !== target) throw new Error(invalid());
      } else {
        const result = params.kind === "peers"
          ? await ops.setMcpServerPeers(params.id, params.peers)
          : await ops.upsertMcpServer(params.payload);
        if (result?.id !== target || !Array.isArray(result.enabled_peers) ||
          !result.enabled_peers.every(peer => typeof peer === "string") ||
          (params.kind === "save" && result.keep_alive !== params.payload.keep_alive)) {
          throw new Error(invalid());
        }
      }
    },
  });
}
