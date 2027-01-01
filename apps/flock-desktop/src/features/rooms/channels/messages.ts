const messages = {
  en: {
    channels: "Room channels",
    main: "Main",
    open: "Open channel",
    choose: "Select at least two room members",
    confirm: "Open",
    unavailable: "Channel members are unavailable. This channel is read-only.",
    count: (n: number) => `${n} ${n === 1 ? "message" : "messages"}`,
  },
  zh: {
    channels: "房间频道",
    main: "主频道",
    open: "打开频道",
    choose: "请至少选择两位房间成员",
    confirm: "打开",
    unavailable: "无法确认频道成员，此频道暂时只读。",
    count: (n: number) => `${n} 条消息`,
  },
};

export function getChannelMessages(locale: string) {
  return locale.startsWith("zh") ? messages.zh : messages.en;
}
