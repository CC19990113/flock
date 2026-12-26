import type { SessionGraphProgressPayload } from "../../../../src/types";

const parsing = {
  run_id: "synthetic-run",
  phase: "parsing",
  processed_sessions: 2,
  total_sessions: 4,
  entries_indexed: 15,
  elapsed_ms: 300,
  per_source: [],
  recent_items: [],
} satisfies SessionGraphProgressPayload;

const writing = { ...parsing, phase: "writing", processed_sessions: 4 };
export const active = { syncing: true, progress: parsing };
export const foreground = { foreground: true, visible: true, reducedMotion: false };

export const stages = [
  {
    name: "discovery has only a running count of sessions",
    progress: { ...parsing, phase: "discovering", processed_sessions: 0 },
    value: null,
  },
  { name: "parsing starts", progress: { ...parsing, processed_sessions: 0 }, value: 8 },
  { name: "half parsed", progress: parsing, value: 50 },
  { name: "all parsed", progress: { ...parsing, processed_sessions: 4 }, value: 91 },
  { name: "writing starts", progress: { ...writing, phase_progress: 0 }, value: 92 },
  { name: "half written", progress: { ...writing, phase_progress: 50 }, value: 96 },
  { name: "awaiting commit", progress: { ...writing, phase_progress: 100 }, value: 99 },
  {
    name: "writing with no pending parses has its own percentage",
    progress: { ...writing, total_sessions: 0, processed_sessions: 0, phase_progress: 30 },
    value: 94,
  },
];

export const indeterminate = [
  { name: "missing session total", progress: { phase: "parsing", processed_sessions: 2 } },
  { name: "zero total", progress: { ...parsing, total_sessions: 0 } },
  { name: "negative total", progress: { ...parsing, total_sessions: -1 } },
  { name: "non-finite total", progress: { ...parsing, total_sessions: Infinity } },
  { name: "missing processed count", progress: { phase: "parsing", total_sessions: 4 } },
  { name: "invalid processed count", progress: { ...parsing, processed_sessions: NaN } },
  { name: "processed exceeds total", progress: { ...parsing, processed_sessions: 5 } },
  { name: "no write percentage", progress: writing },
  { name: "invalid write percentage", progress: { ...writing, phase_progress: NaN } },
  { name: "out-of-range write percentage", progress: { ...writing, phase_progress: 101 } },
  { name: "unrecognized phase", progress: { ...parsing, phase: "future-phase" } },
];

export const terminal = [
  {
    name: "completed with no sessions",
    progress: { ...writing, phase: "done", processed_sessions: 0, total_sessions: 0 },
    expected: { phase: "done", value: 100, error: null },
  },
  {
    name: "write failed after reporting 100 percent",
    progress: { ...writing, phase: "error", phase_progress: 100, error: "commit failed" },
    expected: { phase: "error", value: null, error: "commit failed" },
  },
  {
    name: "error phase without details",
    progress: { ...parsing, phase: "error" },
    expected: { phase: "error", value: null, error: null },
  },
  {
    name: "explicit error with a stale phase",
    progress: { ...parsing, error: "read failed" },
    expected: { phase: "error", value: null, error: "read failed" },
  },
];

export const viewChanges = [
  { view: foreground, animate: true },
  { view: { ...foreground, foreground: false }, animate: false },
  { view: { ...foreground, foreground: false, reducedMotion: true }, animate: false },
  { view: { ...foreground, reducedMotion: true }, animate: false },
  { view: foreground, animate: true },
  { view: { ...foreground, visible: false }, animate: false },
  { view: foreground, animate: true },
];

const background = { ...foreground, foreground: false };
const committing = { syncing: true, progress: { ...writing, phase_progress: 50 } };
export const backgroundSync = [
  { snapshot: active, view: foreground, phase: "parsing", value: 50, animate: true },
  { snapshot: active, view: background, phase: "parsing", value: 50, animate: false },
  { snapshot: committing, view: background, phase: "writing", value: 96, animate: false },
  { snapshot: committing, view: foreground, phase: "writing", value: 96, animate: true },
];
