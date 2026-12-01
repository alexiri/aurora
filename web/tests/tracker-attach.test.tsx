import { fireEvent, screen, waitFor, within } from "@testing-library/react";
import { describe, expect, it, vi } from "vitest";

import { err, json } from "./support/api";
import { agentRuleRoutes } from "./support/channel-rules";
import { wrap } from "./support/render";
import {
  gitlab,
  gitlabOption,
  jira,
  jiraOption,
  mattermost,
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

import { AgentChannelsTab } from "@/components/channels/agent-channels-tab";

const TOKEN = "glpat-very-secret-1234";
const OWNER_ONLY = "Only owners of Operations can give Daneel its own GitLab account, because everyone there could then give it work.";

function setup(options: unknown[], extra: Record<string, Handler> = {}, presences: unknown[] = []) {
  return recordingFetch({
    ...agentRuleRoutes(),
    "GET /v1/connectors": () => json(200, { items: [gitlab, jira, mattermost] }),
    "GET /v1/workspaces/w1": () => json(200, workspace),
    "GET /v1/agents/a1/presences": () => json(200, { items: presences }),
    "GET /v1/agents/a1/presence-options": () => json(200, { items: options }),
    "GET /v1/agents/a1/space-bindings": () => json(200, { items: [] }),
    "GET /v1/agents/a1/reach": () => json(200, { items: [], next_cursor: null }),
    "POST /v1/agents/a1/presences:probe": () => json(200, probeResult()),
    "POST /v1/agents/a1/presences": () => json(201, trackerPresence()),
    ...extra,
  });
}

function view(canOwn = true) {
  return wrap(<AgentChannelsTab agentId="a1" agentName="Daneel" orgId="o1" wsId="w1" canOwn={canOwn} />);
}

async function openDialog(platform = "GitLab") {
  fireEvent.click(await screen.findByRole("button", { name: `Connect Daneel's ${platform} account` }));
  return screen.findByTestId("tracker-attach");
}

const typeToken = (value = TOKEN) => fireEvent.change(screen.getByLabelText("Token"), { target: { value } });

async function check() {
  fireEvent.click(screen.getByRole("button", { name: "Check" }));
  await screen.findByText("This is @nightmanager (Night Manager).");
}

describe("connecting an agent's GitLab account", () => {
  it("pastes a token, checks it, defaults to Only answer tags and sends no grant", async () => {
    const calls = setup([gitlabOption()]);
    view();
    const dialog = await openDialog();
    expect(within(dialog).getByText("Use a GitLab account that belongs to Daneel, not your own: everything tagged to it reaches Daneel.")).toBeInTheDocument();
    expect(dialog.textContent).toContain("Create a personal access token while signed in as the agent's account, with the api scope and an expiry date.");
    expect(within(dialog).getByRole("link", { name: "Open the token page" })).toHaveAttribute(
      "href",
      "https://gitlab.example.org/-/user_settings/personal_access_tokens",
    );
    // Nothing to choose: no candidates, so no "existing account".
    expect(within(dialog).queryByRole("radio", { name: /Use an existing account/ })).toBeNull();
    const input = screen.getByLabelText("Token") as HTMLInputElement;
    expect(input.type).toBe("password");
    expect(screen.getByRole("button", { name: "Next" })).toBeDisabled();
    typeToken();
    await check();
    fireEvent.click(screen.getByRole("button", { name: "Next" }));

    const access = await screen.findByTestId("tracker-attach-access");
    expect(access.textContent).toContain(
      "Answering tags doesn't need app access. App access lets Daneel also use GitLab itself: read other projects, comment on its own, push, merge.",
    );
    expect(within(access).getByRole("radio", { name: /Only answer tags/ })).toBeChecked();
    fireEvent.click(screen.getByRole("button", { name: "Connect" }));
    await waitFor(() => expect(screen.queryByTestId("tracker-attach")).toBeNull());
    const attach = calls.find((c) => c.key === "POST /v1/agents/a1/presences");
    expect(attach?.body).toEqual({ integration_id: "i1", mode: "dedicated", connection: { token: TOKEN } });
    // The token goes only into the probe and the attach.
    for (const c of calls) {
      const carries = JSON.stringify([c.url, c.body]).includes(TOKEN);
      expect(carries).toBe(c.key.endsWith("/presences:probe") || c.key === "POST /v1/agents/a1/presences");
    }
    expect(JSON.stringify([window.localStorage, window.sessionStorage])).not.toContain(TOKEN);
    expect(document.body.innerHTML).not.toContain(TOKEN);
  });

  it("sends the chosen access as the grant", async () => {
    const calls = setup([gitlabOption()]);
    view();
    await openDialog();
    typeToken();
    await check();
    fireEvent.click(screen.getByRole("button", { name: "Next" }));
    const access = await screen.findByTestId("tracker-attach-access");
    fireEvent.click(within(access).getByRole("radio", { name: /^Ask before changes/ }));
    fireEvent.click(screen.getByRole("button", { name: "Connect" }));
    await waitFor(() => expect(calls.some((c) => c.key === "POST /v1/agents/a1/presences")).toBe(true));
    expect(calls.find((c) => c.key === "POST /v1/agents/a1/presences")?.body).toMatchObject({ grant: { level: "ask" } });
  });

  it("empties the token input when the dialog is closed", async () => {
    setup([gitlabOption()]);
    view();
    await openDialog();
    typeToken();
    fireEvent.click(screen.getByRole("button", { name: "Close" }));
    await waitFor(() => expect(screen.queryByTestId("tracker-attach")).toBeNull());
    await openDialog();
    expect((screen.getByLabelText("Token") as HTMLInputElement).value).toBe("");
    expect(document.body.innerHTML).not.toContain(TOKEN);
  });

  it("a changed token must be checked again", async () => {
    setup([gitlabOption()]);
    view();
    await openDialog();
    typeToken();
    await check();
    typeToken("glpat-another");
    expect(screen.queryByText("This is @nightmanager (Night Manager).")).toBeNull();
    expect(screen.getByRole("button", { name: "Next" })).toBeDisabled();
  });

  it("uses an existing account, without a token, and says whose it is when the accounts differ", async () => {
    const option = gitlabOption({
      connection: {
        app_id: "gitlab",
        app_name: "GitLab",
        method_id: "token",
        candidates: [
          { id: "c9", label: "Night Manager", account: "nightmanager", scope: "workspace" },
          { id: "c8", label: "Shared bot account", account: "nightmanager", scope: "organization" },
        ],
      },
    });
    const calls = setup([option], {
      "POST /v1/agents/a1/presences:probe": () => json(200, probeResult({ account: { handle: "someone", display_name: "Some One" } })),
      "POST /v1/agents/a1/presences": () => err(422, "presence_account_mismatch"),
    });
    view();
    const dialog = await openDialog();
    fireEvent.click(within(dialog).getByRole("radio", { name: /Use an existing account/ }));
    const select = screen.getByLabelText("Account") as HTMLSelectElement;
    expect([...select.querySelectorAll("option")].map((o) => o.textContent)).toEqual([
      "Select…",
      "Night Manager · @nightmanager · This workspace",
      "Shared bot account · @nightmanager · Shared by your organization",
    ]);
    fireEvent.change(select, { target: { value: "c9" } });
    fireEvent.click(screen.getByRole("button", { name: "Check" }));
    await screen.findByText("This is @someone (Some One).");
    fireEvent.click(screen.getByRole("button", { name: "Next" }));
    fireEvent.click(await screen.findByRole("button", { name: "Connect" }));
    expect(await screen.findByText("The token belongs to @someone, but the account you picked is @nightmanager.")).toBeInTheDocument();
    expect(calls.find((c) => c.key === "POST /v1/agents/a1/presences")?.body).toEqual({
      integration_id: "i1",
      mode: "dedicated",
      connection: { connection_id: "c9" },
    });
  });

  it.each([
    [422, "presence_server_mismatch", "This account is on another server. Use an account of gitlab.example.org."],
    [422, "presence_connection_kind", "Accounts signed in with GitLab can't be used here; use a token."],
    [422, "connection_not_givable", "You can't give this account to Daneel."],
    [422, "presence_connection_read_only", "Your organization limits this account to reading."],
    [422, "credentials_invalid", "GitLab refused this token."],
    [422, "setup_invalid", "Some of these settings aren't valid. Check them and try again."],
    [409, "conflict", "Daneel is already connected to gitlab.example.org."],
    [503, "connector_unavailable", "The chat platform host did not answer in time. Try again in a moment."],
    [403, "presence_attach_owner_only", OWNER_ONLY],
  ])("words a %s %s refusal", async (status, code, text) => {
    setup([gitlabOption()], { "POST /v1/agents/a1/presences": () => err(status, code, "Your organization limits this account to reading.") });
    view();
    await openDialog();
    typeToken();
    await check();
    fireEvent.click(screen.getByRole("button", { name: "Next" }));
    fireEvent.click(await screen.findByRole("button", { name: "Connect" }));
    expect((await screen.findByRole("alert")).textContent).toContain(text);
  });

  it("shows a refused token from Check", async () => {
    setup([gitlabOption()], { "POST /v1/agents/a1/presences:probe": () => err(422, "credentials_invalid", "This token needs the api scope.") });
    view();
    await openDialog();
    typeToken();
    fireEvent.click(screen.getByRole("button", { name: "Check" }));
    expect((await screen.findByRole("alert")).textContent).toContain("GitLab refused this token. This token needs the api scope.");
    expect(screen.getByRole("button", { name: "Next" })).toBeDisabled();
  });

  it("asks a Jira agent for its projects, at most 50, and sends them", async () => {
    const projects = Array.from({ length: 60 }, (_, i) => ({ value: `P${i}`, label: `Project ${i}` }));
    const calls = setup([jiraOption()], {
      "POST /v1/agents/a1/presences:probe": () => json(200, probeResult({ choices: { projects } })),
    });
    view();
    const dialog = await openDialog("Jira Data Center");
    expect(dialog.textContent).toContain("Create a personal access token in the agent account's Jira profile.");
    typeToken();
    await check();
    fireEvent.click(screen.getByRole("button", { name: "Next" }));
    const step = await screen.findByTestId("tracker-attach-projects");
    expect(step.textContent).toContain("Which projects should Daneel listen in for mentions? Assignments reach it from anywhere.");
    fireEvent.change(within(step).getByLabelText("Search projects"), { target: { value: "Project 7" } });
    expect(within(step).getAllByRole("checkbox")).toHaveLength(1);
    fireEvent.click(within(step).getByRole("checkbox", { name: "Project 7" }));
    fireEvent.change(within(step).getByLabelText("Search projects"), { target: { value: "" } });
    // The boxes are read once: a role query per click over 60 rows takes longer than the test's timeout on a busy machine.
    const boxes = within(step).getAllByRole("checkbox");
    for (let i = 10; i < 59; i++) fireEvent.click(boxes[i]!);
    expect(step.textContent).toContain("50 of 50 chosen");
    expect(within(step).getByRole("checkbox", { name: "Project 59" })).toBeDisabled();
    fireEvent.click(screen.getByRole("button", { name: "Next" }));
    fireEvent.click(await screen.findByRole("button", { name: "Connect" }));
    await waitFor(() => expect(calls.some((c) => c.key === "POST /v1/agents/a1/presences")).toBe(true));
    const body = calls.find((c) => c.key === "POST /v1/agents/a1/presences")?.body as { setup: { projects: string[] } };
    expect(body.setup.projects).toHaveLength(50);
    expect(body.setup.projects).toContain("P7");
  });
});

describe("who may give an agent its own account", () => {
  it("tells a member on a tracker why, with the attach disabled", async () => {
    setup([gitlabOption({ can_attach: [] })]);
    view(false);
    expect(await screen.findByText(OWNER_ONLY)).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Connect Daneel's GitLab account" })).toBeDisabled();
    expect(screen.queryByTestId("tracker-attach")).toBeNull();
  });

  const mm = (over: Record<string, unknown>) => ({
    integration_id: "m1",
    connector_id: "mattermost",
    connector_name: "Mattermost",
    tenant_label: "chat.example.org",
    modes: ["dedicated", "shared"],
    can_attach: ["shared"],
    presence_setup: {},
    connection: null,
    attached: false,
    ...over,
  });

  it("on Mattermost a member sees the dedicated choice disabled with the reason, and still attaches the shared bot", async () => {
    const calls = setup([mm({})]);
    view(false);
    const mode = await screen.findByLabelText("Identity");
    expect(within(mode).getByRole("option", { name: "Dedicated bot for this agent" })).toBeDisabled();
    expect(within(mode).getByRole("option", { name: "Shared bot" })).toBeEnabled();
    expect(
      screen.getByText("Only owners of Operations can give Daneel its own Mattermost account, because everyone there could then give it work."),
    ).toBeInTheDocument();
    fireEvent.change(mode, { target: { value: "shared" } });
    fireEvent.click(screen.getByRole("button", { name: "Attach" }));
    await waitFor(() => expect(calls.some((c) => c.key === "POST /v1/agents/a1/presences")).toBe(true));
    expect(calls.find((c) => c.key === "POST /v1/agents/a1/presences")?.body).toEqual({ integration_id: "m1", mode: "shared" });
  });

  const dedicatedBot = {
    id: "p9",
    agent_id: "a1",
    integration_id: "m1",
    connector_id: "mattermost",
    tenant_label: "chat.example.org",
    mode: "dedicated",
    handle: "@daneel",
    status: "needs_attention",
    status_reason: "token revoked",
    poll: "normal",
    setup: null,
    connection: null,
    bindings: { count: 0 },
    created_at: "2026-11-28T10:00:00Z",
  };

  it("a member cannot re-attach the agent's own bot, but can still detach it; the reason is said", async () => {
    setup([mm({ attached: true })], {}, [dedicatedBot]);
    view(false);
    expect(await screen.findByRole("button", { name: "Re-attach" })).toBeDisabled();
    expect(screen.getByRole("button", { name: "Detach" })).toBeEnabled();
    expect(
      screen.getByText("Only owners of Operations can give Daneel its own Mattermost account, because everyone there could then give it work."),
    ).toBeInTheDocument();
  });

  it("a member can still re-attach a shared bot", async () => {
    setup([mm({ attached: true })], {}, [{ ...dedicatedBot, mode: "shared" }]);
    view(false);
    expect(await screen.findByRole("button", { name: "Re-attach" })).toBeEnabled();
  });

  it("words a stale page's 403 on a shared-bot platform too", async () => {
    setup([mm({ can_attach: ["dedicated", "shared"] })], { "POST /v1/agents/a1/presences": () => err(403, "presence_attach_owner_only") });
    view();
    fireEvent.change(await screen.findByLabelText("Identity"), { target: { value: "dedicated" } });
    fireEvent.click(screen.getByRole("button", { name: "Attach" }));
    expect((await screen.findByRole("alert")).textContent).toContain(
      "Only owners of Operations can give Daneel its own Mattermost account, because everyone there could then give it work.",
    );
  });
});
