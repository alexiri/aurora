import { expect, test } from "@playwright/test";

import { expectCleanBothWidths } from "./support/axe";
import { openRoute, overflow } from "./support/open";

// The workspace pages beyond what stage4-routes checks on each of them: a dialog, the tablet width, and the wide layout.

const BASE = "/o/acme/w/main";

for (const scheme of ["light", "dark"] as const) {
  test(`${scheme}: the Try a request dialog of Internet access is clean`, async ({ page }) => {
    await openRoute(page, `${BASE}/internet-access`, scheme);
    await page.getByRole("button", { name: "Try a request" }).click();
    await expect(page.getByRole("dialog", { name: "Try a request" })).toBeVisible();
    await expectCleanBothWidths(page);
  });
}

test.describe("768 px", () => {
  test.use({ viewport: { width: 768, height: 844 } });

  test("the workspace pages do not scroll sideways", async ({ page }) => {
    for (const path of ["", "/approvals", "/apps?tab=apps", "/people", "/internet-access"]) {
      await openRoute(page, `${BASE}${path}`, "light");
      expect(await overflow(page), path).toBeLessThanOrEqual(0);
    }
  });
});

// P5-LAYOUT-1 (D-439): no page caps its own width. At 1920 px the page content reaches the shell's right padding, and
// Apps lays its cards out four to a row.
test.describe("1920 px", () => {
  test.use({ viewport: { width: 1920, height: 1080 } });

  async function contentRight(page: import("@playwright/test").Page): Promise<number> {
    return page.evaluate(() => {
      const main = document.querySelector("main");
      const kids = Array.from(main?.children ?? []).filter((el) => el.getBoundingClientRect().width > 0);
      return Math.max(...kids.map((el) => el.getBoundingClientRect().right));
    });
  }

  test("Apps & accounts spans the content area; Apps shows four cards per row", async ({ page }) => {
    await openRoute(page, `${BASE}/apps?tab=apps`, "light");
    await expect(page.getByTestId("app-status").first()).toBeVisible();
    expect(await contentRight(page)).toBeGreaterThan(1920 - 48);
    const tops = await page.getByTestId("app-status").evaluateAll((els) =>
      els.map((el) => Math.round(el.closest("li")!.getBoundingClientRect().top)),
    );
    // The mock's ten apps that are ready to connect fill a row of four; no row holds more.
    const perRow = tops.map((t) => tops.filter((u) => u === t).length);
    expect(Math.max(...perRow)).toBe(4);
    expect(await overflow(page)).toBeLessThanOrEqual(0);
  });

  test("Internet access spans the content area", async ({ page }) => {
    await openRoute(page, `${BASE}/internet-access`, "light");
    await expect(page.getByRole("heading", { name: "History of internet rules" })).toBeVisible();
    expect(await contentRight(page)).toBeGreaterThan(1920 - 48);
    expect(await overflow(page)).toBeLessThanOrEqual(0);
  });
});
