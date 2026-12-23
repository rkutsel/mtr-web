/** Human-friendly formatting helpers. Pure and locale-independent unless noted. */

const DASH = "–";

/** Milliseconds with precision that scales with magnitude: 0.42 ms, 12.3 ms, 148 ms. */
export function formatMs(ms: number | null | undefined): string {
  if (ms === null || ms === undefined || Number.isNaN(ms)) return DASH;
  const abs = Math.abs(ms);
  if (abs < 1) return `${ms.toFixed(2)} ms`;
  if (abs < 100) return `${ms.toFixed(1)} ms`;
  if (abs < 10_000) return `${Math.round(ms)} ms`;
  return `${(ms / 1000).toFixed(1)} s`;
}

/**
 * Decimals for a column of millisecond cells: one, or two only when every value is below 1 ms
 * (LAN hops), so a column never mixes precisions and the digits line up.
 */
export function msColumnDecimals(values: readonly (number | null | undefined)[]): 1 | 2 {
  const present = values.filter((v): v is number => typeof v === "number" && !Number.isNaN(v));
  return present.length > 0 && present.every((v) => Math.abs(v) < 1) ? 2 : 1;
}

/** A millisecond table cell at a fixed precision; the unit lives in the column header, e.g. "Avg (ms)". */
export function formatMsCell(ms: number | null | undefined, decimals: 1 | 2 = 1): string {
  if (ms === null || ms === undefined || Number.isNaN(ms)) return DASH;
  return ms.toFixed(decimals);
}

/** Fewer replies than this make spread statistics (stdev, best, avg, worst) meaningless. */
export const MIN_SAMPLE = 2;

export const LOW_SAMPLE_TITLE = "Low sample: needs at least 2 replies";

export function isLowSample(recv: number): boolean {
  return recv < MIN_SAMPLE;
}

/** Loss percentage: `0%`, `2.5%`, `100%`. */
export function formatPct(pct: number | null | undefined): string {
  if (pct === null || pct === undefined || Number.isNaN(pct)) return DASH;
  if (pct === 0) return "0%";
  if (pct < 10) return `${pct.toFixed(1)}%`;
  return `${Math.round(pct)}%`;
}

export function formatAsn(asn: number | null | undefined): string {
  return asn === null || asn === undefined || asn === 0 ? DASH : `AS${asn}`;
}

export function formatAsPath(path: readonly number[]): string {
  return path.length === 0 ? DASH : path.map((a) => `AS${a}`).join(" → ");
}

/** First characters of a path hash, enough to tell paths apart in the UI. */
export function shortHash(hash: string | null | undefined): string {
  return hash ? hash.slice(0, 8) : DASH;
}

export function formatInterval(seconds: number): string {
  if (seconds % 3600 === 0) return `${seconds / 3600}h`;
  if (seconds % 60 === 0) return `${seconds / 60}m`;
  return `${seconds}s`;
}

/** Compact duration: `45s`, `12m`, `3h 5m`, `2d 4h`. */
export function formatDuration(totalSeconds: number): string {
  const s = Math.max(0, Math.round(totalSeconds));
  if (s < 60) return `${s}s`;
  const m = Math.floor(s / 60);
  if (m < 60) return `${m}m`;
  const h = Math.floor(m / 60);
  if (h < 24) return m % 60 ? `${h}h ${m % 60}m` : `${h}h`;
  const d = Math.floor(h / 24);
  return h % 24 ? `${d}d ${h % 24}h` : `${d}d`;
}

/** Relative time such as `just now`, `5m ago`, `in 2h`. `now` is injectable for tests. */
export function formatRelative(iso: string | null | undefined, now: number = Date.now()): string {
  if (!iso) return "never";
  const t = Date.parse(iso);
  if (Number.isNaN(t)) return DASH;
  const diff = Math.round((now - t) / 1000);
  const abs = Math.abs(diff);
  if (abs < 5) return "just now";
  const text = formatDuration(abs).split(" ")[0];
  return diff >= 0 ? `${text} ago` : `in ${text}`;
}

/** Absolute timestamp for tooltips, in the given (default local) time zone. */
export function formatAbsolute(iso: string | null | undefined, timeZone?: string): string {
  if (!iso) return DASH;
  const t = Date.parse(iso);
  if (Number.isNaN(t)) return DASH;
  return new Intl.DateTimeFormat("en-GB", {
    year: "numeric",
    month: "short",
    day: "2-digit",
    hour: "2-digit",
    minute: "2-digit",
    second: "2-digit",
    hour12: false,
    timeZone,
    timeZoneName: "short",
  }).format(new Date(t));
}

/** Short clock label for chart axes and timelines. */
export function formatClock(epochMs: number, withDate = false, timeZone?: string): string {
  const d = new Date(epochMs);
  const time = new Intl.DateTimeFormat("en-GB", { hour: "2-digit", minute: "2-digit", hour12: false, timeZone }).format(d);
  if (!withDate) return time;
  const date = new Intl.DateTimeFormat("en-GB", { month: "short", day: "numeric", timeZone }).format(d);
  return `${date} ${time}`;
}

export function pluralize(n: number, one: string, many = `${one}s`): string {
  return `${n} ${n === 1 ? one : many}`;
}

/** Days until `iso`; negative when already past. */
export function daysUntil(iso: string, now: number = Date.now()): number {
  return Math.floor((Date.parse(iso) - now) / 86_400_000);
}

export const EMPTY = DASH;
