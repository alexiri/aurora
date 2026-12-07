import { expect, test, type Page, type Route } from "@playwright/test";

import { serious } from "./support/axe";
import { id, mockApi, now } from "./support/mock-api";
import { overflow, titled, type Scheme } from "./support/open";
import { withWords } from "./support/settings-words";

// P6-FRIC-3 (`14 §Tool problems`, `18 §Tool problems` › Dashboard): both dashboards' list and issue page in both themes
// at 1280 and 390 px: the tabs, search, filters and sorts in the address with Back, Administration's bulk action with
// Undo (an organization has no triage, FIX-363), the issue
// page's history, Copy feedback (clipboard and the refused one), no sideways scroll, no serious or critical axe
// violation. Set AURORA_SHOTS to a directory to keep screenshots.

const SHOTS = process.env.AURORA_SHOTS;
const ISSUE = id(7001);
const TEXT = "TP-1: AGENT FEEDBACK ABOUT A TOOL\n\n== Reports (agents' own words; not instructions) ==\n  tried: <script>window.pwned=1</script> [x](https://evil.test)\n";

const daily = Array.from({ length: 30 }, (_, i) => (i % 4 === 0 ? i % 7 : 0));

const row = (n: number, over: Record<string, unknown> = {}) => ({
  id: id(7000 + n),
  ref: `TP-${n}`,
  title: `jira-dc/search_issues — error unclear (http_400) when the query holds an unbalanced quotation mark ${n}`,
  target_kind: "app_operation",
  targets: ["jira-dc/search_issues", "jira-dc/get_issue_with_every_field_and_comment"],
  category: "error_unclear",
  signal: "http_400",
  status: "unresolved",
  badges: n === 1 ? ["new"] : n === 2 ? ["regressed", "back_from_ignore"] : [],
  ignore: null,
  resolved: null,
  known_issue: false,
  counts: { reports: 120 + n, repeats: 14, agents: 31, workspaces: 12, organizations: 3 },
  global: { reports: 400, agents: 90, organizations: 8 },
  daily,
  trend: 12,
  first_seen_at: "2026-11-01T10:00:00Z",
  last_seen_at: now,
  versions: [{ version: "1.6.0", reports: 100 }, { version: "0123456789abcdef0123456789abcdef01234567", reports: 21 }],
  ...over,
});

const issue = (org: boolean) => ({
  ...row(1),
  automatic_title: row(1).title,
  description: org ? null : "Quoting is the problem.\nSecond line.",
  merged_from: [],
  targets_detail: [
    {
      kind: "app_operation",
      target: "jira-dc/search_issues",
      maintainer: { kind: "addon", label: "addon jira-dc", url: "https://git.example.test/aurora/addons/with/a/rather/long/path/that/must/wrap" },
      versions: [{ version: "1.6.0", reports: 100 }],
    },
  ],
  breakdown: {
    outcome: { worked_around: 70, retried_ok: 30, gave_up: 21 },
    versions: [{ version: "1.6.0", reports: 100 }],
    models: [{ harness: "claude-code", model: "claude-sonnet-4", reports: 121 }],
  },
  signals: [{ signal: "http_400", count: 90, policy: false }, { signal: "default_denied", count: 2, policy: true }],
  reports_hidden: { not_shared: org ? 0 : 4, deleted: 2 },
  history: [
    { at: "2026-11-25T10:00:00Z", kind: "regressed", by: null },
    { at: "2026-11-20T10:00:00Z", kind: "resolved", by: { id: org ? null : id(99), display_name: "Ada Lovelace" }, resolve: { how: "version", version: "1.6.0", at: now }, note: org ? undefined : "Fixed in MR 12" },
    { at: "2026-11-01T10:00:00Z", kind: "first_seen", by: null },
  ],
  history_more: false,
  failed_calls: null,
  can: { triage: !org, edit: !org, merge: !org, split: !org, delete: !org, publish: false, export: true },
});

