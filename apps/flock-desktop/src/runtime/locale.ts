// Keep placeholder syntax in sync with i18n.fmt. Order and repetition may differ.
export function messageParams(template: string): string[] {
  return [...new Set(Array.from(template.matchAll(/\{(\w+)\}/g), (match) => match[1]))].sort();
}

export function assertMessageParity(zh: unknown, en: unknown, path = "messages"): void {
  if (typeof zh === "string" && typeof en === "string") {
    if (messageParams(zh).join() !== messageParams(en).join()) {
      throw new Error(`Message parameters differ at ${path}`);
    }
    return;
  }
  if (!zh || !en || typeof zh !== "object" || typeof en !== "object" ||
      Array.isArray(zh) !== Array.isArray(en)) {
    throw new Error(`Message keys or value types differ at ${path}`);
  }
  for (const key of new Set([...Object.keys(zh), ...Object.keys(en)])) {
    if (!Object.prototype.hasOwnProperty.call(zh, key) || !Object.prototype.hasOwnProperty.call(en, key)) {
      throw new Error(`Message key missing at ${path}.${key}`);
    }
    assertMessageParity(
      (zh as Record<string, unknown>)[key],
      (en as Record<string, unknown>)[key],
      `${path}.${key}`
    );
  }
}
