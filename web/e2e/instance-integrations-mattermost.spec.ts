import { expect, test, type Page } from "@playwright/test";

import {
  activity,
  agentChats,
  confirmLink,
  ensureConnector,
  ensurePersonalPlacement,
  Mattermost,
  newOrgWithAgent,
  PLACEMENT_ADMIN,
  signIn,
  stack,
  type Agent,
  type Dm,
  type MmPost,
  type Org,
  type Person,
} from "./support/instance-stack";

// P6-ICH-4 (`13 §5.14`, D-532, D-533, SEC-183): the owner's case against a real stack. Two organizations (A and B) share
// one real Mattermost team that an instance admin connected for every organization; the agents run on the fake harness
// in real sandbox Pods and answer through the real connector. Run it with `scripts/e2e/instance-integrations.sh`
// (a throwaway kind cluster and a throwaway Mattermost). Setup data (organizations, workspaces, agents) is made through
// the API; everything about the integration is done in the dashboard, and everything a person says is said in Mattermost.

test.describe.configure({ mode: "serial" });

const run = Date.now().toString(36).slice(-5);
const NAME_A = `Physics ${run}`;
const NAME_B = `Chemistry ${run}`;

let mm: Mattermost;
let admin: Person;
/** In both organizations: owns A's and B's workspace. */
let pat: Person;
/** In B only (besides the personal organization every person gets, which has no agent on the integration). */
let bo: Person;
let daneel: Agent;
let giskard: Agent;
let patDm: Dm;
let boDm: Dm;
let patMm: Awaited<ReturnType<Mattermost["person"]>>;
let team1: { id: string; name: string; display_name: string };
let team2: { id: string; name: string; display_name: string };
let bot1: Awaited<ReturnType<Mattermost["bot"]>>;
let bot2: Awaited<ReturnType<Mattermost["bot"]>>;
/** The instance integration made in step 1, and the organization integration that step 5 promotes. */
let shared = { id: "", label: "" };
let promoted = { id: "", label: "" };

const optionA = () => `${daneel.name} (@${daneel.handle}) · ${daneel.ws.name} · ${NAME_A}`;
const optionB = () => `${giskard.name} (@${giskard.handle}) · ${giskard.ws.name} · ${NAME_B}`;
const says = (text: string) => (p: MmPost) => p.message.includes(text) && !p.message.includes("[[say");
const CANT = `Giskard can't answer here any more.`;

/** The dialog that connects a Mattermost team: the server and the bot token, Check, the team. */
async function fillTeam(page: Page, bot: { token: string }, team: string) {
  const dialog = page.getByRole("dialog");
  await dialog.getByLabel("Your Mattermost server").fill(stack.mmServer);
  await dialog.getByLabel("Bot access token", { exact: true }).fill(bot.token);
  await dialog.getByRole("button", { name: "Check", exact: true }).click();
  await dialog.getByLabel("Team").selectOption(team);
  return dialog;
}

/** Attach the agent with the shared bot of the connection named `label`, on the agent's own Chats tab. */
async function attachShared(page: Page, agent: Agent, label: string) {
  await page.goto(agentChats(agent));
  const mode = page.getByLabel("Identity");
  const integration = page.getByLabel("Integration");
  await expect(integration.or(mode).first()).toBeVisible({ timeout: 60_000 });
  const value = await integration.locator("option", { hasText: label }).getAttribute("value");
  await integration.selectOption(value!);
  await mode.selectOption("shared");
  await page.getByRole("button", { name: "Attach", exact: true }).click();
  await expect(page.getByRole("list", { name: "Presence list" })).toContainText(label, { timeout: 30_000 });
}

/** The organization's row of a connection the instance admins made. */
async function orgRow(page: Page, org: Org, label: string) {
  await page.goto(`/o/${org.slug}/chat-platforms`);
  const row = page.getByTestId("org-instance-row").filter({ hasText: label });
  await expect(row).toBeVisible({ timeout: 30_000 });
  return row;
}

/** A DM that one agent alone must answer: the answer arrives, and only that agent did any work. */
async function answeredBy(dm: Dm, text: string, who: { agent: Agent; owner: Person }, notWoken: { agent: Agent; owner: Person }) {
  const mine = await activity(who.owner, who.agent);
  const other = await activity(notWoken.owner, notWoken.agent);
  const before = await dm.say(`[[say: ${text}]]`);
  await dm.next(before, says(text), `the answer "${text}"`);
  await expect.poll(() => activity(who.owner, who.agent), { message: `${who.agent.name} ran the turn` }).not.toBe(mine);
  expect(await activity(notWoken.owner, notWoken.agent), `${notWoken.agent.name} was not woken`).toBe(other);
}

