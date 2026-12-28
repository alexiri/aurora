import { expect, test } from "@playwright/test";

import { openAccess } from "./support/access";
import { overflow } from "./support/open";

// P5-REFINE-13: the agent's Access tab on a phone. Theme, axe and sideways scrolling of the tab and its table at both
// widths and in both themes are in stage4-routes.spec.ts; what the table says is in tests/accounts.test.tsx.

test.describe("390 px", () => {
  test.use({ viewport: { width: 390, height: 844 } });

  // P5-REFINE-13 (access-2): under 600 px the title keeps its line; the level and the menu sit on their own line below.
  test("an Access row keeps its title on one line and puts the level and menu under it below 600 px", async ({ page }) => {
    await openAccess(page, "table", "light");
    const row = page.getByRole("listitem", { name: "acme-bot" });
    const title = await row.getByRole("heading", { level: 3 }).boundingBox();
    const level = await row.getByRole("combobox", { name: /Daneel's access to/ }).boundingBox();
    const menu = await row.getByRole("button", { name: /^More for/ }).boundingBox();
    // "GitHub · acme-bot" is about 140 px of text: it is not squeezed (nothing hidden) and stays on one line.
    expect(await row.getByRole("heading", { level: 3 }).evaluate((el) => el.scrollWidth - el.clientWidth)).toBeLessThanOrEqual(0);
    expect(title!.height).toBeLessThan(60);
    expect(level!.y).toBeGreaterThanOrEqual(title!.y + title!.height);
    expect(Math.abs(menu!.y - level!.y)).toBeLessThan(12);
    expect(await overflow(page)).toBeLessThanOrEqual(0);
  });
});
