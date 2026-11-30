import { expect, request, type APIRequestContext, type Browser, type BrowserContext, type Page } from "@playwright/test";

import { PLACEMENT_ADMIN } from "./placement";

// P6-ICH-4: the real stack of the instance-integration journeys. A throwaway kind cluster running the chart, plus a
// real Mattermost (and, for the tracker journey, a real GitLab CE) on the cluster's network. `scripts/e2e/instance-integrations.sh`
// builds it and sets the variables below; the specs are skipped without them. Never point them at a stack anyone uses.

export const stack = {
  /** The dashboard, as Playwright reaches it (the chart's externalUrl). */
  aurora: process.env.AURORA_E2E_BASE_URL ?? "",
  /** The connector callbacks as the platform containers reach them: `<origin>/connectors`. */
  callbacks: process.env.AURORA_ICH_CALLBACKS ?? "",
  /** Mattermost as the connector host reaches it, and as this process does. */
  mmServer: process.env.AURORA_ICH_MM_SERVER ?? "",
  mmLocal: process.env.AURORA_ICH_MM_LOCAL ?? "",
  /** GitLab: its name (the connector's server is `https://<name>`), this process's address, and the root token. */
  gitlabHost: process.env.AURORA_ICH_GITLAB_HOST ?? "",
  gitlabLocal: process.env.AURORA_ICH_GITLAB_LOCAL ?? "",
  gitlabAdminToken: process.env.AURORA_ICH_GITLAB_ADMIN_TOKEN ?? "",
};

export { PLACEMENT_ADMIN };

/** A person signed in to Aurora through the development IdP, in a browser context of their own. */
export interface Person {
  email: string;
  userId: string;
  context: BrowserContext;
  page: Page;
  api: Api;
}

export class Api {
  constructor(
    private readonly ctx: APIRequestContext,
    private readonly origin: string,
  ) {}

  async call<T = Record<string, never>>(method: string, path: string, body?: unknown, expected: number[] = [200, 201, 204]): Promise<T> {
    const r = await this.ctx.fetch(path, { method, data: body, headers: { origin: this.origin } });
    const text = await r.text();
    expect(expected, `${method} ${path} -> ${r.status()}: ${text.slice(0, 600)}`).toContain(r.status());
    return (text ? JSON.parse(text) : undefined) as T;
  }

  get<T = Record<string, never>>(path: string) {
    return this.call<T>("GET", path);
  }
}

export async function signIn(browser: Browser, email: string): Promise<Person> {
  const context = await browser.newContext({ baseURL: stack.aurora, viewport: { width: 1280, height: 900 } });
  const page = await context.newPage();
  await page.goto(`/v1/auth/oidc/dev/start?login_hint=${encodeURIComponent(email)}&return_to=%2F`);
  await page.waitForURL((u) => !u.pathname.startsWith("/v1/") && !u.pathname.startsWith("/dev-idp"), { timeout: 60_000 });
  const api = new Api(context.request, new URL(stack.aurora).origin);
  const me = await api.get<{ user: { id: string } }>("/v1/me");
  return { email, userId: me.user.id, context, page, api };
}

/** P4-ONB-1: a fresh open instance admits only instance admins until a placement is saved. */
export async function ensurePersonalPlacement(admin: Person) {
  const current = await admin.api.get<{ saved: boolean }>("/v1/admin/placement");
  if (!current.saved) await admin.api.call("PUT", "/v1/admin/placement", { mode: "personal_org" });
}

/** The managed connector of `id`, added with the settings, running on the connector host. */
export async function ensureConnector(admin: Person, id: string, settings: Record<string, unknown>) {
  // The host announces its types a moment after it starts.
  type Type = { type_id: string; added: boolean; manifest_digest: string };
  let type: Type | undefined;
  await expect
    .poll(async () => (type = (await admin.api.get<{ items: Type[] }>("/v1/admin/connector-types")).items.find((t) => t.type_id === id))?.type_id, {
      message: `the connector host offers ${id}`,
      timeout: 120_000,
      intervals: [2_000],
    })
    .toBe(id);
  if (!type!.added) {
    await admin.api.call("POST", "/v1/admin/connectors", { id, managed: true, settings, secrets: {}, approve_manifest_digest: type!.manifest_digest });
  }
  await expect
    .poll(async () => (await admin.api.get<{ items: { id: string }[] }>("/v1/connectors")).items.some((c) => c.id === id), {
      message: `${id} is running`,
      timeout: 120_000,
      intervals: [2_000],
    })
    .toBe(true);
}

export interface Org {
  id: string;
  name: string;
  slug: string;
}

