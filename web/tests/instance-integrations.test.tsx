import { fireEvent, screen, waitFor, within } from "@testing-library/react";
import { describe, expect, it, vi } from "vitest";

import { err, json } from "./support/api";
import { wrap } from "./support/render";
import { gitlab, instance, mattermost, org, recordingFetch, T, trackerPresence, type Handler } from "./support/tracker";

let search = "token=aui_secret";
vi.mock("next/navigation", () => ({
  useSearchParams: () => new URLSearchParams(search),
  useRouter: () => ({ push: vi.fn(), replace: vi.fn() }),
  useParams: () => ({}),
  usePathname: () => "/",
}));

import { MemberChatPlatformRows } from "@/components/channels/instance-org-row";
import { AccountChannelsView } from "@/components/channels/account-channels-view";
import { AgentChannelsTab } from "@/components/channels/agent-channels-tab";
import { ChannelsView } from "@/components/channels/channels-view";
import { LinkConfirmView } from "@/components/channels/link-confirm-view";
import { ConnectorsAdminView } from "@/components/connectors/connectors-admin-view";

/** (P6-ICH-3, `14 §15`) A chat platform connected once for every organization, as each screen shows it. */

const LABEL = "chat.example.org";
const FORBIDDEN = /instance integration|\bscope\b|\btenant\b/i;
const noForbiddenWords = () => expect(document.body.textContent ?? "").not.toMatch(FORBIDDEN);

const guided = {
  ...mattermost,
  integration_setup: {
    fields: [
      { name: "server_url", label: "Your Mattermost server", type: "text", required: true, store: "config" },
      { name: "team", label: "Team", type: "text", required: true, store: "config", choices: "from_validate" },
      { name: "bot_token", label: "Bot access token", type: "secret", required: true, store: "credentials" },
    ],
  },
};

const connectorAdmin = {
  id: "mattermost", display_name: "Mattermost", status: "active", version: "1.0.0", contract: 1, managed: true, type_id: "mattermost",
  manifest: {}, manifest_digest: "sha256:aa", approved_manifest_digest: "sha256:aa", approved_manifest: {}, widening: [], replicas: [],
  integration_count: 2, approved_at: T, created_at: T, settings: {}, secrets: {}, host_status: [], host_running: true,
};

const shared = (over: Record<string, unknown> = {}) => ({
  id: "i1", org_id: null, scope: "instance", serves: "all", served_org_ids: [], connector_id: "mattermost", tenant_ref: "x", tenant_label: LABEL,
  config: { server_url: `https://${LABEL}`, team: "alpha" }, shared_bot: { handle: "aurora", display_name: "Aurora" }, status: "active",
  status_reason: null, created_at: T, updated_at: T, ...over,
});

const usage = [
  { org_id: "o2", org_name: "Physics", presences: 4, bindings: 2, dm_defaults: 11 },
  { org_id: "o3", org_name: "Chemistry", presences: 1, bindings: 1, dm_defaults: 1 },
];

const adminRow = (over: Record<string, unknown> = {}) => ({ ...shared(), org: null, usage, ...over });

const orgList = { items: [{ id: "o1", name: "Acme" }, { id: "o2", name: "Physics" }, { id: "o3", name: "Chemistry" }], next_cursor: null };

const me = { user: { id: "u1", email: "ada@x.test", display_name: "Ada", is_instance_admin: true }, memberships: [] };

function admin(extra: Record<string, Handler> = {}, opts: { instanceRows?: unknown[]; orgRows?: unknown[]; connector?: unknown } = {}) {
  const connector = (opts.connector ?? guided) as { id: string; display_name: string };
  const type = {
    type_id: connector.id, name: connector.display_name, version: "1.0.0", publisher: "Aurora", icon_png_b64: null, setup_guide_md: null,
    manifest: {}, manifest_digest: "sha256:aa", instance_setup: { fields: [] }, hosts: 1, added: true,
  };
  const calls = recordingFetch({
    "GET /v1/me": () => json(200, me),
    "GET /v1/instance": () => json(200, instance()),
    "GET /v1/admin/connectors": () => json(200, { items: [{ ...connectorAdmin, id: connector.id, type_id: connector.id, display_name: connector.display_name }] }),
    "GET /v1/admin/connector-types": () => json(200, { host_running: true, items: [type] }),
    "GET /v1/admin/connector-host-tokens": () => json(200, { items: [] }),
    "GET /v1/connectors": () => json(200, { items: [connector] }),
    "GET /v1/admin/orgs": () => json(200, orgList),
    "GET /v1/admin/channel-integrations": () => json(200, { items: opts.instanceRows ?? [], next_cursor: null }),
    ...extra,
  });
  // The organizations' own integrations are the same route with `scope=org`.
  const base = globalThis.fetch;
  if (opts.orgRows) {
    vi.stubGlobal("fetch", async (input: Request) => {
      const url = new URL(input.url, "http://localhost");
      if (input.method === "GET" && url.pathname === "/v1/admin/channel-integrations" && url.searchParams.get("scope") === "org") {
        calls.push({ key: "GET /v1/admin/channel-integrations", body: null, url: url.search });
        return json(200, { items: opts.orgRows, next_cursor: null });
      }
      return base(input);
    });
  }
  return calls;
}