test.beforeAll(async ({ browser }) => {
  test.skip(!stack.mmServer, "needs a throwaway stack: scripts/e2e/instance-integrations.sh");
  test.setTimeout(5 * 60_000);
  mm = await Mattermost.connect();
  team1 = await mm.team(`cern-${run}`, `CERN ${run}`);
  team2 = await mm.team(`second-${run}`, `Second ${run}`);
  bot1 = await mm.bot(`aurora${run}`, [team1.id]);
  bot2 = await mm.bot(`other${run}`, [team2.id]);
  patMm = await mm.person(`pat${run}`, [team1.id, team2.id]);
  const boMm = await mm.person(`bo${run}`, [team1.id]);
  patDm = await mm.dm(patMm, bot1);
  boDm = await mm.dm(boMm, bot1);

  admin = await signIn(browser, PLACEMENT_ADMIN);
  await ensurePersonalPlacement(admin);
  // The only connector setting the stack needs: Mattermost reaches the callbacks by another address than the browser.
  await ensureConnector(admin, "mattermost", { public_url: `${stack.callbacks}/mattermost` });
  pat = await signIn(browser, `pat-${run}@example.test`);
  bo = await signIn(browser, `bo-${run}@example.test`);
  daneel = await newOrgWithAgent(pat, NAME_A, "Operations", "Daneel");
  giskard = await newOrgWithAgent(pat, NAME_B, "Laboratory", "Giskard");
  // bo joins B by invitation, then becomes an owner of B's workspace in their own right.
  const invited = await pat.api.call<{ id: string; link?: string | null }>("POST", `/v1/orgs/${giskard.org.id}/invitations`, {
    email: bo.email,
    role: "member",
    workspace_ids: [giskard.ws.id],
  });
  const link = invited.link ?? (await pat.api.get<{ link: string }>(`/v1/invitations/${invited.id}/link`)).link;
  await bo.api.call("POST", "/v1/invitations/accept", { token: new URL(link).searchParams.get("token") });
  await pat.api.call("POST", `/v1/workspaces/${giskard.ws.id}/access/by-email`, { email: bo.email, role: "owner" });
});

test.afterAll(async () => {
  for (const p of [admin, pat, bo]) await p?.context.close();
});

test("1. the instance admin connects the team once for every organization; A and B each attach an agent", async () => {
  test.setTimeout(5 * 60_000);
  const page = admin.page;
  await page.goto("/admin/chat-platforms");
  await page.getByRole("button", { name: "Manage Mattermost" }).first().click();
  const section = page.getByTestId("instance-integrations");
  await section.getByRole("button", { name: "Connect for organizations" }).click();
  const dialog = await fillTeam(page, bot1, team1.name);
  await dialog.getByRole("button", { name: "Next", exact: true }).click();
  await expect(dialog.getByTestId("instance-who-uses")).toBeVisible();
  await expect(dialog.getByRole("radio", { name: /Every organization/ })).toBeChecked();
  const response = page.waitForResponse((r) => r.url().endsWith("/v1/admin/channel-integrations") && r.request().method() === "POST");
  await dialog.getByRole("button", { name: "Connect", exact: true }).click();
  const created = (await (await response).json()) as { id: string; tenant_label: string; org_id: string | null; serves: string; status: string };
  expect(created).toMatchObject({ org_id: null, serves: "all", status: "active" });
  shared = { id: created.id, label: created.tenant_label };
  await expect(page.getByTestId("connected-done")).toContainText(`connected as @${bot1.username}`);
  await dialog.getByRole("button", { name: "Done" }).click();
  await expect(section.getByRole("table")).toContainText("Every organization");

  // Both organizations see the one connection, offered and in use; neither connected it.
  for (const agent of [daneel, giskard]) {
    const row = await orgRow(pat.page, agent.org, shared.label);
    await expect(row).toContainText("Connected by your instance admins");
    await expect(row.getByRole("switch", { name: `Use in ${agent.org.name}` })).toBeChecked();
    await attachShared(pat.page, agent, shared.label);
  }
});

test("2. a person in both organizations gets the picker, each choice naming its organization", async () => {
  test.setTimeout(8 * 60_000);
  const url = await patDm.linkUrl(await patDm.say(`hello from ${run}`));
  await confirmLink(
    pat,
    url,
    bot1,
    (options) => {
      expect(options.filter((o) => !o.includes("will be added"))).toEqual(expect.arrayContaining([optionA(), optionB()]));
    },
    "", // decide later: the picker in the chat is what this step is about
  );

  const { post, actionId, options } = await patDm.picker(await patDm.say("who answers me?"));
  expect(options.map((o) => o.text).sort()).toEqual([optionA(), optionB()].sort());
  await patDm.pick(post.id, actionId, options.find((o) => o.text === optionA())!.value);
  await expect
    .poll(
      async () =>
        (await pat.api.get<{ items: { integration_id: string; agent_id: string }[] }>("/v1/me/dm-defaults")).items.find((d) => d.integration_id === shared.id)
          ?.agent_id,
      { message: "the picker's choice is saved", timeout: 60_000 },
    )
    .toBe(daneel.id);
  await answeredBy(patDm, `daneel of A ${run}`, { agent: daneel, owner: pat }, { agent: giskard, owner: pat });
});

