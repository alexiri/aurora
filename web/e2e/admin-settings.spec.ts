import { expect, test, type Page } from "@playwright/test";

import { serious } from "./support/axe";
import { openRoute, overflow, resize } from "./support/open";

// The settings screens the route sweep (stage4-routes) does not reach: the two provider dialogs, the Internet access
// fields behind Customise and the Limits page with a long self-hosted host name. What the pages say and save is in tests/admin-settings*.test.tsx.

/** No sideways scroll and no serious or critical axe violation at 1280 px and, on the same page, at 390 px. */
async function checkBothWidths(page: Page) {
  for (const width of [1280, 390]) {
    await resize(page, width, 900);
    expect(await overflow(page), `@${width}: horizontal page scroll`).toBeLessThanOrEqual(0);
    expect(await serious(page), `@${width}: axe`).toEqual([]);
  }
}

for (const scheme of ["light", "dark"] as const) {
  test.describe(`${scheme} theme`, () => {
    test.use({ viewport: { width: 1280, height: 900 } });

    test("the AI endpoint dialog with its model roles and details", async ({ page }) => {
      await openRoute(page, "/admin/ai-models", scheme);
      await page.getByRole("button", { name: "Edit team" }).click();
      const dialog = page.getByRole("dialog");
      await expect(dialog.getByRole("button", { name: "Test connection" })).toBeVisible();
      await dialog.getByRole("button", { name: "Add model details" }).click();
      await expect(dialog.getByLabel("Model id 1")).toBeVisible();
      await checkBothWidths(page);
    });

    test("the sign-in provider dialog", async ({ page }) => {
      await openRoute(page, "/admin/people?tab=sign-in", scheme);
      await page.getByRole("button", { name: "Edit corp" }).click();
      await expect(page.getByRole("dialog").getByRole("button", { name: "Test discovery" })).toBeVisible();
      await checkBothWidths(page);
    });

    test("What agents may do › Internet access with Customise open", async ({ page }) => {
      await openRoute(page, "/admin/internet-access", scheme);
      await page.getByRole("button", { name: /Customise/ }).click();
      await expect(page.getByTestId("governance.egress.minimum_posture-locked-value")).toBeVisible();
      await checkBothWidths(page);
    });

    // (FIX-290) One self-hosted server registered for all organizations, with a long host name.
    test("the Limits page with a long private host name", async ({ page }) => {
      await openRoute(page, "/admin/platform?tab=limits", scheme);
      // Registered after the shared mock, so it answers first; the reload fetches it.
      await page.route("**/v1/admin/app-instances", (route) =>
        route.fulfill({
          json: {
            items: [{ id: "i1", org_id: null, builtin: false, status: "active", label: "Team wiki", host: "team-wiki.engineering.intranet.corp.example" }],
            next_cursor: null,
          },
        }),
      );
      await page.reload();
      await expect(page.getByText("team-wiki.engineering.intranet.corp.example")).toBeVisible();
      await checkBothWidths(page);
    });
  });
}
