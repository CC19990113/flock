import type { InboundMode } from "../../../types";

export interface RosterViewMessages {
  unsavedTitle: string;
  unsavedDescription: string;
  saveAndContinue: string;
  discardAndContinue: string;
  stayHere: string;
  docsLinkLabel: string;
  inboundMode: Record<InboundMode, string>;
}

const messages: Record<"en" | "zh-CN", RosterViewMessages> = {
  en: {
    unsavedTitle: "Unsaved peer changes",
    unsavedDescription: "This peer has local changes. Choose how to continue.",
    saveAndContinue: "Save and continue",
    discardAndContinue: "Discard and continue",
    stayHere: "Stay here",
    docsLinkLabel: "Harnesses & FAQ",
    inboundMode: {
      push_gui: "GUI push",
      push_cli: "CLI push",
      pull_inbox: "Inbox pull",
    },
  },
  "zh-CN": {
    unsavedTitle: "节点改动尚未保存",
    unsavedDescription: "当前节点有本地改动，请选择下一步操作。",
    saveAndContinue: "保存并继续",
    discardAndContinue: "放弃并继续",
    stayHere: "留在当前",
    docsLinkLabel: "接入与 FAQ",
    inboundMode: {
      push_gui: "GUI 推送",
      push_cli: "CLI 推送",
      pull_inbox: "收件箱拉取",
    },
  },
};

export function getRosterViewMessages(locale: string): RosterViewMessages {
  return locale.toLowerCase().startsWith("zh") ? messages["zh-CN"] : messages.en;
}

export function getRosterDocsOverviewUrl(locale: string): string {
  return locale.toLowerCase().startsWith("zh")
    ? "https://cc19990113.github.io/flock/docs/harnesses/overview/"
    : "https://cc19990113.github.io/flock/docs/en/harnesses/overview/";
}