test("3. a person in B only gets B's agent", async () => {
  test.setTimeout(8 * 60_000);
  const url = await boDm.linkUrl(await boDm.say("hello, I am bo"));
  let giskardOption = "";
  await confirmLink(bo, url, boDm.bot, (options) => {
    // Nothing of A is offered to bo.
    expect(options.filter((o) => o.includes(NAME_A))).toEqual([]);
    giskardOption = options.find((o) => o.startsWith(`${giskard.name} (@${giskard.handle}) · ${giskard.ws.name}`) && !o.includes("will be added")) ?? "";
    expect(giskardOption, options.join(" | ")).not.toBe("");
  });
  await bo.page.goto("/account/channels");
  const choice = bo.page.getByLabel("Agent that answers direct messages").first();
  await expect(choice).toBeVisible({ timeout: 30_000 });
  const offered = (await choice.locator("option").allTextContents()).map((s) => s.trim());
  expect(offered.filter((o) => o.includes(NAME_A))).toEqual([]);
  await choice.selectOption({ label: offered.find((o) => o.startsWith(`${giskard.name} (@${giskard.handle})`))! });
  await expect
    .poll(
      async () =>
        (await bo.api.get<{ items: { integration_id: string; agent_id: string }[] }>("/v1/me/dm-defaults")).items.find((d) => d.integration_id === shared.id)
          ?.agent_id,
      { message: "bo's default is Giskard", timeout: 30_000 },
    )
    .toBe(giskard.id);

  const beforeAll = new Set((await boDm.fromBot()).map((p) => p.id));
  await answeredBy(boDm, `giskard for bo ${run}`, { agent: giskard, owner: pat }, { agent: daneel, owner: pat });
  const menus = (await boDm.fromBot()).filter((p) => !beforeAll.has(p.id) && p.props?.attachments?.some((a) => a.actions?.some((x) => x.options?.length)));
  expect(menus, "no picker for a person with one agent here").toEqual([]);
});

test("4. B switches the team off: B's agent stops answering and says so; A's goes on; switched on, B's answers again", async () => {
  test.setTimeout(10 * 60_000);
  const page = pat.page;
  const row = await orgRow(page, giskard.org, shared.label);
  const use = row.getByRole("switch", { name: `Use in ${NAME_B}` });
  await use.click();
  const confirm = page.getByRole("dialog");
  await expect(confirm).toContainText("Your agents stop answering on");
  await expect(confirm).toContainText("Nothing is deleted.");
  await confirm.getByRole("button", { name: "Switch off" }).click();
  await expect(use).not.toBeChecked();
  await expect(use).toBeEnabled();
  // The agent's own page says it is paused for B.
  await page.goto(agentChats(giskard));
  await expect(page.getByRole("list", { name: "Presence list" }).getByTestId("presence-not-served")).toContainText(`Paused for ${NAME_B}`);

  const idle = await activity(pat, giskard);
  const off = await boDm.say(`[[say: while off ${run}]]`);
  const line = await boDm.next(off, (p) => p.message.includes(CANT), "the can't-answer line", 60_000);
  expect(line.message.trim()).toBe(CANT);
  // Nothing else arrives, and the agent did nothing.
  await bo.page.waitForTimeout(15_000);
  expect((await boDm.fromBot()).filter((p) => !off.has(p.id)).map((p) => p.message)).toEqual([line.message]);
  expect(await activity(pat, giskard), "Giskard ran nothing while B was off").toBe(idle);
  // A is untouched.
  await answeredBy(patDm, `daneel while B is off ${run}`, { agent: daneel, owner: pat }, { agent: giskard, owner: pat });

  const again = await orgRow(page, giskard.org, shared.label);
  const backOn = again.getByRole("switch", { name: `Use in ${NAME_B}` });
  await backOn.click();
  await expect(backOn).toBeChecked();
  await answeredBy(boDm, `giskard is back ${run}`, { agent: giskard, owner: pat }, { agent: daneel, owner: pat });
  // What was said while B was off is not answered afterwards.
  expect((await boDm.fromBot()).filter((p) => says(`while off ${run}`)(p))).toEqual([]);
});

