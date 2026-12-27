import { fireEvent, screen, waitFor, within } from "@testing-library/react";
import { describe, expect, it, vi } from "vitest";

import { json } from "./support/api";
import { wrap } from "./support/render";
import {
  connection,
  gitlab,
  jira,
  jiraOption,
  probeResult,
  recordingFetch,
  trackerPresence,
  workspace,
  type Handler,
} from "./support/tracker";

vi.mock("next/navigation", () => ({
  useSearchParams: () => new URLSearchParams(""),
  useRouter: () => ({ push: vi.fn(), replace: vi.fn() }),
  useParams: () => ({}),
  usePathname: () => "/",
}));

import { ChannelsBody } from "@/components/channels/agent-channels-tab";

const app = {
  app_id: "gitlab",
  name: "GitLab",
  package_id: "gitlab",
  package_version: "1.0.0",
  available: true,
  connect: [{ id: "token", kind: "fields", fields: [{ name: "access_token", label: "Token", type: "secret", required: true, store: "credentials" }], scopes: [], probe_scopes: [], access_levels: [], default_scopes: [] }],
};

function setup(presence: unknown, extra: Record<string, Handler> = {}) {
  return recordingFetch({
    "GET /v1/connectors": () => json(200, { items: [gitlab, jira] }),
    "GET /v1/workspaces/w1": () => json(200, workspace),
    "GET /v1/agents/a1/presences": () => json(200, { items: [presence] }),
    "GET /v1/agents/a1/presence-options": () => json(200, { items: [jiraOption({ attached: true })] }),
    "GET /v1/agents/a1/space-bindings": () => json(200, { items: [] }),
    "GET /v1/agents/a1/reach": () => json(200, { items: [], next_cursor: null }),
    "GET /v1/connections/c1": () => json(200, connection({ expires_at: "2027-03-01T00:00:00Z", renewal: "automatic", renewal_reason: null, renews_at: "2027-01-30T00:00:00Z" })),
    "GET /v1/apps/gitlab": () => json(200, app),
    "GET /v1/workspaces/w1/connections": () => json(200, { items: [connection(null)], next_cursor: null }),
    ...extra,
  });
}

const view = (canOwn = true) => wrap(<ChannelsBody agentId="a1" agentName="Daneel" orgId="o1" wsId="w1" canOwn={canOwn} />);

