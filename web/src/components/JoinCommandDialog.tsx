import { useState, type FormEvent } from "react";
import { useCreateEnrollmentToken, useSettings } from "../api/hooks";
import type { CreatedEnrollmentToken } from "../api/types";
import { LOCALHOST_WARNING, TROUBLESHOOTING, buildJoinCommand, localTrialCommand, systemdEnrollCommand, systemdSteps, usesLocalHost } from "../lib/join";
import { formatAbsolute } from "../lib/format";
import { LIMITS, validateTokenForm, type TokenFormValues } from "../lib/validation";
import { Button } from "./ui/Button";
import { CopyButton } from "./ui/CopyButton";
import { Dialog } from "./ui/Dialog";
import { Segmented } from "./ui/Segmented";
import { TextField } from "./ui/Fields";
import { focusFirstInvalid } from "../lib/focus";

type Props = { open: boolean; onClose: () => void };

/**
 * "Add agent" flow: creates an enrollment token, then shows the join command
 * (the secret is displayed once) and the systemd instructions to keep the
 * agent running. Closing after the token was created but before anything was
 * copied asks for confirmation, since the secret cannot be shown again.
 */
export function JoinCommandDialog({ open, onClose }: Props) {
  const [unsaved, setUnsaved] = useState(false);
  const [warn, setWarn] = useState(false);

  function close() {
    setUnsaved(false);
    setWarn(false);
    onClose();
  }
  function requestClose() {
    if (unsaved) setWarn(true);
    else close();
  }

  return (
    <Dialog
      open={open}
      onClose={requestClose}
      title="Add an agent"
      description="Create a one-time enrollment token, then run the command on the machine that should measure."
      size="lg"
    >
      <Body
        onClose={requestClose}
        onCreated={() => setUnsaved(true)}
        onCopied={() => {
          setUnsaved(false);
          setWarn(false);
        }}
        warn={warn}
        onKeepOpen={() => setWarn(false)}
        onForceClose={close}
      />
    </Dialog>
  );
}

type JoinMode = "service" | "trial";

const INITIAL: TokenFormValues = { name: "", ttl_hours: "24", max_uses: "1" };

type BodyProps = {
  onClose: () => void;
  onCreated: () => void;
  onCopied: () => void;
  warn: boolean;
  onKeepOpen: () => void;
  onForceClose: () => void;
};

function Body({ onClose, onCreated, onCopied, warn, onKeepOpen, onForceClose }: BodyProps) {
  const [created, setCreated] = useState<CreatedEnrollmentToken | null>(null);
  return created ? (
    <Result created={created} onClose={onClose} onCopied={onCopied} warn={warn} onKeepOpen={onKeepOpen} onForceClose={onForceClose} />
  ) : (
    <TokenForm
      onCreated={(t) => {
        setCreated(t);
        onCreated();
      }}
      onClose={onClose}
    />
  );
}

function TokenForm({ onCreated, onClose }: { onCreated: (t: CreatedEnrollmentToken) => void; onClose: () => void }) {
  const [form, setForm] = useState<TokenFormValues>(INITIAL);
  const [errors, setErrors] = useState<Partial<Record<keyof TokenFormValues, string>>>({});
  const create = useCreateEnrollmentToken();

  const set = (key: keyof TokenFormValues) => (e: { target: { value: string } }) => setForm((f) => ({ ...f, [key]: e.target.value }));

  function submit(e: FormEvent) {
    e.preventDefault();
    const result = validateTokenForm(form);
    if (!result.ok) {
      setErrors(result.errors);
      focusFirstInvalid(e.currentTarget as HTMLFormElement);
      return;
    }
    setErrors({});
    create.mutate(result.value, { onSuccess: onCreated });
  }

  return (
    <form onSubmit={submit} noValidate className="flex flex-col gap-4">
      <TextField
        label="Token name"
        value={form.name}
        onChange={set("name")}
        error={errors.name}
        hint="For your reference, for example the host this agent will run on."
        placeholder="fra-edge-01"
        autoComplete="off"
        maxLength={LIMITS.maxNameLen}
        autoFocus
        required
      />
      <div className="grid gap-4 sm:grid-cols-2">
        <TextField
          label="Valid for (hours)"
          inputMode="numeric"
          value={form.ttl_hours}
          onChange={set("ttl_hours")}
          error={errors.ttl_hours}
          hint={`${LIMITS.minTokenTtlHours} to ${LIMITS.maxTokenTtlHours}`}
        />
        <TextField
          label="Max uses"
          inputMode="numeric"
          value={form.max_uses}
          onChange={set("max_uses")}
          error={errors.max_uses}
          hint="How many agents may enroll with this token."
        />
      </div>
      <div className="flex justify-end gap-2">
        <Button onClick={onClose} disabled={create.isPending}>
          Cancel
        </Button>
        <Button type="submit" variant="primary" loading={create.isPending}>
          Create token
        </Button>
      </div>
    </form>
  );
}

