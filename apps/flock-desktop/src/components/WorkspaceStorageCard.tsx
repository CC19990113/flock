import { ProjectionStoragePanel } from "../features/federation/storage/view";

interface WorkspaceStorageCardProps {
  online: boolean;
  compact?: boolean;
}

/** Keep the original card and its parent-owned federation form on the fallback route. */
export function WorkspaceStorageCard({ online, compact = false }: WorkspaceStorageCardProps) {
  return (
    <div className="card">
      <ProjectionStoragePanel online={online} compact={compact} />
    </div>
  );
}
