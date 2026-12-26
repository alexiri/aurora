import { expect, test, type Page } from "@playwright/test";

import { MINE, openChat } from "./support/chat-mock";
import { user } from "./support/mock-api";

// (C-1289) Typing in the chat asks for a sleeping agent's computer, once; loading the page never does.

const ASLEEP = {
  agent_id: "00000000-0000-4000-8000-000000000011", state: "stopped", boot_id: null, runner_id: null, image: null,
  started_at: null, keep_awake_reasons: [], failure_code: null, failure_message: null, start_attempt: null,
  retryable: false, start_log: [], processes: [], ports: [], restart_to_update: false,
  computer: { word: "off", ready: false, working: false, asleep: true, phase: null, sleeps_in_secs: null, started_at: null, waiting_for_runner: false },
};

/** Opens the own direct chat of a sleeping agent and returns the `warm` calls the page makes from now on. */
async function openAsleep(page: Page): Promise<string[]> {
  const warmed: string[] = [];
  page.on("request", (r) => {
    if (r.method() === "POST" && /\/sandbox\/warm$/.test(new URL(r.url()).pathname)) warmed.push(r.url());
  });
  await openChat(page, "light", undefined, `?c=${MINE.id}`);
  // Registered after the shared mock, so it answers the status polls from here on.
  await page.route(/\/v1\/agents\/[^/]+\/sandbox$/, (route) => route.fulfill({ status: 200, contentType: "application/json", body: JSON.stringify(ASLEEP) }));
  return warmed;
}

test("typing to a sleeping agent sends exactly one warm call and then reads its status again", async ({ page }) => {
  const warmed = await openAsleep(page);
  const box = page.locator("#chat-input");
  await box.focus();
  expect(warmed).toEqual([]);
  const answered = page.waitForResponse((r) => /\/sandbox\/warm$/.test(r.url()));
  await box.pressSequentially("Summarise the open issues");
  expect((await answered).status()).toBe(204);
  await page.waitForResponse((r) => /\/sandbox$/.test(new URL(r.url()).pathname));
  expect(warmed).toHaveLength(1);
});

test("loading the chat with a saved draft sends no warm call", async ({ page }) => {
  await page.addInitScript(
    ([key]) => window.localStorage.setItem(key!, JSON.stringify({ text: "Half a thought", reply: null, attachments: [] })),
    [`aurora:chat-draft:${user.id}:${MINE.id}`],
  );
  const warmed = await openAsleep(page);
  const box = page.locator("#chat-input");
  await expect(box).toHaveValue("Half a thought");
  await box.focus();
  // Two status polls later the page has done all it does on its own.
  await page.waitForResponse((r) => /\/sandbox$/.test(new URL(r.url()).pathname), { timeout: 15_000 });
  await page.waitForResponse((r) => /\/sandbox$/.test(new URL(r.url()).pathname), { timeout: 15_000 });
  expect(warmed).toEqual([]);
});
