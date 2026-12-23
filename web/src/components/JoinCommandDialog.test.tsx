// @vitest-environment jsdom
import { afterEach, describe, expect, it, vi } from "vitest";
import { click, mount, text, type Mounted } from "../test/mount";
import * as hooks from "../api/hooks";
import { JoinCommandDialog } from "./JoinCommandDialog";

// jsdom does not implement the modal dialog API.
HTMLDialogElement.prototype.showModal = function showModal(this: HTMLDialogElement) {
  this.setAttribute("open", "");
};
HTMLDialogElement.prototype.close = function close(this: HTMLDialogElement) {
  this.removeAttribute("open");
};

let m: Mounted | undefined;
afterEach(async () => {
  vi.restoreAllMocks();
  await m?.unmount();
  m = undefined;
});

function stubHooks(joinCommand: string) {
  const created = {
    token: { id: "t1", name: "x", expires_at: "2030-01-01T00:00:00Z", max_uses: 1, uses: 0 },
    secret: "mtr_et_abc",
    join_command: joinCommand,
  };
  vi.spyOn(hooks, "useSettings").mockReturnValue({ data: undefined, isPending: false, refetch: vi.fn() } as never);
  vi.spyOn(hooks, "useCreateEnrollmentToken").mockReturnValue({
    isPending: false,
    mutate: (_v: unknown, o?: { onSuccess?: (t: unknown) => void }) => o?.onSuccess?.(created),
  } as never);
}

async function create(joinCommand: string) {
  stubHooks(joinCommand);
  m = await mount(<JoinCommandDialog open onClose={() => undefined} />);
  const input = document.querySelector<HTMLInputElement>("input");
  if (!input) throw new Error("no input");
  const setter = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")?.set;
  setter?.call(input, "ams-edge");
  input.dispatchEvent(new Event("input", { bubbles: true }));
  await m.settle();
  const submit = [...document.querySelectorAll("button")].find((b) => b.textContent === "Create token");
  if (!submit) throw new Error("no submit");
  await click(submit);
  await m.settle();
}

const REMOTE = "mtr-agent enroll --server https://mtr.example.com:8443 --ca-url http://mtr.example.com:8080/api/v1/ca.pem --ca-sha256 ab --token mtr_et_abc";

describe("JoinCommandDialog", () => {
  it("shows the sudo systemd enroll command and no localhost warning for a public host", async () => {
    await create(REMOTE);
    expect(document.querySelector('[data-testid="join-command"]')?.textContent).toMatch(/^sudo mtr-agent enroll --data-dir \/var\/lib\/mtr-agent --server/);
    expect(document.querySelector('[data-testid="join-localhost-warning"]')).toBeNull();
    expect(document.body.textContent).toContain("DynamicUser=yes");
  });

  it("offers a trial variant without sudo", async () => {
    await create(REMOTE);
    const trial = [...document.querySelectorAll("button")].find((b) => b.textContent === "Try it on this machine");
    if (!trial) throw new Error("no trial toggle");
    await click(trial);
    const cmd = document.querySelector('[data-testid="join-command"]')?.textContent ?? "";
    expect(cmd).toContain("mtr-agent enroll --data-dir ./agent-data");
    expect(cmd).not.toContain("sudo");
    expect(text(document.body)).not.toContain("DynamicUser=yes");
  });

  it("warns when the command points at localhost", async () => {
    await create(REMOTE.replaceAll("mtr.example.com", "localhost"));
    expect(document.querySelector('[data-testid="join-localhost-warning"]')?.textContent).toMatch(/only works on the machine running the server/);
  });
});
