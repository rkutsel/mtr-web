import { useState } from "react";
import { Link, useNavigate, useParams } from "react-router";
import { useAgents, useLatestPoint, useRouteChanges, useTarget } from "../api/hooks";
import type { Agent, Target } from "../api/types";
import { AgentStatus } from "../components/AgentStatus";
import { LatestLoss, LatestRtt } from "../components/LatestStats";
import { Badge } from "../components/ui/Badge";
import { Card, CardHeader } from "../components/ui/Card";
import { PageHeader } from "../components/ui/PageHeader";
import { Skeleton, SkeletonRows } from "../components/ui/Skeleton";
import { EmptyState, ErrorState } from "../components/ui/States";
import { TableWrap, Td, Th, Tr } from "../components/ui/Table";
import { useDocumentTitle } from "../hooks/useDocumentTitle";
import { useInView } from "../hooks/useInView";
import { EMPTY, formatInterval, shortHash } from "../lib/format";
import { rangeSince } from "../lib/series";
import { agentsForTarget, countChangesByAgent, describeEndpoint } from "../lib/targets";

/** Route changes of one target in the last 24 h, fetched once for the whole matrix and counted per agent. */
const CHANGES_LIMIT = 1000;

type ChangeCount = { pending: boolean; failed: boolean; count: number; capped: boolean };

function MatrixRow({ agent, target, changes }: { agent: Agent; target: Target; changes: ChangeCount }) {
  const navigate = useNavigate();
  // Rows below the fold only request their latest point once they scroll near the viewport.
  const [rowRef, inView] = useInView<HTMLTableRowElement>();
  const latest = useLatestPoint(agent.id, target.id, inView);
  const href = `/paths/${agent.id}/${target.id}`;

  return (
    <Tr ref={rowRef} className="cursor-pointer hover:bg-surface-2" data-testid="matrix-row" onClick={() => void navigate(href)}>
      <Td>
        <Link to={href} className="font-medium text-accent hover:underline" onClick={(e) => e.stopPropagation()}>
          {agent.name}
        </Link>
        <div className="text-xs text-muted">{agent.region || EMPTY}</div>
      </Td>
      <Td>
        <AgentStatus agent={agent} />
      </Td>
      <Td className="text-right">
        <LatestRtt latest={latest} />
      </Td>
      <Td className="text-right">
        <LatestLoss latest={latest} />
      </Td>
      <Td className="mono text-[13px]">{latest.data ? shortHash(latest.data.path_hash) : EMPTY}</Td>
      <Td className="tnum text-right">
        {changes.pending ? (
          <Skeleton className="ml-auto h-4 w-6" />
        ) : changes.failed ? (
          <span className="text-faint" title="Could not load">
            {EMPTY}
          </span>
        ) : changes.count > 0 ? (
          <Badge tone="info">
            {changes.count}
            {changes.capped ? "+" : ""}
          </Badge>
        ) : (
          0
        )}
      </Td>
    </Tr>
  );
}

/** Agents x one target: latest RTT/loss, current path and 24 h change count. Rows open the path view. */
export function TargetDetailPage() {
  const { id = "" } = useParams();
  const target = useTarget(id);
  const agents = useAgents();
  const [since] = useState(() => rangeSince("24h"));
  const changes = useRouteChanges({ target_id: id, since, limit: CHANGES_LIMIT }, { enabled: id !== "" });
  useDocumentTitle(target.data?.name ?? "Target");

  if (target.isPending) {
    return (
      <>
        <PageHeader title={<Skeleton className="h-7 w-48" />} back={{ to: "/targets", label: "Targets" }} />
        <SkeletonRows rows={4} />
      </>
    );
  }
  if (target.isError) {
    return (
      <>
        <PageHeader title="Target" back={{ to: "/targets", label: "Targets" }} />
        <Card>
          <ErrorState error={target.error} onRetry={() => void target.refetch()} />
        </Card>
      </>
    );
  }

  const t = target.data;
  const rows = agents.data ? agentsForTarget(agents.data, t) : [];
  const counts = countChangesByAgent(changes.data);
  const capped = (changes.data?.length ?? 0) >= CHANGES_LIMIT;

  return (
    <>
      <PageHeader
        back={{ to: "/targets", label: "Targets" }}
        title={
          <span className="flex flex-wrap items-center gap-3">
            {t.name}
            {t.enabled ? <Badge tone="ok">Enabled</Badge> : <Badge>Paused</Badge>}
          </span>
        }
        subtitle={
          <span className="mono">
            {describeEndpoint(t)} · every {formatInterval(t.interval_s)} · {t.rounds} rounds
          </span>
        }
      />
      <Card aria-labelledby="matrix-title">
        <CardHeader title="Agents measuring this target" id="matrix-title" />
        {agents.isPending ? (
          <div className="p-4">
            <SkeletonRows rows={3} />
          </div>
        ) : agents.isError ? (
          <ErrorState error={agents.error} onRetry={() => void agents.refetch()} />
        ) : rows.length === 0 ? (
          <EmptyState icon="agents" title="No agents assigned">
            Edit the target and pick the agents that should measure it.
          </EmptyState>
        ) : (
          <TableWrap label="Agent matrix">
            <thead>
              <tr>
                <Th>Agent</Th>
                <Th>Status</Th>
                <Th className="text-right">Last RTT</Th>
                <Th className="text-right">Loss</Th>
                <Th>Path</Th>
                <Th className="text-right">Changes (24 h)</Th>
              </tr>
            </thead>
            <tbody>
              {rows.map((a) => (
                <MatrixRow
                  key={a.id}
                  agent={a}
                  target={t}
                  changes={{ pending: changes.isPending, failed: changes.isError && !changes.data, count: counts.get(a.id) ?? 0, capped }}
                />
              ))}
            </tbody>
          </TableWrap>
        )}
      </Card>
    </>
  );
}
