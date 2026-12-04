import { expect, test, type Page } from "@playwright/test";

import { serious } from "./support/axe";
import { DEFAULT, MINE, openChat, type Ev } from "./support/chat-mock";
import { id, mockApi, org, ws } from "./support/mock-api";
import { openThemed, overflow, type Scheme } from "./support/open";
import { mockWithTerminal } from "./support/terminal";

// (P6-XORG-2, D-543) Agent links across organizations: the organization's rules and list, linking an agent of another
// organization, a refused and a paused link, and the approval card that names the other organization. The API is mocked;
// who may do what is the Rust tests (it/cross_org_links.rs). `XORG_SHOTS=<dir>` also writes screenshots.

const PEER_ORG = { id: id(702), name: "Globex Research Collaboration" };
// Organizations the viewer has nothing to do with: only the partner search names them.
const UNSEEN = { id: id(707), name: "Umbrella Institute for Distributed Accelerator Computing and Storage Services" };
const FAR = { id: id(708), name: "Wayne Laboratory" };
const reply = (body: unknown, status = 200) => ({ status, contentType: "application/json", body: JSON.stringify(body) });

async function shot(page: Page, name: string, scheme: Scheme, width: number) {
  const dir = process.env.XORG_SHOTS;
  if (dir) await page.screenshot({ path: `${dir}/${name}-${scheme}-${width}.png`, fullPage: true });
}

async function sound(page: Page) {
  expect(await overflow(page)).toBeLessThanOrEqual(0);
  expect(await serious(page)).toEqual([]);
}

async function mockOrg(page: Page, patches: unknown[]) {
  await mockApi(page);
  let cross: Record<string, unknown> = { enabled: false, partners: null, governance_gate: true };
  const body = () => ({ ...org, settings: { ...org.settings, agent_links_cross_org: cross } });
  // (P6-XORG-3, C-1255) The partner search: two pages unsearched, one answer for a search; a stored partner is named
  // whatever is asked.
  await page.route(`**/v1/orgs/${org.id}/partner-organizations**`, (route) => {
    const asked = new URL(route.request().url()).searchParams;
    const q = asked.get("q")?.toLowerCase();
    const listed = ((cross.partners as string[] | null) ?? []).flatMap((p) => [PEER_ORG, UNSEEN, FAR].filter((o) => o.id === p));
    const items = q ? [PEER_ORG, UNSEEN, FAR].filter((o) => o.name.toLowerCase().includes(q)) : asked.get("cursor") ? [FAR] : [PEER_ORG, UNSEEN];
    return route.fulfill(reply({ items, next_cursor: q || asked.get("cursor") ? null : "more", partners: listed }));
  });
  await page.route(`**/v1/orgs/${org.id}`, async (route) => {
    if (route.request().method() === "PATCH") {
      const sent = route.request().postDataJSON() as { settings: { agent_links_cross_org: Record<string, unknown> } };
      patches.push(sent);
      cross = { ...cross, ...sent.settings.agent_links_cross_org };
    }
    return route.fulfill(reply(body()));
  });
}

const SELF = id(11);
const LINK = {
  id: id(801), revision: 1, created_at: "2026-12-01T10:00:00Z", updated_at: "2026-12-01T10:00:00Z",
  self: { agent_id: SELF, policy: "ask" },
  peer: {
    agent_id: id(703), handle: "nightmanager", name: "NightManager", workspace_id: id(704), workspace_name: "Service operations",
    organization_id: PEER_ORG.id, organization_name: PEER_ORG.name, policy: "ask",
  },
  direction: "both", cross_org: true, paused: null, created_by: { kind: "person", display_name: "Ada Lovelace" },
};
const CANDIDATE = {
  agent_id: LINK.peer.agent_id, name: "NightManager", handle: "nightmanager", workspace_id: LINK.peer.workspace_id,
  workspace_name: LINK.peer.workspace_name, organization_id: PEER_ORG.id, organization_name: PEER_ORG.name, cross_org: true,
  linked: false, hosted: true, frozen: false,
};
const PAUSED = `Paused: ${PEER_ORG.name} requires the model governance of a sending organization to be at least as strict as its own, and it is not`;

async function mockPeers(page: Page, state: { links: unknown[]; refuse: boolean }) {
  await mockWithTerminal(page, { output: new Uint8Array(), resizes: [] });
  await page.route("**/v1/agents/*/links", async (route) => {
    if (route.request().method() !== "POST") return route.fulfill(reply({ items: state.links }));
    if (state.refuse) {
      state.refuse = false;
      return route.fulfill(reply({ error: { code: "governance_gate", message: "A rule." } }, 422));
    }
    state.links = [LINK];
    return route.fulfill(reply(LINK, 201));
  });
  await page.route("**/v1/agents/*/linkable", (route) => route.fulfill(reply({ items: [CANDIDATE] })));
  await page.route("**/v1/agents/*/peer-tasks**", (route) => route.fulfill(reply({ items: [], next_cursor: null })));
}

const at = (m: number) => new Date(Date.now() - m * 60_000).toISOString();
const asked: Ev = { seq: 2, type: "turn.queued", ts: at(4), payload: { turn_id: "t1", speaker_label: "Ada Lovelace", door: "dashboard", text: "Ask NightManager to restart the indexer." } };
const waiting: Ev = {
  seq: 3, type: "notice", ts: at(2),
  payload: {
    code: "peer_waiting_for_approval", text: `NightManager of ${PEER_ORG.name} is waiting for your approval to restart the indexer (asked for by Daneel)`,
    approval_id: id(60), peer_task_id: id(70), workspace_id: id(50), organization: PEER_ORG.name, status: "open",
  },
};

