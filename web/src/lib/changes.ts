/** Route-change presentation logic: kind metadata, grouping, stepping, descriptions. */
import type { ChangeKind, PathInfo, RouteChange } from "../api/types";
import { formatMs } from "./format";

export type ChangeGroup = "hop" | "as" | "rtt" | "reach";

export type KindMeta = {
  kind: ChangeKind;
  label: string;
  group: ChangeGroup;
  /** CSS custom property holding the colour (defined in index.css). */
  cssVar: string;
  /** Tailwind-free class used for coloured dots/badges. */
  tone: "hop" | "as" | "rtt-bad" | "rtt-good" | "down" | "up";
};

export const KIND_META: Record<ChangeKind, KindMeta> = {
  ip_path: { kind: "ip_path", label: "Hop change", group: "hop", cssVar: "--kind-hop", tone: "hop" },
  as_path: { kind: "as_path", label: "AS change", group: "as", cssVar: "--kind-as", tone: "as" },
  rtt_degradation: { kind: "rtt_degradation", label: "RTT degraded", group: "rtt", cssVar: "--kind-rtt-bad", tone: "rtt-bad" },
  rtt_recovery: { kind: "rtt_recovery", label: "RTT recovered", group: "rtt", cssVar: "--kind-rtt-good", tone: "rtt-good" },
  unreachable: { kind: "unreachable", label: "Unreachable", group: "reach", cssVar: "--kind-down", tone: "down" },
  reachable: { kind: "reachable", label: "Reachable", group: "reach", cssVar: "--kind-up", tone: "up" },
};

/** Label and colour of a kind. A newer server may have stored kinds this UI does not know. */
export function kindMeta(kind: string): Pick<KindMeta, "label" | "cssVar"> {
  if (Object.hasOwn(KIND_META, kind)) return KIND_META[kind as ChangeKind];
  const words = kind.replaceAll("_", " ").trim();
  return { label: words ? words.charAt(0).toUpperCase() + words.slice(1) : "Other change", cssVar: "--text-muted" };
}

export const ALL_KINDS: ChangeKind[] = [
  "ip_path",
  "as_path",
  "rtt_degradation",
  "rtt_recovery",
  "unreachable",
  "reachable",
];

export function isPathChange(kind: ChangeKind): boolean {
  return kind === "ip_path" || kind === "as_path";
}

export function atMs(change: Pick<RouteChange, "at">): number {
  return Date.parse(change.at);
}

/** Oldest first, ties broken by id for a stable order. */
export function sortAscending<T extends Pick<RouteChange, "at" | "id">>(changes: readonly T[]): T[] {
  return [...changes].sort((a, b) => atMs(a) - atMs(b) || a.id.localeCompare(b.id));
}

export type Step = "prev" | "next";

/**
 * Sequential stepping for the timeline. `changes` may be in any order; the
 * result is the neighbour of `currentId` in chronological order (clamped at the
 * ends), or the newest change when nothing is selected yet.
 */
export function stepChange<T extends Pick<RouteChange, "at" | "id">>(
  changes: readonly T[],
  currentId: string | null,
  step: Step,
): T | null {
  const sorted = sortAscending(changes);
  if (sorted.length === 0) return null;
  const idx = sorted.findIndex((c) => c.id === currentId);
  if (idx < 0) return sorted[sorted.length - 1] ?? null;
  const next = step === "prev" ? Math.max(0, idx - 1) : Math.min(sorted.length - 1, idx + 1);
  return sorted[next] ?? null;
}

export type ChangeItem =
  | { type: "single"; id: string; change: RouteChange }
  | { type: "flap"; id: string; changes: RouteChange[]; first: RouteChange; last: RouteChange };

/**
 * Collapses runs of flapping path changes (same agent and target, each within
 * `gapMs` of the previous) into one group so a flapping route is one row, not
 * dozens. Input is newest-first, as served by the API; so is the output.
 */
export function groupChanges(changes: readonly RouteChange[], gapMs = 60 * 60 * 1000): ChangeItem[] {
  const asc = sortAscending(changes);
  const items: ChangeItem[] = [];
  const open = new Map<string, Extract<ChangeItem, { type: "flap" }>>();
  for (const change of asc) {
    if (!(change.flapping && isPathChange(change.kind))) {
      items.push({ type: "single", id: change.id, change });
      continue;
    }
    const key = `${change.agent_id}|${change.target_id}`;
    const group = open.get(key);
    if (group && atMs(change) - atMs(group.last) <= gapMs) {
      group.changes.push(change);
      group.last = change;
      continue;
    }
    const created: Extract<ChangeItem, { type: "flap" }> = {
      type: "flap",
      id: `flap:${change.id}`,
      changes: [change],
      first: change,
      last: change,
    };
    open.set(key, created);
    items.push(created);
  }
  // Groups of one are not groups.
  const normalized = items.map((item): ChangeItem => {
    if (item.type === "flap" && item.changes.length === 1) {
      return { type: "single", id: item.first.id, change: item.first };
    }
    return item;
  });
  return normalized.reverse();
}

