import { describe, expect, it } from "vitest";
import {
  DEFAULT_TARGET,
  labelsToText,
  parseIntField,
  parseLabels,
  targetToForm,
  validateAgentForm,
  validateHost,
  validateMtrForm,
  validateTarget,
  validateTokenForm,
} from "./validation";

describe("validateHost", () => {
  it("accepts hostnames and public IP literals", () => {
    for (const h of ["example.com", "a-b.example.co.uk", "1.1.1.1", "8.8.8.8", "2606:4700:4700::1111", "[2606:4700:4700::1111]", "localhost"]) {
      expect(validateHost(h, { allowPrivate: h === "localhost" }), h).toBeNull();
    }
  });
  it("rejects malformed hosts", () => {
    expect(validateHost("")).toMatch(/required/);
    expect(validateHost("has space.com")).toMatch(/spaces/);
    expect(validateHost("nodots")).toMatch(/fully qualified/);
    expect(validateHost("-bad.example.com")).toMatch(/hyphen/);
    expect(validateHost("a..b.com")).toMatch(/hyphens|labels/);
    expect(validateHost("1.2.3")).toMatch(/IPv4/);
    expect(validateHost("1.2.3.256")).toMatch(/IPv4/);
    expect(validateHost("gggg::1")).toMatch(/IPv6/);
    expect(validateHost(`${"a".repeat(64)}.com`)).toMatch(/63/);
    expect(validateHost(`${"a.".repeat(130)}com`)).toMatch(/253/);
  });
  it("never allows special ranges", () => {
    for (const h of ["0.0.0.0", "224.0.0.1", "255.255.255.255", "240.0.0.1", "192.0.2.5", "198.18.0.1", "ff02::1", "::", "2001:db8::1"]) {
      expect(validateHost(h, { allowPrivate: true }), h).not.toBeNull();
    }
  });
  it("gates private ranges on the server setting", () => {
    for (const h of ["10.0.0.1", "127.0.0.1", "192.168.1.1", "172.16.0.1", "100.64.0.1", "169.254.1.1", "::1", "fe80::1", "fd00::1", "::ffff:10.0.0.1"]) {
      expect(validateHost(h), h).toMatch(/Private/);
      expect(validateHost(h, { allowPrivate: true }), h).toBeNull();
    }
    expect(validateHost("172.32.0.1")).toBeNull();
    expect(validateHost("::ffff:8.8.8.8")).toBeNull();
  });
});

describe("parseIntField", () => {
  it("parses integers only", () => {
    expect(parseIntField(" 42 ")).toBe(42);
    expect(parseIntField("")).toBeNull();
    expect(parseIntField("4.5")).toBeNaN();
    expect(parseIntField("abc")).toBeNaN();
  });
});

