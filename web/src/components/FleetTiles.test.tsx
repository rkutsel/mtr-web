// @vitest-environment jsdom
import { afterEach, describe, expect, it } from "vitest";
import type { Overview } from "../api/types";
import { mount, text, type Mounted } from "../test/mount";
import { AgentList, sortAgentsForList } from "./AgentList";
import { FleetTiles, agentsSub, offlineCount } from "./FleetTiles";
import { agentFixture } from "../test/fixtures";

const base: Overview = {
  agents_total: 5,
  agents_online: 1,
  agents_disabled: 1,
  targets_total: 4,
  targets_enabled: 3,
  route_changes_24h: 12,
  flapping_24h: 2,
  recent_changes: [],
};

let m: Mounted | undefined;
afterEach(async () => {
  await m?.unmount();
  m = undefined;
});

describe("FleetTiles", () => {
  it("separates offline from disabled agents", async () => {
    m = await mount(<FleetTiles overview={base} />);
    const group = m.container.querySelector('[aria-label="Key figures"]');
    expect(text(group)).toContain("3 offline, 1 disabled");
    expect(text(group)).toContain("1 / 5");
    expect(offlineCount(base)).toBe(3);
  });

  it("labels the flapping tile as paths and annotates route changes", async () => {
    m = await mount(<FleetTiles overview={base} />);
    const t = text(m.container);
    expect(t).toContain("Flapping paths (24 h)");
    expect(t).toContain("Route changes (24 h)");
    expect(t).toContain("2 flapping");
  });

  it("links tiles to the filtered lists", async () => {
    m = await mount(<FleetTiles overview={base} />);
    const hrefs = [...m.container.querySelectorAll("a")].map((a) => a.getAttribute("href"));
    expect(hrefs).toContain("/agents?status=offline");
    expect(hrefs).toContain("/changes?flapping=1");
  });

  it("says all connected when nothing is offline or disabled", () => {
    expect(agentsSub({ agents_total: 2, agents_online: 2, agents_disabled: 0 })).toBe("All connected");
    expect(agentsSub({ agents_total: 2, agents_online: 1, agents_disabled: 0 })).toBe("1 offline");
    expect(agentsSub({ agents_total: 2, agents_online: 1, agents_disabled: 1 })).toBe("1 disabled");
  });
});

describe("AgentList", () => {
  const agents = [
    agentFixture({ id: "a", name: "alpha", online: true, lat: 1, lon: 2 }),
    agentFixture({ id: "b", name: "bravo", online: false, lat: 1, lon: 2 }),
    agentFixture({ id: "c", name: "charlie", online: true, lat: null, lon: null, target_count: 1 }),
    agentFixture({ id: "d", name: "delta", online: false, status: "disabled" }),
  ];

  it("lists offline agents first", () => {
    expect(sortAgentsForList(agents).map((a) => a.name)).toEqual(["bravo", "alpha", "charlie", "delta"]);
  });

  it("tags an agent without coordinates and shows status and target count", async () => {
    m = await mount(<AgentList agents={agents} />);
    const items = [...m.container.querySelectorAll('[data-testid="agent-list-item"]')];
    expect(items).toHaveLength(4);
    const charlie = items.find((i) => i.textContent?.includes("charlie"));
    expect(text(charlie ?? null)).toContain("(no location)");
    expect(text(charlie ?? null)).toContain("Online");
    expect(text(charlie ?? null)).toContain("1 target");
    const alpha = items.find((i) => i.textContent?.includes("alpha"));
    expect(text(alpha ?? null)).not.toContain("(no location)");
    expect(text(items[0] ?? null)).toContain("Offline");
    expect(text(items[3] ?? null)).toContain("Disabled");
  });
});
