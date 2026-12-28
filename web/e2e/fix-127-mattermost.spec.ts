import { expect, test, type Page } from "@playwright/test";

import { openMattermost, type FlowOptions } from "./support/mattermost-flow";
import { overflow, resize } from "./support/open";
import { serious } from "./support/axe";

// FIX-127 (D-195(g), C-710..C-714): the screens of the guided Mattermost path, on the mock API: both themes, axe and no
// horizontal scroll at 1280 px and then 390 px. What each step does is in tests/connectors-admin.test.tsx,
// tests/channels-guided.test.tsx and tests/agent-next-steps.test.tsx.

const ORG_CHANNELS = "/o/acme/channels";
const AGENT_CHANNELS = "/o/acme/w/main/agents/daneel?tab=channels";

async function check(page: Page) {
  for (const width of [1280, 390]) {
    await resize(page, width, 900);
    expect(await overflow(page), `@${width}`).toBeLessThanOrEqual(0);
    expect(await serious(page), `@${width}`).toEqual([]);
  }
}

for (const scheme of ["light", "dark"] as const) {
  test.describe(`${scheme} theme`, () => {
    test.use({ viewport: { width: 1280, height: 900 } });

    const screens: [string, (page: Page) => Promise<void>, { added?: boolean; state?: "not_added" | "waiting_for_host" | "disabled" | "needs_approval" }][] = [
      ["org channels: not added", async () => {}, {}],
      ["org channels: waiting for the host", async () => {}, { state: "waiting_for_host" }],
      [
        "stepper step 1",
        async (page) => {
          await page.getByRole("button", { name: /Connect Mattermost/ }).click();
          await page.getByLabel("Your Mattermost server").waitFor();
        },
        { added: true },
      ],
      [
        "stepper step 2",
        async (page) => {
          await page.getByRole("button", { name: /Connect Mattermost/ }).click();
          await page.getByLabel("Your Mattermost server").fill("https://chat.example.com");
          await page.getByLabel("Bot access token", { exact: true }).fill("t");
          await page.getByRole("button", { name: "Check" }).click();
          await page.getByLabel("Team").waitFor();
        },
        { added: true },
      ],
      [
        "done screen",
        async (page) => {
          await page.getByRole("button", { name: /Connect Mattermost/ }).click();
          await page.getByLabel("Your Mattermost server").fill("https://chat.example.com");
          await page.getByLabel("Bot access token", { exact: true }).fill("t");
          await page.getByRole("button", { name: "Check" }).click();
          await page.getByLabel("Team").selectOption("alpha");
          await page.getByRole("button", { name: "Connect" }).click();
          await page.getByTestId("connected-done").waitFor();
        },
        { added: true },
      ],
    ];
    for (const [name, act, opts] of screens) {
      test(`${name}: no horizontal scroll, no serious axe violations`, async ({ page }) => {
        await openMattermost(page, ORG_CHANNELS, scheme, opts);
        await act(page);
        await check(page);
      });
    }

    const agentScreens: [string, (page: Page) => Promise<void>, FlowOptions][] = [
      ["agent tab: attach with one integration", async (page) => page.getByRole("heading", { name: "Attach this agent to Mattermost" }).waitFor(), { added: true }],
      // (P5-POLISH-6, C6) No integration: the whole Channels tab is one empty state.
      ["agent tab: no integration", async (page) => page.getByText(/isn't in any chat yet/).waitFor(), { added: true, noIntegration: true }],
      ["agent tab: next steps", async (page) => page.getByTestId("next-steps").waitFor(), { added: true, attached: true }],
      [
        "agent tab: add to a channel",
        async (page) => {
          await page.getByRole("button", { name: "Add to a channel" }).click();
          await page.getByLabel("Channel", { exact: true }).waitFor();
        },
        { added: true, attached: true },
      ],
      [
        "agent tab: link required",
        async (page) => {
          await page.getByRole("button", { name: "Add to a channel" }).click();
          await page.getByRole("link", { name: "Link your chat account" }).waitFor();
        },
        { added: true, attached: true, spaces: "link_required" },
      ],
    ];
    for (const [name, act, opts] of agentScreens) {
      test(`${name}: no horizontal scroll, no serious axe violations`, async ({ page }) => {
        await openMattermost(page, AGENT_CHANNELS, scheme, opts);
        await act(page);
        await check(page);
      });
    }

    test("admin setup: the available callout", async ({ page }) => {
      await openMattermost(page, "/admin/setup", scheme);
      await expect(page.getByText("Mattermost is available — add it.")).toBeVisible();
      await check(page);
    });
  });
}
