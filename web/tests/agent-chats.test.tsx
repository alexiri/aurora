import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { act, cleanup, fireEvent, render, renderHook, screen, waitFor, within } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";

import { err, json, mockFetch, type Handler } from "./support/api";
import { seedMoreControls } from "./support/render";

// (FIX-314, D-537; C-1229..C-1231) Where an agent is in chat: on the agent's header and its Automations page, on the
// workspace's agent cards and under each connection on the organization's Chat platforms page.

const router = vi.hoisted(() => ({ replace: vi.fn(), push: vi.fn() }));
vi.mock("next/navigation", () => ({
  useParams: () => ({ org: "acme", ws: "ops", handle: "scout" }),
  useRouter: () => router,
  usePathname: () => "/o/acme/w/ops/agents/scout",
  useSearchParams: () => new URLSearchParams(),
}));
vi.mock("@/components/agents/chat-tab", () => ({ ChatTab: () => <div data-testid="chat-tab" /> }));
vi.mock("@/components/agents/byo-settings", () => ({ ByoSettings: () => <div data-testid="byo-settings" /> }));

import { AgentPage } from "@/components/agents/agent-page";
import { AgentsView } from "@/components/agents/agents-view";
import { AutomationsTab } from "@/components/automations/automations-tab";
import { ChannelsView } from "@/components/channels/channels-view";
import {
  useAttachPresence,
  useCreateSpaceBinding,
  useDeleteSpaceBinding,
  useDetachPresence,
  usePatchPresence,
  useReattachPresence,
  useSetDmDefault,
} from "@/lib/api/channels";

afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
  window.history.replaceState(null, "", "/");
});

const page = (items: unknown[]) => () => json(200, { items, next_cursor: null });

const presence = (over: Record<string, unknown> = {}) => ({
  id: "p1", agent_id: "a1", integration_id: "i1", connector_id: "mattermost", tenant_label: "chat.example.com", mode: "shared", handle: "aurora",
  status: "active", status_reason: null, served: true, connection: null, setup: null, poll: "normal", created_at: "2026-01-01T00:00:00Z",
  bindings: { count: 3 }, ...over,
});
const own = presence({ id: "p2", integration_id: "i2", tenant_label: "other.example.com", mode: "dedicated", handle: "@ops-helper", bindings: { count: 0 } });
const bindingRow = {
  id: "b1", integration_id: "i1", space_ref: "C1", space_label: "~secret-room", agent_id: "a1", listen: "mentions", followups_need_mention: false, closed: null,
  active: true, bound_by: null, created_at: "2026-01-01T00:00:00Z",
};
const connectors = [{ id: "mattermost", display_name: "Mattermost", icon_url: "/v1/connectors/mattermost/icon", capabilities: {}, presence_setup: {}, integration_setup: {} }];
const agent = { id: "a1", handle: "scout", name: "Scout", kind: "hosted", is_default: false, avatar_url: null, brief: null, frozen: null, updated_at: "2026-01-01T00:00:00Z" };

function base(over: { orgRole?: string; wsRole?: string | null; administers?: boolean; agent?: Record<string, unknown> } = {}): Record<string, Handler> {
  const wsRole = over.wsRole === undefined ? "member" : over.wsRole;
  return {
    "GET /v1/resolve": () => json(200, { org: { id: "o1" }, workspace: { id: "w1" } }),
    "GET /v1/workspaces/w1/agents": page([over.agent ?? agent]),
    "GET /v1/workspaces/w1": () => json(200, { id: "w1", org_id: "o1", name: "Ops", my_role: wsRole, administers: over.administers ?? false, timezone: "Europe/Zurich", contacts: { workspace_owners: [], org_admins: [] } }),
    "GET /v1/orgs/o1": () => json(200, { id: "o1", slug: "acme", name: "Acme", my_role: over.orgRole ?? "member", settings: {} }),
    "GET /v1/orgs/o1/workspaces": page([{ id: "w1", slug: "ops", name: "Ops" }, { id: "w2", slug: "lab", name: "Lab" }]),
    "GET /v1/connectors": () => json(200, { items: connectors }),
    "GET /v1/agents/a1/schedules": page([]),
    "GET /v1/agents/a1/webhooks": page([]),
    "GET /v1/agents/a1/presences": () => json(200, { items: [presence(), own] }),
    "GET /v1/agents/a1/presence-options": () => json(200, { items: [] }),
    "GET /v1/agents/a1/space-bindings": () => json(200, { items: [bindingRow] }),
  };
}

