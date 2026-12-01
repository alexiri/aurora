import { expect, test, type Page } from "@playwright/test";

import { serious } from "./support/axe";
import { agent, mockApi, org, ws } from "./support/mock-api";
import { overflow, titled, type Scheme } from "./support/open";

// P6-PING-4 (`14 §14`, C-1182..C-1187), on the mock API: adding an issue-tracker server, connecting an agent's own
// account, the tracker row, the renewal line and the expiry item. Every new screen in both themes, 390 px with no
// horizontal scroll, axe-clean.

const CHAT_PLATFORMS = "/o/acme/chat-platforms";
const AGENT_CHATS = "/o/acme/w/main/agents/daneel?tab=channels";
const ACCOUNTS = "/o/acme/w/main/apps?tab=accounts";
const OVERVIEW = "/o/acme/w/main";

const now = new Date().toISOString();
const host = "its.example.org/a-rather-long-base-path/jira";

const setup = (name: string, label: string, extra: Record<string, unknown> = {}) => ({ name, label, type: "text", required: false, store: "metadata", ...extra });
const jira = {
  id: "jira",
  display_name: "Jira Data Center",
  icon_url: "/v1/connectors/jira/icon",
  setup_guide_md: null,
  capabilities: { open_spaces: true, dm: false, presence_dedicated: true, presence_shared: false },
  integration_setup: {
    fields: [
      setup("server_url", "Your Jira server", { type: "url", required: true }),
      setup("poll_seconds", "How often to check (seconds)", { type: "number", default: 30, advanced: true }),
      setup("rotate_days_before", "Renew tokens this many days before they expire", { type: "number", default: 30, advanced: true }),
      setup("token_lifetime_days", "New tokens last (days)", { type: "number", default: 365, advanced: true }),
      setup("doorbell_secret", "Webhook secret", { type: "generated_secret", advanced: true, store: "credentials" }),
    ],
  },
  presence_setup: {
    dedicated: {
      fields: [
        { name: "token", label: "Token", type: "secret", required: true, store: "credentials" },
        { name: "projects", label: "Projects", type: "text", required: false, store: "metadata", choices: "from_validate" },
      ],
    },
  },
};

const integration = {
  id: "00000000-0000-4000-8000-000000000901", org_id: org.id, scope: "org", connector_id: "jira", tenant_ref: `https://${host}`, tenant_label: host,
  config: { server_url: `https://${host}` }, shared_bot: null, status: "active", status_reason: null, created_at: now, updated_at: now,
};

const presence = {
  id: "00000000-0000-4000-8000-000000000902", agent_id: agent.id, integration_id: integration.id, connector_id: "jira", tenant_label: host,
  mode: "dedicated", handle: "@nightmanager", status: "disabled", status_reason: "credential_dead", poll: "normal", served: true, bindings: { count: 0 }, setup: { projects: ["OPS"] },
  connection: { id: "00000000-0000-4000-8000-000000000903", label: "Night Manager", scope: "workspace" }, created_at: now,
};

const token = { expires_at: "2027-03-01T00:00:00Z", renewal: "manual", renewal_reason: "not_supported", renews_at: null };

const option = (canAttach: string[]) => ({
  integration_id: integration.id, connector_id: "jira", connector_name: "Jira Data Center", tenant_label: host,
  scope: "org", modes: ["dedicated"], can_attach: canAttach, presence_setup: jira.presence_setup,
  connection: { app_id: "jira-dc", app_name: "Jira Data Center", method_id: "token", candidates: [{ id: presence.connection.id, label: "Night Manager", account: "nightmanager", scope: "workspace" }] },
  attached: false,
});

interface Options {
  integrations?: boolean;
  attached?: boolean;
  member?: boolean;
}

