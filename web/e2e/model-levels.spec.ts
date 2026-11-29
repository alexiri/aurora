import { expect, test, type Page } from "@playwright/test";

import { serious } from "./support/axe";
import { agent, id, mockApi, modelsByKeyReady, readinessReady, ws } from "./support/mock-api";
import { openThemed, overflow, type Scheme } from "./support/open";

// P6-MIX-3 (docs/14 §Instructions, Model sizes from several keys): set the Strongest model from a second key, save,
// reload and still see it; when that key stops being usable, one line under Strongest says so. A person sees sizes,
// keys and models only. Both themes at 1280 and 390 px, no horizontal scroll, axe with nothing excluded.

const SECOND = id(301);
const secondKey = {
  secret_id: SECOND, key_name: "Team LiteLLM, shared by the platform group", scope: "workspace", endpoint_id: "litellm", provider: "litellm",
  default_key: false, prefix: "team-litellm-shared-by-the-platf", translated: false, error: null,
  items: ["claude-opus-4-5-with-a-rather-long-model-name", "llama3:8b"].map((m) => ({
    model_id: m, harness_model_id: `team-litellm-shared-by-the-platf:${m}`, display_name: null,
  })),
};
const LONG = secondKey.items[0]!.model_id;
const OPTION = `${secondKey.key_name} · ${LONG}`;
const PROBLEM = `Strongest model can't be used: its key ${secondKey.key_name} isn't usable, because the key is not active (a pending proposal or a rejected one). Pick another key or model.`;

/** The mocked agent as a server would hold it: a PATCH changes it, and the second key can stop being usable. */
async function mock(page: Page) {
  const server = { agent: { ...agent } as Record<string, unknown>, keyBroken: false, patches: [] as Record<string, unknown>[] };
  await mockApi(page);
  await page.route("**/v1/**", async (route) => {
    const p = new URL(route.request().url()).pathname;
    const json = (b: unknown) => route.fulfill({ status: 200, contentType: "application/json", body: JSON.stringify(b) });
    if (p === `/v1/workspaces/${ws.id}/agents`) return json({ items: [server.agent] });
    if (p === `/v1/agents/${agent.id}`) {
      if (route.request().method() === "PATCH") {
        const body = route.request().postDataJSON() as Record<string, unknown>;
        server.patches.push(body);
        server.agent = { ...server.agent, ...body };
      }
      return json(server.agent);
    }
    if (p === "/v1/harnesses")
      return json({ default: "claude-code", items: [{ id: "claude-code", display_name: "Claude Code", available: true, dialects: [], model_roles: ["large", "medium", "small"] }] });
    if (p === `/v1/agents/${agent.id}/models`)
      return json({ items: [{ endpoint_id: "litellm", model_id: "claude-sonnet-4", provider: "litellm", dialects: [], display_name: null }] });
    if (p === `/v1/agents/${agent.id}/models/by-key`)
      return json({ ...modelsByKeyReady, groups: server.keyBroken ? modelsByKeyReady.groups : [...modelsByKeyReady.groups, secondKey] });
    if (p === `/v1/agents/${agent.id}/model-readiness`)
      return json({
        ...readinessReady,
        keys: [
          ...readinessReady.keys,
          { secret_id: SECOND, name: secondKey.key_name, scope: "workspace", endpoint_id: "litellm", provider: "litellm", usable: !server.keyBroken, reason: server.keyBroken ? "not_active" : null },
        ],
        default: server.keyBroken
          ? { ...readinessReady.default, roles_dropped: ["large"], roles_dropped_reasons: { large: "not_active" } }
          : readinessReady.default,
      });
    return route.fallback();
  });
  return server;
}

async function check(page: Page, shot: string) {
  expect(await overflow(page), "horizontal page scroll").toBeLessThanOrEqual(0);
  await page.screenshot({ path: shot, fullPage: true });
  expect(await serious(page)).toEqual([]);
  const text = await page.locator("body").innerText();
  expect(text).not.toMatch(/router/i);
  expect(text).not.toContain("team-litellm-shared-by-the-platf:");
}

for (const scheme of ["light", "dark"] as Scheme[]) {
  for (const width of [1280, 390]) {
    test.describe(`${scheme} theme, ${width} px`, () => {
      test.use({ viewport: { width, height: width === 1280 ? 900 : 844 } });

      test("Strongest from a second key: saved, still chosen after a reload, and one line when that key stops working", async ({ page }, info) => {
        const errors: string[] = [];
        page.on("pageerror", (e) => errors.push(e.message));
        const server = await mock(page);
        await openThemed(page, "/o/acme/w/main/agents/daneel?tab=instructions", scheme);
        const strongest = page.getByLabel("Strongest model");
        await expect(strongest.locator("optgroup")).toHaveCount(2);
        await expect(strongest.locator("optgroup").first()).toHaveAttribute("label", "AIGW (default key)");
        await strongest.selectOption({ label: OPTION });
        await page.getByRole("button", { name: "Save" }).click();
        await expect.poll(() => server.patches.length).toBe(1);
        expect(server.patches[0]!.model_roles).toEqual({ large: { secret_id: SECOND, model: LONG } });
        expect(server.patches[0]).not.toHaveProperty("subagent_model");

        await page.reload();
        await expect(strongest.locator("optgroup")).toHaveCount(2);
        await expect(strongest.locator("option:checked")).toHaveText(OPTION);
        await expect(page.getByTestId("size-problem")).toHaveCount(0);
        await page.waitForLoadState("networkidle");
        await strongest.scrollIntoViewIfNeeded();
        await check(page, info.outputPath(`saved-${scheme}-${width}.png`));

        server.keyBroken = true;
        await page.reload();
        await expect(page.getByTestId("size-problem")).toHaveText(PROBLEM);
        await expect(page.getByTestId("size-problem")).toHaveCount(1);
        await expect(strongest.locator("option:checked")).toHaveText(`${LONG} (not available now)`);
        await expect(strongest).toHaveAccessibleDescription(PROBLEM);
        // (D-385) The readiness list and the role warnings stay off this page.
        await expect(page.getByRole("list", { name: "Model roles" })).toHaveCount(0);
        await expect(page.getByTestId("role-warning")).toHaveCount(0);
        await page.waitForLoadState("networkidle");
        await check(page, info.outputPath(`unavailable-${scheme}-${width}.png`));
        expect(errors, "the page threw").toEqual([]);
      });
    });
  }
}
