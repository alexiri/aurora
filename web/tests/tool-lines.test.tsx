import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { cleanup, fireEvent, render, screen, within } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { AccessControl } from "@/components/accounts/access-control";
import { startingDecisions } from "@/components/accounts/actions-table";
import { GrantForm } from "@/components/grants/grant-form";
import type { Account, AgentAccess } from "@/lib/api/accounts";
import { initialGrantValue, setGroup, type Tool } from "@/lib/grant-editor";
import { json } from "./support/api";
import { seedMoreControls } from "./support/render";

// (P6-GL2-4B, 14 §17, D-574) One line per tool: 14 choices for a 14-tool app, no control inside an opened line, Off for a
// default-off tool, no Allowed for an always-asks tool, the role-to-Custom notice.

vi.mock("next/navigation", () => ({
  useParams: () => ({ org: "acme", ws: "ops" }),
  useRouter: () => ({ replace: vi.fn(), push: vi.fn() }),
  usePathname: () => "/o/acme/w/ops/apps",
  useSearchParams: () => new URLSearchParams(),
}));
afterEach(cleanup);

const route = (id: string, summary: string, methods = ["GET"], path = `/api/${id}`) => ({ id, summary, methods, path });
const tool = (id: string, name: string, group: "read" | "write", over: Record<string, unknown> = {}): Tool =>
  ({
    id, name, group, host: "gitlab.example.org", path: `/${id}`, methods: ["GET"], connect_methods: [], scopes: [], wildcard: false,
    default: "on", fallback: false, description: `${name}, in a sentence.`, routes: [route(`${id}-a`, `${name} (a)`), route(`${id}-b`, `${name} (b)`, ["POST"])], ...over,
  }) as Tool;

const TOOLS: Tool[] = [
  ...Array.from({ length: 7 }, (_, i) => tool(`r${i}`, `Read ${i}`, "read")),
  tool("other_reads", "Other reads", "read", { default: "off", fallback: true }),
  ...Array.from({ length: 3 }, (_, i) => tool(`w${i}`, `Change ${i}`, "write")),
  tool("merge", "Merge", "write", { approval: "ask" }),
  tool("other_changes", "Other changes", "write", { approval: "always", fallback: true }),
  // A tool whose description lifts the limit of other lines shows it on the line, unfolded.
  tool("graphql", "Read anything the account can read", "read", { description: "Also reads what the other read lines do not cover." }),
];

const ACCOUNT = {
  ref: { type: "connection", id: "c1" }, kind: "app", name: "GitLab prod", scope: "workspace", levels: ["read", "ask", "act"],
  roles: [{ id: "reviewer", name: "Reviewer", description: "d", tools: [] }, { id: "contributor", name: "Contributor", description: "d", tools: [] }],
  app: { app_id: "gitlab", name: "GitLab", custom_only: false }, health: { state: "working" }, agents: [], can: { give_access: true, change_access: true, manage: true }, backs_presences: [],
} as unknown as Account;
const ENTRY = (over: Partial<AgentAccess> = {}) =>
  ({ agent: { id: "a1", name: "Daneel", handle: "daneel" }, workspace: { id: "w1", name: "Ops" }, level: "custom", custom: { differs: 1, base: "read" }, ...over }) as AgentAccess;

