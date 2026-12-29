'use client';

import React, { useRef, useState } from 'react';
import { useRouter } from 'next/navigation';

export function LiquidSlider({ href, label, doneLabel }: { href: string; label: string; doneLabel: string }) {
  const router = useRouter();
  const trackRef = useRef<HTMLDivElement | null>(null);
  const thumbRef = useRef<HTMLDivElement | null>(null);
  const [progress, setProgress] = useState(0);
  const [x, setX] = useState(0);
  const [dragging, setDragging] = useState(false);
  const [done, setDone] = useState(false);
  const startXRef = useRef(0);
  const curXRef = useRef(0);

  const maxTravel = () => {
    const t = trackRef.current;
    const h = thumbRef.current;
    if (!t || !h) return 300;
    return Math.max(1, t.clientWidth - h.offsetWidth - 12);
  };

  const applyHero = (p: number) => {
    document.querySelectorAll<HTMLElement>('[data-hero-react]').forEach((el) => {
      el.style.transform = `scale(${(1 - p * 0.03).toFixed(4)}) translateY(${(-p * 6).toFixed(1)}px)`;
      el.style.filter = `blur(${(p * 2).toFixed(2)}px)`;
      el.style.opacity = String((1 - p * 0.25).toFixed(3));
    });
  };

  const update = (nextX: number) => {
    const max = maxTravel();
    const clamped = Math.max(0, Math.min(max, nextX));
    curXRef.current = clamped;
    const p = clamped / max;
    setX(clamped);
    setProgress(p);
    applyHero(p);
  };

  const finish = () => {
    if (done) return;
    setDone(true);
    setDragging(false);
    update(maxTravel());
    window.setTimeout(() => {
      applyHero(0);
      router.push(href);
    }, 240);
  };

  return (
    <div className="lg-slider-wrap">
      <div
        ref={trackRef}
        className={`lg-slider ${dragging ? 'is-dragging' : ''} ${done ? 'is-done' : ''}`}
        role="slider"
        tabIndex={0}
        aria-label={label}
        aria-valuemin={0}
        aria-valuemax={100}
        aria-valuenow={Math.round(progress * 100)}
        style={{
          ['--slide-x' as string]: `${x.toFixed(1)}px`,
          ['--slide-progress' as string]: progress.toFixed(3),
        }}
        onPointerDown={(e) => {
          if (done) return;
          setDragging(true);
          e.currentTarget.setPointerCapture(e.pointerId);
          startXRef.current = e.clientX - curXRef.current;
        }}
        onPointerMove={(e) => {
          if (!dragging || done) return;
          update(e.clientX - startXRef.current);
        }}
        onPointerUp={() => {
          if (!dragging || done) return;
          setDragging(false);
          if (curXRef.current / maxTravel() >= 0.78) finish();
          else update(0);
        }}
        onPointerCancel={() => {
          setDragging(false);
          update(0);
        }}
        onKeyDown={(e) => {
          if (e.key === 'Enter' || e.key === ' ' || e.key === 'End') {
            e.preventDefault();
            finish();
          }
        }}
      >
        <div className="lg-track-fill" aria-hidden="true" />
        <span className="lg-slider-label">{done ? doneLabel : label}</span>
        <div ref={thumbRef} className="lg-thumb" aria-hidden="true">
          {done ? '✓' : '→'}
        </div>
      </div>
    </div>
  );
}
