import { cleanup, fireEvent, screen, waitFor, within } from "@testing-library/react";
import { describe, expect, it, vi } from "vitest";

import { agentRuleRoutes, channelsSection, instanceRuleRoutes, orgRuleRoutes, workspaceRuleRoutes } from "./support/channel-rules";
import { err, json } from "./support/api";
import { wrap } from "./support/render";
import { gitlab, mattermost, recordingFetch, T, type Handler } from "./support/tracker";

vi.mock("next/navigation", () => ({
  useSearchParams: () => new URLSearchParams(""),
  useRouter: () => ({ push: vi.fn(), replace: vi.fn() }),
  useParams: () => ({}),
  usePathname: () => "/",
}));

import {
  AgentWhereAgentsAnswer,
  InstanceLimitCard,
  InstanceWhereAgentsAnswer,
  OrgWhereAgentsAnswer,
  WorkspaceWhereAgentsAnswer,
} from "@/components/channels/where-agents-answer-levels";
import { GeneralTab } from "@/components/settings/general-tab";
import { sectionHomes } from "@/lib/routes";

// P6-CHL-3 (`14 §16`, D-534, C-1223..C-1225): "Where agents answer" at the four levels.

const LABEL = "chat.example.org";
const integration = {
  id: "i1", org_id: "o1", scope: "org", connector_id: "mattermost", tenant_ref: "x", tenant_label: LABEL, config: {}, status: "active",
  status_reason: null, created_at: T, updated_at: T,
};
const org = (extra: Record<string, unknown> = {}) => ({
  id: "o1", slug: "acme", name: "Acme", my_role: "owner", settings: {}, effective_channel_max_members: { value: 80, level: "org" }, created_at: T, ...extra,
});
const workspace = (extra: Record<string, unknown> = {}) => ({
  id: "w1", org_id: "o1", slug: "ops", name: "Operations", my_role: "owner", timezone: "UTC", memory_language: "english", byo_posture: null,
  channel_max_members: null, effective_channel_max_members: { value: 80, level: "org" }, created_at: T, updated_at: T, ...extra,
});
const presence = { id: "p1", agent_id: "a1", integration_id: "i1", connector_id: "mattermost", tenant_label: LABEL, mode: "shared", handle: "@aurora", status: "active", served: true, bindings: { count: 1 }, connection: null, created_at: T };
const rule = (n: number, extra: Record<string, unknown> = {}) => ({
  id: `r${n}`, level: "org", integration_id: "i1", integration_label: LABEL, space_ref: `C${n}`, space_label: "town-square", space_kind: "channel", effect: "deny",
  created_by_label: "Ada", created_at: T, ...extra,
});
const page = (items: unknown[]) => () => json(200, { items, next_cursor: null });
const spaces = {
  items: [
    { space_ref: "C1", label: "town-square", kind: "channel", bot_present: true, member_count: 312 },
    { space_ref: "G1", label: "secret-plans", kind: "private", bot_present: true, member_count: 1 },
  ],
};

function orgSetup(extra: Record<string, Handler> = {}) {
  return recordingFetch({
    "GET /v1/connectors": () => json(200, { items: [mattermost, gitlab] }),
    "GET /v1/orgs/o1": () => json(200, org({ settings: {}, effective_channel_max_members: { value: 100, level: "instance" } })),
    "GET /v1/orgs/o1/channel-integrations": page([integration]),
    ...orgRuleRoutes(),
    "GET /v1/integrations/i1/spaces": () => json(200, spaces),
    ...extra,
  });
}

/** (C-1232) A connection serving the workspace's organization, as the workspace's own read gives it. */
const wsPlatform = { integration_id: "i1", connector_id: "mattermost", platform_label: "Mattermost", tenant_label: LABEL, scope: "org" };

function workspaceSetup(extra: Record<string, Handler> = {}) {
  return recordingFetch({
    "GET /v1/connectors": () => json(200, { items: [mattermost] }),
    "GET /v1/orgs/o1": () => json(200, org({ my_role: "member" })),
    "GET /v1/workspaces/w1": () => json(200, workspace()),
    ...workspaceRuleRoutes(),
    // After the shared empty one: this workspace's organization has a platform.
    "GET /v1/workspaces/w1/channel-rule-platforms": () => json(200, { items: [wsPlatform] }),
    ...extra,
  });
}