function Result({
  created,
  onClose,
  onCopied,
  warn,
  onKeepOpen,
  onForceClose,
}: { created: CreatedEnrollmentToken; onClose: () => void; onCopied: () => void; warn: boolean; onKeepOpen: () => void; onForceClose: () => void }) {
  const settings = useSettings();
  const [mode, setMode] = useState<JoinMode>("service");
  const baseCommand =
    created.join_command ||
    (settings.data
      ? buildJoinCommand({
          grpcUrl: settings.data.grpc_public_url,
          publicUrl: settings.data.public_url,
          caSha256: settings.data.ca_sha256,
          secret: created.secret,
        })
      : "");
  const command = baseCommand === "" ? "" : mode === "service" ? systemdEnrollCommand(baseCommand) : localTrialCommand(baseCommand);
  const localhost = baseCommand !== "" && usesLocalHost(baseCommand);
  // The command needs server settings (CA fingerprint, URLs). Until they load, or if they fail, the raw secret stays usable.
  const needsSettings = baseCommand === "";
  const unit = systemdSteps();

  return (
    <div className="flex flex-col gap-5">
      <p role="status" className="rounded-md border border-warn bg-warn-soft px-3 py-2 text-sm">
        Copy this command now. The token secret is shown only once and cannot be retrieved later.
      </p>

      <section aria-labelledby="join-step-1" className="flex flex-col gap-2">
        <div className="flex items-center justify-between gap-2">
          <h3 id="join-step-1" className="text-sm font-semibold">
            1. Enroll the agent
          </h3>
          {needsSettings ? null : <CopyButton text={command} label="Copy command" onCopy={onCopied} />}
        </div>
        <Segmented
          label="Where the agent runs"
          value={mode}
          onChange={setMode}
          options={[
            { value: "service", label: "As a service" },
            { value: "trial", label: "Try it on this machine" },
          ]}
        />
        {localhost ? (
          <p data-testid="join-localhost-warning" className="rounded-md border border-warn bg-warn-soft px-3 py-2 text-xs">
            {LOCALHOST_WARNING}
          </p>
        ) : null}
        {needsSettings ? (
          <SecretFallback
            secret={created.secret}
            loading={settings.isPending}
            onRetry={() => void settings.refetch()}
            onCopied={onCopied}
          />
        ) : (
          <pre data-testid="join-command" className="mono overflow-x-auto rounded-md border border-line bg-surface-2 p-3 text-xs leading-relaxed whitespace-pre-wrap break-all">
            {command}
          </pre>
        )}
        <p className="text-xs text-muted">
          {mode === "service"
            ? "Run once with sudo; the identity is stored in /var/lib/mtr-agent. "
            : "No root needed: the identity is stored in ./agent-data and the agent runs in the foreground. "}
          Token <span className="font-medium text-fg">{created.token.name}</span> expires{" "}
          {formatAbsolute(created.token.expires_at)} and can be used {created.token.max_uses} {created.token.max_uses === 1 ? "time" : "times"}.
        </p>
      </section>

      {mode === "service" ? (
        <section aria-labelledby="join-step-2" className="flex flex-col gap-2">
          <div className="flex items-center justify-between gap-2">
            <h3 id="join-step-2" className="text-sm font-semibold">
              2. Keep it running with systemd
            </h3>
            <CopyButton text={unit} label="Copy steps" />
          </div>
          <pre className="mono max-h-56 overflow-auto rounded-md border border-line bg-surface-2 p-3 text-xs leading-relaxed">{unit}</pre>
          <p className="text-xs text-muted">The agent appears in the Agents list as soon as it connects.</p>
        </section>
      ) : null}

      <details className="rounded-md border border-line px-3 py-2 text-sm">
        <summary className="cursor-pointer font-medium">Troubleshooting</summary>
        <ul className="mt-2 list-disc space-y-1 pl-5 text-xs text-muted">
          {TROUBLESHOOTING.map((t) => (
            <li key={t}>{t}</li>
          ))}
        </ul>
      </details>

      {warn ? (
        <div role="alertdialog" aria-labelledby="join-unsaved-title" className="flex flex-col gap-2 rounded-md border border-bad bg-bad-soft px-3 py-2 text-sm">
          <p id="join-unsaved-title" className="font-medium text-bad">
            The token secret has not been copied. It cannot be shown again.
          </p>
          <div className="flex justify-end gap-2">
            <Button onClick={onKeepOpen} autoFocus>
              Keep open
            </Button>
            <Button variant="danger" onClick={onForceClose}>
              Close without copying
            </Button>
          </div>
        </div>
      ) : null}

      <div className="flex justify-end">
        <Button variant="primary" onClick={onClose}>
          Done
        </Button>
      </div>
    </div>
  );
}

/** Shown in place of the join command while server settings load or when they could not be loaded. */
function SecretFallback({ secret, loading, onRetry, onCopied }: { secret: string; loading: boolean; onRetry: () => void; onCopied: () => void }) {
  return (
    <div className="flex flex-col gap-2" data-testid="join-secret-fallback">
      {loading ? (
        <p role="status" className="text-xs text-muted">
          Loading server settings to build the full command...
        </p>
      ) : (
        <div role="alert" className="flex flex-wrap items-center justify-between gap-2 rounded-md border border-bad bg-bad-soft px-3 py-2 text-xs text-bad">
          <span>Could not load the server settings needed for the full command. Copy the secret below, or retry.</span>
          <Button size="sm" onClick={onRetry}>
            Retry
          </Button>
        </div>
      )}
      <div className="flex items-center justify-between gap-2">
        <pre data-testid="join-secret" className="mono min-w-0 flex-1 overflow-x-auto rounded-md border border-line bg-surface-2 p-3 text-xs break-all whitespace-pre-wrap">
          {secret}
        </pre>
        <CopyButton text={secret} label="Copy secret" onCopy={onCopied} />
      </div>
    </div>
  );
}
