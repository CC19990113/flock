import { sessionState, updatedAt } from "./agents";
import { messages, type Locale } from "./messages";
import type { Project } from "./model";

interface AgentProps {
  project: Project;
  locale: Locale;
  now: number;
  stale: boolean;
}

export function ProjectAgents({ project, locale, now, stale }: AgentProps) {
  const t = messages[locale];
  const clock = new Intl.DateTimeFormat(locale, { dateStyle: "short", timeStyle: "short" });
  return (
    <section className="space-y-2">
      <h3 className="font-semibold">{t.agents}</h3>
      <p className="text-xs text-muted-foreground">{project.agents.length ? t.sessionAge : t.noAgents}</p>
      {project.agents.map(agent => {
        const availability = agent.online == null ? "unknown" : agent.online ? "online" : "offline";
        return (
          <article key={agent.peerId} className="space-y-2 rounded-xl border border-border bg-card p-4">
            <header className="flex flex-wrap items-center gap-2">
              <h4 className="font-medium">{agent.name}</h4>
              {agent.peerId !== agent.name && <span className="font-mono text-xs">{agent.peerId}</span>}
              <span className="text-xs text-muted-foreground">{t.states[availability]}</span>
            </header>
            {agent.worktrees.length > 0 && (
              <p className="text-xs text-muted-foreground">{agent.worktrees.map(w => w.record.name || w.record.id).join(" · ")}</p>
            )}
            {!agent.sessions.length && <p className="text-xs text-muted-foreground">{t.noSessions}</p>}
            {agent.sessions.map(({ sessionId, session, worktrees }) => {
              const state = sessionState(session, agent.online, now, stale);
              const time = session && updatedAt(session);
              return (
                <div key={sessionId} className="flex flex-wrap items-baseline justify-between gap-2 border-t border-border pt-2 text-xs">
                  <div className="space-y-1">
                    {session?.title && <p>{session.title}</p>}
                    <p className="select-text font-mono">{sessionId}</p>
                    <p className="text-muted-foreground">{worktrees.map(w => w.record.path).join(" · ")}</p>
                  </div>
                  <div className="inline-flex flex-wrap items-center gap-2">
                    {time != null && time > 0 && time <= 8.64e15 && <time className="text-muted-foreground"
                      dateTime={new Date(time).toISOString()}>{clock.format(time)}</time>}
                    <span className="rounded-md bg-secondary px-2 py-1 font-medium text-secondary-foreground">
                      {t.states[state] ?? t.unknown}
                    </span>
                  </div>
                </div>
              );
            })}
          </article>
        );
      })}
    </section>
  );
}
