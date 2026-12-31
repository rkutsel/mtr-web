import { lazy, Suspense } from "react";
import { Link, useNavigate } from "react-router";
import { useAgents, useCan, useOverview } from "../api/hooks";
import { AgentList } from "../components/AgentList";
import { ChangeFeed } from "../components/ChangeFeed";
import { FleetTiles } from "../components/FleetTiles";
import { Card, CardHeader } from "../components/ui/Card";
import { Skeleton } from "../components/ui/Skeleton";
import { EmptyState, ErrorState } from "../components/ui/States";
import { PageHeader } from "../components/ui/PageHeader";
import { Button } from "../components/ui/Button";
import { useDocumentTitle } from "../hooks/useDocumentTitle";

// maplibre-gl is by far the largest dependency; load it only when the map is shown.
const AgentMap = lazy(() => import("../components/AgentMap").then((m) => ({ default: m.AgentMap })));

/** Fleet overview: KPI tiles, world map of agents and the live feed of route changes. */
export function OverviewPage() {
  useDocumentTitle("Overview");
  const overview = useOverview();
  const canManage = useCan("admin");
  const agents = useAgents();
  const navigate = useNavigate();

  const o = overview.data;

  return (
    <>
      <PageHeader title="Overview" subtitle="Fleet health and the latest routing changes." />

      {overview.isError && !o ? (
        <Card>
          <ErrorState error={overview.error} onRetry={() => void overview.refetch()} />
        </Card>
      ) : (
        o ? (
          <FleetTiles overview={o} />
        ) : (
          <div className="grid grid-cols-2 gap-3 lg:grid-cols-4" aria-label="Key figures" role="group">
            {Array.from({ length: 4 }, (_, i) => (
              <Skeleton key={i} className="h-[88px]" />
            ))}
          </div>
        )
      )}

      <div className="mt-5 grid grid-cols-[minmax(0,1fr)] gap-5 xl:grid-cols-[minmax(0,3fr)_minmax(0,2fr)]">
        <Card aria-labelledby="map-title" className="self-start">
          <CardHeader title="Agents" id="map-title">
            <Link to="/agents" className="text-[13px] text-accent hover:underline">
              {canManage ? "Manage agents" : "All agents"}
            </Link>
          </CardHeader>
          <div className="min-w-0 p-3">
            {agents.isPending ? (
              <Skeleton className="h-[360px]" />
            ) : agents.isError ? (
              <ErrorState error={agents.error} onRetry={() => void agents.refetch()} />
            ) : agents.data.length === 0 ? (
              <EmptyState
                icon="agents"
                title="No agents yet"
                action={
                  canManage ? (
                    <Button variant="primary" onClick={() => void navigate("/agents?add=1")}>
                      Add your first agent
                    </Button>
                  ) : null
                }
              >
                Agents run the traceroutes. Enroll one to start measuring.
              </EmptyState>
            ) : (
              <Suspense fallback={<Skeleton className="h-[360px]" />}>
                <AgentMap agents={agents.data} onSelect={(id) => void navigate(`/agents/${id}`)} />
              </Suspense>
            )}
          </div>
          {agents.data && agents.data.length > 0 ? <AgentList agents={agents.data} /> : null}
        </Card>

        <Card aria-labelledby="feed-title">
          <CardHeader title="Recent route changes" id="feed-title">
            <Link to="/changes" className="text-[13px] text-accent hover:underline">
              View all
            </Link>
          </CardHeader>
          {overview.isPending ? (
            <div className="p-4">
              <Skeleton className="h-48" />
            </div>
          ) : o && o.recent_changes.length > 0 ? (
            <ChangeFeed changes={o.recent_changes.slice(0, 12)} label="Recent route changes" />
          ) : (
            <EmptyState icon="changes" title="No route changes yet">
              Changes show up here as they are detected, live.
            </EmptyState>
          )}
        </Card>
      </div>
    </>
  );
}
