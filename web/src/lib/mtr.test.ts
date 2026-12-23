import { describe, expect, it } from "vitest";
import type { HopStat } from "../api/types";
import { lastAnsweringTtl, lossLevel, mtrCells, mtrDecimals, sortedAddrs, toMtrRows } from "./mtr";

const stat = (ttl: number, addrs: { ip: string; replies: number }[] = []): HopStat => ({
  ttl,
  addrs: addrs.map((a) => ({ ...a, hostname: null, asn: null })),
  sent: 10,
  recv: addrs.length ? 10 : 0,
  loss_pct: addrs.length ? 0 : 100,
  last_ms: 1,
  best_ms: 1,
  avg_ms: 1,
  worst_ms: 1,
  stdev_ms: 0,
});

describe("toMtrRows", () => {
  it("orders by TTL and expands load-balanced hops", () => {
    const rows = toMtrRows([
      stat(2, [
        { ip: "10.0.0.2", replies: 3 },
        { ip: "10.0.0.3", replies: 7 },
      ]),
      stat(1, [{ ip: "10.0.0.1", replies: 10 }]),
    ]);
    expect(rows.map((r) => r.key)).toEqual(["1|10.0.0.1", "2|10.0.0.3", "2|10.0.0.2"]);
    expect(rows.map((r) => r.primary)).toEqual([true, true, false]);
    expect(rows[1]?.share).toBeCloseTo(0.7);
    expect(rows[0]?.share).toBeNull();
  });
  it("keeps silent hops in the middle but trims silent trailing hops", () => {
    const rows = toMtrRows([stat(1, [{ ip: "a", replies: 1 }]), stat(2), stat(3, [{ ip: "c", replies: 1 }]), stat(4), stat(5)]);
    expect(rows.map((r) => r.key)).toEqual(["1|a", "2|*", "3|c"]);
    expect(rows[1]?.addr).toBeNull();
  });
  it("handles no hops", () => {
    expect(toMtrRows([])).toEqual([]);
    expect(toMtrRows([stat(1), stat(2)])).toEqual([]);
  });
});

describe("helpers", () => {
  it("sorts addresses by replies, stable on ties", () => {
    const a = [
      { ip: "a", hostname: null, asn: null, replies: 1 },
      { ip: "b", hostname: null, asn: null, replies: 1 },
      { ip: "c", hostname: null, asn: null, replies: 5 },
    ];
    expect(sortedAddrs(a).map((x) => x.ip)).toEqual(["c", "a", "b"]);
  });
  it("finds the last answering ttl", () => {
    expect(lastAnsweringTtl([stat(1, [{ ip: "a", replies: 1 }]), stat(2)])).toBe(1);
    expect(lastAnsweringTtl([])).toBeNull();
  });
  it("classifies loss", () => {
    expect(lossLevel(0)).toBe("ok");
    expect(lossLevel(5)).toBe("warn");
    expect(lossLevel(20)).toBe("bad");
  });
});

describe("mtrCells", () => {
  const hop = (over: Partial<HopStat>): HopStat => ({ ...stat(1, [{ ip: "10.0.0.1", replies: 10 }]), ...over });

  it("shows a dash for spread statistics with fewer than two replies", () => {
    const rows = toMtrRows([hop({ recv: 1, sent: 1, last_ms: 12.34, avg_ms: 12.34, best_ms: 12.34, worst_ms: 12.34, stdev_ms: 0 })]);
    const cells = mtrCells(rows[0]!, mtrDecimals(rows));
    expect(cells.lowSample).toBe(true);
    expect(cells.last).toBe("12.3");
    expect([cells.avg, cells.best, cells.worst, cells.stdev]).toEqual(["–", "–", "–", "–"]);
  });

  it("formats every cell with one decimal once there are enough replies", () => {
    const rows = toMtrRows([hop({ recv: 5, last_ms: 12.34, avg_ms: 14.06, best_ms: 11, worst_ms: 20.55, stdev_ms: 2.5 })]);
    const cells = mtrCells(rows[0]!, mtrDecimals(rows));
    expect(cells).toMatchObject({ lowSample: false, last: "12.3", avg: "14.1", best: "11.0", worst: "20.6", stdev: "2.5", loss: "0%", sent: "10" });
  });

  it("uses two decimals for a column that is entirely below 1 ms", () => {
    const rows = toMtrRows([hop({ recv: 5, last_ms: 0.31, avg_ms: 0.42, best_ms: 0.3, worst_ms: 0.9, stdev_ms: 0.1 })]);
    const dec = mtrDecimals(rows);
    expect(mtrCells(rows[0]!, dec)).toMatchObject({ last: "0.31", avg: "0.42", best: "0.30", worst: "0.90", stdev: "0.10" });
  });

  it("ignores low-sample hops when choosing the precision of a spread column", () => {
    const rows = toMtrRows([
      hop({ ttl: 1, recv: 5, avg_ms: 0.4, best_ms: 0.3, worst_ms: 0.6, stdev_ms: 0.1, last_ms: 0.4 }),
      { ...hop({ ttl: 2, recv: 1, avg_ms: 55, best_ms: 55, worst_ms: 55, stdev_ms: 0, last_ms: 55 }), addrs: [{ ip: "10.0.0.2", hostname: null, asn: null, replies: 1 }] },
    ]);
    const dec = mtrDecimals(rows);
    expect(dec.avg).toBe(2);
    expect(dec.last).toBe(1);
  });

  it("leaves secondary load-balanced rows and silent hops without latency", () => {
    const rows = toMtrRows([
      stat(1, [
        { ip: "10.0.0.1", replies: 6 },
        { ip: "10.0.0.2", replies: 4 },
      ]),
      stat(2),
      stat(3, [{ ip: "10.0.0.9", replies: 1 }]),
    ]);
    const dec = mtrDecimals(rows);
    expect(mtrCells(rows[1]!, dec).avg).toBe("");
    expect(mtrCells(rows[1]!, dec).loss).toBe("");
    const silent = mtrCells(rows[2]!, dec);
    expect(silent).toMatchObject({ loss: "100%", last: "", avg: "", lowSample: false });
  });
});
