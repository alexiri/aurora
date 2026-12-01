import { expect, test, type Page } from "@playwright/test";

import { serious } from "./support/axe";
import { agent, id, mockApi, org, user, ws } from "./support/mock-api";
import { overflow, titled, type Scheme } from "./support/open";

// (FIX-314, D-537, C-1229..C-1231) Where an agent is in chat, on the mock API: a member sees it on the agent's header,
// the Automations page and the workspace's agent cards; an organization admin sees the agent under the connection. Both
// themes, 390 px with no horizontal scroll, axe-clean. With `FIX314_SHOTS=<dir>` set, pictures are saved there.

const LABEL = "chat.example.org/a-team-with-a-rather-long-name-indeed";
const now = new Date().toISOString();
const integrationId = id(901);

const connector = {
  id: "mattermost", display_name: "Mattermost", icon_url: "/v1/connectors/mattermost/icon", setup_guide_md: null,
  capabilities: { presence_shared: true }, integration_setup: { fields: [] }, presence_setup: {},
};
const presence = {
  id: id(930), agent_id: agent.id, integration_id: integrationId, connector_id: "mattermost", tenant_label: LABEL, mode: "shared", handle: "@aurora",
  status: "active", status_reason: null, poll: "normal", setup: null, connection: null, created_at: now, served: true, bindings: { count: 3 },
};
const summary = {
  integration_id: integrationId, connector_id: "mattermost", platform_label: "Mattermost", tenant_label: LABEL, mode: "shared", handle: "@aurora",
  status: "active", served: true, bindings_count: 3,
};
const integration = {
  id: integrationId, org_id: org.id, scope: "org", connector_id: "mattermost", tenant_ref: "x", tenant_label: LABEL, config: {},
  shared_bot: { handle: "aurora", display_name: "Aurora" }, status: "active", status_reason: null, created_at: now, updated_at: now,
};
const onIt = {
  agent_id: agent.id, agent_name: agent.name, agent_handle: agent.handle, workspace_id: ws.id, workspace_name: ws.name, mode: "shared", handle: "@aurora",
  status: "active", served: true, bindings_count: 3,
};

async function open(page: Page, path: string, scheme: Scheme, who: "member" | "admin") {
  const errors: string[] = [];
  page.on("pageerror", (e) => errors.push(e.message));
  const calls: string[] = [];
  await mockApi(page);
  await page.route("**/v1/**", async (route) => {
    const p = new URL(route.request().url()).pathname;
    calls.push(`${route.request().method()} ${p}`);
    const json = (body: unknown) => route.fulfill({ status: 200, contentType: "application/json", body: JSON.stringify(body) });
    // The shared mock signs in an instance admin with "Show more controls" on: these screens are what a person sees
    // with neither.
    if (p === "/v1/me") {
      return json({ user: { ...user, is_instance_admin: false }, memberships: [{ org: { ...org, my_role: who }, status: "active", workspaces: [{ ...ws, personal: false }] }], default_org_id: org.id, client_address: "203.0.113.7" });
    }
    if (p === "/v1/me/onboarding") return json({ welcome_seen: true, guide_dismissed: [], tour_completed_at: null, notices_seen: ["renames-2026-11"], more_controls: false });
    if (p === "/v1/connectors") return json({ items: [connector] });
    if (p === `/v1/orgs/${org.id}`) return json({ ...org, my_role: who });
    if (p === `/v1/workspaces/${ws.id}` && who === "member") return json({ ...ws, my_role: "member", administers: false });
    if (p === `/v1/agents/${agent.id}/presences`) return json({ items: [presence] });
    if (p === `/v1/agents/${agent.id}/presence-options`) {
      return json({ items: [{ integration_id: integrationId, scope: "org", connector_id: "mattermost", connector_name: "Mattermost", tenant_label: LABEL, modes: ["shared"], can_attach: ["shared"], presence_setup: {}, attached: true }] });
    }
    if (p === `/v1/workspaces/${ws.id}/agent-chats`) return json({ items: [{ agent_id: agent.id, presences: [summary] }] });
    if (p === `/v1/orgs/${org.id}/channel-integrations`) return json({ items: [integration], next_cursor: null });
    if (p === `/v1/orgs/${org.id}/channel-integrations/${integrationId}/agents`) return json({ items: [onIt] });
    return route.fallback();
  });
  await page.emulateMedia({ colorScheme: scheme });
  await page.goto(path);
  await page.locator("h1, h2").first().waitFor();
  await page.waitForLoadState("networkidle");
  await expect.poll(() => page.locator("html").getAttribute("data-theme"), { timeout: 20_000 }).toBe(scheme);
  await titled(page);
  expect(errors, `${path} threw`).toEqual([]);
  return calls;
}

async function clean(page: Page, shot: string, scheme: Scheme, width: number) {
  const dir = process.env.FIX314_SHOTS;
  if (dir) await page.screenshot({ path: `${dir}/${shot}-${scheme}-${width}.png`, fullPage: true, animations: "disabled" });
  expect(await overflow(page)).toBeLessThanOrEqual(0);
  expect(await serious(page)).toEqual([]);
}

/**
 * (P6-BOTTOKEN, C-1233, D-542) An owner on a connection that offers both ways to an own bot, the agent in no chat yet:
 * the first attach of a regular account's token is refused until the owner says it is a service account.
 */
