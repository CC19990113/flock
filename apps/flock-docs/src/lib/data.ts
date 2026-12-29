export const FLOCK_VERSION = '0.4.0-beta.7';
export const FLOCK_TAG = `v${FLOCK_VERSION}`;
export const STABLE_VERSION = '0.3.6';
export const STABLE_TAG = `v${STABLE_VERSION}`;
export const GITHUB_URL = 'https://github.com/CC19990113/flock';
export const PRE_RELEASE_URL = `${GITHUB_URL}/releases/tag/${FLOCK_TAG}`;
export const STABLE_RELEASE_URL = `${GITHUB_URL}/releases/tag/${STABLE_TAG}`;
export const NPM_URL = 'https://www.npmjs.com/package/flock-hub';

export const BASE_PATH = (process.env.NEXT_PUBLIC_BASE_PATH || '').replace(/\/+$/, '');
export function withBase(p: string): string {
  if (!BASE_PATH || !p.startsWith('/')) return p;
  if (p === BASE_PATH || p.startsWith(`${BASE_PATH}/`)) return p;
  return `${BASE_PATH}${p}`;
}

export interface HarnessInfo {
  id: string;
  peerId: string;
  name: string;
  alias?: string;
  avatar: string;
  inboundMode: 'push_gui' | 'push_cli';
  accent: string;
  side: 'left' | 'right';
  configPath: string;
  sessionPath: string;
  zhRole: string;
  enRole: string;
  zhDetail: string;
  enDetail: string;
}

