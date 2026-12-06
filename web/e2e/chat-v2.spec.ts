import { expect, test, type Page } from "@playwright/test";
import { mkdirSync } from "node:fs";

import {
  ANN_DIRECT, DEFAULT, ERRORED, MINE, NIGHTLY, NO_MODEL, OLD, RUNNING, SENTRY, TEAM, openChat,
  type Ev, type Fixture,
} from "./support/chat-mock";
import { overflow } from "./support/open";
import { serious } from "./support/axe";

// P2-UI-5 (docs/14 §Visual design › Agent chat, D-102): the messaging layout. Every state is opened in both
// themes at 1280 px and 390 px, screenshotted (outside the repo) and checked with axe (no rule disabled, nothing
// excluded). The layout assertions: the page does not scroll and the composer does not move at 1280 px; at 390 px
// there is no horizontal scroll, the list and the thread are two views, and Back (button and browser) returns to the list.

const SHOTS = "/tmp/aurora-screens/p2-ui-5";
mkdirSync(SHOTS, { recursive: true });

const working = { ...MINE, active_turn: { id: "t1" } };
const fixtures: Record<string, Fixture> = {
  running: { ...DEFAULT, direct: working as never, active: [working as never, NIGHTLY, SENTRY, TEAM, ANN_DIRECT], events: { [MINE.id]: RUNNING } },
  empty: { ...DEFAULT, events: {} },
  error: { ...DEFAULT, events: { [MINE.id]: ERRORED } },
  noModel: { ...DEFAULT, events: { [MINE.id]: NO_MODEL } },
  owner: {
    ...DEFAULT,
    events: {
      [ANN_DIRECT.id]: [
        { seq: 1, type: "turn.queued", ts: new Date(Date.now() - 3 * 3_600_000).toISOString(), payload: { turn_id: "t1", speaker_label: "Grace Hopper", door: "dashboard", text: "Which Sentry issues are new since Monday?" } },
        { seq: 2, type: "text", ts: new Date(Date.now() - 3 * 3_600_000 + 60_000).toISOString(), payload: { turn_id: "t1", message_id: "m2", text: "Two: a timeout in `checkout` and a null deref in the importer." } },
      ] satisfies Ev[],
    },
  },
  archived: { ...DEFAULT, events: { [OLD.id]: [{ seq: 1, type: "turn.queued", ts: OLD.last_activity_at, payload: { turn_id: "t1", speaker_label: "Ada Lovelace", door: "dashboard", text: "Review the Notion handbook." } },
    { seq: 2, type: "text", ts: OLD.last_activity_at, payload: { turn_id: "t1", message_id: "m2", text: "The handbook is up to date." } },
    { seq: 3, type: "turn.finished", ts: OLD.last_activity_at, payload: { turn_id: "t1", status: "done" } }] } },
};

