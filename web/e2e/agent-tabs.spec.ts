import { expect, test } from "@playwright/test";

import { serious } from "./support/axe";
import { memory, mockMemories } from "./support/memory";
import { mockWithTerminal } from "./support/terminal";
import { CANVAS, overflow, resize, titled, type Scheme } from "./support/open";

// FIX-129 + P5-AGENT-2 + P5-NAV-1 (D-200, D-507, docs/14 §Agent page (phase 5)): one header with the underline tabs
// Chat · Automations · Computer · Settings, and a quiet second row of pills under Computer and Settings. Every page id of
// `?tab=` still opens its page, at 390, 768, 1280 and 1920 px: the page does not scroll horizontally, each
// row is one line (the second row scrolls within itself when it must) and the header never moves. The API is mocked.

/** Page id → the section that shows it (docs/14: the section is derived from the page). */
const PAGES: [string, string][] = [
  ["chat", "Chat"],
  ["instructions", "Instructions"],
  ["memory", "Memory"],
  ["skills", "Skills"],
  ["automations", "Automations"],
  // (P5-REFINE-14) The old ids open the one Automations page, filtered to their kind.
  ["schedules", "Automations"],
  ["webhooks", "Automations"],
  ["peers", "Other agents"],
  ["channels", "Automations"],
  ["computer", "Computer"],
  ["details", "Computer"],
  ["previews", "Computer"],
  ["terminal", "Computer"],
  ["access", "Apps & access"],
];

/** The pages of the Settings tab (D-507): their second row and their own title row. */
const SETTINGS_PAGES = new Set(["Instructions", "Memory", "Skills", "Tests", "Other agents", "Apps & access"]);

/** The shared mock plus the terminal socket, and the Access tab's grants (empty) the shared mock does not serve. */
async function mockAgent(page: import("@playwright/test").Page) {
  await mockWithTerminal(page, { output: new Uint8Array(), resizes: [] });
  await page.route("**/v1/agents/*/grants", (route) =>
    route.fulfill({ status: 200, contentType: "application/json", body: JSON.stringify({ secrets: [], connections: [] }) }),
  );
  await page.route("**/v1/agents/*/effective", (route) =>
    route.fulfill({ status: 200, contentType: "application/json", body: JSON.stringify({ credentials: [], tools: [] }) }),
  );
  // (P5-POLISH-6) The Channels page shows its sections (and the progress switch) only when the organization has a chat
  // integration: one the agent can be attached to.
  await page.route("**/v1/agents/*/presence-options", (route) =>
    route.fulfill({
      status: 200,
      contentType: "application/json",
      body: JSON.stringify({
        items: [{ integration_id: "i1", scope: "org", connector_id: "mattermost", connector_name: "Mattermost", tenant_label: "chat.example.com", modes: ["shared"], can_attach: ["shared"], presence_setup: {}, attached: false }],
      }),
    }),
  );
}

/** Every tablist but the second row, which is one line that scrolls within itself by design (D-507). */
const tablistOverflow = (page: import("@playwright/test").Page) =>
  page.getByRole("tablist").evaluateAll((els) =>
    Math.max(0, ...els.filter((el) => !/^(Settings|Computer) pages$/.test(el.getAttribute("aria-label") ?? "")).map((el) => el.scrollWidth - el.clientWidth)),
  );

/** How many lines each of the agent page's two rows takes: the number of different tops its tabs have. */
const rowLines = (page: import("@playwright/test").Page) =>
  page
    .getByRole("tablist", { name: /^(Agent sections|Settings pages|Computer pages)$/ })
    .evaluateAll((els) => els.map((el) => new Set(Array.from(el.querySelectorAll('[role="tab"]'), (t) => Math.round(t.getBoundingClientRect().top))).size));

