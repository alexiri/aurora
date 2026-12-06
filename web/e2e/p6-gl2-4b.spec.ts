import { expect, test, type Page } from "@playwright/test";
import { mkdirSync } from "node:fs";

import { mockAccess } from "./support/access";
import { agent, id, mockApi, org, ws } from "./support/mock-api";
import { serious } from "./support/axe";
import { overflow } from "./support/open";

// P6-GL2-4B (14 §17, D-574): roles, one line per tool, the raw and push cards and the conversion review at 390 px in both
// themes: no horizontal scroll, axe clean (serious and critical), and the rule that no control is per route. The API is
// mocked. Screenshots stay outside the repo.

const SHOTS = "/tmp/claude-1000/-home-alex-agent-platform-aurora/34ac6054-8f93-416b-9e19-2038a20c4ae5/scratchpad/p6-gl2-4b";
mkdirSync(SHOTS, { recursive: true });

const C_GL = id(60);
const ROLES = [
  { id: "reader", name: "Reader", description: "Read, change nothing.", tools: ["get_mr"] },
  { id: "contributor", name: "Contributor", description: "Comment, and open and update merge requests.", tools: ["get_mr", "comment", "merge"] },
  { id: "maintainer", name: "Maintainer", description: "Everything a contributor does, and merge.", tools: ["get_mr", "comment", "merge"] },
];
const route = (rid: string, summary: string, methods: string[], path: string) => ({ id: rid, summary, methods, path });
const glTools = [
  { id: "get_mr", name: "Read merge requests", group: "read", description: "Look at merge requests and their discussions.", approval: null, default: "on", fallback: false, methods: ["GET"], host: "gitlab.example.org", path: "/api/v4/**", wildcard: false,
    routes: [route("get_mr_a", "Show a merge request", ["GET"], "/api/v4/projects/*/merge_requests/*"), route("get_mr_b", "List the discussions of a merge request", ["GET"], "/api/v4/projects/*/merge_requests/*/discussions")] },
  { id: "other_reads", name: "Other reads", group: "read", description: "Reads no other tool covers.", approval: null, default: "off", fallback: true, methods: ["GET"], host: "gitlab.example.org", path: "/api/v4/**", wildcard: false,
    routes: [route("or_a", "Any other read", ["GET"], "/api/v4/**")] },
  { id: "comment", name: "Comment", group: "write", description: "Comments, discussions and replies on issues, merge requests and commits.", approval: null, default: "on", fallback: false, methods: ["POST"], host: "gitlab.example.org", path: "/api/v4/**", wildcard: false,
    routes: [route("c_a", "Comment on an issue", ["POST"], "/api/v4/projects/*/issues/*/notes"), route("c_b", "Reply to a discussion", ["POST"], "/api/v4/projects/*/merge_requests/*/discussions/*/notes")] },
  { id: "merge", name: "Merge", group: "write", description: "Merge a merge request.", approval: "ask", default: "on", fallback: false, methods: ["PUT"], host: "gitlab.example.org", path: "/api/v4/**", wildcard: false,
    routes: [route("m_a", "Merge a merge request", ["PUT"], "/api/v4/projects/*/merge_requests/*/merge")] },
  { id: "other_changes", name: "Other changes", group: "write", description: "Changes no other tool covers.", approval: "always", default: "on", fallback: true, methods: ["POST", "PUT"], host: "gitlab.example.org", path: "/api/v4/**", wildcard: false,
    routes: [route("oc_a", "Any other change", ["POST", "PUT"], "/api/v4/**")] },
];
const who = { agent: { id: agent.id, name: agent.name, handle: agent.handle }, workspace: { id: ws.id, name: ws.name } };

