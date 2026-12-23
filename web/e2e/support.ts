/** Shared test harness: API mock, console-error guard and light/dark screenshots. */
import { expect, test as base, type Page } from "@playwright/test";
import { installMock, type Mock, type MockOptions } from "./mock";

type Fixtures = {
  /** Problems the page reported (console errors, uncaught exceptions, failed same-origin requests). */
  problems: string[];
  tolerated: RegExp[];
  /** Declares problems a test provokes on purpose (matched against the problem text). */
  tolerate: (pattern: RegExp) => void;
  /** Installs the API fake; call before the first navigation. */
  mockApi: (options?: MockOptions) => Promise<Mock>;
  /** Saves `<name>-light.png` and `<name>-dark.png` of the current page. */
  shoot: (name: string) => Promise<void>;
};

export const test = base.extend<Fixtures>({
  tolerate: async ({ tolerated }, use) => {
    await use((pattern) => void tolerated.push(pattern));
  },

  tolerated: async ({}, use) => {
    await use([]);
  },

  problems: async ({ page, tolerated }, use) => {
    const problems: string[] = [];
    page.on("console", (msg) => {
      // The browser logs every 4xx/5xx fetch as a console error; failing responses are checked below.
      if (msg.type() === "error" && !msg.text().startsWith("Failed to load resource")) problems.push(`console.error: ${msg.text()}`);
    });
    // A 404 means the UI asked for something the fixtures do not provide; 5xx is a server failure.
    page.on("response", (res) => {
      if (res.url().includes("/api/v1/") && (res.status() === 404 || res.status() >= 500)) problems.push(`HTTP ${res.status()} ${res.request().method()} ${new URL(res.url()).pathname}`);
    });
    page.on("pageerror", (err) => problems.push(`pageerror: ${err.message}`));
    await use(problems);
    expect(
      problems.filter((p) => !tolerated.some((t) => t.test(p))),
      "the page must not log errors",
    ).toEqual([]);
  },

  mockApi: async ({ page, problems }, use) => {
    // Referencing `problems` guarantees the listeners are attached before any navigation.
    void problems;
    await use((options) => installMock(page, options));
  },

  shoot: async ({ page }, use, testInfo) => {
    // $SCREENSHOT_DIR, or ui-fixtures/ inside Playwright's output directory (test-results/, git-ignored).
    const dir = process.env.SCREENSHOT_DIR ?? `${testInfo.project.outputDir}/ui-fixtures`;
    await use(async (name) => {
      // The app shell scrolls inside <main>, so `fullPage` alone captures only the viewport.
      // Grow the viewport to fit the content for the shot, then restore it.
      const original = page.viewportSize();
      if (!original) throw new Error("shoot requires a fixed viewport");
      const grow = async () => {
        const chrome = await page.evaluate(() => {
          const main = document.querySelector("main");
          return main ? main.scrollHeight - main.clientHeight : 0;
        });
        if (chrome > 0) await page.setViewportSize({ width: original.width, height: Math.min(original.height + chrome, 5000) });
      };
      await settle(page);
      await grow();
      await page.emulateMedia({ colorScheme: "light" });
      await settle(page);
      await page.screenshot({ path: `${dir}/${name}-light.png`, fullPage: true });
      await page.emulateMedia({ colorScheme: "dark" });
      await settle(page);
      await page.screenshot({ path: `${dir}/${name}-dark.png`, fullPage: true });
      await page.emulateMedia({ colorScheme: "light" });
      await page.setViewportSize(original);
    });
  },
});

/** Waits for web fonts, skeletons and transitions so screenshots are stable. */
async function settle(page: Page): Promise<void> {
  await expect(page.locator('[aria-busy="true"]')).toHaveCount(0);
  await page.evaluate(() => document.fonts.ready.then(() => undefined));
  await page.waitForTimeout(250);
}

export { expect };
