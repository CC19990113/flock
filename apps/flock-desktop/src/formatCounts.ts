import { fmt } from "./i18n";

export function countValue(value: number | undefined) {
  // Normalize negative zero before Intl.NumberFormat can display a minus sign.
  return value != null && Number.isFinite(value) && value >= 0 ? Math.max(0, value) : undefined;
}

// Only inflect English nouns immediately following their own numeric placeholder.
// Do this before interpolation so paths, titles and other supplied text stay intact.
export function formatCounts(template: string, values: Record<string, number | string>) {
  const singular = template.replace(
    /\{(\w+)\} (cards|entries|sessions|sources|workspaces|turns|tasks|results|tokens|chars|files|matches)\b/g,
    (phrase, key: string, noun: string) => {
      if (values[key] !== 1) return phrase;
      const word = noun === "entries" ? "entry" : noun === "matches" ? "match" : noun.slice(0, -1);
      return "{" + key + "} " + word;
    },
  );
  const safe = Object.fromEntries(Object.entries(values).map(([key, value]) =>
    [key, typeof value === "number" ? countValue(value) ?? "—" : value],
  ));
  return fmt(singular, safe);
}
