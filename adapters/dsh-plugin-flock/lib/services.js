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
const ERROR_FRAME_TYPES = new Set(['error', 'abort', 'aborted', 'failed', 'cancelled', 'canceled']);
function extractFrameErrorMessage(rec, fallbackType) {
    const err = rec.error ?? rec.reason ?? rec.message;
    if (typeof err === 'string' && err.trim().length > 0)
        return err.trim();
    if (err instanceof Error && err.message.trim().length > 0)
        return err.message.trim();
    if (typeof err === 'object' && err !== null) {
        const msg = err.message;
        if (typeof msg === 'string' && msg.trim().length > 0)
            return msg.trim();
        return stringifyToolValue(err) ?? fallbackType;
    }
    return fallbackType;
}
function readOptionalString(value) {
    return typeof value === 'string' && value.length > 0 ? value : undefined;
}
function stringifyToolValue(value) {
    if (typeof value === 'string')
        return value;
    if (value === undefined || value === null)
        return undefined;
    try {
        return JSON.stringify(value);
    }
    catch {
        return String(value);
    }
}
function extractToolOutputText(item) {
    const candidate = item.output ?? item.result ?? item.content ?? item.error;
    if (typeof candidate === 'string')
        return candidate;
    if (Array.isArray(candidate)) {
        const parts = [];
        for (const block of candidate) {
            if (typeof block === 'object' && block !== null) {
                const rec = block;
                if (typeof rec.text === 'string' && rec.text.length > 0) {
                    parts.push(rec.text);
                }
            }
        }
        if (parts.length > 0)
            return parts.join('\n');
    }
    return stringifyToolValue(candidate) ?? '';
}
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
 * Extract the session, visible text, thinking, tool events, and lifecycle signal from an `agent/assistant-stream` payload.
 *
 * Reuses the exact defensive parsing pattern from `dsh-wechat`:
 * - Separates `text-delta` from `reasoning-delta`, `tool-call*`, and `tool-result`.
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
    if (typeof record.type === 'string' && ERROR_FRAME_TYPES.has(record.type.toLowerCase())) {
        const normalizedType = record.type.toLowerCase();
        return {
            ...withId,
            failed: true,
            error: extractFrameErrorMessage(record, normalizedType),
            frameShape: `frame:${Object.keys(record).join(',')};type=${normalizedType}`,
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
    const chunkType = String(item.type);
    const observed = { ...withId, chunkType };
    switch (chunkType) {
        case 'text-delta': {
            const text = typeof item.text === 'string'
                ? item.text
                : typeof item.delta === 'string'
                    ? item.delta
                    : undefined;
            return text !== undefined ? { ...withId, text, ...observed } : observed;
        }
        case 'reasoning-delta':
        case 'reasoning': {
            const thinking = typeof item.text === 'string'
                ? item.text
                : typeof item.delta === 'string'
                    ? item.delta
                    : undefined;
            return thinking !== undefined ? { ...withId, thinking, ...observed } : observed;
        }
        case 'tool-call':
        case 'tool-call-start':
        case 'tool-input-start': {
            const name = readOptionalString(item.toolName) ??
                readOptionalString(item.name) ??
                'tool';
            const callId = readOptionalString(item.toolCallId) ??
                readOptionalString(item.callId) ??
                readOptionalString(item.id);
            const input = stringifyToolValue(item.arguments ?? item.args ?? item.input);
            return {
                ...observed,
                toolCall: {
                    ...(callId !== undefined ? { callId } : {}),
                    name,
                    ...(input !== undefined ? { input } : {}),
                },
            };
        }
        case 'tool-input-delta':
        case 'tool-call-delta': {
            const callId = readOptionalString(item.toolCallId) ??
                readOptionalString(item.callId) ??
                readOptionalString(item.id);
            const delta = typeof item.delta === 'string'
                ? item.delta
                : typeof item.argsTextDelta === 'string'
                    ? item.argsTextDelta
                    : typeof item.input === 'string'
                        ? item.input
                        : '';
            return delta.length > 0
                ? {
                    ...observed,
                    toolInputDelta: {
                        ...(callId !== undefined ? { callId } : {}),
                        delta,
                    },
                }
                : observed;
        }
        case 'tool-result': {
            const callId = readOptionalString(item.toolCallId) ??
                readOptionalString(item.callId) ??
                readOptionalString(item.id);
            const name = readOptionalString(item.toolName) ?? readOptionalString(item.name);
            const output = extractToolOutputText(item);
            const isError = typeof item.isError === 'boolean'
                ? item.isError
                : typeof item.is_error === 'boolean'
                    ? item.is_error
                    : undefined;
            return {
                ...observed,
                toolResult: {
                    ...(callId !== undefined ? { callId } : {}),
                    ...(name !== undefined ? { name } : {}),
                    output,
                    ...(isError !== undefined ? { isError } : {}),
                },
            };
        }
        default: {
            if (ERROR_FRAME_TYPES.has(chunkType.toLowerCase())) {
                return {
                    ...observed,
                    failed: true,
                    error: extractFrameErrorMessage(item, chunkType.toLowerCase()),
                };
            }
            // `block-start`, `block-end`, `usage`, `finish`, etc.
            // Only `end` closes the turn; `finish` fires per model step across tool calls.
            return observed;
        }
    }
}
//# sourceMappingURL=services.js.map