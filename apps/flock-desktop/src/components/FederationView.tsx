import type { FC } from "react";
import { Cloud, Laptop, Settings2 } from "lucide-react";
import type { FederationStatusResponse, PeerProfile, PeerStatusSummary } from "../types";
import { CloudSetup } from "../features/federation/cloud/view";
import { WorkspaceStorage } from "../features/federation/storage/view";
import {
  Advanced, ConnectionSummary, FederationBoundary, HubDirectory, Invites, IrohModule,
  PairDiscovery, PairQueue, useFederation, type ReadyProps,
} from "../features/federation/pair/view";

interface FederationViewProps {
  online: boolean;
  status: FederationStatusResponse | null;
  peers?: PeerStatusSummary[];
  onSavePeer?: (profile: PeerProfile) => Promise<void>;
  onRefresh: (opts?: { checkUpdate?: boolean }) => Promise<void>;
}

// Keep the classic three-tab layout as the rollback entry. Both layouts share
// guarded mutations, the full pair queue and the provider-specific setup flows.
export const FederationView: FC<FederationViewProps> = props => (
  <FederationBoundary props={props}>{ready => <ClassicFederation {...ready} />}</FederationBoundary>
);

function ClassicFederation(props: ReadyProps) {
  const c = useFederation(props, true);
  const { f, section } = c;
  const pending = c.queue.filter(row => row.needsDecision).length;
  const tabs = [
    { value: "computers", label: f.tabComputers, icon: Laptop },
    { value: "cloud", label: f.tabCloudAi, icon: Cloud },
    { value: "advanced", label: f.tabAdvanced, icon: Settings2 },
  ] as const;
  return <>
    <div className="fed-header-strip">
      <div className="fed-subtabs" role="tablist" aria-label={f.tabComputers}>
        {tabs.map(({ value, label, icon: Icon }) => (
          <button key={value} type="button" role="tab" aria-selected={section === value}
            className={`fed-subtab-btn ${section === value ? "active" : ""}`}
            disabled={c.busy && section !== value} onClick={() => c.switchSection(value)}>
            <Icon size={13} aria-hidden />
            {label}
            {value === "computers" && pending > 0 && <span className="pill amber">{pending}</span>}
          </button>
        ))}
      </div>
      <ConnectionSummary c={c} />
    </div>
    {section === "computers" && <>
      <PairQueue c={c} />
      <Invites c={c} />
      <HubDirectory c={c} classic />
      <PairDiscovery c={c} />
      <IrohModule c={c} />
    </>}
    {section === "cloud" && <CloudSetup {...props} onBusyChange={c.setCloudBusy} />}
    {section === "advanced" && <>
      <Advanced c={c} />
      <WorkspaceStorage online={c.online} status={props.status} onRefresh={props.onRefresh} />
    </>}
  </>;
}
