import { expect, test, type Page } from "@playwright/test";

import { AGENT_ROUTE, DEFAULT, MINE, TEAM, mockChat, type Ev, type Fixture } from "./support/chat-mock";
import { Fs, mockFiles } from "./support/files";
import { agent, id } from "./support/mock-api";
import { mockSkills } from "./support/skills";

// FIX-301 (D-521): the dashboard writes the address through one helper, so Next's router and `useSearchParams` follow
// what the page wrote. Every test here follows a link *after* the page changed the same parameter itself, without a
// reload in between: that is where a router that still held the old address ignored the link. Every route is
// registered before the first `goto`.

const at = (m: number) => new Date(Date.now() - m * 60_000).toISOString();
const SAVED_AT = at(19);

const EVENTS: Ev[] = [
  { seq: 1, type: "turn.queued", ts: at(20), payload: { turn_id: "t1", speaker_label: "Ada Lovelace", door: "dashboard", text: "Remember the Grafana account.", attachments: [] } },
  {
    seq: 2, type: "memory.saved", ts: SAVED_AT,
    payload: { turn_id: "t1", key: "grafana-service-account", title: "Grafana service account", preview: "Needs read access.", revision: 1, created: true, previous_revision: null },
  },
  {
    seq: 3, type: "notice", ts: at(18),
    payload: {
      code: "app_connection_requested", request_id: id(901), app_id: "github", app_name: "GitHub", reason: "to read the pull request",
      text: "Daneel asks you to connect GitHub (github).", connect_url: "https://x/o/acme/w/main/agents/daneel?tab=access&connect=github",
    },
  },
  { seq: 4, type: "text", ts: at(18), payload: { turn_id: "t1", message_id: "m4", text: "Saved. I need GitHub for the next part." } },
  { seq: 5, type: "turn.finished", ts: at(18), payload: { turn_id: "t1", status: "done" } },
];

const fx: Fixture = { ...DEFAULT, events: { [MINE.id]: EVENTS, [TEAM.id]: [] } };

const memory = (key: string, title: string, content: string) => ({
  key, title, description: null, content, index_line: `${key}: ${title}`, revision: 1, locked: false, locked_at: null, locked_by: null,
  // Written just before its event: the card reads a memory younger than the event as another one.
  created_at: new Date(Date.parse(SAVED_AT) - 1000).toISOString(), updated_at: at(60), added_by: { kind: "unknown" }, changed_by: { kind: "unknown" }, last_used: null,
});
const MEMORIES = [
  memory("grafana-service-account", "Grafana service account", "Needs read access to the prod folder."),
  memory("jira-project-keys", "Jira project keys", "OPS is the ops board."),
];

const row = (n: number, over: Record<string, unknown>) => ({ id: `row:${n}`, at: at(n), state: "done", agent: { id: agent.id, name: "Daneel" }, ...over });
const TIMELINE = [
  row(1, { kind: "answered", outcome: "answered", model: "Workspace default", count: 1, link: { type: "conversation", id: MINE.id, seq: 4 } }),
  row(2, { kind: "computer", outcome: "ok", files: ["src"], count: 1, link: { type: "file", path: "/workspace/src" } }),
];

/** `more` registers a test's own routes, still before the `goto` (the latest registration wins). */
async function setUp(page: Page, query: string, more?: () => Promise<void>) {
  const errors: string[] = [];
  page.on("pageerror", (e) => errors.push(e.message));
  // Latest registration wins: the files mock installs the shared API mock first.
  await mockFiles(page, new Fs());
  await mockSkills(page);
  await mockChat(page, fx);
  const base = `/v1/agents/${agent.id}/memories`;
  await page.route("**/v1/**", async (route) => {
    const method = route.request().method();
    const p = new URL(route.request().url()).pathname;
    const json = (body: unknown, status = 200) => route.fulfill({ status, contentType: "application/json", body: JSON.stringify(body) });
    if (method === "GET" && p === base) return json({ items: MEMORIES, next_cursor: null });
    if (method === "GET" && p.startsWith(`${base}/`)) {
      const found = MEMORIES.find((m) => m.key === p.slice(base.length + 1));
      return found ? json(found) : json({ error: { code: "not_found", message: "Memory not found." } }, 404);
    }
    if (method === "GET" && p === `/v1/agents/${agent.id}/timeline`) return json({ items: TIMELINE, next_cursor: null });
    return route.fallback();
  });
  await more?.();
  await page.goto(`${AGENT_ROUTE}${query}`);
  // A mark on the window: a full reload would lose it, and these tests are about what happens without one.
  await page.evaluate(() => {
    (window as unknown as { __noReload: boolean }).__noReload = true;
  });
  return errors;
}

