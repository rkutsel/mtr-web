/** Labels and text for audit log entries. Pure functions. */
import type { AuditAction, AuditEntry } from "../api/types";

export const ACTION_LABELS: Record<AuditAction, string> = {
  sign_in: "Signed in",
  sign_in_failed: "Sign-in failed",
  password_changed: "Password changed",
  password_change_failed: "Password change failed",
  password_reset: "Password reset",
  user_created: "User created",
  user_updated: "User changed",
  token_created: "Token created",
  token_revoked: "Token revoked",
  agent_enrolled: "Agent enrolled",
  agent_updated: "Agent changed",
  agent_deleted: "Agent deleted",
  target_created: "Target created",
  target_updated: "Target changed",
  target_deleted: "Target deleted",
};

export const ACTIONS = Object.keys(ACTION_LABELS) as AuditAction[];

export function isAuditAction(v: string | null): v is AuditAction {
  return v !== null && Object.hasOwn(ACTION_LABELS, v);
}

/** `_` to spaces, first letter in upper case. */
function words(key: string): string {
  const text = key.replaceAll("_", " ");
  return text.charAt(0).toUpperCase() + text.slice(1);
}

/** Label of an action; one from a newer server is made readable. */
export function actionLabel(action: string): string {
  return isAuditAction(action) ? ACTION_LABELS[action] : words(action);
}

function show(value: unknown): string {
  if (value === null || value === undefined || value === "") return "none";
  return typeof value === "object" ? JSON.stringify(value) : String(value);
}

/** One line per detail: "Role: viewer → operator" for a change, else "Host: 1.1.1.1". Empty values are left out. */
export function detailLines(details: AuditEntry["details"]): string[] {
  const { changes, ...rest } = details;
  const lines = Object.entries(rest)
    .filter(([, v]) => v !== null)
    .map(([k, v]) => `${words(k)}: ${show(v)}`);
  for (const [field, pair] of Object.entries(changes ?? {})) {
    lines.push(`${words(field)}: ${show(pair[0])} → ${show(pair[1])}`);
  }
  return lines;
}
