import { expect, test, type Page } from "@playwright/test";

import { ACCESS_SCREENS, openAccess } from "./support/access";
import { serious } from "./support/axe";
import { EVAL_SCREENS, openEvals } from "./support/evals";
import { id, mockApi, now, ROUTES } from "./support/mock-api";
import { CONNECTOR_SCREENS, openConnectorScreen } from "./support/connectors";
import { CANVAS, openRoute, overflow, resize, type Scheme } from "./support/open";

// P2-UI stage 4 (docs/18 §Dashboard visual design): on every dashboard route, in both themes, the page takes the
// theme's canvas colour, has zero serious or critical axe violations (colour contrast included; no rule is disabled and
// nothing is excluded) and has no horizontal page scroll at 390 px. One visit per route and theme: a light visit loads at
// 390 px (so a first render on a phone is seen) and widens to 1280 px; a dark one loads at 1280 px and narrows. The API is mocked with the real built-in packages (e2e/support/mock-api.ts).

// The routes that axe also checks at 390 px: the pages named in docs/18 (Overview, Approvals, the agent Chat tab, an org
// page, sign-in), (FIX-123, FIX-149) the Connect dialog's chooser and (P5-IA-1) the topic pages' frames of each level.
const NARROW_AXE = [
  "ws-overview", "ws-approvals", "ws-agent", "org-workspaces", "sign-in", "ws-app-connect", "ws-connect-journey", "ws-connect-journey-apps", "ws-connect-journey-agent",
  "ws-app-setup", "org-app-setup", "ws-apps-accounts", "ws-internet-access", "ws-people", "ws-settings-general",
  "org-apps-accounts", "org-people-members", "org-ai-models", "org-internet-access", "org-settings-general",
  "admin-overview", "admin-people-users", "admin-platform-runners", "admin-apps-apps",
  // The administration settings screens: the index, AI endpoints, sign-in, email, terminal, Limits, What agents may do
  // (its four tabs) and Data > Retention.
  "admin-settings", "admin-ai-models", "admin-people-sign-in", "admin-platform-email", "admin-settings-terminal", "admin-platform-limits",
  "admin-agent-policy-internet-access", "admin-agent-policy-ai-keys", "admin-agent-policy-byo", "admin-agent-policy-defaults", "admin-data-retention",
];

const canvas = (page: Page) => page.evaluate(() => getComputedStyle(document.body).backgroundColor);

/** A screen reached by clicking: canvas, axe and sideways scrolling at 1280 px, then axe and scrolling at 390 px. */
async function checkScreen(page: Page, scheme: Scheme, label: string, extra?: () => Promise<void>) {
  expect(await canvas(page), `${label} canvas`).toBe(CANVAS[scheme]);
  for (const width of [1280, 390]) {
    await resize(page, width, 900);
    expect(await overflow(page), `${label} @${width} overflows horizontally`).toBeLessThanOrEqual(0);
    expect(await serious(page), `${label} @${width}: axe`).toEqual([]);
    await extra?.();
  }
}