describe("validateTarget", () => {
  const base = () => ({ ...targetToForm(DEFAULT_TARGET), host: "example.com" });
  it("accepts defaults and fills the name from the host", () => {
    const r = validateTarget(base());
    expect(r.ok).toBe(true);
    if (r.ok) {
      expect(r.value.name).toBe("example.com");
      expect(r.value.port).toBeNull();
      expect(r.value.interval_s).toBe(60);
    }
  });
  it("enforces server limits", () => {
    const r = validateTarget({ ...base(), interval_s: "5", rounds: "101", max_ttl: "0" });
    expect(r.ok).toBe(false);
    expect(r.errors.interval_s).toMatch(/10 and 86400/);
    expect(r.errors.rounds).toMatch(/1 and 100/);
    expect(r.errors.max_ttl).toMatch(/1 and 64/);
    expect(validateTarget({ ...base(), interval_s: "86400", rounds: "100", max_ttl: "64" }).ok).toBe(true);
    expect(validateTarget({ ...base(), interval_s: "abc" }).errors.interval_s).toMatch(/whole number/);
  });
  it("validates the port for tcp/udp and ignores it for icmp", () => {
    expect(validateTarget({ ...base(), protocol: "tcp", port: "70000" }).errors.port).toMatch(/1 and 65535/);
    const tcp = validateTarget({ ...base(), protocol: "tcp", port: "443" });
    expect(tcp.ok && tcp.value.port).toBe(443);
    const icmp = validateTarget({ ...base(), protocol: "icmp", port: "443" });
    expect(icmp.ok && icmp.value.port).toBeNull();
  });
  it("requires agents when not running on all agents", () => {
    expect(validateTarget({ ...base(), all_agents: false }).errors.agent_ids).toBeTruthy();
    const ok = validateTarget({ ...base(), all_agents: false, agent_ids: ["a1"] });
    expect(ok.ok && ok.value.agent_ids).toEqual(["a1"]);
    const all = validateTarget({ ...base(), all_agents: true, agent_ids: ["a1"] });
    expect(all.ok && all.value.agent_ids).toEqual([]);
  });
  it("applies the private-target policy", () => {
    expect(validateTarget({ ...base(), host: "10.0.0.1" }).ok).toBe(false);
    expect(validateTarget({ ...base(), host: "10.0.0.1" }, { allowPrivate: true }).ok).toBe(true);
  });
});

describe("validateMtrForm", () => {
  const form = { host: "example.com", protocol: "icmp" as const, port: "", rounds: "10", max_ttl: "30" };
  it("passes for a valid request", () => {
    expect(validateMtrForm(form, 1)).toEqual({});
  });
  it("reports problems", () => {
    const e = validateMtrForm({ ...form, host: "", rounds: "0" }, 0);
    expect(Object.keys(e).sort()).toEqual(["agents", "host", "rounds"]);
  });
});

describe("labels", () => {
  it("round-trips", () => {
    const r = parseLabels("env=prod\nrack = a1 \n\n");
    expect(r).toEqual({ labels: { env: "prod", rack: "a1" }, error: null });
    expect(labelsToText(r.labels)).toBe("env=prod\nrack=a1");
  });
  it("reports errors with line numbers", () => {
    expect(parseLabels("oops").error).toMatch(/Line 1/);
    expect(parseLabels("a=1\na=2").error).toMatch(/duplicate/);
    expect(parseLabels("=x").error).toMatch(/Line 1/);
  });
});

describe("validateAgentForm", () => {
  const form = { name: "fra-1", region: "eu", lat: "50.1", lon: "8.6", labels: "env=prod" };
  it("accepts a good form", () => {
    const r = validateAgentForm(form);
    expect(r.ok).toBe(true);
    if (r.ok) expect(r.value).toMatchObject({ lat: 50.1, lon: 8.6, labels: { env: "prod" } });
  });
  it("allows clearing coordinates", () => {
    const r = validateAgentForm({ ...form, lat: "", lon: "" });
    expect(r.ok && r.value.lat).toBeNull();
  });
  it("requires both coordinates and valid ranges", () => {
    expect(validateAgentForm({ ...form, lon: "" }).errors.lon).toMatch(/both/);
    expect(validateAgentForm({ ...form, lat: "91" }).errors.lat).toMatch(/-90 and 90/);
    expect(validateAgentForm({ ...form, lon: "x" }).errors.lon).toMatch(/-180 and 180/);
    expect(validateAgentForm({ ...form, name: " " }).errors.name).toBeTruthy();
  });
});

describe("validateTokenForm", () => {
  it("applies contract limits", () => {
    expect(validateTokenForm({ name: "vm", ttl_hours: "24", max_uses: "1" }).ok).toBe(true);
    const bad = validateTokenForm({ name: "", ttl_hours: "721", max_uses: "0" });
    expect(bad.ok).toBe(false);
    if (!bad.ok) expect(Object.keys(bad.errors).sort()).toEqual(["max_uses", "name", "ttl_hours"]);
  });
});