/** Where the header and its tab row are. */
const headerBox = (page: import("@playwright/test").Page) =>
  page.getByRole("tablist", { name: "Agent sections" }).evaluate((el) => {
    const b = el.getBoundingClientRect();
    return `${Math.round(b.left)},${Math.round(b.top)},${Math.round(b.width)}`;
  });

const WIDTHS = [390, 768, 1280, 1920];
/** The pages axe checks: the frame with no second row, with Computer's and with Settings' (D-507). */
const FRAMES = ["chat", "details", "memory"];

/** Opens one page id and resolves once its section is selected and the page has loaded. */
async function openPage(page: import("@playwright/test").Page, tab: string, section: string, scheme: Scheme) {
  await page.goto(`/o/acme/w/main/agents/daneel?tab=${tab}`);
  await expect.poll(() => page.locator("html").getAttribute("data-theme"), { timeout: 20_000 }).toBe(scheme);
  const sections = page.getByRole("tablist", { name: "Agent sections" });
  if (SETTINGS_PAGES.has(section)) {
    // (D-507) Settings is a tab: it is selected, and the page carries its own heading and a pill in the second row.
    await expect(page.getByRole("heading", { level: 2, name: section, exact: true }), `${tab}: its page heading`).toBeVisible();
    await expect(sections.getByRole("tab", { selected: true }), `${tab}: Settings is selected`).toHaveText("Settings");
    await expect(page.getByRole("tablist", { name: "Settings pages" }).getByRole("tab", { selected: true })).toBeInViewport();
  } else {
    await expect(sections.getByRole("tab", { selected: true }), `${tab}: its section is selected`).toHaveText(section);
  }
  await page.waitForLoadState("networkidle");
}

// One visit per page, narrowed and widened: layout in one colour scheme.
test.describe("agent page sections", () => {
  test.use({ viewport: { width: 390, height: 900 } });

  // Two halves, because one visit to every page came close to the time limit; Chat is in both, so that every page's tab row
  // is compared with the same one.
  for (const [name, pages] of [
    ["the first pages", PAGES.slice(0, 7)],
    ["the other pages", [PAGES[0]!, ...PAGES.slice(7)]],
  ] as const) {
    test(`${name}: the tab is selected, one line per row, the tabs never move, no horizontal scroll`, async ({ page }) => {
      const errors: string[] = [];
      page.on("pageerror", (e) => errors.push(e.message));
      await mockAgent(page);
      const rows = new Map(WIDTHS.map((w) => [w, new Map<string, string>()]));
      for (const [tab, section] of pages) {
        await resize(page, WIDTHS[0]!, 900);
        await openPage(page, tab, section, "light");
        for (const width of WIDTHS) {
          await resize(page, width, 900);
          expect(await overflow(page), `${tab} @${width}: the page scrolls sideways`).toBeLessThanOrEqual(0);
          expect(await tablistOverflow(page), `${tab} @${width}: a tablist scrolls sideways`).toBeLessThanOrEqual(0);
          for (const lines of await rowLines(page)) expect(lines, `${tab} @${width}: a row wrapped`).toBe(1);
          rows.get(width)!.set(tab, await headerBox(page));
          if (FRAMES.includes(tab)) {
            await titled(page);
            expect(await serious(page), `${tab} @${width}: axe`).toEqual([]);
          }
        }
        // (P4-NARR, C-852) The Channels page carries the progress switch, off by default.
        if (tab === "channels") {
          await expect(page.getByLabel("Show progress in chat")).not.toBeChecked();
        }
      }
      for (const [width, seen] of rows) expect(new Set(seen.values()).size, `the tab row moved at ${width}: ${JSON.stringify(Object.fromEntries(seen))}`).toBe(1);
      expect(errors).toEqual([]);
    });
  }

  test("dark theme: canvas colour and axe on the three frames", async ({ page }) => {
    await mockAgent(page);
    await page.emulateMedia({ colorScheme: "dark" });
    await resize(page, 1280, 900);
    for (const [tab, section] of PAGES.filter(([t]) => FRAMES.includes(t))) {
      await openPage(page, tab, section, "dark");
      expect(await page.evaluate(() => getComputedStyle(document.body).backgroundColor)).toBe(CANVAS.dark);
      await titled(page);
      expect(await serious(page), `${tab}: axe`).toEqual([]);
    }
  });
});

