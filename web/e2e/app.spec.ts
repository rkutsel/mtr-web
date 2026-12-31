/**
 * Walks every page of the UI against a faked API. Each test fails on any
 * console error or uncaught exception, and saves light and dark screenshots.
 */
import { expect, test } from "./support";
import * as fx from "./fixtures";

test.describe("authentication", () => {
  test("redirects to the login page and rejects bad credentials", async ({ page, mockApi, shoot }) => {
    const mock = await mockApi({ loggedIn: false });
    await page.goto("/");
    await expect(page).toHaveURL(/\/login/);
    await expect(page.getByRole("heading", { name: "Sign in" })).toBeVisible();
    await shoot("login");

    await page.getByLabel("Username").fill("admin");
    await page.getByLabel("Password").fill("wrong");
    await page.getByRole("button", { name: "Sign in" }).click();
    await expect(page.getByRole("alert")).toContainText("Invalid username or password");
    expect(mock.state.loggedIn).toBe(false);
  });

  test("signs in, lands on the overview and signs out", async ({ page, mockApi }) => {
    const mock = await mockApi({ loggedIn: false });
    await page.goto("/login");
    await page.getByLabel("Username").fill("admin");
    await page.getByLabel("Password").fill("correct horse");
    await page.getByRole("button", { name: "Sign in" }).click();
    await expect(page).toHaveURL(/\/$/);
    await expect(page.getByRole("heading", { name: "Overview" })).toBeVisible();
    expect(mock.mutations).toContain("POST /auth/login");

    await page.getByRole("button", { name: "Sign out" }).click();
    await expect(page).toHaveURL(/\/login/);
    expect(mock.mutations).toContain("POST /auth/logout");
  });

  test("changes the password", async ({ page, mockApi, shoot }) => {
    const mock = await mockApi();
    await page.goto("/");
    await page.getByRole("button", { name: "Change password" }).click();
    const dialog = page.getByRole("dialog", { name: "Change password" });
    const submit = dialog.getByRole("button", { name: "Change password" });

    await dialog.getByLabel("Current password").fill("correct horse");
    await dialog.getByLabel("New password", { exact: false }).first().fill("short");
    await submit.click();
    await expect(dialog.getByText("Use at least 12 characters.")).toBeVisible();
    await shoot("change-password");
    expect(mock.mutations).not.toContain("POST /auth/password");

    await dialog.getByLabel("New password", { exact: false }).first().fill("battery staple 9");
    await dialog.getByLabel("Repeat new password").fill("battery staple 9");
    await submit.click();
    await expect(page.getByText("Password changed")).toBeVisible();
    await expect(dialog).toBeHidden();
    expect(mock.mutations).toContain("POST /auth/password");
  });
});

