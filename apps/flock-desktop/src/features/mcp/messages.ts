import type { ResolvedLocale } from "../../preferences";

export const mcpMessages = {
  "zh-CN": {
    invalid: "MCP 响应不完整或与操作对象不符，请刷新后核对。",
    noPeers: "未授权任何端",
    peers: "保存后仅以下端可访问此服务。{peers}",
    save: "将保存 {transport} 配置并重新连接服务。授权端为 {peers}。保活状态为 {keepAlive}。",
    on: "开启", off: "关闭",
    empty: "没有要写入的变更。",
    select: "请明确选择来源、授权端及可写的接管目标。留空会让 Hub 自动选择。",
    ambiguous: "同一端有多份配置，当前接口无法指定路径。请先整理来源。",
    stale: "配置已变更。请关闭并重新打开，核对最新配置。",
    duplicate: "此服务 ID 已存在，请从已托管服务中编辑。",
    invalidJson: "请提供一份有效的 MCP 服务配置，检查服务 ID、传输方式与字段类型。",
    timeout: "空闲超时须为至少 10 秒的整数，调用超时须为至少 5 秒的整数。",
    replace: "此服务已托管，接管将替换现有配置。",
  },
  en: {
    invalid: "The MCP response is incomplete or for a different server. Refresh and check the result.",
    noPeers: "No peers enabled",
    peers: "Access after saving will be limited to the following peers. {peers}",
    save: "Save the {transport} configuration and reconnect the server. Enabled peers will be {peers}. Keep alive will be {keepAlive}.",
    on: "on", off: "off",
    empty: "There are no changes to apply.",
    select: "Select a source, enabled peers and any required takeover targets. Empty selections let the Hub choose automatically.",
    ambiguous: "Several configurations share this harness. Resolve the duplicate sources before selecting a path.",
    stale: "The configuration changed. Close and reopen to review the latest version.",
    duplicate: "This server ID already exists. Edit the managed server instead.",
    invalidJson: "Provide one valid MCP server configuration. Check the server ID, transport and field types.",
    timeout: "Enter whole seconds. Idle timeout must be at least 10 and call timeout at least 5.",
    replace: "This server is already managed. Adoption will replace its configuration.",
  },
} satisfies Record<ResolvedLocale, Record<string, string>>;
