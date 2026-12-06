import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { render, screen } from "@testing-library/react";
import { beforeEach, describe, expect, it, vi } from "vitest";

import { AgentSummary } from "@/components/agents/agent-summary";
import { json } from "./support/api";

// (P6-GL2-4C) "…without asking, as a Maintainer, except Merge.": the names come from the grant's `compiled.ask_tools` and the
// app's tools. The API's field is `ask_tools`; a grant or an app answer without them says no exception.

let routes: Record<string, () => Response>;

beforeEach(() => {
  routes = {};
  vi.stubGlobal(
    "fetch",
    vi.fn(async (input: Request | string | URL) => {
      const req = input instanceof Request ? input : new Request(new URL(String(input), "http://localhost"));
      const h = routes[`${req.method} ${new URL(req.url, "http://localhost").pathname}`];
      return h ? h() : json(404, { error: { code: "not_found", message: "nf" } });
    }),
  );
});

const ROLES = [
  { id: "reader", name: "Reader", description: "", tools: [] },
  { id: "maintainer", name: "Maintainer", description: "", tools: [] },
];
const account = {
  ref: { type: "connection", id: "c1" }, kind: "app", name: "gitlab-prod", scope: "workspace", levels: ["read", "ask", "act"], roles: ROLES, given: true,
  app: { app_id: "gitlab", name: "GitLab", custom_only: false }, health: { state: "working" }, can: { give_access: true, change_access: true, manage: true },
  agents: [{ agent: { id: "a1", name: "Daneel", handle: "daneel" }, workspace: { id: "w1", name: "Main" }, level: "role", role_id: "maintainer", ask_changes: false, always_allowed: [] }],
};
const tools = [
  { id: "merge", name: "Merge", group: "write" },
  { id: "get_mr", name: "Read merge requests", group: "read" },
];
const grant = (compiled?: Record<string, unknown>) => ({ connection_id: "c1", mode: "role", role_id: "maintainer", ask_changes: false, allow_tools: [], ask_tools: [], ask_timeout_secs: null, ...(compiled ? { compiled } : {}) });
function show() {
  routes["GET /v1/workspaces/w1/accounts"] = () => json(200, { items: [account], next_cursor: null });
  render(
    <QueryClientProvider client={new QueryClient({ defaultOptions: { queries: { retry: false } } })}>
      <AgentSummary wsId="w1" orgId="o1" agent={{ id: "a1", name: "Daneel" }} />
    </QueryClientProvider>,
  );
}

describe("the Act summary names the tools that still ask", () => {
  it("says except Merge from compiled.ask_tools and the app's write tools", async () => {
    routes["GET /v1/agents/a1/grants"] = () => json(200, { secrets: [], converted_by_app: [], connections: [grant({ allow_tools: ["get_mr"], ask_tools: ["merge", "get_mr"] })] });
    routes["GET /v1/apps/gitlab"] = () => json(200, { app_id: "gitlab", name: "GitLab", tools });
    show();
    expect(await screen.findByText(/without asking, as a Maintainer, except Merge\./)).toBeTruthy();
  });

  it("says no exception when the grant has no compiled asks", async () => {
    routes["GET /v1/agents/a1/grants"] = () => json(200, { secrets: [], converted_by_app: [], connections: [grant()] });
    routes["GET /v1/apps/gitlab"] = () => json(200, { app_id: "gitlab", name: "GitLab", tools });
    show();
    const line = await screen.findByText(/without asking/);
    expect(line.textContent).not.toMatch(/except/);
  });
});
