// @vitest-environment jsdom
import { act } from "react";
import { afterEach, describe, expect, it } from "vitest";
import { setLiveStatus } from "../api/events";
import { mount, type Mounted } from "../test/mount";
import { LiveIndicator, UpdatesBanner } from "./LiveStatus";

let m: Mounted | undefined;
afterEach(async () => {
  act(() => setLiveStatus("connecting"));
  await m?.unmount();
  m = undefined;
});

function Chrome() {
  return (
    <>
      <header>
        <LiveIndicator />
      </header>
      <UpdatesBanner />
    </>
  );
}

describe("live status chrome", () => {
  it("shows one indicator and no banner while live", async () => {
    m = await mount(<Chrome />);
    act(() => setLiveStatus("live"));
    const indicators = m.container.querySelectorAll('[role="status"]');
    expect(indicators).toHaveLength(1);
    expect(indicators[0]?.textContent).toBe("Updates: live");
    expect(m.container.querySelector('[data-testid="updates-banner"]')).toBeNull();
  });

  it("shows exactly one indicator plus the paused banner while reconnecting", async () => {
    m = await mount(<Chrome />);
    act(() => setLiveStatus("live"));
    act(() => setLiveStatus("reconnecting"));
    const indicators = m.container.querySelectorAll('[role="status"]');
    expect(indicators).toHaveLength(1);
    expect(indicators[0]?.textContent).toBe("Updates: reconnecting");
    expect(indicators[0]?.getAttribute("title")).toMatch(/out of date/);
    const banner = m.container.querySelector('[data-testid="updates-banner"]');
    expect(banner?.textContent).toMatch(/^Updates paused, showing data from \d{2}:\d{2}$/);
  });

  it("does not show the banner while first connecting", async () => {
    m = await mount(<Chrome />);
    expect(m.container.querySelector('[data-testid="updates-banner"]')).toBeNull();
  });
});