async function mock(page: Page, opts: Options) {
  const calls: { key: string; body: unknown }[] = [];
  await mockApi(page);
  await page.route("**/v1/**", async (route) => {
    const req = route.request();
    const url = new URL(req.url());
    const p = url.pathname;
    const m = req.method();
    const json = (body: unknown, status = 200) => route.fulfill({ status, contentType: "application/json", body: JSON.stringify(body) });
    if (m !== "GET") calls.push({ key: `${m} ${p}`, body: req.postDataJSON() as unknown });
    if (p === "/v1/connectors") return json({ items: [jira] });
    if (p === "/v1/connector-availability") return json({ items: [], instance_admins: [] });
    if (p === `/v1/orgs/${org.id}/channel-integrations:probe`) return json({ choices: {}, tenant_label: host, warnings: [] });
    if (p === `/v1/orgs/${org.id}/channel-integrations` && m === "POST") {
      return json({ ...integration, doorbell: { url: `https://aurora.example.org/connectors/jira/jira/doorbell/${integration.id}/zzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzz`, secret: null } }, 201);
    }
    if (p === `/v1/orgs/${org.id}/channel-integrations`) return json({ items: opts.integrations ? [{ ...integration, config: { ...integration.config, sso_username_autolink: true, identity_provider: "corp" }, sso_username_seen: false }] : [], next_cursor: null });
    if (p === `/v1/agents/${agent.id}/presences:probe`) {
      return json({ account: { handle: "nightmanager", display_name: "Night Manager" }, token_expires_at: null, choices: { projects: [{ value: "OPS", label: "Operations of the whole very long named department" }, { value: "NET", label: "Network" }] }, warnings: [] });
    }
    if (p === `/v1/agents/${agent.id}/presences`) return m === "POST" ? json(presence, 201) : json({ items: opts.attached ? [presence] : [] });
    if (p === `/v1/agents/${agent.id}/presence-options`) return json({ items: [{ ...option(opts.member ? [] : ["dedicated"]), attached: !!opts.attached }] });
    if (p === `/v1/agents/${agent.id}/space-bindings`) return json({ items: [] });
    if (p === `/v1/agents/${agent.id}/reach`) return json({ items: [], next_cursor: null });
    if (p === `/v1/connections/${presence.connection.id}`) {
      return json({ id: presence.connection.id, org_id: org.id, workspace_id: ws.id, scope: "workspace", app_id: "jira-dc", label: "Night Manager", status: "active", access: "write", token, backs_presences: [] });
    }
    if (p === `/v1/workspaces/${ws.id}/accounts`) {
      return json({
        items: [
          {
            ref: { type: "connection", id: presence.connection.id }, kind: "app", name: "Night Manager", scope: "workspace",
            app: { app_id: "jira-dc", name: "Jira Data Center", custom_only: false }, levels: ["read", "ask", "act"], agents: [], given: false,
            health: { state: "working", last_used_at: now }, can: { give_access: true, change_access: true, manage: true }, token,
            backs_presences: [{ id: presence.id, agent: { id: agent.id, name: "Daneel" }, integration_label: host }],
          },
        ],
        next_cursor: null,
      });
    }
    if (p === `/v1/workspaces/${ws.id}/attention`) {
      const href = `/o/acme/w/main/apps?tab=accounts`;
      return json({
        count: 1,
        items: [
          {
            id: `account_expiring:${presence.connection.id}`, kind: "account_expiring", level: "workspace", topic: "accounts", title: "The Night Manager token expires on 2027-03-01",
            detail: `Daneel stops answering on ${host} then. Paste a new token before it expires.`, actors: [], actors_total: 0, reason: null, own: false, can_decline: false,
            decision: false, state: "open", since: now, closed_at: null, message: null, closed_by_role: null, closed_by: null, subject_id: presence.connection.id,
            href, action: { label: "Replace token", href },
          },
        ],
      });
    }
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

/** With `TRACKER_SHOTS=<dir>` set, each checked screen is also saved as a picture (for the completion report). */
let shot = 0;
async function picture(page: Page, name: string) {
  const dir = process.env.TRACKER_SHOTS;
  if (!dir) return;
  const theme = await page.locator("html").getAttribute("data-theme");
  await page.screenshot({ path: `${dir}/${theme}-${String(++shot).padStart(2, "0")}-${name}.png`, fullPage: false });
}

/** The dialog (or the page) fits the viewport and is axe-clean. */
async function clean(page: Page, testId: string) {
  await expect(page.getByTestId(testId).first()).toBeVisible();
  await page.getByTestId(testId).first().scrollIntoViewIfNeeded();
  await picture(page, testId);
  expect(await overflow(page)).toBeLessThanOrEqual(0);
  const box = await page.getByTestId(testId).first().boundingBox();
  expect(box!.x + box!.width).toBeLessThanOrEqual(page.viewportSize()!.width);
  expect(await serious(page)).toEqual([]);
}

async function toToken(page: Page) {
  await page.getByRole("button", { name: "Connect Daneel's Jira Data Center account" }).click();
  await page.getByLabel("Token", { exact: true }).fill("jira-token");
  await page.getByRole("button", { name: "Check", exact: true }).click();
  await expect(page.getByText("This is @nightmanager (Night Manager).")).toBeVisible();
}

for (const scheme of ["light", "dark"] as const) {
  test.describe(`${scheme} theme, 390 px`, () => {
    test.use({ viewport: { width: 390, height: 900 } });

    test("adding the server: every step, the webhook shown once, the done screen", async ({ page }) => {
      await open(page, CHAT_PLATFORMS, scheme);
      await page.getByRole("button", { name: "Connect Jira Data Center" }).click();
      await clean(page, "tracker-connect-server");
      await page.getByLabel("Your Jira server").fill(`https://${host}`);
      await page.getByRole("button", { name: "Check", exact: true }).click();
      await expect(page.getByText(`Reached Jira Data Center at ${host}.`)).toBeVisible();
      await clean(page, "tracker-connect-server");
      await page.getByRole("button", { name: "Next", exact: true }).click();
      await page.getByText("How often to check, token renewal and the webhook").click();
      await clean(page, "tracker-connect-server");
      await page.getByRole("button", { name: "Connect", exact: true }).click();
      const webhook = page.getByRole("dialog", { name: `Webhook for ${host}` });
      await expect(webhook.getByTestId("secret-key")).toContainText("/doorbell/");
      await picture(page, "webhook-dialog");
      expect(await overflow(page)).toBeLessThanOrEqual(0);
      expect(await serious(page)).toEqual([]);
      await webhook.getByRole("button", { name: "I have saved it" }).click();
      await webhook.getByRole("button", { name: "Close anyway" }).click();
      await clean(page, "connected-done");
    });

    test("a connected server's sign-in-username switch and its warning", async ({ page }) => {
      await open(page, CHAT_PLATFORMS, scheme, { integrations: true });
      await expect(page.getByRole("switch", { name: "Recognise people by their sign-in username" })).toBeChecked();
      await expect(page.getByText("No member of Acme Labs has a username from this sign-in service yet.")).toBeVisible();
      await page.getByRole("switch", { name: "Recognise people by their sign-in username" }).scrollIntoViewIfNeeded();
      await picture(page, "server-settings");
      expect(await overflow(page)).toBeLessThanOrEqual(0);
      expect(await serious(page)).toEqual([]);
    });

    test("connecting the agent's account: account, projects, access", async ({ page }) => {
      const calls = await open(page, AGENT_CHATS, scheme);
      await toToken(page);
      await clean(page, "tracker-attach");
      await clean(page, "tracker-attach-account");
      await page.getByRole("button", { name: "Next", exact: true }).click();
      await page.getByRole("checkbox", { name: "Network" }).check();
      await expect(page.getByTestId("tracker-attach-projects")).toContainText("Showing all 2 projects Daneel's account can browse");
      await expect(page.getByTestId("tracker-attach-projects")).toContainText("Daneel can listen in up to 50 projects (1 chosen)");
      await clean(page, "tracker-attach-projects");
      await page.getByRole("button", { name: "Next", exact: true }).click();
      await clean(page, "tracker-attach-access");
      await page.getByRole("button", { name: "Connect", exact: true }).click();
      await expect(page.getByTestId("tracker-attach")).toHaveCount(0);
      expect(calls.find((c) => c.key === `POST /v1/agents/${agent.id}/presences`)?.body).toEqual({
        integration_id: integration.id, mode: "dedicated", connection: { token: "jira-token" }, setup: { projects: ["NET"] },
      });
      // The token is not left in the browser: not in storage, not in the address.
      expect(await page.evaluate(() => JSON.stringify([{ ...localStorage }, { ...sessionStorage }, location.href]))).not.toContain("jira-token");
    });

    test("a member reads why only owners connect it", async ({ page }) => {
      await open(page, AGENT_CHATS, scheme, { member: true });
      await expect(page.getByRole("button", { name: "Connect Daneel's Jira Data Center account" })).toBeDisabled();
      await expect(page.getByText(/^Only owners of Main workspace can give Daneel its own Jira Data Center account/)).toBeVisible();
      expect(await overflow(page)).toBeLessThanOrEqual(0);
      expect(await serious(page)).toEqual([]);
    });

    test("the tracker row and the account's renewal line", async ({ page }) => {
      await open(page, AGENT_CHATS, scheme, { attached: true });
      const row = page.getByTestId("tracker-presence-row");
      await expect(row).toContainText("The token no longer works");
      await expect(row.getByRole("button", { name: "Replace token" })).toBeVisible();
      await expect(row.getByTestId("account-renewal-line")).toContainText("This server doesn't let a token renew itself.");
      await clean(page, "tracker-presence-row");

      await page.goto(ACCOUNTS);
      await expect(page.getByText(`Used by Daneel to answer tags on ${host}`)).toBeVisible();
      await clean(page, "account-renewal-line");
    });

    test("the expiry item in Needs you replaces the token", async ({ page }) => {
      await open(page, OVERVIEW, scheme);
      await expect(page.getByRole("link", { name: "Replace token" })).toHaveAttribute("href", `/o/acme/w/main/apps?tab=accounts&reconnect=${presence.connection.id}`);
      expect(await overflow(page)).toBeLessThanOrEqual(0);
      expect(await serious(page)).toEqual([]);
    });
  });
}
