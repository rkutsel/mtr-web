import { useMemo } from "react";
import { useParams, useSearchParams } from "react-router";
import { useAgent, usePaths, useRouteChanges, useSeries, useTarget } from "../api/hooks";
import { ChangeTimeline } from "../components/ChangeTimeline";
import { HopGraph } from "../components/HopGraph";
import { LatencyChart } from "../components/LatencyChart";
import { HopDetail } from "../components/HopDetail";
import { Card, CardHeader, Stat } from "../components/ui/Card";
import { PageHeader } from "../components/ui/PageHeader";
import { Segmented } from "../components/ui/Segmented";
import { Skeleton } from "../components/ui/Skeleton";
import { EmptyState, ErrorState } from "../components/ui/States";
import { useDocumentTitle } from "../hooks/useDocumentTitle";
import { formatMs, formatPct, shortHash } from "../lib/format";
import { DEFAULT_RANGE, RANGES, isRangeKey, rangeSince, summarize, type RangeKey } from "../lib/series";
import { pathLabels } from "../lib/changes";
import { lossLevel } from "../lib/mtr";

/**
 * The central view of the app: latency chart with route-change markers, the
 * change timeline (step through changes), the hop graph for the selected change
 * and an on-demand per-hop table.
 */
export function PathViewPage() {
  const { agentId = "", targetId = "" } = useParams();
  const [params, setParams] = useSearchParams();
  const rangeParam = params.get("range");
  const range: RangeKey = isRangeKey(rangeParam) ? rangeParam : DEFAULT_RANGE;
  const changeParam = params.get("change");

  const agent = useAgent(agentId);
  const target = useTarget(targetId);
  const series = useSeries(agentId, targetId, range);
  // `since` is part of the query key, so it must only change with the range, not on every render.
  const since = useMemo(() => rangeSince(range), [range]);
  const changes = useRouteChanges({ agent_id: agentId, target_id: targetId, since, limit: 500 });
  const paths = usePaths(agentId, targetId);

  const pathNames = useMemo(() => pathLabels(paths.data ?? []), [paths.data]);

  const agentName = agent.data?.name ?? "Agent";
  const targetName = target.data?.name ?? "Target";
  useDocumentTitle(`${agentName} to ${targetName}`);

  const points = useMemo(() => series.data?.points ?? [], [series.data]);
  const changeList = useMemo(() => changes.data ?? [], [changes.data]);
  const summary = useMemo(() => summarize(points), [points]);
  const selected = changeList.find((c) => c.id === changeParam) ?? null;

  function update(mutate: (next: URLSearchParams) => void) {
    setParams(
      (prev) => {
        const next = new URLSearchParams(prev);
        mutate(next);
        return next;
      },
      { replace: true },
    );
  }
  const selectChange = (id: string) => update((p) => p.set("change", id));
  const setRange = (r: RangeKey) =>
    update((p) => {
      p.set("range", r);
      p.delete("change");
    });

  const latest = summary.latest;
  const lossTone = summary.avgLoss === null ? undefined : ({ ok: "ok", warn: "warn", bad: "bad" } as const)[lossLevel(summary.avgLoss)];

  return (
    <>
      <PageHeader
        back={{ to: `/targets/${targetId}`, label: targetName }}
        title={
          <>
            {agent.isPending ? <Skeleton className="inline-block h-6 w-28 align-middle" /> : agentName}
            <span className="mx-2 text-faint" aria-hidden="true">
              &rarr;
            </span>
            <span className="sr-only">to</span>
            {target.isPending ? <Skeleton className="inline-block h-6 w-28 align-middle" /> : targetName}
          </>
        }
        subtitle={
          target.data ? (
            <span className="mono">
              {target.data.host} · {target.data.protocol.toUpperCase()}
              {latest ? ` · path ${shortHash(latest.path_hash)}` : ""}
            </span>
          ) : undefined
        }
        actions={<Segmented label="Time range" value={range} options={RANGES.map((r) => ({ value: r.key, label: r.label }))} onChange={setRange} />}
      />

      <div role="group" aria-label="Summary" className="mb-4 grid grid-cols-2 gap-3 lg:grid-cols-4">
        <Stat label="Latest RTT" value={series.isPending ? <Skeleton className="h-8 w-20" /> : formatMs(latest?.rtt_avg_ms)} sub={latest ? `loss ${formatPct(latest.loss_pct)}` : undefined} />
        <Stat label="Average RTT" value={series.isPending ? <Skeleton className="h-8 w-20" /> : formatMs(summary.avgRtt)} sub={`best ${formatMs(summary.minRtt)}`} />
        <Stat label="95th percentile" value={series.isPending ? <Skeleton className="h-8 w-20" /> : formatMs(summary.p95Rtt)} sub={`worst ${formatMs(summary.maxRtt)}`} />
        <Stat label="Average loss" value={series.isPending ? <Skeleton className="h-8 w-20" /> : formatPct(summary.avgLoss)} tone={lossTone} sub={`reachable ${formatPct(summary.reachability)}`} />
      </div>

      <Card aria-labelledby="chart-title" className="mb-4">
        <CardHeader title="Latency and loss" id="chart-title">
          <span className="text-xs text-muted">{changeList.length > 0 ? `${changeList.length} route change${changeList.length === 1 ? "" : "s"}` : "No route changes"}</span>
        </CardHeader>
        <div className="p-4">
          {series.isPending ? (
            <Skeleton className="h-[320px] w-full" />
          ) : series.isError ? (
            <ErrorState error={series.error} onRetry={() => void series.refetch()} />
          ) : points.length === 0 ? (
            <EmptyState icon="mtr" title="No measurements in this range">
              The agent has not reported a run for this target yet. Try a longer range, or check that the agent is online.
            </EmptyState>
          ) : (
            <LatencyChart points={points} changes={changeList} pathLabels={pathNames} selectedChangeId={selected?.id ?? null} onSelectChange={selectChange} resetKey={range} />
          )}
        </div>
      </Card>

      <Card aria-labelledby="graph-title" className="mb-4">
        <CardHeader title="Hop graph" id="graph-title">
          {selected ? (
            <span className="text-xs text-muted">
              <span className="mono">{shortHash(selected.from_path_hash)}</span> &rarr; <span className="mono">{shortHash(selected.to_path_hash)}</span>
            </span>
          ) : (
            <span className="text-xs text-muted">Select a change to compare paths</span>
          )}
        </CardHeader>
        {paths.isPending ? (
          <div className="p-4">
            <Skeleton className="h-[380px] w-full" />
          </div>
        ) : paths.isError ? (
          <ErrorState error={paths.error} onRetry={() => void paths.refetch()} />
        ) : paths.data.length === 0 ? (
          <EmptyState icon="targets" title="No paths observed yet">
            Paths appear once the agent completes its first run for this target.
          </EmptyState>
        ) : (
          <div className="p-4">
            <HopGraph paths={paths.data} from={selected?.from_path_hash ?? null} to={selected?.to_path_hash ?? null} agentName={agentName} />
          </div>
        )}
      </Card>

      <Card aria-labelledby="timeline-title" className="mb-4">
        <CardHeader title="Route changes" id="timeline-title" />
        {changes.isPending ? (
          <div className="p-4">
            <Skeleton className="h-48 w-full" />
          </div>
        ) : changes.isError ? (
          <ErrorState error={changes.error} onRetry={() => void changes.refetch()} />
        ) : (
          <ChangeTimeline changes={changeList} selectedId={selected?.id ?? null} onSelect={selectChange} paths={paths.data} />
        )}
      </Card>

      <HopDetail key={selected?.id ?? "latest"} agentId={agentId} targetId={targetId} selectedChangeAt={selected?.at ?? null} />
    </>
  );
}
