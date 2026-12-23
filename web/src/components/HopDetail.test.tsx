// @vitest-environment jsdom
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { click, mount, text, type Mounted } from "../test/mount";
import { HopDetail, detailWindow } from "./HopDetail";
import { PathLegend } from "./LatencyChart";

let m: Mounted | undefined;
const fetchMock = vi.fn();

beforeEach(() => {
  fetchMock.mockReset();
  fetchMock.mockImplementation(() => Promise.resolve(new Response(JSON.stringify({ runs: [] }), { status: 200 })));
  vi.stubGlobal("fetch", fetchMock);
});
afterEach(async () => {
  await m?.unmount();
  m = undefined;
  vi.unstubAllGlobals();
});

function runRequests(): string[] {
  return fetchMock.mock.calls.map((c) => String(c[0])).filter((u) => u.includes("/runs"));
}

describe("HopDetail", () => {
  it("loads the latest hop detail on mount without a click, in one request", async () => {
    m = await mount(<HopDetail agentId="a1" targetId="t1" selectedChangeAt={null} />);
    await m.settle();
    const calls = runRequests();
    expect(calls).toHaveLength(1);
    expect(calls[0]).toContain("/api/v1/agents/a1/runs");
    expect(calls[0]).toContain("include_hops=true");
    const t = text(m.container);
    expect(t).not.toContain("Load hop detail");
    expect(t).toContain("Reload");
  });

  it("refetches when Reload is pressed", async () => {
    m = await mount(<HopDetail agentId="a1" targetId="t1" selectedChangeAt={null} />);
    await m.settle();
    const reload = [...m.container.querySelectorAll("button")].find((b) => text(b) === "Reload");
    expect(reload).toBeDefined();
    // The window is time based: let the clock move so the query key changes.
    await new Promise((r) => setTimeout(r, 5));
    await click(reload!);
    await m.settle();
    expect(runRequests()).toHaveLength(2);
  });

  it("frames the window around a selected change", () => {
    const w = detailWindow("2026-01-01T12:00:00.000Z", Date.parse("2026-06-01T00:00:00Z"));
    expect(w.since).toBe("2026-01-01T11:45:00.000Z");
    expect(w.until).toBe("2026-01-01T12:15:00.000Z");
    const latest = detailWindow(null, Date.parse("2026-06-01T01:00:00Z"));
    expect(latest.since).toBe("2026-06-01T00:00:00.000Z");
    expect(latest.until).toBeUndefined();
  });
});

describe("PathLegend", () => {
  it("names paths by AS chain and falls back to the short hash", async () => {
    m = await mount(
      <PathLegend
        segments={[
          { pathHash: "aaaaaaaa11", start: 0, end: 1 },
          { pathHash: "bbbbbbbb22", start: 1, end: 2 },
        ]}
        colors={new Map([["aaaaaaaa11", "red"], ["bbbbbbbb22", "blue"]])}
        labels={new Map([["aaaaaaaa11", "AS7018→3356→13335"]])}
      />,
    );
    const t = text(m.container);
    expect(t).toContain("AS7018→3356→13335");
    expect(t).toContain("bbbbbbbb");
  });
});