function install(grantRole = false) {
  const access = {
    accounts: [
      {
        ref: { type: "connection", id: "c1" }, name: "GitLab prod",
        tools: TOOLS.map((t) => ({
          tool_id: t.id, name: t.name, description: t.description, access: t.group, decision: "allow", own: "allow", approval: t.approval, default: t.default,
          // One route has its own result: a note on its line, never a control.
          routes: (t.routes ?? []).map((r, i) => ({ route_id: r.id, summary: r.summary, methods: r.methods, path: r.path, ...(t.id === "r0" && i === 1 ? { decision: "block", reason: { layer: "package", label: "the account's token lacks the permission" } } : {}) })),
        })),
      },
    ],
  };
  vi.stubGlobal(
    "fetch",
    vi.fn(async (input: Request | string | URL) => {
      const req = input instanceof Request ? input : new Request(new URL(String(input), "http://localhost"));
      const key = `${req.method} ${new URL(req.url, "http://localhost").pathname}`;
      if (key === "GET /v1/apps/gitlab") return json(200, { app_id: "gitlab", name: "GitLab", tools: TOOLS });
      if (key === "GET /v1/agents/a1/apps/gitlab/access") return json(200, access);
      if (key === "GET /v1/agents/a1/grants")
        return json(200, {
          secrets: [],
          converted_by_app: [],
          connections: [
            grantRole
              ? { connection_id: "c1", mode: "role", role_id: "reviewer", allow_tools: [], ask_tools: [], compiled: { allow_tools: ["r0", "r1"], ask_tools: ["merge"] } }
              : { connection_id: "c1", mode: "custom", allow_tools: ["r0"], ask_tools: [] },
          ],
        });
      return json(404, { error: { code: "not_found", message: "nf" } });
    }),
  );
}
const open = async (entry: AgentAccess) => {
  const qc = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  seedMoreControls(qc, true);
  render(
    <QueryClientProvider client={qc}>
      <AccessControl account={ACCOUNT} entry={entry} workspaceId="w1" canChange />
    </QueryClientProvider>,
  );
  fireEvent.change((await screen.findAllByRole("combobox"))[0]!, { target: { value: "__exactly" } });
  const region = await screen.findByRole("region", { name: /What Daneel can do in GitLab/ });
  // The table is there once its lines are (the lines load after the region opens).
  await within(region).findAllByLabelText(/: what happens$/);
  return region;
};
const choice = (dlg: HTMLElement, name: string) => within(dlg).getByLabelText(`${name}: what happens`) as HTMLSelectElement;
const options = (s: HTMLSelectElement) => Array.from(s.options).map((o) => o.textContent);

beforeEach(() => install());

