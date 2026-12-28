import { expect, test } from "@playwright/test";

import { DEFAULT, MINE, openChat, queued } from "./support/chat-mock";
import { overflow, resize } from "./support/open";

// FIX-225 (D-469): the queued message above the composer, as laid out in a browser. What its buttons do is
// tests/queued-row.test.tsx and tests/chat-v2.test.tsx.

test("the queued row wraps its buttons under the text at 390 px and never scrolls the page sideways", async ({ page }) => {
  await page.setViewportSize({ width: 390, height: 844 });
  const refusal = { status: 409, code: "followup_not_waiting", message: "not waiting" };
  const fixture = { ...DEFAULT, followups: [queued()], followupErrors: { steer: refusal } as { steer?: typeof refusal } };
  await openChat(page, "light", fixture, `?c=${MINE.id}`);
  const r = page.locator("div.border-dashed", { hasText: "Queued" });
  const text = await r.getByText("also check the Sentry alerts").boundingBox();
  const steer = await r.getByRole("button", { name: "Steer" }).boundingBox();
  expect(steer!.y).toBeGreaterThanOrEqual(text!.y + text!.height - 1);
  const box = await r.boundingBox();
  expect(box!.x + box!.width).toBeLessThanOrEqual(390);
  expect(await overflow(page)).toBeLessThanOrEqual(0);
  // The sentences a Steer can put on the row: a refusal, then (the next click is taken) what it waits for.
  await r.getByRole("button", { name: "Steer" }).click();
  await expect(r.getByRole("alert")).toContainText("already handed to the agent");
  expect(await overflow(page)).toBeLessThanOrEqual(0);
  delete fixture.followupErrors.steer;
  await r.getByRole("button", { name: "Steer" }).click();
  await expect(r.getByText("Steering in at the next step…")).toBeVisible();
  expect(await overflow(page)).toBeLessThanOrEqual(0);
  await r.getByRole("button", { name: "Edit" }).click();
  await expect(r.getByLabel("Edit queued message")).toBeVisible();
  expect(await overflow(page)).toBeLessThanOrEqual(0);
  await resize(page, 1280, 900);
  expect(await overflow(page)).toBeLessThanOrEqual(0);
});

const row = (page: import("@playwright/test").Page) => page.locator("div.border-dashed", { hasText: "Queued" });
const open = (page: import("@playwright/test").Page) => openChat(page, "light", { ...DEFAULT, followups: [queued()] }, `?c=${MINE.id}`);

test("Edit opens a text box; Save sends the new text and the row shows it", async ({ page }) => {
  await open(page);
  const r = row(page);
  await r.getByRole("button", { name: "Edit" }).click();
  const box = r.getByLabel("Edit queued message");
  await box.fill("also check Sentry and Linear");
  const saved = page.waitForRequest((q) => q.method() === "PATCH" && /\/v1\/followups\/[^/]+$/.test(q.url()));
  await r.getByRole("button", { name: "Save" }).click();
  expect(((await saved).postDataJSON() as { text: string }).text).toBe("also check Sentry and Linear");
  await expect(r.getByLabel("Edit queued message")).toHaveCount(0);
  await expect(r.getByText("also check Sentry and Linear")).toBeVisible();
});

test("Cancel removes the row", async ({ page }) => {
  await open(page);
  const cancelled = page.waitForRequest((q) => q.method() === "POST" && /\/v1\/followups\/[^/]+\/cancel$/.test(q.url()));
  await row(page).getByRole("button", { name: "Cancel" }).click();
  await cancelled;
  await expect(page.getByText("also check the Sentry alerts")).toHaveCount(0);
});
