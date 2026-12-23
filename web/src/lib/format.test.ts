import { describe, expect, it } from "vitest";
import {
  daysUntil,
  formatAbsolute,
  formatAsn,
  formatAsPath,
  formatDuration,
  formatInterval,
  formatMs,
  formatMsCell,
  isLowSample,
  msColumnDecimals,
  formatPct,
  formatRelative,
  shortHash,
} from "./format";

describe("formatMs", () => {
  it("scales precision with magnitude", () => {
    expect(formatMs(0.424)).toBe("0.42 ms");
    expect(formatMs(12.34)).toBe("12.3 ms");
    expect(formatMs(148.6)).toBe("149 ms");
    expect(formatMs(12_500)).toBe("12.5 s");
  });
  it("renders missing values as a dash", () => {
    expect(formatMs(null)).toBe("–");
    expect(formatMs(undefined)).toBe("–");
    expect(formatMs(Number.NaN)).toBe("–");
  });
});

describe("formatPct", () => {
  it("formats loss", () => {
    expect(formatPct(0)).toBe("0%");
    expect(formatPct(2.54)).toBe("2.5%");
    expect(formatPct(33.3)).toBe("33%");
    expect(formatPct(100)).toBe("100%");
    expect(formatPct(null)).toBe("–");
  });
});

describe("asn and hash", () => {
  it("formats ASNs", () => {
    expect(formatAsn(15169)).toBe("AS15169");
    expect(formatAsn(null)).toBe("–");
    expect(formatAsn(0)).toBe("–");
    expect(formatAsPath([64500, 64501])).toBe("AS64500 → AS64501");
    expect(formatAsPath([])).toBe("–");
  });
  it("shortens hashes", () => {
    expect(shortHash("0123456789abcdef")).toBe("01234567");
    expect(shortHash(null)).toBe("–");
  });
});

describe("durations", () => {
  it("formats durations", () => {
    expect(formatDuration(5)).toBe("5s");
    expect(formatDuration(125)).toBe("2m");
    expect(formatDuration(3 * 3600 + 5 * 60)).toBe("3h 5m");
    expect(formatDuration(2 * 86400 + 4 * 3600)).toBe("2d 4h");
  });
  it("formats intervals", () => {
    expect(formatInterval(30)).toBe("30s");
    expect(formatInterval(300)).toBe("5m");
    expect(formatInterval(7200)).toBe("2h");
    expect(formatInterval(90)).toBe("90s");
  });
});

describe("formatRelative", () => {
  const now = Date.parse("2026-01-01T12:00:00Z");
  it("handles past, future and missing", () => {
    expect(formatRelative("2026-01-01T11:59:58Z", now)).toBe("just now");
    expect(formatRelative("2026-01-01T11:55:00Z", now)).toBe("5m ago");
    expect(formatRelative("2025-12-30T12:00:00Z", now)).toBe("2d ago");
    expect(formatRelative("2026-01-01T14:00:00Z", now)).toBe("in 2h");
    expect(formatRelative(null, now)).toBe("never");
    expect(formatRelative("garbage", now)).toBe("–");
  });
});

describe("formatAbsolute", () => {
  it("renders in the requested zone", () => {
    expect(formatAbsolute("2026-01-01T12:00:00Z", "UTC")).toContain("12:00:00");
    expect(formatAbsolute(null)).toBe("–");
  });
});

describe("daysUntil", () => {
  it("counts whole days", () => {
    const now = Date.parse("2026-01-01T00:00:00Z");
    expect(daysUntil("2026-01-11T00:00:00Z", now)).toBe(10);
    expect(daysUntil("2025-12-31T00:00:00Z", now)).toBe(-1);
  });
});

describe("table millisecond cells", () => {
  it("uses one decimal, or two only when the whole column is under 1 ms", () => {
    expect(msColumnDecimals([12.34, 148.6, null])).toBe(1);
    expect(msColumnDecimals([0.42, 0.9])).toBe(2);
    expect(msColumnDecimals([0.42, 1.2])).toBe(1);
    expect(msColumnDecimals([])).toBe(1);
    expect(msColumnDecimals([null, undefined])).toBe(1);
  });
  it("renders a fixed precision without a unit and without scaling to seconds", () => {
    expect(formatMsCell(12.34)).toBe("12.3");
    expect(formatMsCell(148.6)).toBe("148.6");
    expect(formatMsCell(12_500)).toBe("12500.0");
    expect(formatMsCell(0.424, 2)).toBe("0.42");
    expect(formatMsCell(null)).toBe("–");
    expect(formatMsCell(Number.NaN)).toBe("–");
  });
  it("treats fewer than two replies as a low sample", () => {
    expect(isLowSample(0)).toBe(true);
    expect(isLowSample(1)).toBe(true);
    expect(isLowSample(2)).toBe(false);
  });
});
