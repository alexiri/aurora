import { expect, test, type Page } from "@playwright/test";

import { Gitlab, type GlUser } from "./support/gitlab";
import {
  activity,
  agentChats,
  ensureConnector,
  ensurePersonalPlacement,
  newOrgWithAgent,
  PLACEMENT_ADMIN,
  signIn,
  stack,
  type Agent,
  type Person,
} from "./support/instance-stack";

// P6-ICH-4 (`13 §5.14`, D-533(i), SEC-183): one real GitLab CE server that an instance admin connected for every
// organization. Agents of two organizations each connect their own GitLab account; a tag of one account wakes that
// account's agent only. The tracker connector polls the account's real to-do list; the agents run on the fake harness
// in real sandbox Pods and answer in the real issue. Run it with `scripts/e2e/instance-integrations.sh`.

test.describe.configure({ mode: "serial" });

const run = Date.now().toString(36).slice(-5);
const NAME_A = `Physics ${run}`;
const NAME_B = `Chemistry ${run}`;

let gl: Gitlab;
let admin: Person;
let pat: Person;
let daneel: Agent;
let giskard: Agent;
let botA: GlUser;
let botB: GlUser;
/** The person who tags: a GitLab account the instance admin links to `pat`. */
let tagger: GlUser;
let project = 0;
let integration = { id: "", label: "" };

async function connectAccount(page: Page, agent: Agent, bot: GlUser) {
  await page.goto(agentChats(agent));
  await page.getByRole("button", { name: `Connect ${agent.name}'s GitLab account` }).click({ timeout: 60_000 });
  const dialog = page.getByTestId("tracker-attach");
  await dialog.getByLabel("Token", { exact: true }).fill(bot.token);
  await dialog.getByRole("button", { name: "Check", exact: true }).click();
  await expect(dialog.getByRole("status").filter({ hasText: `This is @${bot.username}` })).toBeVisible({ timeout: 30_000 });
  await dialog.getByRole("button", { name: "Next", exact: true }).click();
  await expect(dialog.getByTestId("tracker-attach-access")).toBeVisible();
  await dialog.getByRole("button", { name: "Connect", exact: true }).click();
  await expect(dialog).toHaveCount(0, { timeout: 60_000 });
  await expect(page.getByRole("list", { name: "Presence list" })).toContainText(`Tag ${bot.username} on ${stack.gitlabHost} to talk to ${agent.name}.`, {
    timeout: 30_000,
  });
}

/** Tags `bot` in a new issue; only its agent may answer, in that issue, as that account. */
async function tagWakesOnly(
  woken: { agent: Agent; bot: GlUser },
  idle: { agent: Agent; bot: GlUser },
  text: string,
) {
  const mine = await activity(pat, woken.agent);
  const other = await activity(pat, idle.agent);
  const iid = await gl.issue(tagger, project, `tag ${text}`);
  await gl.comment(tagger, project, iid, `@${woken.bot.username} [[say: ${text}]]`);
  await expect
    .poll(
      async () => {
        const answer = (await gl.notes(project, iid)).find((n) => n.author.username === woken.bot.username && n.body.includes(text) && !n.body.includes("[[say"));
        return answer ? "answered" : JSON.stringify((await gl.notes(project, iid)).map((n) => [n.author.username, n.body]));
      },
      { message: `${woken.agent.name} answers "${text}" as @${woken.bot.username}`, timeout: 4 * 60_000, intervals: [2_000, 5_000] },
    )
    .toBe("answered");
  await expect.poll(() => activity(pat, woken.agent)).not.toBe(mine);
  // Two more polls of every account's to-do list, so a late wake of the other agent would show.
  await pat.page.waitForTimeout(40_000);
  expect(await activity(pat, idle.agent), `${idle.agent.name} was not woken`).toBe(other);
  expect((await gl.notes(project, iid)).filter((n) => n.author.username === idle.bot.username)).toEqual([]);
}

test.beforeAll(async ({ browser }) => {
  test.skip(!stack.gitlabHost, "needs a throwaway stack: scripts/e2e/instance-integrations.sh gitlab");
  test.setTimeout(5 * 60_000);
  gl = await Gitlab.connect();
  botA = await gl.user(`daneel-bot-${run}`);
  botB = await gl.user(`giskard-bot-${run}`);
  tagger = await gl.user(`tagger-${run}`);
  project = await gl.project(`ich-${run}`, [botA, botB, tagger]);

  admin = await signIn(browser, PLACEMENT_ADMIN);
  await ensurePersonalPlacement(admin);
  await ensureConnector(admin, "gitlab", {});
  // C-1185: the agent's account is a connection of the GitLab app on this server, so the instance admin registers the
  // server once for every organization (Admin > Self-hosted apps).
  const known = await admin.api.get<{ items: { app_id: string; host: string }[] }>("/v1/admin/app-instances");
  if (!known.items.some((i) => i.app_id === "gitlab" && i.host === stack.gitlabHost)) {
    await admin.api.call("POST", "/v1/admin/app-instances", { app_id: "gitlab", host: stack.gitlabHost, label: "CERN GitLab" });
  }
  // A server is bound once: an earlier run's connection to this throwaway GitLab goes first.
  const connected = await admin.api.get<{ items: { id: string; tenant_label: string }[] }>("/v1/admin/channel-integrations?scope=instance&limit=100");
  for (const old of connected.items.filter((i) => i.tenant_label === stack.gitlabHost)) {
    await admin.api.call("DELETE", `/v1/channel-integrations/${old.id}`);
  }
  pat = await signIn(browser, `pat-gl-${run}@example.test`);
  daneel = await newOrgWithAgent(pat, NAME_A, "Operations", "Daneel");
  giskard = await newOrgWithAgent(pat, NAME_B, "Laboratory", "Giskard");
});

