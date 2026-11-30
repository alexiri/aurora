import { vi } from "vitest";

import { err } from "./api";

/** Fixtures and a recording `fetch` for the issue-tracker screens (P6-PING-4). */
export type Handler = (req: Request, body: unknown) => Response | Promise<Response>;
export interface Rec {
  key: string;
  body: unknown;
  url: string;
}

export function recordingFetch(routes: Record<string, Handler>): Rec[] {
  const calls: Rec[] = [];
  vi.stubGlobal(
    "fetch",
    vi.fn(async (input: Request | string | URL) => {
      const req = input as Request;
      const url = new URL(req.url, "http://localhost");
      const key = `${req.method} ${url.pathname}`;
      const text = req.method === "GET" || req.method === "DELETE" ? "" : await req.clone().text();
      const body = text ? (JSON.parse(text) as unknown) : null;
      calls.push({ key, body, url: url.search });
      const h = routes[key];
      return h ? h(req, body) : err(404, "not_found");
    }),
  );
  return calls;
}

export const T = "2026-11-28T10:00:00Z";

const setup = (name: string, label: string, extra: Record<string, unknown> = {}) => ({
  name,
  label,
  type: "text",
  required: false,
  store: "metadata",
  ...extra,
});

export const gitlab = {
  id: "gitlab",
  display_name: "GitLab",
  icon_url: "/v1/connectors/gitlab/icon",
  setup_guide_md: null,
  capabilities: { open_spaces: true, dm: false, presence_dedicated: true, presence_shared: false },
  integration_setup: {
    fields: [
      setup("server_url", "Your GitLab server", { type: "url", required: true }),
      setup("poll_seconds", "How often to check (seconds)", { type: "number", default: 30, advanced: true }),
      setup("rotate_days_before", "Renew tokens this many days before they expire", { type: "number", default: 30, advanced: true }),
      setup("token_lifetime_days", "New tokens last (days)", { type: "number", default: 365, advanced: true }),
      setup("doorbell_secret", "Webhook secret", { type: "generated_secret", advanced: true, store: "credentials" }),
    ],
  },
  presence_setup: { dedicated: { fields: [{ name: "token", label: "Token", type: "secret", required: true, store: "credentials" }] } },
};

export const jira = {
  ...gitlab,
  id: "jira",
  display_name: "Jira Data Center",
  integration_setup: {
    fields: gitlab.integration_setup.fields.map((f) => (f.name === "server_url" ? { ...f, label: "Your Jira server" } : f)),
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

export const mattermost = {
  id: "mattermost",
  display_name: "Mattermost",
  icon_url: "/v1/connectors/mattermost/icon",
  setup_guide_md: null,
  capabilities: { presence_dedicated: true, presence_shared: true },
  integration_setup: { fields: [{ name: "server_url", label: "Server URL", type: "url", required: true, store: "metadata" }] },
  presence_setup: {},
};

export function integration(connector_id: string, over: Record<string, unknown> = {}) {
  return {
    id: "i1",
    org_id: "o1",
    scope: "org",
    connector_id,
    tenant_ref: "https://gitlab.example.org",
    tenant_label: "gitlab.example.org",
    config: {},
    shared_bot: null,
    status: "active",
    status_reason: null,
    created_at: T,
    updated_at: T,
    ...over,
  };
}

export const instance = (providers: { id: string; display_name: string }[] = [{ id: "sso", display_name: "Company sign-in" }]) => ({
  oidc_providers: providers,
  external_url: "https://aurora.example.org",
});

export const org = { id: "o1", slug: "acme", name: "Acme", external_id: null, app_posture: "open", settings: {}, my_role: "admin", created_at: T };

export const workspace = { id: "w1", org_id: "o1", slug: "ops", name: "Operations", my_role: "owner", created_at: T };

export const gitlabOption = (over: Record<string, unknown> = {}) => ({
  integration_id: "i1",
  scope: "org",
  connector_id: "gitlab",
  connector_name: "GitLab",
  tenant_label: "gitlab.example.org",
  modes: ["dedicated"],
  can_attach: ["dedicated"],
  presence_setup: gitlab.presence_setup,
  connection: { app_id: "gitlab", app_name: "GitLab", method_id: "token", candidates: [] },
  attached: false,
  ...over,
});

export const jiraOption = (over: Record<string, unknown> = {}) =>
  gitlabOption({
    connector_id: "jira",
    connector_name: "Jira Data Center",
    tenant_label: "its.example.org/jira",
    presence_setup: jira.presence_setup,
    connection: { app_id: "jira-dc", app_name: "Jira Data Center", method_id: "token", candidates: [] },
    ...over,
  });

export const trackerPresence = (over: Record<string, unknown> = {}) => ({
  id: "p1",
  agent_id: "a1",
  integration_id: "i1",
  connector_id: "gitlab",
  tenant_label: "gitlab.example.org",
  mode: "dedicated",
  handle: "@nightmanager",
  status: "active",
  status_reason: null,
  poll: "normal",
  served: true,
  bindings: { count: 0 },
  setup: null,
  connection: { id: "c1", label: "Night Manager", scope: "workspace" },
  created_at: T,
  ...over,
});

export const connection = (token: Record<string, unknown> | null, over: Record<string, unknown> = {}) => ({
  id: "c1",
  org_id: "o1",
  workspace_id: "w1",
  scope: "workspace",
  app_id: "gitlab",
  label: "Night Manager",
  status: "active",
  access: "write",
  backs_presences: [],
  token,
  ...over,
});

export const probeResult = (over: Record<string, unknown> = {}) => ({
  account: { handle: "nightmanager", display_name: "Night Manager" },
  token_expires_at: null,
  choices: {},
  warnings: [],
  ...over,
});
