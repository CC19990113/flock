'use client';

import React, { useEffect, useState } from 'react';
import { HARNESSES, BUS_ROUTES, withBase } from '@/lib/data';

export function BusDiagram({ locale }: { locale: 'zh' | 'en' }) {
  const isEn = locale === 'en';
  const leftNodes = HARNESSES.filter((h) => h.side === 'left');
  const rightNodes = HARNESSES.filter((h) => h.side === 'right');
  const nodeY = (index: number, count: number) => (index + 0.5) * 540 / count;
  const [routeIdx, setRouteIdx] = useState(0);
  const [focusedId, setFocusedId] = useState<string | null>(null);

  useEffect(() => {
    if (focusedId || window.matchMedia('(prefers-reduced-motion: reduce)').matches) return;
    const id = window.setInterval(() => {
      setRouteIdx((i) => (i + 1) % BUS_ROUTES.length);
    }, 3400);
    return () => window.clearInterval(id);
  }, [focusedId]);

  const activeRoute = BUS_ROUTES[routeIdx];
  const activeIds = focusedId ? [focusedId] : [activeRoute.from, activeRoute.to];
  const focusedHarness = focusedId ? HARNESSES.find((h) => h.id === focusedId) : null;
  const fromH = HARNESSES.find((h) => h.id === activeRoute.from)!;
  const toH = HARNESSES.find((h) => h.id === activeRoute.to)!;

  return (
    <div className="bus-stage" onMouseLeave={() => setFocusedId(null)}>
      <div className="bus-top">
        <span className="bus-pill"><span className="fb-live-dot" />{isEn ? 'ROUTING DEMO · 10 HARNESSES' : '路由演示 · 10 个客户端'}</span>
        <span style={{ fontSize: 12.5, color: 'var(--ink-3)' }}>{isEn ? 'Select a client to see its routing details' : '选择客户端查看路由和入站模式'}</span>
      </div>

      <div className="bus-canvas">
        <svg className="bus-svg" viewBox="0 0 1000 540" preserveAspectRatio="none" aria-hidden="true">
          {leftNodes.map((h, i) => {
            const d = `M 232 ${nodeY(i, leftNodes.length)} C 350 ${nodeY(i, leftNodes.length)}, 365 270, 444 270`;
            return (
              <g key={h.id} className={`bus-edge-group ${activeIds.includes(h.id) ? 'is-active' : ''}`}>
                <path className="bus-edge-base" d={d} />
                <path className="bus-edge-flow" d={d} />
                <circle className="bus-packet" r="4"><animateMotion dur={`${2.6 + (i % 3) * 0.45}s`} repeatCount="indefinite" path={d} begin={`${i * 0.5}s`} /></circle>
              </g>
            );
          })}
          {rightNodes.map((h, i) => {
            const d = `M 556 270 C 635 270, 650 ${nodeY(i, rightNodes.length)}, 768 ${nodeY(i, rightNodes.length)}`;
            return (
              <g key={h.id} className={`bus-edge-group ${activeIds.includes(h.id) ? 'is-active' : ''}`}>
                <path className="bus-edge-base" d={d} />
                <path className="bus-edge-flow" d={d} />
                <circle className="bus-packet" r="4"><animateMotion dur={`${2.5 + (i % 3) * 0.5}s`} repeatCount="indefinite" path={d} begin={`${0.3 + i * 0.45}s`} /></circle>
              </g>
            );
          })}
        </svg>

        <div className="bus-col">
          {leftNodes.map((h) => (
            <button key={h.id} type="button" aria-pressed={focusedId === h.id} className={`bus-node ${activeIds.includes(h.id) ? 'is-active' : ''}`} onMouseEnter={() => setFocusedId(h.id)} onFocus={() => setFocusedId(h.id)} onClick={() => setFocusedId(h.id)}>
              <span className="bus-avatar-frame"><img src={h.avatar} width={40} height={40} alt="" /><span className="bus-node-dot" /></span>
              <span className="bus-node-copy"><strong>{h.name}</strong><small>{isEn ? h.enRole : h.zhRole}</small></span>
            </button>
          ))}
        </div>

        <div className="bus-hub-wrap">
          <div className="bus-hub-ring r1" />
          <div className="bus-hub-ring r2" />
          <div className="bus-hub"><img src={withBase('/assets/logo.png')} width={46} height={46} alt="Flock" /><span className="bus-hub-name">flockd</span><span className="bus-hub-sub">LOCAL BUS</span></div>
        </div>

        <div className="bus-col">
          {rightNodes.map((h) => (
            <button key={h.id} type="button" aria-pressed={focusedId === h.id} className={`bus-node ${activeIds.includes(h.id) ? 'is-active' : ''}`} onMouseEnter={() => setFocusedId(h.id)} onFocus={() => setFocusedId(h.id)} onClick={() => setFocusedId(h.id)}>
              <span className="bus-avatar-frame"><img src={h.avatar} width={40} height={40} alt="" /><span className="bus-node-dot" /></span>
              <span className="bus-node-copy"><strong>{h.name}</strong><small>{isEn ? h.enRole : h.zhRole}</small></span>
            </button>
          ))}
        </div>
      </div>

      <div className="bus-telemetry">
        {focusedHarness ? (
          <>
            <span className="bus-mini-peer">
              <img src={focusedHarness.avatar} width={22} height={22} alt="" />
              <strong>{focusedHarness.name}</strong>
              <span style={{ fontFamily: 'var(--mono)', fontSize: 12, color: 'var(--ink-3)' }}>· peer: {focusedHarness.peerId}{focusedHarness.alias ? ` (${focusedHarness.alias})` : ''}</span>
            </span>
            <span className="bus-caption">{isEn ? focusedHarness.enDetail : focusedHarness.zhDetail}</span>
            <span className="bus-tag">{focusedHarness.inboundMode}</span>
          </>
        ) : (
          <>
            <span style={{ display: 'inline-flex', alignItems: 'center', gap: 8, flexWrap: 'wrap' }}>
              <span className="bus-mini-peer"><img src={fromH.avatar} width={22} height={22} alt="" /><strong>{fromH.name}</strong></span>
              <span style={{ fontFamily: 'var(--mono)', fontSize: 11.5, color: 'var(--accent)', fontWeight: 600 }}>→ flockd →</span>
              <span className="bus-mini-peer"><img src={toH.avatar} width={22} height={22} alt="" /><strong>{toH.name}</strong></span>
            </span>
            <span className="bus-caption">{isEn ? activeRoute.enLabel : activeRoute.zhLabel}</span>
            <span className="bus-tag">{activeRoute.tag}</span>
          </>
        )}
      </div>
    </div>
  );
}
