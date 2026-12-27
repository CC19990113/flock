import { mkdir, writeFile } from "node:fs/promises";
import { dirname, join } from "node:path";

export const sessionId = "2be56411-6928-425a-a64c-05b092271d33";
export const title = "Library inventory review";
export const keyword = "marigold";
export const filename = "inventory.ts";
export const rawMarker = "Arrange shelves alphabetically";

export function transcriptPath(home: string) {
  return join(home, "claude", "projects", "library", sessionId + ".jsonl");
}

// Claude projects are ingested by the normal scanner. Keep the anchor in the
// middle, with enough text after it to overflow the default Inspector budget.
export async function seedTranscript(home: string) {
  const cwd = join(home, "library");
  await mkdir(dirname(transcriptPath(home)), { recursive: true });
  await mkdir(cwd);
  const lines: string[] = [];
  const start = Date.now() - 60_000;
  function add(type: "user" | "assistant", content: unknown) {
    const timestamp = new Date(start + lines.length * 1000).toISOString();
    lines.push(JSON.stringify({ type, sessionId, cwd, timestamp, message: { role: type, content } }));
  }
  for (let turn = 1; turn <= 15; turn++) {
    const prompt = turn === 1 ? title : turn === 8 ? `Locate the ${keyword} collection` : `Check shelf ${turn}`;
    add("user", prompt);
    if (turn === 8) {
      add("assistant", [{
        type: "tool_use", id: "shelf-review", name: "Write",
        input: { file_path: join(cwd, filename), content: `// ${rawMarker}\n`.repeat(12) },
      }]);
      add("user", [{ type: "tool_result", tool_use_id: "shelf-review", content: "File written" }]);
    }
    const detail = turn >= 8 && turn <= 12 ? "Verified the catalog entry. ".repeat(110) : "";
    add("assistant", [{ type: "text", text: `Shelf ${turn} checked. ${detail}` }]);
  }
  await writeFile(transcriptPath(home), lines.join("\n") + "\n");
}