describe("the tracker row", () => {
  it("shows the account, the server, Listening, the renewal line and how to tag it", async () => {
    setup(trackerPresence());
    view();
    const row = await screen.findByTestId("tracker-presence-row");
    expect(row.textContent).toContain("@nightmanager");
    expect(row.textContent).toContain("gitlab.example.org");
    expect(row.textContent).toContain("Listening");
    expect(row.textContent).toContain("Tag @nightmanager on gitlab.example.org to talk to Daneel.");
    expect(await within(row).findByTestId("account-renewal-line")).toHaveTextContent(/Renewed automatically, next on .*30.*Jan.*2027|Renewed automatically, next on .*Jan.*30.*2027/);
    // No Mattermost next steps, and no word for the machinery.
    expect(screen.queryByTestId("next-steps")).toBeNull();
    expect(row.textContent).not.toMatch(/presence|integration|connector|dedicated/i);
  });

  it.each([
    [{ poll: "slowed", status: "needs_attention", status_reason: "poll_slowed" }, "Checking more slowly (too many requests)"],
    [{ status: "disabled", status_reason: "credential_dead" }, "The token no longer works"],
    [{ status: "needs_attention", status_reason: "connection_unavailable" }, "The account is turned off"],
    [{ status: "needs_attention", status_reason: "account_too_powerful" }, "The token can act as other users (sudo scope). Replace it with one without it."],
  ])("words the state %o", async (over, text) => {
    setup(trackerPresence(over));
    view();
    expect((await screen.findByTestId("tracker-presence-row")).textContent).toContain(text);
    expect(screen.queryByText(/connection_unavailable|credential_dead|poll_slowed|account_too_powerful/)).toBeNull();
  });

  it("offers Replace token for a dead token only, opens the account's dialog, then re-attaches by itself", async () => {
    const calls = setup(trackerPresence({ status: "disabled", status_reason: "credential_dead" }), {
      "POST /v1/apps/gitlab/connect": () => json(200, { kind: "connected", missing_scopes: [], connection: connection(null) }),
      "POST /v1/presences/p1/reattach": () => json(200, trackerPresence()),
    });
    view();
    const replace = await screen.findByRole("button", { name: "Replace token" });
    // Disabled until the account has loaded.
    await waitFor(() => expect(replace).toBeEnabled());
    fireEvent.click(replace);
    const dialog = await screen.findByRole("dialog", { name: /Reconnect GitLab/ });
    fireEvent.change(await within(dialog).findByLabelText(/^Token/), { target: { value: "glpat-new" } });
    expect(calls.some((c) => c.key.endsWith("/reattach"))).toBe(false);
    fireEvent.click(within(dialog).getByRole("button", { name: "Reconnect" }));
    await waitFor(() => expect(calls.some((c) => c.key === "POST /v1/presences/p1/reattach")).toBe(true));
  });

  // The organization's shared account: only an organization admin can reconnect it, whoever owns the workspace.
  const shared = trackerPresence({
    status: "disabled",
    status_reason: "credential_dead",
    connection: { id: "c1", label: "Night Manager", scope: "organization" },
  });
  const asRole = (my_role: string) => ({
    "GET /v1/orgs/o1": () => json(200, { id: "o1", slug: "acme", name: "Acme", my_role, app_posture: "open", settings: {}, created_at: "2026-11-28T10:00:00Z" }),
  });

  it.each(["owner", "admin"])("offers Replace token for the organization's account to an organization %s", async (role) => {
    setup(shared, asRole(role));
    view();
    expect(await screen.findByRole("button", { name: "Replace token" })).toBeInTheDocument();
    expect(screen.queryByText("An admin of the organization replaces this token.")).toBeNull();
  });

  it("tells a workspace owner who is not an organization admin who replaces the organization's token", async () => {
    setup(shared, asRole("member"));
    view();
    expect(await screen.findByText("An admin of the organization replaces this token.")).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "Replace token" })).toBeNull();
  });

  it("has no Replace token while it listens", async () => {
    setup(trackerPresence());
    view();
    await screen.findByTestId("tracker-presence-row");
    expect(screen.queryByRole("button", { name: "Replace token" })).toBeNull();
  });

  it("changes a Jira agent's projects with the same picker", async () => {
    const calls = setup(trackerPresence({ connector_id: "jira", tenant_label: "its.example.org/jira", setup: { projects: ["OPS"] } }), {
      "POST /v1/agents/a1/presences:probe": () =>
        json(200, probeResult({ choices: { projects: [{ value: "OPS", label: "Operations" }, { value: "NET", label: "Network" }] } })),
      "PATCH /v1/presences/p1": () => json(200, trackerPresence()),
    });
    view();
    fireEvent.click(await screen.findByRole("button", { name: "Projects…" }));
    const step = await screen.findByTestId("tracker-attach-projects");
    expect(await within(step).findByRole("checkbox", { name: "Operations" })).toBeChecked();
    fireEvent.click(within(step).getByRole("checkbox", { name: "Network" }));
    fireEvent.click(screen.getByRole("button", { name: "Save projects" }));
    await waitFor(() => expect(calls.some((c) => c.key === "PATCH /v1/presences/p1")).toBe(true));
    expect(calls.find((c) => c.key === "POST /v1/agents/a1/presences:probe")?.body).toEqual({ integration_id: "i1", connection: { connection_id: "c1" } });
    expect(calls.find((c) => c.key === "PATCH /v1/presences/p1")?.body).toEqual({ setup: { projects: ["OPS", "NET"] } });
  });

  // (FIX-321) A cut list: a saved project beyond it still shows, and the rest is searched with the account's connection.
  it("keeps a saved project beyond a cut list and searches the rest with the connected account", async () => {
    const calls = setup(trackerPresence({ connector_id: "jira", tenant_label: "its.example.org/jira", setup: { projects: ["ZULU"] } }), {
      "POST /v1/agents/a1/presences:probe": (_req, body) =>
        (body as { choices_query?: unknown }).choices_query
          ? json(200, probeResult({ choices: { projects: [{ value: "YANKEE", label: "Yankee" }] } }))
          : json(200, probeResult({ choices: { projects: [{ value: "OPS", label: "Operations" }] }, choices_truncated: { projects: true } })),
    });
    view();
    fireEvent.click(await screen.findByRole("button", { name: "Projects…" }));
    const step = await screen.findByTestId("tracker-attach-projects");
    expect(await within(step).findByRole("checkbox", { name: "ZULU" })).toBeChecked();
    fireEvent.change(within(step).getByLabelText("Search projects"), { target: { value: "yank" } });
    fireEvent.click(await within(step).findByRole("checkbox", { name: "Yankee" }, { timeout: 4_000 }));
    expect(calls.filter((c) => c.key === "POST /v1/agents/a1/presences:probe").at(-1)?.body).toEqual({
      integration_id: "i1",
      connection: { connection_id: "c1" },
      choices_query: { projects: "yank" },
    });
    fireEvent.click(screen.getByRole("button", { name: "Save projects" }));
    await waitFor(() => expect(calls.some((c) => c.key === "PATCH /v1/presences/p1")).toBe(true));
    expect(calls.find((c) => c.key === "PATCH /v1/presences/p1")?.body).toEqual({ setup: { projects: ["ZULU", "YANKEE"] } });
  });

  it("disconnects after a confirmation that says what stays", async () => {
    const calls = setup(trackerPresence(), { "DELETE /v1/presences/p1": () => json(204, null) });
    view(false);
    fireEvent.click(await screen.findByRole("button", { name: "Disconnect" }));
    const dialog = await screen.findByRole("dialog", { name: "Disconnect Daneel from GitLab?" });
    expect(dialog.textContent).toContain("Tags stop reaching it. The account and its access stay under Apps & accounts.");
    expect(calls.some((c) => c.key === "DELETE /v1/presences/p1")).toBe(false);
    fireEvent.click(within(dialog).getByRole("button", { name: "Disconnect" }));
    await waitFor(() => expect(calls.some((c) => c.key === "DELETE /v1/presences/p1")).toBe(true));
    // A member has no owner actions.
    expect(screen.queryByRole("button", { name: "Projects…" })).toBeNull();
    expect(screen.queryByRole("button", { name: "Replace token" })).toBeNull();
  });
});
