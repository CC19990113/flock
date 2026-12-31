import type { ResolvedLocale } from "../../preferences";

// Local diagnostics can come from the decoder or a previous page request.
// Translate at render time so a locale change also updates an open inspector.
const diagnostics = new Map([
  ["Memory request failed", "记忆请求失败"],
  ["Invalid memory diagnostics", "记忆诊断信息无效"],
  ["Invalid memory response", "记忆响应无效"],
  ["Invalid recent errors response", "最近错误记录响应无效"],
  ["Invalid index status", "索引状态无效"],
  ["Invalid workspaces response", "工作区响应无效"],
  ["Invalid session files response", "会话文件响应无效"],
  ["Invalid lineage response", "会话关系响应无效"],
  ["Missing result identity", "缺少结果标识"],
  ["Choose a single node to open this untagged session.", "请选择单个节点以打开此未标记的会话。"],
  ["Invalid session response", "会话响应无效"],
  ["Invalid session entries", "会话记录无效"],
  ["Invalid session window", "会话窗口无效"],
  ["Invalid session pagination or budget", "会话分页或字符预算无效"],
  ["Session target mismatch", "会话目标不匹配"],
  ["Invalid event response", "事件响应无效"],
  ["Missing or invalid raw event", "原始事件缺失或无效"],
  ["Raw event sequence mismatch", "原始事件序号不匹配"],
  ["Event target mismatch", "事件目标不匹配"],
  ["Cannot serialize raw event as JSON (circular, too deep or unsupported)", "无法将原始事件转换为 JSON（循环引用、嵌套过深或类型不受支持）"],
]);

export function memoryError(message: string | null | undefined, locale: ResolvedLocale) {
  if (!message) return message;
  // HTTP errors carry the Hub's JSON response body in Error.message.
  let detail = message;
  if (message.trimStart().startsWith("{")) {
    try {
      const body = JSON.parse(message);
      detail = [body.error, body.message, body.code].find(value =>
        typeof value === "string" && value.trim()
      ) ?? "Memory request failed";
    } catch {
      // Keep plain-text diagnostics, including those that start with a brace.
    }
  }
  return locale === "zh-CN" ? diagnostics.get(detail) ?? detail : detail;
}
