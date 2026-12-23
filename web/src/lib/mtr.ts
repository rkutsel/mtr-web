/** Turns hop statistics into the rows of an mtr-style table. */
import type { HopAddr, HopStat } from "../api/types";
import { EMPTY, formatMsCell, formatPct, isLowSample, msColumnDecimals } from "./format";

export type MtrRow = {
  /** Stable React key. */
  key: string;
  ttl: number;
  /** True for the first (or only) row of a TTL; secondary rows are extra load-balanced addresses. */
  primary: boolean;
  addr: HopAddr | null;
  /** Share of this TTL's replies that came from `addr`, 0..1 (only meaningful with several addresses). */
  share: number | null;
  stat: HopStat;
};

/** Addresses ordered by reply count, most replies first; ties keep the server's order. */
export function sortedAddrs(addrs: readonly HopAddr[]): HopAddr[] {
  return addrs
    .map((a, i) => ({ a, i }))
    .sort((x, y) => y.a.replies - x.a.replies || x.i - y.i)
    .map((x) => x.a);
}

/**
 * Builds table rows from cumulative hop stats. Hops are ordered by TTL;
 * trailing hops that never answered are dropped when the destination is
 * unreachable (mtr does the same), but silent hops in the middle are kept.
 * A TTL with several addresses (load balancing) yields one row per address.
 */
export function toMtrRows(hops: readonly HopStat[]): MtrRow[] {
  const ordered = [...hops].sort((a, b) => a.ttl - b.ttl);
  let end = ordered.length;
  while (end > 0 && (ordered[end - 1]?.addrs.length ?? 0) === 0) end -= 1;
  const rows: MtrRow[] = [];
  for (const stat of ordered.slice(0, end)) {
    const addrs = sortedAddrs(stat.addrs);
    if (addrs.length === 0) {
      rows.push({ key: `${stat.ttl}|*`, ttl: stat.ttl, primary: true, addr: null, share: null, stat });
      continue;
    }
    const total = addrs.reduce((n, a) => n + a.replies, 0);
    addrs.forEach((addr, i) => {
      rows.push({
        key: `${stat.ttl}|${addr.ip}`,
        ttl: stat.ttl,
        primary: i === 0,
        addr,
        share: addrs.length > 1 && total > 0 ? addr.replies / total : null,
        stat,
      });
    });
  }
  return rows;
}

/** The last answering hop, which is the destination when the trace completed. */
export function lastAnsweringTtl(hops: readonly HopStat[]): number | null {
  let last: number | null = null;
  for (const h of hops) if (h.addrs.length > 0 && (last === null || h.ttl > last)) last = h.ttl;
  return last;
}

/** Loss severity used to colour table cells. */
export function lossLevel(pct: number): "ok" | "warn" | "bad" {
  if (pct >= 20) return "bad";
  if (pct > 0) return "warn";
  return "ok";
}

export type MtrColumn = "last" | "avg" | "best" | "worst" | "stdev";

const STAT_FIELD = { last: "last_ms", avg: "avg_ms", best: "best_ms", worst: "worst_ms", stdev: "stdev_ms" } as const;
/** Columns that need at least two replies to mean anything. */
const SPREAD_COLUMNS: readonly MtrColumn[] = ["avg", "best", "worst", "stdev"];

/** Whether the stats of this row are shown: only the first row of a TTL, and only when something answered. */
function showsLatency(row: MtrRow): boolean {
  return row.primary && row.addr !== null;
}

/** Per-column decimals: 1, or 2 when every value in that column is below 1 ms. */
export function mtrDecimals(rows: readonly MtrRow[]): Record<MtrColumn, 1 | 2> {
  const out = { last: 1, avg: 1, best: 1, worst: 1, stdev: 1 } as Record<MtrColumn, 1 | 2>;
  for (const col of Object.keys(STAT_FIELD) as MtrColumn[]) {
    const values = rows
      .filter((r) => showsLatency(r) && (col === "last" || !isLowSample(r.stat.recv)))
      .map((r) => r.stat[STAT_FIELD[col]]);
    out[col] = msColumnDecimals(values);
  }
  return out;
}

export type MtrCells = {
  loss: string;
  sent: string;
  last: string;
  avg: string;
  best: string;
  worst: string;
  stdev: string;
  /** True when avg/best/worst/stdev were replaced by a dash for lack of replies. */
  lowSample: boolean;
};

/** The formatted statistics of one table row; shared by the wide and the compact layout. */
export function mtrCells(row: MtrRow, decimals: Record<MtrColumn, 1 | 2>): MtrCells {
  const empty: MtrCells = { loss: "", sent: "", last: "", avg: "", best: "", worst: "", stdev: "", lowSample: false };
  if (!row.primary) return empty;
  const { stat } = row;
  const cells: MtrCells = { ...empty, loss: formatPct(stat.loss_pct), sent: String(stat.sent) };
  if (row.addr === null) return cells;
  cells.last = formatMsCell(stat.last_ms, decimals.last);
  if (isLowSample(stat.recv)) {
    for (const col of SPREAD_COLUMNS) cells[col] = EMPTY;
    cells.lowSample = true;
  } else {
    for (const col of SPREAD_COLUMNS) cells[col] = formatMsCell(stat[STAT_FIELD[col]], decimals[col]);
  }
  return cells;
}
