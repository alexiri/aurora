import { expect, test, type Page } from "@playwright/test";

import { serious } from "./support/axe";
import { agent, id, mattermostConnector, mattermostType, mockApi, org, user, ws } from "./support/mock-api";
import { overflow, titled, type Scheme } from "./support/open";

// (P6-CHL-3, D-534, C-1223..C-1227) "Where agents answer" on the mock API: an organization blocks ~town-square, the
// workspace sets its member limit to 50, and the agent's chats say why a bound channel is silent. Both themes, 390 px
// with no horizontal scroll, axe-clean. With `CHL3_SHOTS=<dir>` set, pictures are saved there.

const LABEL = "chat.example.org/a-team-with-a-rather-long-name-indeed";
const LONG = "a-channel-with-a-very-long-name-that-has-to-wrap-on-a-phone-screen";
const now = new Date().toISOString();
const integrationId = id(901);

const connector = {
  id: "mattermost", display_name: "Mattermost", icon_url: "/v1/connectors/mattermost/icon", setup_guide_md: null,
  capabilities: { presence_shared: true }, integration_setup: { fields: [] }, presence_setup: {},
};
const integration = {
  id: integrationId, org_id: org.id, scope: "org", connector_id: "mattermost", tenant_ref: "x", tenant_label: LABEL, config: {},
  shared_bot: { handle: "aurora", display_name: "Aurora" }, status: "active", status_reason: null, created_at: now, updated_at: now,
};
const presence = {
  id: id(930), agent_id: agent.id, integration_id: integrationId, connector_id: "mattermost", tenant_label: LABEL, mode: "shared", handle: "@aurora",
  status: "active", status_reason: null, poll: "normal", setup: null, connection: null, created_at: now, served: true, bindings: { count: 2 },
};
const option = {
  integration_id: integrationId, scope: "org", connector_id: "mattermost", connector_name: "Mattermost", tenant_label: LABEL, modes: ["shared"], can_attach: ["shared"], presence_setup: {}, attached: true,
};
const binding = (n: number, label: string, closed: unknown) => ({
  id: id(940 + n), agent_id: agent.id, integration_id: integrationId, space_ref: `C${n}`, space_label: label, listen: "mentions", followups_need_mention: false,
  active: true, bound_by: null, created_at: now, closed,
});

// (FIX-317) The organization's own connection as the instance admin lists it.
const orgOwn = { ...integration, org: { id: org.id, name: org.name }, usage: [] };

interface Who {
  /** The shared mock's own user: the screens of Administration. */
  instanceAdmin?: boolean;
  /** A workspace with no agent yet. */
  noAgents?: boolean;
}

