import { expect as baseExpect, test, type Page } from "@playwright/test";

import { expectCleanBothWidths } from "./support/axe";
import { mockApi } from "./support/mock-api";
import { titled } from "./support/open";

// The first request of a route compiles it in `next dev`; on a loaded host that outlasts the default 5 s.
const expect = baseExpect.configure({ timeout: 30_000 });

// P5-IA-3 (C-966): the organization's AI models page with its folds opened and a save, which stage4-routes does not reach.

const json = (body: unknown, status = 200) => ({ status, contentType: "application/json", body: JSON.stringify(body) });
const set = <T>(value: T, source: "instance" | "org" | "default" = "default") => ({ value, source });

const effective = {
  llm: {
    posture: set("sanctioned_only", "instance"),
    endpoints: [
      {
        id: "gateway", provider: "litellm", display_name: "Users AI gateway",
        permitted: set(true, "instance"), key_scopes: set(["organization"], "instance"), allowed_models: set(["claude-sonnet"], "org"), origin_rule: null,
      },
    ],
  },
  egress: { posture: set("open"), open_lane: set("enabled"), org_allowlist: [], baseline_allowlist: [] },
  byo: { posture: set("owners_only", "instance"), source_cidrs: set(null), require_context_credentials: set(false) },
  agent_tokens: { max_age_days: set(90, "instance") },
  non_compliant_secrets: [
    { id: "s1", name: "old-key", workspace_id: null, reason: "mismatch" },
    { id: "s2", name: "lab-key", workspace_id: null, reason: "not_permitted" },
  ],
};
const governanceDoc = {
  llm: { posture: "sanctioned_only", endpoints: { gateway: { allowed: true, key_scopes: ["organization"], allowed_models: ["claude-sonnet"], origin: { allowed_organization_ids: [], allowed_workspace_ids: [], allowed_team_ids: [] } } } },
  egress: { posture: "open", open_lane: "enabled", allowlist: [] },
  byo: { posture: null, source_cidrs: [], require_context_credentials: false },
  agent_tokens: { max_age_days: null },
};

/** The shared mock plus an organization with an instance limit on its AI models and BYO, and a governance document that remembers PUTs. */
async function open(page: Page, path: string, scheme: "light" | "dark") {
  const errors: string[] = [];
  page.on("pageerror", (e) => errors.push(e.message));
  await mockApi(page);
  let doc: Record<string, unknown> = governanceDoc;
  let revision = 4;
  await page.route("**/v1/orgs/*/governance/effective", (r) => r.fulfill(json(effective)));
  await page.route("**/v1/orgs/*/agent-tokens**", (r) => r.fulfill(json({ items: [], next_cursor: null })));
  await page.route("**/v1/governance/instance", (r) =>
    r.fulfill(json({ llm: { allowed_key_scopes: [], minimum_posture: "sanctioned_only", require_key_origin: false, known_llm_hosts: [], endpoints: [] }, egress: { minimum_posture: "open", open_lane_minimum: "enabled", baseline_allowlist: [] }, byo: { enabled: true, minimum_posture: "owners_only", default_source_cidrs: [], require_context_credentials: false }, agent_tokens: { max_age_days: 90 } })),
  );
  await page.route(/\/v1\/orgs\/[^/]+\/governance$/, async (r) => {
    if (r.request().method() === "PUT") {
      const body = r.request().postDataJSON() as { document: Record<string, unknown> };
      doc = body.document;
      revision += 1;
    }
    return r.fulfill(json({ document: doc, revision }));
  });
  await page.emulateMedia({ colorScheme: scheme });
  await page.goto(path);
  await page.locator("h1, h2").first().waitFor();
  await page.waitForLoadState("networkidle");
  await expect.poll(() => page.locator("html").getAttribute("data-theme"), { timeout: 20_000 }).toBe(scheme);
  await titled(page);
  expect(errors, `${path} threw`).toEqual([]);
}

for (const scheme of ["light", "dark"] as const) {
  test(`${scheme}: an organization admin narrows the allowed models and the page keeps Administration's limit visible above`, async ({ page }) => {
    await page.setViewportSize({ width: 1280, height: 900 });
    await open(page, "/o/acme/ai-models", scheme);
    // (P5-REFINE-20, org-7) What Administration set comes last, collapsed: "Set above you".
    await page.getByTestId("models-above").locator("summary").click();
    const above = page.getByRole("region", { name: "Set for you by an Aurora administrator" });
    await expect(above).toContainText("Which AI keys agents may use");
    await expect(above).toContainText("Only keys an administrator approved");
    await expect(above).toContainText("Set for you by an Aurora administrator");
    await expect(page.getByTestId("keys-notice")).toContainText("2 AI keys no longer follow these rules");
    await expect(page.getByRole("link", { name: /Accounts/ }).first()).toHaveAttribute("href", /kind=ai-key/);
    // (P5-REFINE-17, org-7) Endpoints are collapsed, one disclosure per endpoint.
    await expect(page.getByTestId("models-summary")).toBeVisible();
    await page.getByTestId("models-endpoints").locator("summary").first().click();
    await page.getByTestId("models-endpoints").locator("details > summary").first().click();
    const models = page.getByLabel("Allowed models");
    await models.fill("claude-haiku");
    const put = page.waitForRequest((r) => r.method() === "PUT" && /\/governance$/.test(r.url()));
    await page.getByRole("button", { name: "Save" }).click();
    expect((await put).postDataJSON().document.llm.endpoints.gateway.allowed_models).toEqual(["claude-haiku"]);
    await expect(page.getByText(/Saved\./)).toBeVisible();
    // The fold is still there after the save (the page re-reads its rules, and the fold comes back collapsed).
    const fold = page.getByTestId("models-above");
    await expect(fold).toBeVisible();
    if (!(await fold.evaluate((d) => (d as HTMLDetailsElement).open))) await fold.locator("summary").click();
    await expect(above).toContainText("Only keys an administrator approved");
    await expect(page.getByRole("tab")).toHaveCount(0);
    await expectCleanBothWidths(page);
  });
}