function mount(ui: React.ReactNode, routes: Record<string, Handler>, more = false) {
  const fetch = mockFetch(routes);
  const qc = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  seedMoreControls(qc, more);
  render(<QueryClientProvider client={qc}>{ui}</QueryClientProvider>);
  return () =>
    fetch.mock.calls.map(([r]) => {
      const method = r instanceof Request ? r.method : "GET";
      return `${method} ${new URL(r instanceof Request ? r.url : String(r), "http://localhost").pathname}`;
    });
}

const tab = (canOwn: boolean, initialFilter: "all" | "chats" = "all") => (
  <AutomationsTab agentId="a1" agentName="Scout" agentBase="/o/acme/w/ops/agents/scout" orgId="o1" wsId="w1" canOwn={canOwn} initialFilter={initialFilter} />
);

describe("the agent's header", () => {
  it("names each chat the agent is in, with the bot, the state and the channels, linking to Automations' chats", async () => {
    mount(<AgentPage />, base());
    const chats = await screen.findByRole("list", { name: "In chat" });
    const links = within(chats).getAllByRole("link");
    expect(links).toHaveLength(2);
    expect(links[0]).toHaveTextContent("chat.example.com · @aurora · On · in 3 channels");
    expect(links[0]).toHaveAttribute("href", "/o/acme/w/ops/agents/scout?tab=channels");
    expect(within(links[0]!).getByRole("img", { name: "Mattermost" })).toHaveAttribute("src", "/v1/connectors/mattermost/icon");
    // The agent's own bot is not bound to channels: no count.
    expect(links[1]).toHaveTextContent("other.example.com · @ops-helper · On");
    expect(links[1]).not.toHaveTextContent("channel");
    expect(chats.closest("header")).not.toBeNull();
  });

  it("says when the organization does not use the platform", async () => {
    mount(<AgentPage />, { ...base(), "GET /v1/agents/a1/presences": () => json(200, { items: [presence({ served: false, bindings: { count: 1 } })] }) });
    expect(await screen.findByRole("list", { name: "In chat" })).toHaveTextContent("chat.example.com · @aurora · Paused · in 1 channel");
  });

  it("shows nothing for an agent that is in no chat", async () => {
    const calls = mount(<AgentPage />, { ...base(), "GET /v1/agents/a1/presences": () => json(200, { items: [] }) });
    await screen.findByTestId("chat-tab");
    await waitFor(() => expect(calls()).toContain("GET /v1/agents/a1/presences"));
    expect(screen.queryByRole("list", { name: "In chat" })).toBeNull();
  });

  it("a bring-your-own agent's chats are on its Connect page, which the header links to", async () => {
    window.history.replaceState(null, "", "/o/acme/w/ops/agents/scout?tab=connect");
    mount(<AgentPage />, {
      ...base({ agent: { ...agent, kind: "byo", byo: { posture: "enabled" } } }),
      "GET /v1/agents/a1/container-config": () => json(404, { error: { code: "not_found", message: "nf" } }),
    });
    const header = await screen.findByRole("list", { name: "In chat" });
    expect(within(header).getAllByRole("link")[0]).toHaveAttribute("href", "/o/acme/w/ops/agents/scout?tab=connect");
    const list = await screen.findByRole("list", { name: "Presence list" });
    expect(list).toHaveTextContent("Shared bot @aurora");
    expect(await screen.findByText("Answers in 3 channels. Workspace owners can see which.")).toBeInTheDocument();
  });
});

