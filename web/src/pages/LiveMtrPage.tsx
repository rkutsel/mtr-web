import { useEffect, useRef, useState, type FormEvent } from "react";
import { Link, useSearchParams } from "react-router";
import { cancelMtr, useAgents, useCan, useSettings, useStartMtr } from "../api/hooks";
import { useAdhocStream } from "../api/adhoc";
import type { Agent, StartedMtrSession } from "../api/types";
import { MtrTable } from "../components/MtrTable";
import { Badge, StatusDot } from "../components/ui/Badge";
import { Button } from "../components/ui/Button";
import { Card, CardHeader } from "../components/ui/Card";
import { CheckboxField, SelectField, TextField } from "../components/ui/Fields";
import { PageHeader } from "../components/ui/PageHeader";
import { SkeletonRows } from "../components/ui/Skeleton";
import { EmptyState, ErrorState } from "../components/ui/States";
import { useDocumentTitle } from "../hooks/useDocumentTitle";
import { agentUnavailableReason, selectUsableAgents } from "../lib/targets";
import { toast } from "../lib/toastStore";
import { LIMITS, PROTOCOLS, parseIntField, validateMtrForm, type FieldErrors, type MtrFormValues } from "../lib/validation";
import { focusFirstInvalid } from "../lib/focus";

type FormErrors = FieldErrors<keyof MtrFormValues | "agents">;

const INITIAL_FORM: MtrFormValues = { host: "", protocol: "icmp", port: "", rounds: "10", max_ttl: "30" };

/** One streaming table for one agent's session. */
function SessionPanel({ session, agentName }: { session: StartedMtrSession; agentName: string }) {
  const stream = useAdhocStream(session.session_id);
  const [stopping, setStopping] = useState(false);
  const update = stream.update;
  const failure = session.error ?? update?.error ?? null;
  const running = session.session_id !== null && !stream.finished && failure === null;
  const sessionId = session.session_id;

  async function stop() {
    if (!sessionId) return;
    setStopping(true);
    try {
      await cancelMtr(sessionId);
    } catch (err) {
      setStopping(false);
      toast.error("Could not stop the session", err instanceof Error ? err.message : undefined);
    }
  }

  let status: React.ReactNode;
  if (failure) status = <Badge tone="bad">Failed</Badge>;
  else if (stream.connectionError && !update?.done) status = <Badge tone="warn">Disconnected</Badge>;
  else if (update?.done) status = <Badge tone="ok">Done</Badge>;
  else if (stopping) status = <Badge tone="warn">Stopping</Badge>;
  else status = <Badge tone="info">{update ? "Running" : "Waiting for agent"}</Badge>;

  return (
    <Card aria-label={`MTR from ${agentName}`} className="mb-4" data-testid="mtr-session">
      <CardHeader
        title={
          <span className="flex flex-wrap items-center gap-2">
            <Link to={`/agents/${session.agent_id}`} className="hover:underline">
              {agentName}
            </Link>
            {status}
          </span>
        }
      >
        {update ? (
          <span className="tnum text-xs text-muted" aria-live="off">
            round {update.round} of {update.total_rounds}
            {update.resolved_ip ? (
              <>
                {" "}
                · <span className="mono">{update.resolved_ip}</span>
              </>
            ) : null}
          </span>
        ) : null}
        {running ? (
          <Button size="sm" variant="secondary" icon="stop" onClick={() => void stop()} disabled={stopping} aria-label={`Stop MTR on ${agentName}`}>
            Stop
          </Button>
        ) : null}
      </CardHeader>
      {failure ? (
        <div role="alert" className="border-b border-line bg-bad-soft px-4 py-3 text-sm text-bad">
          {failure}
        </div>
      ) : null}
      {stream.connectionError && !update?.done && !failure ? (
        <div role="status" className="border-b border-line bg-warn-soft px-4 py-3 text-sm text-warn">
          {stream.connectionError} The table below shows the last update received.
        </div>
      ) : null}
      {update && update.hops.length > 0 ? (
        <MtrTable hops={update.hops} label={`MTR from ${agentName}`} running={running} />
      ) : failure ? null : (
        <div className="p-4" aria-busy="true">
          <SkeletonRows rows={3} />
        </div>
      )}
    </Card>
  );
}

function AgentPicker({
  agents,
  selected,
  onToggle,
  error,
}: {
  agents: readonly Agent[];
  selected: readonly string[];
  onToggle: (id: string, checked: boolean) => void;
  error?: string;
}) {
  return (
    <fieldset className="flex flex-col gap-2 rounded-md border border-line p-3" aria-describedby={error ? "mtr-agents-error" : undefined}>
      <legend className="px-1 text-[13px] font-medium">Agents</legend>
      <div className="grid gap-1.5 sm:grid-cols-2 lg:grid-cols-3">
        {agents.map((a) => {
          const reason = agentUnavailableReason(a);
          const usable = reason === null;
          return (
            <CheckboxField
              key={a.id}
              label={
                <span className="flex items-center gap-2">
                  {a.name}
                  <StatusDot tone={usable ? "ok" : "idle"} label={a.status === "disabled" ? "Disabled" : a.online ? "Online" : "Offline"} />
                </span>
              }
              hint={reason ?? (a.region || undefined)}
              checked={selected.includes(a.id)}
              disabled={!usable}
              onChange={(e) => onToggle(a.id, e.target.checked)}
            />
          );
        })}
      </div>
      <p className="text-xs text-muted">Only online, enabled agents can run traces.</p>
      {error ? (
        <p id="mtr-agents-error" role="alert" className="text-xs text-bad">
          {error}
        </p>
      ) : null}
    </fieldset>
  );
}

