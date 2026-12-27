import { fmt } from "./i18n";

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
  return fmt(singular, values);
}