test.describe("users and roles", () => {
  test("an admin adds, changes, disables and resets users", async ({ page, mockApi, shoot }) => {
    const mock = await mockApi();
    await page.goto("/");
    await page.getByRole("navigation", { name: "Main" }).getByRole("link", { name: "Users" }).click();
    const row = (name: string) => page.getByTestId("user-row").filter({ hasText: name });
    await expect(row("admin").getByRole("button")).toHaveCount(0);
    await shoot("users");

    await page.getByRole("button", { name: "Add user" }).click();
    const add = page.getByRole("dialog", { name: "Add user" });
    await add.getByLabel("Username").fill("jo");
    await add.getByLabel("Role").selectOption("operator");
    await add.getByRole("button", { name: "Add user" }).click();
    await expect(page.getByTestId("issued-password")).toHaveText("generated-once-4f1c");
    await shoot("user-password");
    await page.getByRole("button", { name: "Done" }).click();
    await expect(page.getByTestId("issued-password")).toHaveCount(0);

    await page.getByLabel("Role of jo").selectOption("viewer");
    await expect(page.getByText("jo is now viewer")).toBeVisible();

    await row("jo").getByRole("button", { name: "Reset password" }).click();
    await page.getByRole("dialog").getByRole("button", { name: "Reset password" }).click();
    await expect(page.getByTestId("issued-password")).toHaveText("generated-again-9b2e");
    await page.getByRole("button", { name: "Done" }).click();

    await row("jo").getByRole("button", { name: "Disable" }).click();
    await page.getByRole("dialog").getByRole("button", { name: "Disable user" }).click();
    await expect(row("jo")).toContainText("Disabled");
    await row("jo").getByRole("button", { name: "Enable" }).click();
    await expect(row("jo")).toContainText("Active");
    expect(mock.bodies).toContainEqual({ username: "jo", role: "operator" });
    expect(mock.bodies).toContainEqual({ disabled: true });
  });

  test("an admin searches the audit log", async ({ page, mockApi, shoot }) => {
    await mockApi();
    await page.goto("/");
    await page.getByRole("navigation", { name: "Main" }).getByRole("link", { name: "Audit log" }).click();
    const rows = page.getByTestId("audit-row");
    await expect(rows).toHaveCount(6);
    await expect(rows.first()).toContainText("Interval s: 60 → 30");
    await shoot("audit");
    await page.getByRole("button", { name: "Show older entries" }).click();
    await expect(rows).toHaveCount(8);
    await expect(page.getByRole("button", { name: "Show older entries" })).toHaveCount(0);

    await page.getByRole("searchbox", { name: "Name" }).fill("NOC");
    await page.getByRole("button", { name: "Search" }).click();
    await expect(rows).toHaveCount(1);
    await expect(rows).toContainText("Target deleted");
    await expect(page).toHaveURL(/q=NOC/);
    await page.getByLabel("Action").selectOption("sign_in");
    await expect(page.getByText("No entries match these filters")).toBeVisible();
    await page.getByRole("button", { name: "Clear filters" }).click();
    await expect(page.getByRole("searchbox", { name: "Name" })).toHaveValue("");
    await page.getByLabel("Time range").selectOption("24h");
    await expect(rows).toHaveCount(4);
  });

  test("a viewer sees the data but no controls", async ({ page, mockApi, shoot }) => {
    await mockApi({ role: "viewer" });
    await page.goto("/targets");
    await expect(page.getByTestId("target-row").first()).toBeVisible();
    await expect(page.getByRole("button", { name: /Add target|Edit|Delete/ })).toHaveCount(0);
    const nav = page.getByRole("navigation", { name: "Main" });
    await expect(nav.getByRole("link", { name: "Users" })).toHaveCount(0);
    await expect(nav.getByRole("link", { name: "Live MTR" })).toHaveCount(0);
    await page.goto("/agents?add=1");
    await expect(page.getByTestId("agent-row").first()).toBeVisible();
    await expect(page.getByRole("dialog")).toHaveCount(0);
    await page.goto(`/agents/${fx.IDS.fra}`);
    await expect(page.getByLabel("Region")).toBeDisabled();
    await shoot("agent-detail-viewer");
    await page.goto("/users");
    await expect(page.getByText("Only admins can manage users")).toBeVisible();
    await page.goto("/audit");
    await expect(page.getByText("Only admins can see the audit log")).toBeVisible();
    await page.goto("/mtr");
    await expect(page.getByText("Live traces need the operator role")).toBeVisible();
  });
});

