import type { Desktop } from "./desktop";
import { openMemory } from "./pr7Scenario";

export async function openMemorySettings(desktop: Desktop, width = 1440) {
  await openMemory(desktop, {}, width);
}
