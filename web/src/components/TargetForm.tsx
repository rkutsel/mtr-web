import { useState, type FormEvent } from "react";
import { useAgents, useCreateTarget, useSettings, useUpdateTarget } from "../api/hooks";
import type { Target } from "../api/types";
import {
  DEFAULT_TARGET,
  FAMILIES,
  LIMITS,
  MULTIPATHS,
  multipathNote,
  PROTOCOLS,
  targetToForm,
  validateTarget,
  type TargetField,
  type TargetFormValues,
} from "../lib/validation";
import { Button } from "./ui/Button";
import { CheckboxField, SelectField, TextField } from "./ui/Fields";
import { focusFirstInvalid } from "../lib/focus";

type Props = {
  /** Target being edited; omit to create. */
  target?: Target;
  onDone: (saved: Target) => void;
  onCancel: () => void;
};

const MULTIPATH_LABEL: Record<(typeof MULTIPATHS)[number], string> = {
  classic: "Classic (per-probe flow)",
  paris: "Paris (stable flow)",
  dublin: "Dublin (flow-aware)",
};

const FAMILY_LABEL: Record<(typeof FAMILIES)[number], string> = { any: "Prefer IPv4, fall back to IPv6", ipv4: "IPv4 only", ipv6: "IPv6 only" };

/**
 * Create/edit form for a measurement target. Validation mirrors the server's
 * limits (see `lib/validation`), so most mistakes are caught before a request.
 */
export function TargetForm({ target, onDone, onCancel }: Props) {
  const agents = useAgents();
  const settings = useSettings();
  const create = useCreateTarget();
  const update = useUpdateTarget();
  const [form, setForm] = useState<TargetFormValues>(() => targetToForm(target ?? DEFAULT_TARGET));
  const [errors, setErrors] = useState<Partial<Record<TargetField, string>>>({});
  const pending = create.isPending || update.isPending;

  const field = <K extends TargetField>(key: K, value: TargetFormValues[K]) => setForm((f) => ({ ...f, [key]: value }));
  const text = (key: "name" | "host" | "port" | "interval_s" | "rounds" | "max_ttl") => (e: { target: { value: string } }) => field(key, e.target.value);

  function submit(e: FormEvent) {
    e.preventDefault();
    const result = validateTarget(form, { allowPrivate: settings.data?.allow_private_targets ?? false });
    if (!result.ok) {
      setErrors(result.errors);
      focusFirstInvalid(e.currentTarget as HTMLFormElement);
      return;
    }
    setErrors({});
    const done = { onSuccess: onDone };
    if (target) update.mutate({ id: target.id, input: result.value }, done);
    else create.mutate(result.value, done);
  }

  function toggleAgent(id: string, checked: boolean) {
    field("agent_ids", checked ? [...form.agent_ids, id] : form.agent_ids.filter((a) => a !== id));
  }

  const usesPort = form.protocol !== "icmp";

  return (
    <form onSubmit={submit} noValidate className="flex flex-col gap-4">
      <TextField
        label="Host"
        value={form.host}
        onChange={text("host")}
        error={errors.host}
        hint="Hostname or public IP address."
        placeholder="one.one.one.one"
        autoComplete="off"
        spellCheck={false}
        maxLength={LIMITS.maxHostLen}
        autoFocus
        required
      />
      <TextField
        label="Name"
        value={form.name}
        onChange={text("name")}
        error={errors.name}
        hint="Optional. Defaults to the host."
        autoComplete="off"
        maxLength={LIMITS.maxNameLen}
      />

      <div className="grid gap-4 sm:grid-cols-2">
        <SelectField
          label="Protocol"
          value={form.protocol}
          onChange={(e) => field("protocol", e.target.value as TargetFormValues["protocol"])}
        >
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
          onChange={text("port")}
          error={errors.port}
          disabled={!usesPort}
          placeholder={usesPort ? "default" : "ICMP has no port"}
          hint={usesPort ? "Leave empty for the protocol default." : undefined}
        />
        <TextField
          label="Interval (seconds)"
          inputMode="numeric"
          value={form.interval_s}
          onChange={text("interval_s")}
          error={errors.interval_s}
          hint={`${LIMITS.minIntervalS} to ${LIMITS.maxIntervalS.toLocaleString("en-US")}`}
        />
        <TextField
          label="Rounds per run"
          inputMode="numeric"
          value={form.rounds}
          onChange={text("rounds")}
          error={errors.rounds}
          hint={`${LIMITS.minRounds} to ${LIMITS.maxRounds}`}
        />
        <TextField
          label="Max TTL"
          inputMode="numeric"
          value={form.max_ttl}
          onChange={text("max_ttl")}
          error={errors.max_ttl}
          hint={`${LIMITS.minTtl} to ${LIMITS.maxTtl}`}
        />
        <SelectField
          label="Multipath"
          hint={multipathNote(form.protocol, form.multipath)}
          value={form.multipath}
          onChange={(e) => field("multipath", e.target.value as TargetFormValues["multipath"])}
        >
          {MULTIPATHS.map((m) => (
            <option key={m} value={m}>
              {MULTIPATH_LABEL[m]}
            </option>
          ))}
        </SelectField>
        <SelectField
          label="Address family"
          value={form.address_family}
          onChange={(e) => field("address_family", e.target.value as TargetFormValues["address_family"])}
          fieldClassName="sm:col-span-2"
        >
          {FAMILIES.map((f) => (
            <option key={f} value={f}>
              {FAMILY_LABEL[f]}
            </option>
          ))}
        </SelectField>
      </div>

      <fieldset className="flex flex-col gap-2 rounded-md border border-line p-3" aria-describedby={errors.agent_ids ? "agent-ids-error" : undefined}>
        <legend className="px-1 text-[13px] font-medium">Agents</legend>
        <CheckboxField
          label="Run on all agents"
          hint="Includes agents that enroll later."
          checked={form.all_agents}
          onChange={(e) => field("all_agents", e.target.checked)}
        />
        {!form.all_agents ? (
          <div className="mt-1 flex max-h-40 flex-col gap-1.5 overflow-y-auto border-t border-line pt-2">
            {agents.isPending ? <p className="text-sm text-muted">Loading agents...</p> : null}
            {agents.data?.length === 0 ? <p className="text-sm text-muted">No agents are enrolled yet.</p> : null}
            {agents.data?.map((a) => (
              <CheckboxField
                key={a.id}
                label={a.name}
                hint={a.region || undefined}
                checked={form.agent_ids.includes(a.id)}
                onChange={(e) => toggleAgent(a.id, e.target.checked)}
              />
            ))}
          </div>
        ) : null}
        {errors.agent_ids ? (
          <p id="agent-ids-error" role="alert" className="text-xs text-bad">
            {errors.agent_ids}
          </p>
        ) : null}
      </fieldset>

      <CheckboxField label="Enabled" hint="Disabled targets stay configured but are not measured." checked={form.enabled} onChange={(e) => field("enabled", e.target.checked)} />

      <div className="flex justify-end gap-2 border-t border-line pt-4">
        <Button onClick={onCancel} disabled={pending}>
          Cancel
        </Button>
        <Button type="submit" variant="primary" loading={pending}>
          {target ? "Save changes" : "Create target"}
        </Button>
      </div>
    </form>
  );
}