test.describe("overview", () => {
  test("shows fleet figures, the agent map and recent changes", async ({ page, mockApi, shoot }) => {
    await mockApi();
    await page.goto("/");
    await expect(page.getByRole("heading", { name: "Overview" })).toBeVisible();
    const figures = page.getByRole("group", { name: "Key figures" });
    await expect(figures).toContainText("2 / 4");
    await expect(figures).toContainText("1 offline, 1 disabled");
    await expect(figures).toContainText("Flapping paths (24 h)");

    const feed = page.getByTestId("change-feed");
    await expect(feed.getByRole("listitem").first()).toBeVisible();
    await expect(feed).toContainText("fra-1");
    await expect(feed).toContainText("payments-api");

    // The map falls back to a list when WebGL is unavailable, so accept either.
    await expect(page.getByTestId("agent-map").or(page.getByTestId("agent-map-fallback"))).toBeVisible();
    await shoot("overview");
  });

  test("navigates with the left navigation", async ({ page, mockApi }) => {
    await mockApi();
    await page.goto("/");
    const nav = page.getByRole("navigation", { name: "Main" });
    for (const [name, heading] of [
      ["Agents", "Agents"],
      ["Targets", "Targets"],
      ["Live MTR", "Live MTR"],
      ["Route changes", "Route changes"],
      ["Overview", "Overview"],
    ] as const) {
      await nav.getByRole("link", { name }).click();
      await expect(page.getByRole("heading", { level: 1, name: heading })).toBeVisible();
    }
  });

  test("toggles the theme and remembers it", async ({ page, mockApi }) => {
    await mockApi();
    await page.goto("/");
    const html = page.locator("html");
    const before = await html.getAttribute("data-theme");
    await page.getByRole("button", { name: /theme/i }).click();
    await expect(html).not.toHaveAttribute("data-theme", before ?? "");
    const chosen = await html.getAttribute("data-theme");
    await page.reload();
    await expect(html).toHaveAttribute("data-theme", chosen ?? "");
  });
});

test.describe("agents", () => {
  test("lists agents with status", async ({ page, mockApi, shoot }) => {
    await mockApi();
    await page.goto("/agents");
    const rows = page.getByTestId("agent-row");
    await expect(rows).toHaveCount(4);
    await expect(rows.filter({ hasText: "fra-1" })).toContainText("Online");
    await expect(rows.filter({ hasText: "sgp-1" })).toContainText("Offline");
    await expect(rows.filter({ hasText: "old-lab" })).toContainText("Disabled");
    await expect(rows.filter({ hasText: "fra-1" })).toContainText("edge-fra-01.example.net");
    await shoot("agents");
  });

  test("creates an enrollment token and shows the join command", async ({ page, mockApi, shoot }) => {
    const mock = await mockApi();
    await page.goto("/agents");
    await page.getByRole("button", { name: "Add agent" }).first().click();
    const dialog = page.getByRole("dialog", { name: "Add an agent" });
    await expect(dialog).toBeVisible();

    // Validation blocks an empty name.
    await dialog.getByRole("button", { name: "Create token" }).click();
    await expect(dialog.getByText(/name/i).first()).toBeVisible();
    expect(mock.mutations).not.toContain("POST /enrollment-tokens");

    await dialog.getByLabel("Token name").fill("ams-edge-02");
    await dialog.getByRole("button", { name: "Create token" }).click();
    const command = dialog.getByTestId("join-command");
    await expect(command).toContainText("--token mtr_enroll_3f9a1c7e5b2d4086a1f3c9e7");
    await expect(command).toContainText("mtr.example.net");
    await expect(command).toContainText("sudo mtr-agent enroll --data-dir /var/lib/mtr-agent");
    expect(mock.mutations).toContain("POST /enrollment-tokens");
    await shoot("agents-add-dialog");

    // The secret is shown once: leaving without copying it needs a confirmation.
    await dialog.getByRole("button", { name: "Done" }).click();
    await expect(dialog.getByRole("alertdialog")).toContainText("has not been copied");
    await dialog.getByRole("button", { name: "Keep open" }).click();
    await expect(dialog.getByRole("alertdialog")).toBeHidden();
    await expect(dialog).toBeVisible();

    await page.keyboard.press("Escape");
    await expect(dialog.getByRole("alertdialog")).toBeVisible();
    await dialog.getByRole("button", { name: "Keep open" }).click();

    await page.context().grantPermissions(["clipboard-read", "clipboard-write"]);
    await dialog.getByRole("button", { name: "Copy command" }).click();
    await expect(dialog.getByRole("button", { name: "Copied" })).toBeVisible();
    await dialog.getByRole("button", { name: "Done" }).click();
    await expect(dialog).toBeHidden();
  });

  test("falls back to the raw secret when the server settings cannot be loaded", async ({ page, mockApi, tolerate }) => {
    tolerate(/HTTP 500 GET \/api\/v1\/settings/);
    await mockApi();
    // Registered after the mock, so it wins for these two calls.
    await page.route("**/api/v1/settings", (route) => route.fulfill({ status: 500, contentType: "application/json", body: JSON.stringify({ error: "internal", message: "boom" }) }));
    await page.route("**/api/v1/enrollment-tokens", (route) => {
      if (route.request().method() !== "POST") return route.fallback();
      const now = new Date().toISOString();
      const token = { id: "tk_x", name: "ams-edge-03", created_at: now, expires_at: now, max_uses: 1, uses: 0, revoked: false };
      return route.fulfill({ status: 201, json: { token, secret: "mtr_enroll_3f9a1c7e5b2d4086a1f3c9e7", join_command: "" } });
    });
    await page.goto("/agents");
    await page.getByRole("button", { name: "Add agent" }).first().click();
    const dialog = page.getByRole("dialog", { name: "Add an agent" });
    await dialog.getByLabel("Token name").fill("ams-edge-03");
    await dialog.getByRole("button", { name: "Create token" }).click();

    await expect(dialog.getByTestId("join-secret")).toContainText("mtr_enroll_3f9a1c7e5b2d4086a1f3c9e7");
    await expect(dialog.getByTestId("join-command")).toHaveCount(0);
    await expect(dialog.getByRole("alert")).toContainText("Could not load the server settings", { timeout: 15_000 });
    await expect(dialog.getByRole("button", { name: "Retry" })).toBeVisible();
    await dialog.getByRole("button", { name: "Done" }).click();
    await dialog.getByRole("button", { name: "Close without copying" }).click();
    await expect(dialog).toBeHidden();
  });
});