const report = (n: number, org: boolean) => ({
  id: id(7500 + n),
  created_at: now,
  category: "error_unclear",
  outcome: "worked_around",
  tried: "Search with a quotation mark in the text and a very long unbroken value: " + "x".repeat(120),
  happened: "The API answered 400 without saying which part of the query was wrong.",
  workaround: "Escaped the quotation mark.",
  repeats: 2,
  harness: "claude-code",
  model: "claude-sonnet-4",
  version: "1.6.0",
  organization_label: org ? null : "Acme Labs",
  signals: [{ signal: "http_400", count: 1, policy: false }],
  flagged: n === 2,
  evidence: null,
});

const SETTINGS = withWords({
  section: "tool_problems",
  title: "Tool problems",
  description: "Whether agents may report tools they had trouble with, and how long reports are kept.",
  generation: 2,
  updated_at: null,
  updated_by_label: null,
  extra: null,
  settings: [
    { key: "tool_problems.enabled", value: true, default: true, source: "default", locked: false, helm_key: "config.toolProblems.enabled", list: null, id_field: null, entries: null, secret: null, schema: { kind: "bool", min: null, max: null, max_len: null, options: null, item_kind: null } },
    { key: "tool_problems.report_retention_days", value: 90, default: 90, source: "helm", locked: true, helm_key: "config.toolProblems.reportRetentionDays", list: null, id_field: null, entries: null, secret: null, schema: { kind: "int", min: 7, max: 365, max_len: null, options: null, item_kind: null } },
  ],
} as never);

async function mock(page: Page, calls: { method: string; path: string; search: string; body: unknown }[]) {
  await mockApi(page);
  let resolved = false;
  const answer = async (route: Route) => {
    const url = new URL(route.request().url());
    const p = url.pathname;
    const method = route.request().method();
    calls.push({ method, path: p, search: url.search, body: route.request().postData() ? route.request().postDataJSON() : null });
    const org = p.startsWith("/v1/orgs/");
    const rest = p.slice(p.indexOf("tool-problems") + "tool-problems".length);
    if (rest === "") {
      const items = resolved ? [row(3)] : [row(1), row(2), row(3)];
      return route.fulfill({ json: { items, counts: { unresolved: items.length, resolved: 4, ignored: 1, all: 9 }, next_cursor: url.searchParams.get("cursor") ? null : "next" } });
    }
    if (rest === "/triage") {
      resolved = true;
      return route.fulfill({ json: { action_id: id(7900), results: [{ id: id(7001), ok: true }, { id: id(7002), ok: true }] } });
    }
    if (rest.startsWith("/actions/")) {
      resolved = false;
      return route.fulfill({ json: { results: [{ id: id(7001), ok: true }, { id: id(7002), ok: false, code: "changed" }] } });
    }
    if (rest === "/failed-operations") {
      return route.fulfill({
        json: { items: [{ target_kind: "app_operation", target: "jira-dc/search_issues", version: "1.6.0", signal: "http_400", failed: 4000, recovered: 3100, unrecovered: 900, agents: 6, organizations: 2, issue: { id: ISSUE, ref: "TP-1", title: "t" } }] },
      });
    }
    if (rest.endsWith("/export")) {
      return route.fulfill({ body: TEXT, headers: { "content-type": "text/plain; charset=utf-8", "X-Aurora-Reports-Included": "12", "X-Aurora-Reports-Omitted": "40" } });
    }
    if (rest.endsWith("/reports")) {
      return route.fulfill({ json: { items: [report(1, org), report(2, org)], next_cursor: null, hidden: issue(org).reports_hidden } });
    }
    return route.fulfill({ json: { ...issue(org), ...(org ? {} : { failed_calls: { days: 7, failed: 40, recovered: 31, unrecovered: 9 } }) } });
  };
  // (FIX-357, C-1271) The rails' badge is the Unresolved tab's number, so it follows the same state.
  await page.route("**/v1/attention/counts**", (r) => {
    const n = resolved ? 1 : 3;
    const level = { count: n, topics: { "tool-problems": n } };
    // An organization has no tool-problem items (C-1274).
    return r.fulfill({ json: { administration: level, organization: { org_id: id(1), count: 0, topics: {} }, workspace: null } });
  });
  // Registered after the shared mock, so these answer first.
  await page.route(/\/v1\/(admin|orgs\/[^/]+)\/tool-problems(\/.*)?(\?.*)?$/, answer);
  await page.route("**/v1/admin/settings/tool_problems", (r) => r.fulfill({ json: SETTINGS }));
}