const noReload = async (page: Page) => expect(await page.evaluate(() => (window as unknown as { __noReload?: boolean }).__noReload), "the page was reloaded").toBe(true);
const tab = (page: Page, name: string) => page.getByRole("tab", { name, exact: true });
const grafana = (page: Page) => page.getByRole("article", { name: "Grafana service account" });
const viewLink = (page: Page) => page.getByTestId("memory-card").first().getByRole("link", { name: "View" });
const log = (page: Page) => page.getByRole("log", { name: "Conversation" });

/**
 * `settle`: also wait until the router has rendered the address the click wrote (see `rendered`). A step that follows a
 * link to the very address the router held before that write needs it (the Memory "View" tests below); FIX-325: without
 * it, the link raced the router's transition and, on a busy CI runner, was taken for no change.
 */
async function toChat(page: Page, settle = false) {
  await tab(page, "Chat").click();
  await expect(log(page)).toBeVisible();
  if (settle) await rendered(page);
}

/**
 * Records every address written, below Next's patch (which wraps whatever `replaceState` it finds). A write from the
 * page reaches it once as it is made and once more when the router has rendered it.
 */
const recordWrites = (page: Page) =>
  page.addInitScript(() => {
    const writes: string[] = [];
    (window as unknown as { __writes: string[] }).__writes = writes;
    for (const name of ["pushState", "replaceState"] as const) {
      const real = window.history[name].bind(window.history);
      window.history[name] = (data: unknown, unused: string, url?: string | URL | null) => {
        writes.push(String(url));
        real(data, unused, url);
      };
    }
  });

/**
 * The router applies a write in a transition: wait until it has rendered the current address. Where the next step's
 * address differs from the one before the write, the app copes without this (`useTabParam`); where it is the very same
 * address, nothing could tell them apart, and this script clicks faster than any person.
 */
async function rendered(page: Page) {
  await page
    .waitForFunction(
      () => {
        const here = `${window.location.pathname}${window.location.search}`;
        const { __writes } = window as unknown as { __writes: string[] };
        const last = __writes.slice(__writes.findLastIndex((w) => w !== here) + 1);
        return last.length >= 2;
      },
      undefined,
      { timeout: 5000 },
    )
    // A write the router never takes up gets no second record: the assertion that follows then says what broke.
    .catch(() => undefined);
}

/** The rail is collapsed on a first visit: its "What Daneel did" rows are links on the Chat page. */
async function railLink(page: Page, name: RegExp) {
  // (below the wide layout the expanded panel is a second "Status" landmark beside the collapsed strip)
  const link = page.getByTestId("rail-did").getByRole("link", { name });
  const expand = page.getByRole("button", { name: "Expand status panel" });
  await expect(expand.or(link).first()).toBeVisible();
  if (!(await link.isVisible())) await expand.click();
  return link;
}