type Step = (page: Page, narrow: boolean) => Promise<void>;
const states: { name: string; fx: Fixture; query: (narrow: boolean) => string; prepare?: Step; phoneOnly?: boolean }[] = [
  {
    name: "running-held-approval",
    fx: fixtures.running,
    query: () => `?c=${MINE.id}`,
    prepare: async (page) => {
      await page.evaluate(() =>
        (window as unknown as { __es: { emit: (t: string, e: unknown) => void } }).__es.emit("activity", {
          seq: null, type: "activity", ts: new Date().toISOString(), payload: { turn_id: "t1", line: "Waiting for approval" },
        }),
      );
      await expect(page.getByRole("status").filter({ hasText: "Waiting for approval" })).toBeVisible();
      // (P5-UX-16) The held request is the question card: the sentence and its three answers.
      await expect(page.getByText("merge a pull request").first()).toBeVisible();
      await expect(page.getByRole("button", { name: "Allow once" }).first()).toBeVisible();
    },
  },
  {
    name: "archived-actions-menu",
    fx: fixtures.archived,
    query: () => "",
    prepare: async (page, phone) => {
      // (chat-11) A phone opens the conversation itself; the list with Active/Archived is one tap back.
      if (phone) await page.getByRole("button", { name: "Back to conversations" }).click();
      await page.getByRole("tab", { name: "Archived" }).click();
      await page.getByRole("button", { name: /^Notion handbook review/ }).click();
      await page.getByRole("button", { name: "Conversation actions" }).click();
      await expect(page.getByRole("menuitem", { name: "Unarchive" })).toBeVisible();
    },
  },
  { name: "empty-conversation", fx: fixtures.empty, query: () => `?c=${MINE.id}`, prepare: async (page) => { await expect(page.getByText("Say hello to Daneel")).toBeVisible(); } },
  { name: "owner-read-only", fx: fixtures.owner, query: () => `?c=${ANN_DIRECT.id}`, prepare: async (page) => { await expect(page.getByText(/Read-only view/)).toBeVisible(); } },
  {
    name: "error-block",
    fx: fixtures.error,
    query: () => `?c=${MINE.id}`,
    prepare: async (page) => {
      // FIX-021: the link opens the LLM keys tab, owners also get "Agent access", the reason counts show under the copy.
      await expect(page.getByRole("link", { name: "Open AI keys" })).toHaveAttribute("href", /\/apps\?tab=accounts&kind=ai-key$/);
      await expect(page.getByRole("link", { name: "Agent access" })).toHaveAttribute("href", /\/agents\/[^/?]+\?tab=access$/);
      // (chat-7) The technical line is under Details.
      await expect(page.getByText("1 granted key not usable (origin_unverified)")).toBeHidden();
      await page.getByRole("button", { name: "Details" }).click();
      await expect(page.getByText("1 granted key not usable (origin_unverified)")).toBeVisible();
    },
  },
  {
    name: "error-block-no-default-model",
    fx: fixtures.noModel,
    query: () => `?c=${MINE.id}`,
    prepare: async (page) => {
      await expect(page.getByText("This agent has an AI key, but Aurora could not pick a model for it.")).toBeVisible();
      // (FIX-170) The failing agent's own Default model field, not a path relative to the chat; the guide link is gone.
      await expect(page.getByRole("link", { name: "Choose a model" })).toHaveAttribute("href", /\/o\/[^/]+\/w\/[^/]+\/agents\/[^/?]+\?tab=instructions#a-model$/);
      await expect(page.getByRole("link", { name: "Fix it in the guide" })).toHaveCount(0);
      // The named `error` event must not flip the pill to "Reconnecting…" (the chat mock stream stays open).
      await expect(page.getByText("Reconnecting")).toHaveCount(0);
    },
  },
  {
    // (chat-11) The phone opens the person's conversation; the list is one tap back.
    name: "phone-list",
    fx: DEFAULT,
    query: () => "",
    phoneOnly: true,
    prepare: async (page) => {
      await page.getByRole("button", { name: "Back to conversations" }).click();
      await expect(page.getByRole("tab", { name: "Active" })).toBeVisible();
    },
  },
  {
    name: "phone-thread",
    fx: DEFAULT,
    query: () => "",
    phoneOnly: true,
    prepare: async (page) => {
      await expect(page.getByRole("button", { name: "Back to conversations" })).toBeVisible();
      await expect(page.getByPlaceholder(/^(Message Daneel…|Add a follow-up…)$/)).toBeVisible();
    },
  },
];

for (const scheme of ["light", "dark"] as const) {
  for (const width of [1280, 390]) {
    test.describe(`states, ${scheme} theme, ${width} px`, () => {
      test.use({ viewport: { width, height: width === 1280 ? 900 : 844 } });
      for (const s of states) {
        if (s.phoneOnly && width !== 390) continue;
        test(s.name, async ({ page }) => {
          await openChat(page, scheme, s.fx, s.query(width === 390));
          await s.prepare?.(page, width === 390);
          expect(await overflow(page), "horizontal page scroll").toBeLessThanOrEqual(0);
          await page.screenshot({ path: `${SHOTS}/${s.name}-${scheme}-${width}.png` });
          expect(await serious(page)).toEqual([]);
        });
      }
    });
  }
}

// Bubble widths (owner, 2026-11-09; docs/14 › Agent chat): both parties at most 80 % of the thread column, and a
// short message stays on one line. Regression: person rows shrank to fit, so 78 % of the text's own width wrapped
// "hi" into "h / i".
const LONG = "The GitHub pull request, the Linear issue and the Sentry alert all point at the same importer timeout, so I would fix the retry budget first and then re-run the nightly job to confirm.";
const widths: Fixture = {
  ...DEFAULT,
  events: {
    [MINE.id]: [
      { seq: 1, type: "turn.queued", ts: new Date(Date.now() - 600_000).toISOString(), payload: { turn_id: "t1", speaker_label: "Ada Lovelace", door: "dashboard", text: "hello there", attachments: [] } },
      { seq: 2, type: "text", ts: new Date(Date.now() - 590_000).toISOString(), payload: { turn_id: "t1", message_id: "m2", text: "ok" } },
      { seq: 3, type: "turn.finished", ts: new Date(Date.now() - 590_000).toISOString(), payload: { turn_id: "t1", status: "done" } },
      { seq: 4, type: "turn.queued", ts: new Date(Date.now() - 300_000).toISOString(), payload: { turn_id: "t2", speaker_label: "Ada Lovelace", door: "dashboard", text: "hi", attachments: [] } },
      { seq: 5, type: "turn.queued", ts: new Date(Date.now() - 299_000).toISOString(), payload: { turn_id: "t3", speaker_label: "Ada Lovelace", door: "dashboard", text: LONG, attachments: [] } },
      { seq: 6, type: "text", ts: new Date(Date.now() - 290_000).toISOString(), payload: { turn_id: "t3", message_id: "m6", text: LONG } },
      { seq: 7, type: "turn.finished", ts: new Date(Date.now() - 290_000).toISOString(), payload: { turn_id: "t3", status: "done" } },
    ] satisfies Ev[],
  },
};

for (const width of [1280, 390]) {
  test.describe(`bubble widths, ${width} px`, () => {
    test.use({ viewport: { width, height: width === 1280 ? 900 : 844 } });
    test("short messages stay on one line; long ones use at most 80 % of the thread column", async ({ page }) => {
      await openChat(page, "light", widths, `?c=${MINE.id}`);
      const log = page.getByRole("log");
      const col = (await log.boundingBox())!.width;
      const bubble = (text: string, nth = 0) =>
        log.getByText(text, { exact: true }).nth(nth).locator("xpath=ancestor::div[contains(@class,'rounded-card')][1]");
      for (const short of ["hello there", "hi", "ok"]) {
        const text = log.getByText(short, { exact: true });
        const lineHeight = await text.evaluate((el) => parseFloat(getComputedStyle(el).lineHeight));
        expect((await text.boundingBox())!.height, `"${short}" wraps`).toBeLessThan(lineHeight * 1.5);
      }
      for (const nth of [0, 1]) {
        const w = (await bubble(LONG, nth).boundingBox())!.width;
        expect(w, `long bubble ${nth} wider than 80 %`).toBeLessThanOrEqual(col * 0.8 + 1);
        // The agent bubble is 80 % of its column (the thread minus the avatar), so it is a bit narrower.
        expect(w, `long bubble ${nth} does not use the room`).toBeGreaterThan(col * 0.6);
      }
      expect(await overflow(page), "horizontal page scroll").toBeLessThanOrEqual(0);
      await page.screenshot({ path: `${SHOTS}/bubble-widths-${width}.png` });
    });
  });
}

// (800 px tall: the Chat tab's compact agent header, tabs and page padding leave the panel at least 560 px.)
test.describe("layout, 1280 px", () => {
  test.use({ viewport: { width: 1280, height: 800 } });

  test("two panes; the page does not scroll and the composer does not move while the transcript grows", async ({ page }) => {
    await openChat(page, "light", DEFAULT);
    await expect(page.getByRole("navigation", { name: "Conversations" })).toBeVisible();
    await expect(page.getByRole("log")).toBeVisible();
    const composer = page.getByLabel("Message", { exact: true });
    const before = await composer.boundingBox();
    expect(before).not.toBeNull();
    const fits = () => page.evaluate(() => document.scrollingElement!.scrollHeight <= window.innerHeight);
    const excess = () => page.evaluate(() => document.scrollingElement!.scrollHeight - window.innerHeight);
    expect(await excess(), "the page scrolls before (px beyond the viewport)").toBeLessThanOrEqual(0);

    await page.evaluate(() => {
      const es = (window as unknown as { __es: { emit: (t: string, e: unknown) => void } }).__es;
      for (let i = 0; i < 30; i++) {
        es.emit("text", {
          seq: 100 + i, type: "text", ts: new Date().toISOString(),
          payload: { turn_id: "t9", message_id: `inj${i}`, text: `Injected message ${i}: the GitHub pull request and the Linear issue are both up to date, nothing to do.` },
        });
      }
    });
    await expect(page.getByText("Injected message 29", { exact: false })).toBeVisible();
    const log = await page.getByRole("log").evaluate((el) => ({ scroll: el.scrollHeight, client: el.clientHeight }));
    expect(log.scroll, "the transcript is longer than the panel").toBeGreaterThan(log.client);
    expect(await fits(), "page scrolls after").toBe(true);
    const after = await composer.boundingBox();
    expect(after).toEqual(before);
  });

  for (const scheme of ["light", "dark"] as const) {
    test(`P2-UI-5b: compact Chat header at 1280x800, long transcript, ${scheme} (screenshots)`, async ({ page }) => {
      const dir = "/tmp/aurora-screens/p2-ui-5b";
      mkdirSync(dir, { recursive: true });
      await openChat(page, scheme, DEFAULT);
      await page.evaluate(() => {
        const es = (window as unknown as { __es: { emit: (t: string, e: unknown) => void } }).__es;
        for (let i = 0; i < 30; i++) {
          es.emit("text", {
            seq: 100 + i, type: "text", ts: new Date().toISOString(),
            payload: { turn_id: "t9", message_id: `inj${i}`, text: `Injected message ${i}: the GitHub pull request and the Linear issue are both up to date, nothing to do.` },
          });
        }
      });
      await expect(page.getByText("Injected message 29", { exact: false })).toBeVisible();
      expect(await page.evaluate(() => document.scrollingElement!.scrollHeight - window.innerHeight), "page scrolls").toBeLessThanOrEqual(0);
      await page.screenshot({ path: `${dir}/chat-${scheme}-1280x800.png` });
      expect(await serious(page)).toEqual([]);
      // (D-200, D-408) Every section has the same one-line header; Pause and Delete are on Settings › Manage.
      await page.getByRole("tab", { name: "Settings" }).click();
      await expect(page.getByRole("heading", { name: "Instructions", level: 2 })).toBeVisible();
      await expect(page.getByRole("tab", { name: "Settings", selected: true })).toBeVisible();
      // (P5-POLISH-6) The model field is "Model"; the roles and the subagent default sit under Advanced.
      await expect(page.getByLabel("Model", { exact: true })).toBeVisible();
      // (P5-REFINE-3, P5-REFINE-12) Advanced is Expert: at Use it is one collapsed line whose Show opens it in place.
      const advanced = page.locator('[data-altitude="agent.roles"]');
      if (await advanced.count()) await advanced.getByRole("button", { name: "Show" }).click();
      await expect(page.getByRole("group", { name: "Models for different jobs" })).toBeVisible();
      await expect(page.getByLabel("Subagents use")).toBeVisible();
      await page.screenshot({ path: `${dir}/instructions-${scheme}-1280x800.png` });
    });
  }

  test("the panel is at least 560 px tall and the list is 232 px wide (D-201: the status rail takes the rest)", async ({ page }) => {
    await openChat(page, "light", DEFAULT);
    const nav = page.getByRole("navigation", { name: "Conversations" });
    const list = await nav.boundingBox();
    expect(Math.round(list!.width)).toBeGreaterThanOrEqual(232 - 1);
    expect(Math.round(list!.width)).toBeLessThanOrEqual(232 + 1);
    const panel = await nav.locator("xpath=../..").boundingBox(); // nav > pane > panel
    expect(panel!.height).toBeGreaterThanOrEqual(560);
  });

  test("the message toolbar shows on keyboard focus and the actions menu works with the keyboard", async ({ page }) => {
    await openChat(page, "light", DEFAULT);
    const toolbar = page.getByRole("toolbar", { name: "Message actions" }).first();
    await expect(toolbar).toHaveCSS("opacity", "0");
    const more = toolbar.getByRole("button", { name: "More message actions" });
    await more.focus();
    await expect(toolbar).toHaveCSS("opacity", "1");
    await page.keyboard.press("Enter");
    await expect(page.getByRole("menuitem", { name: "Remove this message's content…" })).toBeVisible();
    await page.keyboard.press("Escape");
    // Radix hands focus back to the trigger on a later task after the menu closes; focusing the next control
    // before that lands lets the hand-back steal focus again (and Enter would reopen this menu instead).
    await expect(page.getByRole("menuitem", { name: "Remove this message's content…" })).toBeHidden();
    await expect(more).toBeFocused();

    const actions = page.getByRole("button", { name: "Conversation actions" });
    await actions.focus();
    await page.keyboard.press("Enter");
    // (D-409) The person's own chat can be renamed: Rename is first.
    await expect(page.getByRole("menuitem", { name: "Rename" })).toBeFocused();
    await page.keyboard.press("ArrowDown");
    await expect(page.getByRole("menuitem", { name: "Archive" })).toBeFocused();
    await page.keyboard.press("ArrowDown");
    await expect(page.getByRole("menuitem", { name: "Export JSON" })).toBeFocused();
    await expect(page.getByRole("menuitem", { name: "Export with files (zip)" })).toBeVisible();
    await expect(page.getByRole("menuitem", { name: "Delete this conversation…" })).toBeVisible();
  });

  test("tabbing into a message reveals the toolbar with its first button focused; no focused control is ever invisible", async ({ page }) => {
    await openChat(page, "light", DEFAULT);
    const toolbar = page.getByRole("toolbar", { name: "Message actions" }).first();
    await expect(toolbar).toHaveCSS("opacity", "0");
    const invisibleFocus = () =>
      page.evaluate(() => {
        for (let el: Element | null = document.activeElement; el && el !== document.body; el = el.parentElement) {
          const cs = getComputedStyle(el);
          if (Number(cs.opacity) === 0 || cs.visibility === "hidden") return (document.activeElement as HTMLElement).outerHTML.slice(0, 80);
        }
        return null;
      });
    await page.getByLabel("Message", { exact: true }).focus();
    const first = toolbar.getByRole("button").first();
    let reached = false;
    for (let i = 0; i < 60; i++) {
      await page.keyboard.press("Shift+Tab"); // from the composer back through the transcript
      expect(await invisibleFocus(), `Shift+Tab ${i + 1} landed on an invisible control`).toBeNull();
      if (await toolbar.getByRole("button").first().evaluate((el) => el === document.activeElement)) {
        reached = true;
        break;
      }
    }
    expect(reached, "the first message's first toolbar button was reached by keyboard").toBe(true);
    await expect(toolbar).toHaveCSS("opacity", "1");
    await expect(first).toBeFocused();
  });

  test("Live turns into Reconnecting… and back from the stream state", async ({ page }) => {
    await openChat(page, "light", DEFAULT);
    await expect(page.getByText("Live", { exact: true })).toBeVisible();
    await page.evaluate(() => (window as unknown as { __es: { down: () => void } }).__es.down());
    await expect(page.getByText("Reconnecting…")).toBeVisible();
    await page.evaluate(() => (window as unknown as { __es: { up: () => void } }).__es.up());
    await expect(page.getByText("Live", { exact: true })).toBeVisible();
  });

  test("a deep link opens the conversation and the selection is in the URL", async ({ page }) => {
    await openChat(page, "light", DEFAULT, `?c=${SENTRY.id}`);
    await expect(page.getByRole("heading", { name: "Sentry alerts", level: 2 })).toBeVisible();
    await page.getByRole("button", { name: /^Weekly Linear digest/ }).click();
    await expect(page).toHaveURL(new RegExp(`c=${NIGHTLY.id}`));
    await page.goBack();
    await expect(page.getByRole("heading", { name: "Sentry alerts", level: 2 })).toBeVisible();
    // The re-opened (empty) thread focuses its composer once it has loaded; filling the search box before that
    // lets the focus move mid-fill and the text lands in the composer. Wait for the hand-over, then type.
    await expect(page.getByLabel("Message", { exact: true })).toBeFocused();
    await page.getByRole("combobox", { name: "Search conversations and messages" }).fill("handbook");
    await expect(page.getByRole("button", { name: /^Sentry alerts/ })).toHaveCount(0);
  });
});

test.describe("layout, 390 px", () => {
  test.use({ viewport: { width: 390, height: 844 } });

  test("the list and the thread are two views; the phone opens the thread, Back returns to the list", async ({ page }) => {
    await openChat(page, "light", DEFAULT);
    const list = page.getByRole("navigation", { name: "Conversations" });
    // (chat-11) The Chat tab opens the person's conversation with the composer ready; the list is one tap back.
    await expect(page.getByRole("log")).toBeVisible();
    await expect(list).toBeHidden();
    await expect(page.getByPlaceholder(/^(Message Daneel…|Add a follow-up…)$/)).toBeVisible();
    await page.getByRole("button", { name: "Back to conversations" }).click();
    await expect(list).toBeVisible();
    await expect(page.getByRole("log")).toBeHidden();
    expect(await overflow(page)).toBeLessThanOrEqual(0);

    await page.getByRole("button", { name: /^Weekly Linear digest/ }).click();
    await expect(page.getByRole("log")).toBeVisible();
    await expect(list).toBeHidden();
    expect(await overflow(page)).toBeLessThanOrEqual(0);

    await page.getByRole("button", { name: "Back to conversations" }).click();
    await expect(list).toBeVisible();
    expect(new URL(page.url()).searchParams.has("c")).toBe(false);

    await page.getByRole("button", { name: /^Weekly Linear digest/ }).click();
    await expect(page.getByRole("log")).toBeVisible();
    await page.goBack();
    await expect(list).toBeVisible();
    await expect(page.getByRole("log")).toBeHidden();
  });

  test("the composer is two rows (text, then 44 px controls) and every thread control is at least 44 px", async ({ page }) => {
    await openChat(page, "light", { ...DEFAULT, direct: working as never, active: [working as never, ...DEFAULT.active.slice(1)] }, `?c=${MINE.id}`);
    const box = async (name: string | RegExp, role: "button" | "combobox" = "button") => {
      const b = await page.getByRole(role, { name }).first().boundingBox();
      expect(b, String(name)).not.toBeNull();
      return b!;
    };
    const attach = await page.getByText("Attach", { exact: true }).locator("xpath=ancestor::label").boundingBox();
    const send = await box("Follow up");
    const stop = await box("Stop");
    const text = await box("Message", "combobox");
    for (const [name, b] of Object.entries({ attach, send, stop })) {
      expect(b!.width, `${name} width`).toBeGreaterThanOrEqual(43.5);
      expect(b!.height, `${name} height`).toBeGreaterThanOrEqual(43.5);
    }
    expect(text.height).toBeGreaterThanOrEqual(43.5);
    // Phase 5 (docs/14 "Below 768 px", P5-CHAT-3): the text field on its own row, then Attach, `Aa`, Stop and Send.
    const centres = [attach!, stop, send].map((b) => b.y + b.height / 2);
    expect(Math.max(...centres) - Math.min(...centres), "one action row").toBeLessThanOrEqual(8);
    expect(text.y + text.height, "the text field is above the action row").toBeLessThanOrEqual(attach!.y + 1);
    expect(await box("Back to conversations").then((b) => b.height)).toBeGreaterThanOrEqual(43.5);
    expect(await box("Conversation actions").then((b) => b.height)).toBeGreaterThanOrEqual(43.5);
    await expect(page.getByText("Enter to send")).toBeHidden();
  });

  test("inline approval buttons are a two-column grid of 44 px buttons", async ({ page }) => {
    await openChat(page, "light", fixtures.running, `?c=${MINE.id}`);
    const approve = await page.getByRole("button", { name: "Allow once" }).boundingBox();
    const deny = await page.getByRole("button", { name: "Block" }).boundingBox();
    expect(approve!.height).toBeGreaterThanOrEqual(43.5);
    expect(deny!.height).toBeGreaterThanOrEqual(43.5);
    expect(Math.abs(approve!.y - deny!.y)).toBeLessThanOrEqual(1);
    void TEAM;
  });
});

// P5-UX-1 (docs/14 §Agents, accounts and access §9): the formatting row wraps at any width. At about 1250 px (a window that
// is wide but not very) and at 390 px every formatting button sits inside the viewport and the page does not scroll sideways.
for (const width of [1250, 390]) {
  test.describe(`formatting toolbar, ${width} px`, () => {
    test.use({ viewport: { width, height: 900 } });

    test("wraps instead of clipping or scrolling", async ({ page }) => {
      await openChat(page, "light", DEFAULT, `?c=${MINE.id}`);
      // (chat-8) At every width the row opens with Aa.
      await page.getByRole("button", { name: "Formatting" }).click();
      const row = page.getByTestId("formatting-row");
      await expect(row).toBeVisible();
      const buttons = row.getByRole("toolbar", { name: "Formatting" }).getByRole("button");
      expect(await buttons.count()).toBeGreaterThan(6);
      for (let i = 0; i < (await buttons.count()); i++) {
        const b = await buttons.nth(i).boundingBox();
        expect(b, `button ${i}`).not.toBeNull();
        expect(b!.x, `button ${i} starts inside the viewport`).toBeGreaterThanOrEqual(0);
        expect(b!.x + b!.width, `button ${i} ends inside the viewport`).toBeLessThanOrEqual(width + 0.5);
      }
      const inner = await row.evaluate((el) => ({ scroll: el.scrollWidth, client: el.clientWidth }));
      expect(inner.scroll, "the row does not scroll sideways").toBeLessThanOrEqual(inner.client + 1);
      expect(await page.evaluate(() => document.documentElement.scrollWidth - document.documentElement.clientWidth)).toBeLessThanOrEqual(0);
    });
  });
}

// FIX-355 (D-576): the message toolbar sits at the bubble's top-right corner, clear of the text; below 768 px it is
// under the bubble, in flow, with a labelled Reply.
const TB_AGENT = "The importer timeout comes from the retry budget, so I would raise it first and then re-run the nightly job.";
const TB_PERSON = "Please check the importer timeout again.";
const TB_AGENT2 = "Done: the retry budget is raised.";
const tbEvents = (first: "agent" | "person"): Ev[] => {
  const ts = (m: number) => new Date(Date.now() - m * 60_000).toISOString();
  const queued = (seq: number, m: number, text: string): Ev => ({ seq, type: "turn.queued", ts: ts(m), payload: { turn_id: `t${seq}`, speaker_label: "Ada Lovelace", door: "dashboard", text, attachments: [] } });
  const said = (seq: number, m: number, text: string): Ev => ({ seq, type: "text", ts: ts(m), payload: { turn_id: "t1", message_id: `m${seq}`, text } });
  const file: Ev = { seq: 3, type: "attachment", ts: ts(7), payload: { turn_id: "t1", attachment_id: "00000000-0000-4000-8000-000000000300", filename: "retry-budget.txt", content_type: "text/plain", size: 512 } };
  return first === "agent"
    ? [said(1, 10, TB_AGENT), queued(2, 9, TB_PERSON), file, said(4, 6, TB_AGENT2)]
    : [queued(1, 10, TB_PERSON), said(2, 9, TB_AGENT), file, said(4, 6, TB_AGENT2)];
};
type Box = { x: number; y: number; width: number; height: number };
const intersects = (a: Box, b: Box) => a.x < b.x + b.width && b.x < a.x + a.width && a.y < b.y + b.height && b.y < a.y + a.height;

for (const [width, height] of [[1280, 800], [390, 844]] as const) {
  test.describe(`message toolbar placement, ${width} px`, () => {
    test.use({ viewport: { width, height } });
    const desktop = width >= 768;

    for (const first of ["agent", "person"] as const) {
      test(`first message from the ${first}: the toolbar is clear of the text and inside the transcript`, async ({ page }) => {
        await openChat(page, "light", { ...DEFAULT, events: { [MINE.id]: tbEvents(first) } }, `?c=${MINE.id}`);
        // The shown toolbar of each kind of message: [row seq, the element holding its text, who wrote it].
        const cases: [number, string, "agent" | "person"][] =
          first === "agent"
            ? [[1, TB_AGENT, "agent"], [2, TB_PERSON, "person"], [3, "retry-budget.txt", "agent"]]
            : [[1, TB_PERSON, "person"], [2, TB_AGENT, "agent"], [3, "retry-budget.txt", "agent"]];
        const nextSeq = (seq: number) => (seq === 3 ? 4 : seq + 1);
        // The log follows its end; the first message is checked at the top of the transcript.
        await page.getByRole("log").evaluate((el) => (el.scrollTop = 0));
        for (const [seq, text, side] of cases) {
          const row = page.locator(`[data-seq="${seq}"]`);
          // row > [the message's box > [content, toolbar]]: the content is the bubble (or the file card).
          const bubble = row.locator(":scope > div > div").first();
          const toolbar = row.getByRole("toolbar", { name: "Message actions" });
          if (desktop) await bubble.hover();
          else {
            // A tap, then the pointer away: the toolbar must stay by the tap alone, not by hover.
            await bubble.click();
            await page.mouse.move(0, 0);
          }
          await expect(toolbar).toHaveCSS("opacity", "1");
          const t = (await toolbar.boundingBox())!;
          const b = (await bubble.boundingBox())!;
          const words = (await row.getByText(text, { exact: false }).first().boundingBox())!;
          expect(intersects(t, words), `${first}-first, seq ${seq}: the toolbar covers the text`).toBe(false);
          if (desktop) {
            expect(t.y + t.height, `seq ${seq}: toolbar bottom vs bubble top`).toBeLessThanOrEqual(b.y + 4 + 0.5);
            const right = t.x + t.width;
            expect(Math.abs(right - (b.x + b.width + (side === "agent" ? 8 : 0))), `seq ${seq}: toolbar right edge`).toBeLessThanOrEqual(1);
          } else {
            expect(t.y, `seq ${seq}: toolbar under the bubble`).toBeGreaterThanOrEqual(b.y + b.height - 0.5);
            // Right-aligned with the bubble; a bubble narrower than the toolbar (agent side) is overhung to the right.
            const gap = t.x + t.width - (b.x + b.width);
            expect(side === "person" || b.width >= t.width ? Math.abs(gap) : -gap, `seq ${seq}: right-aligned with the bubble`).toBeLessThanOrEqual(1);
            await expect(toolbar.getByRole("button", { name: "Reply" })).toHaveText("Reply");
            const next = (await page.locator(`[data-seq="${nextSeq(seq)}"]`).boundingBox())!;
            expect(next.y, `seq ${seq}: the next message starts below the toolbar`).toBeGreaterThanOrEqual(t.y + t.height - 0.5);
            expect(await overflow(page), "horizontal page scroll").toBeLessThanOrEqual(0);
          }
          if (seq === 1) {
            const log = (await page.getByRole("log").boundingBox())!;
            expect(t.y, "the first message's toolbar is clipped at the top").toBeGreaterThanOrEqual(log.y - 0.5);
            expect(t.x + t.width, "clipped at the right").toBeLessThanOrEqual(log.x + log.width + 0.5);
          }
          if (!desktop) {
            await bubble.click(); // a second tap hides it again
            await page.mouse.move(0, 0);
            // (A file card's own link takes focus on the tap, and focus within keeps the toolbar shown: that is the keyboard rule.)
            await page.evaluate(() => (document.activeElement as HTMLElement | null)?.blur());
            await expect(toolbar, `seq ${seq}: a second tap hides the toolbar`).toHaveCSS("opacity", "0");
          }
        }
      });
    }

    if (!desktop) {
      test("hidden, the toolbar takes no room under the bubble", async ({ page }) => {
        await openChat(page, "light", { ...DEFAULT, events: { [MINE.id]: tbEvents("agent") } }, `?c=${MINE.id}`);
        const row = page.locator('[data-seq="1"]');
        const bubble = (await row.locator(":scope > div > div").first().boundingBox())!;
        const whole = (await row.boundingBox())!;
        expect(whole.height, "the hidden toolbar leaves a gap under the bubble").toBeLessThanOrEqual(bubble.height + 0.5);
        await row.locator(":scope > div > div").first().click();
        expect((await row.boundingBox())!.height, "the shown toolbar pushes the next message down").toBeGreaterThan(bubble.height + 30);
      });

      test("a short bubble keeps its width when the toolbar shows; the hidden toolbar adds no scroll height", async ({ page }) => {
        const ts = (m: number) => new Date(Date.now() - m * 60_000).toISOString();
        const events: Ev[] = [
          { seq: 1, type: "turn.queued", ts: ts(5), payload: { turn_id: "t1", speaker_label: "Ada Lovelace", door: "dashboard", text: "hi", attachments: [] } },
          { seq: 2, type: "text", ts: ts(4), payload: { turn_id: "t1", message_id: "m2", text: "ok" } },
        ];
        await openChat(page, "light", { ...DEFAULT, events: { [MINE.id]: events } }, `?c=${MINE.id}`);
        const log = page.getByRole("log");
        // A hidden toolbar stays inside its row: it must not hang below it (that would add empty scroll height).
        const hang = () =>
          log.evaluate((el) =>
            [...el.querySelectorAll<HTMLElement>("[data-seq]")].map((r) => r.querySelector('[role="toolbar"]')!.getBoundingClientRect().bottom - r.getBoundingClientRect().bottom),
          );
        for (const h of await hang()) expect(h, "a hidden toolbar hangs below its row").toBeLessThanOrEqual(0.5);
        for (const seq of [1, 2]) {
          const bubble = page.locator(`[data-seq="${seq}"]`).locator(":scope > div > div").first();
          const before = (await bubble.boundingBox())!.width;
          await bubble.click();
          await page.mouse.move(0, 0);
          await expect(page.locator(`[data-seq="${seq}"]`).getByRole("toolbar")).toHaveCSS("opacity", "1");
          expect((await bubble.boundingBox())!.width, `seq ${seq}: the bubble stretches under its toolbar`).toBeCloseTo(before, 0);
          await bubble.click();
        }
      });

      test("keyboard: no focused control is ever invisible while Tab and Shift+Tab pass the messages", async ({ page }) => {
        await openChat(page, "light", DEFAULT);
        const invisibleFocus = () =>
          page.evaluate(() => {
            for (let el: Element | null = document.activeElement; el && el !== document.body; el = el.parentElement) {
              const cs = getComputedStyle(el);
              if (Number(cs.opacity) === 0 || cs.visibility === "hidden") return (document.activeElement as HTMLElement).outerHTML.slice(0, 80);
            }
            return null;
          });
        const toolbar = page.getByRole("toolbar", { name: "Message actions" }).first();
        await expect(toolbar).toHaveCSS("opacity", "0");
        await page.getByLabel("Message", { exact: true }).focus();
        let reached = false;
        for (let i = 0; i < 60 && !reached; i++) {
          await page.keyboard.press("Shift+Tab");
          expect(await invisibleFocus(), `Shift+Tab ${i + 1} landed on an invisible control`).toBeNull();
          reached = await toolbar.getByRole("button").first().evaluate((el) => el === document.activeElement);
        }
        expect(reached, "the first message's first toolbar button was reached by keyboard").toBe(true);
        await expect(toolbar).toHaveCSS("opacity", "1");
        for (let i = 0; i < 8; i++) {
          await page.keyboard.press("Tab");
          expect(await invisibleFocus(), `Tab ${i + 1} landed on an invisible control`).toBeNull();
        }
      });
    }
  });
}