test.describe("agent page width", () => {
  test.use({ viewport: { width: 1280, height: 900 } });

  test("the content is wider than the old 896 px cap at 1280 px", async ({ page }) => {
    await mockAgent(page);
    await page.goto("/o/acme/w/main/agents/daneel?tab=skills");
    // (D-507) No second column on a Settings page: the second row and the page body both span the content width
    // (1280 less the 256 px rail and 32 px of padding on each side).
    const nav = page.getByRole("tablist", { name: "Settings pages" });
    const panel = page.getByRole("tabpanel", { name: "Skills" });
    await expect(nav).toBeVisible();
    await expect(panel).toBeVisible();
    await page.waitForLoadState("networkidle");
    const [row, body] = [(await nav.boundingBox())!, (await panel.boundingBox())!];
    expect(body.width).toBeGreaterThan(896);
    expect(Math.abs(body.x - row.x)).toBeLessThanOrEqual(1);
    expect(body.y).toBeGreaterThan(row.y + row.height);
  });

  test("Chat, Automations, Computer and Settings are the same width", async ({ page }) => {
    await mockAgent(page);
    const widths: number[] = [];
    for (const tab of ["chat", "automations", "files", "memory"]) {
      await page.goto(`/o/acme/w/main/agents/daneel?tab=${tab}`);
      await page.waitForLoadState("networkidle");
      widths.push(Math.round((await page.getByRole("tabpanel").first().boundingBox())!.width));
    }
    expect(widths).toEqual(Array(4).fill(widths[0]));
  });

  test("a hosted agent opens on Chat; switching section opens its first page and keeps the page id in the URL", async ({ page }) => {
    await mockAgent(page);
    await page.goto("/o/acme/w/main/agents/daneel");
    const sections = page.getByRole("tablist", { name: "Agent sections" });
    // (D-507) Four tabs; Settings is one of them.
    await expect(sections.getByRole("tab")).toHaveText(["Chat", "Automations", "Computer", "Settings"]);
    await expect(sections.getByRole("tab", { name: "Chat" })).toHaveAttribute("aria-selected", "true");
    await sections.getByRole("tab", { name: "Automations" }).click();
    // (P5-REFINE-14) One page, no sub-tabs: its own heading and a filter by kind.
    await expect(page).toHaveURL(/tab=automations/);
    await expect(page.getByRole("tablist", { name: "Automations pages" })).toHaveCount(0);
    await expect(page.getByRole("heading", { level: 2, name: "Automations", exact: true })).toBeVisible();
    await expect(page.getByRole("radiogroup", { name: "Show" }).or(page.getByRole("heading", { name: "No automations yet" }))).toBeVisible();
    await sections.getByRole("tab", { name: "Settings" }).click();
    await expect(page).toHaveURL(/tab=instructions/);
    await expect(sections.getByRole("tab", { name: "Settings" })).toHaveAttribute("aria-current", "page");
    await page.getByRole("tablist", { name: "Settings pages" }).getByRole("tab", { name: "Other agents" }).click();
    await expect(page).toHaveURL(/tab=peers/);
  });

  // (P5-REFINE-15, D-408) The Computer opens on Files, with the one line of state above every sub-page; Details is last.
  test("the Computer opens on Files with a state line; the sub-nav ends with Details; old ?tab= ids still open", async ({ page }) => {
    await mockAgent(page);
    await page.goto("/o/acme/w/main/agents/daneel");
    await page.getByRole("tablist", { name: "Agent sections" }).getByRole("tab", { name: "Computer" }).click();
    await expect(page).toHaveURL(/tab=files/);
    const pages = page.getByRole("tablist", { name: "Computer pages" }).getByRole("tab");
    await expect(pages.first()).toHaveText("Files");
    await expect(pages.last()).toHaveText("Details");
    await expect(page.getByTestId("computer-state")).toBeVisible();
    await page.getByRole("tablist", { name: "Computer pages" }).getByRole("tab", { name: "Details" }).click();
    await expect(page).toHaveURL(/tab=details/);
    await expect(page.getByTestId("computer-state")).toBeVisible();
    await expect(page.getByTestId("computer-facts")).toBeVisible();
    // (P5-REFINE-20 #11, rec 11) ?tab=computer opens on Files whenever Files exist, never on Details.
    await page.goto("/o/acme/w/main/agents/daneel?tab=computer");
    await expect(page.getByRole("tablist", { name: "Computer pages" }).getByRole("tab", { name: "Files", selected: true })).toBeVisible();
    await page.goto("/o/acme/w/main/agents/daneel?tab=terminal");
    await expect(page.getByRole("tab", { name: "Terminal", selected: true })).toBeVisible();
  });
});

