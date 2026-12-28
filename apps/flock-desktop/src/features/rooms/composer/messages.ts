export type ComposerLocale = "zh" | "en";

export interface ComposerMessages {
  allRoomMembers: string;
  mentionNarrows: string;
  useAllMembers: string;
  recipients: string;
  noRecipients: string;
  reply: string;
  cancelReply: string;
  placeholder: string;
  send: string;
  sending: string;
  advanced: string;
  strategyAuto: string;
  strategyExisting: string;
  strategyNew: string;
  session: string;
  noSessions: string;
  cwd: string;
  title: string;
  createWorktree: string;
  autocomplete: string;
  noMatches: string;
  sendError: string;
  createError: string;
  newRoom: string;
  peers: string;
  selectPeerHint: string;
  roomTitle: string;
  firstMessage: string;
  workspace: string;
  worktreeIsolation: string;
  worktreeHint: string;
  worktreeName: string;
  branch: string;
  repoRoot: string;
  create: string;
  cancel: string;
  validationPeer: string;
  validationWorktreeName: string;
}

const english: ComposerMessages = {
  allRoomMembers: "All room members",
  mentionNarrows: "A mention narrows delivery to the named peers.",
  useAllMembers: "Use all members",
  recipients: "Recipients",
  noRecipients: "No eligible recipients",
  reply: "Reply",
  cancelReply: "Cancel reply",
  placeholder: "Write a message. Enter to send, Shift+Enter for a new line.",
  send: "Send",
  sending: "Sending…",
  advanced: "Delivery options",
  strategyAuto: "Automatic session",
  strategyExisting: "Reuse session",
  strategyNew: "New session",
  session: "Session",
  noSessions: "No sessions available",
  cwd: "Workspace path",
  title: "Session title",
  createWorktree: "Create lightweight Worktree",
  autocomplete: "Mention suggestions",
  noMatches: "No matching peers",
  sendError: "Message could not be sent.",
  createError: "Room could not be created.",
  newRoom: "New room",
  peers: "Peers",
  selectPeerHint: "Select at least one peer.",
  roomTitle: "Room title",
  firstMessage: "First message",
  workspace: "Workspace path",
  worktreeIsolation: "Create lightweight flock_worktree isolation",
  worktreeHint: "A lightweight worktree will be created for this room.",
  worktreeName: "Worktree name",
  branch: "Branch",
  repoRoot: "Repository root",
  create: "Create room",
  cancel: "Cancel",
  validationPeer: "Select at least one peer to continue.",
  validationWorktreeName: "Enter a worktree name to enable isolation.",
};

const chinese: ComposerMessages = {
  allRoomMembers: "房间内所有成员",
  mentionNarrows: "提及会将消息范围缩小到指定成员。",
  useAllMembers: "发给所有成员",
  recipients: "收件人",
  noRecipients: "没有可用的收件人",
  reply: "回复",
  cancelReply: "取消回复",
  placeholder: "输入消息。按 Enter 发送，按 Shift+Enter 换行。",
  send: "发送",
  sending: "发送中…",
  advanced: "投递选项",
  strategyAuto: "自动选择会话",
  strategyExisting: "复用会话",
  strategyNew: "新建会话",
  session: "会话",
  noSessions: "没有可用会话",
  cwd: "工作区路径",
  title: "会话标题",
  createWorktree: "创建轻量 Worktree",
  autocomplete: "提及建议",
  noMatches: "没有匹配的成员",
  sendError: "消息发送失败。",
  createError: "房间创建失败。",
  newRoom: "新建房间",
  peers: "成员",
  selectPeerHint: "至少选择一名成员。",
  roomTitle: "房间标题",
  firstMessage: "首条消息",
  workspace: "工作区路径",
  worktreeIsolation: "创建轻量 flock_worktree 隔离环境",
  worktreeHint: "将为此房间创建轻量 worktree。",
  worktreeName: "Worktree 名称",
  branch: "分支",
  repoRoot: "仓库根目录",
  create: "创建房间",
  cancel: "取消",
  validationPeer: "至少选择一名成员后才能继续。",
  validationWorktreeName: "请输入 worktree 名称以启用隔离。",
};

export function getComposerMessages(locale: ComposerLocale = "en"): ComposerMessages {
  return locale === "zh" ? chinese : english;
}

export const composerMessages: Readonly<Record<ComposerLocale, ComposerMessages>> = {
  en: english,
  zh: chinese,
};
