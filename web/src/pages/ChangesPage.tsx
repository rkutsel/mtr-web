import { useMemo } from "react";
import { Link, useSearchParams } from "react-router";
import { useAgents, usePaths, useRouteChanges, useTargets } from "../api/hooks";
import type { ChangeKind, RouteChange } from "../api/types";
import { ChangeDetailView } from "../components/ChangeDetailView";
import { Badge, KindDot } from "../components/ui/Badge";
import { Button } from "../components/ui/Button";
import { Card } from "../components/ui/Card";
import { FilterSelect } from "../components/ui/Fields";
import { Icon } from "../components/ui/Icon";
import { PageHeader } from "../components/ui/PageHeader";
import { SkeletonRows } from "../components/ui/Skeleton";
import { EmptyState, ErrorState } from "../components/ui/States";
import { TableWrap, Td, Th, Tr } from "../components/ui/Table";
import { Time } from "../components/ui/Time";
import { useDocumentTitle } from "../hooks/useDocumentTitle";
import { ALL_KINDS, KIND_META, UNREACHABLE_HINT, changeHref, chainLabel, chainOf, describeChange, groupChanges, isPathChange, kindMeta, pathLookup } from "../lib/changes";
import { shortHash } from "../lib/format";
import { DEFAULT_RANGE, RANGES, isRangeKey, rangeSince, type RangeKey } from "../lib/series";

const LIMIT = 500;

function isChangeKind(v: string | null): v is ChangeKind {
  return v !== null && (ALL_KINDS as string[]).includes(v);
}

/** Flip counts by change id for changes that belong to a flapping group. */
function flipCounts(changes: readonly RouteChange[]): Map<string, number> {
  const out = new Map<string, number>();
  for (const item of groupChanges(changes)) {
    if (item.type !== "flap") continue;
    for (const c of item.changes) out.set(c.id, item.changes.length);
  }
  return out;
}

/** One change: title, flapping marker, structured detail and, for flapping paths, "A ⇄ B" with both AS chains. */
function ChangeCell({ change, flips }: { change: RouteChange; flips: number | undefined }) {
  const meta = kindMeta(change.kind);
  const needsPaths = change.kind === "ip_path" || (change.flapping && isPathChange(change.kind));
  const paths = usePaths(change.agent_id, change.target_id, {}, needsPaths);
  const lookup = useMemo(() => pathLookup(paths.data), [paths.data]);
  const { title, detail } = describeChange(change, lookup);
  const from = chainOf(lookup, change.from_path_hash);
  const to = chainOf(lookup, change.to_path_hash);
  return (
    <Link to={changeHref(change)} className="flex items-start gap-2 hover:underline">
      <span className="mt-1.5">
        <KindDot cssVar={meta.cssVar} />
      </span>
      <span className="min-w-0">
        <span className="flex flex-wrap items-center gap-2 font-medium">
          <span title={change.kind === "unreachable" ? UNREACHABLE_HINT : undefined}>{title}</span>
          {change.flapping ? (
            <Badge tone="warn" title="This path has been changing repeatedly">
              <Icon name="flap" size={12} />
              Flapping{flips ? ` (${flips} flips)` : ""}
            </Badge>
          ) : null}
        </span>
        {detail ? <ChangeDetailView detail={detail} compact className="mt-0.5 text-muted" /> : null}
        {change.flapping && isPathChange(change.kind) ? (
          <span className="mono mt-0.5 block text-xs text-muted" data-testid="flap-pair">
            <span className="font-sans font-medium text-fg">{shortHash(change.from_path_hash)}</span> <span aria-hidden="true">&#8644;</span>
            <span className="sr-only">and</span> <span className="font-sans font-medium text-fg">{shortHash(change.to_path_hash)}</span>
            {from && to ? (
              <span className="block break-all">
                {chainLabel(from)} / {chainLabel(to)}
              </span>
            ) : null}
          </span>
        ) : null}
      </span>
    </Link>
  );
}