function agentSetup(extra: Record<string, Handler> = {}, presences: unknown[] = [presence]) {
  return recordingFetch({
    "GET /v1/connectors": () => json(200, { items: [mattermost, gitlab] }),
    "GET /v1/workspaces/w1": () => json(200, workspace({ channel_max_members: 50, effective_channel_max_members: { value: 50, level: "workspace" } })),
    "GET /v1/agents/a1/presences": () => json(200, { items: presences }),
    ...agentRuleRoutes(),
    ...extra,
  });
}

const limitInput = () => screen.findByLabelText("Answer only in channels with at most … members") as Promise<HTMLInputElement>;
const hintOf = (input: HTMLInputElement) => document.getElementById(`${input.id}-hint`)?.textContent;
const save = () => fireEvent.click(screen.getByRole("button", { name: "Save member limit" }));

describe("the member limit at each level", () => {
  it("organization: the inherited value is the placeholder, and the hint names the instance", async () => {
    const calls = orgSetup();
    wrap(<OrgWhereAgentsAnswer orgId="o1" />);
    expect(await screen.findByRole("heading", { name: "Where agents answer" })).toBeInTheDocument();
    const input = await limitInput();
    expect(input.value).toBe("");
    expect(input.placeholder).toBe("100");
    expect(hintOf(input)).toBe("The instance allows at most 100. Direct messages are always answered.");
    // The instance's setting is an instance admin's read: never asked for here.
    expect(calls.some((c) => c.key.includes("/v1/admin/"))).toBe(false);
  });

  it("organization with its own lower value: the instance's value isn't known here, and no admin route is read", async () => {
    const calls = orgSetup({ "GET /v1/orgs/o1": () => json(200, org({ settings: { channel_max_members: 40 }, effective_channel_max_members: { value: 40, level: "org" } })) });
    wrap(<OrgWhereAgentsAnswer orgId="o1" />);
    const input = await limitInput();
    await waitFor(() => expect(input.value).toBe("40"));
    expect(input.placeholder).toBe("Same as the instance");
    expect(hintOf(input)).toBe("It can be at most the instance's limit. Direct messages are always answered.");
    expect(calls.some((c) => c.key.includes("/v1/admin/"))).toBe(false);
  });

  it("workspace: inherits from the organization, and saves through the workspace's PATCH", async () => {
    const calls = workspaceSetup({ "PATCH /v1/workspaces/w1": () => json(200, workspace({ channel_max_members: 50 })) });
    wrap(<WorkspaceWhereAgentsAnswer workspace={workspace() as never} />);
    const input = await limitInput();
    await waitFor(() => expect(input.placeholder).toBe("80"));
    expect(hintOf(input)).toBe("Your organization allows at most 80. Direct messages are always answered.");
    fireEvent.change(input, { target: { value: "50" } });
    save();
    expect(await screen.findByText("Saved.")).toBeInTheDocument();
    expect(calls.find((c) => c.key === "PATCH /v1/workspaces/w1")?.body).toEqual({ channel_max_members: 50 });
  });

  it("an emptied field saves null: the level inherits again", async () => {
    const calls = orgSetup({
      "GET /v1/orgs/o1": () => json(200, org({ settings: { channel_max_members: 40 }, effective_channel_max_members: { value: 40, level: "org" } })),
      "PATCH /v1/orgs/o1": () => json(200, org()),
    });
    wrap(<OrgWhereAgentsAnswer orgId="o1" />);
    const input = await limitInput();
    await waitFor(() => expect(input.value).toBe("40"));
    fireEvent.change(input, { target: { value: "" } });
    save();
    await waitFor(() => expect(calls.find((c) => c.key === "PATCH /v1/orgs/o1")?.body).toEqual({ settings: { channel_max_members: null } }));
  });

  it("agent: the hint names the workspace's limit, and saves through the agent's PATCH", async () => {
    const calls = agentSetup({ "PATCH /v1/agents/a1": () => json(200, { id: "a1" }) });
    wrap(<AgentWhereAgentsAnswer agentId="a1" agentName="Daneel" wsId="w1" />);
    const input = await limitInput();
    await waitFor(() => expect(input.placeholder).toBe("50"));
    expect(hintOf(input)).toBe("Your workspace allows at most 50. Direct messages are always answered.");
    fireEvent.change(input, { target: { value: "20" } });
    save();
    await waitFor(() => expect(calls.find((c) => c.key === "PATCH /v1/agents/a1")?.body).toEqual({ channel_max_members: 20 }));
  });

  it.each([
    [80, "instance", "Can't be more than 80 (the instance limit)."],
    [80, "org", "Can't be more than 80 (the organization limit)."],
    [50, "workspace", "Can't be more than 50 (the workspace limit)."],
  ])("a value above the ceiling %i (%s) is the field's error", async (ceiling, level, words) => {
    workspaceSetup({
      "PATCH /v1/workspaces/w1": () => json(422, { error: { code: "channel_limit_above_ceiling", message: "no", details: { ceiling, level } } }),
    });
    wrap(<WorkspaceWhereAgentsAnswer workspace={workspace() as never} />);
    const input = await limitInput();
    fireEvent.change(input, { target: { value: "500" } });
    save();
    expect((await screen.findByRole("alert")).textContent).toBe(words);
    expect(input).toHaveAttribute("aria-invalid", "true");
  });

  it("only a whole number of at least 2 is sent", async () => {
    const calls = workspaceSetup();
    wrap(<WorkspaceWhereAgentsAnswer workspace={workspace() as never} />);
    const input = await limitInput();
    for (const bad of ["1", "many", "2.5"]) {
      fireEvent.change(input, { target: { value: bad } });
      save();
      expect((await screen.findByRole("alert")).textContent).toBe("Enter a whole number, at least 2.");
    }
    expect(calls.some((c) => c.key.startsWith("PATCH"))).toBe(false);
  });

  const row = { id: "i1", scope: "instance", connector_id: "mattermost", tenant_label: LABEL, status: "active", usage: [], serves: "all" } as never;

  it("instance: the default, that it applies to every platform, and a save through the settings routes with a confirmation", async () => {
    const calls = recordingFetch({
      ...instanceRuleRoutes(),
      "POST /v1/admin/settings/channels/preview": () =>
        json(200, { generation: 1, diff: [{ key: "channels.max_members", before: 100, after: 500 }], loosening: [{ key: "channels.max_members", reason: "raised" }], affected_orgs: [], affected_orgs_total: 0, warnings: [] }),
      "PUT /v1/admin/settings/channels": () => json(200, channelsSection(500, "dashboard")),
    });
    wrap(<InstanceWhereAgentsAnswer row={row} connector={mattermost as never} />);
    const input = await limitInput();
    expect(input.placeholder).toBe("100");
    expect(hintOf(input)).toBe("Default 100. Applies to every platform. Direct messages are always answered.");
    fireEvent.change(input, { target: { value: "500" } });
    save();
    const dialog = await screen.findByRole("alertdialog").catch(() => screen.findByRole("dialog"));
    expect(calls.some((c) => c.key === "PUT /v1/admin/settings/channels")).toBe(false);
    fireEvent.click(within(dialog).getByRole("button", { name: "Yes, save" }));
    await waitFor(() =>
      expect(calls.find((c) => c.key === "PUT /v1/admin/settings/channels")?.body).toEqual({ generation: 1, values: { "channels.max_members": 500 } }),
    );
    expect(calls.find((c) => c.key === "GET /v1/admin/channel-space-rules")?.url).toContain("integration_id=i1");
  });

  it("instance: a value set in Helm is read-only", async () => {
    recordingFetch({ ...instanceRuleRoutes(), "GET /v1/admin/settings/channels": () => json(200, channelsSection(60, "helm", true)) });
    wrap(<InstanceWhereAgentsAnswer row={row} connector={mattermost as never} />);
    expect(await screen.findByText("Set by the installation")).toBeInTheDocument();
    expect(screen.queryByLabelText("Answer only in channels with at most … members")).toBeNull();
    expect(screen.queryByRole("button", { name: "Save member limit" })).toBeNull();
  });

  it("an issue tracker's connection has no member limit", async () => {
    const calls = recordingFetch(instanceRuleRoutes());
    wrap(<InstanceWhereAgentsAnswer row={{ ...(row as object), connector_id: "gitlab" } as never} connector={gitlab as never} />);
    expect(await screen.findByRole("button", { name: /Add channel/ })).toBeInTheDocument();
    expect(screen.queryByLabelText("Answer only in channels with at most … members")).toBeNull();
    expect(calls.some((c) => c.key === "GET /v1/admin/settings/channels")).toBe(false);
  });

  it("All settings and Set in Helm lead to Chat platforms for the section", () => {
    expect(sectionHomes("channels")).toEqual([{ topic: "Chat platforms", label: "Chat platforms", href: "/admin/chat-platforms" }]);
  });
});

