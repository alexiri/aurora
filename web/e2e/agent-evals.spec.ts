import { expect, test } from "@playwright/test";

import { openEvals } from "./support/evals";

// P4-EVAL-4: the agent's Tests page on a phone, and SEC-116: nothing the page shows is kept in storage or the URL.
// Theme, axe and sideways scrolling of the page, a run's page and the two dialogs are in stage4-routes.spec.ts; what
// they say is in tests/evals-page.test.tsx.

test.use({ viewport: { width: 390, height: 844 } });

test("on a phone the questions are a stacked list, and nothing the page shows is kept in storage or the URL", async ({ page }) => {
  await openEvals(page, "page", "light");
  // On a phone the tables are stacked lists with the same content; the table that is hidden is not announced twice.
  const questions = page.getByRole("list", { name: "Test questions" });
  await expect(questions).toBeVisible();
  await expect(questions.getByText("What is the name of the team's release branch?")).toBeVisible();
  const stored = await page.evaluate(() => JSON.stringify([{ ...localStorage }, { ...sessionStorage }]));
  expect(stored).not.toMatch(/release\/2026|ANSWER/);
  expect(page.url()).not.toMatch(/release|answer/i);
});