export interface Agent {
  id: string;
  name: string;
  handle: string;
  org: Org;
  ws: { id: string; name: string; slug: string };
}

/** A new organization with one workspace and one agent on the fake harness, owned by `owner`. */
export async function newOrgWithAgent(owner: Person, orgName: string, wsName: string, agentName: string): Promise<Agent> {
  const created = await owner.api.call<{ org?: Org } & Partial<Org>>("POST", "/v1/orgs", { name: orgName });
  const org = (created.org ?? created) as Org;
  const made = await owner.api.call<{ workspace: Agent["ws"]; default_agent: { id: string; name: string; handle: string } }>(
    "POST",
    `/v1/orgs/${org.id}/workspaces`,
    { name: wsName },
  );
  let agent = made.default_agent;
  if (agent.name !== agentName) {
    const other = await owner.api.call<{ agent: { id: string; name: string; handle: string } }>("POST", `/v1/workspaces/${made.workspace.id}/agents`, {
      name: agentName,
      handle: agentName.toLowerCase(),
      harness: "fake",
    });
    agent = other.agent;
  }
  await owner.api.call("PATCH", `/v1/agents/${agent.id}`, { harness: "fake" });
  return { id: agent.id, name: agent.name, handle: agent.handle, org, ws: made.workspace };
}

export const agentChats = (a: Agent) => `/o/${a.org.slug}/w/${a.ws.slug}/agents/${a.handle}?tab=channels`;

/** The agent's conversations and how many turns each channel one has run: proof of who was woken. */
export async function conversations(owner: Person, agent: Agent): Promise<{ id: string; kind: string; last_seq: number; external_ref: string }[]> {
  return (await owner.api.get<{ items: { id: string; kind: string; last_seq: number; external_ref: string }[] }>(`/v1/agents/${agent.id}/conversations?limit=100`))
    .items;
}

/** Everything the agent has recorded, so that "this agent was not woken" is one comparison. */
export async function activity(owner: Person, agent: Agent): Promise<string> {
  return (await conversations(owner, agent))
    .map((c) => `${c.id}:${c.last_seq}`)
    .sort()
    .join(",");
}

// ---------------------------------------------------------------------------------------------------------------------
// Mattermost: the real server's REST API. People are real users acting with their own sessions.
// ---------------------------------------------------------------------------------------------------------------------

const MM_ADMIN = "ich-admin";
const MM_PASSWORD = "Aur0ra-Ich-Pass-1!";

export interface MmUser {
  id: string;
  username: string;
  token: string;
}

export interface MmPost {
  id: string;
  user_id: string;
  message: string;
  create_at: number;
  props?: { attachments?: { text?: string; actions?: { id: string; name: string; type?: string; options?: { text: string; value: string }[] }[] }[] };
}

export class Mattermost {
  private constructor(
    private readonly http: APIRequestContext,
    readonly adminToken: string,
  ) {}

  static async connect(): Promise<Mattermost> {
    const http = await request.newContext({ baseURL: stack.mmLocal });
    // The first user of a fresh server is its system admin; a second run finds it there.
    await http.post("/api/v4/users", { data: { email: "admin@ich.test", username: MM_ADMIN, password: MM_PASSWORD } });
    const login = await http.post("/api/v4/users/login", { data: { login_id: MM_ADMIN, password: MM_PASSWORD } });
    expect(login.status(), "mattermost admin login").toBe(200);
    return new Mattermost(http, login.headers()["token"]!);
  }

  async call<T = Record<string, never>>(token: string, method: string, path: string, data?: unknown): Promise<T> {
    const r = await this.http.fetch(`/api/v4${path}`, { method, data, headers: { authorization: `Bearer ${token}` } });
    const text = await r.text();
    expect(r.ok(), `mattermost ${method} ${path} -> ${r.status()}: ${text.slice(0, 400)}`).toBe(true);
    return (text ? JSON.parse(text) : undefined) as T;
  }

  private admin<T = Record<string, never>>(method: string, path: string, data?: unknown) {
    return this.call<T>(this.adminToken, method, path, data);
  }

  async team(name: string, displayName: string): Promise<{ id: string; name: string; display_name: string }> {
    return this.admin("POST", "/teams", { name, display_name: displayName, type: "O" });
  }

  private async join(teamId: string, userId: string) {
    await this.admin("POST", `/teams/${teamId}/members`, { team_id: teamId, user_id: userId });
  }

  /** A bot account with a token, member of the teams. */
  async bot(username: string, teamIds: string[]): Promise<MmUser> {
    const b = await this.admin<{ user_id: string }>("POST", "/bots", { username, display_name: username });
    for (const t of teamIds) await this.join(t, b.user_id);
    const t = await this.admin<{ token: string }>("POST", `/users/${b.user_id}/tokens`, { description: "ich" });
    return { id: b.user_id, username, token: t.token };
  }

