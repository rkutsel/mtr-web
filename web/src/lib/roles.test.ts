import { describe, expect, it } from "vitest";
import type { Role } from "../api/types";
import { hasRole } from "./roles";

describe("hasRole", () => {
  it("lets a role do what lower roles can", () => {
    expect(hasRole("admin", "operator")).toBe(true);
    expect(hasRole("operator", "operator")).toBe(true);
    expect(hasRole("viewer", "operator")).toBe(false);
    expect(hasRole("operator", "admin")).toBe(false);
  });
  it("gives nothing while the role is unknown", () => {
    expect(hasRole(undefined, "viewer")).toBe(false);
    expect(hasRole("owner" as Role, "viewer")).toBe(false);
  });
});
