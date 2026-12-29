import type { ResolvedLocale } from "../../preferences";

interface Topic {
  title: string;
  summary: string;
  points: [label: string, detail: string][];
}

interface GuideMessages {
  close: string;
  unknown: string;
  exitHint: string;
  replay: string;
  zeroInterferenceBadge: string;
  docsFaqLabel: string;
  steps: [Topic, Topic, Topic, Topic, Topic];
}

export function onboardingFaqUrl(locale: ResolvedLocale) {
  return locale === "zh-CN"
    ? "https://cc19990113.github.io/flock/docs/getting-started/faq/"
    : "https://cc19990113.github.io/flock/docs/en/getting-started/faq/";
}

export const onboardingMessages = {
  en: {
    unknown: "Unknown",
    close: "Close and resume later",
    exitHint: "Close to resume here. Skip to stop automatic prompts.",
    replay: "You can reopen the guide from Settings at any time.",
    zeroInterferenceBadge: "Auto-backup · Zero-Interference · One-click rollback",
    docsFaqLabel: "Docs & FAQ",
    steps: [
      {
        title: "Welcome to Flock",
        summary: "Connect your AI coding tools and follow their work in one place.",
        points: [
          ["Connect tools", "Choose which tools can communicate and review their permissions."],
          ["Follow the work", "Watch replies arrive in rooms and check which tasks need your approval."],
          ["Find past decisions", "Search conversations across tools and open the surrounding messages."],
        ],
      },
      {
        title: "Connect a tool on this computer",
        summary: "Start with an installed desktop app or command line tool.",
        points: [
          ["Harnesses", "Preview the MCP and hook changes for your tool before applying them."],
          ["Roster", "Choose who can call each peer and whether they can start or reuse a session."],
          ["Delivery queue", "If a peer is busy, check pending messages in the title bar."],
        ],
      },
      {
        title: "Follow a conversation or a goal",
        summary: "Use rooms to inspect live activity and goals to track work across tasks.",
        points: [
          ["Live rooms", "Select a message to inspect replies, tool calls and delivery status."],
          ["Goals", "Check dependencies and review tasks waiting for human approval."],
          ["Pause deliveries", "Use Pause in the title bar to suspend automatic delivery across peers."],
        ],
      },
      {
        title: "Find a session and manage shared tools",
        summary: "Search past work, then check which tools and skills each peer can use.",
        points: [
          ["Session history", "Search by text or file and open a result to see its context."],
          ["MCP", "Inspect servers and choose which connected tools can use them."],
          ["Skills", "Compare installed skills and review conflicts before syncing changes."],
        ],
      },
      {
        title: "Connect another computer",
        summary: "Use Federation when your tools run on different computers.",
        points: [
          ["Pair computers", "Open the pairing guide and confirm the other computer before accepting."],
          ["Choose a connection", "Use the local network or set up the optional Iroh module for remote access."],
          ["Identify peers", "A prefix such as win: or mac: tells you which computer hosts a peer."],
        ],
      },
    ],
  },
  "zh-CN": {
    unknown: "未知",
    close: "关闭，稍后继续",
    exitHint: "关闭后可从本步继续。跳过后将不再自动弹出。",
    replay: "你可以随时在「设置」中重新打开引导。",
    zeroInterferenceBadge: "自动备份 · 零干扰 · 随时一键回滚",
    docsFaqLabel: "文档与 FAQ",
    steps: [
      {
        title: "欢迎使用 Flock",
        summary: "把 AI 编码工具连接起来，在同一处查看它们的协作进度。",
        points: [
          ["连接工具", "选择参与协作的工具，检查各自的调用权限。"],
          ["跟进工作", "在房间中查看实时回复，找出等待你审批的任务。"],
          ["查找历史决策", "跨工具检索会话，打开命中消息查看上下文。"],
        ],
      },
      {
        title: "接入本机工具",
        summary: "从已安装的桌面应用或命令行工具开始。",
        points: [
          ["接入管理", "先预览所选工具的 MCP 和钩子配置变更，确认后再应用。"],
          ["节点名录", "设置谁可以调用节点，以及能否新建或复用会话。"],
          ["投递队列", "节点忙碌时，可以从顶栏查看等待投递的消息。"],
        ],
      },
      {
        title: "跟进对话和目标",
        summary: "在房间里观察实时协作，在目标页查看多项任务的进度。",
        points: [
          ["实时房间", "选择消息，查看回复、工具调用和投递状态。"],
          ["长期目标", "检查任务依赖，处理等待人工审批的事项。"],
          ["暂停投递", "在顶栏暂停节点间的自动投递，需要时再恢复。"],
        ],
      },
      {
        title: "查找会话，管理共享工具",
        summary: "回顾之前的工作，查看各节点可以使用的工具和技能。",
        points: [
          ["跨端历史检索", "通过关键词或文件查找会话，打开结果查看上下文。"],
          ["MCP", "检查服务器配置，选择哪些已接入的工具可以使用它们。"],
          ["Skills", "比较各端安装的技能，同步前先检查冲突。"],
        ],
      },
      {
        title: "连接另一台电脑",
        summary: "当工具分布在不同电脑上时，可以通过「跨机互联」让它们协作。",
        points: [
          ["设备配对", "打开配对指南，接受请求前先核对对方设备。"],
          ["选择连接方式", "可使用局域网，跨公网连接时可按需配置 Iroh 模块。"],
          ["识别节点", "通过 win: 或 mac: 等前缀辨认节点所在的电脑。"],
        ],
      },
    ],
  },
} satisfies Record<ResolvedLocale, GuideMessages>;
