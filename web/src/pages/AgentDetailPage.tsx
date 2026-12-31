import { useState, type FormEvent } from "react";
import { Link, useNavigate, useParams } from "react-router";
import { useAgent, useCan, useDeleteAgent, useLatestPoint, useTargets, useUpdateAgent } from "../api/hooks";
import type { Agent, Target } from "../api/types";
import { AgentStatus, ConfigApplied } from "../components/AgentStatus";
import { LatestLoss, LatestRtt } from "../components/LatestStats";
import { Button } from "../components/ui/Button";
import { Card, CardHeader } from "../components/ui/Card";
import { ConfirmDialog } from "../components/ui/Dialog";
import { TextAreaField, TextField } from "../components/ui/Fields";
import { PageHeader } from "../components/ui/PageHeader";
import { Skeleton, SkeletonRows } from "../components/ui/Skeleton";
import { EmptyState, ErrorState } from "../components/ui/States";
import { TableWrap, Td, Th, Tr } from "../components/ui/Table";
import { Time } from "../components/ui/Time";
import { useDocumentTitle } from "../hooks/useDocumentTitle";
import { useInView } from "../hooks/useInView";
import { agentToForm, formsEqual, reconcileForm } from "../lib/agentForm";
import { daysUntil, EMPTY, formatAbsolute, formatInterval, pluralize } from "../lib/format";
import { toast } from "../lib/toastStore";
import { assignedTargets } from "../lib/targets";
import { validateAgentForm, type AgentFormValues } from "../lib/validation";
import { focusFirstInvalid } from "../lib/focus";

function AgentEditForm({ agent, readOnly }: { agent: Agent; readOnly: boolean }) {
  const update = useUpdateAgent(agent.id);
  const [form, setForm] = useState<AgentFormValues>(() => agentToForm(agent));
  // The server state the form was last in sync with; live updates are merged against it.
  const [base, setBase] = useState<AgentFormValues>(() => agentToForm(agent));
  const [conflicts, setConflicts] = useState<(keyof AgentFormValues)[]>([]);
  const [errors, setErrors] = useState<Partial<Record<keyof AgentFormValues, string>>>({});

  // Merge server-side changes (saves, other admins, live events) without discarding what is being typed.
  const incoming = agentToForm(agent);
  if (!formsEqual(incoming, base)) {
    const merged = reconcileForm(form, base, incoming);
    setBase(incoming);
    setForm(merged.form);
    if (merged.conflicts.length > 0) setConflicts((c) => [...new Set([...c, ...merged.conflicts])]);
  }

  const set = (key: keyof AgentFormValues) => (e: { target: { value: string } }) => setForm((f) => ({ ...f, [key]: e.target.value }));

  function submit(e: FormEvent) {
    e.preventDefault();
    const result = validateAgentForm(form);
    setErrors(result.errors);
    if (!result.ok) {
      focusFirstInvalid(e.currentTarget as HTMLFormElement);
      return;
    }
    update.mutate(result.value, {
      onSuccess: (saved) => {
        // Adopt the server's normalised values so our own save never reads as a conflict.
        const synced = agentToForm(saved);
        setBase(synced);
        setForm(synced);
        setConflicts([]);
        toast.success("Agent saved");
      },
    });
  }

  return (
    <form onSubmit={submit} noValidate className="flex flex-col gap-4 p-4" aria-label={readOnly ? "Agent properties" : "Edit agent"}>
      <fieldset disabled={readOnly} className="contents">
        <div className="grid gap-4 sm:grid-cols-2">
          <TextField label="Name" value={form.name} onChange={set("name")} error={errors.name} required autoComplete="off" />
          <TextField label="Region" value={form.region} onChange={set("region")} error={errors.region} placeholder="eu-west" autoComplete="off" />
          <TextField label="Latitude" inputMode="decimal" value={form.lat} onChange={set("lat")} error={errors.lat} placeholder="52.37" hint="Used to place the agent on the map." />
          <TextField label="Longitude" inputMode="decimal" value={form.lon} onChange={set("lon")} error={errors.lon} placeholder="4.90" />
        </div>
        <TextAreaField label="Labels" rows={3} value={form.labels} onChange={set("labels")} error={errors.labels} hint="One key=value per line." spellCheck={false} className="mono" />
        {conflicts.length > 0 ? (
          <p role="status" className="rounded-md border border-line bg-warn-soft px-3 py-2 text-sm text-warn" data-testid="agent-form-conflict">
            This agent was changed elsewhere while you were editing ({conflicts.join(", ")}). Your text is kept; saving overwrites the other change.
          </p>
        ) : null}
        {readOnly ? null : (
          <div>
            <Button type="submit" variant="primary" loading={update.isPending}>
              Save changes
            </Button>
          </div>
        )}
      </fieldset>
    </form>
  );
}

