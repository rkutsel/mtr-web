import { describe, expect, it } from "vitest";
import { actionLabel, detailLines, isAuditAction } from "./audit";

describe("audit log text", () => {
  it("labels known actions and makes unknown ones readable", () => {
    expect(actionLabel("sign_in_failed")).toBe("Sign-in failed");
    expect(actionLabel("collector_enrolled")).toBe("Collector enrolled");
    expect(isAuditAction("toString")).toBe(false);
  });

  it("shows changes as before and after", () => {
    expect(detailLines({ changes: { interval_s: [60, 30], region: ["", "eu"], disabled: [false, true] } })).toEqual([
      "Interval s: 60 → 30",
      "Region: none → eu",
      "Disabled: false → true",
    ]);
  });

  it("shows other details and leaves out empty ones", () => {
    expect(detailLines({ host: "1.1.1.1", port: null })).toEqual(["Host: 1.1.1.1"]);
    expect(detailLines({})).toEqual([]);
  });
});
