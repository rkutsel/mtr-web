// @vitest-environment jsdom
import { afterEach, describe, expect, it, vi } from "vitest";
import * as hooks from "../api/hooks";
import { agentFixture } from "../test/fixtures";
import { act } from "react";
import { click, mount, text, type Mounted } from "../test/mount";
import { LiveMtrPage } from "./LiveMtrPage";

let m: Mounted | undefined;
afterEach(async () => {
  vi.restoreAllMocks();
  delete (Element.prototype as { scrollIntoView?: unknown }).scrollIntoView;
  await m?.unmount();
  m = undefined;
});

async function render(opts: { route?: string; mutate?: (vars: unknown, o: { onSuccess: (r: unknown) => void }) => void } = {}) {
  const agents = [
    agentFixture({ id: "ag_on", name: "fra-1", region: "eu-central" }),
    agentFixture({ id: "ag_off", name: "sgp-1", online: false, last_seen_at: new Date(Date.now() - 4 * 3_600_000).toISOString() }),
    agentFixture({ id: "ag_dis", name: "old-lab", status: "disabled", online: false }),
  ];
  vi.spyOn(hooks, "useCan").mockReturnValue(true);
  vi.spyOn(hooks, "useAgents").mockReturnValue({ isPending: false, isError: false, data: agents } as never);
  vi.spyOn(hooks, "useSettings").mockReturnValue({ data: { allow_private_targets: false } } as never);
  vi.spyOn(hooks, "useStartMtr").mockReturnValue({ mutate: opts.mutate ?? vi.fn(), isPending: false } as never);
  m = await mount(<LiveMtrPage />, { route: opts.route ?? "/mtr" });
}

const box = (name: string) => [...m!.container.querySelectorAll<HTMLInputElement>('input[type="checkbox"]')].find((i) => text(i.labels?.[0] ?? null).startsWith(name))!;

describe("LiveMtrPage agent picker", () => {
  it("says why an agent cannot be picked", async () => {
    await render();
    expect(box("sgp-1").disabled).toBe(true);
    expect(text(box("sgp-1").labels![0]!)).toContain("Offline - last seen 4h ago");
    expect(box("old-lab").disabled).toBe(true);
    expect(text(box("old-lab").labels![0]!)).toContain("Disabled");
    expect(box("fra-1").disabled).toBe(false);
    expect(text(box("fra-1").labels![0]!)).toContain("eu-central");
    expect(text(box("fra-1").labels![0]!)).not.toContain("Offline");
  });

  it("explains which agents can run traces and suggests a host", async () => {
    await render();
    expect(text(m!.container)).toContain("Only online, enabled agents can run traces");
    expect(m!.container.querySelector<HTMLInputElement>('input[placeholder="1.1.1.1 or example.com"]')).not.toBeNull();
  });
});

describe("LiveMtrPage results", () => {
  it("scrolls the result card into view after Start trace", async () => {
    const scroll = vi.fn();
    Element.prototype.scrollIntoView = scroll;
    await render({
      route: "/mtr?agent=ag_on",
      mutate: (_vars, o) => o.onSuccess({ sessions: [{ agent_id: "ag_on", session_id: null, error: "agent busy" }] }),
    });
    const host = m!.container.querySelector<HTMLInputElement>('input[placeholder="1.1.1.1 or example.com"]')!;
    await act(async () => {
      Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!.call(host, "example.com");
      host.dispatchEvent(new Event("input", { bubbles: true }));
    });
    expect(scroll).not.toHaveBeenCalled();
    await click([...m!.container.querySelectorAll("button")].find((b) => text(b).includes("Start trace"))!);
    expect(text(m!.container)).toContain("agent busy");
    expect(scroll).toHaveBeenCalledTimes(1);
    expect(scroll.mock.instances[0]).toBe(m!.container.querySelector('[aria-label="Trace results"]'));
  });
});
