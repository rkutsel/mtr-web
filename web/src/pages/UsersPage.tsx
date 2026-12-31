import { useState, type FormEvent } from "react";
import { useCan, useCreateUser, useMe, useResetUserPassword, useUpdateUser, useUsers } from "../api/hooks";
import type { Role, User } from "../api/types";
import { Badge } from "../components/ui/Badge";
import { Button } from "../components/ui/Button";
import { Card } from "../components/ui/Card";
import { CopyButton } from "../components/ui/CopyButton";
import { ConfirmDialog, Dialog } from "../components/ui/Dialog";
import { FilterSelect, SelectField, TextField } from "../components/ui/Fields";
import { PageHeader } from "../components/ui/PageHeader";
import { SkeletonRows } from "../components/ui/Skeleton";
import { EmptyState, ErrorState, errorMessage } from "../components/ui/States";
import { TableWrap, Td, Th, Tr } from "../components/ui/Table";
import { Time } from "../components/ui/Time";
import { useDocumentTitle } from "../hooks/useDocumentTitle";
import { ROLES } from "../lib/roles";
import { toast } from "../lib/toastStore";

/** A password the server generated and will not show again. */
type Issued = { username: string; password: string };
type Confirm = { action: "disable" | "reset"; user: User };

const roleOptions = ROLES.map((r) => (
  <option key={r.role} value={r.role}>
    {r.label}
  </option>
));

function AddUserForm({ onCancel, onCreated }: { onCancel: () => void; onCreated: (issued: Issued) => void }) {
  const create = useCreateUser();
  const [username, setUsername] = useState("");
  const [role, setRole] = useState<Role>("viewer");

  function submit(e: FormEvent) {
    e.preventDefault();
    if (create.isPending) return;
    create.mutate({ username: username.trim(), role }, { onSuccess: (r) => onCreated({ username: r.user.username, password: r.password }) });
  }

  return (
    <form onSubmit={submit} noValidate className="flex flex-col gap-4">
      <TextField
        label="Username"
        required
        autoFocus
        autoComplete="off"
        spellCheck={false}
        value={username}
        error={create.isError ? errorMessage(create.error) : undefined}
        onChange={(e) => setUsername(e.target.value)}
      />
      <SelectField label="Role" value={role} hint={ROLES.find((r) => r.role === role)?.can} onChange={(e) => setRole(e.target.value as Role)}>
        {roleOptions}
      </SelectField>
      <div className="flex justify-end gap-2">
        <Button onClick={onCancel}>Cancel</Button>
        <Button type="submit" variant="primary" loading={create.isPending} disabled={username.trim() === ""}>
          Add user
        </Button>
      </div>
    </form>
  );
}

function IssuedPassword({ issued, onClose }: { issued: Issued; onClose: () => void }) {
  return (
    <div className="flex flex-col gap-4">
      <p role="status" className="rounded-md border border-warn bg-warn-soft px-3 py-2 text-sm">
        Copy this password now and pass it on safely. It is shown only once.
      </p>
      <div className="flex items-center justify-between gap-3">
        <code data-testid="issued-password" className="mono min-w-0 rounded-md border border-line bg-surface-2 px-3 py-2 text-sm break-all">
          {issued.password}
        </code>
        <CopyButton text={issued.password} />
      </div>
      <p className="text-xs text-muted">After signing in, {issued.username} can choose another one with Change password.</p>
      <div className="flex justify-end">
        <Button variant="primary" onClick={onClose}>
          Done
        </Button>
      </div>
    </div>
  );
}

