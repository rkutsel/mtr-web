import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { dismissToast, getToasts, pushToast, subscribeToasts, toast } from "./toastStore";

describe("toastStore", () => {
  beforeEach(() => vi.useFakeTimers());
  afterEach(() => {
    for (const t of getToasts()) dismissToast(t.id);
    vi.useRealTimers();
  });

  it("collapses duplicates, caps the stack and notifies subscribers", () => {
    const seen: number[] = [];
    const off = subscribeToasts(() => seen.push(getToasts().length));
    const a = toast.error("Boom", "x");
    expect(toast.error("Boom", "x")).toBe(a);
    expect(getToasts()).toHaveLength(1);
    for (let i = 0; i < 8; i++) pushToast("info", `n${i}`);
    expect(getToasts()).toHaveLength(5);
    off();
    expect(seen.length).toBeGreaterThan(0);
  });

  it("auto-dismisses", () => {
    toast.success("Saved");
    expect(getToasts()).toHaveLength(1);
    vi.advanceTimersByTime(4100);
    expect(getToasts()).toHaveLength(0);
  });
});
