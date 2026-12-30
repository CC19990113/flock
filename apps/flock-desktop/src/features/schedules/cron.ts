import type { ResolvedLocale } from "../../preferences";
import type { ScheduleTrigger } from "../../types";
import { scheduleMessages, withCount } from "./messages";

export const cronPresets = [
  "*/15 * * * *", "0 * * * *", "0 9 * * 1-5", "0 9 * * *", "0 18 * * *", "0 9 * * 1",
] as const;

const ranges = [[0, 59], [0, 23], [1, 31], [1, 12], [0, 7]] as const;

function parseCron(expr: string) {
  const fields = expr.trim().split(/\s+/);
  if (fields.length !== ranges.length) return null;
  const sets: Set<number>[] = [];
  for (const [index, field] of fields.entries()) {
    const [min, max] = ranges[index];
    const values = new Set<number>();
    for (const term of field.split(",")) {
      const match = /^(\*|\d+)(?:-(\d+))?(?:\/(\d+))?$/.exec(term);
      if (!match) return null;
      const [, start, end, step] = match;
      if (start === "*" && end) return null;
      if (start !== "*" && step && !end) return null;
      const low = start === "*" ? min : Number(start);
      const high = start === "*" ? max : Number(end ?? start);
      const stride = Number(step ?? 1);
      if (low < min || high > max || low > high || !Number.isSafeInteger(stride) || stride < 1) return null;
      for (let n = low; n <= high; n += stride) values.add(n);
    }
    sets.push(values);
  }
  if (sets[4].has(7)) sets[4].add(0);
  return { sets, fields };
}

export function isValidCron(expr: string) {
  return parseCron(expr) !== null;
}

export function isValidTimezone(zone: string) {
  return /^(?:local|UTC|[+-](?:[01]\d|2[0-3]):[0-5]\d)$/.test(zone);
}

export function formatCron(expr: string, locale: ResolvedLocale) {
  const parsed = parseCron(expr);
  if (!parsed) return expr;
  const t = scheduleMessages[locale];
  const [minute, hour, day, month, weekday] = parsed.fields;
  if (day === "*" && month === "*") {
    if (hour === "*" && weekday === "*") {
      if (minute === "0") return t.hour;
      if (minute === "*") return t.minute;
      if (/^\*\/\d+$/.test(minute)) {
        const n = Number(minute.slice(2));
        if (60 % n === 0) return n === 1 ? t.minute : withCount(t.minutes, n);
      }
    }
    if (/^\d+$/.test(hour) && /^\d+$/.test(minute)) {
      const time = hour.padStart(2, "0") + ":" + minute.padStart(2, "0");
      const label = weekday === "*" ? t.daily : weekday === "1-5" ? t.weekdays : weekday === "1" ? t.monday : null;
      if (label) return label.replace("{time}", time);
    }
  }
  return parsed.fields.flatMap((value, i) => value === "*" ? [] : [t.fields[i] + " " + value]).join(" · ");
}

// Skip whole days before scanning matching minutes. Eight years covers the leap
// day gap across a non-leap century and bounds impossible dates like Feb 31.
export function nextRunPreview(trigger: ScheduleTrigger, fromMs: number): number | null {
  if (trigger.kind === "once") return trigger.run_at_ms > fromMs ? trigger.run_at_ms : null;
  if (trigger.kind === "interval") {
    return Number.isSafeInteger(trigger.every_secs) && trigger.every_secs >= 10
      ? fromMs + trigger.every_secs * 1000 : null;
  }
  const zone = trigger.timezone ?? "local";
  const parsed = parseCron(trigger.expr);
  if (!parsed || !isValidTimezone(zone)) return null;
  const [minutes, hours, days, months, weekdays] = parsed.sets;
  const local = zone === "local";
  const offset = local || zone === "UTC" ? 0 : (zone[0] === "-" ? -1 : 1) *
    (Number(zone.slice(1, 3)) * 60 + Number(zone.slice(4))) * 60_000;
  const start = (Math.floor(fromMs / 60_000) + 1) * 60_000 + offset;
  const date = new Date(start);
  if (local) date.setHours(0, 0, 0, 0);
  else date.setUTCHours(0, 0, 0, 0);
  for (let i = 0; i <= 8 * 366; i++) {
    const midnight = date.getTime();
    const month = (local ? date.getMonth() : date.getUTCMonth()) + 1;
    const dom = days.has(local ? date.getDate() : date.getUTCDate());
    const dow = weekdays.has(local ? date.getDay() : date.getUTCDay());
    const dayMatches = parsed.fields[2] === "*" || parsed.fields[4] === "*" ? dom && dow : dom || dow;
    if (local) {
      date.setDate(date.getDate() + 1);
      date.setHours(0, 0, 0, 0);
    } else date.setUTCDate(date.getUTCDate() + 1);
    if (!months.has(month) || !dayMatches) continue;
    // Walk real minutes so local daylight-saving gaps and repeats are respected.
    for (let ms = Math.max(start, midnight); ms < date.getTime(); ms += 60_000) {
      const time = new Date(ms);
      if (hours.has(local ? time.getHours() : time.getUTCHours()) &&
          minutes.has(local ? time.getMinutes() : time.getUTCMinutes())) return ms - offset;
    }
  }
  return null;
}