async function openPlatform(name = "Mattermost") {
  wrap(<ConnectorsAdminView />);
  fireEvent.click(await screen.findByRole("button", { name: `Manage ${name}` }));
  return screen.findByTestId("instance-integrations");
}

async function guidedToWho() {
  const section = await openPlatform();
  fireEvent.click(await within(section).findByRole("button", { name: "Connect for organizations" }));
  const dialog = await screen.findByTestId("instance-connect");
  fireEvent.change(within(dialog).getByLabelText("Your Mattermost server"), { target: { value: `https://${LABEL}` } });
  fireEvent.change(within(dialog).getByLabelText("Bot access token"), { target: { value: "tok" } });
  fireEvent.click(within(dialog).getByRole("button", { name: "Check" }));
  fireEvent.change(await screen.findByLabelText("Team"), { target: { value: "alpha" } });
  fireEvent.click(screen.getByRole("button", { name: "Next" }));
  return screen.findByTestId("instance-who-uses");
}

const probeAnswer = () => json(200, { choices: { team: [{ value: "alpha", label: "Alpha" }] }, tenant_label: LABEL, warnings: [] });

describe("Administration: Connected for organizations", () => {
  it("lists the platform's connections with who uses each, its agents and its status", async () => {
    const calls = admin({}, {
      instanceRows: [
        adminRow(),
        adminRow({ id: "i2", tenant_label: "second.example.org", serves: "selected", served_org_ids: ["o1", "o2", "o3"], usage: [], status: "disabled" }),
        adminRow({ id: "i3", tenant_label: "third.example.org", serves: "selected", served_org_ids: ["o2"], usage: [] }),
      ],
    });
    const section = await openPlatform();
    expect(within(section).getByRole("heading", { name: "Connected for organizations" })).toBeInTheDocument();
    const table = await within(section).findByRole("table");
    const row = (label: string) => within(table).getByRole("button", { name: label }).closest("tr")!;
    expect(row(LABEL)).toHaveTextContent("Every organization");
    expect(within(row(LABEL)).getByText("5")).toBeInTheDocument();
    expect(row("second.example.org")).toHaveTextContent("3 organizations");
    expect(row("second.example.org")).toHaveTextContent("disabled");
    expect(row("third.example.org")).toHaveTextContent("1 organization");
    const list = calls.find((c) => c.key === "GET /v1/admin/channel-integrations")!;
    expect(list.url).toContain("scope=instance");
    expect(list.url).toContain("connector_id=mattermost");
    noForbiddenWords();
  });

  it("connects for selected organizations with the guided stepper and a Who uses it step", async () => {
    const calls = admin({
      "POST /v1/admin/channel-integrations:probe": probeAnswer,
      "POST /v1/admin/channel-integrations": () => json(201, { ...shared({ serves: "selected", served_org_ids: ["o2"] }), doorbell: null }),
    });
    const who = await guidedToWho();
    expect(within(who).getByRole("radio", { name: /Every organization/ })).toBeChecked();
    fireEvent.click(within(who).getByRole("radio", { name: /Selected organizations/ }));
    // Nothing chosen: it says so and sends nothing.
    fireEvent.click(screen.getByRole("button", { name: "Connect" }));
    expect(await screen.findByText("Choose at least one organization.")).toBeInTheDocument();
    expect(calls.some((c) => c.key === "POST /v1/admin/channel-integrations")).toBe(false);
    fireEvent.change(await within(who).findByLabelText("Search organizations"), { target: { value: "phys" } });
    expect(within(who).queryByRole("checkbox", { name: "Chemistry" })).not.toBeInTheDocument();
    fireEvent.click(within(who).getByRole("checkbox", { name: "Physics" }));
    fireEvent.click(screen.getByRole("button", { name: "Connect" }));
    await screen.findByTestId("connected-done");
    expect(calls.find((c) => c.key === "POST /v1/admin/channel-integrations:probe")?.body).toEqual({
      connector_id: "mattermost", config: { server_url: `https://${LABEL}` }, credentials: { bot_token: "tok" },
    });
    expect(calls.find((c) => c.key === "POST /v1/admin/channel-integrations")?.body).toEqual({
      connector_id: "mattermost", config: { server_url: `https://${LABEL}`, team: "alpha" }, credentials: { bot_token: "tok" },
      serves: "selected", org_ids: ["o2"],
    });
    // The instance admin is in no organization here: no organization's agent picker.
    expect(screen.queryByText("1. Attach an agent")).not.toBeInTheDocument();
    expect(calls.some((c) => c.key.includes("/v1/orgs/"))).toBe(false);
    noForbiddenWords();
  });

  it("sends serves all without org_ids by default", async () => {
    const calls = admin({
      "POST /v1/admin/channel-integrations:probe": probeAnswer,
      "POST /v1/admin/channel-integrations": () => json(201, { ...shared(), doorbell: null }),
    });
    await guidedToWho();
    fireEvent.click(screen.getByRole("button", { name: "Connect" }));
    await screen.findByTestId("connected-done");
    const body = calls.find((c) => c.key === "POST /v1/admin/channel-integrations")?.body as Record<string, unknown>;
    expect(body.serves).toBe("all");
    expect(body).not.toHaveProperty("org_ids");
  });

  it("adds a tracker server with the same step and shows the webhook once", async () => {
    const calls = admin(
      {
        "POST /v1/admin/channel-integrations:probe": () => json(200, { choices: {}, tenant_label: "gitlab.example.org", warnings: [] }),
        "POST /v1/admin/channel-integrations": () =>
          json(201, { ...shared({ connector_id: "gitlab", tenant_label: "gitlab.example.org", shared_bot: null }), doorbell: { url: "https://a.test/hook", secret: "s3cret" } }),
      },
      { connector: gitlab },
    );
    const section = await openPlatform("GitLab");
    fireEvent.click(await within(section).findByRole("button", { name: "Connect for organizations" }));
    const dialog = await screen.findByTestId("instance-connect");
    fireEvent.change(within(dialog).getByLabelText("Your GitLab server"), { target: { value: "https://gitlab.example.org" } });
    fireEvent.click(within(dialog).getByRole("button", { name: "Check" }));
    await screen.findByText("Reached GitLab at gitlab.example.org.");
    expect(screen.getByText("Applies to every organization that uses gitlab.example.org.")).toBeInTheDocument();
    fireEvent.click(screen.getByRole("button", { name: "Next" }));
    fireEvent.click(await screen.findByRole("button", { name: "Next" }));
    await screen.findByTestId("instance-who-uses");
    fireEvent.click(screen.getByRole("button", { name: "Connect" }));
    expect(await screen.findByRole("dialog", { name: "Webhook for gitlab.example.org" })).toBeInTheDocument();
    expect(calls.find((c) => c.key === "POST /v1/admin/channel-integrations")?.body).toMatchObject({ connector_id: "gitlab", serves: "all" });
    noForbiddenWords();
  });

  it("offers to promote a team an organization already connected", async () => {
    const calls = admin({
      "POST /v1/admin/channel-integrations:probe": probeAnswer,
      "POST /v1/admin/channel-integrations": () =>
        json(409, {
          error: {
            code: "tenant_already_bound", message: "That workspace or server is already connected.",
            details: { bound_scope: "org", org: { id: "o2", name: "Physics" }, promotable: true, integration_id: "i9", tenant_label: "@aurora on chat" },
          },
        }),
      "POST /v1/admin/channel-integrations/i9/promote": () => json(200, shared({ id: "i9" })),
    });
    await guidedToWho();
    fireEvent.click(screen.getByRole("button", { name: "Connect" }));
    expect(await screen.findByText("Physics already connected @aurora on chat.")).toBeInTheDocument();
    fireEvent.click(screen.getByRole("button", { name: "Make it available to every organization" }));
    const promote = await screen.findByTestId("instance-promote");
    expect(within(promote).getByText("Agents, linked people and channels stay as they are. Physics's owners are told.")).toBeInTheDocument();
    fireEvent.click(within(promote).getByRole("button", { name: "Make available" }));
    await waitFor(() => expect(calls.find((c) => c.key === "POST /v1/admin/channel-integrations/i9/promote")?.body).toEqual({ serves: "all" }));
    await waitFor(() => expect(screen.queryByTestId("instance-promote")).not.toBeInTheDocument());
    expect(screen.queryByTestId("instance-connect")).not.toBeInTheDocument();
    noForbiddenWords();
  });

  it("says a team the instance admins already connected is in the table, not another organization's", async () => {
    admin({
      "POST /v1/admin/channel-integrations:probe": probeAnswer,
      "POST /v1/admin/channel-integrations": () =>
        json(409, { error: { code: "tenant_already_bound", message: "x", details: { bound_scope: "instance" } } }),
    });
    await guidedToWho();
    fireEvent.click(screen.getByRole("button", { name: "Connect" }));
    expect(await screen.findByText(`${LABEL} is already connected here. Open it under Connected for organizations.`)).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "Make it available to every organization" })).not.toBeInTheDocument();
    noForbiddenWords();
  });

  it("promotes from the Connected by an organization fold, keeping the organization selected", async () => {
    const own = { ...shared({ id: "i5", org_id: "o2", scope: "org", serves: undefined, tenant_label: "team.example.org" }), org: { id: "o2", name: "Physics" }, usage: [] };
    const calls = admin({ "POST /v1/admin/channel-integrations/i5/promote": () => json(200, shared({ id: "i5" })) }, { orgRows: [own] });
    const section = await openPlatform();
    expect(calls.some((c) => c.url.includes("scope=org"))).toBe(false);
    const fold = within(section).getByText("Connected by an organization");
    (fold.closest("details") as HTMLDetailsElement).open = true;
    fireEvent(fold.closest("details")!, new Event("toggle"));
    fireEvent.click(await within(section).findByRole("button", { name: "Make available to every organization… (team.example.org)" }));
    const promote = await screen.findByTestId("instance-promote");
    fireEvent.click(within(promote).getByRole("radio", { name: /Selected organizations/ }));
    const physics = await within(promote).findByRole("checkbox", { name: "Physics" });
    expect(physics).toBeChecked();
    expect(physics).toBeDisabled();
    fireEvent.click(within(promote).getByRole("checkbox", { name: "Chemistry" }));
    fireEvent.click(within(promote).getByRole("button", { name: "Make available" }));
    await waitFor(() =>
      expect(calls.find((c) => c.key === "POST /v1/admin/channel-integrations/i5/promote")?.body).toEqual({ serves: "selected", org_ids: ["o2", "o3"] }),
    );
  });
});