// (D-538) An issue tracker's "bot" is a person's account: an administrator without own access gets no handle, and no
// connection to tell it by, so the connector says what the platform is.
describe("a bring-your-own agent's Connect page", () => {
  const jira = { id: "jira", display_name: "Jira", icon_url: "/v1/connectors/jira/icon", capabilities: { open_spaces: true }, presence_setup: {}, integration_setup: {} };
  const reducedAccount = presence({ id: "p3", integration_id: "i3", connector_id: "jira", tenant_label: "jira.example.org", mode: "dedicated", handle: null, bindings: { count: 0 } });
  const ownBot = presence({ id: "p2", integration_id: "i2", tenant_label: "other.example.com", mode: "dedicated", handle: "@ops-helper", bindings: { count: 0 } });
  const option = (over: Record<string, unknown>) => ({
    integration_id: "i9", scope: "org", connector_id: "mattermost", connector_name: "Mattermost", tenant_label: "new.example.com", modes: ["dedicated", "shared"],
    can_attach: ["shared"], presence_setup: {}, attached: false, ...over,
  });

  function byoRoutes(over: Parameters<typeof base>[0], items: unknown[]): Record<string, Handler> {
    window.history.replaceState(null, "", "/o/acme/w/ops/agents/scout?tab=connect");
    return {
      ...base({ ...over, agent: { ...agent, kind: "byo", byo: { posture: "enabled" } } }),
      "GET /v1/connectors": () => json(200, { items: [...connectors, jira] }),
      "GET /v1/agents/a1/presences": () => json(200, { items }),
    };
  }
  const chatsGroup = async () => {
    await screen.findByRole("list", { name: "Presence list" });
    return document.getElementById("chats")!;
  };

  it("shows an administrator without own access the accounts as such, and nothing to press", async () => {
    const calls = mount(<AgentPage />, byoRoutes({ orgRole: "admin", wsRole: null, administers: true }, [reducedAccount, ownBot, presence()]), true);
    const group = await chatsGroup();
    const list = within(group).getByRole("list", { name: "Presence list" });
    await waitFor(() => expect(within(list).getByText("jira.example.org").closest("li")).toHaveTextContent("Own account"));
    const account = within(list).getByText("jira.example.org").closest("li")!;
    expect(account).not.toHaveTextContent("Own bot");
    expect(account).not.toHaveTextContent("@");
    expect(list).toHaveTextContent("Own bot @ops-helper");
    expect(list).toHaveTextContent("Shared bot @aurora");
    // Hidden, not disabled: no attach, detach, re-attach or setup control, and no line that would reveal one.
    expect(within(group).queryAllByRole("button")).toEqual([]);
    expect(within(group).queryAllByRole("combobox")).toEqual([]);
    expect(within(group).queryByText("Attach and detach chats")).toBeNull();
    expect(within(group).getByText("Answers in 3 channels. Workspace owners can see which.")).toBeInTheDocument();
    expect(calls()).not.toContain("GET /v1/agents/a1/presence-options");
    expect(calls()).not.toContain("GET /v1/agents/a1/space-bindings");
    // The header too: the platform, "Own account" with no handle, and the state.
    const header = screen.getByRole("list", { name: "In chat" });
    await waitFor(() => expect(header).toHaveTextContent("jira.example.org · Own account · On"));
  });

  it("hides from a member what needs an owner, and keeps what a member may do", async () => {
    mount(
      <AgentPage />,
      {
        ...byoRoutes({ wsRole: "member" }, [ownBot]),
        "GET /v1/agents/a1/presence-options": () =>
          json(200, { items: [option({}), option({ integration_id: "i8", connector_id: "jira", connector_name: "Jira", tenant_label: "jira.example.org", modes: ["dedicated"], can_attach: [], connection: { app_id: "jira-dc", app_name: "Jira", method_id: "token", candidates: [] } })] }),
      },
      true,
    );
    const group = await chatsGroup();
    const list = within(group).getByRole("list", { name: "Presence list" });
    // The agent's own bot is re-attached by owners; anyone who uses the agent may detach it.
    expect(within(list).getByRole("button", { name: "Detach" })).toBeInTheDocument();
    expect(within(list).queryByRole("button", { name: "Re-attach" })).toBeNull();
    // Attaching: the shared bot only. The agent's own bot or account is not offered at all.
    const identity = await within(group).findByRole("combobox", { name: "Identity" });
    expect(within(identity).getByRole("option", { name: "Shared bot" })).toBeInTheDocument();
    expect(within(group).queryByRole("option", { name: "Dedicated bot for this agent" })).toBeNull();
    expect(within(group).queryByRole("button", { name: "Connect Scout's Jira account" })).toBeNull();
  });

  it("an owner keeps every control", async () => {
    mount(
      <AgentPage />,
      { ...byoRoutes({ wsRole: "owner" }, [ownBot]), "GET /v1/agents/a1/presence-options": () => json(200, { items: [option({ can_attach: ["shared", "dedicated"] })] }) },
      true,
    );
    const group = await chatsGroup();
    expect(await within(group).findByRole("option", { name: "Dedicated bot for this agent" })).toBeEnabled();
    const list = within(group).getByRole("list", { name: "Presence list" });
    expect(await within(list).findByRole("button", { name: "Re-attach" })).toBeEnabled();
    expect(within(list).getByRole("button", { name: "Detach" })).toBeEnabled();
  });
});

