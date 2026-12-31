import { WorkflowError, type WorkflowIssue } from "./model";

const messages: Record<WorkflowIssue, [string, string]> = {
  invalidKey: ["请填写不含逗号的步骤标识。", "Enter a step key without commas."],
  duplicateKey: ["步骤标识重复。", "Step keys must be unique."],
  duplicateDependency: ["同一步骤存在重复依赖。", "Remove duplicate dependencies from the step."],
  unknownDependency: ["依赖包含未知步骤。", "A dependency refers to an unknown step."],
  cycle: ["步骤间存在循环依赖。", "The steps contain a dependency cycle."],
  invalidTemplate: ["请填写模板名称、目标验收及每个步骤的内容。", "Fill in the name, goal criteria and every step."],
  privateText: ["请移除路径、链接或疑似私密内容。", "Remove paths, links or potentially private text."],
  duplicateName: ["模板名称已存在。", "A template with this name already exists."],
  changed: ["模板已变更，请重新打开模板列表。", "The template changed. Reopen the template list."],
  unreadable: ["本地模板格式异常或版本不兼容，已保留原数据。", "Invalid or incompatible templates. Stored data was preserved."],
};

export function workflowMessage(error: unknown, zh: boolean) {
  if (error instanceof WorkflowError) return messages[error.issue][zh ? 0 : 1];
  return zh ? "无法访问本地模板存储，请检查权限或剩余空间。" : "Local storage unavailable. Check permissions or free space.";
}