// (FIX-317, D-540) The instance's lists on an organization's own connection, from the same Administration page.
describe("Administration: the instance's lists of an organization's own connection", () => {
  const own = (over: Record<string, unknown> = {}) => ({
    ...shared({ id: "i5", org_id: "o2", scope: "org", serves: undefined, tenant_label: "team.example.org" }), org: { id: "o2", name: "Physics" }, usage: [], ...over,
  });
  const entry = (n: number, over: Record<string, unknown> = {}) => ({
    id: `r${n}`, level: "instance", integration_id: "i5", integration_label: "team.example.org", space_ref: `C${n}`, space_label: "town-square",
    space_kind: "channel", effect: "deny", created_by_label: "Ada", created_at: T, ...over,
  });

  async function openFold() {
    const section = await openPlatform();
    const fold = within(section).getByText("Connected by an organization").closest("details") as HTMLDetailsElement;
    fold.open = true;
    fireEvent(fold, new Event("toggle"));
    const row = (await within(section).findByText("team.example.org")).closest("li")!;
    return { section, row };
  }
  function openLists(row: HTMLElement) {
    const fold = within(row).getByText("Where agents answer").closest("details") as HTMLDetailsElement;
    fold.open = true;
    fireEvent(fold, new Event("toggle"));
  }

  it("shows the connection's entries under its organization, adds one through the instance's routes, and has no limit field", async () => {
    const calls = admin(
      {
        "GET /v1/admin/channel-space-rules": () => json(200, { items: [entry(1), entry(2, { effect: "allow", space_label: null, space_kind: "private" })], next_cursor: null }),
        // What the API answers the picker for this admin: no private channel they are not in.
        "GET /v1/integrations/i5/spaces": () => json(200, { items: [{ space_ref: "C3", label: "ops", kind: "channel", bot_present: true, member_count: 12 }] }),
        "POST /v1/admin/channel-space-rules": () => json(201, entry(3, { space_ref: "C3", space_label: "ops" })),
      },
      { orgRows: [own()] },
    );
    const { row } = await openFold();
    expect(within(row).getByText("Physics")).toBeInTheDocument();
    // Nothing of the connection's lists is read until its own fold is opened.
    expect(calls.some((c) => c.key === "GET /v1/admin/channel-space-rules")).toBe(false);
    openLists(row);
    const list = await within(row).findByRole("list", { name: "Channel list for Mattermost · team.example.org" });
    expect(within(list).getAllByRole("listitem").map((l) => l.textContent)).toEqual([
      "~town-squareMattermostBlockedRemove",
      "A private channelMattermostAllowedRemove",
    ]);
    expect(row).not.toHaveTextContent("C2");
    expect(calls.find((c) => c.key === "GET /v1/admin/channel-space-rules")?.url).toContain("integration_id=i5");
    expect(within(row).queryByLabelText("Answer only in channels with at most … members")).toBeNull();

    fireEvent.click(within(row).getByRole("button", { name: "Add channel on Mattermost · team.example.org" }));
    const dialog = await screen.findByRole("dialog", { name: "Add a channel on Mattermost" });
    fireEvent.click(await within(dialog).findByRole("radio", { name: /~ops/ }));
    // The picker holds what the API returned and nothing else (the two other choices are what agents do there).
    expect(within(dialog).getAllByRole("radio").map((r) => r.closest("label")?.textContent?.match(/^~\S*?(?=\d)|^Block|^Allow/)?.[0])).toEqual(["~ops", "Block", "Allow"]);
    expect(dialog).not.toHaveTextContent("Private ·");
    expect(calls.find((c) => c.key === "GET /v1/integrations/i5/spaces")?.url).toBe("?for=rules&limit=50");
    fireEvent.click(within(dialog).getByRole("button", { name: "Add channel" }));
    await waitFor(() =>
      expect(calls.find((c) => c.key === "POST /v1/admin/channel-space-rules")?.body).toEqual({ integration_id: "i5", space_ref: "C3", effect: "deny" }),
    );
    // Only the instance's rule routes and the picker: never the organization's own lists.
    expect(calls.some((c) => c.key.includes("/v1/orgs/"))).toBe(false);
    noForbiddenWords();
  });

  it("a connection that isn't working takes no new entry, and a failed read of its lists shows the error", async () => {
    admin({ "GET /v1/admin/channel-space-rules": () => err(503, "unavailable", "Lists unavailable.") }, { orgRows: [own({ status: "disabled" })] });
    const { row } = await openFold();
    openLists(row);
    expect(await within(row).findByRole("alert")).toBeInTheDocument();
    expect(within(row).queryByText("No channels listed.")).toBeNull();
    expect(within(row).queryByRole("button", { name: /Add channel/ })).toBeNull();
  });
});

