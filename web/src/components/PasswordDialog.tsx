import { useState, type FormEvent } from "react";
import { useChangePassword } from "../api/hooks";
import { checkNewPassword } from "../lib/password";
import { toast } from "../lib/toastStore";
import { Button } from "./ui/Button";
import { Dialog } from "./ui/Dialog";
import { TextField } from "./ui/Fields";
import { errorMessage } from "./ui/States";

/** Changes the password of the signed-in user. The server ends all of the user's other sessions. */
export function PasswordDialog({ open, onClose, username }: { open: boolean; onClose: () => void; username: string }) {
  return (
    <Dialog open={open} onClose={onClose} title="Change password" description="This signs you out everywhere else." size="sm">
      <PasswordForm onClose={onClose} username={username} />
    </Dialog>
  );
}

function PasswordForm({ onClose, username }: { onClose: () => void; username: string }) {
  const change = useChangePassword();
  const [current, setCurrent] = useState("");
  const [next, setNext] = useState("");
  const [repeat, setRepeat] = useState("");
  const [submitted, setSubmitted] = useState(false);
  const errors = submitted ? checkNewPassword(current, next, repeat) : {};

  function submit(e: FormEvent) {
    e.preventDefault();
    if (change.isPending) return;
    setSubmitted(true);
    if (Object.keys(checkNewPassword(current, next, repeat)).length > 0) return;
    change.mutate(
      { current_password: current, new_password: next },
      {
        onSuccess: () => {
          toast.success("Password changed");
          onClose();
        },
      },
    );
  }

  return (
    <form onSubmit={submit} noValidate className="flex flex-col gap-4">
      {/* Tells password managers which account to update. */}
      <input type="text" name="username" autoComplete="username" value={username} readOnly hidden />
      <TextField
        label="Current password"
        type="password"
        autoComplete="current-password"
        autoFocus
        required
        value={current}
        error={errors.current}
        onChange={(e) => setCurrent(e.target.value)}
      />
      <TextField
        label="New password"
        type="password"
        autoComplete="new-password"
        required
        value={next}
        error={errors.next}
        hint="At least 12 characters."
        onChange={(e) => setNext(e.target.value)}
      />
      <TextField
        label="Repeat new password"
        type="password"
        autoComplete="new-password"
        required
        value={repeat}
        error={errors.repeat}
        onChange={(e) => setRepeat(e.target.value)}
      />
      {change.isError ? (
        <p role="alert" className="rounded-md bg-bad-soft px-3 py-2 text-sm text-bad">
          {errorMessage(change.error)}
        </p>
      ) : null}
      <div className="flex justify-end gap-2">
        <Button onClick={onClose}>Cancel</Button>
        <Button type="submit" variant="primary" loading={change.isPending}>
          Change password
        </Button>
      </div>
    </form>
  );
}
