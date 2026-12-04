import AxeBuilder from "@axe-core/playwright";
import { expect, test, type Page } from "@playwright/test";

import { id, mockApi, ws } from "./support/mock-api";
import { overflow } from "./support/open";

// P6-CARD-4 (D-551): an approval card shows a proposed text whole without becoming pages long: one long suggestion
// and a batch of four, at desktop and phone width, both themes, with Allow once and Block within reach. The API is
// mocked. `CARD4_SHOTS=<dir>` also writes screenshots.

const future = new Date(Date.now() + 14 * 60_000).toISOString();
const line = (i: number) => `    let value_${i} = compute_${i}(input, ${i});${i % 7 === 0 ? " // a comment long enough that this line has to scroll sideways inside its own box, however wide the page is, because a card is never wider than the page and this sentence goes on" : ""}`;
const text = (n: number) => Array.from({ length: n }, (_, i) => line(i + 1)).join("\n");
const block = (label: string, value: string, heading: string) => ({ label, value, block: { lines: value.split("\n").length, heading } });

const question = (n: number, title: string, fields: unknown[]) => ({
  id: id(900 + n), org_id: id(1), workspace_id: ws.id, status: "pending", created_at: new Date().toISOString(), deadline: future,
  host: "gitlab.com", method: "PUT", path: "/api/v4/suggestions/27/apply", app_id: "gitlab", conversation_id: id(300),
  agent: { id: id(11), handle: "daneel", name: "Daneel" }, summary: { source: "template", title, fields },
  sentence: { agent: { id: id(11), name: "Daneel" }, action: title, app: { app_id: "gitlab", name: "GitLab" } },
  asked_by: { kind: "package", app_id: "gitlab", tool_id: "apply_suggestion" }, can_always_allow: false,
});
const meta = [
  { label: "Merge request", value: "acme/widgets!45" },
  { label: "Title", value: '"Fix the guard"' },
  { label: "Committed to branch", value: '"fix/guard"' },
];
const ONE = question(1, "commit a suggestion to a merge request's branch", [
  ...meta,
  block("Proposed text (27)", text(120), "src/lib.rs, lines 12 to 14"),
  { label: "Open to apply (27)", value: "true" },
]);
const FOUR = question(2, "commit suggestions to a merge request's branch", [
  ...meta,
  ...[1, 2, 3, 4].flatMap((n) => [{ label: `File (${n})`, value: `"src/part_${n}.rs"` }, block(`Proposed text (${n})`, text(30), `src/part_${n}.rs, lines 1 to 30`)]),
]);

async function open(page: Page, scheme: "light" | "dark", width: number, item: unknown) {
  const errors: string[] = [];
  page.on("pageerror", (e) => errors.push(e.message));
  await page.setViewportSize({ width, height: width < 500 ? 844 : 900 });
  await mockApi(page);
  await page.route("**/v1/**", async (route) => {
    const req = route.request();
    if (req.method() === "GET" && new URL(req.url()).pathname === `/v1/workspaces/${ws.id}/approvals`)
      return route.fulfill({ status: 200, contentType: "application/json", body: JSON.stringify({ items: [item], next_cursor: null }) });
    return route.fallback();
  });
  await page.emulateMedia({ colorScheme: scheme });
  await page.goto("/o/acme/w/main/approvals");
  await expect(page.getByTestId("quoted-block").first()).toBeVisible({ timeout: 30_000 });
  await page.waitForLoadState("networkidle");
  expect(errors, "the page threw").toEqual([]);
}

async function shot(page: Page, name: string) {
  const dir = process.env.CARD4_SHOTS;
  if (dir) await page.screenshot({ path: `${dir}/${name}.png`, fullPage: true });
}

/** The height from the top of the card's first box to the bottom of Allow once: what a person scrolls to answer. */
async function reach(page: Page) {
  const top = await page.getByTestId("quoted-block").first().boundingBox();
  const allow = await page.getByRole("button", { name: "Allow once" }).boundingBox();
  return allow!.y + allow!.height - top!.y;
}

async function checked(page: Page) {
  expect(await overflow(page), "horizontal scroll").toBeFalsy();
  const axe = await new AxeBuilder({ page }).analyze();
  expect(axe.violations.map((v) => v.id)).toEqual([]);
}

for (const scheme of ["light", "dark"] as const) {
  for (const width of [1280, 390]) {
    const lines = width < 500 ? 8 : 12;
    test(`one long suggestion, ${scheme} at ${width}: a bounded box, Show all, the answers in reach`, async ({ page }) => {
      await open(page, scheme, width, ONE);
      const box = page.getByRole("region", { name: "Proposed text (27): src/lib.rs, lines 12 to 14" });
      expect(await box.textContent()).toBe(text(120));
      const closed = (await box.boundingBox())!.height;
      expect(closed).toBeLessThanOrEqual(lines * 20 + 20);
      // Long lines and the other lines scroll inside the box.
      expect(await box.evaluate((e) => e.scrollWidth > e.clientWidth && e.scrollHeight > e.clientHeight)).toBeTruthy();
      expect(await reach(page)).toBeLessThan(width < 500 ? 700 : 650);
      await checked(page);
      await shot(page, `one-closed-${scheme}-${width}`);
      await page.getByRole("button", { name: "Show all 120 lines" }).click();
      const open_ = (await box.boundingBox())!.height;
      expect(open_).toBeGreaterThan(closed);
      expect(open_).toBeLessThanOrEqual((width < 500 ? 844 : 900) * 0.6 + 2);
      // Every line is reachable inside the box, and the page did not grow by the text's length.
      await box.evaluate((e) => (e.scrollTop = e.scrollHeight));
      expect(await reach(page)).toBeLessThan(width < 500 ? 900 : 900);
      await checked(page);
      await shot(page, `one-open-${scheme}-${width}`);
    });

    test(`a batch of four, ${scheme} at ${width}: each closed to a few lines under its file`, async ({ page }) => {
      await open(page, scheme, width, FOUR);
      const boxes = page.getByTestId("quoted-block");
      await expect(boxes).toHaveCount(4);
      for (const n of [1, 2, 3, 4]) {
        const box = page.getByRole("region", { name: `Proposed text (${n}): src/part_${n}.rs, lines 1 to 30` });
        expect((await box.boundingBox())!.height).toBeLessThanOrEqual((width < 500 ? 3 : 4) * 20 + 20);
      }
      await expect(page.getByRole("button", { name: "Show all 30 lines" })).toHaveCount(4);
      // Four proposals of thirty lines each: the whole card stays within two phone screens.
      expect(await reach(page)).toBeLessThan(width < 500 ? 1100 : 900);
      await checked(page);
      await shot(page, `four-${scheme}-${width}`);
    });
  }
}