for (const scheme of ["light", "dark"] as const) {
  test.describe(`${scheme} theme, every route`, () => {
    const widths = scheme === "light" ? [390, 1280] : [1280, 390];
    test.use({ viewport: { width: widths[0]!, height: 800 } });
    for (const r of ROUTES) {
      test(`${r.name}: themed, accessible, no horizontal page scroll at 390 px`, async ({ page }) => {
        const errors = await openRoute(page, r.path, scheme);
        expect(await canvas(page), `${r.path} canvas`).toBe(CANVAS[scheme]);
        for (const [i, width] of widths.entries()) {
          if (i > 0) await resize(page, width);
          if (width === 390) expect(await overflow(page), `${r.path} overflows horizontally`).toBeLessThanOrEqual(0);
          if (width === 1280 || NARROW_AXE.includes(r.name)) expect(await serious(page), `${r.path} @${width}: axe`).toEqual([]);
        }
        expect(errors, `${r.path} threw`).toEqual([]);
      });
    }
  });

  test.describe(`${scheme} theme, screens inside a page`, () => {
    test.use({ viewport: { width: 1280, height: 900 } });

    // P4-MCON-3: every in-page screen of Admin → Connectors (list, add flow, detail, self-hosted).
    for (const s of CONNECTOR_SCREENS) {
      test(`connector ${s}: themed, accessible, no horizontal page scroll`, async ({ page }) => {
        await openConnectorScreen(page, s, scheme);
        await checkScreen(page, scheme, s);
      });
    }

    // FIX-022: the agent Access tab and the grant editor open (custom, and custom-only with block_untooled).
    for (const s of ACCESS_SCREENS) {
      test(`agent Access tab ${s}: themed, accessible, no horizontal page scroll`, async ({ page }) => {
        await openAccess(page, s, scheme);
        await checkScreen(page, scheme, s, async () => {
          if (s === "list") return;
          // The table is inside the account's row (P5-UX-10); nothing in it may be wider than the table.
          const table = page.getByRole("region", { name: /^What Daneel can do in / });
          expect(await table.evaluate((el) => el.scrollWidth - el.clientWidth), `${s} table overflows`).toBeLessThanOrEqual(0);
        });
      });
    }

    // P4-EVAL-4: the agent's Evals page, a run's page and the two dialogs.
    for (const s of EVAL_SCREENS) {
      test(`agent Evals ${s}: themed, accessible, no horizontal page scroll`, async ({ page }) => {
        await openEvals(page, s, scheme);
        await checkScreen(page, scheme, s);
      });
    }
  });
}

