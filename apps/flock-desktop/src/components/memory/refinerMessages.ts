import type { ModelLocale } from "./MemoryModelControls";

const messages = new Map([
  ["invalid refiner configuration", "精炼设置无效"],
  ["unsafe or inaccessible refiner file", "无法安全读取精炼设置文件"],
  ["refiner disabled", "精炼已关闭"],
  ["refiner feature disabled", "模型摘要功能已关闭"],
  ["invalid refiner input", "输入无效"],
  ["secret detected", "输入含有敏感信息"],
  ["backend request failed", "请求模型服务失败"],
  ["backend timed out", "连接模型服务超时"],
  ["backend authentication failed", "模型服务认证失败"],
  ["response exceeds size limit", "模型响应过长"],
  ["invalid backend response", "模型响应无效"],
  ["peer offline", "节点已离线"],
  ["local peer unavailable or offline", "节点不可用或已离线"],
]);

export function refinerMessage(reason: string, locale: ModelLocale) {
  const translated = messages.get(reason);
  if (!translated) return locale === "zh" ? "精炼服务暂不可用" : "Refiner unavailable";
  return locale === "zh" ? translated : reason;
}
