import { Link, useSearchParams } from "react-router";
import { useAgents, useCan } from "../api/hooks";
import type { Agent } from "../api/types";
import { AgentStatus, ConfigApplied } from "../components/AgentStatus";
import { JoinCommandDialog } from "../components/JoinCommandDialog";
import { Button } from "../components/ui/Button";
import { Card } from "../components/ui/Card";
import { SkeletonRows } from "../components/ui/Skeleton";
import { EmptyState, ErrorState } from "../components/ui/States";
import { TableWrap, Td, Th, Tr } from "../components/ui/Table";
import { PageHeader } from "../components/ui/PageHeader";
import { Time } from "../components/ui/Time";
import { useDocumentTitle } from "../hooks/useDocumentTitle";
import { EMPTY } from "../lib/format";

const STATUS_FILTERS = ["online", "offline", "disabled"] as const;
type StatusFilter = (typeof STATUS_FILTERS)[number];

function isStatusFilter(v: string | null): v is StatusFilter {
  return v !== null && (STATUS_FILTERS as readonly string[]).includes(v);
}

/** Matches the overview tiles: offline means enabled but not connected; disabled agents are their own group. */
export function matchesStatus(a: Pick<Agent, "online" | "status">, f: StatusFilter): boolean {
  if (f === "disabled") return a.status === "disabled";
  if (a.status === "disabled") return false;
  return f === "online" ? a.online : !a.online;
}

/** Fleet table plus the "Add agent" enrollment flow (`/agents?add=1` opens the dialog). */
export function AgentsPage() {
  useDocumentTitle("Agents");
  const agents = useAgents();
  const canManage = useCan("admin");
  const [params, setParams] = useSearchParams();
  const adding = params.get("add") === "1";
  const statusParam = params.get("status");
  const status = isStatusFilter(statusParam) ? statusParam : undefined;
  const rows = (agents.data ?? []).filter((a) => !status || matchesStatus(a, status));
  const clearStatus = () =>
    setParams(
      (prev) => {
        const next = new URLSearchParams(prev);
        next.delete("status");
        return next;
      },
      { replace: true },
    );
  const setAdding = (open: boolean) =>
    setParams(
      (prev) => {
        const next = new URLSearchParams(prev);
        if (open) next.set("add", "1");
        else next.delete("add");
        return next;
      },
      { replace: true },
    );

  const addButton = canManage ? (
    <Button variant="primary" icon="plus" onClick={() => setAdding(true)}>
      Add agent
    </Button>
  ) : null;

  return (
    <>
      <PageHeader title="Agents" subtitle="Machines that run the traceroutes and report back." actions={addButton} />
      {status ? (
        <p className="mb-3 flex flex-wrap items-center gap-2 text-sm text-muted">
          Showing {status} agents ({rows.length}).
          <Button size="sm" variant="ghost" onClick={clearStatus}>
            Show all agents
          </Button>
        </p>
      ) : null}
      <Card>
        {agents.isPending ? (
          <div className="p-4">
            <SkeletonRows rows={5} />
          </div>
        ) : agents.isError ? (
          <ErrorState error={agents.error} onRetry={() => void agents.refetch()} />
        ) : agents.data.length === 0 ? (
          <EmptyState icon="agents" title="No agents enrolled" action={addButton}>
            {canManage ? "Create an enrollment token and run the join command on a Linux machine to add your first agent." : "An admin can add the first one."}
          </EmptyState>
        ) : rows.length === 0 ? (
          <EmptyState icon="agents" title={`No ${status ?? "matching"} agents`} action={<Button onClick={clearStatus}>Show all agents</Button>}>
            Every enrolled agent is in a different state.
          </EmptyState>
        ) : (
          <TableWrap label="Agents">
            <thead>
              <tr>
                <Th>Status</Th>
                <Th>Name</Th>
                <Th>Region</Th>
                <Th>Version</Th>
                <Th>Last seen</Th>
                <Th className="text-right">Targets</Th>
                <Th className="text-right">Backlog</Th>
                <Th>Config</Th>
              </tr>
            </thead>
            <tbody>
              {rows.map((a) => (
                <Tr key={a.id} className="hover:bg-surface-2" data-testid="agent-row">
                  <Td>
                    <AgentStatus agent={a} />
                  </Td>
                  <Td>
                    <Link to={`/agents/${a.id}`} className="font-medium text-accent hover:underline">
                      {a.name}
                    </Link>
                    <div className="mono text-xs text-muted">{a.hostname}</div>
                  </Td>
                  <Td>{a.region || EMPTY}</Td>
                  <Td className="mono text-[13px]">{a.version || EMPTY}</Td>
                  <Td>
                    <Time iso={a.last_seen_at} />
                  </Td>
                  <Td className="tnum text-right">{a.target_count}</Td>
                  <Td className="tnum text-right">{a.outbox_backlog.toLocaleString("en-US")}</Td>
                  <Td>
                    <ConfigApplied agent={a} />
                  </Td>
                </Tr>
              ))}
            </tbody>
          </TableWrap>
        )}
      </Card>
      <JoinCommandDialog open={adding && canManage} onClose={() => setAdding(false)} />
    </>
  );
}