test.describe("agent detail", () => {
  test("shows status, assigned targets and saves edits", async ({ page, mockApi, shoot }) => {
    const mock = await mockApi();
    await page.goto(`/agents/${fx.IDS.fra}`);
    await expect(page.getByRole("heading", { level: 1, name: /fra-1/ })).toBeVisible();
    await expect(page.getByText("edge-fra-01.example.net").first()).toBeVisible();
    const assigned = page.getByTestId("assigned-target");
    await expect(assigned).toHaveCount(2);
    await expect(assigned.filter({ hasText: "cloudflare-dns" })).toContainText("ms");
    await shoot("agent-detail");

    await page.getByLabel("Region").fill("eu-central-2");
    await page.getByRole("button", { name: "Save changes" }).click();
    await expect.poll(() => mock.mutations).toContain(`PATCH /agents/${fx.IDS.fra}`);
  });

  test("confirms before deleting an agent", async ({ page, mockApi }) => {
    const mock = await mockApi();
    await page.goto(`/agents/${fx.IDS.lab}`);
    await page.getByRole("button", { name: "Delete" }).first().click();
    const dialog = page.getByRole("dialog", { name: "Delete old-lab?" });
    await expect(dialog).toBeVisible();
    await dialog.getByRole("button", { name: "Cancel" }).click();
    expect(mock.mutations).not.toContain(`DELETE /agents/${fx.IDS.lab}`);

    await page.getByRole("button", { name: "Delete" }).first().click();
    await page.getByRole("button", { name: "Delete agent" }).click();
    await expect(page).toHaveURL(/\/agents$/);
    expect(mock.mutations).toContain(`DELETE /agents/${fx.IDS.lab}`);
  });
});