describe("Automations at Use", () => {
  it("a member sees the bot and the channel count, no channel names and no setup controls", async () => {
    const calls = mount(tab(false), base());
    const rows = await screen.findByRole("list", { name: "Automations" });
    expect(rows).toHaveTextContent("In chats on Mattermost · Shared bot @aurora · in 3 channels");
    expect(rows).toHaveTextContent("In chats on Mattermost · Own bot @ops-helper");
    const presences = await screen.findByRole("list", { name: "Presence list" });
    expect(presences).toHaveTextContent("Shared bot @aurora");
    expect(presences).toHaveTextContent("Own bot @ops-helper");
    expect(screen.getByText("Answers in 3 channels. Workspace owners can see which.")).toBeInTheDocument();
    expect(document.body).not.toHaveTextContent("secret-room");
    expect(calls()).not.toContain("GET /v1/agents/a1/space-bindings");
    expect(within(presences).queryByRole("button", { name: "Detach" })).toBeNull();
    expect(screen.queryByRole("checkbox", { name: "Show progress in chat" })).toBeNull();
    // The gated block says so, with the standard line.
    const gate = screen.getByText("Attach, detach and progress in chat").closest("[data-altitude]")!;
    fireEvent.click(within(gate as HTMLElement).getByRole("button", { name: "Show" }));
    expect(await screen.findByRole("checkbox", { name: "Show progress in chat" })).toBeInTheDocument();
    expect(within(screen.getByRole("list", { name: "Presence list" })).getAllByRole("button", { name: "Detach" })).toHaveLength(2);
  });

  it("an owner sees the channel names; changing them stays behind the standard line", async () => {
    mount(tab(true), base({ wsRole: "owner" }));
    const names = await screen.findByRole("list", { name: "Space binding list" });
    expect(names).toHaveTextContent("~secret-room");
    expect(within(names).queryByRole("button", { name: "Remove binding ~secret-room" })).toBeNull();
    expect(screen.queryByText(/Workspace owners can see which/)).toBeNull();
    const gate = screen.getByText("Listening, follow-ups and removing channels").closest("[data-altitude]")!;
    fireEvent.click(within(gate as HTMLElement).getByRole("button", { name: "Show" }));
    expect(await screen.findByRole("button", { name: "Remove binding ~secret-room" })).toBeInTheDocument();
  });

  // (D-538) Administering a workspace gives the bot and the count, never the channels' names.
  it.each([
    ["one of its members", "member"],
    ["not one of its people", null],
  ])("an administrator of the workspace who is %s reads the count and no names", async (_who, wsRole) => {
    const calls = mount(tab(false), base({ orgRole: "admin", administers: true, wsRole }), true);
    expect(await screen.findByText("Answers in 3 channels. Workspace owners can see which.")).toBeInTheDocument();
    // The workspace has been read by now: it says this person administers it.
    await waitFor(() => expect(calls()).toContain("GET /v1/orgs/o1"));
    expect(screen.queryByRole("list", { name: "Space binding list" })).toBeNull();
    expect(screen.queryByRole("heading", { name: "Space bindings" })).toBeNull();
    expect(document.body).not.toHaveTextContent("secret-room");
    expect(calls()).not.toContain("GET /v1/agents/a1/space-bindings");
  });

  it("a failed read of the chats is an error, never 'Chats 0'", async () => {
    mount(tab(false), { ...base(), "GET /v1/agents/a1/presences": () => err(500, "internal", "boom") });
    expect(await screen.findByRole("alert")).toBeInTheDocument();
    expect(screen.getByRole("button", { name: /try again|retry/i })).toBeInTheDocument();
    expect(screen.queryByRole("radio", { name: "Chats 0" })).toBeNull();
    expect(screen.queryByRole("heading", { name: "No automations yet" })).toBeNull();
    expect(screen.queryByRole("heading", { name: "Not attached anywhere" })).toBeNull();
  });
});

