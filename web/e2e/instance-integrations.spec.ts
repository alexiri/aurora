import { resolve } from "node:path";
import { expect, test, type Locator, type Page } from "@playwright/test";

import { serious } from "./support/axe";
import { agent, id, mattermostConnector, mattermostType, mockApi, org, ws } from "./support/mock-api";
import { overflow, titled, type Scheme } from "./support/open";

// P6-ICH-3 (`14 §15`, C-1215..C-1222), on the mock API: a chat platform connected once for every organization or
// selected ones, as the instance admin, an organization and a person see it. Every screen in both themes, 390 px with no
// horizontal scroll, axe-clean, and never the words "instance integration", "scope" or "tenant".

const ADMIN = "/admin/chat-platforms";
const ORG_PAGE = "/o/acme/chat-platforms";
const AGENT_CHATS = "/o/acme/w/main/agents/daneel?tab=channels";

const now = new Date().toISOString();
const LABEL = "chat.example.org/a-team-with-a-rather-long-name-indeed";
const physics = { id: id(902), name: "Physics" };
const chemistry = { id: id(903), name: "Chemistry" };

const setupField = (name: string, label: string, extra: Record<string, unknown> = {}) => ({ name, label, type: "text", required: true, store: "config", ...extra });
const connector = {
  id: "mattermost", display_name: "Mattermost", icon_url: "/v1/connectors/mattermost/icon", setup_guide_md: null,
  capabilities: { presence_shared: true, email_verified: true },
  integration_setup: {
    fields: [
      setupField("server_url", "Your Mattermost server"),
      setupField("team", "Team", { choices: "from_validate" }),
      setupField("bot_token", "Bot access token", { type: "secret", store: "credentials" }),
    ],
  },
  presence_setup: {},
};

const usage = [
  { org_id: physics.id, org_name: physics.name, presences: 4, bindings: 2, dm_defaults: 11 },
  { org_id: chemistry.id, org_name: chemistry.name, presences: 1, bindings: 1, dm_defaults: 1 },
];

const shared = (over: Record<string, unknown> = {}) => ({
  id: id(901), org_id: null, scope: "instance", serves: "all", served_org_ids: [], connector_id: "mattermost", tenant_ref: "x", tenant_label: LABEL,
  config: { server_url: "https://chat.example.org", team: "alpha" }, shared_bot: { handle: "aurora", display_name: "Aurora" }, status: "active",
  status_reason: null, created_at: now, updated_at: now, ...over,
});
const adminRow = { ...shared(), org: null, usage };
const orgOwn = { ...shared({ id: id(905), org_id: physics.id, scope: "org", serves: undefined, served_org_ids: undefined, tenant_label: "physics.example.org" }), org: physics, usage: [] };
const offered = (inUse: boolean) => shared({ editable: false, in_use: inUse, served_org_ids: undefined, usage_here: { presences: 4, bindings: 2, dm_defaults: 11 } });

const choice = (n: number, name: string, workspace: string, from: { id: string; name: string }) => ({
  agent_id: id(910 + n), name, handle: name.toLowerCase(), workspace_id: id(920 + n), workspace_name: workspace, attached: true, org_id: from.id, org_name: from.name,
});

const presence = {
  id: id(930), agent_id: agent.id, integration_id: id(901), connector_id: "mattermost", tenant_label: LABEL, mode: "shared", handle: "@aurora",
  status: "active", status_reason: null, poll: "normal", setup: null, connection: null, created_at: now, served: false, bindings: { count: 2 },
};

/** (FIX-314, C-1231) The organization's agents on the offered connection: long names that must wrap at 390 px. */
const onIt = [
  { agent_id: id(950), agent_name: "Daneel", agent_handle: "daneel", workspace_id: ws.id, workspace_name: "Main workspace", mode: "shared", handle: "aurora", status: "active", served: true, bindings_count: 2 },
  { agent_id: id(951), agent_name: "Operations-night-shift-assistant-for-the-physics-department", agent_handle: "nightshift", workspace_id: ws.id, workspace_name: "Main workspace", mode: "dedicated", handle: "operations-night-shift-assistant", status: "needs_attention", served: true, bindings_count: 0 },
];