for (const scheme of ["light", "dark"] as const satisfies readonly Scheme[]) {
  for (const width of [1280, 390]) {
    test.describe(`links across organizations (${width} px, ${scheme})`, () => {
      test.use({ viewport: { width, height: 900 } });

      test("an organization allows links, names a partner and sees its links", async ({ page }) => {
        const patches: unknown[] = [];
        await mockOrg(page, patches);
        await openThemed(page, "/o/acme/settings?tab=agent-links", scheme);
        const allow = page.getByRole("switch", { name: "Allow agent links with other organizations" });
        await expect(allow).not.toBeChecked();
        const table = page.getByRole("table", { name: "Links with other organizations" });
        await expect(table).toContainText("Daneel hands tasks to NightManager");
        await expect(table).toContainText("Paused: Initech no longer allows links with other organizations");
        await sound(page);
        await shot(page, "org-off", scheme, width);
        await allow.click();
        const dialog = page.getByRole("dialog", { name: "Allow agent links with other organizations?" });
        await expect(dialog).toContainText("any organization that also allows it");
        expect(patches).toEqual([]);
        await sound(page);
        await shot(page, "org-allow-confirm", scheme, width);
        await dialog.getByRole("button", { name: "Allow links" }).click();
        await expect(dialog).toBeHidden();
        await expect(allow).toBeChecked();
        // The card is the click target; its radio is visually hidden.
        await page.getByText("Only organizations I name", { exact: true }).click();
        await expect(page.getByRole("radio", { name: /Only organizations I name/ })).toBeChecked();
        await page.getByRole("checkbox", { name: PEER_ORG.name }).check();
        // (P6-XORG-3) Every organization can be found by name, on a later page too; choosing doesn't save.
        await page.getByRole("button", { name: "Load more organizations" }).click();
        await expect(page.getByRole("checkbox", { name: FAR.name })).toBeVisible();
        const search = page.getByRole("searchbox", { name: "Search organizations" });
        await search.fill("umbrella");
        await page.getByRole("checkbox", { name: UNSEEN.name }).check();
        await expect(page.getByRole("checkbox", { name: PEER_ORG.name })).toBeHidden();
        await sound(page);
        await shot(page, "org-partner-search", scheme, width);
        await search.fill("");
        await expect(page.getByRole("checkbox", { name: UNSEEN.name })).toBeChecked();
        await expect(page.getByRole("checkbox", { name: PEER_ORG.name })).toBeChecked();
        await sound(page);
        await shot(page, "org-partners", scheme, width);
        expect(patches).toHaveLength(1);
        await page.getByRole("button", { name: "Save", exact: true }).click();
        // Links are on and this narrows from "any": no question.
        await expect.poll(() => patches.length).toBe(2);
        expect(patches[1]).toEqual({ settings: { agent_links_cross_org: { partners: [PEER_ORG.id, UNSEEN.id] } } });
      });

      test("an agent is linked with another organization's: refusal, then the asking link", async ({ page }) => {
        await mockPeers(page, { links: [], refuse: true });
        await openThemed(page, "/o/acme/w/main/agents/daneel?tab=peers", scheme);
        await page.getByRole("button", { name: "Link another agent" }).click();
        const dialog = page.getByRole("dialog", { name: "Link another agent" });
        await dialog.getByLabel("Agent", { exact: true }).selectOption({ label: `NightManager · Service operations · ${PEER_ORG.name}` });
        await expect(dialog).toContainText(`NightManager belongs to ${PEER_ORG.name}, another organization.`);
        await dialog.getByRole("button", { name: "Link agents" }).click();
        await expect(dialog.getByRole("alert")).toContainText("A rule for links between organizations isn't met");
        await sound(page);
        await shot(page, "link-refused", scheme, width);
        await dialog.getByRole("button", { name: "Link agents" }).click();
        await expect(page.getByText("The first task waits for an approver on each side")).toBeVisible();
        await expect(page.getByText(`${PEER_ORG.name}, another organization`)).toBeVisible();
        await sound(page);
        await shot(page, "link-asking", scheme, width);
      });

      test("a paused link says why", async ({ page }) => {
        const paused = { ...LINK, paused: { reason: "governance_gate", organization_name: PEER_ORG.name, line: PAUSED } };
        await mockPeers(page, { links: [paused], refuse: false });
        await openThemed(page, "/o/acme/w/main/agents/daneel?tab=peers", scheme);
        await expect(page.getByText(PAUSED)).toBeVisible();
        await expect(page.getByText("Paused", { exact: true })).toBeVisible();
        await sound(page);
        await shot(page, "link-paused", scheme, width);
      });

      test("the approval card names the other organization", async ({ page }) => {
        await openChat(page, scheme, { ...DEFAULT, events: { [MINE.id]: [asked, waiting] } }, `?c=${MINE.id}`);
        await page.route(`**/v1/workspaces/${id(50)}`, (route) => route.fulfill(reply({ ...ws, id: id(50), my_role: "member", contacts: {} })));
        const card = page.getByTestId("peer-approval-card");
        await expect(card.getByTestId("peer-organization")).toContainText(`This approval belongs to ${PEER_ORG.name}, another organization.`);
        await sound(page);
        await shot(page, "approval-card", scheme, width);
      });
    });
  }
}
