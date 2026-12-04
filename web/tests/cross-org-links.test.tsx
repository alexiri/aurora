import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { describe, expect, it, vi } from "vitest";

import { PeerApprovalCard } from "@/components/chat/peer-approval-card";
import { CrossOrgSettingsTab, ALLOW_LABEL, GATE_LABEL } from "@/components/org/cross-org-settings";
import { PeersTab } from "@/components/peers/peers-tab";
import type { Org } from "@/lib/api/queries";
import type { TranscriptEvent } from "@/lib/api/conversations";
import { err, json, type Handler } from "./support/api";

// (P6-XORG-2, D-543) The screens of agent links across organizations: the organization's rules and list, the picker,
// the paused and asking states, and the approval card that names the other organization.

function mockFetch(routes: Record<string, Handler>) {
  const fn = vi.fn(async (input: Request | string | URL) => {
    const req = typeof input === "string" ? new Request(new URL(input, "http://localhost")) : (input as Request);
    const url = new URL(req.url, "http://localhost");
    const h = routes[`${req.method} ${url.pathname}`];
    return h ? h(req) : err(404, "not_found");
  });
  vi.stubGlobal("fetch", fn);
  return fn;
}

function wrap(ui: React.ReactNode) {
  const qc = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  return render(<QueryClientProvider client={qc}>{ui}</QueryClientProvider>);
}

const org = (cross?: Record<string, unknown>) =>
  ({ id: "o1", slug: "acme", name: "Acme", my_role: "admin", settings: cross ? { agent_links_cross_org: cross } : {} }) as unknown as Org;

const me = (orgs: string[]) =>
  json(200, { user: { id: "u1", display_name: "Ada", email: "ada@example.test" }, memberships: orgs.map((id) => ({ org: { id, slug: id }, workspaces: [] })) });

const choices = { items: [{ id: "o1", name: "Acme" }, { id: "o2", name: "Globex" }, { id: "o3", name: "Initech" }], next_cursor: null };

const orgLink = {
  id: "l1", agent: { agent_id: "a1", name: "Daneel", handle: "daneel" }, other_organization_id: "o2", other_organization_name: "Globex",
  other_agent: { agent_id: "a2", name: "NightManager", handle: "nightmanager" }, direction: "outgoing", state: "paused",
  paused: { reason: "not_partner", organization_name: "Globex", line: "Paused: Globex no longer allows links with Acme" },
  created_by: { kind: "person", display_name: "Ada Lovelace" }, created_at: "2026-12-01T00:00:00Z",
};

function orgRoutes(patches: unknown[], links: unknown[] = []) {
  return {
    "GET /v1/me": () => me(["o1", "o2", "o3"]),
    "GET /v1/orgs": () => json(200, choices),
    "GET /v1/orgs/o1/agent-links": () => json(200, { items: links }),
    "PATCH /v1/orgs/o1": async (r: Request) => {
      patches.push(await r.json());
      return json(200, org());
    },
  } satisfies Record<string, Handler>;
}