const links = [
  {
    id: "l1", integration_id: "i1", connector_id: "mattermost", tenant_label: LABEL, platform_user_ref: "u-77", method: "sso_username", created_at: T,
    user: { id: "u2", display_name: "Marie Curie", email: "marie@x.test" }, orgs: [{ id: "o2", name: "Physics" }, { id: "o3", name: "Chemistry" }],
  },
];

async function openInstancePage(extra: Record<string, Handler> = {}, row: Record<string, unknown> = {}) {
  const calls = admin(
    { "GET /v1/channel-integrations/i1/user-links": () => json(200, { items: links, next_cursor: null }), ...extra },
    { instanceRows: [adminRow(row)] },
  );
  const section = await openPlatform();
  fireEvent.click(await within(section).findByRole("button", { name: LABEL }));
  await screen.findByRole("heading", { level: 1, name: LABEL });
  return calls;
}

describe("Administration: one connection's page", () => {
  it("lists every linked person with the method and their organizations", async () => {
    await openInstancePage();
    const people = await screen.findByTestId("instance-linked-people");
    const row = (await within(people).findByText("Marie Curie")).closest("tr")!;
    expect(row).toHaveTextContent("u-77");
    expect(row).toHaveTextContent("Signed-in username");
    expect(row).toHaveTextContent("Physics, Chemistry");
    expect(within(row).getByRole("button", { name: "Unlink Marie Curie" })).toBeInTheDocument();
    noForbiddenWords();
  });

  it("confirms a smaller selection with each organization's counts and sends it", async () => {
    const calls = await openInstancePage({ "PUT /v1/admin/channel-integrations/i1/served-orgs": () => json(200, shared({ serves: "selected", served_org_ids: ["o3"] })) });
    const who = await screen.findByTestId("instance-who-uses");
    expect(who).toHaveTextContent("Every organization");
    fireEvent.click(within(who).getByRole("button", { name: "Change who uses it" }));
    const dialog = await screen.findByRole("dialog");
    fireEvent.click(within(dialog).getByRole("radio", { name: /Selected organizations/ }));
    fireEvent.click(await within(dialog).findByRole("checkbox", { name: "Chemistry" }));
    fireEvent.click(within(dialog).getByRole("button", { name: "Save" }));
    expect(
      await screen.findByText(
        "Physics loses 4 agents' connections, 2 channels and 11 people's direct-message choice. Nothing is deleted; they come back if you add Physics again.",
      ),
    ).toBeInTheDocument();
    expect(calls.some((c) => c.key.startsWith("PUT "))).toBe(false);
    fireEvent.click(screen.getByRole("button", { name: "Change who uses it", hidden: false }));
    await waitFor(() =>
      expect(calls.find((c) => c.key === "PUT /v1/admin/channel-integrations/i1/served-orgs")?.body).toEqual({ serves: "selected", org_ids: ["o3"] }),
    );
  });

  it("saves a change that takes nothing away without asking", async () => {
    const calls = await openInstancePage(
      { "PUT /v1/admin/channel-integrations/i1/served-orgs": () => json(200, shared()) },
      { serves: "selected", served_org_ids: ["o2", "o3"] },
    );
    const who = await screen.findByTestId("instance-who-uses");
    expect(await within(who).findByText("Physics, Chemistry")).toBeInTheDocument();
    fireEvent.click(within(who).getByRole("button", { name: "Change who uses it" }));
    const dialog = await screen.findByRole("dialog");
    fireEvent.click(within(dialog).getByRole("radio", { name: /Every organization/ }));
    fireEvent.click(within(dialog).getByRole("button", { name: "Save" }));
    await waitFor(() => expect(calls.find((c) => c.key === "PUT /v1/admin/channel-integrations/i1/served-orgs")?.body).toEqual({ serves: "all" }));
  });

  it("says the auto-link consequence for every organization that uses it", async () => {
    await openInstancePage({}, { config: { server_url: `https://${LABEL}` } });
    expect(await screen.findByText(`Applies to every organization that uses ${LABEL}.`)).toBeInTheDocument();
    noForbiddenWords();
  });

  it("deletes after the name is typed, with the counts across organizations", async () => {
    const calls = await openInstancePage({ "DELETE /v1/channel-integrations/i1": () => json(204, null) });
    fireEvent.click(screen.getByRole("button", { name: "Delete" }));
    const dialog = await screen.findByRole("dialog", { name: `Delete ${LABEL}?` });
    expect(dialog).toHaveTextContent("5 agents' connections, 3 channels and 12 people's direct-message choice across 2 organizations");
    const confirm = within(dialog).getByRole("button", { name: "Delete for every organization" });
    expect(confirm).toBeDisabled();
    fireEvent.change(within(dialog).getByRole("textbox"), { target: { value: LABEL } });
    fireEvent.click(confirm);
    await waitFor(() => expect(calls.some((c) => c.key === "DELETE /v1/channel-integrations/i1")).toBe(true));
    expect(await screen.findByTestId("instance-integrations")).toBeInTheDocument();
  });
});

