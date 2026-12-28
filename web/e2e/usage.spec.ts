import { expect as baseExpect, test } from "@playwright/test";

import { expectClean, expectCleanBothWidths } from "./support/axe";
import { openRoute } from "./support/open";

// The first request of a route compiles it in `next dev`; on a loaded host that outlasts the default 5 s.
const expect = baseExpect.configure({ timeout: 30_000 });

// P5-USAGE-2 (C-1004, C-1005; 14 §Usage): what stage4-routes does not reach on the usage view, mocked API.

for (const scheme of ["light", "dark"] as const) {
  test(`${scheme}: the usage chart's tooltip and table view are clean`, async ({ page }) => {
    await openRoute(page, "/o/acme/w/main/activity?tab=usage", scheme);
    await page.getByTestId("bar-chart").focus();
    await page.keyboard.press("ArrowLeft");
    await expect(page.getByTestId("bar-tooltip")).toBeVisible();
    await expectCleanBothWidths(page);
    await page.getByRole("button", { name: "Show as table" }).click();
    await expect(page.getByRole("table", { name: "Tokens per day" })).toBeVisible();
    await expectCleanBothWidths(page);
  });
}

// FIX-307: two keys on one endpoint are two lines of one model, each with its key.
test("a long model and key name in Usage by model do not widen the page at 390 px", async ({ page }) => {
  const line = (secret_id: string, key_name: string | null, input_tokens: number) => ({
    provider: "litellm", endpoint_id: "gateway", model: "claude-sonnet-4-5-with-a-rather-long-model-name", secret_id, key_name,
    turns: 3, turn_seconds: 270, input_tokens, output_tokens: 900, cache_read_tokens: 0, cache_write_tokens: 0,
  });
  const zero = { turns: 6, turn_seconds: 540, awake_seconds: 600, input_tokens: 21_000, output_tokens: 1_800, cache_read_tokens: 0, cache_write_tokens: 0 };
  await page.setViewportSize({ width: 390, height: 900 });
  await openRoute(page, "/o/acme/w/main/activity?tab=usage", "light");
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
  await expect(table.getByText("claude-sonnet-4-5-with-a-rather-long-model-name")).toHaveCount(2);
  await expectClean(page);
});
