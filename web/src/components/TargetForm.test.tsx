// @vitest-environment jsdom
import { afterEach, describe, expect, it, vi } from "vitest";
import * as hooks from "../api/hooks";
import { mount, text, type Mounted } from "../test/mount";
import { act } from "react";
import { TargetForm } from "./TargetForm";

let m: Mounted | undefined;
afterEach(async () => {
  vi.restoreAllMocks();
  await m?.unmount();
  m = undefined;
});

async function setSelect(label: string, value: string) {
  const select = [...document.querySelectorAll("select")].find((s) => document.querySelector(`label[for="${s.id}"]`)?.textContent === label);
  if (!select) throw new Error(`no select ${label}`);
  await act(async () => {
    const setter = Object.getOwnPropertyDescriptor(HTMLSelectElement.prototype, "value")?.set;
    setter?.call(select, value);
    select.dispatchEvent(new Event("change", { bubbles: true }));
  });
}

async function render() {
  vi.spyOn(hooks, "useAgents").mockReturnValue({ data: [], isPending: false } as never);
  vi.spyOn(hooks, "useSettings").mockReturnValue({ data: undefined } as never);
  vi.spyOn(hooks, "useCreateTarget").mockReturnValue({ isPending: false, mutate: vi.fn() } as never);
  vi.spyOn(hooks, "useUpdateTarget").mockReturnValue({ isPending: false, mutate: vi.fn() } as never);
  m = await mount(<TargetForm onDone={() => undefined} onCancel={() => undefined} />);
}

const NOTE = /Multipath only affects UDP traces/;

describe("TargetForm multipath hint", () => {
  it("is quiet for the default (ICMP with Paris)", async () => {
    await render();
    expect(text(document.body)).not.toMatch(NOTE);
  });

  it("explains that classic or dublin multipath is ignored for non-UDP protocols", async () => {
    await render();
    await setSelect("Multipath", "classic");
    expect(text(document.body)).toMatch(NOTE);
    await setSelect("Protocol", "tcp");
    expect(text(document.body)).toMatch(NOTE);
  });

  it("disappears for UDP", async () => {
    await render();
    await setSelect("Multipath", "dublin");
    expect(text(document.body)).toMatch(NOTE);
    await setSelect("Protocol", "udp");
    expect(text(document.body)).not.toMatch(NOTE);
  });
});