test.describe("a link followed after the page wrote the same parameter", () => {
  test.use({ viewport: { width: 1280, height: 900 } });

  test("Memory, then Chat, then View: the Memory page opens with that memory", async ({ page }) => {
    const errors = await setUp(page, "?tab=memory");
    await expect(page.getByRole("article").first()).toBeVisible();
    await toChat(page);
    await viewLink(page).click();
    await expect(page).toHaveURL(/tab=memory&memory=grafana-service-account/);
    await expect(tab(page, "Memory")).toHaveAttribute("aria-selected", "true");
    await expect(grafana(page)).toBeVisible();
    await noReload(page);
    expect(errors).toEqual([]);
  });

  test("View, Chat, View again", async ({ page }) => {
    await setUp(page, `?c=${MINE.id}`, async () => void (await recordWrites(page)));
    await viewLink(page).click();
    await expect(grafana(page)).toBeVisible();
    await expect(page).toHaveURL(/tab=memory&memory=grafana-service-account/);
    await toChat(page, true);
    await viewLink(page).click();
    await expect(tab(page, "Memory")).toHaveAttribute("aria-selected", "true");
    await expect(grafana(page)).toBeVisible();
    await noReload(page);
  });

  test("View one memory, choose another on the Memory page, Chat, View shows the first again", async ({ page }) => {
    await setUp(page, `?c=${MINE.id}`, async () => void (await recordWrites(page)));
    await viewLink(page).click();
    await expect(grafana(page)).toBeVisible();
    await expect(page).toHaveURL(/tab=memory&memory=grafana-service-account/);
    await page.getByRole("button", { name: /Jira project keys/ }).click();
    await expect(page.getByRole("article", { name: "Jira project keys" })).toBeVisible();
    // The page wrote ?memory=jira-project-keys; the router must have rendered it before the next step goes away from it.
    await rendered(page);
    await toChat(page, true);
    await viewLink(page).click();
    await expect(grafana(page)).toBeVisible();
    await expect(page.getByRole("article", { name: "Jira project keys" })).toHaveCount(0);
    await noReload(page);
  });

  test("a ?connect= dialog opened by a link, closed, opens by the same link again", async ({ page }) => {
    await setUp(page, `?c=${MINE.id}`);
    const give = page.getByTestId("access-request-card").getByRole("link", { name: "Give Daneel GitHub" });
    const dialog = page.getByTestId("ws-connect-journey");
    for (const round of [1, 2]) {
      await give.click();
      await expect(dialog, `the dialog opens, time ${round}`).toBeVisible();
      await page.keyboard.press("Escape");
      await expect(dialog).toHaveCount(0);
      await expect(page).not.toHaveURL(/connect=/);
      await toChat(page);
    }
    await noReload(page);
  });

  test("a ?reconnect= dialog opened from the chat's banner, closed, opens by the same link again", async ({ page }) => {
    await setUp(page, `?c=${MINE.id}`);
    const fix = page.getByRole("list", { name: "Accounts that need attention" }).getByRole("link", { name: "Sign in again" });
    const dialog = page.getByRole("dialog");
    for (const round of [1, 2]) {
      await fix.click();
      await expect(dialog, `the dialog opens, time ${round}`).toBeVisible();
      await page.keyboard.press("Escape");
      await expect(dialog).toHaveCount(0);
      await expect(page).not.toHaveURL(/reconnect=/);
      await toChat(page);
    }
    await noReload(page);
  });

  // The chat card's link above names the agent by id, a different path; the template review's **Give access** names it
  // by handle, the very address the Access tab is on, so only the router knowing the dialog was closed opens it again.
  test("the same ?connect= link on the same page opens the dialog a second time", async ({ page }) => {
    const offer = {
      version: "1.2.0", content_sha256: "c".repeat(64), readme: "", changelog: null, inputs_needed: [],
      apps_added: [{ app_ids: ["github"], level: "read", why: "Reads the pull requests" }], parts: [],
    };
    const json = (body: unknown) => ({ status: 200, contentType: "application/json", body: JSON.stringify(body) });
    await setUp(page, "?tab=access", async () => {
      await recordWrites(page);
      await page.route(/\/v1\/workspaces\/[^/]+\/agents(\?.*)?$/, (route) => route.fulfill(json({ items: [{ ...agent, needs_update: true }], next_cursor: null })));
      await page.route(`**/v1/agents/${agent.id}/template`, (route) =>
        route.fulfill(json({ template: { template_id: "pr-review", name: "PR review", version: "1.0.0" }, available: true, notes: [], update: offer })),
      );
    });
    await page.getByRole("button", { name: /^Update available/ }).click();
    const give = page.getByTestId("offer-apps").getByRole("link", { name: "Give access" });
    const dialog = page.getByTestId("ws-connect-journey");
    for (const round of [1, 2]) {
      // The link's navigation also asks the server for the page: the script waits for that to end before it goes on.
      const navigation = page.waitForResponse((r) => r.url().includes("connect=github") && r.url().includes("_rsc="), { timeout: 5000 }).catch(() => null);
      await give.click();
      await expect(dialog, `the dialog opens, time ${round}`).toBeVisible();
      await (await navigation)?.finished();
      // (its own Close button: the review dialog is open under it, and both listen for Escape)
      await page.getByRole("dialog", { name: "GitHub for Daneel" }).getByRole("button", { name: "Close" }).first().click();
      await expect(dialog, `the dialog closes, time ${round}`).toHaveCount(0);
      await expect(page).not.toHaveURL(/connect=/);
      await rendered(page);
    }
    await noReload(page);
  });

  test("Try it in chat fills the box again the second time (?draft=)", async ({ page }) => {
    await setUp(page, "?tab=skills", async () => void (await recordWrites(page)));
    const box = page.getByRole("combobox", { name: "Message", exact: true });
    for (const round of [1, 2]) {
      await page.getByRole("button", { name: /Triage alerts|triage-alerts/ }).first().click();
      await page.getByRole("link", { name: "Try it in chat" }).click();
      await expect(tab(page, "Chat"), `Chat opens, time ${round}`).toHaveAttribute("aria-selected", "true");
      await expect(box).toHaveValue(/^Use the “.*” skill to /);
      await expect(page).not.toHaveURL(/draft=/);
      // The box drops `draft` by itself: the same link again is the very address the router had before that.
      await rendered(page);
      await box.fill("");
      await tab(page, "Settings").click();
      await tab(page, "Skills").click();
    }
    await noReload(page);
  });

  test("a message link in the status rail jumps again: in the open conversation and from another one", async ({ page }) => {
    await setUp(page, `?c=${MINE.id}`, async () => void (await recordWrites(page)));
    const answered = log(page).locator('[data-seq="4"]');
    const link = await railLink(page, /Daneel answered/);
    await link.click();
    await expect(answered).toHaveClass(/outline-accent/);
    await expect(page).not.toHaveURL(/[?&]m=/);
    // The page dropped `m` by itself: the same link again is the very address the router held before that write.
    await rendered(page);
    // The same link again, with the conversation still open.
    await expect(answered).not.toHaveClass(/outline-accent/);
    await link.click();
    await expect(answered).toHaveClass(/outline-accent/);
    await expect(page).not.toHaveURL(/[?&]m=/);
    await rendered(page);
    // And after choosing another conversation: the link brings this one back.
    // (the expanded panel lies over the conversation list at this width)
    await page.getByRole("button", { name: "Collapse status panel" }).first().click();
    await page.getByRole("navigation", { name: "Conversations" }).getByRole("button", { name: /^GitHub triage room/ }).click();
    await expect(page).toHaveURL(new RegExp(`c=${TEAM.id}`));
    await (await railLink(page, /Daneel answered/)).click();
    await expect(answered).toHaveClass(/outline-accent/);
    await expect(page).toHaveURL(new RegExp(`c=${MINE.id}`));
    await noReload(page);
  });

  test("a file link opens its folder again after the Files page moved on (?path=)", async ({ page }) => {
    await setUp(page, `?c=${MINE.id}`, async () => void (await recordWrites(page)));
    const folders = page.getByRole("navigation", { name: "Folder path" });
    const open = async () => (await railLink(page, /Daneel wrote src/)).click();
    await open();
    await expect(page.getByRole("link", { name: "main.rs" }).or(page.getByRole("button", { name: "main.rs", exact: true })).first()).toBeVisible();
    await folders.getByRole("link", { name: "Your files with Daneel" }).click();
    await expect(page.getByText("notes.md")).toBeVisible();
    // The same link as before: the router must hold the Chat address first.
    await toChat(page, true);
    await open();
    await expect(page.getByText("main.rs")).toBeVisible();
    await expect(page.getByText("notes.md")).toHaveCount(0);
    await noReload(page);
  });
});

test.describe("a write while the page first loads keeps Next's history entry", () => {
  const state = (page: Page) => page.evaluate(() => (window.history.state as { __NA?: boolean } | null)?.__NA === true);

  test("?tour=1 is dropped and the entry stays Next's", async ({ page }) => {
    await mockFiles(page, new Fs());
    await page.goto(`/o/acme/w/main?tour=1`);
    await expect(page).not.toHaveURL(/tour=/);
    await expect(page.getByRole("heading", { name: "Overview", level: 1 })).toBeVisible();
    expect(await state(page)).toBe(true);
  });

  test("the channel link page drops its token and keeps the entry", async ({ page }) => {
    await mockFiles(page, new Fs());
    await page.goto(`/link/channel?token=abc123`);
    await expect(page).toHaveURL(/\/link\/channel$/);
    expect(await state(page)).toBe(true);
  });

  test("an agent page opened with ?draft= keeps the entry", async ({ page }) => {
    await setUp(page, "?tab=chat&draft=hello");
    await expect(page.getByRole("combobox", { name: "Message", exact: true })).toHaveValue("hello");
    await expect(page).not.toHaveURL(/draft=/);
    expect(await state(page)).toBe(true);
  });
});