describe("the channel lists", () => {
  it("rows name the channel, the platform and whether it is blocked; the allow line only with an allowed row", async () => {
    orgSetup({ "GET /v1/orgs/o1/channel-space-rules": page([rule(1)]) });
    wrap(<OrgWhereAgentsAnswer orgId="o1" />);
    const list = await screen.findByRole("list", { name: `Channel list for Mattermost · ${LABEL}` });
    expect(list.textContent).toContain("~town-square");
    expect(list.textContent).toContain("Mattermost");
    expect(list.textContent).toContain("Blocked");
    expect(screen.queryByText("Agents here answer only in allowed channels on Mattermost.")).toBeNull();
    cleanup();

    orgSetup({ "GET /v1/orgs/o1/channel-space-rules": page([rule(1), rule(2, { effect: "allow", space_label: "ops" })]) });
    wrap(<OrgWhereAgentsAnswer orgId="o1" />);
    expect(await screen.findByText("Agents here answer only in allowed channels on Mattermost.")).toBeInTheDocument();
    expect(screen.getByRole("list", { name: `Channel list for Mattermost · ${LABEL}` }).textContent).toContain("Allowed");
  });

  it("a private channel the reader may not see is 'A private channel', never a name or its id", async () => {
    orgSetup({ "GET /v1/orgs/o1/channel-space-rules": page([rule(7, { space_label: null, space_kind: "private", space_ref: "G-HIDDEN-REF" })]) });
    wrap(<OrgWhereAgentsAnswer orgId="o1" />);
    expect(await screen.findByText("A private channel")).toBeInTheDocument();
    expect(document.body.textContent).not.toContain("G-HIDDEN-REF");
    expect(document.body.textContent).not.toContain("~A private channel");
    fireEvent.click(screen.getByRole("button", { name: /Remove A private channel/ }));
    expect(await screen.findByText(/Only a member of a private channel can add it again\./)).toBeInTheDocument();
    expect(screen.getByRole("heading", { name: "Remove this private channel from the list?" })).toBeInTheDocument();
  });

  it("removes an entry after saying what that changes", async () => {
    const calls = orgSetup({
      "GET /v1/orgs/o1/channel-space-rules": page([rule(1)]),
      "DELETE /v1/orgs/o1/channel-space-rules/r1": () => json(204, null),
    });
    wrap(<OrgWhereAgentsAnswer orgId="o1" />);
    fireEvent.click(await screen.findByRole("button", { name: /Remove ~town-square/ }));
    expect(await screen.findByText("Agents here can answer in ~town-square again, unless another rule closes it.")).toBeInTheDocument();
    expect(calls.some((c) => c.key.startsWith("DELETE"))).toBe(false);
    fireEvent.click(screen.getByRole("button", { name: "Remove from list" }));
    await waitFor(() => expect(calls.some((c) => c.key === "DELETE /v1/orgs/o1/channel-space-rules/r1")).toBe(true));
  });

  async function openAdd() {
    fireEvent.click(await screen.findByRole("button", { name: `Add channel on Mattermost · ${LABEL}` }));
    return screen.findByRole("dialog");
  }

  it("Add channel: the rules picker with member counts, Block first, and Allow when chosen", async () => {
    const calls = orgSetup({ "POST /v1/orgs/o1/channel-space-rules": () => json(201, rule(1)) });
    wrap(<OrgWhereAgentsAnswer orgId="o1" />);
    const dialog = await openAdd();
    const square = await within(dialog).findByRole("radio", { name: /~town-square/ });
    expect(square.closest("label")?.textContent).toContain("312 members");
    expect(within(dialog).getByRole("radio", { name: /~secret-plans/ }).closest("label")?.textContent).toContain("Private · 1 member");
    expect(calls.find((c) => c.key === "GET /v1/integrations/i1/spaces")?.url).toBe("?for=rules&limit=50");
    const submit = within(dialog).getByRole("button", { name: "Add channel" });
    expect(submit).toBeDisabled();
    expect(within(dialog).getByRole("radio", { name: /^Block/ })).toBeChecked();
    fireEvent.click(square);
    fireEvent.click(within(dialog).getByRole("radio", { name: /^Allow/ }));
    fireEvent.click(submit);
    await waitFor(() =>
      expect(calls.find((c) => c.key === "POST /v1/orgs/o1/channel-space-rules")?.body).toEqual({ integration_id: "i1", space_ref: "C1", effect: "allow" }),
    );
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
  });

  it("Add channel: typing searches on the server", async () => {
    const calls = orgSetup();
    wrap(<OrgWhereAgentsAnswer orgId="o1" />);
    const dialog = await openAdd();
    fireEvent.change(within(dialog).getByLabelText("Search channels"), { target: { value: "town" } });
    await waitFor(() => expect(calls.some((c) => c.url === "?for=rules&limit=50&query=town")).toBe(true));
  });

  it.each([
    [409, "already_listed", "~town-square is already on this list."],
    [422, "too_many_entries", "A list holds at most 200 channels."],
    [503, "connector_unavailable", "The chat platform host did not answer in time. Try again in a moment."],
  ])("Add channel: %i %s in words, and the dialog stays", async (status, code, words) => {
    orgSetup({ "POST /v1/orgs/o1/channel-space-rules": () => err(status, code) });
    wrap(<OrgWhereAgentsAnswer orgId="o1" />);
    const dialog = await openAdd();
    fireEvent.click(await within(dialog).findByRole("radio", { name: /~town-square/ }));
    fireEvent.click(within(dialog).getByRole("button", { name: "Add channel" }));
    expect((await within(dialog).findByRole("alert")).textContent).toBe(words);
  });

  it("a connection the organization switched off takes no new entry; its entries can still be removed", async () => {
    orgSetup({
      "GET /v1/orgs/o1/channel-integrations": page([{ ...integration, scope: "instance", org_id: null, in_use: false }]),
      "GET /v1/orgs/o1/channel-space-rules": page([rule(1)]),
    });
    wrap(<OrgWhereAgentsAnswer orgId="o1" />);
    expect(await screen.findByRole("button", { name: /Remove ~town-square/ })).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: /Add channel/ })).toBeNull();
  });
});