test.describe("targets", () => {
  test("lists targets, creates one and deletes with confirmation", async ({ page, mockApi, shoot }) => {
    const mock = await mockApi();
    await page.goto("/targets");
    const rows = page.getByTestId("target-row");
    await expect(rows).toHaveCount(2);
    await expect(rows.filter({ hasText: "payments-api" })).toContainText("TCP");
    await shoot("targets");

    await page.getByRole("button", { name: "Add target" }).first().click();
    const dialog = page.getByRole("dialog", { name: "Add target" });
    await expect(dialog).toBeVisible();
    await dialog.getByRole("button", { name: "Create target" }).click();
    await expect(dialog.getByText(/host/i).first()).toBeVisible();
    expect(mock.mutations).not.toContain("POST /targets");

    await dialog.getByLabel("Host").fill("quad9.net");
    await dialog.getByLabel("Name").fill("quad9");
    await shoot("targets-create-form");
    await dialog.getByRole("button", { name: "Create target" }).click();
    await expect(dialog).toBeHidden();
    await expect(rows).toHaveCount(3);
    await expect(rows.filter({ hasText: "quad9" })).toBeVisible();
    expect(mock.mutations).toContain("POST /targets");

    await page.getByRole("button", { name: "Delete quad9" }).click();
    const confirm = page.getByRole("dialog", { name: "Delete quad9?" });
    await expect(confirm).toBeVisible();
    await shoot("targets-delete-confirm");
    await confirm.getByRole("button", { name: "Delete target" }).click();
    await expect(rows).toHaveCount(2);
  });
});

test.describe("target detail", () => {
  test("shows the agent matrix and links to the path view", async ({ page, mockApi, shoot }) => {
    await mockApi();
    await page.goto(`/targets/${fx.IDS.cloudflare}`);
    await expect(page.getByRole("heading", { level: 1, name: /cloudflare-dns/ })).toBeVisible();
    const rows = page.getByTestId("matrix-row");
    await expect(rows.first()).toBeVisible();
    await expect(rows.filter({ hasText: "fra-1" })).toContainText("15.4 ms");
    await shoot("target-detail");

    await rows.filter({ hasText: "fra-1" }).click();
    await expect(page).toHaveURL(new RegExp(`/paths/${fx.IDS.fra}/${fx.IDS.cloudflare}`));
  });
});