async function mockGitLab(page: Page) {
  await mockAccess(page);
  await page.route("**/v1/**", async (r) => {
    const p = new URL(r.request().url()).pathname;
    const json = (b: unknown) => r.fulfill({ status: 200, contentType: "application/json", body: JSON.stringify(b) });
    if (p === `/v1/workspaces/${ws.id}/accounts`)
      return json({
        items: [
          {
            ref: { type: "connection", id: C_GL }, kind: "app", name: "gitlab-prod", scope: "workspace", levels: ["read", "ask", "act"], roles: ROLES, max_role_id: "maintainer",
            app: { app_id: "gitlab", name: "GitLab", custom_only: false }, health: { state: "working" }, can: { give_access: true, change_access: true, manage: true }, given: true,
            agents: [{ ...who, level: "role", role_id: "contributor", ask_changes: true, always_allowed: [{ tool_id: "comment", name: "Comment" }] }],
          },
        ],
        next_cursor: null,
      });
    if (p === "/v1/apps/gitlab") return json({ app_id: "gitlab", name: "GitLab", package_id: "gitlab", package_version: "2.0.0", available: true, connection_count: 1, description: "", has_dark_icon: true, connect: [], credentials: [], hosts: [], metadata: [], oauth_clients: [], tools: glTools });
    if (p === `/v1/agents/${agent.id}/apps/gitlab/access`)
      return json({
        accounts: [{ ref: { type: "connection", id: C_GL }, name: "gitlab-prod", tools: glTools.map((t) => ({ tool_id: t.id, name: t.name, description: t.description, access: t.group, decision: t.default === "off" ? "block" : t.approval ? "ask" : "allow", own: t.default === "off" ? "block" : t.approval ? "ask" : "allow", approval: t.approval, default: t.default, routes: t.routes.map((x) => ({ route_id: x.id, summary: x.summary, methods: x.methods, path: x.path })) })) }],
      });
    if (p === `/v1/agents/${agent.id}/grants`)
      return json({ secrets: [], converted_by_app: [], connections: [{ id: id(990), agent_id: agent.id, connection_id: C_GL, created_at: "2026-01-01T00:00:00Z", mode: "role", role_id: "contributor", ask_changes: true, allow_tools: ["comment"], ask_tools: [], ask_timeout_secs: null, compiled: { allow_tools: ["get_mr"], ask_tools: ["comment", "merge"] }, lowered_by_limit: { org_name: "Acme", at: "2026-12-01T10:00:00Z" } }] });
    return r.fallback();
  });
}

async function check(page: Page, name: string, scheme: string) {
  expect(await overflow(page), `${name}: horizontal scroll`).toBeLessThanOrEqual(0);
  expect(await serious(page), `${name}: axe`).toEqual([]);
  await page.screenshot({ path: `${SHOTS}/${name}-${scheme}.png`, fullPage: true });
}

