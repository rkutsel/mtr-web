import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";
import { LOCALHOST_WARNING, buildJoinCommand, isLocalHost, localTrialCommand, shellQuote, systemdEnrollCommand, systemdSteps, systemdUnit, usesLocalHost, withDataDir } from "./join";

describe("shellQuote", () => {
  it("leaves safe values alone and quotes the rest", () => {
    expect(shellQuote("https://x.example:8443")).toBe("https://x.example:8443");
    expect(shellQuote("a b")).toBe("'a b'");
    expect(shellQuote("it's")).toBe(`'it'\\''s'`);
    expect(shellQuote("$(rm)")).toBe("'$(rm)'");
  });
});

describe("buildJoinCommand", () => {
  it("matches the contract shape", () => {
    expect(
      buildJoinCommand({ grpcUrl: "https://mtr.example.com:8443", publicUrl: "https://mtr.example.com/", caSha256: "ab12", secret: "mtr_et_abc" }),
    ).toBe(
      "mtr-agent enroll --server https://mtr.example.com:8443 --ca-url https://mtr.example.com/api/v1/ca.pem --ca-sha256 ab12 --token mtr_et_abc",
    );
  });
});

const BASE =
  "mtr-agent enroll --server https://mtr.example.com:8443 --ca-url http://mtr.example.com:8080/api/v1/ca.pem --ca-sha256 ab12 --token mtr_et_abc";

describe("enroll command variants", () => {
  it("adds sudo and the systemd data dir for the service path", () => {
    expect(systemdEnrollCommand(BASE)).toBe(`sudo mtr-agent enroll --data-dir /var/lib/mtr-agent ${BASE.slice("mtr-agent enroll ".length)}`);
  });

  it("uses ./agent-data without sudo for the trial and then runs the agent", () => {
    const [enroll, run] = localTrialCommand(BASE).split("\n");
    expect(enroll).toBe(`mtr-agent enroll --data-dir ./agent-data ${BASE.slice("mtr-agent enroll ".length)}`);
    expect(enroll).not.toContain("sudo");
    expect(run).toBe("mtr-agent run --data-dir ./agent-data");
  });

  it("keeps an absolute binary path and leaves other commands alone", () => {
    expect(withDataDir("/opt/bin/mtr-agent enroll --token x", "/d", { sudo: true })).toBe("sudo /opt/bin/mtr-agent enroll --data-dir /d --token x");
    expect(withDataDir("curl https://x | sh", "/d")).toBe("curl https://x | sh");
  });
});

describe("localhost detection", () => {
  it("recognises loopback hosts only", () => {
    for (const h of ["localhost", "LOCALHOST", "app.localhost", "127.0.0.1", "127.1.2.3", "::1", "[::1]", "0.0.0.0"]) expect(isLocalHost(h), h).toBe(true);
    for (const h of ["mtr.example.com", "10.0.0.5", "127.example.com", "192.168.1.2", "localhost.example.com"]) expect(isLocalHost(h), h).toBe(false);
  });

  it("flags a command whose server or CA URL is loopback", () => {
    const local = buildJoinCommand({ grpcUrl: "https://localhost:8443", publicUrl: "http://localhost:8080", caSha256: "ab", secret: "s" });
    expect(usesLocalHost(local)).toBe(true);
    expect(usesLocalHost(buildJoinCommand({ grpcUrl: "https://[::1]:8443", publicUrl: "https://mtr.example.com", caSha256: "ab", secret: "s" }))).toBe(true);
    expect(usesLocalHost(BASE)).toBe(false);
    expect(LOCALHOST_WARNING).toContain("MTR_GRPC_PUBLIC_URL");
    expect(LOCALHOST_WARNING).toContain("MTR_GRPC_TLS_NAMES");
  });
});

describe("systemd", () => {
  it("mirrors deploy/systemd/mtr-agent.service", () => {
    const directives = (unit: string) => unit.split("\n").filter((l) => /^[A-Z]\w*=/.test(l)).sort();
    const deployed = readFileSync(new URL("../../../deploy/systemd/mtr-agent.service", import.meta.url), "utf8");
    expect(directives(systemdUnit())).toEqual(directives(deployed));
  });

  it("renders a unit and install steps", () => {
    expect(systemdUnit()).toContain("ExecStart=/usr/local/bin/mtr-agent run");
    const steps = systemdSteps();
    expect(steps).toContain("systemctl enable --now mtr-agent");
    expect(steps.split("\n")).toContain("EOF");
  });
});
