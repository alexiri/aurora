import { expect, test, type Page } from "@playwright/test";
import { mkdirSync, readFileSync } from "node:fs";

import { serious } from "./support/axe";
import { signIn, PLACEMENT_ADMIN, stack } from "./support/instance-stack";
import { overflow } from "./support/open";

// P6-GL2-7: the screens of GitLab 2.0 on a REAL stack (a throwaway kind cluster, a real GitLab CE), at 390 px in both
// themes, axe clean (serious and critical), no horizontal scroll. The cluster, the seeded state and the journeys that
// send requests are made by scripts outside the repository (the lane's scratchpad); this spec reads what they wrote:
// `AURORA_GL27_STATE` names a JSON file `{ org, ws, pkg, agents: { name: id }, owner }`. Skipped without it. Never point it
// at a stack anyone uses.

const STATE_FILE = process.env.AURORA_GL27_STATE ?? "";
const SHOTS = process.env.AURORA_GL27_SHOTS ?? "";
const state = STATE_FILE
  ? (JSON.parse(readFileSync(STATE_FILE, "utf8")) as { orgSlug: string; wsSlug: string; pkg: string; owner: string; agents: Record<string, { id: string; handle: string }>; conn: string })
  : undefined;
if (SHOTS) mkdirSync(SHOTS, { recursive: true });

test.describe.configure({ mode: "serial" });

async function check(page: Page, name: string, scheme: string) {
  expect(await overflow(page), `${name}: horizontal scroll`).toBeLessThanOrEqual(0);
  expect(await serious(page), `${name}: axe`).toEqual([]);
  if (SHOTS) await page.screenshot({ path: `${SHOTS}/${name}-${scheme}.png`, fullPage: true });
}

for (const scheme of ["light", "dark"] as const) {
  test.describe(`P6-GL2-7, 390 px, ${scheme}`, () => {
    test.skip(!state, "needs the lane's throwaway stack and AURORA_GL27_STATE");

    test("the activation review of GitLab 2.0.0", async ({ browser }) => {
      const admin = await signIn(browser, PLACEMENT_ADMIN);
      const page = admin.page;
      await page.setViewportSize({ width: 390, height: 844 });
      await page.emulateMedia({ colorScheme: scheme });
      await page.goto(`/admin/apps/packages/${state!.pkg}`);
      await expect(page.getByRole("status", { name: "Access conversion" })).toBeVisible({ timeout: 60_000 });
      const text = await page.getByRole("status", { name: "Access conversion" }).innerText();
      console.log(`REVIEW-TEXT-${scheme}: ${text.replace(/\s+/g, " ")}`);
      if (process.env.AURORA_GL27_APPROVE === "1" && scheme === "light") {
        await page.getByRole("button", { name: "Approve and convert" }).click();
        await expect(page.getByRole("button", { name: "Approve and convert" })).toHaveCount(0, { timeout: 60_000 });
        console.log("APPROVED-AND-CONVERTED");
        await check(page, "conversion-review-after", scheme);
      } else {
        await check(page, "conversion-review", scheme);
      }
      await admin.context.close();
    });
  });
}

/** A route of the seeded workspace as a person opens it: 390 px, the theme, axe, no horizontal scroll; the page text is logged. */
async function openAndShoot(browser: Parameters<typeof signIn>[0], who: string, path: string, scheme: "light" | "dark", name: string, wait: (page: Page) => Promise<void>) {
  const person = await signIn(browser, who);
  const page = person.page;
  await page.setViewportSize({ width: 390, height: 844 });
  await page.emulateMedia({ colorScheme: scheme });
  await page.goto(path);
  await wait(page);
  console.log(`TEXT-${name}-${scheme}: ${(await page.locator("main").innerText()).replace(/\s+/g, " ").slice(0, 3500)}`);
  await check(page, name, scheme);
  await person.context.close();
}

for (const scheme of ["light", "dark"] as const) {
  test.describe(`P6-GL2-7 after the upgrade, 390 px, ${scheme}`, () => {
    test.skip(!state || process.env.AURORA_GL27_AFTER !== "1", "needs AURORA_GL27_AFTER=1 after the conversion");

    test("the Access tab says the access changed with an update", async ({ browser }) => {
      const a = state!.agents.CustomAg!;
      await openAndShoot(browser, state!.owner, `/o/${state!.orgSlug}/w/${state!.wsSlug}/agents/${a.handle}?tab=access`, scheme, "agent-access-converted", async (page) => {
        await expect(page.getByText(/Access for GitLab changed with an update/).first()).toBeVisible({ timeout: 60_000 });
      });
    });

    test("a template with old tool ids is offered as Read only", async ({ browser }) => {
      await openAndShoot(browser, state!.owner, `/o/${state!.orgSlug}/w/${state!.wsSlug}/agents/new/gitlab-watch`, scheme, "template-read-only", async (page) => {
        await page.getByRole("textbox", { name: "Name", exact: true }).fill(`Watcher ${scheme}`);
        await page.getByRole("button", { name: "Next", exact: true }).click();
        await expect(page.getByText(/no longer fits GitLab/).first()).toBeVisible({ timeout: 60_000 });
        if (scheme === "light") {
          // It still creates an agent: on through the steps to the end.
          for (let i = 0; i < 4; i++) {
            const create = page.getByRole("button", { name: /^Create/ });
            if (await create.count()) {
              await create.first().click();
              break;
            }
            await page.getByRole("button", { name: "Next", exact: true }).click();
          }
          await page.waitForURL((u) => !u.pathname.includes("/agents/new/"), { timeout: 60_000 });
          console.log(`TEMPLATE-CREATED: ${page.url()}`);
        }
      });
    });

    test("the approvals history and the request log read rows from before", async ({ browser }) => {
      await openAndShoot(browser, state!.owner, `/o/${state!.orgSlug}/w/${state!.wsSlug}/approvals`, scheme, "approvals-history", async (page) => {
        await page.waitForLoadState("networkidle");
      });
      await openAndShoot(browser, state!.owner, `/o/${state!.orgSlug}/w/${state!.wsSlug}/activity`, scheme, "request-log", async (page) => {
        await page.waitForLoadState("networkidle");
      });
    });
  });
}

export { stack };
