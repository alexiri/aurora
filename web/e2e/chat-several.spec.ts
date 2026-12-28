import { expect, test } from "@playwright/test";

import { serious } from "./support/axe";
import { conv, DEFAULT, MINE, openChat, type Ev, type Fixture } from "./support/chat-mock";
import { overflow, resize } from "./support/open";

// P5-REFINE-11 after P5-REFINE-7 (D-409, C-1073..C-1075; UX review 5 chat-3, chat-4): several chats per person (New chat, the
// list), run threads folded under their automation, and the mark Stop leaves, as a browser draws them; what New chat,
// Rename and Show more do is tests/refine-11-chats.test.tsx. Axe (serious and critical) in both themes. The API is mocked.

const MORNING = { kind: "schedule", id: "11111111-1111-4111-8111-111111111111", name: "Morning summary", deleted: false };
const run = (n: number, daysAgo: number) =>
  conv(40 + n, "schedule", {
    title: "Morning summary",
    title_source: "automation",
    automation: MORNING,
    run_at: new Date(Date.now() - daysAgo * 86_400_000).toISOString(),
    last_activity_at: new Date(Date.now() - daysAgo * 86_400_000).toISOString(),
  });

const withFolder = (): Fixture => ({
  ...DEFAULT,
  active: [...DEFAULT.active.map((c) => ({ ...c })), conv(7, "direct", { direct_user_id: MINE.direct_user_id, title: "Lighthouse story", last_activity_at: new Date(Date.now() - 86_400_000).toISOString() })],
  folders: [{ kind: "schedule", id: MORNING.id, name: "Morning summary", deleted: false, thread_count: 3, last_activity_at: new Date().toISOString(), last_result: "answered" }],
  runs: [run(1, 1), run(2, 2), run(3, 3)],
});

// (FIX-395) An automation with 25 runs.
const withManyRuns = (): Fixture => {
  const fx = withFolder();
  return { ...fx, folders: [{ ...fx.folders![0], thread_count: 25 }], runs: Array.from({ length: 25 }, (_, i) => run(i + 1, i + 1)) };
};
/** A run's row is its date and time; the folder above it has the name. */
const RUN_ROW = /^\d{1,2} \w{3}( \d{4})? \d\d:\d\d/;

const stopped = (): Fixture => {
  const events: Ev[] = [
    { seq: 1, type: "turn.queued", ts: new Date(Date.now() - 60_000).toISOString(), payload: { turn_id: "t1", speaker_label: "Ada Lovelace", door: "dashboard", text: "Write me a really long story about a lighthouse keeper." } },
    { seq: 2, type: "text", ts: new Date(Date.now() - 50_000).toISOString(), payload: { turn_id: "t1", message_id: "m2", text: "Chapter 1. Mara climbed the 112 steps to the lamp room before dawn…", partial: true } },
    { seq: 3, type: "turn.finished", ts: new Date(Date.now() - 40_000).toISOString(), payload: { turn_id: "t1", status: "aborted" } },
    { seq: 4, type: "notice", ts: new Date(Date.now() - 40_000).toISOString(), payload: { code: "turn_stopped", text: "You stopped this answer.", turn_id: "t1" } },
  ];
  return { ...DEFAULT, events: { [MINE.id]: events } };
};

