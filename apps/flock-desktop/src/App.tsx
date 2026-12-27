import { useSyncExternalStore } from "react";
import { AppShell } from "./app/AppShell";
import { useDesktopController } from "./app/controller";
import { features } from "./app/features";
import { getScopeId, subscribeScope } from "./runtime/scope";

function ScopedDesktop({ scopeId }: { scopeId: number }) {
  const model = useDesktopController(scopeId);
  return <AppShell model={model} workspace={features.shell} />;
}

export function App() {
  const scopeId = useSyncExternalStore(subscribeScope, getScopeId);
  return <ScopedDesktop key={scopeId} scopeId={scopeId} />;
}