// (P6-MEMLOCK, C-1150; P5-MEMORY-2) The Memory page's lock icon in the list, Lock in the reading view, the Locked switch
// in the editor (its own PUT, not Save), and no horizontal scroll with a locked row at 390 px. The API is mocked.

/** The shared mock plus one memory and its idempotent `PUT …/locked`, which remembers its state. */
async function mockOneMemory(page: import("@playwright/test").Page) {
  await mockAgent(page);
  await mockMemories(page, [memory({ key: "bobs-tea", title: "Bob's tea", content: "Bob prefers green tea in the morning." })]);
}

test.describe("locked memories", () => {
  test.use({ viewport: { width: 1280, height: 900 } });

  test("the lock is in the list; the button and the switch lock and unlock on their own", async ({ page }) => {
    const errors: string[] = [];
    page.on("pageerror", (e) => errors.push(e.message));
    await mockOneMemory(page);
    await page.goto("/o/acme/w/main/agents/daneel?tab=memory");
    // Unlocked: no lock anywhere in the list.
    const list = page.getByRole("list", { name: "Memories" });
    await expect(list.getByText("Bob's tea")).toBeVisible();
    await expect(list.getByText("Locked")).toHaveCount(0);
    await page.getByRole("button", { name: "Lock", exact: true }).click();
    await expect(list.getByText("Locked")).toHaveCount(1);
    await expect(page.getByTestId("memory-meta")).toContainText("Locked by Ada Lovelace on ");
    await page.getByRole("button", { name: "Edit" }).click();
    const sw = page.getByRole("switch", { name: "Locked" });
    await expect(sw).toBeChecked();
    await expect(page.getByText(/Locked by Ada Lovelace on /)).toBeVisible();
    // Back off: the lock is gone again.
    await sw.click();
    await expect(sw).not.toBeChecked();
    await expect(list.getByText("Locked")).toHaveCount(0);
    expect(errors).toEqual([]);
  });
});

test.describe("locked memories at 390 px", () => {
  test.use({ viewport: { width: 390, height: 800 } });

  test("a locked row does not scroll sideways", async ({ page }) => {
    await mockOneMemory(page);
    await page.goto("/o/acme/w/main/agents/daneel?tab=memory");
    await page.getByText("Bob's tea").click();
    await page.getByRole("button", { name: "Lock", exact: true }).click();
    await expect(page.getByRole("button", { name: "Unlock", exact: true })).toBeVisible();
    await page.getByRole("button", { name: "Memory", exact: true }).click();
    await expect(page.getByRole("list", { name: "Memories" }).getByText("Locked")).toHaveCount(1);
    expect(await overflow(page), "the page scrolls sideways").toBeLessThanOrEqual(0);
  });
});