for (const scheme of ["light", "dark"] as const) {
  test.describe(`P6-GL2-4B, 390 px, ${scheme}`, () => {
    test.use({ viewport: { width: 390, height: 844 } });

    test("role controls and an opened line: no control inside the line", async ({ page }) => {
      await mockGitLab(page);
      await page.emulateMedia({ colorScheme: scheme });
      await page.goto("/o/acme/w/main/agents/daneel?tab=access");
      const row = page.getByRole("listitem", { name: "gitlab-prod" });
      await expect(row.getByRole("combobox", { name: /'s access to gitlab-prod$/ })).toHaveValue("role:contributor");
      await expect(row.getByRole("combobox", { name: /when it changes something/ })).toHaveValue("ask");
      await expect(row).toContainText("Always allowed: Comment");
      // (P6-GL2-4C) A grant an organization's limit lowered says so.
      await expect(row.getByTestId("lowered-by-limit")).toContainText("Lowered by Acme's limit.");
      await check(page, "role-controls", scheme);
      await row.getByRole("combobox", { name: /'s access to gitlab-prod$/ }).selectOption("__exactly");
      const table = row.getByRole("region", { name: /^What Daneel can do in GitLab/ });
      await expect(table.getByLabel(/: what happens$/)).toHaveCount(glTools.length);
      await expect(table).toContainText("This turns Contributor into Custom");
      const fold = table.getByText("What it covers").first();
      await fold.click();
      const details = fold.locator("xpath=ancestor::details[1]");
      await expect(details.getByRole("combobox")).toHaveCount(0);
      await expect(details.getByRole("radio")).toHaveCount(0);
      await expect(table.getByLabel("Other changes: what happens").locator("option")).toHaveText(["Asks you", "Blocked"]);
      await expect(table.getByLabel("Other reads: what happens").locator("option")).toHaveText(["Off", "Allowed", "Asks you"]);
      await check(page, "opened-line", scheme);
    });

    test("(P6-GL2-4C) the organization's limit dialog lists every role and can raise the limit", async ({ page }) => {
      const C_ORG = id(71);
      const patches: Record<string, unknown>[] = [];
      await mockApi(page);
      await page.route("**/v1/**", async (r) => {
        const p = new URL(r.request().url()).pathname;
        const m = r.request().method();
        const json = (b: unknown) => r.fulfill({ status: 200, contentType: "application/json", body: JSON.stringify(b) });
        // The account lists only the roles up to its limit (Contributor); the app lists all three.
        if (p === `/v1/orgs/${org.id}/accounts`)
          return json({
            items: [{ ref: { type: "connection", id: C_ORG }, kind: "app", name: "gitlab-org", scope: "organization", levels: ["read", "ask"], roles: ROLES.slice(0, 2), max_role_id: "contributor", app: { app_id: "gitlab", name: "GitLab", custom_only: false }, health: { state: "working" }, agents: [], can: { give_access: true, change_access: true, manage: true }, given: true }],
            next_cursor: null,
          });
        if (p === "/v1/apps/gitlab") return json({ app_id: "gitlab", name: "GitLab", roles: ROLES, tools: glTools, connect: [], credentials: [], hosts: [], metadata: [], oauth_clients: [] });
        if (p === `/v1/connections/${C_ORG}/limit-preview`) return json({ lowered: [] });
        if (p === `/v1/connections/${C_ORG}` && m === "PATCH") {
          patches.push(r.request().postDataJSON() as Record<string, unknown>);
          return json({ id: C_ORG });
        }
        return r.fallback();
      });
      await page.emulateMedia({ colorScheme: scheme });
      await page.goto("/o/acme/apps?tab=accounts");
      const row = page.getByRole("listitem", { name: "gitlab-org" });
      await row.getByRole("button", { name: "Change the limit of gitlab-org" }).click();
      const dlg = page.getByRole("dialog", { name: "Limit for gitlab-org" });
      await expect(dlg.getByRole("radio", { name: /Maintainer/ })).toBeVisible();
      await dlg.getByText("Maintainer", { exact: true }).click();
      await expect(dlg.getByRole("radio", { name: /Maintainer/ })).toBeChecked();
      await check(page, "limit-dialog-roles", scheme);
      await dlg.getByRole("button", { name: /^(Save|Raise)/ }).click();
      await expect(dlg).toBeHidden();
      expect(patches).toEqual([{ max_role_id: "maintainer" }]);
    });

    test("the raw card and the push card", async ({ page }) => {
      const future = new Date(Date.now() + 14 * 60_000).toISOString();
      const base = { org_id: id(1), workspace_id: ws.id, status: "pending", created_at: new Date().toISOString(), deadline: future, host: "gitlab.example.org", method: "POST", app_id: "gitlab", agent: { id: agent.id, handle: agent.handle, name: agent.name }, parked: false, can_always_allow: false };
      const sentence = (action: string) => ({ agent: { id: agent.id, name: agent.name }, action, app: { app_id: "gitlab", name: "GitLab" } });
      const raw = { ...base, id: id(801), path: "/api/v4/projects/1/some/odd/endpoint", sentence: sentence("send a request Aurora has no description for"), tool: { id: "other_changes", name: "Other changes" }, asked_by: { kind: "package", app_id: "gitlab", tool_id: "other_changes", always: true },
        summary: { source: "template", raw: true, title: "send a request Aurora has no description for", fields: [{ label: "Method", value: "POST" }, { label: "Path", value: "/api/v4/projects/1/some/odd/endpoint/with/a/very/long/name/that/must/wrap/inside/the/card" }, { label: "Query", value: "state=opened\nscope=all" }, { label: "Body", value: '{"title":"x","description":"a long text that stays whole and scrolls inside its own region, never cut"}' }] } };
      const push = { ...base, id: id(802), path: "/group/web.git/git-receive-pack", sentence: sentence("Delete or overwrite"),
        summary: { source: "template", title: "Delete or overwrite", fields: [{ label: "Repository", value: "group/web" }, { label: "Branches and tags", value: "created refs/heads/feature/a-long-branch-name-that-must-wrap-at-narrow-widths\ndeleted refs/heads/old\nmoved refs/tags/v1 to another commit\nA forced update looks like any update; no file is shown.", block: { lines: 4 } }] } };
      await mockApi(page);
      await page.route("**/v1/**", async (r) => {
        const p = new URL(r.request().url()).pathname;
        if (r.request().method() === "GET" && p === `/v1/workspaces/${ws.id}/approvals`) return r.fulfill({ status: 200, contentType: "application/json", body: JSON.stringify({ items: [raw, push], next_cursor: null }) });
        return r.fallback();
      });
      await page.emulateMedia({ colorScheme: scheme });
      await page.goto("/o/acme/w/main/approvals");
      await expect(page.getByTestId("push-rows")).toBeVisible();
      await expect(page.getByRole("button", { name: /Always allow|Answer later/ })).toHaveCount(0);
      // (P6-GL2-4C) The raw card's sentence is English and the app's "asks" line is said once.
      await expect(page.getByText(/Daneel wants to send a request Aurora has no description for in GitLab/).first()).toBeVisible();
      await expect(page.getByText(/This app (always )?asks before this action/)).toHaveCount(1);
      await expect(page.getByTestId("push-rows").locator('[data-tone="danger"]')).toHaveCount(2);
      await expect(page.getByRole("group", { name: "Body" })).toContainText("never cut");
      await check(page, "raw-and-push-cards", scheme);
    });

    test("the conversion review", async ({ page }) => {
      const pkgId = id(710);
      const pkg = { id: pkgId, package_id: "gitlab", version: "2.0.0", contract: 1, publisher: "aurora", digest: "d".repeat(64), signer: { kind: "unsigned" }, source: "builtin", origin: "aurora", summary: null, reaches: [], reaches_more: 0, apps: [{ app_id: "gitlab", name: "GitLab" }], status: "pending_approval", status_reason: "converts_grants", violations: [], host_claims: [], permissions: { hooks: [], egress: {}, context: [] },
        widenings: [{ kind: "route", detail: "GitLab: Comment now also reaches replies on commits" }], approved_by: null, approved_at: null, created_at: "2026-01-01T00:00:00Z",
        impact: { major_upgrade: false, from_version: "1.20.0", connections_total: 2, connections_needing_reauth: 0, grants_to_convert: 12, grants_asking_more: 5, rules_block_rewritten: 2, rules_inert: 1, routes_added: 9, tools_converted: 57, approvals_expired: 3, by_app: [{ app_id: "gitlab", connections: 2, needing_reauth: 0, grants_to_convert: 12, grant_workspaces: 4, asking_more_tools: [{ id: "merge", name: "Merge" }, { id: "delete_or_overwrite", name: "Delete or overwrite" }] }] } };
      await mockApi(page);
      await page.route("**/v1/**", async (r) => {
        const p = new URL(r.request().url()).pathname;
        if (p === `/v1/admin/plugins/${pkgId}`) return r.fulfill({ status: 200, contentType: "application/json", body: JSON.stringify(pkg) });
        return r.fallback();
      });
      await page.emulateMedia({ colorScheme: scheme });
      await page.goto(`/admin/apps/packages/${pkgId}`);
      await expect(page.getByRole("status", { name: "Access conversion" })).toContainText("Switching it on converts access");
      await expect(page.getByRole("button", { name: "Approve and convert" })).toBeVisible();
      await check(page, "conversion-review", scheme);
    });
  });
}