// FIX-029 (C-615): the Computer tab's failed notice with **Retry now** and the **Start log**
// section; Admin › Runners' **Start diagnostics** drawer.
test.describe("FIX-029 retry and start-log screens", () => {
  test.use({ viewport: { width: 1280, height: 900 } });
  for (const scheme of ["light", "dark"] as const) {
    test(`agent Computer tab with a failed start (${scheme})`, async ({ page }) => {
        await mockApi(page, {
          "/v1/agents/.*/sandbox": {
            agent_id: "00000000-0000-4000-8000-000000000011", state: "failed",
            boot_id: "00000000-0000-4000-8000-000000000001", runner_id: null, image: "aurora/agent:latest",
            started_at: null, keep_awake_reasons: [], failure_code: "pod_failed",
            failure_message: "the pod crashed before the supervisor connected", start_attempt: null,
            retryable: true,
            start_log: [
              { ts: now, kind: "phase", phase: "failed", detail: "the pod crashed before the supervisor connected" },
              { ts: now, kind: "phase", phase: "pulling", detail: "pulling aurora/agent:latest" },
              { ts: now, kind: "note", phase: "retry", detail: "Start retried by Ada Lovelace after pod_failed." },
            ],
            processes: [], ports: [], restart_to_update: false,
          },
          "/v1/agents/.*/start-failures": {
            items: [
              { id: id(901), sandbox_id: id(910), agent_id: id(11), code: "pod_failed", message: "the pod crashed before the supervisor connected", phase: "failed", events: [], elapsed_secs: 12, created_at: now },
            ],
          },
          "/v1/agents/.*/sandbox/retry": { status: 409, body: { error: { code: "sandbox_not_failed", message: "not failed" } } },
        });
        await page.emulateMedia({ colorScheme: scheme });
        // (P5-REFINE-20 #11) `?tab=computer` opens on Files now; the start log is on Details.
        await page.goto("/o/acme/w/main/agents/daneel?tab=details");
        // (P5-POLISH-6) The engine's details are collapsed under Technical details.
        await page.getByText("Technical details").click();
        await expect(page.getByRole("heading", { name: "Start log" })).toBeVisible();
        expect(await canvas(page)).toBe(CANVAS[scheme]);
        await expect(page.getByRole("button", { name: "Try again" })).toBeVisible();
        for (const width of [1280, 390]) {
          await resize(page, width, 900);
          expect(await overflow(page), `Computer tab @${width} overflows horizontally`).toBeLessThanOrEqual(0);
        }
      });
  }

  test("admin runners: the Start diagnostics drawer and the start times at 390 px", async ({ page }) => {
    await mockApi(page, {
      "/v1/admin/runners": {
        items: [
          { id: id(21), name: "runner-a", installation_fingerprint: "abcdef0123456789", backend: "kubernetes", capabilities: null, last_registered_at: now, created_at: now, live_replicas: 1, sandboxes: 2, running_sandboxes: 1, max_sandboxes: 4, replicas: [] },
        ],
      },
      "/v1/admin/runners/.*/start-times": {
        window_hours: 24, starts: 41, ready: 39, failed: 1, stopped: 1,
        total: { count: 39, median_secs: 18, p95_secs: 52 },
        first_starts: { count: 3, median_secs: 41, p95_secs: 60 },
        later_starts: { count: 36, median_secs: 17, p95_secs: 33 },
        phases: [
          { phase: "claimed", count: 39, median_secs: 0.4, p95_secs: 2 },
          { phase: "creating", count: 39, median_secs: 9, p95_secs: 30 },
          { phase: "waiting_supervisor", count: 39, median_secs: 4, p95_secs: 9 },
        ],
      },
      "/v1/admin/runners/.*/start-failures": {
        items: [
          { id: id(901), sandbox_id: id(910), agent_id: id(11), runner_id: id(21), code: "pod_failed", message: "the pod crashed before the supervisor connected", phase: "failed", events: [], elapsed_secs: 12, created_at: now },
        ],
      },
      "/v1/admin/agents/.*/start-failures": {
        items: [
          { id: id(902), sandbox_id: id(910), agent_id: id(11), runner_id: id(21), code: "pod_failed", message: "the pod crashed before the supervisor connected", phase: "failed", events: [], elapsed_secs: 12, created_at: now },
          { id: id(903), sandbox_id: id(911), agent_id: id(11), runner_id: null, code: "supervisor_unreachable", message: "no hello within 60 s", phase: "booting", events: [], elapsed_secs: 64, created_at: now },
        ],
      },
    });
    await page.setViewportSize({ width: 1280, height: 900 });
    await page.goto("/admin/runners");
    await expect(page.getByRole("heading", { name: "runner-a" })).toBeVisible();
    await page.getByRole("button", { name: "Start failures" }).click();
    await page.getByText(id(11)).first().click();
    const dlg = page.getByRole("dialog");
    await expect(dlg).toBeVisible();
    // The start times line and table fit a phone without scrolling the page sideways.
    await page.keyboard.press("Escape");
    await page.setViewportSize({ width: 390, height: 844 });
    await expect(page.getByText("Starts, last 24 hours: 41. Half were ready in 18 s, 95% in 52 s.")).toBeVisible();
    await page.getByRole("button", { name: "Start times" }).click();
    await expect(page.getByRole("table", { name: "Start times" })).toBeVisible();
    expect(await page.evaluate(() => document.documentElement.scrollWidth)).toBeLessThanOrEqual(390);
  });
});

test.describe("sidebar background", () => {
  test.use({ viewport: { width: 1280, height: 720 } });

  // P2-UI-3b's full-page screenshots showed the sidebar background ending partway down. Check it with
  // real scrolling: the sticky sidebar must keep covering the whole viewport on a page taller than it.
  test("covers the viewport height while a long page scrolls", async ({ page }) => {
    await openRoute(page, "/o/acme/storage", "light");
    await page.evaluate(() => {
      const filler = document.createElement("div");
      filler.className = "h-[3000px]";
      document.querySelector("main")!.appendChild(filler);
    });
    for (const y of [0, 900, 2500]) {
      await page.evaluate((top) => window.scrollTo(0, top), y);
      const box = await page.getByRole("complementary", { name: "Sidebar" }).evaluate((el) => {
        const r = el.getBoundingClientRect();
        return { top: r.top, bottom: r.bottom, vh: window.innerHeight, bg: getComputedStyle(el).backgroundColor };
      });
      expect(box.top, `scrollY ${y}`).toBeCloseTo(0, 0);
      expect(box.bottom, `scrollY ${y}`).toBeGreaterThanOrEqual(box.vh - 1);
      expect(box.bg).not.toBe("rgba(0, 0, 0, 0)");
    }
  });
});
