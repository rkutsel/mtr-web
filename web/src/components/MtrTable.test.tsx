// @vitest-environment jsdom
import { afterEach, describe, expect, it, vi } from "vitest";
import type { HopStat } from "../api/types";
import { click, mount, text, type Mounted } from "../test/mount";
import { MtrTable } from "./MtrTable";

const hop = (ttl: number, over: Partial<HopStat> = {}): HopStat => ({
  ttl,
  addrs: [{ ip: `10.0.0.${ttl}`, hostname: `r${ttl}.example.net`, asn: 64500 + ttl, replies: 5 }],
  sent: 5,
  recv: 5,
  loss_pct: 0,
  last_ms: 12.34,
  best_ms: 10.1,
  avg_ms: 12.06,
  worst_ms: 20.55,
  stdev_ms: 2.5,
  ...over,
});

const HOPS = [hop(1), hop(2, { sent: 1, recv: 1, avg_ms: 30, best_ms: 30, worst_ms: 30, stdev_ms: 0, last_ms: 30 })];

/** jsdom has no matchMedia; pretend the viewport is wide or narrow. */
function viewport(wide: boolean) {
  vi.stubGlobal("matchMedia", (query: string) => ({
    matches: wide,
    media: query,
    addEventListener: () => undefined,
    removeEventListener: () => undefined,
  }));
}

let m: Mounted | undefined;
afterEach(async () => {
  vi.unstubAllGlobals();
  await m?.unmount();
  m = undefined;
});

describe("MtrTable wide layout", () => {
  it("puts units in the headers and fixes one decimal", async () => {
    viewport(true);
    m = await mount(<MtrTable hops={HOPS} label="MTR" />);
    const heads = [...m.container.querySelectorAll("th")].map((th) => text(th));
    expect(heads).toEqual(["#", "Host", "ASN", "Loss%", "Snt", "Last (ms)", "Avg (ms)", "Best (ms)", "Wrst (ms)", "StDev (ms)"]);
    const first = [...m.container.querySelectorAll("tbody tr")[0]!.querySelectorAll("td")].map((td) => text(td));
    expect(first.slice(5)).toEqual(["12.3", "12.1", "10.1", "20.6", "2.5"]);
  });

  it("renders a dash with a low-sample title for a hop with a single reply", async () => {
    viewport(true);
    m = await mount(<MtrTable hops={HOPS} label="MTR" />);
    const cells = [...m.container.querySelectorAll("tbody tr")[1]!.querySelectorAll("td")];
    expect(text(cells[5]!)).toBe("30.0");
    for (const td of cells.slice(6)) {
      expect(text(td)).toBe("–");
      expect(td.getAttribute("title")).toMatch(/low sample/i);
    }
  });
});

describe("MtrTable compact layout", () => {
  it("leads with loss, avg and last, keeps the host on a second line and hides the rest", async () => {
    viewport(false);
    m = await mount(<MtrTable hops={HOPS} label="MTR" />);
    const heads = [...m.container.querySelectorAll("th")].map((th) => text(th));
    expect(heads.slice(0, 4)).toEqual(["#", "Loss%", "Avg (ms)", "Last (ms)"]);
    expect(heads).not.toContain("StDev (ms)");
    const rows = [...m.container.querySelectorAll("tbody tr")];
    expect([...rows[0]!.querySelectorAll("td")].slice(0, 4).map((td) => text(td))).toEqual(["1", "0%", "12.1", "12.3"]);
    expect(text(rows[1]!)).toContain("r1.example.net");
    expect(text(m.container)).not.toContain("AS64501");
  });

  it("opens a hop's details from its expander", async () => {
    viewport(false);
    m = await mount(<MtrTable hops={HOPS} label="MTR" />);
    const toggle = m.container.querySelector<HTMLButtonElement>('button[aria-label="Show details for hop 1"]')!;
    expect(toggle.getAttribute("aria-expanded")).toBe("false");
    await click(toggle);
    expect(toggle.getAttribute("aria-expanded")).toBe("true");
    const t = text(m.container);
    expect(t).toContain("AS64501");
    const details = Object.fromEntries([...m.container.querySelectorAll("dl > div")].map((d) => [text(d.querySelector("dt")), text(d.querySelector("dd"))]));
    expect(details).toEqual({ ASN: "AS64501", Sent: "5", "Best (ms)": "10.1", "Worst (ms)": "20.6", "StDev (ms)": "2.5" });
    await click(toggle);
    expect(text(m.container)).not.toContain("AS64501");
  });
});
