import { cleanup, fireEvent, screen, waitFor, within } from "@testing-library/react";
import { describe, expect, it, vi } from "vitest";

import { agentRuleRoutes } from "./support/channel-rules";
import { json } from "./support/api";
import { wrap } from "./support/render";
import { mattermost, recordingFetch, T, workspace, type Handler } from "./support/tracker";

vi.mock("next/navigation", () => ({
  useSearchParams: () => new URLSearchParams(""),
  useRouter: () => ({ push: vi.fn(), replace: vi.fn() }),
  useParams: () => ({}),
  usePathname: () => "/",
}));

import { AgentChannelsTab, ByoChats } from "@/components/channels/agent-channels-tab";

// P6-CHL-3 (`14 §16`, C-1225): why an agent is silent, on its chats.

const presence = { id: "p1", agent_id: "a1", integration_id: "i1", connector_id: "mattermost", tenant_label: "chat.example.org", mode: "shared", handle: "@aurora", status: "active", served: true, bindings: { count: 1 }, connection: null, created_at: T };
const option = { integration_id: "i1", scope: "org", connector_id: "mattermost", connector_name: "Mattermost", tenant_label: "chat.example.org", modes: ["shared"], can_attach: ["shared"], presence_setup: {}, attached: true };
const binding = (closed: unknown, label = "town-square", id = "b1") => ({
  id, integration_id: "i1", space_ref: id, space_label: label, agent_id: "a1", listen: "mentions", followups_need_mention: false, active: true, bound_by: null, created_at: T, closed,
});

function setup(bindings: unknown[], extra: Record<string, Handler> = {}, { orgRole = "owner", wsRole = "owner", instanceAdmin = false } = {}) {
  return recordingFetch({
    ...agentRuleRoutes(),
    "GET /v1/me": () => json(200, { user: { id: "u", is_instance_admin: instanceAdmin }, memberships: [] }),
    "GET /v1/connectors": () => json(200, { items: [mattermost] }),
    "GET /v1/orgs/o1": () => json(200, { id: "o1", slug: "acme", name: "Acme", settings: {}, my_role: orgRole, created_at: T }),
    "GET /v1/orgs/o1/channel-integrations": () => json(200, { items: [], next_cursor: null }),
    "GET /v1/workspaces/w1": () => json(200, { ...workspace, slug: "ops", my_role: wsRole }),
    "GET /v1/agents/a1/presences": () => json(200, { items: [presence] }),
    "GET /v1/agents/a1/presence-options": () => json(200, { items: [option] }),
    "GET /v1/agents/a1/space-bindings": () => json(200, { items: bindings }),
    "GET /v1/agents/a1/reach": () => json(200, { items: [], next_cursor: null }),
    ...extra,
  });
}

const view = (canOwn = true) => wrap(<AgentChannelsTab agentId="a1" agentName="Daneel" orgId="o1" wsId="w1" canOwn={canOwn} />);

