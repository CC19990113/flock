import React, { useLayoutEffect, useRef } from "react";

interface SessionGraphRingParticlesProps {
  pct: number;
  isDone: boolean;
  isError: boolean;
  active?: boolean;
  viewWidth?: number;
  viewHeight?: number;
  className?: string;
}

type Rgb = [number, number, number];

interface OrbitalMote {
  angle: number;
  angularVel: number;
  radiusOffset: number;
  wobbleAmp: number;
  wobbleFreq: number;
  phase: number;
  size: number;
  baseAlpha: number;
  colorIdx: number;
}

interface SparkParticle {
  angle: number;
  radius: number;
  vAngle: number;
  vRadius: number;
  life: number;
  maxLife: number;
  size: number;
  colorIdx: number;
  bright: boolean;
}

interface AmbientDust {
  angle: number;
  radius: number;
  speed: number;
  driftAngle: number;
  life: number;
  maxLife: number;
  size: number;
  colorIdx: number;
}

function parseCssColor(raw: string, fallback: Rgb): Rgb {
  const s = raw.trim();
  if (!s) return fallback;
  if (s.startsWith("#")) {
    const hex = s.slice(1);
    if (hex.length === 3) {
      const r = parseInt(hex[0] + hex[0], 16);
      const g = parseInt(hex[1] + hex[1], 16);
      const b = parseInt(hex[2] + hex[2], 16);
      if (!Number.isNaN(r + g + b)) return [r, g, b];
    } else if (hex.length >= 6) {
      const r = parseInt(hex.slice(0, 2), 16);
      const g = parseInt(hex.slice(2, 4), 16);
      const b = parseInt(hex.slice(4, 6), 16);
      if (!Number.isNaN(r + g + b)) return [r, g, b];
    }
  }
  const m = s.match(/rgba?\(\s*([\d.]+)\s*,\s*([\d.]+)\s*,\s*([\d.]+)/i);
  if (m) {
    return [Number(m[1]), Number(m[2]), Number(m[3])];
  }
  return fallback;
}

function createMotes(count: number): OrbitalMote[] {
  return Array.from({ length: count }, (_, i) => ({
    angle: (i / count) * Math.PI * 2 + Math.random() * 0.25,
    angularVel: (0.38 + Math.random() * 0.58) * (i % 5 === 0 ? -0.65 : 1),
    radiusOffset: -1.5 + Math.random() * 9.5,
    wobbleAmp: 0.9 + Math.random() * 2.2,
    wobbleFreq: 1.4 + Math.random() * 2.1,
    phase: Math.random() * Math.PI * 2,
    size: 0.95 + Math.random() * 1.45,
    baseAlpha: 0.35 + Math.random() * 0.55,
    colorIdx: i % 3,
  }));
}

export const SessionGraphRingParticles: React.FC<SessionGraphRingParticlesProps> = ({
  pct,
  isDone,
  isError,
  active = true,
  viewWidth = 520,
  viewHeight = 240,
  className = "sg-orbit-canvas",
}) => {
  const canvasRef = useRef<HTMLCanvasElement | null>(null);
  const targetPctRef = useRef(pct);
  const running = active && !isDone && !isError;

  useLayoutEffect(() => {
    targetPctRef.current = pct;
  }, [pct]);

  useLayoutEffect(() => {
    if (!running) return;
    const canvas = canvasRef.current;
    if (!canvas) return;
    const ctx = canvas.getContext("2d");
    if (!ctx) return;

    let width = 0;
    let height = 0;
    let stopped = false;
    let dpr = 1;
    let resolutionDpr = 0;
    let rafId: number | null = null;
    let lastTime = performance.now();
    let resolution: MediaQueryList | undefined;

    const resize = () => {
      if (stopped) return;
      const ratio = window.devicePixelRatio;
      const nextDpr = Number.isFinite(ratio) && ratio > 0 ? ratio : 1;
      if (resolutionDpr !== nextDpr) {
        resolution?.removeEventListener?.("change", resize);
        resolutionDpr = nextDpr;
        dpr = Math.min(3, nextDpr);
        resolution = window.matchMedia?.(`(resolution: ${resolutionDpr}dppx)`);
        resolution?.addEventListener?.("change", resize);
      }
      const rect = canvas.getBoundingClientRect();
      width = rect.width;
      height = rect.height;
      if (![width, height, viewWidth, viewHeight].every(value => Number.isFinite(value) && value > 0)) {
        if (rafId !== null) window.cancelAnimationFrame(rafId);
        rafId = null;
        return;
      }
      const nextW = Math.max(1, Math.round(width * dpr));
      const nextH = Math.max(1, Math.round(height * dpr));
      if (canvas.width !== nextW) canvas.width = nextW;
      if (canvas.height !== nextH) canvas.height = nextH;
      if (rafId === null) {
        lastTime = performance.now();
        rafId = window.requestAnimationFrame(tick);
      }
    };

    let isDark = document.documentElement.dataset.theme !== "light";
    let palette: [Rgb, Rgb, Rgb] = [
      [99, 102, 241],
      [16, 185, 129],
      [56, 189, 248],
    ];

    const refreshPalette = () => {
      const style = getComputedStyle(document.documentElement);
      isDark = document.documentElement.dataset.theme !== "light";
      const accent = parseCssColor(
        style.getPropertyValue("--accent"),
        isDark ? [129, 140, 248] : [37, 99, 235]
      );
      const green = parseCssColor(
        style.getPropertyValue("--green"),
        isDark ? [52, 211, 153] : [5, 150, 105]
      );
      const teal = parseCssColor(
        style.getPropertyValue("--teal"),
        isDark ? [45, 212, 191] : [13, 148, 136]
      );
      palette = [accent, green, teal];
    };

    refreshPalette();
    const themeObserver = new MutationObserver(refreshPalette);
    themeObserver.observe(document.documentElement, {
      attributes: true,
      attributeFilter: ["data-theme", "data-ui-style"],
    });

    const motes = createMotes(24);
    const sparks: SparkParticle[] = [];
    const dust: AmbientDust[] = [];

    let displayedPct = targetPctRef.current;
    let sparkSpawnAccum = 0;
    let dustSpawnAccum = 0;


    const tick = (now: number) => {
      if (stopped) return;
      const dt = Math.min(0.05, Math.max(0.004, (now - lastTime) / 1000));
      lastTime = now;

      if (width > 0 && height > 0) {
        ctx.setTransform(dpr, 0, 0, dpr, 0, 0);
        ctx.clearRect(0, 0, width, height);

        const scale = Math.min(width / viewWidth, height / viewHeight);
        const cx = width * 0.5;
        const cy = height * 0.5;
        const ringR = 40 * scale;
        const minSafeR = 37 * scale;

        displayedPct += (targetPctRef.current - displayedPct) * Math.min(1, dt * 8.5);
        const progressAngle = (Math.max(0, Math.min(100, displayedPct)) / 100) * Math.PI * 2;
        const tipAngle = -Math.PI / 2 + progressAngle;

        ctx.save();
        ctx.globalCompositeOperation = isDark ? "lighter" : "source-over";

        const t = now / 1000;

        // 1. Orbital perimeter motes (strictly outside text inner area)
        for (let i = 0; i < motes.length; i++) {
          const m = motes[i];
          m.angle += m.angularVel * dt;
          const radialOffset =
            (m.radiusOffset + Math.sin(t * m.wobbleFreq + m.phase) * m.wobbleAmp) * scale;
          const r = Math.max(minSafeR, ringR + radialOffset);
          const px = cx + Math.cos(m.angle) * r;
          const py = cy + Math.sin(m.angle) * r;

          // Highlight motes along active progress arc
          const normAngle = (m.angle + Math.PI / 2 + Math.PI * 4) % (Math.PI * 2);
          const onArc = normAngle <= progressAngle + 0.15;
          const twinkle = 0.65 + 0.35 * Math.sin(t * 3.1 + m.phase);
          const alpha =
            m.baseAlpha *
            twinkle *
            (onArc ? 1 : 0.42) *
            (isDark ? 0.92 : 0.72);

          const [cr, cg, cb] = palette[m.colorIdx];
          const rad = m.size * scale;

          ctx.beginPath();
          ctx.arc(px, py, rad * 2.1, 0, Math.PI * 2);
          ctx.fillStyle = `rgba(${cr}, ${cg}, ${cb}, ${(alpha * 0.22).toFixed(3)})`;
          ctx.fill();

          ctx.beginPath();
          ctx.arc(px, py, rad, 0, Math.PI * 2);
          ctx.fillStyle = `rgba(${cr}, ${cg}, ${cb}, ${alpha.toFixed(3)})`;
          ctx.fill();
        }

        // 2. Ambient outward energy dust while syncing
        {
          dustSpawnAccum += dt * 14;
          while (dustSpawnAccum >= 1 && dust.length < 18) {
            dustSpawnAccum -= 1;
            const a = Math.random() * Math.PI * 2;
            dust.push({
              angle: a,
              radius: 41 + Math.random() * 4,
              speed: 10 + Math.random() * 14,
              driftAngle: (Math.random() - 0.5) * 0.45,
              life: 0,
              maxLife: 1.0 + Math.random() * 0.8,
              size: 0.85 + Math.random() * 1.15,
              colorIdx: Math.floor(Math.random() * 3),
            });
          }
        }

        for (let i = dust.length - 1; i >= 0; i--) {
          const d = dust[i];
          d.life += dt;
          if (d.life >= d.maxLife) {
            dust.splice(i, 1);
            continue;
          }
          d.radius += d.speed * dt;
          d.angle += d.driftAngle * dt;
          const progress = d.life / d.maxLife;
          const fade = Math.sin(progress * Math.PI) * (isDark ? 0.55 : 0.42);
          const r = Math.max(minSafeR, d.radius * scale);
          const px = cx + Math.cos(d.angle) * r;
          const py = cy + Math.sin(d.angle) * r;
          const [cr, cg, cb] = palette[d.colorIdx];

          ctx.beginPath();
          ctx.arc(px, py, d.size * scale, 0, Math.PI * 2);
          ctx.fillStyle = `rgba(${cr}, ${cg}, ${cb}, ${fade.toFixed(3)})`;
          ctx.fill();
        }

        // 3. Arc-tip comet sparks & luminous head
        if (displayedPct > 1) {
          sparkSpawnAccum += dt * 42;
          while (sparkSpawnAccum >= 1 && sparks.length < 44) {
            sparkSpawnAccum -= 1;
            sparks.push({
              angle: tipAngle + (Math.random() - 0.5) * 0.12,
              radius: 39.5 + (Math.random() - 0.5) * 2.4,
              vAngle: -0.65 - Math.random() * 1.05,
              vRadius: 6 + Math.random() * 16,
              life: 0,
              maxLife: 0.42 + Math.random() * 0.42,
              size: 1.0 + Math.random() * 1.5,
              colorIdx: Math.random() > 0.35 ? 0 : 1,
              bright: Math.random() > 0.4,
            });
          }

          const tipX = cx + Math.cos(tipAngle) * ringR;
          const tipY = cy + Math.sin(tipAngle) * ringR;
          const [ar, ag, ab] = palette[0];
          const glowR = 11 * scale;
          const grad = ctx.createRadialGradient(tipX, tipY, 0, tipX, tipY, glowR);
          grad.addColorStop(0, `rgba(255, 255, 255, ${isDark ? 0.92 : 0.72})`);
          grad.addColorStop(0.35, `rgba(${ar}, ${ag}, ${ab}, ${isDark ? 0.75 : 0.58})`);
          grad.addColorStop(1, `rgba(${ar}, ${ag}, ${ab}, 0)`);
          ctx.beginPath();
          ctx.arc(tipX, tipY, glowR, 0, Math.PI * 2);
          ctx.fillStyle = grad;
          ctx.fill();

          ctx.beginPath();
          ctx.arc(tipX, tipY, 2.6 * scale, 0, Math.PI * 2);
          ctx.fillStyle = isDark ? "rgba(255,255,255,0.95)" : `rgba(${ar},${ag},${ab},0.95)`;
          ctx.fill();
        }

        // 4. Update and draw arc-tip sparks
        for (let i = sparks.length - 1; i >= 0; i--) {
          const s = sparks[i];
          s.life += dt;
          if (s.life >= s.maxLife) {
            sparks.splice(i, 1);
            continue;
          }
          s.angle += s.vAngle * dt;
          s.radius += s.vRadius * dt;
          s.vAngle *= Math.pow(0.28, dt);
          s.vRadius *= Math.pow(0.22, dt);

          const p = s.life / s.maxLife;
          const alpha = (1 - p) * (1 - p) * (isDark ? 0.95 : 0.78);
          const r = Math.max(minSafeR, s.radius * scale);
          const px = cx + Math.cos(s.angle) * r;
          const py = cy + Math.sin(s.angle) * r;
          const [cr, cg, cb] = palette[s.colorIdx];
          const rad = s.size * (1 - p * 0.45) * scale;

          ctx.beginPath();
          ctx.arc(px, py, rad * 1.9, 0, Math.PI * 2);
          ctx.fillStyle = `rgba(${cr}, ${cg}, ${cb}, ${(alpha * 0.28).toFixed(3)})`;
          ctx.fill();

          ctx.beginPath();
          ctx.arc(px, py, rad, 0, Math.PI * 2);
          ctx.fillStyle =
            s.bright && isDark
              ? `rgba(255, 255, 255, ${(alpha * 0.9).toFixed(3)})`
              : `rgba(${cr}, ${cg}, ${cb}, ${alpha.toFixed(3)})`;
          ctx.fill();
        }

        ctx.restore();
      }

      rafId = window.requestAnimationFrame(tick);
    };

    const ro = typeof ResizeObserver === "function" ? new ResizeObserver(resize) : null;
    ro?.observe(canvas);
    window.addEventListener("resize", resize);
    resize();
    return () => {
      stopped = true;
      if (rafId !== null) window.cancelAnimationFrame(rafId);
      window.removeEventListener("resize", resize);
      resolution?.removeEventListener?.("change", resize);
      ro?.disconnect();
      themeObserver.disconnect();
    };
  }, [running, viewWidth, viewHeight]);

  return running ? <canvas ref={canvasRef} className={className} aria-hidden="true" /> : null;
};
