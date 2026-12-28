import type { SessionGraphSourceProgress } from "../../../../types";

type Source = Pick<SessionGraphSourceProgress, "source" | "processed" | "discovered">;
type Box = { x: number; y: number; width: number; height: number };
const GAP = 8;
const STROKE = 2;
const PADDING = 10;
const CORE_RADIUS = 82;
const segmenter = typeof Intl.Segmenter === "function"
  ? new Intl.Segmenter(undefined, { granularity: "grapheme" }) : null;

function fitText(text: string, size: number, max: number) {
  let width = 0;
  let label = "";
  // Older webviews still iterate complete Unicode code points.
  for (const part of segmenter?.segment(text) ?? text) {
    const segment = typeof part === "string" ? part : part.segment;
    const index = label.length;
    // Count a whole emoji cluster as one glyph. Leave room for the ellipsis
    // before adding a non-final glyph so a truncation can never spill out.
    const units = /^[\x20-\x7e]$/.test(segment)
      ? /[MW@%&]/.test(segment) ? 1 : 0.65
      : /\p{Extended_Pictographic}/u.test(segment) ? 1.25 : 1.05;
    const next = width + units * size;
    if (next + (index + segment.length < text.length ? size : 0) > max) {
      return { text: label + "…", width: width + size };
    }
    width = next;
    label += segment;
  }
  return { text: label, width };
}

function intersects(a: Box, b: Box) {
  return Math.abs(a.x - b.x) < (a.width + b.width) / 2 + GAP + STROKE &&
    Math.abs(a.y - b.y) < (a.height + b.height) / 2 + GAP + STROKE;
}

/** All coordinates are relative to the hub, shared by the SVG and particle canvas. */
export function computeOrbitLayout(
  sources: readonly Source[],
  labelFor: (source: string) => string = source => source,
  numbered = false,
) {
  const compact = sources.length > 8;
  const inner = compact ? Math.min(8, Math.floor(sources.length * 0.4)) : sources.length;
  const nodes = sources.map(({ source, processed, discovered }, i) => {
    const count = processed + "/" + discovered;
    const label = fitText(labelFor(source), compact ? 9.5 : 10.5, compact ? 96 : 112);
    const counter = fitText(count, compact ? 8.2 : 9, compact ? 96 : 112);
    const width = Math.ceil(Math.max(label.width, counter.width)) + (compact ? 36 : 42);
    return {
      x: 0, y: 0, ring: i < inner ? 0 : 1,
      width: numbered ? 26 : Math.max(compact ? 88 : 110, width),
      height: numbered ? 26 : compact ? 32 : 38,
      label: label.text, countText: counter.text, title: source + " · " + count,
    };
  });
  const rings: { rx: number; ry: number }[] = [];
  const placed: Box[] = [{ x: 0, y: 0, width: CORE_RADIUS * 2, height: CORE_RADIUS * 2 }];
  for (const group of [nodes.slice(0, inner), nodes.slice(inner)]) {
    if (!group.length) continue;
    const previous = rings.at(-1);
    let rx = previous ? previous.rx + (numbered ? 54 : 106) : 186;
    let ry = previous ? previous.ry + 52 : 112;
    // The inner ring stays fixed while the outer one clears it. Distinct
    // angles separate monotonically within a ring as its radii grow.
    for (;;) {
      group.forEach((node, index) => {
        const angle = 2 * Math.PI * (index + (previous ? 0.5 : 0)) / group.length - Math.PI / 2;
        node.x = Math.round(rx * Math.cos(angle));
        node.y = Math.round(ry * Math.sin(angle));
      });
      if (!group.some((node, i) => placed.some(other => intersects(node, other)) ||
        group.some((other, j) => j < i && intersects(node, other)))) break;
      rx = Math.ceil(rx * 1.06);
      ry = Math.ceil(ry * 1.06);
    }
    rings.push({ rx, ry });
    placed.push(...group);
  }
  // Include the ellipse extrema even when an odd node count misses an axis.
  let halfWidth = Math.max(CORE_RADIUS, rings.at(-1)?.rx ?? 0);
  let halfHeight = Math.max(CORE_RADIUS, rings.at(-1)?.ry ?? 0);
  for (const node of nodes) {
    halfWidth = Math.max(halfWidth, Math.abs(node.x) + node.width / 2);
    halfHeight = Math.max(halfHeight, Math.abs(node.y) + node.height / 2);
  }
  const width = 2 * (halfWidth + PADDING + STROKE / 2);
  const height = 2 * (halfHeight + PADDING + STROKE / 2);
  const viewBox = [-width / 2, -height / 2, width, height].join(" ");
  return { nodes, rings, width, height, viewBox, compact };
}
