import { describe, expect, it } from "vitest";
import type { Agent } from "../api/types";
import { agentToForm, formsEqual, reconcileForm } from "./agentForm";
import type { AgentFormValues } from "./validation";

const base: AgentFormValues = { name: "fra", region: "eu", lat: "50.1", lon: "8.6", labels: "env=prod" };

describe("agentToForm", () => {
  it("renders null coordinates as empty text and labels as lines", () => {
    const a = { name: "fra", region: "eu", lat: null, lon: 8.6, labels: { env: "prod" } } as unknown as Agent;
    expect(agentToForm(a)).toEqual({ name: "fra", region: "eu", lat: "", lon: "8.6", labels: "env=prod" });
  });
});

describe("reconcileForm", () => {
  it("follows the server for every field when the form is pristine", () => {
    const incoming = { ...base, name: "fra-2", lat: "51" };
    const r = reconcileForm(base, base, incoming);
    expect(r.form).toEqual(incoming);
    expect(r.conflicts).toEqual([]);
  });

  it("keeps in-progress edits and takes server changes to untouched fields", () => {
    const form = { ...base, region: "eu-west" }; // user is typing a region
    const incoming = { ...base, name: "fra-2" }; // someone renamed the agent
    const r = reconcileForm(form, base, incoming);
    expect(r.form).toEqual({ ...base, name: "fra-2", region: "eu-west" });
    expect(r.conflicts).toEqual([]);
  });

  it("reports a conflict when both sides changed the same field differently", () => {
    const form = { ...base, name: "mine" };
    const incoming = { ...base, name: "theirs" };
    const r = reconcileForm(form, base, incoming);
    expect(r.form.name).toBe("mine");
    expect(r.conflicts).toEqual(["name"]);
  });

  it("is not a conflict when the server saved exactly what the user typed", () => {
    const form = { ...base, name: "same" };
    const r = reconcileForm(form, base, { ...base, name: "same" });
    expect(r.conflicts).toEqual([]);
    expect(formsEqual(r.form, { ...base, name: "same" })).toBe(true);
  });
});