const offered = (over: Record<string, unknown> = {}) =>
  shared({ editable: false, in_use: true, served_org_ids: undefined, usage_here: { presences: 4, bindings: 2, dm_defaults: 11 }, ...over });

function orgPage(items: unknown[], extra: Record<string, Handler> = {}) {
  return recordingFetch({
    "GET /v1/me": () => json(200, me),
    "GET /v1/instance": () => json(200, instance()),
    "GET /v1/connectors": () => json(200, { items: [guided] }),
    "GET /v1/connector-availability": () => json(200, { items: [], instance_admins: [] }),
    "GET /v1/orgs/o1": () => json(200, org),
    "GET /v1/orgs/o1/channel-integrations": () => json(200, { items, next_cursor: null }),
    ...extra,
  });
}

describe("Organization: a platform connected by the instance admins", () => {
  it("shows the row without settings and switches it off after a confirmation with this organization's counts", async () => {
    const onIt = { agent_id: "a1", agent_name: "Daneel", agent_handle: "daneel", workspace_id: "w1", workspace_name: "Main", mode: "shared", handle: "aurora", status: "active", served: true, bindings_count: 2 };
    const calls = orgPage([offered()], {
      "PUT /v1/orgs/o1/channel-integrations/i1/use": () => json(200, { in_use: false }),
      "GET /v1/orgs/o1/channel-integrations/i1/agents": () => json(200, { items: [onIt] }),
    });
    wrap(<ChannelsView orgId="o1" />);
    const row = await screen.findByTestId("org-instance-row");
    expect(row).toHaveTextContent("Connected by your instance admins");
    expect(row).toHaveTextContent("Mattermost");
    // (FIX-314, C-1231) The organization's agents on it, in place of the bare count.
    const list = await within(row).findByRole("list", { name: `Agents on ${LABEL}` });
    expect(list).toHaveTextContent("Daneel");
    expect(list).toHaveTextContent("Main · Shared bot @aurora · On · in 2 channels");
    for (const name of ["Update credentials", "Remove", "Turn off", "Generate a new secret"]) {
      expect(within(row).queryByRole("button", { name })).not.toBeInTheDocument();
    }
    expect(within(row).queryByRole("switch", { name: "Recognise people by their sign-in username" })).not.toBeInTheDocument();
    expect(screen.getByText("Connected for every organization by your instance admins")).toBeInTheDocument();
    const use = within(row).getByRole("switch", { name: "Use in Acme" });
    expect(use).toBeChecked();
    fireEvent.click(use);
    const dialog = await screen.findByRole("dialog");
    expect(dialog).toHaveTextContent("Acme has 4 agents' connections, 2 channels and 11 people's direct-message choice on it.");
    expect(dialog).toHaveTextContent(`Your agents stop answering on ${LABEL} until you switch it back on. Nothing is deleted.`);
    expect(calls.some((c) => c.key.startsWith("PUT "))).toBe(false);
    fireEvent.click(within(dialog).getByRole("button", { name: "Switch off" }));
    await waitFor(() => expect(calls.find((c) => c.key === "PUT /v1/orgs/o1/channel-integrations/i1/use")?.body).toEqual({ in_use: false }));
    noForbiddenWords();
  });

  it("switches it back on without asking, and lists its own members' links read-only", async () => {
    const calls = orgPage([offered({ in_use: false, usage_here: { presences: 0, bindings: 0, dm_defaults: 0 } })], {
      "PUT /v1/orgs/o1/channel-integrations/i1/use": () => json(200, { in_use: true }),
      "GET /v1/channel-integrations/i1/user-links": () => json(200, { items: links.map((l) => ({ ...l, orgs: undefined })), next_cursor: null }),
    });
    wrap(<ChannelsView orgId="o1" />);
    const row = await screen.findByTestId("org-instance-row");
    expect(within(row).queryByRole("button", { name: /user links/i })).not.toBeInTheDocument();
    fireEvent.click(within(row).getByRole("button", { name: "Linked people" }));
    expect(await within(row).findByText("Marie Curie")).toBeInTheDocument();
    expect(within(row).getByRole("button", { name: "Hide linked people" })).toBeInTheDocument();
    expect(within(row).getByRole("list", { name: `Linked people on ${LABEL}` })).toBeInTheDocument();
    expect(within(row).queryByRole("button", { name: /Unlink/ })).not.toBeInTheDocument();
    const use = within(row).getByRole("switch", { name: "Use in Acme" });
    expect(use).not.toBeChecked();
    fireEvent.click(use);
    await waitFor(() => expect(calls.find((c) => c.key === "PUT /v1/orgs/o1/channel-integrations/i1/use")?.body).toEqual({ in_use: true }));
    expect(screen.queryByRole("dialog")).not.toBeInTheDocument();
  });

  it.each([
    [true, `${LABEL} is already connected for every organization by your instance admins.`],
    [false, `${LABEL} is already connected for some organizations; ask your instance admins.`],
  ])("words the 409 for a team the instance admins connected (offered %s)", async (isOffered, words) => {
    orgPage([], {
      "POST /v1/orgs/o1/channel-integrations:probe": probeAnswer,
      "POST /v1/orgs/o1/channel-integrations": () =>
        json(409, { error: { code: "tenant_already_bound", message: "x", details: { bound_scope: "instance", offered: isOffered } } }),
    });
    wrap(<ChannelsView orgId="o1" />);
    fireEvent.click(await screen.findByRole("button", { name: "Connect Mattermost" }));
    fireEvent.change(await screen.findByLabelText("Your Mattermost server"), { target: { value: `https://${LABEL}` } });
    fireEvent.change(screen.getByLabelText("Bot access token"), { target: { value: "tok" } });
    fireEvent.click(screen.getByRole("button", { name: "Check" }));
    fireEvent.change(await screen.findByLabelText("Team"), { target: { value: "alpha" } });
    fireEvent.click(screen.getByRole("button", { name: "Connect" }));
    expect(await screen.findByText(words)).toBeInTheDocument();
    // The organization is asked nothing about who uses it.
    expect(screen.queryByTestId("instance-who-uses")).not.toBeInTheDocument();
  });

  it("keeps the old sentence for a team another organization connected", async () => {
    orgPage([], {
      "POST /v1/orgs/o1/channel-integrations:probe": probeAnswer,
      "POST /v1/orgs/o1/channel-integrations": () =>
        json(409, { error: { code: "tenant_already_bound", message: "x", details: { bound_scope: "org" } } }),
    });
    wrap(<ChannelsView orgId="o1" />);
    fireEvent.click(await screen.findByRole("button", { name: "Connect Mattermost" }));
    fireEvent.change(await screen.findByLabelText("Your Mattermost server"), { target: { value: `https://${LABEL}` } });
    fireEvent.change(screen.getByLabelText("Bot access token"), { target: { value: "tok" } });
    fireEvent.click(screen.getByRole("button", { name: "Check" }));
    fireEvent.change(await screen.findByLabelText("Team"), { target: { value: "alpha" } });
    fireEvent.click(screen.getByRole("button", { name: "Connect" }));
    expect(await screen.findByText("This workspace of the chat platform is already connected to another organization.")).toBeInTheDocument();
  });

  it("shows a member only the rows served to this organization", async () => {
    recordingFetch({
      "GET /v1/connector-availability": () =>
        json(200, {
          instance_admins: [],
          items: [
            {
              type_id: "mattermost", name: "Mattermost", setup_state: "active", can_connect: true, host_running: true, next_step: "none",
              instance_integrations: [
                { integration_id: "i1", tenant_label: LABEL, in_use: true, org_ids: ["o1"] },
                { integration_id: "i2", tenant_label: "other.example.org", in_use: true, org_ids: ["o2"] },
              ],
            },
          ],
        }),
    });
    wrap(<MemberChatPlatformRows orgId="o1" />);
    const row = await screen.findByTestId("org-instance-row");
    expect(row).toHaveTextContent(LABEL);
    expect(row).toHaveTextContent("Mattermost");
    expect(row).toHaveTextContent("Connected by your instance admins");
    expect(screen.queryByText("other.example.org")).not.toBeInTheDocument();
    expect(screen.queryByRole("switch")).not.toBeInTheDocument();
    noForbiddenWords();
  });
});