async function open(page: Page, path: string, scheme: Scheme, who: Who = {}) {
  const errors: string[] = [];
  page.on("pageerror", (e) => errors.push(e.message));
  const sent: { call: string; body: unknown }[] = [];
  const rules: Record<string, unknown>[] = [];
  const added: Record<string, unknown>[] = [];
  let limit: number | null = null;
  await mockApi(page);
  await page.route("**/v1/**", async (route) => {
    const request = route.request();
    const p = new URL(request.url()).pathname;
    const call = `${request.method()} ${p}`;
    sent.push({ call, body: request.method() === "GET" ? null : (request.postDataJSON() as unknown) });
    const json = (body: unknown, status = 200) => route.fulfill({ status, contentType: "application/json", body: JSON.stringify(body) });
    // (FIX-317, C-1232) The workspace's own read of the connections serving its organization.
    if (p === `/v1/workspaces/${ws.id}/channel-rule-platforms`) {
      return json({ items: [{ integration_id: integrationId, connector_id: "mattermost", platform_label: "Mattermost", tenant_label: LABEL, scope: "org" }] });
    }
    if (who.noAgents && p === `/v1/workspaces/${ws.id}/agents`) return json({ items: [], next_cursor: null });
    for (const [list, level] of [[`/v1/workspaces/${ws.id}/channel-space-rules`, "workspace"], ["/v1/admin/channel-space-rules", "instance"]] as const) {
      if (p !== list) continue;
      if (request.method() === "POST") {
        const body = request.postDataJSON() as { space_ref: string; effect: string };
        const rule = { id: id(961), level, integration_id: integrationId, integration_label: LABEL, space_ref: body.space_ref, space_label: "town-square", space_kind: "channel", effect: body.effect, created_by_label: "Ada", created_at: now };
        added.push(rule);
        return json(rule, 201);
      }
      return json({ items: added, next_cursor: null });
    }
    if (who.instanceAdmin) {
      if (p === "/v1/admin/connectors") return json({ items: [mattermostConnector] });
      if (p === "/v1/admin/connector-types") return json({ host_running: true, items: [{ ...mattermostType, added: true }] });
      if (p === "/v1/admin/channel-integrations") {
        return json({ items: new URL(request.url()).searchParams.get("scope") === "org" ? [orgOwn] : [], next_cursor: null });
      }
    }
    // The shared mock signs in an instance admin: the other screens are an organization owner's.
    if (p === "/v1/me" && !who.instanceAdmin) {
      return json({ user: { ...user, is_instance_admin: false }, memberships: [{ org: { ...org, my_role: "owner" }, status: "active", workspaces: [{ ...ws, personal: false }] }], default_org_id: org.id, client_address: "203.0.113.7" });
    }
    if (p === "/v1/connectors") return json({ items: [connector] });
    if (p === `/v1/orgs/${org.id}`) return json({ ...org, effective_channel_max_members: { value: 100, level: "instance" } });
    if (p === `/v1/workspaces/${ws.id}`) {
      if (request.method() === "PATCH") limit = (request.postDataJSON() as { channel_max_members: number | null }).channel_max_members;
      return json({ ...ws, channel_max_members: limit, effective_channel_max_members: limit === null ? { value: 100, level: "instance" } : { value: limit, level: "workspace" } });
    }
    if (p === `/v1/orgs/${org.id}/channel-integrations`) return json({ items: [integration], next_cursor: null });
    if (p === `/v1/orgs/${org.id}/channel-space-rules`) {
      if (request.method() === "POST") {
        const body = request.postDataJSON() as { space_ref: string; effect: string };
        const rule = { id: id(960), level: "org", integration_id: integrationId, integration_label: LABEL, space_ref: body.space_ref, space_label: "town-square", space_kind: "channel", effect: body.effect, created_by_label: "Ada", created_at: now };
        rules.push(rule);
        return json(rule, 201);
      }
      return json({ items: rules, next_cursor: null });
    }
    if (p === `/v1/integrations/${integrationId}/spaces`) {
      return json({ items: [{ space_ref: "C1", label: "town-square", kind: "channel", bot_present: true, member_count: 312 }, { space_ref: "C2", label: LONG, kind: "channel", bot_present: true, member_count: 12 }] });
    }
    if (p === `/v1/agents/${agent.id}/presences`) return json({ items: [presence] });
    if (p === `/v1/agents/${agent.id}/presence-options`) return json({ items: [option] });
    if (p === `/v1/agents/${agent.id}/space-bindings`) {
      return json({ items: [binding(1, "town-square", { reason: "denied", level: "org" }), binding(2, LONG, { reason: "too_many_members", level: "workspace", limit: 50, member_count: 312 })] });
    }
    if (p === `/v1/agents/${agent.id}/reach`) return json({ items: [], next_cursor: null });
    return route.fallback();
  });
  await page.emulateMedia({ colorScheme: scheme });
  await page.goto(path);
  await page.locator("h1, h2").first().waitFor();
  await page.waitForLoadState("networkidle");
  await expect.poll(() => page.locator("html").getAttribute("data-theme"), { timeout: 20_000 }).toBe(scheme);
  await titled(page);
  expect(errors, `${path} threw`).toEqual([]);
  return sent;
}

async function clean(page: Page, shot: string, scheme: Scheme, width: number) {
  const dir = process.env.CHL3_SHOTS;
  if (dir) await page.screenshot({ path: `${dir}/${shot}-${scheme}-${width}.png`, fullPage: true, animations: "disabled" });
  expect(await overflow(page)).toBeLessThanOrEqual(0);
  expect(await serious(page)).toEqual([]);
}

