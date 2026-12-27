import { describe, expect, it } from "vitest";
import { computeOrbitLayout } from "../../../../src/features/sessiongraph/sync/model/orbit";

const names = ["MWide".repeat(90), "星轨".repeat(90), "👩‍🚀".repeat(90)];
describe("centered source orbit", () => {
  it.each([1, 6, 8, 9, 10, 12, 15, 20])("clears every node, stroke and the core for %i sources", count => {
    for (const extreme of [false, true]) {
      const sources = Array.from({ length: count }, (_, i) => ({
        source: (extreme ? names[i % names.length] : "source-") + i,
        processed: extreme ? 12345678 : i, discovered: extreme ? 98765432 : 15,
      }));
      for (const numbered of [false, true]) {
        const { nodes, viewBox, rings, width, height } = computeOrbitLayout(sources, undefined, numbered);
        expect(nodes).toHaveLength(count);
        expect(rings).toHaveLength(count > 8 ? 2 : 1);
        expect(new Set(nodes.map(n => n.ring)).size).toBe(rings.length);
        expect(viewBox.split(" ").map(Number)).toEqual([-width / 2, -height / 2, width, height]);
        const boxes = [{ x: 0, y: 0, width: 164, height: 164 }, ...nodes];
        boxes.forEach((a, i) => {
          // Two pixels of stroke (one on each edge), ten of outside padding.
          expect(Math.abs(a.x) + a.width / 2 + 1 + 10).toBeLessThanOrEqual(width / 2);
          expect(Math.abs(a.y) + a.height / 2 + 1 + 10).toBeLessThanOrEqual(height / 2);
          for (const b of boxes.slice(0, i)) {
            const dx = Math.abs(a.x - b.x) - (a.width + b.width) / 2 - 2;
            const dy = Math.abs(a.y - b.y) - (a.height + b.height) / 2 - 2;
            expect(Math.max(dx, dy)).toBeGreaterThanOrEqual(8);
          }
        });
        nodes.forEach((node, i) => {
          const { rx, ry } = rings[node.ring];
          expect((node.x / rx) ** 2 + (node.y / ry) ** 2).toBeCloseTo(1, 1);
          if (extreme) {
            expect(node.label).toMatch(/…$/u);
            if (i % 3 === 2) expect(node.label).toMatch(/^(👩‍🚀)+…$/u);
            expect(node.title).toBe(sources[i].source + " · 12345678/98765432");
            expect(node.countText).toBe("12345678/98765432");
          }
        });
      }
    }
  });
});
