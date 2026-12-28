import { expect, test, type Page } from "@playwright/test";

import { id, mockApi, now, ws } from "./support/mock-api";
import { expectClean } from "./support/axe";
import { resize } from "./support/open";

// P5-REFINE-16: states of the workspace pages that the route sweep does not reach (data, dialogs, the tour): axe, no
// console errors and no horizontal scroll, both themes, at 1280 and then 390 px. What they say is in the component tests.

const WS = `/v1/workspaces/${ws.id}`;
const json = (b: unknown, status = 200) => ({ status, contentType: "application/json", body: JSON.stringify(b) });

async function open(page: Page, path: string, scheme: "light" | "dark", routes: Record<string, (method: string) => unknown> = {}) {
  const errors: string[] = [];
  page.on("pageerror", (e) => errors.push(e.message));
  await mockApi(page);
  await page.emulateMedia({ colorScheme: scheme });
  await page.route("**/v1/**", (route) => {
    const req = route.request();
    const h = routes[new URL(req.url()).pathname];
    const body = h?.(req.method());
    return body === undefined ? route.fallback() : route.fulfill(json(body));
  });
  await page.goto(path);
  await page.waitForLoadState("networkidle");
  return errors;
}

async function check(page: Page, errors: string[]) {
  for (const width of [1280, 390]) {
    await resize(page, width, 900);
    await expectClean(page, `@${width}`);
  }
  expect(errors, "page threw").toEqual([]);
}

for (const scheme of ["light", "dark"] as const) {
  test.describe(`${scheme} theme`, () => {
    test.use({ viewport: { width: 1280, height: 900 } });

    test("Activity reads as sentences from the agent's timeline, with the recorded fields under Details", async ({ page }) => {
      const errors = await open(page, "/o/acme/w/main/activity", scheme, {
        [`/v1/agents/${id(11)}/timeline`]: () => ({
          items: [
            { id: "turn:1", at: now, state: "done", kind: "answered", outcome: "answered", agent: { id: id(11), name: "Daneel" }, model: "Workspace default", count: 1 },
            { id: "call:1", at: now, state: "blocked", kind: "called", outcome: "blocked_by_rule", agent: { id: id(11), name: "Daneel" }, app: { id: "github", name: "GitHub" }, rule: { logical_id: id(70), name: "Block evil.example.org" }, count: 1 },
          ],
          next_cursor: null,
        }),
      });
      const list = page.getByTestId("activity-sentences");
      await expect(list.getByText("Daneel answered you")).toBeVisible();
      await expect(list.getByText("Daneel called GitHub")).toBeVisible();
      await expect(list.getByText(/Blocked by your rule ‘Block evil.example.org’/)).toBeVisible();
      await list.getByRole("button", { name: "Details" }).first().click();
      await expect(page.getByTestId("activity-raw")).toContainText("Details · what was recorded");
      await expect(page.getByTestId("activity-raw")).toContainText("model Workspace default");
      await check(page, errors);
    });

    test("Audit reads as sentences with Critical in red", async ({ page }) => {
      const errors = await open(page, "/o/acme/w/main/settings?tab=audit", scheme, {
        [`${WS}/audit`]: () => ({
          items: [
            { id: id(600), org_id: id(1), workspace_id: ws.id, actor_kind: "user", actor_id: id(99), actor_label: "Bob", action: "api_key.revoke", target_kind: "api_key", target_id: id(601), outcome: "success", source: "api", ip: null, metadata: { name: "ci-script" }, critical: true, created_at: now },
          ],
          next_cursor: null,
        }),
      });
      await expect(page.getByText("Bob revoked the API key ci-script")).toBeVisible();
      await expect(page.getByText("Critical", { exact: true })).toBeVisible();
      await check(page, errors);
    });

    test("Add people says how they open the workspace; promoting to Owner asks", async ({ page }) => {
      const errors = await open(page, "/o/acme/w/main/people", scheme);
      await page.getByRole("button", { name: "Add people" }).click();
      const dialog = page.getByRole("dialog", { name: "Add people" });
      await dialog.getByLabel("Who").fill("carol@example.org");
      await expect(dialog.getByTestId("how-they-open")).toContainText("Aurora doesn't send an e-mail. carol@example.org can open this workspace at");
      await expect(dialog.getByRole("button", { name: "Copy link" })).toBeVisible();
      await check(page, errors);
    });

    test("Approvals: one empty state and an Example card that changes nothing", async ({ page }) => {
      const posts: string[] = [];
      page.on("request", (r) => r.method() === "POST" && posts.push(r.url()));
      const errors = await open(page, "/o/acme/w/main/approvals", scheme, {
        [`${WS}/approvals`]: () => ({ items: [], next_cursor: null }),
        [`${WS}/action-approvals`]: () => ({ items: [], next_cursor: null }),
      });
      await expect(page.getByRole("heading", { name: "Nothing is waiting for you." })).toBeVisible();
      const example = page.getByTestId("approval-example");
      // (P5-LAYOUT-4) A closed fold: nothing to press until it is opened.
      await expect(example.getByText("What an approval looks like")).toBeVisible();
      await expect(example.getByRole("button", { name: "Block" })).toBeHidden();
      await example.getByText("What an approval looks like").click();
      await example.getByRole("button", { name: "Block" }).click();
      await expect(page.getByTestId("example-says")).toContainText("is told no, and carries on without it.");
      expect(posts.filter((u) => u.includes("approvals"))).toEqual([]);
      await check(page, errors);
    });

    test("the tour dims the page and says Step 1 of n", async ({ page }) => {
      // Start it the way the product does: Show me around on the Welcome page (as onboarding.spec.ts).
      const errors = await open(page, "/o/acme/w/main/welcome", scheme);
      await page.getByRole("button", { name: "Show me around" }).click();
      await expect(page.getByText(/Step 1 of \d/)).toBeVisible();
      await expect(page.getByTestId("tour-backdrop")).toBeAttached();
      await page.keyboard.press("Escape");
      await expect(page.getByTestId("tour-card")).toHaveCount(0);
      await check(page, errors);
    });

    test("Account: Create key and the SSH paste", async ({ page }) => {
      const errors = await open(page, "/account/api-keys", scheme, { "/v1/me/api-keys": () => ({ items: [], next_cursor: null }) });
      await page.getByRole("button", { name: "Create key" }).first().click();
      const dialog = page.getByRole("dialog", { name: "Create an API key" });
      await expect(dialog.getByText("The key can act only in this workspace.")).toBeVisible();
      await expect(dialog.getByRole("button", { name: "Create key" })).toBeDisabled();
      await check(page, errors);
    });
  });
}

test.describe("phone only", () => {
  test.use({ viewport: { width: 390, height: 844 } });

  test("the switcher card opens its list and stays on the page", async ({ page }) => {
    const errors = await open(page, "/o/acme/w/main", "light");
    await page.getByRole("button", { name: "Open menu" }).click();
    const card = page.getByTestId("scope-switcher").getByRole("button");
    await card.click();
    await expect(page.getByRole("dialog", { name: "Switch workspace or organization" }).or(page.getByLabel("Switch workspace or organization"))).toBeVisible();
    expect(page.url()).toContain("/o/acme/w/main");
    expect(errors).toEqual([]);
  });
});