interface Options {
  /** The choices of the person's agents span two organizations. */
  spans?: boolean;
}

async function mock(page: Page, opts: Options) {
  const calls: { key: string; body: unknown }[] = [];
  let inUse = true;
  await mockApi(page);
  await page.route("**/v1/**", async (route) => {
    const req = route.request();
    const url = new URL(req.url());
    const p = url.pathname;
    const m = req.method();
    const json = (body: unknown, status = 200) => route.fulfill({ status, contentType: "application/json", body: JSON.stringify(body) });
    if (m !== "GET") calls.push({ key: `${m} ${p}`, body: req.postDataJSON() as unknown });
    if (p === "/v1/connectors") return json({ items: [connector] });
    if (p === "/v1/connector-availability") return json({ items: [], instance_admins: [] });
    if (p === "/v1/admin/connectors") return json({ items: [mattermostConnector] });
    if (p === "/v1/admin/connector-types") return json({ host_running: true, items: [{ ...mattermostType, added: true }] });
    if (p === "/v1/admin/orgs") return json({ items: [{ id: org.id, name: org.name }, physics, chemistry], next_cursor: null });
    if (p === "/v1/admin/channel-integrations:probe" || p === `/v1/orgs/${org.id}/channel-integrations:probe`) {
      return json({ choices: { team: [{ value: "alpha", label: "Alpha" }] }, tenant_label: LABEL, warnings: [] });
    }
    if (p === "/v1/admin/channel-integrations" && m === "POST") {
      const body = req.postDataJSON() as { serves?: string };
      // The first connect (every organization) meets a team Physics already connected.
      if (body.serves === "all") {
        return json(
          { error: { code: "tenant_already_bound", message: "x", details: { bound_scope: "org", org: physics, promotable: true, integration_id: orgOwn.id, tenant_label: orgOwn.tenant_label } } },
          409,
        );
      }
      return json({ ...shared({ serves: "selected", served_org_ids: [physics.id] }), doorbell: null }, 201);
    }
    if (p === "/v1/admin/channel-integrations") {
      return json({ items: url.searchParams.get("scope") === "org" ? [orgOwn] : [adminRow], next_cursor: null });
    }
    if (p === `/v1/admin/channel-integrations/${orgOwn.id}/promote`) return json(shared({ id: orgOwn.id }));
    if (p === `/v1/admin/channel-integrations/${id(901)}/served-orgs`) return json(shared({ serves: "selected", served_org_ids: [chemistry.id] }));
    if (p === `/v1/channel-integrations/${id(901)}/user-links`) {
      return json({
        items: [{ id: id(940), integration_id: id(901), connector_id: "mattermost", tenant_label: LABEL, platform_user_ref: "u-7c2a91f04b", method: "sso_username", created_at: now, user: { id: id(99), display_name: "Marie Curie", email: "marie.curie.long.address@physics.example.org" }, orgs: [physics, chemistry] }],
        next_cursor: null,
      });
    }
    if (p === `/v1/orgs/${org.id}/channel-integrations/${id(901)}/use`) {
      inUse = (req.postDataJSON() as { in_use: boolean }).in_use;
      return json({ in_use: inUse });
    }
    if (p === `/v1/orgs/${org.id}/channel-integrations`) return json({ items: [offered(inUse)], next_cursor: null });
    if (p === `/v1/orgs/${org.id}/channel-integrations/${id(901)}/agents`) return json({ items: onIt });
    if (p === "/v1/me/channel-links") {
      return json({ items: [{ id: id(941), integration_id: id(901), connector_id: "mattermost", tenant_label: LABEL, platform_user_ref: "u-7c2a91f04b", method: "sign_in_link", created_at: now }] });
    }
    if (p === "/v1/me/dm-defaults") return json({ items: [] });
    if (p === "/v1/me/dm-default-options") {
      const items = [choice(1, "Daneel", "Operations", { id: org.id, name: org.name }), choice(2, "Giskard", "Laboratory", opts.spans ? physics : { id: org.id, name: org.name })];
      return json({ org_id: null, shared_bot: { handle: "aurora", display_name: "Aurora" }, items });
    }
    if (p === "/v1/channel-links/preview") {
      return json({ integration_id: id(901), connector_id: "mattermost", tenant_label: LABEL, platform_user_ref: "u-7c2a91f04b", expires_at: new Date(Date.now() + 600_000).toISOString() });
    }
    if (p === `/v1/agents/${agent.id}/presences`) return json({ items: [presence] });
    if (p === `/v1/agents/${agent.id}/presence-options`) {
      return json({ items: [{ integration_id: id(901), scope: "instance", connector_id: "mattermost", connector_name: "Mattermost", tenant_label: LABEL, modes: ["shared"], can_attach: ["shared"], presence_setup: {}, attached: true }] });
    }
    if (p === `/v1/agents/${agent.id}/space-bindings`) return json({ items: [] });
    if (p === `/v1/agents/${agent.id}/reach`) return json({ items: [], next_cursor: null });
    return route.fallback();
  });
  return calls;
}