test.describe("path view", () => {
  test("renders chart, steps through changes and loads hop detail", async ({ page, mockApi, shoot }) => {
    await mockApi();
    await page.goto(`/paths/${fx.IDS.fra}/${fx.IDS.cloudflare}`);
    await expect(page.getByRole("heading", { level: 1, name: /fra-1/ })).toBeVisible();

    const summary = page.getByRole("group", { name: "Summary" });
    await expect(summary).toContainText("Latest RTT");
    await expect(summary).toContainText("95th percentile");

    await expect(page.getByTestId("latency-chart").locator("canvas").first()).toBeVisible();
    await expect(page.getByTestId("hop-graph")).toBeVisible();

    // Timeline: flapping burst is grouped; the position label tracks stepping.
    const position = page.getByTestId("timeline-position");
    await expect(position).toContainText("changes");
    await expect(page.getByTestId("flap-title")).toContainText(/⇄.*3 flips/);
    const newer = page.getByRole("button", { name: "Next change (newer)" });
    const older = page.getByRole("button", { name: "Previous change (older)" });
    await page.getByTestId("timeline-change").first().click();
    await expect(position).toContainText(/Change \d+ of \d+/);
    const first = (await position.textContent()) ?? "";
    await older.click();
    await expect(position).not.toHaveText(first);
    await newer.click();
    await expect(position).toHaveText(first);
    await expect(page).toHaveURL(/change=rc_/);

    // The graph compares the two paths of the selected change.
    await expect(page.getByTestId("hop-node").first()).toBeVisible();

    // Hop detail loads on its own; "Reload" refreshes it.
    await expect(page.getByRole("button", { name: "Reload" })).toBeVisible();
    const table = page.getByRole("region", { name: "Hops of the selected run" });
    await expect(table).toBeVisible();
    await expect(table).toContainText("one.one.one.one");
    await expect(table).toContainText("AS13335");
    await shoot("path-view");
  });

  test("fits every node of the hop graph inside the canvas", async ({ page, mockApi }) => {
    await mockApi();
    await page.goto(`/paths/${fx.IDS.fra}/${fx.IDS.cloudflare}?change=rc_2`);
    const canvas = page.getByTestId("hop-graph");
    const nodes = page.getByTestId("hop-node");
    await expect(nodes.first()).toBeVisible();
    const inside = async () => {
      const box = await canvas.boundingBox();
      if (!box) throw new Error("hop graph has no box");
      const count = await nodes.count();
      expect(count).toBeGreaterThan(2);
      for (let i = 0; i < count; i++) {
        const n = await nodes.nth(i).boundingBox();
        if (!n) throw new Error("hop node has no box");
        expect(n.x).toBeGreaterThanOrEqual(box.x - 1);
        expect(n.y).toBeGreaterThanOrEqual(box.y - 1);
        expect(n.x + n.width).toBeLessThanOrEqual(box.x + box.width + 1);
        expect(n.y + n.height).toBeLessThanOrEqual(box.y + box.height + 1);
      }
    };
    await expect.poll(async () => { try { await inside(); return true; } catch { return false; } }).toBe(true);
    // Still fitted after the viewport shrinks.
    await page.setViewportSize({ width: 600, height: 900 });
    await expect.poll(async () => { try { await inside(); return true; } catch { return false; } }).toBe(true);
  });

  test("deep-links to a change via the query string and switches range", async ({ page, mockApi }) => {
    await mockApi();
    await page.goto(`/paths/${fx.IDS.fra}/${fx.IDS.cloudflare}?change=rc_2`);
    await expect(page.getByTestId("timeline-position")).toContainText(/Change \d+ of \d+/);
    await expect(page.locator('[data-testid="timeline-change"][aria-current="true"]')).toBeVisible();
    await page.getByRole("group", { name: "Time range" }).getByRole("button", { name: "6h" }).click();
    await expect(page).toHaveURL(/range=6h/);
    await expect(page).not.toHaveURL(/change=/);
  });

  test("explains that hop detail needs the agent to be online", async ({ page, mockApi, tolerate }) => {
    tolerate(/^HTTP 503 GET \/api\/v1\/agents\/ag_sgp1\/runs$/);
    await mockApi();
    await page.goto(`/paths/${fx.IDS.sgp}/${fx.IDS.api}`);
    await expect(page.getByText("The agent is offline")).toBeVisible();
  });
});

test.describe("live mtr", () => {
  test("starts a trace and streams the table", async ({ page, mockApi, shoot }) => {
    const mock = await mockApi();
    await page.goto("/mtr");
    await expect(page.getByText("No trace running")).toBeVisible();

    // Validation: nothing selected.
    await page.getByRole("button", { name: "Start trace" }).click();
    await expect(page.getByRole("alert").first()).toBeVisible();

    // Offline and disabled agents cannot be picked.
    await expect(page.getByRole("checkbox", { name: /sgp-1/ })).toBeDisabled();
    await expect(page.getByRole("checkbox", { name: /old-lab/ })).toBeDisabled();

    await page.getByRole("checkbox", { name: /fra-1/ }).check();
    await page.getByLabel("Host").fill("one.one.one.one");
    await page.getByRole("button", { name: "Start trace" }).click();

    const session = page.getByTestId("mtr-session");
    await expect(session).toBeVisible();
    await expect(session).toContainText("Done");
    await expect(session).toContainText("round 3 of 3");
    const rows = session.getByTestId("mtr-rows").getByRole("row");
    await expect(rows).toHaveCount(fx.hopsA.length);
    await expect(session).toContainText("one.one.one.one");
    await expect(session).toContainText("AS13335");
    expect(mock.mutations).toContain("POST /mtr");
    expect(mock.bodies.at(-1)).toMatchObject({ agent_ids: [fx.IDS.fra], host: "one.one.one.one", protocol: "icmp" });
    await shoot("live-mtr");
  });
});