  async person(username: string, teamIds: string[]): Promise<MmUser> {
    const u = await this.admin<{ id: string }>("POST", "/users", { email: `${username}@ich.test`, username, password: MM_PASSWORD });
    for (const t of teamIds) await this.join(t, u.id);
    const login = await this.http.post("/api/v4/users/login", { data: { login_id: username, password: MM_PASSWORD } });
    expect(login.status(), `mattermost login ${username}`).toBe(200);
    return { id: u.id, username, token: login.headers()["token"]! };
  }

  async dm(person: MmUser, bot: MmUser): Promise<Dm> {
    const c = await this.call<{ id: string }>(person.token, "POST", "/channels/direct", [person.id, bot.id]);
    return new Dm(this, c.id, person, bot);
  }
}

/** One person's direct message channel with a bot. */
export class Dm {
  constructor(
    private readonly mm: Mattermost,
    readonly channelId: string,
    readonly person: MmUser,
    readonly bot: MmUser,
  ) {}

  /** Every post of the bot here, oldest first. */
  async fromBot(): Promise<MmPost[]> {
    const r = await this.mm.call<{ order: string[]; posts: Record<string, MmPost> }>(this.person.token, "GET", `/channels/${this.channelId}/posts?per_page=200`);
    return r.order
      .map((id) => r.posts[id]!)
      .filter((p) => p.user_id === this.bot.id)
      .sort((a, b) => a.create_at - b.create_at);
  }

  /** Says something and returns the ids of the bot's posts from before it, for `next`. */
  async say(message: string): Promise<Set<string>> {
    const before = new Set((await this.fromBot()).map((p) => p.id));
    await this.mm.call(this.person.token, "POST", "/posts", { channel_id: this.channelId, message });
    return before;
  }

  /** The first new post of the bot that matches. On a timeout the failure shows what did arrive. */
  async next(before: Set<string>, match: (p: MmPost) => boolean, what: string, timeout = 150_000): Promise<MmPost> {
    let seen: MmPost[] = [];
    let found: MmPost | undefined;
    await expect
      .poll(
        async () => {
          seen = (await this.fromBot()).filter((p) => !before.has(p.id));
          found = seen.find(match);
          return found ? what : `waiting; new posts: ${JSON.stringify(seen.map((p) => ({ m: p.message, a: p.props?.attachments })))}`;
        },
        { message: what, timeout, intervals: [500, 1_000, 2_000] },
      )
      .toBe(what);
    return found!;
  }

  /** The sign-in link an unlinked person is sent here (the integration has no admin token, so it is a DM post). */
  async linkUrl(before: Set<string>): Promise<string> {
    const post = await this.next(before, (p) => p.message.includes("token=aui_"), "the sign-in link");
    const url = /https?:\/\/[^\s)<>\]]+\/link\/channel\?token=aui_[A-Za-z0-9_-]+/.exec(post.message)?.[0];
    expect(url, `a sign-in link in: ${post.message}`).toBeTruthy();
    return url!;
  }

  /** The agent picker card and its options' texts. */
  async picker(before: Set<string>): Promise<{ post: MmPost; actionId: string; options: { text: string; value: string }[] }> {
    const menu = (p: MmPost) => p.props?.attachments?.flatMap((a) => a.actions ?? []).find((a) => (a.options?.length ?? 0) > 0);
    const post = await this.next(before, (p) => !!menu(p), "the agent picker");
    const action = menu(post)!;
    return { post, actionId: action.id, options: action.options! };
  }

  /** The person picks from a menu: Mattermost calls the connector's actions callback. */
  async pick(postId: string, actionId: string, value: string) {
    await this.mm.call(this.person.token, "POST", `/posts/${postId}/actions/${actionId}`, { selected_option: value });
  }
}

/** Opens the sign-in link as `who`, reads the agent question, and confirms. `agent` = "" decides later. */
export async function confirmLink(who: Person, url: string, bot: MmUser, read: (options: string[]) => void, agent?: string) {
  await who.page.goto(url);
  const question = who.page.getByLabel(`Agent that answers your direct messages to @${bot.username}`);
  await expect(question).toBeVisible({ timeout: 60_000 });
  read((await question.locator("option").allTextContents()).map((s) => s.trim()));
  if (agent !== undefined) await question.selectOption(agent === "" ? { value: "" } : { label: agent });
  await who.page.getByRole("button", { name: "Confirm link" }).click();
  await expect(who.page.getByText("Account linked", { exact: true }).first()).toBeVisible({ timeout: 30_000 });
}
