/** Helpers for on-demand per-hop run detail. */
import { ApiError } from "../api/client";
import type { RunWithHops } from "../api/types";

/**
 * The run closest in time to `refMs`, or the newest run when `refMs` is null.
 * Returns null for an empty list.
 */
export function pickRun(runs: readonly RunWithHops[], refMs: number | null): RunWithHops | null {
  let best: RunWithHops | null = null;
  let bestDist = Infinity;
  for (const run of runs) {
    const t = Date.parse(run.summary.started_at);
    const dist = refMs === null ? -t : Math.abs(t - refMs);
    if (dist < bestDist) {
      best = run;
      bestDist = dist;
    }
  }
  return best;
}

/** Hop detail is read from the agent, so it fails with 503/504 while the agent is offline. */
export function isAgentUnavailable(error: unknown): boolean {
  return error instanceof ApiError && (error.status === 503 || error.status === 504);
}
