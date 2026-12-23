import { describe, expect, it } from "vitest";
import { assignPathColors, categoricalColor, withAlpha } from "./color";

describe("withAlpha", () => {
  it("converts long and short hex", () => {
    expect(withAlpha("#c3262e", 0.5)).toBe("rgba(195, 38, 46, 0.5)");
    expect(withAlpha("#fff", 1)).toBe("rgba(255, 255, 255, 1)");
  });
  it("clamps alpha and passes through non-hex colours", () => {
    expect(withAlpha("#000000", 4)).toBe("rgba(0, 0, 0, 1)");
    expect(withAlpha("rgb(1 2 3)", 0.5)).toBe("rgb(1 2 3)");
  });
});

describe("categoricalColor", () => {
  it("is deterministic and varies with the index and theme", () => {
    expect(categoricalColor(0, false)).toBe(categoricalColor(0, false));
    expect(categoricalColor(0, false)).not.toBe(categoricalColor(1, false));
    expect(categoricalColor(0, false)).not.toBe(categoricalColor(0, true));
  });
});

describe("assignPathColors", () => {
  it("numbers distinct hashes in order of first appearance and skips blanks", () => {
    const colors = assignPathColors(["a", "b", "a", "", "c"], false);
    expect([...colors.keys()]).toEqual(["a", "b", "c"]);
    expect(colors.get("a")).toBe(categoricalColor(0, false));
    expect(colors.get("c")).toBe(categoricalColor(2, false));
  });
});