const option = (agent_id: string, name: string, workspace_name: string, org_id: string, org_name: string) => ({
  agent_id, name, handle: name.toLowerCase(), workspace_id: `ws-${agent_id}`, workspace_name, attached: true, org_id, org_name,
});
const one = [option("a1", "Daneel", "Ops", "o1", "Acme"), option("a2", "Giskard", "Lab", "o1", "Acme")];
const two = [option("a1", "Daneel", "Ops", "o1", "Acme"), option("a2", "Giskard", "Lab", "o2", "Physics")];

function person(items: unknown[]) {
  return recordingFetch({
    "GET /v1/me": () => json(200, { ...me, memberships: [] }),
    "GET /v1/me/chat-platforms": () => json(200, { platforms: [] }),
    "GET /v1/me/channel-links": () =>
      json(200, { items: [{ id: "l1", integration_id: "i1", connector_id: "mattermost", tenant_label: LABEL, platform_user_ref: "u-77", method: "sign_in_link", created_at: T }] }),
    "GET /v1/me/dm-defaults": () => json(200, { items: [] }),
    "GET /v1/me/dm-default-options": () => json(200, { org_id: "o1", shared_bot: { handle: "aurora", display_name: "Aurora" }, items }),
    "GET /v1/me/user-tokens": () => json(200, { items: [] }),
    "GET /v1/channel-links/preview": () =>
      json(200, { integration_id: "i1", connector_id: "mattermost", tenant_label: LABEL, platform_user_ref: "u-77", expires_at: T }),
  });
}