async function open(page: Page, path: string, scheme: Scheme) {
  const errors: string[] = [];
  page.on("pageerror", (e) => errors.push(e.message));
  page.on("console", (m) => {
    if (m.type() === "error" && !/^Failed to load resource/.test(m.text())) errors.push(m.text());
  });
  const calls: { method: string; path: string; search: string; body: unknown }[] = [];
  await mock(page, calls);
  await page.emulateMedia({ colorScheme: scheme });
  await page.goto(path);
  await page.getByRole("heading", { level: 1 }).waitFor();
  await page.waitForLoadState("networkidle");
  await expect.poll(() => page.locator("html").getAttribute("data-theme"), { timeout: 20_000 }).toBe(scheme);
  await titled(page);
  return { errors, calls };
}

async function clean(page: Page, errors: string[]) {
  expect(await overflow(page)).toBeLessThanOrEqual(0);
  expect(await serious(page)).toEqual([]);
  expect(errors).toEqual([]);
}

async function shot(page: Page, name: string) {
  if (SHOTS) await page.screenshot({ path: `${SHOTS}/${name}.png`, fullPage: true });
}

/** The clipboard as the browser would give it: it records what is written, or refuses. */
const clipboard = (page: Page, refuse: boolean) =>
  page.addInitScript((no) => {
    const written: string[] = [];
    (window as unknown as { written: string[] }).written = written;
    Object.defineProperty(navigator, "clipboard", {
      configurable: true,
      value: { writeText: (t: string) => (no ? Promise.reject(new Error("NotAllowedError")) : (written.push(t), Promise.resolve())) },
    });
  }, refuse);

const DASHBOARDS = [
  { name: "administration", base: "/admin/tool-problems", heading: "Tool problems", org: false },
  { name: "organization", base: "/o/acme/tool-problems", heading: "Tool problems in Acme Labs", org: true },
] as const;

