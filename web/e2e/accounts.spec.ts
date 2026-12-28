import { expect, test, type Page } from "@playwright/test";
import { agent, id, mockApi, now, ws } from "./support/mock-api";
import { overflow, resize } from "./support/open";
import { serious } from "./support/axe";

// P5-UX-4: the layout of the account rows and cards (the workspace's Accounts tab, the agent's Access tab) and axe on a
// failed account. What the lists say and save is in tests/accounts.test.tsx; theme, axe and scrolling of both tabs are
// in stage4-routes.

const C_AWS = id(50);
const second = { id: id(12), name: "Giskard", handle: "giskard" };
const who = (a: { id: string; name: string; handle: string }) => ({ agent: { id: a.id, name: a.name, handle: a.handle }, workspace: { id: ws.id, name: ws.name } });
const can = { give_access: true, change_access: true, manage: true };

/** A workspace whose one AWS account (the walkthrough's) is read only with its writes set to ask, kept in the mock. */
async function mockAws(page: Page, agents: "one" | "two", health: Record<string, unknown> = { state: "not_used", last_used_at: now }) {
  const state = { daneel: "custom" as "custom" | "read" | "ask", puts: [] as unknown[] };
  await mockApi(page);
  await page.route("**/v1/**", async (route) => {
    const p = new URL(route.request().url()).pathname;
    const m = route.request().method();
    const json = (b: unknown, status = 200) => route.fulfill({ status, contentType: "application/json", body: JSON.stringify(b) });
    if (p === `/v1/workspaces/${ws.id}/agents`) return json({ items: agents === "one" ? [agent] : [agent, { ...agent, id: second.id, handle: second.handle, name: second.name, is_default: false }], next_cursor: null });
    if (p === `/v1/workspaces/${ws.id}/accounts`) {
      // The walkthrough: writes set to ask on a read-only account. A saved choice that is not a level reads as custom.
      const daneel =
        state.daneel === "custom"
          ? { ...who(agent), level: "custom", custom: { differs: 3, base: "read" } }
          : { ...who(agent), level: state.daneel };
      return json({
        items: [
          {
            ref: { type: "connection", id: C_AWS }, kind: "app", name: "platform-prod", scope: "workspace", levels: ["read", "ask", "act"],
            app: { app_id: "aws-keys", name: "AWS", custom_only: false }, health,
            agents: agents === "one" ? [daneel] : [daneel, { ...who(second), level: "act" }], can,
          },
        ],
        next_cursor: null,
      });
    }
    if (p === `/v1/agents/${agent.id}/grants/connections/${C_AWS}` && m === "PUT") {
      const body = route.request().postDataJSON() as { level?: string };
      state.puts.push(body);
      state.daneel = body.level as "read" | "ask";
      return json({});
    }
    if (p === `/v1/agents/${agent.id}/grants`) return json({ secrets: [], connections: [], converted_by_app: [] });
    if (p === "/v1/llm/providers")
      return json({
        providers: [{ id: "litellm", display_name: "LiteLLM", dialects: [], auth_modes: ["api_key"] }],
        endpoints: [{ id: "aigw", provider: "litellm", display_name: "AI gateway", base_url: "https://ai.example.test", dialects: [], permitted: true, key_scopes: ["workspace"] }],
      });
    return route.fallback();
  });
  return state;
}

async function check(page: Page) {
  expect(await overflow(page), "horizontal page scroll").toBeLessThanOrEqual(0);
  expect(await serious(page)).toEqual([]);
}

async function open(page: Page, path: string, scheme: "light" | "dark") {
  const errors: string[] = [];
  page.on("pageerror", (e) => errors.push(e.message));
  await page.emulateMedia({ colorScheme: scheme });
  await page.goto(path);
  await page.waitForLoadState("networkidle");
  await expect.poll(() => page.locator("html").getAttribute("data-theme"), { timeout: 20_000 }).toBe(scheme);
  expect(errors, `${path} threw`).toEqual([]);
}