for (const scheme of ["light", "dark"] as const) {
  for (const width of [390, 1280]) {
    test.describe(`${scheme} theme, ${width} px`, () => {
      test.use({ viewport: { width, height: 900 } });

      test("the organization blocks ~town-square", async ({ page }) => {
        const sent = await open(page, "/o/acme/chat-platforms", scheme);
        const card = page.getByTestId("where-agents-answer");
        await expect(card.getByRole("heading", { name: "Where agents answer" })).toBeVisible();
        await card.getByRole("button", { name: `Add channel on Mattermost · ${LABEL}` }).click();
        const dialog = page.getByRole("dialog", { name: "Add a channel on Mattermost" });
        await expect(dialog.getByText("312 members")).toBeVisible();
        await clean(page, "org-add-dialog", scheme, width);
        await dialog.getByText("~town-square").click();
        await expect(dialog.getByRole("radio", { name: /^Block/ })).toBeChecked();
        await dialog.getByRole("button", { name: "Add channel" }).click();
        const list = card.getByRole("list", { name: `Channel list for Mattermost · ${LABEL}` });
        await expect(list).toContainText("~town-square");
        await expect(list).toContainText("Blocked");
        expect(sent.find((s) => s.call === `POST /v1/orgs/${org.id}/channel-space-rules`)?.body).toEqual({ integration_id: integrationId, space_ref: "C1", effect: "deny" });
        await clean(page, "org-chat-platforms", scheme, width);
      });

      test("the workspace answers only in channels of at most 50", async ({ page }) => {
        const sent = await open(page, "/o/acme/w/main/settings", scheme);
        const card = page.getByTestId("where-agents-answer");
        const input = card.getByLabel("Answer only in channels with at most … members");
        await expect(input).toHaveAttribute("placeholder", "100");
        await expect(card.getByText("The instance allows at most 100. Direct messages are always answered.")).toBeVisible();
        await input.fill("50");
        await card.getByRole("button", { name: "Save member limit" }).click();
        await expect(card.getByText("Saved.")).toBeVisible();
        await expect(input).toHaveValue("50");
        expect(sent.find((s) => s.call === `PATCH /v1/workspaces/${ws.id}`)?.body).toEqual({ channel_max_members: 50 });
        // A workspace's screen never asks for the organization's own list of platforms.
        expect(sent.map((s) => s.call)).not.toContain(`GET /v1/orgs/${org.id}/channel-integrations`);
        await clean(page, "workspace-general", scheme, width);
      });

      test("a workspace with no agent blocks ~town-square", async ({ page }) => {
        const sent = await open(page, "/o/acme/w/main/settings", scheme, { noAgents: true });
        const card = page.getByTestId("where-agents-answer");
        await card.getByRole("button", { name: `Add channel on Mattermost · ${LABEL}` }).click();
        const dialog = page.getByRole("dialog", { name: "Add a channel on Mattermost" });
        await dialog.getByText("~town-square").click();
        await expect(dialog.getByRole("radio", { name: /^Block/ })).toBeChecked();
        await dialog.getByRole("button", { name: "Add channel" }).click();
        const list = card.getByRole("list", { name: `Channel list for Mattermost · ${LABEL}` });
        await expect(list).toContainText("~town-square");
        await expect(list).toContainText("Blocked");
        expect(sent.find((s) => s.call === `POST /v1/workspaces/${ws.id}/channel-space-rules`)?.body).toEqual({ integration_id: integrationId, space_ref: "C1", effect: "deny" });
        // Neither an agent's options nor a list meant for the organization's or the instance's admins is asked for.
        const asked = sent.map((s) => s.call);
        expect(asked.filter((c) => c.includes("presence-options") || c.includes("/v1/admin/") || c === `GET /v1/orgs/${org.id}/channel-integrations`)).toEqual([]);
        await clean(page, "workspace-no-agent", scheme, width);
      });

      test("the instance admin blocks ~town-square on an organization's own connection", async ({ page }) => {
        const sent = await open(page, "/admin/chat-platforms", scheme, { instanceAdmin: true });
        await page.getByRole("button", { name: "Manage Mattermost" }).first().click();
        const section = page.getByTestId("instance-integrations");
        await section.getByText("Connected by an organization", { exact: true }).click();
        const connections = section.getByRole("list", { name: "Connected by an organization" });
        await expect(connections).toContainText(org.name);
        const lists = connections.getByTestId(`org-connection-lists-${integrationId}`);
        await lists.getByText("Where agents answer").click();
        await expect(lists.getByText("No channels listed.")).toBeVisible();
        // One member limit for every connection: not on a connection's row.
        await expect(lists.getByLabel("Answer only in channels with at most … members")).toHaveCount(0);
        await lists.getByRole("button", { name: `Add channel on Mattermost · ${LABEL}` }).click();
        const dialog = page.getByRole("dialog", { name: "Add a channel on Mattermost" });
        await dialog.getByText("~town-square").click();
        await dialog.getByRole("button", { name: "Add channel" }).click();
        const list = lists.getByRole("list", { name: `Channel list for Mattermost · ${LABEL}` });
        await expect(list).toContainText("~town-square");
        await expect(list).toContainText("Blocked");
        expect(sent.find((s) => s.call === "POST /v1/admin/channel-space-rules")?.body).toEqual({ integration_id: integrationId, space_ref: "C1", effect: "deny" });
        expect(sent.map((s) => s.call).filter((c) => c.includes("/channel-space-rules") && !c.includes("/v1/admin/"))).toEqual([]);
        await clean(page, "admin-organization-connection", scheme, width);
      });

      test("the agent's chats say why its channels are silent", async ({ page }) => {
        await open(page, "/o/acme/w/main/agents/daneel?tab=channels", scheme);
        const bindings = page.getByRole("list", { name: "Space binding list" });
        await expect(bindings.getByText("Not answering")).toHaveCount(2);
        await expect(bindings.getByRole("link", { name: "Blocked by your organization." })).toHaveAttribute("href", "/o/acme/chat-platforms");
        await expect(bindings).toContainText(`~${LONG} has 312 members; agents here answer in channels of at most 50 (workspace).`);
        // The card is a Set up control: its line opens it in place.
        const gate = page.locator('[data-altitude="chat.rules"]');
        if (await gate.count()) await gate.getByRole("button", { name: "Show" }).click();
        await expect(page.getByTestId("where-agents-answer")).toBeVisible();
        await page.getByText("Where Daneel answers").click();
        await expect(page.getByText("At most 100 members (set by the instance). Direct messages are always answered.")).toBeVisible();
        await clean(page, "agent-channels", scheme, width);
      });
    });
  }
}