/** One ASN of a path, marked by how it differs from the other side of an AS-path change. */
export type DiffHop = { asn: number; state: "same" | "removed" | "added" };

/** One TTL whose hop addresses differ between the two paths; `null` means the path was not available. */
export type TtlChange = { ttl: number; from: string[] | null; to: string[] | null };

export type ChangeDetail =
  | {
      kind: "diff";
      before: DiffHop[];
      after: DiffHop[];
      /** ASNs present on only one side. */
      changed: Set<number>;
      /** Leading and trailing hops identical on both sides (what a compact view may elide). */
      prefix: number;
      suffix: number;
    }
  | { kind: "ttls"; rows: TtlChange[]; fromHash: string | null; toHash: string | null }
  | { kind: "text"; text: string };

export type ChangeDescription = { title: string; detail: ChangeDetail | null };

/** Resolves a path hash to what the server knows about the path (for addresses and AS chains). */
export type PathLookup = (hash: string | null | undefined) => PathInfo | undefined;

/** Builds a lookup over a list of paths, as returned by `/paths`. */
export function pathLookup(paths: readonly PathInfo[] | undefined): PathLookup {
  const byHash = new Map((paths ?? []).map((p) => [p.path_hash, p]));
  return (hash) => (hash ? byHash.get(hash) : undefined);
}

function asNumberArray(v: unknown): number[] | null {
  return Array.isArray(v) && v.every((x) => typeof x === "number") ? (v as number[]) : null;
}

function asNumber(v: unknown): number | null {
  return typeof v === "number" && Number.isFinite(v) ? v : null;
}

/**
 * Longest-common-subsequence diff of two AS paths. ASNs on the common subsequence are
 * `same`, the rest `removed` (only before) or `added` (only after), so a replaced
 * transit shows as one red and one green chip instead of two long strings to compare.
 */
export function diffAsPaths(from: readonly number[], to: readonly number[]): Extract<ChangeDetail, { kind: "diff" }> {
  const n = from.length;
  const m = to.length;
  // lcs[i][j]: length of the LCS of from[i..] and to[j..].
  const lcs: number[][] = Array.from({ length: n + 1 }, () => new Array<number>(m + 1).fill(0));
  for (let i = n - 1; i >= 0; i--) {
    for (let j = m - 1; j >= 0; j--) {
      lcs[i]![j] = from[i] === to[j] ? lcs[i + 1]![j + 1]! + 1 : Math.max(lcs[i + 1]![j]!, lcs[i]![j + 1]!);
    }
  }
  const before: DiffHop[] = [];
  const after: DiffHop[] = [];
  let i = 0;
  let j = 0;
  while (i < n && j < m) {
    if (from[i] === to[j]) {
      before.push({ asn: from[i]!, state: "same" });
      after.push({ asn: to[j]!, state: "same" });
      i++;
      j++;
    } else if (lcs[i + 1]![j]! >= lcs[i]![j + 1]!) {
      before.push({ asn: from[i++]!, state: "removed" });
    } else {
      after.push({ asn: to[j++]!, state: "added" });
    }
  }
  while (i < n) before.push({ asn: from[i++]!, state: "removed" });
  while (j < m) after.push({ asn: to[j++]!, state: "added" });

  const changed = new Set<number>();
  for (const h of [...before, ...after]) if (h.state !== "same") changed.add(h.asn);

  let prefix = 0;
  while (prefix < n && prefix < m && from[prefix] === to[prefix]) prefix++;
  let suffix = 0;
  while (suffix < n - prefix && suffix < m - prefix && from[n - 1 - suffix] === to[m - 1 - suffix]) suffix++;
  return { kind: "diff", before, after, changed, prefix, suffix };
}

export type CompactItem = { type: "hop"; hop: DiffHop } | { type: "gap"; count: number };

/**
 * Elides the common prefix and suffix of one side of a diff down to `keep` hops each,
 * replacing the rest with a gap marker. Hops between prefix and suffix (the diff itself)
 * are never dropped.
 */
export function compactHops(hops: readonly DiffHop[], prefix: number, suffix: number, keep = 1): CompactItem[] {
  const out: CompactItem[] = [];
  const headGap = Math.max(0, prefix - keep);
  const tailGap = Math.max(0, suffix - keep);
  if (headGap > 0) out.push({ type: "gap", count: headGap });
  for (let i = headGap; i < hops.length - tailGap; i++) out.push({ type: "hop", hop: hops[i]! });
  if (tailGap > 0) out.push({ type: "gap", count: tailGap });
  return out;
}