describe("Choices that span organizations", () => {
  const labels = () => screen.getAllByRole("option").map((o) => o.textContent);

  it("names each agent's organization in the direct-message choice only when the choices span more than one", async () => {
    person(two);
    wrap(<AccountChannelsView />);
    await screen.findByText(LABEL);
    await waitFor(() => expect(labels()).toContain("Daneel (@daneel) · Ops · Acme"));
    expect(labels()).toContain("Giskard (@giskard) · Lab · Physics");
  });

  it("reads as before for one organization", async () => {
    person(one);
    wrap(<AccountChannelsView />);
    await waitFor(() => expect(labels()).toContain("Daneel (@daneel) · Ops"));
    expect(labels().join(" ")).not.toContain("Acme");
  });

  it.each([
    [two, "Giskard (@giskard) · Lab · Physics"],
    [one, "Giskard (@giskard) · Lab"],
  ])("does the same on the sign-in link page", async (items, expected) => {
    search = "token=aui_secret";
    person(items);
    wrap(<LinkConfirmView />);
    await waitFor(() => expect(labels()).toContain(expected));
    expect(screen.getByTestId("link-account")).toHaveTextContent(LABEL);
    noForbiddenWords();
  });
});

describe("A person none of whose organizations uses the platform (C-1222 as built: 403 not_org_member)", () => {
  const refused = () =>
    json(403, { error: { code: "not_org_member", message: "You are not a member of an organization that uses this platform." } });

  it("says so under the linked account instead of asking for a reload", async () => {
    recordingFetch({
      "GET /v1/me": () => json(200, { ...me, memberships: [] }),
      "GET /v1/me/chat-platforms": () => json(200, { platforms: [] }),
      "GET /v1/me/channel-links": () =>
        json(200, { items: [{ id: "l1", integration_id: "i1", connector_id: "mattermost", tenant_label: LABEL, platform_user_ref: "u-77", method: "sign_in_link", created_at: T }] }),
      "GET /v1/me/dm-defaults": () => json(200, { items: [] }),
      "GET /v1/me/dm-default-options": refused,
      "GET /v1/me/user-tokens": () => json(200, { items: [] }),
    });
    wrap(<AccountChannelsView />);
    expect(await screen.findByText(`None of your organizations uses ${LABEL} at the moment.`)).toBeInTheDocument();
    expect(screen.queryByText(/The agents could not be loaded/)).not.toBeInTheDocument();
    expect(screen.getByRole("button", { name: `Unlink ${LABEL}` })).toBeInTheDocument();
    noForbiddenWords();
  });

  it("shows the server's sentence on the sign-in link page", async () => {
    search = "token=aui_secret";
    recordingFetch({
      "GET /v1/me": () => json(200, { ...me, memberships: [] }),
      "GET /v1/channel-links/preview": refused,
    });
    wrap(<LinkConfirmView />);
    expect(await screen.findByText("You are not a member of an organization that uses this platform.")).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "Confirm link" })).not.toBeInTheDocument();
    noForbiddenWords();
  });
});