/** Accounts and their roles, for admins. Users are disabled, never deleted. */
export function UsersPage() {
  useDocumentTitle("Users");
  const me = useMe();
  const isAdmin = useCan("admin");
  const users = useUsers(isAdmin);
  const update = useUpdateUser();
  const reset = useResetUserPassword();
  const [adding, setAdding] = useState(false);
  const [issued, setIssued] = useState<Issued | null>(null);
  const [confirm, setConfirm] = useState<Confirm | null>(null);

  if (!isAdmin) {
    return (
      <>
        <PageHeader title="Users" />
        <Card>
          <EmptyState icon="users" title="Only admins can manage users">
            Ask an admin if you need an account or another role.
          </EmptyState>
        </Card>
      </>
    );
  }

  function runConfirmed() {
    if (!confirm) return;
    const { action, user } = confirm;
    const done = { onSettled: () => setConfirm(null) };
    if (action === "disable") {
      update.mutate({ id: user.id, patch: { disabled: true } }, { ...done, onSuccess: () => toast.success("User disabled", user.username) });
    } else {
      reset.mutate(user.id, { ...done, onSuccess: (r) => setIssued({ username: user.username, password: r.password }) });
    }
  }

  return (
    <>
      <PageHeader
        title="Users"
        subtitle="People who can sign in, and what they may do."
        actions={
          <Button variant="primary" icon="plus" onClick={() => setAdding(true)}>
            Add user
          </Button>
        }
      />
      <Card>
        {users.isPending ? (
          <div className="p-4">
            <SkeletonRows rows={3} />
          </div>
        ) : users.isError ? (
          <ErrorState error={users.error} onRetry={() => void users.refetch()} />
        ) : (
          <TableWrap label="Users">
            <thead>
              <tr>
                <Th>Username</Th>
                <Th>Role</Th>
                <Th>State</Th>
                <Th>Created</Th>
                <Th>
                  <span className="sr-only">Actions</span>
                </Th>
              </tr>
            </thead>
            <tbody>
              {users.data.map((u) => {
                // Your own access is changed by another admin, so nobody locks themselves out by a slip.
                const own = u.id === me.data?.id;
                return (
                  <Tr key={u.id} className="hover:bg-surface-2" data-testid="user-row">
                    <Td className="font-medium">
                      {u.username} {own ? <Badge tone="info">You</Badge> : null}
                    </Td>
                    <Td>
                      {own ? (
                        ROLES.find((r) => r.role === u.role)?.label
                      ) : (
                        <FilterSelect
                          label={`Role of ${u.username}`}
                          className="w-32"
                          value={u.role}
                          disabled={update.isPending}
                          onChange={(e) =>
                            update.mutate(
                              { id: u.id, patch: { role: e.target.value as Role } },
                              { onSuccess: (saved) => toast.success("Role changed", `${saved.username} is now ${saved.role}`) },
                            )
                          }
                        >
                          {roleOptions}
                        </FilterSelect>
                      )}
                    </Td>
                    <Td>{u.disabled ? <Badge>Disabled</Badge> : <Badge tone="ok">Active</Badge>}</Td>
                    <Td>
                      <Time iso={u.created_at} />
                    </Td>
                    <Td>
                      {own ? null : (
                        <div className="flex justify-end gap-2">
                          <Button size="sm" onClick={() => setConfirm({ action: "reset", user: u })}>
                            Reset password
                          </Button>
                          {u.disabled ? (
                            <Button
                              size="sm"
                              onClick={() =>
                                update.mutate({ id: u.id, patch: { disabled: false } }, { onSuccess: () => toast.success("User enabled", u.username) })
                              }
                            >
                              Enable
                            </Button>
                          ) : (
                            <Button size="sm" onClick={() => setConfirm({ action: "disable", user: u })}>
                              Disable
                            </Button>
                          )}
                        </div>
                      )}
                    </Td>
                  </Tr>
                );
              })}
            </tbody>
          </TableWrap>
        )}
      </Card>

      <Dialog open={adding} onClose={() => setAdding(false)} title="Add user" description="The server creates the password." size="sm">
        <AddUserForm
          onCancel={() => setAdding(false)}
          onCreated={(created) => {
            setAdding(false);
            setIssued(created);
          }}
        />
      </Dialog>

      <Dialog open={issued !== null} onClose={() => setIssued(null)} title={`Password for ${issued?.username ?? ""}`} size="md">
        {issued ? <IssuedPassword issued={issued} onClose={() => setIssued(null)} /> : null}
      </Dialog>

      <ConfirmDialog
        open={confirm !== null}
        title={confirm?.action === "disable" ? `Disable ${confirm.user.username}?` : `Reset the password of ${confirm?.user.username ?? ""}?`}
        confirmLabel={confirm?.action === "disable" ? "Disable user" : "Reset password"}
        busy={update.isPending || reset.isPending}
        onCancel={() => setConfirm(null)}
        onConfirm={runConfirmed}
      >
        {confirm?.action === "disable"
          ? "They are signed out everywhere right away and cannot sign in until you enable them. Enrollment tokens they created keep working until they expire."
          : "They are signed out everywhere right away. You get a new password to pass on."}
      </ConfirmDialog>
    </>
  );
}