export const HARNESSES: HarnessInfo[] = [
  {
    id: 'antigravity', peerId: 'antigravity', name: 'Antigravity',
    avatar: withBase('/assets/harnesses/antigravity.png'), inboundMode: 'push_gui', accent: '#05875A', side: 'left',
    configPath: '~/.gemini/config/plugins/flock/', sessionPath: 'hooks.json + flock-wake sidecar',
    zhRole: 'IDE / 规划与执行', enRole: 'IDE & Planning',
    zhDetail: '原生生命周期钩子 + sidecar 自动唤醒空闲会话，支持多子代理编排。',
    enDetail: 'Native lifecycle hooks + wake sidecar for idle conversations and subagents.',
  },
  {
    id: 'dsh', peerId: 'dsh', name: 'DSH Desktop',
    avatar: withBase('/assets/harnesses/dsh.png'), inboundMode: 'push_gui', accent: '#0071E3', side: 'left',
    configPath: '~/.dsh/ (Flock adapter)', sessionPath: 'DSH Desktop local store',
    zhRole: '桌面 Agent 工作台', enRole: 'Desktop Workspace',
    zhDetail: '深度工程推理、并行任务拆解与长上下文代码审查。',
    enDetail: 'Deep engineering reasoning, parallel tasking, and long-context code review.',
  },
  {
    id: 'chatgpt', peerId: 'chatgpt', name: 'ChatGPT / Codex', alias: 'codex',
    avatar: withBase('/assets/harnesses/chatgpt.png'), inboundMode: 'push_cli', accent: '#2563EB', side: 'left',
    configPath: '~/.codex/config.toml', sessionPath: '~/.codex/sessions/',
    zhRole: '终端编码 Agent', enRole: 'Terminal Coding',
    zhDetail: '通过 Codex CLI 接入，共享本地会话历史与工作区上下文。',
    enDetail: 'Connected via Codex CLI, sharing local session history and workspace context.',
  },
  {
    id: 'claude', peerId: 'claude', name: 'Claude', alias: 'cc',
    avatar: withBase('/assets/harnesses/claude.png'), inboundMode: 'push_cli', accent: '#D97706', side: 'left',
    configPath: 'claude:// & ~/.claude.json', sessionPath: '~/.claude/projects/',
    zhRole: 'App + Claude Code CLI', enRole: 'App + Code CLI',
    zhDetail: 'Claude App 可经 MCP 发起协作；入站走 claude CLI，共享 ~/.claude/projects。',
    enDetail: 'App calls out via MCP; inbound runs via claude CLI sharing ~/.claude/projects.',
  },
  {
    id: 'grok', peerId: 'grok', name: 'Grok Build', alias: 'cursor',
    avatar: withBase('/assets/harnesses/grok.png'), inboundMode: 'push_cli', accent: '#0D9488', side: 'right',
    configPath: '~/.cursor/mcp.json', sessionPath: '~/.cursor/projects/',
    zhRole: 'IDE / CLI 双态', enRole: 'IDE / CLI Hybrid',
    zhDetail: '兼容 Grok Build / Cursor App 与 agent CLI，共享 ~/.cursor 配置。',
    enDetail: 'Works with Grok Build / Cursor App and agent CLI via shared ~/.cursor config.',
  },
  {
    id: 'codebuddy', peerId: 'codebuddy_cn', name: 'CodeBuddy CN', alias: 'buddycn',
    avatar: withBase('/assets/harnesses/codebuddy.png'), inboundMode: 'push_cli', accent: '#0891B2', side: 'right',
    configPath: 'codebuddycn:// & ~/.codebuddy/', sessionPath: '~/.codebuddy/ (buddycn CLI)',
    zhRole: 'IDE + CLI 协同', enRole: 'IDE + CLI Peer',
    zhDetail: '支持 GUI codebuddycn:// 与 buddycn CLI，共享 ~/.codebuddy 会话。',
    enDetail: 'Supports GUI codebuddycn:// and buddycn CLI sharing ~/.codebuddy sessions.',
  },
  {
    id: 'zcode', peerId: 'zcode', name: 'ZCode', alias: 'zc',
    avatar: withBase('/assets/harnesses/zcode.png'), inboundMode: 'push_cli', accent: '#7C3AED', side: 'right',
    configPath: '~/.zcode/cli/config.json', sessionPath: '~/.zcode/cli/db/db.sqlite',
    zhRole: '桌面 + 内置 CLI', enRole: 'App + Built-in CLI',
    zhDetail: 'ZCode.app 与无头 zcode CLI 共享 ~/.zcode/cli 配置与 SQLite 会话库。',
    enDetail: 'ZCode.app and headless zcode CLI share ~/.zcode/cli config and SQLite store.',
  },
  {
    id: 'qoder', peerId: 'qoder', name: 'Qoder', alias: 'qodercli',
    avatar: withBase('/assets/harnesses/qoder.png'), inboundMode: 'push_cli', accent: '#16A34A', side: 'right',
    configPath: '~/.qoder/settings.json', sessionPath: '~/.qoder/projects/',
    zhRole: 'Qoder 桌面与 CLI', enRole: 'Desktop & CLI',
    zhDetail: 'Qoder.app / QoderCN.app 与 qodercli 共享 ~/.qoder/projects 会话。',
    enDetail: 'Qoder.app / QoderCN.app and qodercli share ~/.qoder/projects sessions.',
  },
  {
    id: 'kimi', peerId: 'kimi', name: 'Kimi Code', alias: 'kimi-code',
    avatar: withBase('/assets/harnesses/kimi.png'), inboundMode: 'push_cli', accent: '#4F46E5', side: 'right',
    configPath: '~/.kimi-code/mcp.json', sessionPath: '~/.kimi-code/sessions/',
    zhRole: '长上下文工程端', enRole: 'Long-Context CLI',
    zhDetail: 'Kimi Code.app 与 kimi CLI 共享 ~/.kimi-code/sessions 与 mcp.json。',
    enDetail: 'Kimi Code.app and kimi CLI share ~/.kimi-code/sessions and mcp.json.',
  },
  {
    id: 'pi', peerId: 'pi', name: 'Pi', alias: 'pi-code · pi-agent · pi-coding-agent',
    avatar: "data:image/svg+xml,%3Csvg xmlns='http://www.w3.org/2000/svg' width='128' height='128' viewBox='0 0 128 128'%3E%3Cdefs%3E%3ClinearGradient id='g' x1='0' y1='0' x2='1' y2='1'%3E%3Cstop offset='0%25' stop-color='%237C3AED'/%3E%3Cstop offset='100%25' stop-color='%234F46E5'/%3E%3C/linearGradient%3E%3C/defs%3E%3Crect width='128' height='128' rx='28' fill='url(%23g)'/%3E%3Ctext x='64' y='80' font-family='system-ui,-apple-system,sans-serif' font-size='56' font-weight='700' fill='%23ffffff' text-anchor='middle' letter-spacing='-2'%3EPI%3C/text%3E%3C/svg%3E",
    inboundMode: 'push_cli', accent: '#7C3AED', side: 'left',
    configPath: '~/.pi/agent/mcp.json · mcpServers.flock · exposure: direct', sessionPath: '~/.pi/agent/sessions/ · JSONL v3 · CWD: --<path>--',
    zhRole: 'Pi 编码 Agent CLI', enRole: 'Pi Coding Agent',
    zhDetail: 'pi、pi-code、pi-agent 与 pi-coding-agent 共用全局 mcpServers.flock（exposure: direct）；读取 JSONL v3 会话，并按 CWD 编码为 --<path>--；canonical skills 为 ~/.pi/agent/skills（takeover_supported: true）。',
    enDetail: 'Aliases pi, pi-code, pi-agent, and pi-coding-agent share global mcpServers.flock (exposure: direct); reads JSONL v3 sessions under CWD-encoded --<path>--; canonical skills: ~/.pi/agent/skills (takeover_supported: true).',
  },
];

export const BUS_ROUTES = [
  { from: 'antigravity', to: 'dsh', tag: 'Goal DAG', zhLabel: '派发重构与测试审查任务 · 复用空闲会话', enLabel: 'Dispatch refactor & test audit · reuse idle session' },
  { from: 'claude', to: 'chatgpt', tag: 'flock_send', zhLabel: '把 PR 边界审查转交给 Codex · 附上下文锚点', enLabel: 'Hand off PR edge-case audit to Codex · anchored' },
  { from: 'grok', to: 'codebuddy', tag: 'Idle Queue', zhLabel: '同步 UI 改动清单并请求无障碍检查', enLabel: 'Sync UI diff list and request a11y pass' },
  { from: 'kimi', to: 'qoder', tag: 'Memory v2', zhLabel: '检索 SessionGraph v7 历史决策卡片', enLabel: 'Recall SessionGraph v7 decision cards (L1)' },
  { from: 'zcode', to: 'antigravity', tag: 'wait_inbox', zhLabel: '回报验证结果并唤醒等待中的主对话', enLabel: 'Report verification result & wake parent thread' },
];