for (const scheme of ["light", "dark"] as const) {
  test.describe(`${scheme}, 1280 px`, () => {
    test.use({ viewport: { width: 1280, height: 900 } });

    test("a folder with 25 runs: one line per run, clean with Show more in view", async ({ page }) => {
      await openChat(page, scheme, withManyRuns(), `?c=${MINE.id}`);
      const list = page.getByRole("navigation", { name: "Conversations" });
      await list.getByRole("button", { name: /Morning summary · 25 runs/ }).click();
      await expect(list.getByRole("button", { name: RUN_ROW })).toHaveCount(10);
      const more = list.getByRole("button", { name: "Show 10 more runs of Morning summary" });
      // One line each, also in the narrow pane.
      for (const row of await list.getByRole("button", { name: RUN_ROW }).all()) expect((await row.boundingBox())!.height).toBeLessThanOrEqual(48);
      await more.scrollIntoViewIfNeeded();
      expect(await serious(page)).toEqual([]);
    });

    test("Stop leaves 'You stopped this answer' under the partial answer", async ({ page }) => {
      await openChat(page, scheme, stopped(), `?c=${MINE.id}`);
      await expect(page.getByText(/Chapter 1\. Mara climbed/)).toBeVisible();
      await expect(page.getByTestId("turn-stopped")).toHaveText("You stopped this answer");
      expect(await serious(page)).toEqual([]);
      await resize(page, 390, 844);
      expect(await overflow(page)).toBeLessThanOrEqual(0);
    });
  });

  test.describe(`${scheme}, 390 px`, () => {
    test.use({ viewport: { width: 390, height: 844 } });

    test("the phone's list has New chat, the folder and row menus without horizontal scroll", async ({ page }) => {
      await openChat(page, scheme, withFolder());
      await page.getByRole("button", { name: "Back to conversations" }).click();
      const list = page.getByRole("navigation", { name: "Conversations" });
      await expect(list.getByRole("button", { name: "New chat" })).toBeVisible();
      await list.getByRole("button", { name: /Morning summary · 3 runs/ }).click();
      await expect(list.getByRole("button", { name: RUN_ROW })).toHaveCount(3);
      expect(await overflow(page)).toBeLessThanOrEqual(0);
      expect(await serious(page)).toEqual([]);
    });

  });
}

test.describe("390 px, once", () => {
  test.use({ viewport: { width: 390, height: 844 } });

  test("Show more fits at 390 px and is a full touch target", async ({ page }) => {
    await openChat(page, "light", withManyRuns());
    await page.getByRole("button", { name: "Back to conversations" }).click();
    const list = page.getByRole("navigation", { name: "Conversations" });
    await list.getByRole("button", { name: /Morning summary · 25 runs/ }).click();
    const more = list.getByRole("button", { name: "Show 10 more runs of Morning summary" });
    await more.scrollIntoViewIfNeeded();
    expect((await more.boundingBox())!.height).toBeGreaterThanOrEqual(44);
    expect(await overflow(page)).toBeLessThanOrEqual(0);
  });
});

// (P5-REFINE-20 batch 7 item 4, schedules-7) The amber "Schedule deleted" chip is always visible in the list, whatever the
// width of the page and the length of the name, and a run's row shows its time.
const withDeletedFolder = (): Fixture => ({
  ...withFolder(),
  folders: [
    {
      kind: "schedule",
      id: MORNING.id,
      name: "Morning summary that is named with enough words to need two lines in the list",
      deleted: true,
      thread_count: 3,
      last_activity_at: new Date().toISOString(),
      last_result: "answered",
    },
  ],
});

for (const width of [1256, 1600]) {
  test.describe(`deleted automation, ${width} px`, () => {
    test.use({ viewport: { width, height: 900 } });

    test("the chip is inside the list and the run rows show their time", async ({ page }) => {
      await openChat(page, "light", withDeletedFolder(), `?c=${MINE.id}`);
      const list = page.getByRole("navigation", { name: "Conversations" });
      const chip = list.getByText("Schedule deleted", { exact: true });
      await expect(chip).toBeVisible();
      const [c, l] = [await chip.boundingBox(), await list.boundingBox()];
      expect(c!.x).toBeGreaterThanOrEqual(l!.x);
      expect(c!.x + c!.width).toBeLessThanOrEqual(l!.x + l!.width);
      // (batch 8) It also stops short of the folder row's chevron, which sits at the row's right edge.
      const folderRow = list.getByRole("button", { name: /^Morning summary that is named/ });
      const chevron = await folderRow.locator("svg").last().boundingBox();
      expect(c!.x + c!.width).toBeLessThanOrEqual(chevron!.x);
      await folderRow.click();
      // Each run row is its date and time ("19 Nov 09:00") on one line, never cut.
      const rows = list.getByRole("button", { name: RUN_ROW });
      await expect(rows).toHaveCount(3);
      for (let i = 0; i < 3; i++) {
        const r = rows.nth(i);
        await expect(r.getByText(/^\d{1,2} \w{3}( \d{4})? \d\d:\d\d$/)).toBeVisible();
        const title = r.locator("span.text-sm").first();
        expect(await title.evaluate((el) => el.scrollHeight <= el.clientHeight + 1)).toBe(true);
      }
    });
  });
}
