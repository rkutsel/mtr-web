/** Phone-width layout: no route may scroll horizontally, neither the page nor the app shell's <main>. */
import type { Page } from "@playwright/test";
import { expect, test } from "./support";
import * as fx from "./fixtures";

const ROUTES: { name: string; path: string; ready: (page: Page) => Promise<void> }[] = [
  { name: "overview", path: "/", ready: (p) => expect(p.getByTestId("change-feed")).toBeVisible() },
  { name: "agents", path: "/agents", ready: (p) => expect(p.getByTestId("agent-row").first()).toBeVisible() },
  { name: "agent detail", path: `/agents/${fx.IDS.fra}`, ready: (p) => expect(p.getByRole("heading", { level: 1, name: /fra-1/ })).toBeVisible() },
  { name: "targets", path: "/targets", ready: (p) => expect(p.getByTestId("target-row").first()).toBeVisible() },
  { name: "target detail", path: `/targets/${fx.IDS.cloudflare}`, ready: (p) => expect(p.getByRole("heading", { level: 1 })).toBeVisible() },
  { name: "changes", path: "/changes", ready: (p) => expect(p.getByTestId("change-row").first()).toBeVisible() },
  { name: "path view", path: `/paths/${fx.IDS.fra}/${fx.IDS.cloudflare}`, ready: (p) => expect(p.getByTestId("hop-graph")).toBeVisible() },
  { name: "users", path: "/users", ready: (p) => expect(p.getByTestId("user-row").first()).toBeVisible() },
  { name: "audit log", path: "/audit", ready: (p) => expect(p.getByTestId("audit-row").first()).toBeVisible() },
  { name: "live mtr", path: "/mtr", ready: (p) => expect(p.getByRole("heading", { level: 1, name: "Live MTR" })).toBeVisible() },
];

test.describe("phone width (390x844)", () => {
  test.use({ viewport: { width: 390, height: 844 } });

  for (const route of ROUTES) {
    test(`${route.name} does not scroll horizontally`, async ({ page, mockApi }) => {
      await mockApi();
      await page.goto(route.path);
      await route.ready(page);
      // Let lazy chunks (map, chart) and fonts settle before measuring.
      await expect(page.locator('[aria-busy="true"]')).toHaveCount(0);
      await page.waitForTimeout(300);
      const widths = await page.evaluate(() => {
        const doc = document.scrollingElement ?? document.documentElement;
        const main = document.querySelector("main");
        return { page: doc.scrollWidth - doc.clientWidth, main: main ? main.scrollWidth - main.clientWidth : 0 };
      });
      expect(widths.page, "page scrollWidth <= clientWidth").toBeLessThanOrEqual(0);
      expect(widths.main, "main scrollWidth <= clientWidth").toBeLessThanOrEqual(0);
    });
  }

  test("live mtr: result columns fit the viewport and the result is scrolled into view", async ({ page, mockApi }) => {
    await mockApi();
    await page.goto("/mtr");
    await page.getByRole("checkbox", { name: /fra-1/ }).check();
    await page.getByLabel("Host").fill("one.one.one.one");
    await page.getByRole("button", { name: "Start trace" }).click();

    const session = page.getByTestId("mtr-session");
    await expect(session).toContainText("Done");
    await expect(session.getByTestId("mtr-rows").getByRole("row").first()).toBeVisible();

    const viewport = page.viewportSize();
    expect(viewport).not.toBeNull();
    for (const name of ["Loss%", "Avg (ms)"]) {
      const header = session.getByRole("columnheader", { name });
      await expect(header).toBeVisible();
      const box = await header.boundingBox();
      expect(box, `${name} header has a box`).not.toBeNull();
      expect(box!.x, `${name} starts inside the viewport`).toBeGreaterThanOrEqual(0);
      expect(box!.x + box!.width, `${name} ends inside the viewport`).toBeLessThanOrEqual(viewport!.width);
    }

    // The result card was scrolled into view, so the user does not have to hunt for it below the form.
    const card = await page.getByLabel("Trace results").boundingBox();
    expect(card).not.toBeNull();
    expect(card!.y).toBeLessThan(viewport!.height);
    expect(card!.y + card!.height).toBeGreaterThan(0);

    const overflow = await page.evaluate(() => {
      const doc = document.scrollingElement ?? document.documentElement;
      const main = document.querySelector("main");
      return { page: doc.scrollWidth - doc.clientWidth, main: main ? main.scrollWidth - main.clientWidth : 0 };
    });
    expect(overflow.page).toBeLessThanOrEqual(0);
    expect(overflow.main).toBeLessThanOrEqual(0);
  });
});
