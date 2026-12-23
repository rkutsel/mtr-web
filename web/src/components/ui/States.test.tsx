// @vitest-environment jsdom
import { afterEach, describe, expect, it, vi } from "vitest";
import { ApiError } from "../../api/client";
import { click, mount, text, type Mounted } from "../../test/mount";
import { ErrorState } from "./States";

let m: Mounted | undefined;
afterEach(async () => {
  await m?.unmount();
  m = undefined;
});

describe("ErrorState", () => {
  it("shows a calm Server busy state for 503 busy", async () => {
    const retry = vi.fn();
    m = await mount(<ErrorState error={new ApiError(503, "busy", "busy", 2)} onRetry={retry} />);
    const el = m.container.querySelector('[data-testid="server-busy"]')!;
    expect(el.getAttribute("role")).toBe("status");
    expect(text(el)).toContain("Server busy");
    expect(text(el)).toContain("temporary");
    await click(el.querySelector("button")!);
    expect(retry).toHaveBeenCalledTimes(1);
  });

  it("shows the server's message as an alert for any other error", async () => {
    m = await mount(<ErrorState error={new ApiError(500, "internal", "database is down")} />);
    expect(m.container.querySelector('[data-testid="server-busy"]')).toBeNull();
    const el = m.container.querySelector('[role="alert"]')!;
    expect(text(el)).toContain("Could not load this data");
    expect(text(el)).toContain("database is down");
  });
});