describe("the workspace's card", () => {
  // (FIX-317, D-540) The platforms come from the workspace's own read, so a workspace with no agent lists them too.
  it("with no agent it lists the platforms and adds a Block entry, never reading an agent, the organization's list or an admin route", async () => {
    const calls = workspaceSetup({
      "GET /v1/workspaces/w1/agents": page([]),
      "GET /v1/integrations/i1/spaces": () => json(200, spaces),
      "POST /v1/workspaces/w1/channel-space-rules": () => json(201, rule(1, { level: "workspace" })),
    });
    wrap(<WorkspaceWhereAgentsAnswer workspace={workspace() as never} />);
    fireEvent.click(await screen.findByRole("button", { name: `Add channel on Mattermost · ${LABEL}` }));
    const dialog = await screen.findByRole("dialog");
    fireEvent.click(await within(dialog).findByRole("radio", { name: /~town-square/ }));
    expect(within(dialog).getByRole("radio", { name: /^Block/ })).toBeChecked();
    fireEvent.click(within(dialog).getByRole("button", { name: "Add channel" }));
    await waitFor(() =>
      expect(calls.find((c) => c.key === "POST /v1/workspaces/w1/channel-space-rules")?.body).toEqual({ integration_id: "i1", space_ref: "C1", effect: "deny" }),
    );
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
    const asked = calls.map((c) => c.key);
    expect(asked.filter((k) => k.includes("/agents") || k.includes("presence") || k === "GET /v1/orgs/o1/channel-integrations" || k.includes("/v1/admin/"))).toEqual([]);
  });

  it("an issue tracker among them is marked as one", async () => {
    workspaceSetup({
      "GET /v1/connectors": () => json(200, { items: [mattermost, gitlab] }),
      "GET /v1/workspaces/w1/channel-rule-platforms": () =>
        json(200, { items: [{ integration_id: "i2", connector_id: "gitlab", platform_label: "GitLab", tenant_label: "gitlab.example.org", scope: "instance" }] }),
      "GET /v1/workspaces/w1/channel-space-rules": page([rule(1, { integration_id: "i2", space_label: "group/project", level: "workspace" })]),
    });
    wrap(<WorkspaceWhereAgentsAnswer workspace={workspace() as never} />);
    const list = await screen.findByRole("list", { name: "Channel list for GitLab · gitlab.example.org" });
    // A tracker's space is named as it is, without the "~" of a chat channel.
    await waitFor(() => expect(within(list).getByText("group/project")).toBeInTheDocument());
  });

  it("when no platform serves the organization it says so", async () => {
    workspaceSetup({ "GET /v1/workspaces/w1/channel-rule-platforms": () => json(200, { items: [] }) });
    wrap(<WorkspaceWhereAgentsAnswer workspace={workspace() as never} />);
    expect(await screen.findByText("No chat platform serves your organization.")).toBeInTheDocument();
  });

  it("a failed read of the platforms shows the error, never an empty list", async () => {
    workspaceSetup({
      "GET /v1/workspaces/w1/agents": page([]),
      "GET /v1/workspaces/w1/channel-rule-platforms": () => err(403, "workspace_access_required", "The platforms are not yours to read."),
    });
    wrap(<WorkspaceWhereAgentsAnswer workspace={workspace() as never} />);
    const alert = await screen.findByRole("alert");
    expect(within(alert).getByRole("button", { name: "Try again" })).toBeInTheDocument();
    expect(screen.queryByText("No chat platform serves your organization.")).toBeNull();
    expect(screen.queryByRole("button", { name: /Add channel/ })).toBeNull();
  });

  it("is on General for the workspace's owners only, and nobody else asks for its lists", async () => {
    workspaceSetup();
    wrap(<GeneralTab workspace={workspace() as never} canOwn />);
    expect(await screen.findByRole("heading", { name: "Where agents answer" })).toBeInTheDocument();
    cleanup();

    for (const [my_role, canOwn] of [["member", false], [null, false]] as const) {
      const calls = workspaceSetup();
      wrap(<GeneralTab workspace={workspace({ my_role }) as never} canOwn={canOwn} />);
      await screen.findByLabelText("Name");
      expect(screen.queryByTestId("where-agents-answer")).toBeNull();
      expect(calls.some((c) => c.key.includes("channel-space-rules") || c.key.includes("channel-rule-platforms") || c.key.includes("presence-options"))).toBe(false);
      cleanup();
    }
  });
});