describe("Organization › Settings › Agent links", () => {
  it("is off when the answer carries no setting, states what is shared, and asks before turning it on", async () => {
    const patches: unknown[] = [];
    mockFetch(orgRoutes(patches));
    wrap(<CrossOrgSettingsTab org={org()} />);
    const allow = screen.getByRole("switch", { name: ALLOW_LABEL }) as HTMLInputElement;
    expect(allow.checked).toBe(false);
    expect((screen.getByRole("switch", { name: GATE_LABEL }) as HTMLInputElement).checked).toBe(true);
    expect(screen.getByText(/a task's text, the messages inside the task and its one report/)).toBeTruthy();
    expect(screen.getByText(/Never the task text\./)).toBeTruthy();
    expect(await screen.findByText("No agent here is linked with another organization")).toBeTruthy();
    fireEvent.click(allow);
    const dialog = await screen.findByRole("dialog");
    expect(dialog.textContent).toContain("any organization that also allows it");
    expect(patches).toEqual([]);
    fireEvent.click(within(dialog).getByRole("button", { name: "Allow links" }));
    await waitFor(() => expect(patches).toEqual([{ settings: { agent_links_cross_org: { enabled: true } } }]));
  });

  it("asks before turning it off and before dropping the model rule; restoring the rule is immediate", async () => {
    const patches: unknown[] = [];
    mockFetch(orgRoutes(patches));
    wrap(<CrossOrgSettingsTab org={org({ enabled: true, partners: null, governance_gate: true })} />);
    fireEvent.click(screen.getByRole("switch", { name: ALLOW_LABEL }));
    let dialog = await screen.findByRole("dialog");
    expect(dialog.textContent).toContain("Open tasks with other organizations end now");
    fireEvent.click(within(dialog).getByRole("button", { name: "Stop links" }));
    await waitFor(() => expect(patches).toEqual([{ settings: { agent_links_cross_org: { enabled: false } } }]));
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
    fireEvent.click(screen.getByRole("switch", { name: GATE_LABEL }));
    dialog = await screen.findByRole("dialog");
    fireEvent.click(within(dialog).getByRole("button", { name: "Turn the rule off" }));
    await waitFor(() => expect(patches[1]).toEqual({ settings: { agent_links_cross_org: { governance_gate: false } } }));
  });

  it("names partners: saving a narrower list needs no question, widening it does", async () => {
    const patches: unknown[] = [];
    mockFetch(orgRoutes(patches));
    wrap(<CrossOrgSettingsTab org={org({ enabled: true, partners: null, governance_gate: true })} />);
    fireEvent.click(screen.getByRole("radio", { name: /Only organizations I name/ }));
    expect(screen.getByText("No organization is named, so no link with another organization can be made.")).toBeTruthy();
    fireEvent.click(await screen.findByRole("checkbox", { name: "Globex" }));
    // The organization itself is never offered.
    expect(screen.queryByRole("checkbox", { name: "Acme" })).toBeNull();
    fireEvent.click(screen.getByRole("button", { name: "Save" }));
    await waitFor(() => expect(patches).toEqual([{ settings: { agent_links_cross_org: { partners: ["o2"] } } }]));
    expect(screen.queryByRole("dialog")).toBeNull();
    await waitFor(() => expect(screen.getByTestId("save-bar-saved")).toBeTruthy());
    fireEvent.click(screen.getByRole("checkbox", { name: "Initech" }));
    fireEvent.click(screen.getByRole("button", { name: "Save" }));
    const dialog = await screen.findByRole("dialog");
    expect(dialog.textContent).toContain("the 2 organizations you named");
    expect(patches).toHaveLength(1);
    fireEvent.click(within(dialog).getByRole("button", { name: "Save and allow" }));
    await waitFor(() => expect(patches[1]).toEqual({ settings: { agent_links_cross_org: { partners: ["o2", "o3"] } } }));
  });

  it("lists the links with state and who linked, and names a partner it cannot read by its id", async () => {
    mockFetch(orgRoutes([], [orgLink]));
    wrap(<CrossOrgSettingsTab org={org({ enabled: true, partners: ["o9"], governance_gate: true })} />);
    const table = await screen.findByRole("table", { name: "Links with other organizations" });
    for (const text of ["Daneel", "Globex", "NightManager", "Daneel hands tasks to NightManager", "Paused", "Paused: Globex no longer allows links with Acme"]) {
      expect(table.textContent).toContain(text);
    }
    expect(table.textContent).toContain("Ada");
    expect(await screen.findByRole("checkbox", { name: "An organization you aren't in (o9)" })).toBeTruthy();
  });
});

const link = {
  id: "l1", revision: 3, created_at: "2026-01-01T00:00:00Z", updated_at: "2026-01-01T00:00:00Z",
  self: { agent_id: "a1", policy: "ask" },
  peer: { agent_id: "a2", handle: "nightmanager", name: "NightManager", workspace_id: "w2", workspace_name: "Service", organization_id: "o2", organization_name: "Globex", policy: "ask" },
  direction: "both", cross_org: true, paused: null, created_by: { kind: "person", display_name: "Ada" },
};
const candidate = {
  agent_id: "a2", name: "NightManager", handle: "nightmanager", workspace_id: "w2", workspace_name: "Service", organization_id: "o2",
  organization_name: "Globex", cross_org: true, linked: false, hosted: true, frozen: false,
};
const peersProps = { agentId: "a1", agentName: "Daneel", agentsHref: "/o/acme/w/main/agents", wsId: "w1" };

function peerRoutes(links: unknown[], over: Record<string, Handler> = {}, orgs = ["o1", "o2"]) {
  return {
    "GET /v1/me": () => me(orgs),
    "GET /v1/agents/a1/links": () => json(200, { items: links }),
    "GET /v1/agents/a1/peer-tasks": () => json(200, { items: [], next_cursor: null }),
    "GET /v1/agents/a1/linkable": () => json(200, { items: [candidate] }),
    ...over,
  };
}

async function openPicker() {
  fireEvent.click(await screen.findByRole("button", { name: "Link another agent" }));
  const dialog = await screen.findByRole("dialog");
  const picker = (await within(dialog).findByLabelText("Agent")) as HTMLSelectElement;
  return { dialog, picker };
}

describe("Other agents across organizations", () => {
  it("the picker names the organization, and says what crosses once one is chosen", async () => {
    mockFetch(peerRoutes([]));
    wrap(<PeersTab {...peersProps} />);
    const { dialog, picker } = await openPicker();
    expect(Array.from(picker.options).map((o) => o.textContent)).toContain("NightManager · Service · Globex");
    expect(within(dialog).queryByText(/another organization\./)).toBeNull();
    fireEvent.change(picker, { target: { value: "a2" } });
    expect(within(dialog).getByText(/NightManager belongs to Globex, another organization\./)).toBeTruthy();
    expect(within(dialog).queryByText(/Agents of other organizations are listed only/)).toBeNull();
  });

  it("someone in several organizations who is offered none of their agents is told the rule", async () => {
    mockFetch(peerRoutes([], { "GET /v1/agents/a1/linkable": () => json(200, { items: [] }) }));
    wrap(<PeersTab {...peersProps} />);
    fireEvent.click(await screen.findByRole("button", { name: "Link another agent" }));
    expect(await screen.findByText(/Agents of other organizations are listed only when both organizations allow links/)).toBeTruthy();
  });

  it.each([
    [422, "governance_gate", /A rule for links between organizations isn't met/],
    [404, "not_found", /Both organizations must allow links with each other/],
  ])("a refused link (%i %s) is said in a line that names the rule", async (status, code, line) => {
    mockFetch(peerRoutes([], { "POST /v1/agents/a1/links": () => err(status, code, "server words") }));
    wrap(<PeersTab {...peersProps} />);
    const { dialog, picker } = await openPicker();
    fireEvent.change(picker, { target: { value: "a2" } });
    fireEvent.click(within(dialog).getByRole("button", { name: "Link agents" }));
    expect((await within(dialog).findByRole("alert")).textContent).toMatch(line);
  });

  it("a link shows the other organization and what its first task waits for", async () => {
    mockFetch(peerRoutes([link]));
    wrap(<PeersTab {...peersProps} />);
    expect(await screen.findByText("· Service · Globex, another organization")).toBeTruthy();
    expect(screen.getByText("The first task waits for an approver on each side: of Daneel and of NightManager (Globex).")).toBeTruthy();
    expect(screen.queryByText("Paused")).toBeNull();
  });

  it.each([
    ["setting_off", "Paused: Globex no longer allows links with other organizations", false],
    ["governance_gate", "Paused: Globex requires the model governance of a sending organization to be at least as strict as its own, and it is not", true],
  ])("a link paused (%s) says so with the platform's line", async (reason, line, resumes) => {
    mockFetch(peerRoutes([{ ...link, peer: { ...link.peer, workspace_name: "" }, paused: { reason, organization_name: "Globex", line } }]));
    wrap(<PeersTab {...peersProps} />);
    expect(await screen.findByText(line)).toBeTruthy();
    expect(screen.getByText("Paused")).toBeTruthy();
    // A reader who cannot use the other workspace gets no name for it.
    expect(screen.getByText("· Globex, another organization")).toBeTruthy();
    expect(screen.queryByText(/The first task waits/)).toBeNull();
    expect(!!screen.queryByText(/a direction that doesn't break the rule resumes it/)).toBe(resumes);
  });
});

describe("the approval card of another organization's task", () => {
  const ev = (extra: Record<string, unknown>) =>
    ({
      seq: 3, type: "notice", ts: "2026-12-01T00:00:00Z",
      payload: { code: "peer_waiting_for_approval", text: "NightManager is waiting", approval_id: "ap1", peer_task_id: "t1", workspace_id: "w2", ...extra },
    }) as unknown as TranscriptEvent;

  it("names the organization", () => {
    mockFetch({});
    const e = ev({ organization: "Globex" });
    wrap(<PeerApprovalCard ev={e} events={[e]} />);
    expect(screen.getByTestId("peer-organization").textContent).toContain("This approval belongs to Globex, another organization.");
  });

  it("says nothing of organizations for a task inside one", () => {
    mockFetch({});
    const e = ev({});
    wrap(<PeerApprovalCard ev={e} events={[e]} />);
    expect(screen.queryByTestId("peer-organization")).toBeNull();
  });
});
