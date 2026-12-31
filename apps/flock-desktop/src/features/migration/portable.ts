import type { AppPreferences } from "../../preferences";

// uiStyle is normalized to a single skin on startup. It is not portable.
export const fields = [
  "theme", "locale", "density", "motion", "fontFamily", "monoFamily", "fontSize",
] as const;

export type Field = typeof fields[number];
type PortablePreferences = Pick<AppPreferences, Field>;

export interface Migration {
  format: "flock.desktop";
  version: 1;
  preferences: PortablePreferences;
  // Each selected workspace is represented by its ordinal, never a source path.
  collapsedWorkspaces: number;
}

export const maxWorkspaces = 50;
export const maxPackageBytes = 8192;

const options: { [K in Field]: readonly AppPreferences[K][] } = {
  theme: ["system", "dark", "light"],
  locale: ["system", "en", "zh-CN"],
  density: ["comfortable", "compact"],
  motion: ["system", "reduce"],
  fontFamily: ["system", "humanist", "serif", "mono"],
  monoFamily: ["sf_mono", "jetbrains", "fira", "menlo"],
  fontSize: ["sm", "md", "lg", "xl"],
};

function exactKeys(value: unknown, keys: readonly string[]): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value)
    && Object.keys(value).length === keys.length && keys.every(key => Object.hasOwn(value, key));
}

function validValues(preferences: Record<string, unknown>) {
  return fields.every(key => options[key].some(option => option === preferences[key]));
}

export function validateLocal(value: unknown): AppPreferences {
  if (!exactKeys(value, [...fields, "uiStyle"]) || !validValues(value)
    || !["instrument", "graphite", "ledger"].some(style => style === value.uiStyle)) {
    throw new Error("storage");
  }
  return value as unknown as AppPreferences;
}

export function validate(value: unknown): Migration {
  if (!exactKeys(value, ["format", "version", "preferences", "collapsedWorkspaces"])) {
    throw new Error("invalid");
  }
  const { preferences, collapsedWorkspaces } = value;
  if (value.format !== "flock.desktop" || value.version !== 1
    || typeof collapsedWorkspaces !== "number" || !Number.isInteger(collapsedWorkspaces)
    || collapsedWorkspaces < 0 || collapsedWorkspaces > maxWorkspaces
    || !exactKeys(preferences, fields)
    || !validValues(preferences)) {
    throw new Error("invalid");
  }
  return { format: value.format, version: value.version, collapsedWorkspaces,
    preferences: preferences as PortablePreferences };
}

export function exportMigration(local: AppPreferences, collapsedWorkspaces: number) {
  const { theme, locale, density, motion, fontFamily, monoFamily, fontSize } = local;
  return JSON.stringify(validate({
    format: "flock.desktop", version: 1,
    preferences: { theme, locale, density, motion, fontFamily, monoFamily, fontSize },
    collapsedWorkspaces,
  }), null, 2);
}

export function parseMigration(text: string): Migration {
  if (text.length > maxPackageBytes || new TextEncoder().encode(text).length > maxPackageBytes) {
    throw new Error("invalid");
  }
  try {
    return validate(JSON.parse(text));
  } catch {
    throw new Error("invalid");
  }
}

export async function readPackageFile(file: Pick<Blob, "size" | "arrayBuffer">) {
  if (file.size > maxPackageBytes) throw new Error("invalid");
  try {
    const bytes = await file.arrayBuffer();
    return parseMigration(new TextDecoder("utf-8", { fatal: true }).decode(bytes));
  } catch {
    throw new Error("invalid");
  }
}
