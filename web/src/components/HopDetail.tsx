import { useMemo, useState } from "react";
import { useRuns } from "../api/hooks";
import { formatAbsolute, shortHash } from "../lib/format";
import { isAgentUnavailable, pickRun } from "../lib/runs";
import { MtrTable } from "./MtrTable";
import { Button } from "./ui/Button";
import { Card, CardHeader } from "./ui/Card";
import { FilterSelect } from "./ui/Fields";
import { Skeleton } from "./ui/Skeleton";
import { EmptyState, ErrorState } from "./ui/States";

const MINUTE = 60_000;

/** The window the hop detail was requested for; frozen so the query key stays stable between renders. */
type DetailRequest = { since: string; until: string | undefined; refMs: number | null };

/** The window around the selected change (15 min each side), or the last hour when nothing is selected. */
export function detailWindow(selectedChangeAt: string | null, nowMs: number): DetailRequest {
  const ref = selectedChangeAt ? Date.parse(selectedChangeAt) : null;
  const valid = ref !== null && Number.isFinite(ref) ? ref : null;
  return {
    since: new Date((valid ?? nowMs) - (valid === null ? 60 : 15) * MINUTE).toISOString(),
    until: valid === null ? undefined : new Date(valid + 15 * MINUTE).toISOString(),
    refMs: valid,
  };
}

/**
 * Hop detail of the latest run (or the run closest to the selected change). It loads on mount,
 * with a single request that is aborted when the selection changes (the parent re-keys it by
 * selection) and refreshed by the Reload button.
 */
export function HopDetail({ agentId, targetId, selectedChangeAt }: { agentId: string; targetId: string; selectedChangeAt: string | null }) {
  const [request, setRequest] = useState<DetailRequest>(() => detailWindow(selectedChangeAt, Date.now()));
  const [chosenStart, setChosenStart] = useState<string | null>(null);
  const runs = useRuns(agentId, { target_id: targetId, since: request.since, until: request.until, limit: 60, include_hops: true });

  function reload() {
    setRequest(detailWindow(selectedChangeAt, Date.now()));
    setChosenStart(null);
  }

  const sorted = useMemo(() => [...(runs.data?.runs ?? [])].sort((a, b) => Date.parse(b.summary.started_at) - Date.parse(a.summary.started_at)), [runs.data]);
  const chosen = chosenStart ? sorted.find((r) => r.summary.started_at === chosenStart) : undefined;
  const run = chosen ?? pickRun(sorted, request.refMs);

  return (
    <Card aria-labelledby="hop-detail-title">
      <CardHeader title="Hop detail" id="hop-detail-title">
        <Button size="sm" icon="refresh" onClick={reload} disabled={runs.isFetching}>
          Reload
        </Button>
        {runs.data && sorted.length > 0 ? (
          <FilterSelect
            label="Run"
            value={run?.summary.started_at ?? ""}
            onChange={(e) => setChosenStart(e.target.value)}
            className="max-w-[260px]"
          >
            {sorted.map((r) => (
              <option key={r.summary.started_at} value={r.summary.started_at}>
                {formatAbsolute(r.summary.started_at)} · {shortHash(r.summary.path_hash)}
              </option>
            ))}
          </FilterSelect>
        ) : null}
      </CardHeader>
      {runs.isPending ? (
        <div className="space-y-2 p-4" aria-busy="true" aria-label="Loading hop detail">
          <Skeleton className="h-5 w-1/3" />
          <Skeleton className="h-40 w-full" />
        </div>
      ) : runs.isError ? (
        isAgentUnavailable(runs.error) ? (
          <EmptyState icon="agents" title="The agent is offline">
            Hop detail is read from the agent&apos;s local database, so it is unavailable until the agent reconnects.
            <div className="mt-3">
              <Button onClick={() => void runs.refetch()} icon="refresh">
                Try again
              </Button>
            </div>
          </EmptyState>
        ) : (
          <ErrorState error={runs.error} onRetry={() => void runs.refetch()} />
        )
      ) : run === null ? (
        <EmptyState icon="mtr" title="No runs in this window">
          The agent has no stored runs around this time. Its local retention may have expired.
        </EmptyState>
      ) : (
        <div className="p-4">
          <p className="mb-3 text-[13px] text-muted">
            Run at {formatAbsolute(run.summary.started_at)}, path <span className="mono">{shortHash(run.summary.path_hash)}</span>, probed{" "}
            <span className="mono">{run.summary.resolved_ip}</span>.
          </p>
          <MtrTable hops={run.hops} label="Hops of the selected run" />
        </div>
      )}
    </Card>
  );
}