function ttlRows(ttls: number[], from: PathInfo | undefined, to: PathInfo | undefined): TtlChange[] {
  const addrs = (p: PathInfo | undefined, ttl: number): string[] | null => (p ? (p.hops.find((h) => h.ttl === ttl)?.addrs ?? []) : null);
  return ttls.map((ttl) => ({ ttl, from: addrs(from, ttl), to: addrs(to, ttl) }));
}

/**
 * Structured summary of a change, derived from `kind` and `details`. `lookup` supplies
 * path details (hop addresses) for `ip_path` changes; without it the view falls back to
 * path hashes.
 */
export function describeChange(
  change: Pick<RouteChange, "kind" | "details"> & Partial<Pick<RouteChange, "from_path_hash" | "to_path_hash">>,
  lookup?: PathLookup,
): ChangeDescription {
  const d = change.details ?? {};
  switch (change.kind) {
    case "ip_path": {
      const ttls = asNumberArray(d.changed_ttls);
      const from = change.from_path_hash ?? null;
      const to = change.to_path_hash ?? null;
      return {
        title: "Hop path changed",
        detail:
          ttls && ttls.length > 0
            ? { kind: "ttls", rows: ttlRows(ttls, lookup?.(from), lookup?.(to)), fromHash: from, toHash: to }
            : null,
      };
    }
    case "as_path": {
      const from = asNumberArray(d.from_as_path);
      const to = asNumberArray(d.to_as_path);
      return { title: "AS path changed", detail: from && to ? diffAsPaths(from, to) : null };
    }
    case "rtt_degradation":
    case "rtt_recovery": {
      const base = asNumber(d.baseline_rtt_ms);
      const cur = asNumber(d.current_rtt_ms);
      const title = change.kind === "rtt_degradation" ? "Latency degraded" : "Latency recovered";
      if (base === null || cur === null) return { title, detail: null };
      const ratio = base > 0 ? ` (×${(cur / base).toFixed(1)})` : "";
      return { title, detail: { kind: "text", text: `${formatMs(base)} baseline → ${formatMs(cur)}${ratio}` } };
    }
    case "unreachable":
      return { title: "Destination unreachable", detail: { kind: "text", text: "Probes stopped reaching the target" } };
    case "reachable":
      return { title: "Destination reachable again", detail: null };
    default:
      return { title: kindMeta(change.kind).label, detail: null };
  }
}

/** Tooltip for unreachable changes: says what the state means and where to look. */
export const UNREACHABLE_HINT = "destination did not reply (check agent privilege mode)";

/** Compact AS chain: `AS7018→3356→13335`. */
export function chainLabel(asPath: readonly number[]): string {
  return asPath.length === 0 ? "" : `AS${asPath.join("→")}`;
}

/** AS chain of a path, or null when unknown. */
export function chainOf(lookup: PathLookup, hash: string | null | undefined): number[] | null {
  return lookup(hash)?.as_path ?? null;
}

export type FlapSummary = {
  /** The two paths the route alternates between, in the order first seen. */
  a: string;
  b: string;
  /** Number of path changes in the group (each is one flip between a and b). */
  flips: number;
};

/** The two alternating path hashes of a flapping group, or null when the group does not alternate. */
export function flapSummary(group: Extract<ChangeItem, { type: "flap" }>): FlapSummary | null {
  const a = group.first.from_path_hash;
  const b = group.first.to_path_hash;
  if (!a || !b) return null;
  return { a, b, flips: group.changes.length };
}

/**
 * Names for the paths on a chart legend: the AS chain when it is unique among the paths,
 * otherwise "Path A", "Path B"... in order of the given hashes.
 */
export function pathLabels(paths: readonly Pick<PathInfo, "path_hash" | "as_path">[]): Map<string, string> {
  const chains = paths.map((p) => (p.as_path.length > 0 ? chainLabel(p.as_path) : null));
  const counts = new Map<string, number>();
  for (const c of chains) if (c) counts.set(c, (counts.get(c) ?? 0) + 1);
  const out = new Map<string, string>();
  paths.forEach((p, i) => {
    const chain = chains[i];
    const letter = String.fromCharCode(65 + (i % 26));
    out.set(p.path_hash, chain && counts.get(chain) === 1 ? chain : `Path ${letter}`);
  });
  return out;
}

/** Hop-index kind filters used by the Changes page: the set of kinds in a group. */
export function kindsInGroup(group: ChangeGroup): ChangeKind[] {
  return ALL_KINDS.filter((k) => KIND_META[k].group === group);
}

/** Deep link to the path view focused on one change. */
export function changeHref(c: Pick<RouteChange, "agent_id" | "target_id" | "id">): string {
  return `/paths/${c.agent_id}/${c.target_id}?change=${encodeURIComponent(c.id)}`;
}
