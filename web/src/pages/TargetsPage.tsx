import { useState } from "react";
import { Link } from "react-router";
import { useCan, useDeleteTarget, useTargets } from "../api/hooks";
import type { Target } from "../api/types";
import { TargetForm } from "../components/TargetForm";
import { Badge } from "../components/ui/Badge";
import { Button, IconButton } from "../components/ui/Button";
import { Card } from "../components/ui/Card";
import { ConfirmDialog, Dialog } from "../components/ui/Dialog";
import { PageHeader } from "../components/ui/PageHeader";
import { SkeletonRows } from "../components/ui/Skeleton";
import { EmptyState, ErrorState } from "../components/ui/States";
import { TableWrap, Td, Th, Tr } from "../components/ui/Table";
import { useDocumentTitle } from "../hooks/useDocumentTitle";
import { formatInterval, pluralize } from "../lib/format";
import { describeEndpoint } from "../lib/targets";
import { toast } from "../lib/toastStore";

type Editing = { mode: "create" } | { mode: "edit"; target: Target } | null;

/** Targets table with create/edit dialog and delete confirmation. */
export function TargetsPage() {
  useDocumentTitle("Targets");
  const targets = useTargets();
  const del = useDeleteTarget();
  const canEdit = useCan("operator");
  const [editing, setEditing] = useState<Editing>(null);
  const [deleting, setDeleting] = useState<Target | null>(null);

  const addButton = canEdit ? (
    <Button variant="primary" icon="plus" onClick={() => setEditing({ mode: "create" })}>
      Add target
    </Button>
  ) : null;

  return (
    <>
      <PageHeader title="Targets" subtitle="Hosts the agents trace on a schedule." actions={addButton} />
      <Card>
        {targets.isPending ? (
          <div className="p-4">
            <SkeletonRows rows={5} />
          </div>
        ) : targets.isError ? (
          <ErrorState error={targets.error} onRetry={() => void targets.refetch()} />
        ) : targets.data.length === 0 ? (
          <EmptyState icon="targets" title="No targets yet" action={addButton}>
            A target is a host or IP address that agents measure with a traceroute at a fixed interval.
          </EmptyState>
        ) : (
          <TableWrap label="Targets">
            <thead>
              <tr>
                <Th>Name</Th>
                <Th>Probe</Th>
                <Th className="text-right">Interval</Th>
                <Th className="text-right">Rounds</Th>
                <Th>Agents</Th>
                <Th>State</Th>
                {canEdit ? (
                  <Th>
                    <span className="sr-only">Actions</span>
                  </Th>
                ) : null}
              </tr>
            </thead>
            <tbody>
              {targets.data.map((t) => (
                <Tr key={t.id} className="hover:bg-surface-2" data-testid="target-row">
                  <Td>
                    <Link to={`/targets/${t.id}`} className="font-medium text-accent hover:underline">
                      {t.name}
                    </Link>
                  </Td>
                  <Td className="mono text-[13px]">{describeEndpoint(t)}</Td>
                  <Td className="tnum text-right">{formatInterval(t.interval_s)}</Td>
                  <Td className="tnum text-right">{t.rounds}</Td>
                  <Td>{t.all_agents ? "All agents" : pluralize(t.agent_ids.length, "agent")}</Td>
                  <Td>{t.enabled ? <Badge tone="ok">Enabled</Badge> : <Badge>Paused</Badge>}</Td>
                  {canEdit ? (
                    <Td>
                      <div className="flex justify-end">
                        <IconButton label={`Edit ${t.name}`} icon="edit" onClick={() => setEditing({ mode: "edit", target: t })} />
                        <IconButton label={`Delete ${t.name}`} icon="trash" onClick={() => setDeleting(t)} />
                      </div>
                    </Td>
                  ) : null}
                </Tr>
              ))}
            </tbody>
          </TableWrap>
        )}
      </Card>

      <Dialog
        open={editing !== null}
        onClose={() => setEditing(null)}
        title={editing?.mode === "edit" ? `Edit ${editing.target.name}` : "Add target"}
        description="Agents pick up changes within seconds."
        size="lg"
      >
        <TargetForm
          target={editing?.mode === "edit" ? editing.target : undefined}
          onCancel={() => setEditing(null)}
          onDone={(saved) => {
            toast.success(editing?.mode === "edit" ? "Target saved" : "Target created", saved.name);
            setEditing(null);
          }}
        />
      </Dialog>

      <ConfirmDialog
        open={deleting !== null}
        title={`Delete ${deleting?.name ?? "target"}?`}
        confirmLabel="Delete target"
        busy={del.isPending}
        onCancel={() => setDeleting(null)}
        onConfirm={() => {
          if (!deleting) return;
          del.mutate(deleting.id, {
            onSuccess: () => toast.success("Target deleted", deleting.name),
            onSettled: () => setDeleting(null),
          });
        }}
      >
        Agents stop measuring it right away and its history is removed.
      </ConfirmDialog>
    </>
  );
}