function TargetRow({ agentId, target, rejection }: { agentId: string; target: Target; rejection?: string }) {
  // Defer the latest-point request until the row is near the viewport (long target lists).
  const [rowRef, inView] = useInView<HTMLTableRowElement>();
  const latest = useLatestPoint(agentId, target.id, inView);
  return (
    <Tr ref={rowRef} className="hover:bg-surface-2" data-testid="assigned-target">
      <Td>
        <Link to={`/paths/${agentId}/${target.id}`} className="font-medium text-accent hover:underline">
          {target.name}
        </Link>
        <div className="mono text-xs text-muted">
          {target.host} · {target.protocol.toUpperCase()}
          {target.port ? `:${target.port}` : ""}
        </div>
        {rejection ? (
          <div className="mt-0.5 text-xs text-bad" data-testid="target-rejection">
            Rejected by this agent: {rejection}
          </div>
        ) : null}
      </Td>
      <Td className="tnum text-right">{formatInterval(target.interval_s)}</Td>
      <Td className="text-right">
        <LatestRtt latest={latest} />
      </Td>
      <Td className="text-right">
        <LatestLoss latest={latest} />
      </Td>
    </Tr>
  );
}

/** One agent: facts, editable properties, enable/disable, delete and assigned targets. */
export function AgentDetailPage() {
  const { id = "" } = useParams();
  const agent = useAgent(id);
  const targets = useTargets();
  const update = useUpdateAgent(id);
  const del = useDeleteAgent();
  const canManage = useCan("admin");
  const canTrace = useCan("operator");
  const navigate = useNavigate();
  const [confirmDelete, setConfirmDelete] = useState(false);
  useDocumentTitle(agent.data?.name ?? "Agent");

  if (agent.isPending) {
    return (
      <>
        <PageHeader title={<Skeleton className="h-7 w-48" />} back={{ to: "/agents", label: "Agents" }} />
        <SkeletonRows rows={4} />
      </>
    );
  }
  if (agent.isError) {
    return (
      <>
        <PageHeader title="Agent" back={{ to: "/agents", label: "Agents" }} />
        <Card>
          <ErrorState error={agent.error} onRetry={() => void agent.refetch()} />
        </Card>
      </>
    );
  }

  const a = agent.data;
  const mine = targets.data ? assignedTargets(targets.data, a.id) : [];
  const rejections = new Map(a.rejected_targets.map((r) => [r.target_id, r.reason]));
  const targetName = (id: string) => targets.data?.find((t) => t.id === id)?.name ?? id.slice(0, 8);
  const disabled = a.status === "disabled";
  const certDays = daysUntil(a.cert_not_after);

  return (
    <>
      <PageHeader
        back={{ to: "/agents", label: "Agents" }}
        title={
          <span className="flex flex-wrap items-center gap-3">
            {a.name}
            <span className="text-sm font-normal">
              <AgentStatus agent={a} />
            </span>
          </span>
        }
        subtitle={<span className="mono">{a.hostname}</span>}
        actions={
          <>
            {canTrace ? (
              <Link
                to={`/mtr?agent=${a.id}`}
                className="inline-flex h-9 items-center gap-1.5 rounded-md border border-line-strong bg-surface px-3 text-sm font-medium hover:bg-surface-2"
              >
                Run MTR
              </Link>
            ) : null}
            {canManage ? (
              <>
                <Button
                  loading={update.isPending}
                  onClick={() => update.mutate({ status: disabled ? "active" : "disabled" }, { onSuccess: () => toast.success(disabled ? "Agent enabled" : "Agent disabled") })}
                >
                  {disabled ? "Enable" : "Disable"}
                </Button>
                <Button variant="danger" icon="trash" onClick={() => setConfirmDelete(true)}>
                  Delete
                </Button>
              </>
            ) : null}
          </>
        }
      />

      <div className="grid gap-5 xl:grid-cols-[minmax(0,3fr)_minmax(0,2fr)]">
        <Card aria-labelledby="edit-title">
          <CardHeader title="Properties" id="edit-title" />
          <AgentEditForm key={a.id} agent={a} readOnly={!canManage} />
        </Card>

        <Card aria-labelledby="facts-title">
          <CardHeader title="Status" id="facts-title" />
          <dl className="grid grid-cols-[auto_1fr] gap-x-6 gap-y-2.5 p-4 text-sm">
            <dt className="text-muted">Version</dt>
            <dd className="mono">{a.version || EMPTY}</dd>
            <dt className="text-muted">Platform</dt>
            <dd>{[a.os, a.arch].filter(Boolean).join(" / ") || EMPTY}</dd>
            <dt className="text-muted">Last seen</dt>
            <dd>
              <Time iso={a.last_seen_at} />
            </dd>
            <dt className="text-muted">Last address</dt>
            <dd className="mono">{a.last_ip ?? EMPTY}</dd>
            <dt className="text-muted">Connected since</dt>
            <dd>
              <Time iso={a.connected_since} />
            </dd>
            <dt className="text-muted">Config</dt>
            <dd className="flex items-center gap-2">
              <ConfigApplied agent={a} />
              <span className="tnum text-xs text-muted">
                v{a.config_applied_version} of v{a.config_version}
              </span>
            </dd>
            <dt className="text-muted">Outbox backlog</dt>
            <dd className="tnum">{a.outbox_backlog.toLocaleString("en-US")}</dd>
            <dt className="text-muted">Certificate</dt>
            <dd title={formatAbsolute(a.cert_not_after)}>
              {certDays < 0 ? "Expired" : `Valid for ${pluralize(certDays, "day")}`}
            </dd>
            <dt className="text-muted">Enrolled</dt>
            <dd>
              <Time iso={a.created_at} />
            </dd>
          </dl>
          {a.rejected_targets.length > 0 ? (
            <div className="border-t border-line p-4 text-sm">
              <p className="font-medium text-bad">Targets rejected by this agent</p>
              <ul className="mt-1 list-disc pl-5 text-muted">
                {a.rejected_targets.map((r) => (
                  <li key={r.target_id}>
                    <span className="font-medium text-fg">{targetName(r.target_id)}</span>: {r.reason}
                  </li>
                ))}
              </ul>
            </div>
          ) : null}
        </Card>
      </div>

      <Card className="mt-5" aria-labelledby="assigned-title">
        <CardHeader title="Assigned targets" id="assigned-title" />
        {targets.isPending ? (
          <div className="p-4">
            <SkeletonRows rows={3} />
          </div>
        ) : targets.isError ? (
          <ErrorState error={targets.error} onRetry={() => void targets.refetch()} />
        ) : mine.length === 0 ? (
          <EmptyState
            icon="targets"
            title="No targets assigned"
            action={
              <Link to="/targets" className="text-sm font-medium text-accent hover:underline">
                Go to targets
              </Link>
            }
          >
            Create a target and include this agent to start measuring.
          </EmptyState>
        ) : (
          <TableWrap label="Assigned targets">
            <thead>
              <tr>
                <Th>Target</Th>
                <Th className="text-right">Interval</Th>
                <Th className="text-right">Last RTT</Th>
                <Th className="text-right">Loss</Th>
              </tr>
            </thead>
            <tbody>
              {mine.map((t) => (
                <TargetRow key={t.id} agentId={a.id} target={t} rejection={rejections.get(t.id)} />
              ))}
            </tbody>
          </TableWrap>
        )}
      </Card>

      <ConfirmDialog
        open={confirmDelete}
        title={`Delete ${a.name}?`}
        confirmLabel="Delete agent"
        busy={del.isPending}
        onCancel={() => setConfirmDelete(false)}
        onConfirm={() =>
          del.mutate(a.id, {
            onSuccess: () => {
              toast.success("Agent deleted");
              void navigate("/agents", { replace: true });
            },
            onSettled: () => setConfirmDelete(false),
          })
        }
      >
        Its certificate stops working and its measurement history is removed. The machine must be enrolled again to come back.
      </ConfirmDialog>
    </>
  );
}