describe("the agent's card", () => {
  it("lists one platform per chat the agent is on, and reads the effective rule only when opened", async () => {
    const calls = agentSetup({
      "GET /v1/agents/a1/channel-rules": () =>
        json(200, {
          max_members: { value: 50, level: "workspace" },
          entries: [rule(1), rule(2, { level: "workspace", effect: "allow", space_label: null, space_kind: "private" })],
        }),
    });
    wrap(<AgentWhereAgentsAnswer agentId="a1" agentName="Daneel" wsId="w1" />);
    expect(await screen.findByRole("button", { name: `Add channel on Mattermost · ${LABEL}` })).toBeInTheDocument();
    expect(calls.some((c) => c.key === "GET /v1/agents/a1/channel-rules")).toBe(false);

    const fold = screen.getByText("Where Daneel answers");
    const details = fold.closest("details")!;
    details.open = true;
    fireEvent(details, new Event("toggle"));
    expect(await screen.findByText("At most 50 members (set by your workspace). Direct messages are always answered.")).toBeInTheDocument();
    const rules = await screen.findByRole("list", { name: `Channel rules on Mattermost · ${LABEL}` });
    expect(within(rules).getAllByRole("listitem").map((l) => l.textContent)).toEqual([
      "~town-squareBlockedSet by your organization",
      "A private channelAllowedSet by your workspace",
    ]);
    expect(calls.find((c) => c.key === "GET /v1/agents/a1/channel-rules")?.url).toBe("?integration_id=i1");
  });
});

