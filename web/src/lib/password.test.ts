import { describe, expect, it } from "vitest";
import { checkNewPassword } from "./password";

describe("checkNewPassword", () => {
  it("accepts a long new password typed twice", () => {
    expect(checkNewPassword("old", "a-long-password", "a-long-password")).toEqual({});
  });

  it("names the field with the problem", () => {
    expect(checkNewPassword("", "a-long-password", "a-long-password")).toHaveProperty("current");
    expect(checkNewPassword("old", "short", "short")).toHaveProperty("next");
    expect(checkNewPassword("old", "x".repeat(257), "x".repeat(257))).toHaveProperty("next");
    expect(checkNewPassword("a-long-password", "a-long-password", "a-long-password")).toHaveProperty("next");
    expect(checkNewPassword("old", "a-long-password", "a-long-passwort")).toHaveProperty("repeat");
  });

  it("counts characters like the server, not UTF-16 units", () => {
    expect(checkNewPassword("old", "🔑".repeat(6), "🔑".repeat(6))).toHaveProperty("next");
    expect(checkNewPassword("old", "🔑".repeat(12), "🔑".repeat(12))).toEqual({});
  });
});