describe("an agent's own tracker account in Automations", () => {
  const account = presence({
    connector_id: "jira", tenant_label: "jira.example.org", mode: "dedicated", handle: "@alice", bindings: { count: 0 },
    connection: { id: "c1", label: "Alice", scope: "workspace" },
  });

  it("while paused reads as an account that is not answering, never as a bot in chats", async () => {
    mount(tab(false, "chats"), { ...base(), "GET /v1/agents/a1/presences": () => json(200, { items: [{ ...account, served: false }] }) });
    const rows = await screen.findByRole("list", { name: "Automations" });
    expect(rows).toHaveTextContent("Own account @alice · not answering");
    expect(rows).not.toHaveTextContent("In chats on");
    expect(rows).not.toHaveTextContent("Own bot");
  });
});

// The agents cards (C-1230) and each connection's list (C-1231) summarise many agents: a change to one agent's chats
// reads them again, wherever they are cached.
describe("a change to an agent's chats", () => {
  const summaries = [
    ["workspaces", "w1", "agent-chats"],
    ["orgs", "o1", "channel-integrations", "i1", "agents"],
  ];
  const others = [
    ["workspaces", "w1", "agents"],
    ["orgs", "o1", "agents"],
  ];

  it.each([
    ["attaching", () => useAttachPresence("a1"), { integration_id: "i1", mode: "shared" }],
    ["re-attaching", () => useReattachPresence("a1"), { id: "p1" }],
    ["detaching", () => useDetachPresence("a1"), "p1"],
    ["changing a presence's settings", () => usePatchPresence("a1"), { id: "p1", setup: {} }],
    ["adding a channel", () => useCreateSpaceBinding("a1"), { integration_id: "i1", space_ref: "C1" }],
    ["removing a channel", () => useDeleteSpaceBinding("a1"), "b1"],
    ["choosing who answers direct messages", () => useSetDmDefault(), { integration_id: "i1", agent_id: "a1" }],
  ] as const)("%s reads both lists again", async (_name, hook, vars) => {
    vi.stubGlobal("fetch", vi.fn(async () => json(200, {})));
    const qc = new QueryClient();
    for (const key of [...summaries, ...others]) qc.setQueryData(key, { items: [] });
    const { result } = renderHook(hook as () => { mutateAsync: (v: unknown) => Promise<unknown> }, {
      wrapper: ({ children }) => <QueryClientProvider client={qc}>{children}</QueryClientProvider>,
    });
    await act(async () => {
      await result.current.mutateAsync(vars);
    });
    for (const key of summaries) expect(qc.getQueryState(key)?.isInvalidated, key.join("/")).toBe(true);
    for (const key of others) expect(qc.getQueryState(key)?.isInvalidated, key.join("/")).toBe(false);
  });
});

