/** Pure helpers for the agent edit form: building it from an agent and merging live server changes into it. */
import type { Agent } from "../api/types";
import { labelsToText, type AgentFormValues } from "./validation";

export const AGENT_FORM_FIELDS = ["name", "region", "lat", "lon", "labels"] as const satisfies readonly (keyof AgentFormValues)[];

export function agentToForm(a: Agent): AgentFormValues {
  return {
    name: a.name,
    region: a.region,
    lat: a.lat === null ? "" : String(a.lat),
    lon: a.lon === null ? "" : String(a.lon),
    labels: labelsToText(a.labels),
  };
}

export function formsEqual(a: AgentFormValues, b: AgentFormValues): boolean {
  return AGENT_FORM_FIELDS.every((f) => a[f] === b[f]);
}

export type Reconciled = {
  /** Form to show: untouched fields follow the server, edited fields keep the user's text. */
  form: AgentFormValues;
  /** Fields the user edited that the server changed to something different in the meantime. */
  conflicts: (keyof AgentFormValues)[];
};

/**
 * Merges a new server state into a form being edited, field by field.
 * `base` is the server state the form was last in sync with.
 */
export function reconcileForm(form: AgentFormValues, base: AgentFormValues, incoming: AgentFormValues): Reconciled {
  const next = { ...form };
  const conflicts: (keyof AgentFormValues)[] = [];
  for (const f of AGENT_FORM_FIELDS) {
    if (incoming[f] === base[f]) continue; // server unchanged for this field
    if (form[f] === base[f]) next[f] = incoming[f]; // user has not touched it: follow the server
    else if (form[f] !== incoming[f]) conflicts.push(f); // both changed, differently: keep the user's text, say so
  }
  return { form: next, conflicts };
}