async function open(page: Page, path: string, scheme: Scheme, opts: Options = {}) {
  const errors: string[] = [];
  page.on("pageerror", (e) => errors.push(e.message));
  const calls = await mock(page, opts);
  await page.emulateMedia({ colorScheme: scheme });
  await page.goto(path);
  await page.locator("h1, h2").first().waitFor();
  await page.waitForLoadState("networkidle");
  await expect.poll(() => page.locator("html").getAttribute("data-theme"), { timeout: 20_000 }).toBe(scheme);
  await titled(page);
  expect(errors, `${path} threw`).toEqual([]);
  return calls;
}

/** With `ICH_SHOTS=<dir>` set (relative to the repository), the report's screens are saved as pictures. */
async function picture(page: Page, name: string) {
  const dir = process.env.ICH_SHOTS;
  if (!dir) return;
  const theme = await page.locator("html").getAttribute("data-theme");
  await page.screenshot({ path: `${resolve(__dirname, "..", "..", dir)}/${theme}-${name}.png`, animations: "disabled" });
}

/** The screen fits 390 px, is axe-clean and says none of the words people never see. */
async function clean(page: Page, testId: string, shot?: string) {
  const el = page.getByTestId(testId).first();
  await expect(el).toBeVisible();
  await el.scrollIntoViewIfNeeded();
  if (shot) await picture(page, shot);
  expect(await overflow(page)).toBeLessThanOrEqual(0);
  const box = await el.boundingBox();
  expect(box!.x + box!.width).toBeLessThanOrEqual(page.viewportSize()!.width);
  expect(await serious(page)).toEqual([]);
  expect(await page.locator("body").innerText()).not.toMatch(/instance integration|\bscope\b|\btenant\b/i);
}

/** The choice is a card whose radio is visually hidden: a person clicks the card. */
async function chooseSelected(within: Locator) {
  await within.getByText("Selected organizations", { exact: true }).click();
  await expect(within.getByRole("radio", { name: /Selected organizations/ })).toBeChecked();
}

async function toWho(page: Page) {
  await page.getByRole("button", { name: "Connect for organizations" }).click();
  const dialog = page.getByRole("dialog");
  await dialog.getByLabel("Your Mattermost server").fill("https://chat.example.org");
  await dialog.getByLabel("Bot access token", { exact: true }).fill("bot-token");
  await dialog.getByRole("button", { name: "Check", exact: true }).click();
  await dialog.getByLabel("Team").selectOption("alpha");
  await dialog.getByRole("button", { name: "Next", exact: true }).click();
  await expect(dialog.getByTestId("instance-who-uses")).toBeVisible();
  return dialog;
}