async function pasteStack(page: Page, bodies: unknown[]) {
  const pasted = {
    ...presence, mode: "dedicated", origin: "pasted", account_kind: "service_account", handle: "daneel-service-account-of-the-physics-department",
    bindings: { count: 0 },
  };
  let attached = false;
  await page.route("**/v1/**", async (route) => {
    const request = route.request();
    const p = new URL(request.url()).pathname;
    const reply = (status: number, body: unknown) => route.fulfill({ status, contentType: "application/json", body: JSON.stringify(body) });
    if (p === "/v1/connectors") {
      const field = { name: "bot_token", label: "Bot access token", type: "secret", required: true };
      return reply(200, { items: [{ ...connector, presence_setup: { dedicated: { fields: [field], fields_optional: true } } }] });
    }
    if (p === `/v1/agents/${agent.id}/presence-options`) {
      return reply(200, { items: [{
        integration_id: integrationId, scope: "org", connector_id: "mattermost", connector_name: "Mattermost", tenant_label: LABEL,
        modes: ["dedicated", "shared"], can_attach: ["dedicated", "shared"], dedicated_ways: ["create", "paste"],
        presence_setup: { dedicated: { fields: [{ name: "bot_token", label: "Bot access token", type: "secret", required: true }] } },
        connection: null, attached,
      }] });
    }
    if (p === `/v1/agents/${agent.id}/presences`) {
      if (request.method() !== "POST") return reply(200, { items: attached ? [pasted] : [] });
      const body = request.postDataJSON() as { service_account?: boolean };
      bodies.push(body);
      if (!body.service_account) return reply(422, { error: { code: "attestation_required", message: "x" } });
      attached = true;
      return reply(201, pasted);
    }
    return route.fallback();
  });
}

for (const scheme of ["light", "dark"] as const) {
  for (const width of [390, 1280]) {
    test.describe(`${scheme} theme, ${width} px`, () => {
      test.use({ viewport: { width, height: 900 } });

      test("an owner pastes an existing account's token and says it is a service account", async ({ page }) => {
        const bodies: unknown[] = [];
        await open(page, "/o/acme/w/main/agents/daneel", scheme, "admin");
        // Registered after `open`'s routes, so it answers first.
        await pasteStack(page, bodies);
        await page.goto("/o/acme/w/main/agents/daneel?tab=channels");
        await page.getByText("Attach, detach and progress in chat").click();
        const identity = page.getByLabel("Identity");
        await expect(identity.locator("option")).toHaveText(["Select…", "Its own bot: create one", "Its own bot: use an existing bot", "Shared bot"]);
        await identity.selectOption("paste");
        await page.getByLabel("Bot access token", { exact: true }).fill("an-account-token");
        await expect(page.getByText("In Mattermost: Integrations › Bot Accounts", { exact: false })).toBeVisible();
        await page.getByRole("button", { name: "Attach", exact: true }).click();
        const confirm = page.getByLabel("This is a service account, not a person's account");
        await expect(confirm).toBeVisible();
        await clean(page, "owner-paste-confirm", scheme, width);
        await confirm.check();
        await page.getByRole("button", { name: "Attach", exact: true }).click();
        const list = page.getByRole("list", { name: "Presence list" });
        await expect(list).toContainText("Own account @daneel-service-account-of-the-physics-department · service account");
        await expect(list.getByRole("button", { name: "Replace token…" })).toBeVisible();
        await list.getByRole("button", { name: "Replace token…" }).click();
        await expect(list.getByRole("button", { name: "Replace token", exact: true })).toBeVisible();
        await clean(page, "owner-pasted-row", scheme, width);
        expect(bodies).toEqual([
          { integration_id: integrationId, mode: "dedicated", fields: { bot_token: "an-account-token" } },
          { integration_id: integrationId, mode: "dedicated", fields: { bot_token: "an-account-token" }, service_account: true },
        ]);
      });

      test("a member sees the bot and the channel count on the header and in Automations", async ({ page }) => {
        const calls = await open(page, "/o/acme/w/main/agents/daneel", scheme, "member");
        const header = page.getByRole("list", { name: "In chat" });
        const link = header.getByRole("link");
        await expect(link).toContainText(`${LABEL} · @aurora · On · in 3 channels`);
        await link.click();
        await expect(page).toHaveURL(/\?tab=channels$/);
        await expect(page.getByRole("list", { name: "Automations" })).toContainText("In chats on Mattermost · Shared bot @aurora · in 3 channels");
        await expect(page.getByRole("list", { name: "Presence list" })).toContainText("Shared bot @aurora");
        await expect(page.getByText("Answers in 3 channels. Workspace owners can see which.")).toBeVisible();
        await expect(page.getByRole("button", { name: "Detach" })).toHaveCount(0);
        await expect(page.getByText("Attach, detach and progress in chat")).toBeVisible();
        await clean(page, "member-automations", scheme, width);
        expect(calls).not.toContain(`GET /v1/agents/${agent.id}/space-bindings`);
      });

      test("a member sees it on the workspace's agents", async ({ page }) => {
        await open(page, "/o/acme/w/main/agents", scheme, "member");
        await expect(page.getByRole("list", { name: "In chat" })).toContainText(`${LABEL} · @aurora · On · in 3 channels`);
        await clean(page, "member-agents", scheme, width);
      });

      test("an organization admin sees the agent under the connection", async ({ page }) => {
        await open(page, "/o/acme/chat-platforms", scheme, "admin");
        const list = page.getByRole("list", { name: `Agents on ${LABEL}` });
        await expect(list.getByRole("link", { name: agent.name })).toHaveAttribute("href", `/o/acme/w/main/agents/${agent.handle}`);
        await expect(list).toContainText(`${ws.name} · Shared bot @aurora · On · in 3 channels`);
        await clean(page, "admin-chat-platforms", scheme, width);
      });
    });
  }
}
