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

// The cards of a held request, as the person sees them. The journey script holds a request in the agent's sandbox
// (it waits up to 90 s), then runs this with AURORA_GL27_CARD=<name> and AURORA_GL27_DECIDE=<button name or empty>.
for (const scheme of ["light", "dark"] as const) {
  test.describe(`P6-GL2-7 a held request, 390 px, ${scheme}`, () => {
    test.skip(!state || !process.env.AURORA_GL27_CARD, "needs AURORA_GL27_CARD and a held request");

    test("the card of the held request", async ({ browser }) => {
      const card = process.env.AURORA_GL27_CARD!;
      const decide = scheme === "light" ? (process.env.AURORA_GL27_DECIDE ?? "") : "";
      const person = await signIn(browser, state!.owner);
      const page = person.page;
      await page.setViewportSize({ width: 390, height: 844 });
      await page.emulateMedia({ colorScheme: scheme });
      await page.goto(`/o/${state!.orgSlug}/w/${state!.wsSlug}/approvals`);
      await expect(page.getByRole("button", { name: /^(Allow|Approve|Block|Deny)/ }).first()).toBeVisible({ timeout: 60_000 });
      const buttons = await page.getByRole("button").allInnerTexts();
      console.log(`CARD-${card}-${scheme} BUTTONS: ${JSON.stringify(buttons.map((b) => b.replace(/\s+/g, " ").trim()).filter(Boolean))}`);
      console.log(`CARD-${card}-${scheme} TEXT: ${(await page.locator("main").innerText()).replace(/\s+/g, " ").slice(0, 2500)}`);
      await check(page, `card-${card}`, scheme);
      if (decide) {
        await page.getByRole("button", { name: decide, exact: true }).first().click();
        await page.waitForTimeout(3_000);
        console.log(`CARD-${card} DECIDED: ${decide}`);
      }
      await person.context.close();
    });
  });
}

// The role controls and an opened line of the access table, on the real stack.
for (const scheme of ["light", "dark"] as const) {
  test.describe(`P6-GL2-7 role controls, 390 px, ${scheme}`, () => {
    test.skip(!state || process.env.AURORA_GL27_ROLES !== "1", "needs AURORA_GL27_ROLES=1");

    test("role controls, then Custom with an opened line", async ({ browser }) => {
      const person = await signIn(browser, state!.owner);
      const page = person.page;
      await page.setViewportSize({ width: 390, height: 844 });
      await page.emulateMedia({ colorScheme: scheme });
      const a = state!.agents.CustomAg!;
      await page.goto(`/o/${state!.orgSlug}/w/${state!.wsSlug}/agents/${a.handle}?tab=access`);
      const row = page.getByRole("listitem", { name: "aurbot" }).first();
      const choice = row.getByRole("combobox", { name: /'s access to aurbot$/ });
      await expect(choice).toHaveValue("role:reviewer", { timeout: 60_000 });
      await expect(row.getByRole("combobox", { name: /when it changes something/ })).toHaveValue("ask");
      console.log(`ROLE-ROW-${scheme}: ${(await row.innerText()).replace(/\s+/g, " ").slice(0, 900)}`);
      await check(page, "role-controls-real", scheme);
      await choice.selectOption("__exactly");
      const table = row.getByRole("region", { name: /^What CustomAg can do in GitLab/ });
      await expect(table.getByLabel(/: what happens$/).first()).toBeVisible({ timeout: 30_000 });
      console.log(`TABLE-${scheme}: lines=${await table.getByLabel(/: what happens$/).count()} :: ${(await table.innerText()).replace(/\s+/g, " ").slice(0, 1400)}`);
      const fold = table.getByText("What it covers").first();
      await fold.click();
      const details = fold.locator("xpath=ancestor::details[1]");
      console.log(`OPENED-LINE-${scheme}: ${(await details.innerText()).replace(/\s+/g, " ").slice(0, 900)} | controls inside: ${await details.getByRole("combobox").count()}`);
      await check(page, "opened-line-real", scheme);
      await person.context.close();
    });
  });
}

// Journey 7: the organization's limit by role, set in the dialog; the agent's Access tab says who lowered it.
for (const scheme of ["light", "dark"] as const) {
  test.describe(`P6-GL2-7 limit by role, 390 px, ${scheme}`, () => {
    test.skip(!state || process.env.AURORA_GL27_LIMIT !== "1", "needs AURORA_GL27_LIMIT=1");

    test("the organization lowers the limit and the agent's Access tab says so", async ({ browser }) => {
      const person = await signIn(browser, state!.owner);
      const page = person.page;
      await page.setViewportSize({ width: 390, height: 844 });
      await page.emulateMedia({ colorScheme: scheme });
      if (scheme === "light") {
        await page.goto(`/o/${state!.orgSlug}/apps?tab=accounts`);
        const row = page.getByRole("listitem", { name: "aurbot" }).first();
        await row.getByRole("button", { name: /Change the limit of aurbot/ }).click();
        const dlg = page.getByRole("dialog", { name: /Limit for aurbot/ });
        await expect(dlg.getByRole("radio", { name: /^Contributor/ })).toBeVisible();
        await dlg.getByText("Contributor", { exact: true }).click();
        await expect(dlg).toContainText(/ParkAg/, { timeout: 30_000 });
        console.log(`LIMIT-DIALOG: ${(await dlg.innerText()).replace(/\s+/g, " ")}`);
        await check(page, "limit-dialog", scheme);
        await dlg.getByRole("button", { name: /^(Save|Lower|Apply)/ }).click();
        await expect(dlg).toBeHidden({ timeout: 30_000 });
      }
      const a = state!.agents.ParkAg!;
      await page.goto(`/o/${state!.orgSlug}/w/${state!.wsSlug}/agents/${a.handle}?tab=access`);
      await expect(page.getByText(/Lowered by .* limit/).first()).toBeVisible({ timeout: 60_000 });
      console.log(`LIMIT-ACCESS-${scheme}: ${(await page.locator("main").innerText()).replace(/\s+/g, " ").slice(0, 1800)}`);
      await check(page, "agent-access-lowered", scheme);
      await person.context.close();
    });
  });
}

export { stack };
