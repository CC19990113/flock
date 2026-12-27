import { useId } from "react";
import { History, Search, X } from "lucide-react";
import { Button, Field, IconButton, Segmented, SelectDropdown } from "../../../../components/ui";
import type { RemoteHubSummary } from "../../../../types";
import { useQueryMessages } from "./messages";
import type { QueryDraft, Workspace } from "./useQueryWorkspace";
import styles from "./query.module.css";

export function QueryBar({ workspace, remoteHubs = [], paths }: {
  workspace: Workspace;
  remoteHubs?: RemoteHubSummary[];
  paths: string[];
}) {
  const { draft, change, submit, online, state } = workspace;
  const { sg, m } = useQueryMessages();
  const id = useId();
  const sources = Object.entries(sg.sources).map(([value, label]) => ({ value, label }));
  const hubs = remoteHubs.filter(hub => hub.enabled).map(hub => ({
    value: hub.id, label: hub.display_name + (hub.peer_prefix ? " · " + hub.peer_prefix : ""),
  }));
  const nodes = [{ value: "local", label: sg.nodeLocal }, { value: "all", label: sg.nodeAll }, ...hubs];
  const pending = state.list.pending?.request.offset === 0;

  return (
    <form role="search" className={styles.stack} onSubmit={event => {
      event.preventDefault();
      if (!pending) submit();
    }}>
      <div className={styles.line}>
        <Field htmlFor={id} label={m.query}>
          <input type="search" value={draft.query} placeholder={sg.searchPlaceholder}
            onChange={event => change({ query: event.target.value })} />
        </Field>
        <IconButton aria-label={m.reset} variant="ghost" onClick={() => change(null)}>
          <X size={16} aria-hidden />
        </IconButton>
      </div>
      <Segmented<QueryDraft["mode"]> aria-label={sg.modeLabel} value={draft.mode}
        onValueChange={mode => change({ mode })} items={[
          { value: "recall", label: sg.modeRecall },
          { value: "search", label: sg.modeSearch },
        ]} />
      <div className={styles.meta}>{draft.mode === "recall" ? sg.modeRecallHint : sg.modeSearchHint}</div>
      <div className={styles.filters}>
        <Field htmlFor={id + "-node"} label={sg.nodeLabel}>
          <SelectDropdown value={draft.node} options={nodes} ariaLabel={sg.nodeLabel}
            placeholder={draft.node} onChange={node => change({ node })} />
        </Field>
        <Field htmlFor={id + "-source"} label={sg.sourceLabel}>
          <SelectDropdown value={draft.source ?? ""} ariaLabel={sg.sourceLabel}
            options={[{ value: "", label: sg.sourceAll }, ...sources]}
            onChange={source => change({ source })} />
        </Field>
        <Field htmlFor={id + "-workspace"} label={m.workspace}>
          <input type="text" list={id + "-paths"} value={draft.workspace ?? ""}
            placeholder={sg.workspacePlaceholder} onChange={event => change({ workspace: event.target.value })} />
        </Field>
        <datalist id={id + "-paths"}>{paths.map(path => <option key={path} value={path} />)}</datalist>
      </div>
      <Button type="submit" variant="primary" busy={pending} disabled={!online}>
        {draft.query.trim() ? <Search size={16} aria-hidden /> : <History size={16} aria-hidden />}
        {pending ? sg.searching : sg.searchBtn}
      </Button>
    </form>
  );
}
