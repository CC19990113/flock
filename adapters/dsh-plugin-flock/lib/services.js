/**
 * Local declarations for the DeepSeek Harness (DSH) host services consumed by
 * `dsh-plugin-flock`.
 *
 * Declared locally rather than imported from internal `@deepseek-ai/*` packages
 * so the bundle stays standalone and installable into any DSH profile.
 *
 * Zero-Interference Invariant: this module intentionally omits `selectModel`,
 * `modelCatalog`, `projections`, and all model/provider/Magpie surfaces. Flock
 * manages communication only.
 *
 * @module dsh-plugin-flock/services
 */
/**
 * Extract the session ID from an agent object (`exec.agent` or stream `payload.agent`).
 */
export function sessionIdOf(agent) {
    if (typeof agent !== 'object' || agent === null)
        return undefined;
    const candidate = agent.session?.id;
    return typeof candidate === 'string' && candidate.length > 0 ? candidate : undefined;
}
/**
 * Extract the session, visible text, and lifecycle signal from an `agent/assistant-stream` payload.
 *
 * Reuses the exact defensive parsing pattern from `dsh-wechat`:
 * - Extracts ONLY `text-delta` text (excluding `reasoning-delta`, `block-start`, `block-end`, `finish`, `usage`).
 * - Marks `completed: true` ONLY when `frame.type === 'end'` (never on `finish` or `block-end`).
 * - Marks `started: true` when `frame.type === 'start'`.
 */
export function readStreamFrame(payload) {
    const sessionId = sessionIdOf(payload.agent);
    const withId = sessionId === undefined ? {} : { sessionId };
    const frame = payload.frame;
    if (typeof frame !== 'object' || frame === null)
        return withId;
    const record = frame;
    if (record.type === 'end')
        return { ...withId, completed: true };
    if (record.type === 'start') {
        return {
            ...withId,
            started: true,
            frameShape: `frame:${Object.keys(record).join(',')};type=start`,
        };
    }
    const chunk = record.chunk;
    if (typeof chunk !== 'object' || chunk === null) {
        return {
            ...withId,
            frameShape: `frame:${Object.keys(record).join(',')};type=${String(record.type)}`,
        };
    }
    const item = chunk;
    const observed = { ...withId, chunkType: String(item.type) };
    switch (item.type) {
        case 'text-delta':
            return typeof item.text === 'string' ? { ...withId, text: item.text, ...observed } : observed;
        default:
            // `reasoning-delta`, `block-start`, `block-end`, `usage`, `finish`, etc.
            // Only `end` closes the turn; `finish` fires per model step across tool calls.
            return observed;
    }
}
//# sourceMappingURL=services.js.map