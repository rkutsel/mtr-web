// @vitest-environment jsdom
import { afterEach, describe, expect, it } from "vitest";
import type { RouteChange } from "../api/types";
import { mount, type Mounted } from "../test/mount";
import { ChangeFeed } from "./ChangeFeed";
import { ChangeTimeline } from "./ChangeTimeline";

let m: Mounted | undefined;
afterEach(async () => {
  await m?.unmount();
  m = undefined;
});

const unknown: RouteChange = {
  id: "c1",
  agent_id: "a1",
  agent_name: "fra-1",
  target_id: "t1",
  target_name: "cloudflare",
  at: "2026-01-01T00:00:00Z",
  kind: "loss_started" as RouteChange["kind"],
  from_path_hash: null,
  to_path_hash: null,
  flapping: false,
  details: { loss_pct: 4 },
};

describe("a change kind this UI does not know", () => {
  it("renders in the feed and the timeline", async () => {
    m = await mount(
      <>
        <ChangeFeed changes={[unknown]} label="feed" />
        <ChangeTimeline changes={[unknown]} selectedId={null} onSelect={() => undefined} />
      </>,
    );
    expect(document.body.textContent?.match(/Loss started/g)?.length).toBeGreaterThanOrEqual(2);
  });
});
