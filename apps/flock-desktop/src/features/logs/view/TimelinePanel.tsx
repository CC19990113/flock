import { useEffect, useMemo, useReducer, useRef, useState } from "react";
import { RefreshCw, Trash2 } from "lucide-react";
import { api, isTauriEnv } from "../../../api";
import { usePreferences } from "../../../PreferencesContext";
import { createTimelineReader } from "../model/timeline";
import { VirtualLogList, type LogReadingAnchor } from "./VirtualLogList";
import styles from "./logs.module.css";

const sources = {
  command: ["Commands", "命令"],
  daemon: ["Daemon", "守护进程"],
  process: ["Processes", "子进程"],
  native: ["Desktop", "桌面原生层"],
  frontend: ["Frontend", "前端"],
};

interface Props {
  active: boolean;
  online: boolean;
  clearSignal: number;
}

export function TimelinePanel({ active, online, clearSignal }: Props) {
  const { resolvedLocale, t } = usePreferences();
  const zh = resolvedLocale === "zh-CN";
  const [source, setSource] = useState("");
  const [level, setLevel] = useState("");
  const [pid, setPid] = useState("");
  const [from, setFrom] = useState("");
  const [to, setTo] = useState("");
  const [search, setSearch] = useState("");
  const [query, setQuery] = useState("");
  const [selected, select] = useState<string | null>(null);
  const [confirm, setConfirm] = useState(false);
  const [, update] = useReducer(n => n + 1, 0);
  const anchor = useRef<LogReadingAnchor | null>(null);
  const lastClear = useRef(clearSignal);
  const available = active && (online || isTauriEnv());

  useEffect(() => {
    if (search.trim() === query) return;
    const timer = setTimeout(() => setQuery(search.trim()), 250);
    return () => clearTimeout(timer);
  }, [search, query]);

  const reader = useMemo(() => createTimelineReader(cursor => api.getTimeline({
    source: source || undefined, level: level || undefined,
    pid: pid ? Number(pid) : undefined, query: query || undefined,
    from_ms: from ? Date.parse(from) : undefined,
    to_ms: to ? Date.parse(to) + 59999 : undefined,
    ...cursor,
  }), update), [source, level, pid, query, from, to]);

  useEffect(() => {
    if (!clearSignal || lastClear.current === clearSignal) return;
    lastClear.current = clearSignal;
    reader.reset();
    if (available) void reader.refresh();
  }, [clearSignal, available, reader]);

  useEffect(() => {
    if (!available) return;
    void reader.refresh();
    const timer = setInterval(() => {
      if (!document.hidden) void reader.refresh();
    }, 2000);
    return () => {
      clearInterval(timer);
      reader.invalidate();
    };
  }, [reader, available]);

  useEffect(() => { setConfirm(false); }, [reader, active]);
  const { entries, busy, failed, hasMore, clearFailed } = reader.state;
  const rows = useMemo(() => entries.map(event => ({
    id: event.source + "-" + event.id, event,
  })), [entries]);
  if (!active) return null;
  const current = rows.find(row => row.id === selected) ?? rows[0];
  const detail = current?.event;
  const name = (key: string) => sources[key as keyof typeof sources]?.[zh ? 1 : 0] ?? key;
  const title = zh ? "时间线" : "Timeline";
  const searchLabel = zh ? "搜索消息、组件或关联 ID" : "Search message, component or ID";
  const clearLabel = zh ? "清空诊断日志" : "Clear diagnostics";
  const time = (value: number) => new Date(value).toLocaleString(resolvedLocale, {
    month: "2-digit", day: "2-digit", hour: "2-digit", minute: "2-digit", second: "2-digit",
    hour12: false, fractionalSecondDigits: 3,
  });

  return (
    <>
      <div className={styles.timelineFilters}>
        <input type="search" aria-label={searchLabel} placeholder={searchLabel} maxLength={256}
          value={search} onChange={e => setSearch(e.target.value)} />
        <select aria-label={t.logs.labelSource} value={source} onChange={e => setSource(e.target.value)}>
          <option value="">{zh ? "全部来源" : "All sources"}</option>
          {Object.keys(sources).map(key => <option key={key} value={key}>{name(key)}</option>)}
        </select>
        <select aria-label={zh ? "级别" : "Level"} value={level} onChange={e => setLevel(e.target.value)}>
          <option value="">{zh ? "全部级别" : "All levels"}</option>
          {["ERROR", "WARN", "INFO", "DEBUG", "TRACE"].map(key => <option key={key}>{key}</option>)}
        </select>
        <input type="text" inputMode="numeric" aria-label="PID" placeholder="PID" value={pid}
          onChange={e => {
            const value = e.target.value;
            if (/^\d{0,10}$/.test(value) && Number(value) <= 4294967295) setPid(value);
          }} />
        <label>{zh ? "从" : "From"}<input type="datetime-local" value={from} max={to}
          onChange={e => setFrom(e.target.value)} /></label>
        <label>{zh ? "至" : "To"}<input type="datetime-local" value={to} min={from}
          onChange={e => setTo(e.target.value)} /></label>
        {(source || level || pid || from || to || search) && (
          <button type="button" className={styles.filter} onClick={() => {
            setSource(""); setLevel(""); setPid(""); setFrom(""); setTo(""); setSearch(""); setQuery("");
          }}>{zh ? "重置" : "Reset"}</button>
        )}
      </div>
      <div className={styles.toolbar}>
        <div className={styles.meta}>
          <span className={styles.status} role="status">
            <span aria-hidden="true" className={styles.statusDot + (available && !failed ? " " + styles.statusOnline : "")} />
            {failed ? (zh ? "读取失败，正在重试" : "Read failed, retrying")
              : !available ? t.logs.offlineBadge
              : !online ? (zh ? "本地日志" : "Local logs") : t.logs.liveBadge}
          </span>
          <span>{zh ? "诊断日志保留 3 天，最多 8,192 条" : "Diagnostics · 3 days · up to 8,192 events"}</span>
          {clearFailed && <span role="alert">{zh ? "清空失败" : "Could not clear diagnostics"}</span>}
        </div>
        <div className={styles.actions}>
          <button type="button" className={styles.filter} disabled={!available || busy}
            aria-label={t.logs.refresh} title={t.logs.refresh} onClick={() => void reader.refresh()}>
            <RefreshCw size={14} />
          </button>
          {confirm ? (
            <div className={styles.confirm}>
              {zh ? "清空所有诊断记录？保留命令历史和日志文件。" : "Clear all diagnostics? Commands and log files will remain."}
              <button className="btn danger sm" type="button" disabled={!available} onClick={() => {
                setConfirm(false);
                void reader.clear(api.clearDiagnostics);
              }}>{t.logs.confirmClearYes}</button>
              <button className={styles.filter} type="button" onClick={() => setConfirm(false)}>{t.logs.cancel}</button>
            </div>
          ) : (
            <button type="button" className={styles.filter} disabled={!available} onClick={() => setConfirm(true)}>
              <Trash2 size={13} aria-hidden="true" /> {clearLabel}
            </button>
          )}
        </div>
      </div>
      <div className={styles.split}>
        <div className={styles.panel}>
          <VirtualLogList rows={rows} readingAnchorRef={anchor}
            selectedId={current?.id ?? null} onSelect={select}
            renderRow={({ event }, chosen) => (
              <div className={[styles.row, chosen && styles.rowActive,
                event.level === "ERROR" && styles.rowFailed].filter(Boolean).join(" ")}>
                <div className={styles.rowTop}>
                  <span className={styles.pill + (event.level === "ERROR" ? " " + styles.pillDanger : "")}>{event.level}</span>
                  <span>{name(event.source)}</span>
                  <time className={styles.rowTime}>{time(event.timestamp_ms)}</time>
                </div>
                <div className={styles.rowCommand}>{event.message}</div>
                <div className={styles.rowPreview}>{event.component} · PID {event.pid || "—"}</div>
              </div>
            )}
            empty={busy ? "…" : zh ? "没有匹配的日志" : "No matching events"}
            hasMore={hasMore} loadingMore={!available || busy} onLoadMore={() => void reader.older()}
            loadMoreLabel={zh ? "加载更早的记录" : "Load older events"} ariaLabel={title}
          />
        </div>
        <div className={styles.panel}>
          {!detail ? <div className={styles.empty}>{t.logs.selectHint}</div> : (
            <div className={styles.detail} key={current.id}>
              <div className={styles.detailInner}>
                <div className={styles.detailCommand}>{detail.component} · {detail.level}</div>
                <div className={styles.detailMeta}>
                  {[
                    [t.logs.labelTime, time(detail.timestamp_ms)],
                    [t.logs.labelSource, name(detail.source)],
                    ["PID", detail.pid || "—"],
                    [t.logs.labelExitCode, detail.exit_code ?? "—"],
                    [zh ? "事件 ID" : "Event ID", detail.id],
                    ...(detail.correlation ? [[zh ? "关联 ID" : "Correlation ID", detail.correlation]] : []),
                  ].map(([label, value]) => (
                    <div key={label} className={styles.detailItem}>
                      <span className={styles.detailLabel}>{label}</span>
                      <span className="mono break-all">{value}</span>
                    </div>
                  ))}
                </div>
                <pre className={styles.code}>{detail.message}</pre>
                {detail.error && <pre className={styles.code + " " + styles.codeError}>{detail.error}</pre>}
              </div>
            </div>
          )}
        </div>
      </div>
    </>
  );
}
