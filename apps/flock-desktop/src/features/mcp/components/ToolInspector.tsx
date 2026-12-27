import { useCallback, useId, useState } from "react";
import { api } from "../../../api";
import { AsyncState, Button, CodeBlock, Dialog, Field } from "../../../components/ui";
import { fmt } from "../../../i18n";
import { usePreferences } from "../../../PreferencesContext";
import { useMcpRead } from "../model/useMcpRead";
import { mcpMessages } from "../messages";
import styles from "../mcp.module.css";

interface Props {
  server: string;
  online: boolean;
  onClose: () => void;
}

function ToolSchema({ server, tool, online }: Omit<Props, "onClose"> & { tool: string }) {
  const { t, resolvedLocale } = usePreferences();
  const invalid = mcpMessages[resolvedLocale].invalid;
  const load = useCallback(async () => {
    const response = await api.getMcpToolSchema({ server, tool });
    if (response?.server !== server || response.tool !== tool || !("inputSchema" in response) ||
        (response.description != null && typeof response.description !== "string")) throw new Error(invalid);
    return response;
  }, [server, tool, invalid]);
  const schema = useMcpRead(online, tool, load);

  return (
    <div className={styles.stack}>
      <strong>{tool}</strong>
      {(online || schema.data) && <AsyncState resource={schema}>
        {data => <>
          {data.description && <div>{data.description}</div>}
          <h3>{t.mcp.inspectorInputSchema}</h3>
          <CodeBlock code={JSON.stringify(data.inputSchema, null, 2)} language="JSON" />
        </>}
      </AsyncState>}
    </div>
  );
}

export function ToolInspector({ server, online, onClose }: Props) {
  const { t, resolvedLocale } = usePreferences();
  const invalid = mcpMessages[resolvedLocale].invalid;
  const id = useId();
  const [query, setQuery] = useState("");
  const [selected, select] = useState<string | null>(null);
  const load = useCallback(async (search: string) => {
    const response = await api.listMcpTools({ server, query: search || undefined });
    if (!Array.isArray(response?.tools) || !response.tools.every(item => item?.server === server &&
      typeof item.tool === "string" && (item.description == null || typeof item.description === "string"))) {
      throw new Error(invalid);
    }
    return response.tools;
  }, [server, invalid]);
  const tools = useMcpRead(online, query.trim(), load);
  const title = fmt(t.mcp.inspectorTitle, { id: server });

  return (
    <Dialog open title={title} onOpenChange={open => { if (!open) onClose(); }}
      footer={<Button onClick={onClose}>{t.mcp.close}</Button>}>
      <Field label={t.mcp.inspectorSearchPlaceholder} htmlFor={id}>
        <input type="search" value={query} disabled={!online} onChange={event => setQuery(event.target.value)} />
      </Field>
      {!online && <div role="status">{t.app.daemonOffline}</div>}
      {(online || tools.data) && <AsyncState resource={tools}>
        {items => {
          const current = items.find(item => item.tool === selected) ?? items[0];
          if (!current) return <div role="status">{t.mcp.inspectorEmptyTools}</div>;
          return (
            <div className={styles.columns}>
              <div className={styles.stack}>
                {items.map(item => (
                  <Button key={item.tool} aria-pressed={current.tool === item.tool}
                    variant={current.tool === item.tool ? "primary" : "default"} onClick={() => select(item.tool)}>
                    {item.tool}
                  </Button>
                ))}
              </div>
              <ToolSchema key={current.tool} server={server} tool={current.tool} online={online} />
            </div>
          );
        }}
      </AsyncState>}
    </Dialog>
  );
}
