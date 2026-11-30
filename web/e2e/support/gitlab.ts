import { randomBytes } from "node:crypto";

import { expect, request, type APIRequestContext } from "@playwright/test";

import { stack } from "./instance-stack";

// P6-ICH-4: the REST API of the throwaway GitLab CE of the tracker journey. The admin token is root's, made by
// scripts/e2e/instance-integrations.sh on a server nobody else uses.

export interface GlUser {
  id: number;
  username: string;
  token: string;
}

export interface GlNote {
  id: number;
  body: string;
  system: boolean;
  author: { username: string };
}

export class Gitlab {
  private constructor(private readonly http: APIRequestContext) {}

  static async connect(): Promise<Gitlab> {
    const http = await request.newContext({ baseURL: stack.gitlabLocal, ignoreHTTPSErrors: true });
    return new Gitlab(http);
  }

  async call<T = Record<string, never>>(token: string, method: string, path: string, data?: unknown): Promise<T> {
    const r = await this.http.fetch(`/api/v4${path}`, { method, data, headers: { "private-token": token } });
    const text = await r.text();
    expect(r.ok(), `gitlab ${method} ${path} -> ${r.status()}: ${text.slice(0, 400)}`).toBe(true);
    return (text ? JSON.parse(text) : undefined) as T;
  }

  /** A regular user with an `api` token that expires in 30 days. */
  async user(username: string): Promise<GlUser> {
    const admin = stack.gitlabAdminToken;
    const u = await this.call<{ id: number }>(admin, "POST", "/users", {
      username,
      name: username,
      email: `${username}@ich.test`,
      // Nobody signs in with it. GitLab refuses passwords it can guess words in.
      password: `${randomBytes(24).toString("base64url")}!9`,
      skip_confirmation: true,
    });
    const expires = new Date(Date.now() + 30 * 86_400_000).toISOString().slice(0, 10);
    const t = await this.call<{ token: string }>(admin, "POST", `/users/${u.id}/personal_access_tokens`, {
      name: "aurora",
      scopes: ["api"],
      expires_at: expires,
    });
    return { id: u.id, username, token: t.token };
  }

  async project(name: string, members: GlUser[]): Promise<number> {
    const p = await this.call<{ id: number }>(stack.gitlabAdminToken, "POST", "/projects", { name, visibility: "private" });
    for (const m of members) await this.call(stack.gitlabAdminToken, "POST", `/projects/${p.id}/members`, { user_id: m.id, access_level: 30 });
    return p.id;
  }

  /** A new issue (nobody tagged in it) by `author`. */
  async issue(author: GlUser, project: number, title: string): Promise<number> {
    return (await this.call<{ iid: number }>(author.token, "POST", `/projects/${project}/issues`, { title, description: "An issue." })).iid;
  }

  async comment(author: GlUser, project: number, iid: number, body: string) {
    await this.call(author.token, "POST", `/projects/${project}/issues/${iid}/notes`, { body });
  }

  async notes(project: number, iid: number): Promise<GlNote[]> {
    const all = await this.call<GlNote[]>(stack.gitlabAdminToken, "GET", `/projects/${project}/issues/${iid}/notes?per_page=100&sort=asc`);
    return all.filter((n) => !n.system);
  }

  /** The to-dos an account still has pending: the connector marks one done once the core accepted it. */
  async pendingTodos(user: GlUser): Promise<number> {
    return (await this.call<unknown[]>(user.token, "GET", "/todos?state=pending")).length;
  }
}