test.describe("changes", () => {
  test("lists and filters route changes", async ({ page, mockApi, shoot }) => {
    await mockApi();
    await page.goto("/changes");
    const rows = page.getByTestId("change-row");
    await expect(rows).toHaveCount(fx.allChanges().length);
    await expect(page.getByText(`${fx.allChanges().length} changes`)).toBeVisible();
    await expect(rows.filter({ hasText: "Flapping" }).first()).toBeVisible();
    await shoot("changes");

    const nycChanges = fx.allChanges().filter((c) => c.agent_id === fx.IDS.nyc).length;
    const asPathChanges = fx.allChanges().filter((c) => c.kind === "as_path").length;
    await page.getByLabel("Agent").selectOption(fx.IDS.nyc);
    await expect(rows).toHaveCount(nycChanges);
    await expect(page).toHaveURL(/agent=ag_nyc1/);

    await page.getByRole("button", { name: "Clear filters" }).first().click();
    await expect(rows).toHaveCount(fx.allChanges().length);

    await page.getByLabel("Kind").selectOption("as_path");
    await expect(rows).toHaveCount(asPathChanges);
    await page.getByLabel("Agent").selectOption(fx.IDS.fra);
    await expect(rows).toHaveCount(fx.allChanges().filter((c) => c.kind === "as_path" && c.agent_id === fx.IDS.fra).length);
    await page.getByLabel("Kind").selectOption("unreachable");
    await expect(page.getByText("No changes match these filters")).toBeVisible();
    await page.getByRole("button", { name: "Clear filters" }).last().click();
    await expect(rows.first()).toBeVisible();
  });

  test("links a change to the path view with the change selected", async ({ page, mockApi }) => {
    await mockApi();
    await page.goto("/changes");
    await page.getByTestId("change-row").filter({ hasText: "payments-api" }).getByRole("link").first().click();
    await expect(page).toHaveURL(/\/paths\/ag_nyc1\/tg_api\?change=rc_nyc_1/);
  });
});

test.describe("responsive", () => {
  test("works at phone width with the navigation drawer", async ({ page, mockApi, shoot }) => {
    await mockApi();
    await page.setViewportSize({ width: 390, height: 844 });
    await page.goto("/agents");
    await expect(page.getByTestId("agent-row").first()).toBeVisible();
    const overflow = await page.evaluate(() => document.documentElement.scrollWidth - window.innerWidth);
    expect(overflow, "no horizontal page scroll").toBeLessThanOrEqual(0);

    await page.getByRole("button", { name: "Open navigation" }).click();
    await page.getByRole("navigation", { name: "Main" }).getByRole("link", { name: "Targets" }).click();
    await expect(page.getByRole("heading", { level: 1, name: "Targets" })).toBeVisible();
    await expect(page.getByTestId("target-row").first()).toBeVisible();
    const targetsOverflow = await page.evaluate(() => document.documentElement.scrollWidth - window.innerWidth);
    expect(targetsOverflow, "no horizontal page scroll on the targets table").toBeLessThanOrEqual(0);
    await shoot("mobile-targets");
  });
});

test.describe("errors", () => {
  test("shows an error state with retry when the API fails", async ({ page, mockApi, tolerate }) => {
    tolerate(/^HTTP 500 GET \/api\/v1\/agents$/);
    await mockApi();
    let calls = 0;
    await page.route("**/api/v1/agents", (route) => {
      calls += 1;
      if (calls <= 3) return route.fulfill({ status: 500, contentType: "application/json", body: JSON.stringify({ error: "internal", message: "database is locked" }) });
      return route.fallback();
    });
    await page.goto("/agents");
    // The query retries twice with backoff before the page shows the error.
    await expect(page.getByRole("alert").getByText("database is locked")).toBeVisible({ timeout: 15_000 });
    await page.getByRole("button", { name: "Try again" }).click();
    await expect(page.getByTestId("agent-row").first()).toBeVisible();
  });
});
