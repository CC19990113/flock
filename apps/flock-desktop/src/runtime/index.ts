import { createContext, useContext } from "react";
import type { Desktop } from "../contracts/desktop";

export type {
  Desktop, Navigate, NavTab, Resource, RouteTarget, Unsubscribe, WsListener,
} from "../contracts/desktop";
export type { LegacyOverlayProps, LegacyPageProps } from "../contracts/legacy";
export type { WsUiEvent } from "../types";
export { navigate, subscribeWs } from "./scope";
export { WS_EVENT_TYPES } from "./decode";
export { useViewState } from "./viewState";
export { createResourceStore } from "./resource";
export { assertMessageParity, messageParams } from "./locale";

const DesktopContext = createContext<Desktop | null>(null);
export const DesktopProvider = DesktopContext.Provider;

export function useDesktop(): Desktop {
  const desktop = useContext(DesktopContext);
  if (!desktop) throw new Error("useDesktop requires DesktopProvider");
  return desktop;
}
