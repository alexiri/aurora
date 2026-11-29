import AxeBuilder from "@axe-core/playwright";
import { expect as baseExpect, test, type Page } from "@playwright/test";

import { overflow, openRoute } from "./support/open";

// The first request of a route compiles it in `next dev`; on a loaded host that outlasts the default 5 s.
const expect = baseExpect.configure({ timeout: 30_000 });

// P5-USAGE-2 (C-1004, C-1005; 14 §Usage): the usage view in its four places, mocked API (support/mock-api.ts).

async function axeClean(page: Page) {
  const { violations } = await new AxeBuilder({ page }).analyze();
  return violations
    .filter((v) => v.impact === "serious" || v.impact === "critical")
    .map((v) => `${v.id} (${v.impact}): ${v.nodes.map((n) => n.target.join(" ")).slice(0, 5).join(" | ")}`);
}

async function checked(page: Page) {
  expect(await overflow(page)).toBeLessThanOrEqual(0);
  expect(await axeClean(page)).toEqual([]);
}

for (const scheme of ["light", "dark"] as const) {
  for (const width of [1280, 390]) {
    test.describe(`${scheme} theme, ${width} px`, () => {
      test.use({ viewport: { width, height: 900 } });

      test("Activity › Usage: tiles, per-day chart, tables, table view", async ({ page }) => {
        await openRoute(page, "/o/acme/w/main/activity?tab=usage", scheme);
        await expect(page.getByRole("tab", { name: "Usage" })).toHaveAttribute("aria-selected", "true");
        await expect(page.getByText("Days are in UTC.")).toBeVisible();
        for (const label of ["Tokens", "Turns", "Turn time", "Awake time"]) await expect(page.getByText(label, { exact: true }).first()).toBeVisible();
        await expect(page.getByRole("heading", { name: "Tokens per day" })).toBeVisible();
        await expect(page.getByTestId("bar-chart")).toBeVisible();
        await expect(page.getByText("Deleted agent")).toBeVisible();
        await expect(page.getByText("Unknown model")).toBeVisible();
        await checked(page);
        // keyboard: focus the chart, move between bars
        await page.getByTestId("bar-chart").focus();
        await expect(page.getByTestId("bar-tooltip")).toBeVisible();
        await page.keyboard.press("ArrowLeft");
        await expect(page.getByTestId("bar-tooltip")).toBeVisible();
        await page.getByRole("button", { name: "Show as table" }).click();
        await expect(page.getByRole("table", { name: "Tokens per day" })).toBeVisible();
        await checked(page);
        // the range switch changes the URL
        await page.getByLabel("7 days").check({ force: true });
        await expect(page).toHaveURL(/range=7d/);
      });

      // FIX-307: two keys on one endpoint are two lines of one model, each with its key.
      test("By model shows a line per key, with its name or 'Another key'", async ({ page }) => {
        const line = (secret_id: string, key_name: string | null, input_tokens: number) => ({
          provider: "litellm", endpoint_id: "gateway", model: "claude-sonnet-4-5-with-a-rather-long-model-name", secret_id, key_name,
          turns: 3, turn_seconds: 270, input_tokens, output_tokens: 900, cache_read_tokens: 0, cache_write_tokens: 0,
        });
        const zero = { turns: 6, turn_seconds: 540, awake_seconds: 600, input_tokens: 21_000, output_tokens: 1_800, cache_read_tokens: 0, cache_write_tokens: 0 };
        await openRoute(page, "/o/acme/w/main/activity?tab=usage", scheme);
        // Registered after the shared mock, so it is asked first; the reload reads it.
        await page.route("**/v1/workspaces/*/usage?**", (route) =>
          route.fulfill({
            status: 200,
            contentType: "application/json",
            body: JSON.stringify({
              from: "2026-10-19", to: "2026-11-17", totals: zero, by_day: [{ day: "2026-11-17", ...zero }], by_agent: [], runtime_as_of: null,
              by_model: [line("00000000-0000-4000-8000-000000000301", "Team LiteLLM, shared by the platform group", 14_000), line("00000000-0000-4000-8000-000000000302", null, 7_000)],
            }),
          }),
        );
        await page.reload();
        const table = page.getByRole("table", { name: "Usage by model" });
        await expect(table.getByText("Team LiteLLM, shared by the platform group")).toBeVisible();
        await expect(table.getByText("Another key")).toBeVisible();
        await expect(table.getByText("claude-sonnet-4-5-with-a-rather-long-model-name")).toHaveCount(2);
        const text = await page.locator("body").innerText();
        expect(text).not.toMatch(/router|:claude-sonnet/i);
        await checked(page);
      });

      test("Activity opens on Requests; an agent's See usage filters Usage to it", async ({ page }) => {
        await openRoute(page, "/o/acme/w/main/activity", scheme);
        await expect(page.getByRole("tab", { name: "Requests" })).toHaveAttribute("aria-selected", "true");
        await openRoute(page, "/o/acme/w/main/activity?tab=usage&agent=00000000-0000-4000-8000-000000000011", scheme);
        await expect(page.getByRole("heading", { name: "Usage of Daneel" })).toBeVisible();
        await expect(page.getByRole("heading", { name: "By agent" })).toHaveCount(0);
        await checked(page);
      });

      test("the agent's Computer page shows the Usage card with See usage", async ({ page }) => {
        // (P5-REFINE-20 #11) The Usage card is on the Computer's Details (`?tab=computer` opens on Files).
        await openRoute(page, "/o/acme/w/main/agents/daneel?tab=details", scheme);
        const card = page.getByRole("region", { name: "Usage" });
        await expect(card).toBeVisible();
        await expect(card.getByRole("link", { name: "See usage" })).toHaveAttribute("href", /\/activity\?tab=usage&agent=/);
        await checked(page);
      });

      test("the organization's Data › Usage and Administration › Data › Usage", async ({ page }) => {
        await openRoute(page, "/o/acme/data?tab=usage", scheme);
        await expect(page.getByRole("tab")).toHaveText(["Retention", "Storage", "Audit log", "Usage"]);
        await expect(page.getByTestId("usage-view").getByLabel("Workspace", { exact: true })).toBeVisible();
        await expect(page.getByRole("heading", { name: "Top workspaces" })).toBeVisible();
        await checked(page);
        await openRoute(page, "/admin/data?tab=usage", scheme);
        await expect(page.getByTestId("usage-view").getByLabel("Organization", { exact: true })).toBeVisible();
        await expect(page.getByRole("heading", { name: "By organization" })).toBeVisible();
        await expect(page.getByText("Other workspaces")).toBeVisible();
        await checked(page);
      });
    });
  }
}
