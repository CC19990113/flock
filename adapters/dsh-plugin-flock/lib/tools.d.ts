/**
 * Native DSH tools registered into `ctx.tools` for Flock multi-agent communication
 * and unified MCP gateway access.
 *
 * Registers:
 * - `flock_roster`
 * - `flock_list_sessions`
 * - `flock_send` (extracts `from_session` from `exec.agent` so replies route back)
 * - `flock_wait_inbox`
 * - `flock_room_history`
 * - `flock_sessiongraph`
 * - `flock_memory`
 * - `flock_mcp_list`
 * - `flock_mcp_schema`
 * - `flock_mcp_call`
 * - `flock_goal`
 * - `flock_schedule`
 * - `flock_worktree`
 * - `flock_workspace`
 *
 * @module dsh-plugin-flock/tools
 */
import { type Disposer, type ToolDefinition, type ToolsService } from './services.ts';
export interface FlockToolsOptions {
    readonly httpUrl?: string;
    readonly peerId?: string;
    readonly authToken?: string;
    readonly requestTimeoutMs?: number;
    readonly fetchImpl?: typeof fetch;
    readonly onLog?: (message: string) => void;
    readonly onFlockSendSuccess?: (info: {
        readonly sessionId?: string;
        readonly roomId: string;
        readonly messageId: string;
    }) => void;
    readonly onGoalReportSuccess?: (sessionId?: string) => void;
}
export declare function createFlockToolDefinitions(options?: FlockToolsOptions): ToolDefinition[];
export declare function registerFlockTools(tools: ToolsService | undefined, options?: FlockToolsOptions): Disposer;
//# sourceMappingURL=tools.d.ts.map