test("5. A connects a second team; the instance admin promotes it, and B can use it with A's presence and links intact", async () => {
  test.setTimeout(12 * 60_000);
  // A's owner connects it for A, in A's own pages, and attaches Daneel on the done screen.
  const page = pat.page;
  await page.goto(`/o/${daneel.org.slug}/chat-platforms`);
  await page.getByRole("button", { name: "Connect Mattermost" }).first().click();
  const dialog = await fillTeam(page, bot2, team2.name);
  const response = page.waitForResponse((r) => /\/v1\/orgs\/[^/]+\/channel-integrations$/.test(r.url()) && r.request().method() === "POST");
  await dialog.getByRole("button", { name: "Connect", exact: true }).click();
  const created = (await (await response).json()) as { id: string; tenant_label: string; org_id: string; scope: string };
  expect(created).toMatchObject({ org_id: daneel.org.id, scope: "org" });
  promoted = { id: created.id, label: created.tenant_label };
  const done = page.getByTestId("connected-done");
  await done.getByLabel("Workspace", { exact: true }).selectOption({ label: daneel.ws.name });
  await done.getByLabel("Agent", { exact: true }).selectOption({ label: daneel.name });
  await done.getByRole("button", { name: "Attach with the shared bot" }).click();
  await expect(done.getByText(/Attached\./)).toBeVisible();

  const second = await mm.dm(patMm, bot2);
  const url = await second.linkUrl(await second.say("hello on the second team"));
  await confirmLink(pat, url, bot2, (options) => expect(options.filter((o) => o.includes(NAME_B))).toEqual([]), "");
  await answeredBy(second, `second team before ${run}`, { agent: daneel, owner: pat }, { agent: giskard, owner: pat });

  const links = async () =>
    (await pat.api.get<{ items: { id: string; integration_id: string }[] }>("/v1/me/channel-links")).items.filter((l) => l.integration_id === promoted.id);
  const presences = async (agent: Agent) =>
    (await pat.api.get<{ items: { id: string; integration_id: string; status: string; served?: boolean }[] }>(`/v1/agents/${agent.id}/presences`)).items
      .filter((p) => p.integration_id === promoted.id)
      .map((p) => ({ id: p.id, status: p.status, served: p.served }));
  const linksBefore = await links();
  const presencesBefore = await presences(daneel);
  expect(linksBefore).toHaveLength(1);
  expect(presencesBefore).toMatchObject([{ status: "active", served: true }]);
  // B does not see it yet.
  await page.goto(`/o/${giskard.org.slug}/chat-platforms`);
  await expect(page.getByTestId("org-instance-row").filter({ hasText: shared.label })).toBeVisible({ timeout: 30_000 });
  await expect(page.getByTestId("org-instance-row").filter({ hasText: promoted.label })).toHaveCount(0);

  // The instance admin makes it available to every organization.
  await admin.page.goto("/admin/chat-platforms");
  await admin.page.getByRole("button", { name: "Manage Mattermost" }).first().click();
  const section = admin.page.getByTestId("instance-integrations");
  await section.getByText("Connected by an organization", { exact: true }).click();
  await section.getByRole("button", { name: `Make available to every organization… (${promoted.label})` }).click();
  const promote = admin.page.getByTestId("instance-promote");
  await expect(promote).toContainText(`${NAME_A}'s owners are told.`);
  await promote.getByRole("button", { name: "Make available", exact: true }).click();
  await expect(promote).toHaveCount(0, { timeout: 60_000 });
  await expect(section.getByRole("table")).toContainText(promoted.label);
  await section.getByRole("button", { name: promoted.label, exact: true }).click();
  await expect(admin.page.getByTestId("instance-linked-people")).toContainText(pat.email);

  // The same link and the same presence, now of a connection both organizations use.
  expect(await links()).toEqual(linksBefore);
  expect(await presences(daneel)).toEqual(presencesBefore);
  await orgRow(page, giskard.org, promoted.label);
  await answeredBy(second, `second team after ${run}`, { agent: daneel, owner: pat }, { agent: giskard, owner: pat });

  // B attaches its agent to it: the same person, still linked, is offered both organizations' agents.
  await attachShared(page, giskard, promoted.label);
  const picker = await second.picker(await second.say("who answers me here?"));
  expect(picker.options.map((o) => o.text).sort()).toEqual([optionA(), optionB()].sort());
  await second.pick(picker.post.id, picker.actionId, picker.options.find((o) => o.text === optionB())!.value);
  await expect
    .poll(
      async () =>
        (await pat.api.get<{ items: { integration_id: string; agent_id: string }[] }>("/v1/me/dm-defaults")).items.find((d) => d.integration_id === promoted.id)
          ?.agent_id,
      { message: "the picker's choice is saved", timeout: 60_000 },
    )
    .toBe(giskard.id);
  await answeredBy(second, `second team giskard ${run}`, { agent: giskard, owner: pat }, { agent: daneel, owner: pat });
  expect(await links()).toEqual(linksBefore);
});