describe("the table: one line per tool", () => {
  it("renders 14 choices for a 14-tool app and no control inside an opened line", async () => {
    const dlg = await open(ENTRY());
    expect(await within(dlg).findAllByLabelText(/: what happens$/)).toHaveLength(14);
    const fold = within(dlg).getAllByText("What it covers")[0]!.closest("details") as HTMLDetailsElement;
    fold.open = true;
    // Plain words, then the methods and path under Technical details; nothing to press or choose per route.
    expect(within(fold).getByText("Read 0 (a)")).toBeInTheDocument();
    expect(within(fold).getByText("Not allowed here: the account's token lacks the permission")).toBeInTheDocument();
    for (const role of ["combobox", "radio", "checkbox", "switch", "textbox"]) expect(within(fold).queryAllByRole(role)).toHaveLength(0);
    expect(within(fold).queryAllByRole("button").filter((b) => b.tagName === "BUTTON")).toHaveLength(0);
    // The tool's id never shows outside Technical details.
    expect(within(dlg).queryByText("other_changes")).toBeNull();
  });

  it("an off tool says Off and offers Off, Allowed and Asks you; choosing Allowed turns it on", async () => {
    const dlg = await open(ENTRY());
    const s = choice(dlg, "Other reads");
    expect(options(s)).toEqual(["Off", "Allowed", "Asks you"]);
    expect(s.value).toBe("block");
    expect(within(dlg).getByText("Off until someone turns it on.")).toBeInTheDocument();
    fireEvent.change(s, { target: { value: "allow" } });
    expect(s.value).toBe("allow");
  });

  it("an always-asks tool offers no Allowed, and says the app always asks", async () => {
    const dlg = await open(ENTRY());
    const s = choice(dlg, "Other changes");
    expect(options(s)).toEqual(["Asks you", "Blocked"]);
    expect(within(dlg).getByText("The app always asks before this action.")).toBeInTheDocument();
    expect(within(dlg).getByText("Always asks")).toBeInTheDocument();
    // Merge asks first by default and keeps the three choices.
    expect(options(choice(dlg, "Merge"))).toEqual(["Allowed", "Asks you", "Blocked"]);
    expect(within(dlg).getByText(/Asks first \(app default\)/)).toBeInTheDocument();
  });

  it("a tool that lifts the limit of other lines shows that sentence on its line", async () => {
    const dlg = await open(ENTRY());
    expect(within(dlg).getByText("Also reads what the other read lines do not cover.")).toBeVisible();
  });

  it("a role starts as its compiled tools and says choosing a line turns it into Custom", async () => {
    install(true);
    const dlg = await open(ENTRY({ level: "role", role_id: "reviewer", ask_changes: true }));
    expect(await within(dlg).findByText(/This turns Reviewer into Custom: the actions below are the role's today/)).toBeInTheDocument();
    expect(choice(dlg, "Read 0").value).toBe("allow");
    expect(choice(dlg, "Merge").value).toBe("ask");
    expect(choice(dlg, "Change 0").value).toBe("block");
  });

  it("an answer without default, approval or routes (an older API) is today's table", async () => {
    const old = TOOLS.map((t) => ({ id: t.id, name: t.name, group: t.group, host: t.host, path: t.path, methods: t.methods, connect_methods: [], scopes: [], wildcard: false, description: t.description }) as unknown as Tool);
    vi.stubGlobal(
      "fetch",
      vi.fn(async (input: Request | string | URL) => {
        const req = input instanceof Request ? input : new Request(new URL(String(input), "http://localhost"));
        const key = `${req.method} ${new URL(req.url, "http://localhost").pathname}`;
        if (key === "GET /v1/apps/gitlab") return json(200, { app_id: "gitlab", name: "GitLab", tools: old });
        if (key === "GET /v1/agents/a1/apps/gitlab/access") return json(200, { accounts: [{ ref: { type: "connection", id: "c1" }, name: "x", tools: [] }] });
        if (key === "GET /v1/agents/a1/grants") return json(200, { secrets: [], converted_by_app: [], connections: [] });
        return json(404, { error: { code: "not_found", message: "nf" } });
      }),
    );
    const dlg = await open(ENTRY());
    expect(await within(dlg).findAllByLabelText(/: what happens$/)).toHaveLength(14);
    expect(options(choice(dlg, "Other reads"))).toEqual(["Allowed", "Asks you", "Blocked"]);
    expect(within(dlg).queryByText("What it covers")).toBeNull();
  });

  it("starting decisions keep an off tool off and never Allow an always-asks tool", () => {
    const d = startingDecisions(TOOLS, { level: "act" }, undefined, false);
    expect(d.other_reads).toBe("block");
    expect(d.other_changes).toBe("ask");
    expect(d.merge).toBe("ask");
    expect(d.r0).toBe("allow");
    // A group setter never turns an off tool on and turns Allow into Ask for an always-asks tool.
    const g = setGroup({}, TOOLS, "write", "allow");
    expect(g.other_changes).toBe("ask");
    expect(setGroup({}, TOOLS, "read", "allow").other_reads).toBeUndefined();
  });
});

describe("the grant form with fallback tools", () => {
  const form = (tools: Tool[], blockUntooled: boolean) =>
    render(
      <QueryClientProvider client={new QueryClient({ defaultOptions: { queries: { retry: false } } })}>
        <GrantForm appName="GitLab" tools={tools} customOnly={false} blockUntooled={blockUntooled} value={{ ...initialGrantValue(tools, null, false), mode: "custom" }} onChange={() => undefined} />
      </QueryClientProvider>,
    );
  it("drops the 'not in the tool list' note for an app with fallbacks and keeps it otherwise", () => {
    form(TOOLS, true);
    expect(screen.queryByText("Requests that are not in the tool list are always blocked.")).toBeNull();
    cleanup();
    form(TOOLS.map((t) => ({ ...t, fallback: false })), true);
    expect(screen.getByText("Requests that are not in the tool list are always blocked.")).toBeInTheDocument();
  });
  it("gives an always-asks row Asks you and Block only, and an off row Off", () => {
    form(TOOLS, false);
    const group = within(screen.getByRole("radiogroup", { name: "Access for Other changes" }));
    expect(group.queryByLabelText("Allow")).toBeNull();
    expect(group.getByLabelText("Ask")).toBeInTheDocument();
    expect(within(screen.getByRole("radiogroup", { name: "Access for Other reads" })).getByLabelText("Off")).toBeInTheDocument();
  });
});
