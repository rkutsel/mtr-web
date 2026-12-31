import type { Role } from "../api/types";

/** Lowest first; each role includes the ones before it. The server enforces the same order. */
export const ROLES: { role: Role; label: string; can: string }[] = [
  { role: "viewer", label: "Viewer", can: "Sees agents, targets, paths and route changes." },
  { role: "operator", label: "Operator", can: "Also edits targets and runs live MTRs." },
  { role: "admin", label: "Admin", can: "Also manages agents and users." },
];

const rank = (role: Role) => ROLES.findIndex((r) => r.role === role);

/** Whether a user with `role` may do what needs at least `min`. Unknown roles may do nothing. */
export function hasRole(role: Role | undefined, min: Role): boolean {
  return role !== undefined && rank(role) >= rank(min);
}