// (FIX-286) A status line's fix sits right after its sentence, not at the far end of a wide card; where there is no
// room it goes under the sentence. The dot stays on the sentence's first line.
for (const scheme of ["light", "dark"] as const) {
  test(`agent-access: a failed account's Reconnect sits right after its status sentence (${scheme})`, async ({ page }) => {
    await page.setViewportSize({ width: 1280, height: 900 });
    await mockAws(page, "one", { state: "failing", last_error: "rejected", last_error_at: now, last_used_at: now });
    await open(page, "/o/acme/w/main/agents/daneel?tab=access", scheme);
    const button = page.getByRole("button", { name: "Reconnect", exact: true }).first();
    await expect(button).toBeVisible();
    const line = button.locator("xpath=ancestor::p[1]");
    for (const width of [1280, 390]) {
      await resize(page, width, 900);
      const at = await line.evaluate((p) => {
        const dot = p.querySelector("span[aria-hidden='true']")!;
        const walker = document.createTreeWalker(p, NodeFilter.SHOW_TEXT, { acceptNode: (n) => (n.textContent!.startsWith("Failed") ? NodeFilter.FILTER_ACCEPT : NodeFilter.FILTER_SKIP) });
        const range = document.createRange();
        range.selectNodeContents(walker.nextNode()!);
        const rows = [...range.getClientRects()];
        const box = (r: DOMRect) => ({ left: r.left, right: r.right, top: r.top, bottom: r.bottom });
        return { dot: box(dot.getBoundingClientRect()), first: box(rows[0]!), text: box(range.getBoundingClientRect()), button: box(p.querySelector("button")!.getBoundingClientRect()) };
      });
      expect(at.dot.top, "the dot is on the sentence's first line").toBeGreaterThanOrEqual(at.first.top);
      expect(at.dot.bottom, "the dot is on the sentence's first line").toBeLessThanOrEqual(at.first.bottom);
      const beside = at.button.top < at.text.bottom;
      if (width === 1280) expect(beside, "on a wide row the button is beside the sentence").toBe(true);
      if (beside) {
        expect(at.button.left - at.text.right, "the button follows the sentence").toBeGreaterThanOrEqual(0);
        expect(at.button.left - at.text.right, "the button follows the sentence").toBeLessThanOrEqual(16);
      } else {
        expect(at.button.top).toBeGreaterThanOrEqual(at.text.bottom - 1);
      }
      await check(page);
    }
  });
}

// (P5-REFINE-20, access-2) The level and the … menu share one line, at every width.
test("agent-access: the level and the … menu of a row share one line", async ({ page }) => {
  await mockApi(page);
  await open(page, "/o/acme/w/main/agents/daneel?tab=access", "light");
  const row = page.getByRole("list", { name: "Accounts Daneel can use" }).getByRole("listitem", { name: "acme-bot" });
  for (const width of [1280, 390]) {
    await resize(page, width, 900);
    const level = await row.getByRole("combobox", { name: /Daneel's access to/ }).boundingBox();
    const more = await row.getByRole("button", { name: /^More for/ }).boundingBox();
    expect(level && more && Math.abs(level.y + level.height / 2 - (more.y + more.height / 2)) < 8, `@${width}`).toBe(true);
  }
});

// P5-LAYOUT-2 (D-440): the Accounts tab is a CardGrid of cards like Apps: four to a row at 1920 px, one at 390 px; the
// menu sits top-right of every card; Technical details (Expert) opens on one card and the neighbours keep their content.
for (const width of [1920, 1280, 768, 390]) {
  test.describe(`accounts as cards, ${width} px`, () => {
    test.use({ viewport: { width, height: width === 1920 ? 1080 : 844 } });

    test("cards per row, the menu top-right, Technical details grows one card only", async ({ page }) => {
      await mockApi(page);
      // Expert: the per-person "Show more controls" switch is on, so Technical details is shown.
      await page.route("**/v1/me/onboarding", (route) =>
        route.fulfill({
          status: 200,
          contentType: "application/json",
          body: JSON.stringify({ welcome_seen: true, guide_dismissed: [], tour_completed_at: null, notices_seen: ["renames-2026-11"], more_controls: true }),
        }),
      );
      await open(page, "/o/acme/w/main/apps?tab=accounts", "light");
      const list = page.getByRole("list", { name: "Accounts" });
      const cards = list.locator(":scope > li");
      await expect(cards.first()).toBeVisible();
      const boxes = await cards.evaluateAll((els) => els.filter((el) => el.parentElement === els[0]!.parentElement).map((el) => {
        const r = el.getBoundingClientRect();
        return { top: Math.round(r.top), right: Math.round(r.right), width: Math.round(r.width) };
      }));
      const perRow = boxes.filter((b) => b.top === boxes[0]!.top).length;
      expect(perRow).toBe(Math.min(boxes.length, { 1920: 4, 1280: 3, 768: 1, 390: 1 }[width]!));
      // The menu is in the head, to the right of the card's content.
      const first = cards.first();
      const menu = (await first.getByRole("button", { name: /^More for/ }).boundingBox())!;
      const card = (await first.boundingBox())!;
      expect(menu.x + menu.width).toBeGreaterThan(card.x + card.width - 40);
      expect(menu.y).toBeLessThan(card.y + 40);
      // Technical details opens on one card; every card keeps its name.
      const names = await cards.evaluateAll((els) => els.map((el) => el.getAttribute("aria-label")));
      await first.getByText("Technical details", { exact: true }).click();
      for (const name of names) await expect(list.getByRole("listitem", { name: name! })).toBeVisible();
      expect(await overflow(page), "horizontal page scroll").toBeLessThanOrEqual(0);
    });
  });
}