describe("The sign-in link page without an agent", () => {
  it("links to the person's own workspaces in general when the platform belongs to no one organization", async () => {
    search = "token=aui_secret";
    recordingFetch({
      "GET /v1/me": () =>
        json(200, { ...me, memberships: [{ org: { id: "o1", slug: "acme", name: "Acme" }, workspaces: [{ id: "w1", slug: "ops", name: "Operations" }], role: "admin" }] }),
      "GET /v1/me/dm-default-options": () => json(200, { org_id: null, shared_bot: { handle: "aurora", display_name: "Aurora" }, items: [] }),
      "GET /v1/channel-links/preview": () =>
        json(200, { integration_id: "i1", connector_id: "mattermost", tenant_label: LABEL, platform_user_ref: "u-77", expires_at: T }),
    });
    wrap(<LinkConfirmView />);
    const none = await screen.findByTestId("link-no-agent");
    expect(within(none).getByRole("link", { name: "Create one" })).toHaveAttribute("href", "/");
  });
});

describe("A presence that is not served", () => {
  const presence = { id: "p1", agent_id: "a1", integration_id: "i1", connector_id: "mattermost", tenant_label: LABEL, mode: "shared", handle: "@aurora", status: "active", status_reason: null, bindings: { count: 0 }, created_at: T };
  function agentPage(presences: unknown[]) {
    return recordingFetch({
      "GET /v1/connectors": () => json(200, { items: [guided, gitlab] }),
      "GET /v1/orgs/o1": () => json(200, org),
      "GET /v1/orgs/o1/channel-integrations": () => json(200, { items: [], next_cursor: null }),
      "GET /v1/agents/a1/presences": () => json(200, { items: presences }),
      "GET /v1/agents/a1/presence-options": () => json(200, { items: [{ integration_id: "i1", scope: "instance", connector_id: "mattermost", connector_name: "Mattermost", tenant_label: LABEL, modes: ["shared"], can_attach: ["shared"], presence_setup: {}, attached: true }] }),
      "GET /v1/agents/a1/space-bindings": () => json(200, { items: [] }),
      "GET /v1/agents/a1/reach": () => json(200, { items: [], next_cursor: null }),
      "GET /v1/connections/c1": () => err(404, "not_found"),
    });
  }

  it("shows Paused for the organization, no Re-attach and no next steps", async () => {
    agentPage([{ ...presence, served: false }]);
    wrap(<AgentChannelsTab agentId="a1" orgId="o1" canOwn />);
    const paused = await screen.findByTestId("presence-not-served");
    await waitFor(() => expect(paused).toHaveTextContent("Paused for Acme"));
    expect(paused).toHaveTextContent(`Acme doesn't use ${LABEL} at the moment.`);
    expect(screen.queryByRole("button", { name: "Re-attach" })).not.toBeInTheDocument();
    expect(screen.queryByTestId("next-steps")).not.toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Detach" })).toBeInTheDocument();
    noForbiddenWords();
  });

  it("does the same on an issue tracker's row, without Listening or the tag line", async () => {
    agentPage([{ ...trackerPresence({ served: false, status_reason: "credential_dead" }), tenant_label: LABEL }]);
    wrap(<AgentChannelsTab agentId="a1" orgId="o1" canOwn />);
    const row = await screen.findByTestId("tracker-presence-row");
    await waitFor(() => expect(within(row).getByTestId("presence-not-served")).toHaveTextContent("Paused for Acme"));
    expect(row).not.toHaveTextContent("Listening");
    expect(row).not.toHaveTextContent("Tag @nightmanager");
    expect(within(row).queryByRole("button", { name: "Replace token" })).not.toBeInTheDocument();
    expect(within(row).getByRole("button", { name: "Disconnect" })).toBeInTheDocument();
  });

  it("shows nothing for a presence that is served", async () => {
    agentPage([{ ...presence, served: true }]);
    wrap(<AgentChannelsTab agentId="a1" orgId="o1" canOwn />);
    expect(await screen.findByRole("button", { name: "Re-attach" })).toBeInTheDocument();
    expect(screen.queryByTestId("presence-not-served")).not.toBeInTheDocument();
  });
});