/** On-demand mtr from one or more agents, streamed round by round. */
export function LiveMtrPage() {
  useDocumentTitle("Live MTR");
  const [params] = useSearchParams();
  const agents = useAgents();
  const settings = useSettings();
  const start = useStartMtr();
  const canTrace = useCan("operator");

  const [selected, setSelected] = useState<string[]>(() => params.getAll("agent"));
  const [form, setForm] = useState<MtrFormValues>(INITIAL_FORM);
  const [errors, setErrors] = useState<FormErrors>({});
  const [sessions, setSessions] = useState<{ batch: number; items: StartedMtrSession[] }>({ batch: 0, items: [] });
  const resultsRef = useRef<HTMLDivElement>(null);

  // The form is tall on a phone and the results start below the fold: bring them into view.
  useEffect(() => {
    if (sessions.batch > 0) resultsRef.current?.scrollIntoView?.({ block: "start" });
  }, [sessions.batch]);

  const field = <K extends keyof MtrFormValues>(key: K, value: MtrFormValues[K]) => setForm((f) => ({ ...f, [key]: value }));
  // `selected` may hold stale or URL-supplied ids; only known, online, enabled agents are used.
  const chosen = selectUsableAgents(selected, agents.data);
  const usesPort = form.protocol !== "icmp";
  const agentName = (id: string) => agents.data?.find((a) => a.id === id)?.name ?? "Agent";

  function toggle(id: string, checked: boolean) {
    setSelected((cur) => (checked ? [...cur, id] : cur.filter((a) => a !== id)));
  }

  function submit(e: FormEvent) {
    e.preventDefault();
    const found = validateMtrForm(form, chosen.length, { allowPrivate: settings.data?.allow_private_targets ?? false });
    setErrors(found);
    if (Object.keys(found).length > 0) {
      focusFirstInvalid(e.currentTarget as HTMLFormElement);
      return;
    }
    const port = usesPort ? parseIntField(form.port) : null;
    start.mutate(
      {
        agent_ids: chosen,
        host: form.host.trim(),
        protocol: form.protocol,
        ...(port !== null ? { port } : {}),
        rounds: parseIntField(form.rounds) ?? 10,
        max_ttl: parseIntField(form.max_ttl) ?? 30,
      },
      { onSuccess: (res) => setSessions((prev) => ({ batch: prev.batch + 1, items: res.sessions })) },
    );
  }

  if (!canTrace) {
    return (
      <>
        <PageHeader title="Live MTR" />
        <Card>
          <EmptyState icon="mtr" title="Live traces need the operator role">
            Ask an admin to change your role.
          </EmptyState>
        </Card>
      </>
    );
  }

  return (
    <>
      <PageHeader title="Live MTR" subtitle="Run a traceroute with live statistics from one or more agents, right now." />

      <Card aria-labelledby="mtr-form-title" className="mb-5">
        <CardHeader title="New trace" id="mtr-form-title" />
        <form onSubmit={submit} noValidate className="flex flex-col gap-4 p-4">
          {agents.isPending ? (
            <SkeletonRows rows={2} />
          ) : agents.isError ? (
            <ErrorState error={agents.error} onRetry={() => void agents.refetch()} />
          ) : agents.data.length === 0 ? (
            <EmptyState icon="agents" title="No agents yet" action={<Link to="/agents?add=1" className="text-accent hover:underline">Add an agent</Link>}>
              Live traces run from an agent, so enroll one first.
            </EmptyState>
          ) : (
            <AgentPicker agents={agents.data} selected={chosen} onToggle={toggle} error={errors.agents} />
          )}

          <div className="grid gap-4 sm:grid-cols-2 lg:grid-cols-[2fr_1fr_1fr_1fr_1fr]">
            <TextField
              label="Host"
              value={form.host}
              onChange={(e) => field("host", e.target.value)}
              error={errors.host}
              placeholder="1.1.1.1 or example.com"
              autoComplete="off"
              spellCheck={false}
              maxLength={LIMITS.maxHostLen}
              fieldClassName="sm:col-span-2 lg:col-span-1"
              required
            />
            <SelectField label="Protocol" value={form.protocol} onChange={(e) => field("protocol", e.target.value as MtrFormValues["protocol"])}>
              {PROTOCOLS.map((p) => (
                <option key={p} value={p}>
                  {p.toUpperCase()}
                </option>
              ))}
            </SelectField>
            <TextField
              label="Port"
              inputMode="numeric"
              value={usesPort ? form.port : ""}
              onChange={(e) => field("port", e.target.value)}
              error={errors.port}
              disabled={!usesPort}
              placeholder={usesPort ? "default" : "n/a"}
            />
            <TextField label="Rounds" inputMode="numeric" value={form.rounds} onChange={(e) => field("rounds", e.target.value)} error={errors.rounds} hint={`${LIMITS.minRounds} to ${LIMITS.maxRounds}`} />
            <TextField label="Max TTL" inputMode="numeric" value={form.max_ttl} onChange={(e) => field("max_ttl", e.target.value)} error={errors.max_ttl} hint={`${LIMITS.minTtl} to ${LIMITS.maxTtl}`} />
          </div>

          <div className="flex justify-end">
            <Button type="submit" variant="primary" icon="play" loading={start.isPending} disabled={agents.data?.length === 0}>
              Start trace
            </Button>
          </div>
        </form>
      </Card>

      {sessions.items.length === 0 ? (
        <EmptyState icon="mtr" title="No trace running">
          Pick agents and a host above, then start a trace. Results stream in one round at a time.
        </EmptyState>
      ) : (
        <div ref={resultsRef} aria-label="Trace results" className="scroll-mt-4">
          {sessions.items.map((s) => (
            <SessionPanel key={`${sessions.batch}-${s.agent_id}`} session={s} agentName={agentName(s.agent_id)} />
          ))}
        </div>
      )}
    </>
  );
}