// A read that lacks a field (an older server, a reduced answer) is "inherit" or "not told": it never takes the page down.
describe("answers without the optional fields", () => {
  const bare = { id: "o1", slug: "acme", name: "Acme", my_role: "owner" };

  it("an organization with no settings and no limit in force: the field is empty, and the card stands", async () => {
    orgSetup({ "GET /v1/orgs/o1": () => json(200, bare) });
    wrap(<OrgWhereAgentsAnswer orgId="o1" />);
    const input = await limitInput();
    expect(input.value).toBe("");
    expect(input.placeholder).toBe("Same as the instance");
    expect(hintOf(input)).toBe("It can be at most the instance's limit. Direct messages are always answered.");
    expect(await screen.findByRole("button", { name: /Add channel/ })).toBeInTheDocument();
  });

  it("a workspace and its organization without limit fields", async () => {
    workspaceSetup({
      "GET /v1/orgs/o1": () => json(200, bare),
      "GET /v1/workspaces/w1": () => json(200, { id: "w1", org_id: "o1", slug: "ops", name: "Operations", my_role: "owner" }),
      "GET /v1/workspaces/w1/channel-rule-platforms": () => json(200, {}),
    });
    wrap(<WorkspaceWhereAgentsAnswer workspace={workspace() as never} />);
    const input = await limitInput();
    expect(input.value).toBe("");
    expect(hintOf(input)).toBe("Direct messages are always answered.");
    expect(await screen.findByText("No chat platform serves your organization.")).toBeInTheDocument();
  });

  it("a platform without its labels is still listed, by its connector", async () => {
    workspaceSetup({ "GET /v1/workspaces/w1/channel-rule-platforms": () => json(200, { items: [{ integration_id: "i1", connector_id: "mattermost" }] }) });
    wrap(<WorkspaceWhereAgentsAnswer workspace={workspace() as never} />);
    expect(await screen.findByRole("button", { name: "Add channel on Mattermost" })).toBeInTheDocument();
  });

  it("an agent, its workspace and its presences without them, and an effective rule with nothing in it", async () => {
    agentSetup({
      "GET /v1/agents/a1": () => json(200, { id: "a1" }),
      "GET /v1/workspaces/w1": () => json(200, { id: "w1" }),
      "GET /v1/agents/a1/channel-rules": () => json(200, {}),
    });
    wrap(<AgentWhereAgentsAnswer agentId="a1" agentName="Daneel" wsId="w1" />);
    expect((await limitInput()).value).toBe("");
    const details = (await screen.findByText("Where Daneel answers")).closest("details")!;
    details.open = true;
    fireEvent(details, new Event("toggle"));
    expect(await screen.findByText("The rules couldn't be read.")).toBeInTheDocument();
    expect(screen.queryByText("No channel is blocked or on a list of allowed channels.")).toBeNull();
  });

  it("an agent whose chats answer has no list", async () => {
    agentSetup({ "GET /v1/agents/a1/presences": () => json(200, {}) });
    wrap(<AgentWhereAgentsAnswer agentId="a1" agentName="Daneel" wsId="w1" />);
    expect(await screen.findByText("Daneel isn't on a chat platform yet.")).toBeInTheDocument();
  });

  it("an instance settings section without its settings: no limit field, and the card stands", async () => {
    const calls = recordingFetch({ ...instanceRuleRoutes(), "GET /v1/admin/settings/channels": () => json(200, { items: [] }) });
    wrap(<InstanceLimitCard />);
    await waitFor(() => expect(calls.some((c) => c.key === "GET /v1/admin/settings/channels")).toBe(true));
    expect(await screen.findByRole("heading", { name: "Where agents answer" })).toBeInTheDocument();
    await waitFor(() => expect(screen.queryByRole("status", { name: /Loading/ })).toBeNull());
    await new Promise((r) => setTimeout(r, 30));
    expect(screen.getByRole("heading", { name: "Where agents answer" })).toBeInTheDocument();
    expect(screen.queryByLabelText("Answer only in channels with at most … members")).toBeNull();
  });
});
