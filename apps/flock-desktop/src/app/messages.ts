export const readMessages = {
  "zh-CN": {
    stale: "部分数据读取失败，已显示的数据可能已过期。",
    rooms: "房间", messages: "消息", sessions: "会话", deliveries: "交付",
    goals: "目标", federation: "联邦", harnesses: "接入",
  },
  en: {
    stale: "Some data could not be loaded. Displayed data may be out of date.",
    rooms: "Rooms", messages: "Messages", sessions: "Sessions", deliveries: "Deliveries",
    goals: "Goals", federation: "Federation", harnesses: "Harnesses",
  },
};

export type ReadKey = Exclude<keyof typeof readMessages.en, "stale">;