/** Fleet-wide route changes with agent, target, kind and time-range filters kept in the URL. */
export function ChangesPage() {
  useDocumentTitle("Route changes");
  const [params, setParams] = useSearchParams();
  const agentId = params.get("agent") ?? "";
  const targetId = params.get("target") ?? "";
  const kindParam = params.get("kind");
  const kind = isChangeKind(kindParam) ? kindParam : undefined;
  const rangeParam = params.get("range");
  const range: RangeKey = isRangeKey(rangeParam) ? rangeParam : DEFAULT_RANGE;

  const flappingOnly = params.get("flapping") === "1";

  const agents = useAgents();
  const targets = useTargets();
  // Part of the query key: recomputed only when the range changes.
  const since = useMemo(() => rangeSince(range), [range]);
  const changes = useRouteChanges({
    agent_id: agentId || undefined,
    target_id: targetId || undefined,
    kind,
    since,
    limit: LIMIT,
  });

  const filtered = agentId !== "" || targetId !== "" || kind !== undefined || range !== DEFAULT_RANGE || flappingOnly;

  function setParam(key: string, value: string) {
    setParams(
      (prev) => {
        const next = new URLSearchParams(prev);
        if (value === "") next.delete(key);
        else next.set(key, value);
        return next;
      },
      { replace: true },
    );
  }
  const onChange = (key: string) => (e: { target: { value: string } }) => setParam(key, e.target.value);

  const rows = useMemo(() => (changes.data ?? []).filter((c) => !flappingOnly || c.flapping), [changes.data, flappingOnly]);
  const flips = useMemo(() => flipCounts(rows), [rows]);

  return (
    <>
      <PageHeader title="Route changes" subtitle="Path, AS-path, latency and reachability changes across all agents." />

      <div className="mb-4 flex flex-wrap items-center gap-2" role="search" aria-label="Filter route changes">
        <FilterSelect label="Agent" value={agentId} onChange={onChange("agent")}>
          <option value="">All agents</option>
          {agents.data?.map((a) => (
            <option key={a.id} value={a.id}>
              {a.name}
            </option>
          ))}
        </FilterSelect>
        <FilterSelect label="Target" value={targetId} onChange={onChange("target")}>
          <option value="">All targets</option>
          {targets.data?.map((t) => (
            <option key={t.id} value={t.id}>
              {t.name}
            </option>
          ))}
        </FilterSelect>
        <FilterSelect label="Kind" value={kind ?? ""} onChange={onChange("kind")}>
          <option value="">All kinds</option>
          {ALL_KINDS.map((k) => (
            <option key={k} value={k}>
              {KIND_META[k].label}
            </option>
          ))}
        </FilterSelect>
        <FilterSelect label="Time range" value={range} onChange={onChange("range")}>
          {RANGES.map((r) => (
            <option key={r.key} value={r.key}>
              Last {r.label}
            </option>
          ))}
        </FilterSelect>
        <label className="inline-flex h-8 items-center gap-1.5 text-[13px]">
          <input type="checkbox" checked={flappingOnly} onChange={(e) => setParam("flapping", e.target.checked ? "1" : "")} />
          Flapping only
        </label>
        {filtered ? (
          <Button size="sm" variant="ghost" onClick={() => setParams({}, { replace: true })}>
            Clear filters
          </Button>
        ) : null}
        <span className="tnum ml-auto text-xs text-muted" aria-live="polite">
          {changes.data ? `${rows.length}${rows.length >= LIMIT ? "+" : ""} change${rows.length === 1 ? "" : "s"}` : ""}
        </span>
      </div>

      <Card aria-label="Route changes">
        {changes.isPending ? (
          <div className="p-4">
            <SkeletonRows rows={6} />
          </div>
        ) : changes.isError ? (
          <ErrorState error={changes.error} onRetry={() => void changes.refetch()} />
        ) : rows.length === 0 ? (
          <EmptyState
            icon="changes"
            title={filtered ? "No changes match these filters" : "No route changes yet"}
            action={
              filtered ? (
                <Button onClick={() => setParams({}, { replace: true })}>Clear filters</Button>
              ) : undefined
            }
          >
            {filtered ? "Try a longer time range or fewer filters." : "Routes have been stable since measurements started."}
          </EmptyState>
        ) : (
          <TableWrap label="Route changes">
            <thead>
              <tr>
                <Th>When</Th>
                <Th>Change</Th>
                <Th>Agent</Th>
                <Th>Target</Th>
                <Th>Path</Th>
              </tr>
            </thead>
            <tbody>
              {rows.map((c) => {
                return (
                  <Tr key={c.id} className="hover:bg-surface-2" data-testid="change-row">
                    <Td className="whitespace-nowrap">
                      <Time iso={c.at} />
                    </Td>
                    <Td>
                      <ChangeCell change={c} flips={flips.get(c.id)} />
                    </Td>
                    <Td>
                      <Link to={`/agents/${c.agent_id}`} className="hover:underline">
                        {c.agent_name}
                      </Link>
                    </Td>
                    <Td>
                      <Link to={`/targets/${c.target_id}`} className="mono text-[13px] hover:underline">
                        {c.target_name}
                      </Link>
                    </Td>
                    <Td className="mono text-[13px] whitespace-nowrap text-muted">
                      <span className="block">
                        <span className="font-sans text-xs text-faint">from</span> {shortHash(c.from_path_hash)}
                      </span>
                      <span className="block">
                        <span className="font-sans text-xs text-faint">to</span> {shortHash(c.to_path_hash)}
                      </span>
                    </Td>
                  </Tr>
                );
              })}
            </tbody>
          </TableWrap>
        )}
      </Card>
    </>
  );
}
