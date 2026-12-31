// @vitest-environment jsdom
import { Route, Routes } from "react-router";
import { afterEach, describe, expect, it, vi } from "vitest";
import * as hooks from "../api/hooks";
import type { Target } from "../api/types";
import { agentFixture } from "../test/fixtures";
import { mount, text, type Mounted } from "../test/mount";
import { AgentDetailPage } from "./AgentDetailPage";

function targetFixture(over: Partial<Target> = {}): Target {
  return {
    id: "tg_1",
    name: "Cloudflare DNS",
    host: "1.1.1.1",
    protocol: "icmp",
    port: null,
    interval_s: 60,
    all_agents: true,
    agent_ids: [],
    enabled: true,
    ...over,
  } as Target;
}

let m: Mounted | undefined;
afterEach(async () => {
  vi.restoreAllMocks();
  await m?.unmount();
  m = undefined;
});

async function render(rejected: { target_id: string; reason: string }[], admin = true) {
  vi.spyOn(hooks, "useCan").mockReturnValue(admin);
  vi.spyOn(hooks, "useAgent").mockReturnValue({ isPending: false, isError: false, data: agentFixture({ rejected_targets: rejected }) } as never);
  vi.spyOn(hooks, "useTargets").mockReturnValue({
    isPending: false,
    isError: false,
    data: [targetFixture(), targetFixture({ id: "tg_2", name: "Quad9", host: "9.9.9.9" })],
  } as never);
  vi.spyOn(hooks, "useLatestPoint").mockReturnValue({ data: undefined, isPending: false } as never);
  m = await mount(
    <Routes>
      <Route path="/agents/:id" element={<AgentDetailPage />} />
    </Routes>,
    { route: "/agents/ag_1" },
  );
}

describe("AgentDetailPage rejected targets", () => {
  it("names the rejected target and marks its row with the agent's reason", async () => {
    await render([{ target_id: "tg_1", reason: "unsupported protocol icmp" }]);
    const list = text(m!.container);
    expect(list).toContain("Targets rejected by this agent");
    expect(list).toContain("Cloudflare DNS: unsupported protocol icmp");
    const rows = [...m!.container.querySelectorAll('[data-testid="assigned-target"]')];
    expect(rows).toHaveLength(2);
    const marks = m!.container.querySelectorAll('[data-testid="target-rejection"]');
    expect(marks).toHaveLength(1);
    expect(text(rows[0]!)).toContain("Rejected by this agent: unsupported protocol icmp");
    expect(text(rows[1]!)).not.toContain("Rejected");
  });

  it("offers no changes to someone who may only look", async () => {
    await render([], false);
    expect([...m!.container.querySelectorAll("button")].map((b) => text(b))).toEqual([]);
    expect(text(m!.container)).not.toContain("Run MTR");
    expect(m!.container.querySelector("fieldset")?.disabled).toBe(true);
  });

  it("shows nothing when the agent rejected no target", async () => {
    await render([]);
    expect(text(m!.container)).not.toContain("rejected by this agent");
    expect(m!.container.querySelector('[data-testid="target-rejection"]')).toBeNull();
  });
});