describe("a closed channel", () => {
  const cases: [string, unknown, string][] = [
    ["denied by the organization", { reason: "denied", level: "org" }, "Blocked by your organization."],
    ["denied for the agent", { reason: "denied", level: "agent" }, "Blocked for Daneel."],
    ["not on the workspace's allowed channels", { reason: "not_allowed", level: "workspace" }, "Not on your workspace's allowed channels."],
    [
      "too many members",
      { reason: "too_many_members", level: "instance", limit: 100, member_count: 312 },
      "~town-square has 312 members; agents here answer in channels of at most 100 (instance).",
    ],
    ["an unknown member count", { reason: "member_count_unknown", level: null }, "Member count couldn't be read."],
    // A private channel's binding comes without `member_count` (C-1225): no number is made up.
    [
      "too many members, count not told",
      { reason: "too_many_members", level: "workspace", limit: 50 },
      "~town-square has more members than agents here answer.",
    ],
  ];

  it.each(cases)("%s: Not answering, with the reason", async (_name, closed, reason) => {
    setup([binding(closed)]);
    view();
    const row = await screen.findByTestId("binding-closed");
    expect(row.textContent).toBe(`Not answering${reason}`);
  });

  it("an open channel has no warning", async () => {
    setup([binding(null)]);
    view();
    await screen.findByRole("list", { name: "Space binding list" });
    expect(screen.queryByTestId("binding-closed")).toBeNull();
  });

  const linked = async (closed: unknown, who: Parameters<typeof setup>[2]) => {
    setup([binding(closed)], {}, who);
    view();
    return screen.findByTestId("binding-closed");
  };

  it("links to the level's page only where the viewer may open it", async () => {
    const orgDeny = { reason: "denied", level: "org" };
    let row = await linked(orgDeny, { orgRole: "admin" });
    await waitFor(() => expect(within(row).getByRole("link")).toHaveAttribute("href", "/o/acme/chat-platforms"));
    cleanup();

    row = await linked(orgDeny, { orgRole: "member" });
    await screen.findByRole("heading", { name: "Where agents answer" }).catch(() => null);
    expect(within(row).queryByRole("link")).toBeNull();
    cleanup();

    row = await linked({ reason: "not_allowed", level: "workspace" }, { orgRole: "member" });
    await waitFor(() => expect(within(row).getByRole("link")).toHaveAttribute("href", "/o/acme/w/ops/settings?tab=general"));
    cleanup();

    const instance = { reason: "denied", level: "instance" };
    row = await linked(instance, { instanceAdmin: true });
    await waitFor(() => expect(within(row).getByRole("link")).toHaveAttribute("href", "/admin/chat-platforms"));
    cleanup();

    row = await linked(instance, { instanceAdmin: false });
    expect(within(row).queryByRole("link")).toBeNull();
  });

  it("someone who doesn't own the workspace gets no names, no card, and none of their reads (D-538)", async () => {
    const calls = setup([binding({ reason: "denied", level: "org" })], {}, { orgRole: "admin", wsRole: null as never });
    view(false);
    expect(await screen.findByText("Answers in 1 channel. Workspace owners can see which.")).toBeInTheDocument();
    expect(screen.queryByTestId("where-agents-answer")).toBeNull();
    expect(screen.queryByTestId("agent-effective-rules")).toBeNull();
    expect(screen.queryByTestId("binding-closed")).toBeNull();
    const asked = calls.map((c) => c.key);
    expect(asked.filter((k) => k.includes("space-bindings") || k.includes("channel-space-rules") || k.includes("channel-rules") || k === "GET /v1/agents/a1")).toEqual([]);
  });

  it("an owner who may use none of the controls gets no card either", async () => {
    const calls = setup([binding(null)]);
    wrap(<ByoChats agentId="a1" agentName="Daneel" orgId="o1" wsId="w1" canOwn={false} canUse={false} />);
    await screen.findByText("Answers in 1 channel. Workspace owners can see which.");
    expect(screen.queryByTestId("where-agents-answer")).toBeNull();
    expect(calls.some((c) => c.key.includes("channel-space-rules"))).toBe(false);
  });
});

describe("binding a closed channel", () => {
  const spaces = {
    items: [
      { space_ref: "C1", label: "town-square", kind: "channel", bot_present: true, closed: { reason: "too_many_members", level: "instance", limit: 100, member_count: 312 } },
      { space_ref: "C2", label: "ops", kind: "channel", bot_present: true, closed: null },
    ],
  };

  async function openPicker() {
    view();
    fireEvent.click(await screen.findByRole("button", { name: "Add to a channel" }));
    return (await screen.findByLabelText("Channel")) as HTMLSelectElement;
  }

  it("asks about this agent, shows closed channels disabled and says why", async () => {
    const calls = setup([], { "GET /v1/integrations/i1/spaces": () => json(200, spaces) });
    const select = await openPicker();
    expect(calls.find((c) => c.key === "GET /v1/integrations/i1/spaces")?.url).toBe("?mine=true&agent_id=a1");
    expect(Array.from(select.options).map((o) => [o.textContent, o.disabled])).toEqual([
      ["Select…", false],
      ["# town-square (not answering)", true],
      ["# ops", false],
    ]);
    expect(screen.getByRole("list", { name: "Channels that can't be added" }).textContent).toBe(
      "town-square: ~town-square has 312 members; agents here answer in channels of at most 100 (instance).",
    );
  });

  it("a 422 space_closed on bind is the same sentence", async () => {
    setup([], {
      "GET /v1/integrations/i1/spaces": () => json(200, spaces),
      "POST /v1/agents/a1/space-bindings": () => json(422, { error: { code: "space_closed", message: "closed", details: { reason: "denied", level: "workspace" } } }),
    });
    const select = await openPicker();
    fireEvent.change(select, { target: { value: "C2" } });
    fireEvent.click(screen.getByRole("button", { name: "Add to this channel" }));
    expect((await screen.findByRole("alert")).textContent).toBe("Blocked by your workspace.");
  });
});

describe("a signed-in read without a user", () => {
  it("shows the closed line with no link to the instance's page", async () => {
    setup([binding({ reason: "denied", level: "instance" })], { "GET /v1/me": () => json(200, {}) });
    view();
    const row = await screen.findByTestId("binding-closed");
    await new Promise((r) => setTimeout(r, 30));
    expect(row.textContent).toBe("Not answeringBlocked for the whole instance.");
    expect(within(row).queryByRole("link")).toBeNull();
  });
});
