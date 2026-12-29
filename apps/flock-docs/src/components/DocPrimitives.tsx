'use client';

import React, { useState, Children, isValidElement, type ReactNode } from 'react';
import Link from 'next/link';
import { HARNESSES, withBase } from '@/lib/data';

export function Badge({ text, variant = 'note' }: { text: string; variant?: string }) {
  return <span className="dp-badge" data-variant={variant}>{text}</span>;
}

export function ToolBadge({ name, badge, gate }: { name: string; badge?: string; gate?: string }) {
  return (
    <div className="dp-tool-header">
      <code className="dp-tool-name">{name}</code>
      {badge && <span className="dp-badge" data-variant="note">{badge}</span>}
      {gate && <span className="dp-badge" data-variant="gate">{gate}</span>}
    </div>
  );
}

export function Aside({ type = 'note', title, children }: { type?: 'note' | 'tip' | 'caution' | 'danger'; title?: string; children: ReactNode }) {
  const defaultTitle = type === 'tip' ? 'TIP' : type === 'caution' ? 'CAUTION' : type === 'danger' ? 'DANGER' : 'NOTE';
  return (
    <div className="dp-aside" data-type={type}>
      <div className="dp-aside-title">{title || defaultTitle}</div>
      <div>{children}</div>
    </div>
  );
}

export function CardGrid({ children }: { stagger?: boolean; children: ReactNode }) {
  return <div className="dp-card-grid">{children}</div>;
}

export function Card({ title, children }: { title: string; icon?: string; children: ReactNode }) {
  return (
    <div className="dp-card">
      <div className="dp-card-title">{title}</div>
      <div className="dp-card-body">{children}</div>
    </div>
  );
}

export function LinkCard({ title, description, href }: { title: string; description?: string; href: string }) {
  const isExternal = /^https?:\/\//.test(href) || href.endsWith('.txt');
  if (isExternal) {
    return (
      <a className="dp-card" href={href.endsWith('.txt') ? withBase(href) : href}>
        <div className="dp-card-title">{title} →</div>
        {description && <div className="dp-card-body">{description}</div>}
      </a>
    );
  }
  return (
    <Link className="dp-card" href={href}>
      <div className="dp-card-title">{title} →</div>
      {description && <div className="dp-card-body">{description}</div>}
    </Link>
  );
}

export function Steps({ children }: { children: ReactNode }) {
  return <div className="dp-steps">{children}</div>;
}

export function TabItem({ label, children }: { label: string; icon?: string; children: ReactNode }) {
  return <div data-tab-label={label}>{children}</div>;
}

export function Tabs({ children }: { syncKey?: string; children: ReactNode }) {
  const items = Children.toArray(children).filter(isValidElement) as Array<
    React.ReactElement<{ label: string; children: ReactNode }>
  >;
  const [active, setActive] = useState(0);
  if (!items.length) return null;
  const current = items[Math.min(active, items.length - 1)];
  return (
    <div className="dp-tabs">
      <div className="dp-tab-bar" role="tablist">
        {items.map((item, i) => (
          <button
            key={item.props.label || i}
            type="button"
            role="tab"
            aria-selected={i === active}
            className={`dp-tab-btn ${i === active ? 'is-active' : ''}`}
            onClick={() => setActive(i)}
          >
            {item.props.label}
          </button>
        ))}
      </div>
      <div className="dp-tab-body">{current.props.children}</div>
    </div>
  );
}

export function HarnessMatrix({ locale = 'zh' }: { locale?: 'zh' | 'en' }) {
  const isEn = locale === 'en';
  return (
    <div className="dp-harness-grid not-prose">
      {HARNESSES.map((h) => (
        <div key={h.id} className="dp-harness-card">
          <div className="dp-harness-head">
            <img src={h.avatar} width={40} height={40} alt={h.name} className="dp-harness-avatar" />
            <div className="dp-harness-title">
              <strong>{h.name}</strong>
              <span>{isEn ? h.enRole : h.zhRole}</span>
            </div>
            <span className={`dp-mode-pill ${h.inboundMode === 'push_gui' ? 'is-gui' : 'is-cli'}`}>
              {h.inboundMode}
            </span>
          </div>
          <p className="dp-harness-desc">{isEn ? h.enDetail : h.zhDetail}</p>
          <dl className="dp-harness-meta">
            <div>
              <dt>peer_id</dt>
              <dd>
                <code>{h.peerId}</code>
                {h.alias && (
                  <>
                    {' '}
                    <span className="dp-alias">({isEn ? 'alias' : '别名'}: <code>{h.alias}</code>)</span>
                  </>
                )}
              </dd>
            </div>
            <div>
              <dt>{isEn ? 'Config' : '配置'}</dt>
              <dd><code>{h.configPath}</code></dd>
            </div>
            <div>
              <dt>{isEn ? 'Sessions' : '会话'}</dt>
              <dd><code>{h.sessionPath}</code></dd>
            </div>
          </dl>
        </div>
      ))}
    </div>
  );
}
