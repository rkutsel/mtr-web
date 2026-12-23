import { describe, expect, it } from "vitest";
import { ApiError } from "../api/client";
import type { RunWithHops } from "../api/types";
import { isAgentUnavailable, pickRun } from "./runs";

function run(startedAt: string): RunWithHops {
  return {
    summary: {
      agent_id: "a",
      target_id: "t",
      started_at: startedAt,
      duration_ms: 1000,
      resolved_ip: "1.1.1.1",
      path_hash: "abc",
      as_path_hash: "def",
      dest_reached: true,
      hop_count: 3,
      loss_pct: 0,
      rtt_avg_ms: 10,
      rtt_best_ms: 9,
      rtt_worst_ms: 12,
      rtt_stdev_ms: 1,
    },
    hops: [],
  };
}

describe("pickRun", () => {
  const runs = [run("2026-01-01T00:00:00Z"), run("2026-01-01T00:10:00Z"), run("2026-01-01T00:20:00Z")];
  it("returns null for no runs", () => {
    expect(pickRun([], null)).toBeNull();
  });
  it("picks the newest without a reference time", () => {
    expect(pickRun(runs, null)?.summary.started_at).toBe("2026-01-01T00:20:00Z");
  });
  it("picks the run nearest the reference time", () => {
    expect(pickRun(runs, Date.parse("2026-01-01T00:08:00Z"))?.summary.started_at).toBe("2026-01-01T00:10:00Z");
  });
});

describe("isAgentUnavailable", () => {
  it("is true for 503 and 504", () => {
    expect(isAgentUnavailable(new ApiError(503, "agent_unavailable", "x"))).toBe(true);
    expect(isAgentUnavailable(new ApiError(504, "agent_timeout", "x"))).toBe(true);
  });
  it("is false for other errors", () => {
    expect(isAgentUnavailable(new ApiError(500, "internal", "x"))).toBe(false);
    expect(isAgentUnavailable(new Error("x"))).toBe(false);
    expect(isAgentUnavailable(null)).toBe(false);
  });
});