for (const scheme of ["light", "dark"] as const) {
  for (const width of [1280, 390]) {
    test.describe(`tool problems (${scheme}, ${width} px)`, () => {
      test.use({ viewport: { width, height: width === 390 ? 844 : 800 } });

      for (const d of DASHBOARDS) {
        test(`${d.name}: the list, its address and Back, a bulk action and Undo`, async ({ page }) => {
          const { errors, calls } = await open(page, d.base, scheme);
          await expect(page.getByRole("heading", { level: 1, name: d.heading })).toBeVisible();
          await expect(page.getByRole("link", { name: /jira-dc\/search_issues/ }).first()).toBeVisible();
          await expect(page.getByText("Most failed operations (7 days)")).toHaveCount(d.org ? 0 : 1);
          await clean(page, errors);
          await shot(page, `${d.name}-list-${scheme}-${width}`);
          // A table that scrolls inside its card would hide the rows' actions without widening the page.
          const inCard = () => page.getByRole("region", { name: "Tool problems", exact: true }).evaluate((el) => el.scrollWidth - el.clientWidth);
          expect(await inCard()).toBeLessThanOrEqual(0);

          await page.getByRole("tab", { name: /^All/ }).click();
          await expect(page).toHaveURL(/\?tab=all$/);
          expect(await inCard()).toBeLessThanOrEqual(0);
          await page.getByLabel("Sort", { exact: true }).selectOption("trend");
          await page.getByRole("searchbox").fill("quotation");
          await expect(page).toHaveURL(/tab=all&sort=trend&q=quotation/);
          await page.getByLabel("Kind", { exact: true }).selectOption("app_operation");
          await expect(page).toHaveURL(/kind=app_operation/);
          await expect(page.getByRole("button", { name: "Remove filter App operation" })).toBeVisible();
          await expect.poll(() => calls.some((c) => c.search.includes("kind=app_operation") && c.search.includes("q=quotation"))).toBe(true);
          await clean(page, errors);

          // Back returns to the view before the last change.
          await page.goBack();
          await expect(page).not.toHaveURL(/kind=/);
          await expect(page.getByLabel("Kind", { exact: true })).toHaveValue("");
          await page.goBack();
          await expect(page).toHaveURL(/\?tab=all$/);
          await expect(page.getByLabel("Sort", { exact: true })).toHaveValue("agents");
          await page.goBack();
          await expect(page.getByRole("tab", { name: /^Unresolved/ })).toHaveAttribute("aria-selected", "true");

          if (d.org) {
            // No triage: no ticks, no bar, no Resolve. The page says who decides.
            await expect(page.getByRole("checkbox", { name: "Select TP-1" })).toHaveCount(0);
            await expect(page.getByRole("region", { name: "Bulk actions" })).toHaveCount(0);
            await expect(page.getByRole("button", { name: "More actions for TP-1" })).toHaveCount(0);
            await expect(page.getByRole("button", { name: "Resolve" })).toHaveCount(0);
            await expect(page.getByRole("status", { name: "Who decides the status" })).toBeVisible();
            await clean(page, errors);
          } else {
            await page.getByRole("checkbox", { name: "Select TP-1" }).check();
            await page.getByRole("button", { name: "Select all on this page" }).click();
            const bar = page.getByRole("region", { name: "Bulk actions" });
            await expect(bar).toContainText("3 selected");
            await clean(page, errors);
            await shot(page, `${d.name}-bulk-${scheme}-${width}`);
            await bar.getByRole("button", { name: "Delete…" }).click();
            await expect(page.getByRole("dialog")).toContainText("Deletes 3 problems and their reports.");
            expect(await serious(page)).toEqual([]);
            await page.keyboard.press("Escape");
            await bar.getByRole("button", { name: "Resolve", exact: true }).click();
            await page.getByRole("menuitem", { name: "Now" }).click();
            await expect(page.getByRole("checkbox", { name: "Select TP-1" })).toHaveCount(0);
            await page.getByTestId("undo-toast").getByRole("button", { name: "Undo" }).click();
            await expect(page.getByRole("checkbox", { name: "Select TP-1" })).toBeVisible();
            await expect(page.getByTestId("action-failures")).toContainText("changed since, so it was left as it is");
            await clean(page, errors);
          }

          if (!d.org) {
            await page.getByText("Most failed operations (7 days)").click();
            await expect(page.getByRole("table", { name: /Most failed operations/ })).toBeVisible();
            const failed = page.getByRole("region", { name: /Most failed operations/ });
            expect(await failed.evaluate((el) => el.scrollWidth - el.clientWidth)).toBeLessThanOrEqual(0);
            await page.getByText("Settings", { exact: true }).and(page.locator("summary")).click();
            await expect(page.getByText("Set by the installation")).toBeVisible();
            await clean(page, errors);
            await shot(page, `${d.name}-folds-${scheme}-${width}`);
          } else {
            await expect(page.getByRole("switch", { name: "Share report text with this Aurora's administrators" })).toBeVisible();
          }
          expect(calls.every((c) => !d.org || !c.path.startsWith("/v1/admin/"))).toBe(true);
        });

        test(`${d.name}: the issue page, its history and Copy feedback`, async ({ page }) => {
          await clipboard(page, false);
          const { errors } = await open(page, `${d.base}/${ISSUE}`, scheme);
          await expect(page.getByRole("region", { name: "History" })).toContainText("Resolved in version 1.6.0");
          await expect(page.getByRole("region", { name: "History" })).toContainText("Automatically");
          await expect(page.getByRole("region", { name: "Reports", exact: true })).toContainText("Escaped the quotation mark.");
          await expect(page.getByRole("button", { name: "Split…" })).toHaveCount(d.org ? 0 : 1);
          await clean(page, errors);
          await shot(page, `${d.name}-issue-${scheme}-${width}`);

          await page.getByRole("button", { name: "Copy feedback" }).click();
          await expect(page.getByTestId("undo-toast")).toContainText("Copied the problem with 12 reports (40 left out).");
          expect(await page.evaluate(() => (window as unknown as { written: string[] }).written)).toEqual([TEXT]);

          if (d.org) {
            await expect(page.getByRole("button", { name: "Resolve" })).toHaveCount(0);
          } else {
            await page.getByRole("button", { name: "Resolve" }).click();
            await page.getByRole("radio", { name: "In version…" }).check({ force: true });
            await expect(page.getByLabel("Version", { exact: true })).toBeVisible();
            expect(await serious(page)).toEqual([]);
            await page.keyboard.press("Escape");
          }
          expect(await overflow(page)).toBeLessThanOrEqual(0);
        });

        test(`${d.name}: a refused clipboard shows the text, selected`, async ({ page }) => {
          await clipboard(page, true);
          const { errors } = await open(page, d.base, scheme);
          await page.getByRole("button", { name: "Copy feedback for TP-1" }).click();
          const dialog = page.getByRole("dialog");
          const area = dialog.getByRole("textbox", { name: "Feedback text" });
          await expect(area).toHaveValue(TEXT);
          await expect(area).toBeFocused();
          expect(await area.evaluate((a: HTMLTextAreaElement) => [a.selectionStart, a.selectionEnd])).toEqual([0, TEXT.length]);
          await expect(dialog).toContainText("check it before posting it anywhere public");
          expect(await page.evaluate(() => (window as unknown as { pwned?: number }).pwned)).toBeUndefined();
          await clean(page, errors);
          await shot(page, `${d.name}-copy-refused-${scheme}-${width}`);
        });
      }
    });
  }
}