test.afterAll(async () => {
  for (const p of [admin, pat]) await p?.context.close();
});

test("1. the instance admin connects the GitLab server once for every organization", async () => {
  test.setTimeout(5 * 60_000);
  const page = admin.page;
  await page.goto("/admin/chat-platforms");
  await page.getByRole("button", { name: "Manage GitLab" }).first().click();
  await page.getByTestId("instance-integrations").getByRole("button", { name: "Connect for organizations" }).click();
  const dialog = page.getByTestId("instance-connect");
  await dialog.getByLabel("Your GitLab server").fill(`https://${stack.gitlabHost}`);
  await dialog.getByRole("button", { name: "Check", exact: true }).click();
  await expect(dialog.getByText(`Reached GitLab at ${stack.gitlabHost}.`)).toBeVisible({ timeout: 60_000 });
  await dialog.getByRole("button", { name: "Next", exact: true }).click();
  await dialog.getByText("How often to check, token renewal and the webhook").click();
  await dialog.getByLabel("Check interval (seconds)").fill("15");
  await dialog.getByRole("button", { name: "Next", exact: true }).click();
  await expect(dialog.getByRole("radio", { name: /Every organization/ })).toBeChecked();
  const response = page.waitForResponse((r) => r.url().endsWith("/v1/admin/channel-integrations") && r.request().method() === "POST");
  await dialog.getByRole("button", { name: "Connect", exact: true }).click();
  const created = (await (await response).json()) as { id: string; tenant_label: string; org_id: string | null; serves: string; status: string };
  expect(created).toMatchObject({ org_id: null, serves: "all", status: "active" });
  integration = { id: created.id, label: created.tenant_label };
  // The webhook is shown once; this journey polls, so it is not set up.
  await page.getByRole("button", { name: "I have saved it" }).click();
  await page.getByRole("button", { name: "Close anyway" }).click();
  await expect(page.getByTestId("connected-done")).toContainText("is ready");
  await page.getByRole("dialog").getByRole("button", { name: "Done" }).click();
  await expect(page.getByTestId("instance-integrations").getByRole("table")).toContainText("Every organization");
});

test("2. an agent of each organization connects its own account", async () => {
  test.setTimeout(8 * 60_000);
  await connectAccount(pat.page, daneel, botA);
  await connectAccount(pat.page, giskard, botB);
  for (const [agent, org] of [[daneel, NAME_A], [giskard, NAME_B]] as const) {
    const presences = (await pat.api.get<{ items: { integration_id: string; status: string; served?: boolean }[] }>(`/v1/agents/${agent.id}/presences`)).items;
    expect(presences, org).toMatchObject([{ integration_id: integration.id, status: "active", served: true }]);
  }
  // Each organization sees its own use of the one server, which it did not connect.
  for (const agent of [daneel, giskard]) {
    await pat.page.goto(`/o/${agent.org.slug}/chat-platforms`);
    const row = pat.page.getByTestId("org-instance-row").filter({ hasText: integration.label });
    await expect(row).toContainText("Connected by your instance admins", { timeout: 30_000 });
    // (FIX-314, C-1231) Its own agent on it, and not the other organization's.
    const onIt = row.getByRole("list", { name: `Agents on ${integration.label}` });
    await expect(onIt.getByRole("listitem")).toHaveCount(1);
    await expect(onIt.getByRole("link", { name: agent.name })).toBeVisible();
  }
  // The tagger's GitLab account is pat's, as the instance admin linked it (C-1218): pat may use both agents, so only
  // the tagged account decides who wakes.
  await admin.api.call("POST", `/v1/channel-integrations/${integration.id}/user-links`, {
    platform_user_ref: String(tagger.id),
    user_id: pat.userId,
  });
});

test("3. a tag of B's account wakes B's agent only", async () => {
  test.setTimeout(8 * 60_000);
  await tagWakesOnly({ agent: giskard, bot: botB }, { agent: daneel, bot: botA }, `only B ${run}`);
});

test("4. and a tag of A's account wakes A's agent only", async () => {
  // The positive control of step 3: A's agent was reachable all along, it was just not tagged.
  test.setTimeout(8 * 60_000);
  await tagWakesOnly({ agent: daneel, bot: botA }, { agent: giskard, bot: botB }, `only A ${run}`);
});
