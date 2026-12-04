import AxeBuilder from "@axe-core/playwright";
import { expect, test, type Page } from "@playwright/test";

import { id, mockApi, ws } from "./support/mock-api";
import { overflow } from "./support/open";

// FIX-331 (D-555): "Allow all" on the Approvals page decides only the requests the page shows, the button counts them
// (one that arrives while the page is open included before it can be allowed), and a long commit message is on its
// card whole. Desktop and phone width, both themes. The API is mocked. `FIX331_SHOTS=<dir>` also writes screenshots.

const future = new Date(Date.now() + 14 * 60_000).toISOString();
const message = (n: number) => [`Commit ${n}: guard the run`, "", ...Array.from({ length: 12 }, (_, i) => `- reason ${i + 1} why change ${n} waits for the check before it takes the first item of the queue`)].join("\n");

const question = (n: number) => ({
  id: id(900 + n), org_id: id(1), workspace_id: ws.id, status: "pending", created_at: new Date(Date.now() + n * 1000).toISOString(), deadline: future,
  host: "gitlab.com", method: "POST", path: "/api/v4/projects/42/repository/commits", app_id: "gitlab", conversation_id: id(300),
  agent: { id: id(11), handle: "daneel", name: "Daneel" },
  batch: { id: "b1", label: "Commit the notes", total: 3 },
  summary: { source: "template", title: "commit changes", fields: [{ label: "Branch", value: `notes-${n}` }, { label: "Message", value: message(n), block: { lines: 14 } }] },
  sentence: { agent: { id: id(11), name: "Daneel" }, action: `commit changes ${n}`, app: { app_id: "gitlab", name: "GitLab" } },
  asked_by: { kind: "package", app_id: "gitlab", tool_id: "create_commit" }, can_always_allow: false,
});

async function open(page: Page, scheme: "light" | "dark", width: number, opts: { cut?: boolean } = {}) {
  const errors: string[] = [];
  const bodies: unknown[] = [];
  let arrive: () => void = () => {};
  const arrival = new Promise<void>((resolve) => (arrive = resolve));
  let streamed = false;
  await page.setViewportSize({ width, height: width < 500 ? 844 : 900 });
  await mockApi(page);
  page.on("pageerror", (e) => errors.push(e.message));
  await page.route("**/v1/**", async (route) => {
    const req = route.request();
    const url = new URL(req.url());
    if (req.method() === "GET" && url.pathname === `/v1/workspaces/${ws.id}/approvals` && url.searchParams.get("status") === "pending") {
      // A list cut short: the server keeps offering a next page, and the first holds two members.
      const first = !url.searchParams.get("cursor");
      return route.fulfill({
        status: 200, contentType: "application/json",
        body: JSON.stringify({ items: first ? [question(1), question(2)] : [], next_cursor: opts.cut ? "more" : null }),
      });
    }
    if (req.method() === "GET" && url.pathname === "/v1/approvals/stream") {
      if (streamed) return route.abort();
      await arrival;
      streamed = true;
      return route.fulfill({
        status: 200, contentType: "text/event-stream",
        body: `retry: 600000\n\nevent: approval\ndata: ${JSON.stringify({ event: "created", approval: question(3) })}\n\n`,
      });
    }
    if (req.method() === "POST" && url.pathname === "/v1/approvals/batches/b1/decision") {
      bodies.push(req.postDataJSON());
      return route.fulfill({ status: 200, contentType: "application/json", body: JSON.stringify({ decided: 1, not_decided: [id(901)] }) });
    }
    return route.fallback();
  });
  await page.emulateMedia({ colorScheme: scheme });
  await page.goto("/o/acme/w/main/approvals");
  await expect(page.getByRole("button", { name: "Allow all 2 once" })).toBeVisible({ timeout: 30_000 });
  return { errors, bodies, arrive: () => arrive() };
}

async function checked(page: Page) {
  expect(await overflow(page), "horizontal scroll").toBeFalsy();
  const axe = await new AxeBuilder({ page }).analyze();
  expect(axe.violations.map((v) => v.id)).toEqual([]);
}

async function shot(page: Page, name: string) {
  const dir = process.env.FIX331_SHOTS;
  if (dir) await page.screenshot({ path: `${dir}/${name}.png`, fullPage: true });
}

for (const scheme of ["light", "dark"] as const) {
  for (const width of [1280, 390]) {
    test(`a late member, ${scheme} at ${width}: listed and counted, and only the listed ones are allowed`, async ({ page }) => {
      const x = await open(page, scheme, width);
      // Closed, each commit message is all there inside its own box.
      const box = page.getByRole("group", { name: "Message" }).first();
      expect(await box.textContent()).toBe(message(1));
      await expect(page.getByRole("button", { name: "Show all 14 lines" })).toHaveCount(2);
      await checked(page);
      await shot(page, `two-${scheme}-${width}`);
      x.arrive();
      const all = page.getByRole("button", { name: "Allow all 3 once" });
      await expect(all).toBeVisible();
      await expect(page.getByRole("group", { name: "Message" })).toHaveCount(3);
      await checked(page);
      await shot(page, `three-${scheme}-${width}`);
      await all.click();
      await expect.poll(() => x.bodies).toEqual([{ agent_id: id(11), decision: "approve", ids: [id(901), id(902), id(903)] }]);
      await expect(page.getByText("1 request was no longer waiting for you, so nothing changed for it.")).toBeVisible();
      await checked(page);
      expect(x.errors, "the page threw").toEqual([]);
    });

    test(`a list cut short, ${scheme} at ${width}: says so, and counts only what it shows`, async ({ page }) => {
      const x = await open(page, scheme, width, { cut: true });
      await expect(page.getByText(/More pending approvals exist than are shown here/)).toBeVisible();
      await checked(page);
      await shot(page, `cut-${scheme}-${width}`);
      await page.getByRole("button", { name: "Allow all 2 once" }).click();
      await expect.poll(() => x.bodies).toEqual([{ agent_id: id(11), decision: "approve", ids: [id(901), id(902)] }]);
      expect(x.errors, "the page threw").toEqual([]);
    });
  }
}