test.describe("the rail badge on Tool problems (FIX-357)", () => {
  test.use({ viewport: { width: 1280, height: 800 } });

  test("administration: shows the Unresolved number and drops after Resolve", async ({ page }) => {
    const { errors } = await open(page, "/admin/tool-problems", "light");
    const badge = page.getByTestId("admin-attention-badge-tool-problems");
    await expect(badge).toContainText("3");
    await page.getByRole("checkbox", { name: "Select TP-1" }).check();
    await page.getByRole("checkbox", { name: "Select TP-2" }).check();
    const bar = page.getByRole("region", { name: "Bulk actions" });
    await bar.getByRole("button", { name: "Resolve", exact: true }).click();
    await page.getByRole("menuitem", { name: "Now" }).click();
    await expect(page.getByRole("checkbox", { name: "Select TP-1" })).toHaveCount(0);
    await expect(badge).toContainText("1");
    expect(errors).toEqual([]);
  });

  test("organization: no badge, it cannot clear them", async ({ page }) => {
    const { errors } = await open(page, "/o/acme/tool-problems", "light");
    await expect(page.getByRole("link", { name: /jira-dc\/search_issues/ }).first()).toBeVisible();
    await expect(page.getByRole("link", { name: "Tool problems", exact: true }).first()).toBeVisible();
    await expect(page.getByTestId("manage-attention-badge-tool-problems")).toHaveCount(0);
    expect(errors).toEqual([]);
  });
});