for (const scheme of ["light", "dark"] as const) {
  test.describe(`${scheme} theme, 390 px`, () => {
    test.use({ viewport: { width: 390, height: 900 } });

    test("the instance admin connects for selected organizations", async ({ page }) => {
      const calls = await open(page, ADMIN, scheme);
      await page.getByRole("button", { name: "Manage Mattermost" }).first().click();
      await expect(page.getByTestId("instance-integrations").getByRole("table")).toContainText("Every organization");
      await clean(page, "instance-integrations", "admin-table");
      const dialog = await toWho(page);
      await chooseSelected(dialog);
      await dialog.getByRole("checkbox", { name: "Physics" }).check();
      await clean(page, "instance-connect", "who-uses");
      await dialog.getByRole("button", { name: "Connect", exact: true }).click();
      await expect(page.getByTestId("connected-done")).toBeVisible();
      await clean(page, "connected-done");
      expect(calls.find((c) => c.key === "POST /v1/admin/channel-integrations")?.body).toMatchObject({ serves: "selected", org_ids: [physics.id] });
    });

    test("a team an organization connected is promoted from the refusal", async ({ page }) => {
      const calls = await open(page, ADMIN, scheme);
      await page.getByRole("button", { name: "Manage Mattermost" }).first().click();
      const dialog = await toWho(page);
      await dialog.getByRole("button", { name: "Connect", exact: true }).click();
      await expect(dialog.getByText("Physics already connected physics.example.org.")).toBeVisible();
      await clean(page, "instance-connect");
      await dialog.getByRole("button", { name: "Make it available to every organization" }).click();
      const promote = page.getByTestId("instance-promote");
      await expect(promote).toContainText("Agents, linked people and channels stay as they are. Physics's owners are told.");
      await clean(page, "instance-promote", "promote");
      await promote.getByRole("button", { name: "Make available" }).click();
      await expect(page.getByRole("dialog")).toHaveCount(0);
      expect(calls.find((c) => c.key === `POST /v1/admin/channel-integrations/${orgOwn.id}/promote`)?.body).toEqual({ serves: "all" });

      // The same dialog from the fold of the organizations' own connections.
      await page.getByText("Connected by an organization", { exact: true }).click();
      await page.getByRole("button", { name: "Make available to every organization… (physics.example.org)" }).click();
      await chooseSelected(page.getByTestId("instance-promote"));
      await expect(page.getByTestId("instance-promote").getByRole("checkbox", { name: "Physics" })).toBeDisabled();
      await clean(page, "instance-promote");
    });

    test("one connection's page: linked people, and who uses it confirmed with the counts", async ({ page }) => {
      const calls = await open(page, ADMIN, scheme);
      await page.getByRole("button", { name: "Manage Mattermost" }).first().click();
      await page.getByTestId("instance-integrations").getByRole("button", { name: LABEL }).click();
      await expect(page.getByTestId("instance-linked-people")).toContainText("Physics, Chemistry");
      await clean(page, "instance-linked-people", "connection-page");
      await page.getByRole("button", { name: "Change who uses it" }).click();
      const dialog = page.getByRole("dialog");
      await chooseSelected(dialog);
      await dialog.getByRole("checkbox", { name: "Chemistry" }).check();
      await dialog.getByRole("button", { name: "Save", exact: true }).click();
      const confirm = page.getByRole("dialog", { name: `Change who uses ${LABEL}?` });
      await expect(confirm).toContainText(
        "Physics loses 4 agents' connections, 2 channels and 11 people's direct-message choice. Nothing is deleted; they come back if you add Physics again.",
      );
      await picture(page, "who-uses-confirm");
      expect(await overflow(page)).toBeLessThanOrEqual(0);
      expect(await serious(page)).toEqual([]);
      await confirm.getByRole("button", { name: "Change who uses it" }).click();
      await expect(page.getByRole("dialog")).toHaveCount(0);
      expect(calls.find((c) => c.key === `PUT /v1/admin/channel-integrations/${id(901)}/served-orgs`)?.body).toEqual({ serves: "selected", org_ids: [chemistry.id] });

      await page.getByRole("button", { name: "Delete", exact: true }).click();
      const remove = page.getByRole("dialog", { name: `Delete ${LABEL}?` });
      await expect(remove).toContainText("5 agents' connections, 3 channels and 12 people's direct-message choice across 2 organizations");
      await expect(remove.getByRole("button", { name: "Delete for every organization" })).toBeDisabled();
      expect(await overflow(page)).toBeLessThanOrEqual(0);
      expect(await serious(page)).toEqual([]);
    });

    test("an organization switches it off after a confirmation", async ({ page }) => {
      const calls = await open(page, ORG_PAGE, scheme);
      const row = page.getByTestId("org-instance-row");
      await expect(row).toContainText("Connected by your instance admins");
      await expect(page.getByText("Connected for every organization by your instance admins")).toBeVisible();
      // (FIX-314, C-1231) This organization's agents on it, in place of a bare count.
      await expect(row.getByRole("list", { name: `Agents on ${LABEL}` }).getByRole("listitem").first()).toContainText("Main workspace · Shared bot @aurora · On · in 2 channels");
      await clean(page, "org-instance-row", "org-row");
      const use = row.getByRole("switch", { name: `Use in ${org.name}` });
      await use.click();
      const confirm = page.getByRole("dialog");
      await expect(confirm).toContainText("Your agents stop answering on");
      await expect(confirm).toContainText(`${org.name} has 4 agents' connections, 2 channels and 11 people's direct-message choice on it.`);
      await picture(page, "org-switch-confirm");
      expect(await overflow(page)).toBeLessThanOrEqual(0);
      expect(await serious(page)).toEqual([]);
      await confirm.getByRole("button", { name: "Switch off" }).click();
      await expect(use).not.toBeChecked();
      expect(calls.find((c) => c.key === `PUT /v1/orgs/${org.id}/channel-integrations/${id(901)}/use`)?.body).toEqual({ in_use: false });
    });

    for (const spans of [true, false]) {
      test(`agent choices name their organization only when they span several (${spans ? "two" : "one"})`, async ({ page }) => {
        await open(page, "/account/channels", scheme, { spans });
        const select = page.getByLabel("Agent that answers direct messages");
        await expect(select.locator("option")).toHaveCount(3);
        const options = await select.locator("option").allTextContents();
        expect(options.slice(1)).toEqual(
          spans
            ? ["Daneel (@daneel) · Operations · Acme Labs", "Giskard (@giskard) · Laboratory · Physics"]
            : ["Daneel (@daneel) · Operations", "Giskard (@giskard) · Laboratory"],
        );
        expect(await overflow(page)).toBeLessThanOrEqual(0);
        expect(await serious(page)).toEqual([]);

        await page.goto("/link/channel?token=aui_secret");
        const asked = page.getByLabel("Agent that answers your direct messages to @aurora");
        await expect(asked.locator("option")).toHaveCount(3);
        expect((await asked.locator("option").allTextContents())[2]).toBe(spans ? "Giskard (@giskard) · Laboratory · Physics" : "Giskard (@giskard) · Laboratory");
        await titled(page);
        expect(await overflow(page)).toBeLessThanOrEqual(0);
        expect(await serious(page)).toEqual([]);
      });
    }

    test("an agent whose organization doesn't use it reads Paused", async ({ page }) => {
      await open(page, AGENT_CHATS, scheme);
      const paused = page.getByTestId("presence-not-served").first();
      await expect(paused).toContainText(`Paused for ${org.name}`);
      await expect(paused).toContainText(`${org.name} doesn't use ${LABEL} at the moment.`);
      await expect(page.getByRole("button", { name: "Re-attach" })).toHaveCount(0);
      await clean(page, "presence-not-served", "presence-paused");
    });
  });
}