describe("the workspace's agents", () => {
  const summary = { integration_id: "i1", connector_id: "mattermost", platform_label: "Mattermost", tenant_label: "chat.example.com", mode: "shared", handle: "aurora", status: "active", served: true, bindings_count: 2 };

  it("each card says where its agent is in chat, from one list for the workspace", async () => {
    const calls = mount(<AgentsView />, {
      ...base(),
      "GET /v1/workspaces/w1/agents": page([agent, { ...agent, id: "a2", handle: "quiet", name: "Quiet" }]),
      "GET /v1/workspaces/w1/agent-chats": () => json(200, { items: [{ agent_id: "a1", presences: [summary] }] }),
    });
    const lists = await screen.findAllByRole("list", { name: "In chat" });
    expect(lists).toHaveLength(1);
    expect(lists[0]).toHaveTextContent("chat.example.com · @aurora · On · in 2 channels");
    expect(await within(lists[0]!).findByRole("img", { name: "Mattermost" })).toBeInTheDocument();
    // On the card of the agent that is in the chat, not the quiet one's.
    expect(lists[0]!.closest("li")).toHaveTextContent("@scout");
    expect(calls().filter((c) => c.includes("presences"))).toHaveLength(0);
    expect(calls().filter((c) => c === "GET /v1/workspaces/w1/agent-chats")).toHaveLength(1);
  });

  it("calls a tracker account without a handle its own account", async () => {
    mount(<AgentsView />, {
      ...base({ orgRole: "admin", wsRole: null, administers: true }),
      "GET /v1/connectors": () => json(200, { items: [{ id: "jira", display_name: "Jira", icon_url: "/v1/connectors/jira/icon", capabilities: { open_spaces: true } }] }),
      "GET /v1/workspaces/w1/agent-chats": () =>
        json(200, { items: [{ agent_id: "a1", presences: [{ ...summary, connector_id: "jira", platform_label: "Jira", tenant_label: "jira.example.org", mode: "dedicated", handle: null, bindings_count: 0 }] }] }),
    });
    const list = await screen.findByRole("list", { name: "In chat" });
    await waitFor(() => expect(list).toHaveTextContent("jira.example.org · Own account · On"));
  });

  it("says when the chats could not be read", async () => {
    mount(<AgentsView />, { ...base(), "GET /v1/workspaces/w1/agent-chats": () => err(500, "chats_broke", "The chats could not be read.") });
    expect(await screen.findByText("The chats could not be read.")).toBeInTheDocument();
    // The agents are still listed.
    expect(await screen.findByText("@scout")).toBeInTheDocument();
  });
});

describe("the organization's Chat platforms", () => {
  const integration = (over: Record<string, unknown> = {}) => ({
    id: "i1", org_id: "o1", scope: "org", connector_id: "mattermost", tenant_ref: "x", tenant_label: "chat.example.com", config: {},
    shared_bot: { handle: "aurora", display_name: "Aurora" }, status: "active", status_reason: null, created_at: "2026-01-01T00:00:00Z", updated_at: "2026-01-01T00:00:00Z", ...over,
  });
  const row = {
    agent_id: "a1", agent_name: "Scout", agent_handle: "scout", workspace_id: "w2", workspace_name: "Lab", mode: "shared", handle: "aurora",
    status: "active", served: true, bindings_count: 1,
  };
  const orgRoutes = (i: Record<string, unknown>, agents: unknown[]): Record<string, Handler> => ({
    ...base({ orgRole: "admin" }),
    "GET /v1/orgs/o1/channel-integrations": page([i]),
    "GET /v1/connector-availability": () => json(200, { items: [], instance_admins: [] }),
    "GET /v1/orgs/o1/channel-integrations/i1/agents": () => json(200, { items: agents }),
  });

  it("lists the organization's agents under its own connection, each linked, with workspace, bot, state and channels", async () => {
    mount(<ChannelsView orgId="o1" />, orgRoutes(integration(), [row]));
    const list = await screen.findByRole("list", { name: "Agents on chat.example.com" });
    expect(within(list).getByRole("link", { name: "Scout" })).toHaveAttribute("href", "/o/acme/w/lab/agents/scout");
    expect(list).toHaveTextContent("Lab · Shared bot @aurora · On · in 1 channel");
  });

  it("on an instance connection the list replaces the bare count", async () => {
    mount(<ChannelsView orgId="o1" />, orgRoutes(integration({ org_id: null, scope: "instance", editable: false, in_use: true, usage_here: { presences: 1, bindings: 1, dm_defaults: 0 } }), [row]));
    const card = await screen.findByTestId("org-instance-row");
    expect(await within(card).findByRole("link", { name: "Scout" })).toBeInTheDocument();
    expect(card).not.toHaveTextContent("are on it.");
    expect(card).not.toHaveTextContent("is on it.");
  });

  it("says when none is on it", async () => {
    mount(<ChannelsView orgId="o1" />, orgRoutes(integration(), []));
    expect(await screen.findByText("No agent of Acme is on it yet.")).toBeInTheDocument();
  });
});
