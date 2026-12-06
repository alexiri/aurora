import { screen } from "@testing-library/react";
import { beforeEach, describe, expect, it, vi } from "vitest";

import { AccessTab } from "@/components/agents/access-tab";
import { json } from "./support/api";
import { wrap } from "./support/render";

// (P6-GL2-4B, C-1267) "Access for <app> changed with an update" on the agent's Access tab.

vi.mock("next/navigation", () => ({
  useParams: () => ({ org: "acme", ws: "ops" }),
  useRouter: () => ({ replace: vi.fn(), push: vi.fn() }),
  usePathname: () => "/o/acme/w/ops/agents/daneel",
  useSearchParams: () => new URLSearchParams(),
}));

const account = {
  ref: { type: "connection", id: "c1" }, kind: "app", name: "GitLab prod", scope: "workspace", levels: ["read", "ask", "act"],
  roles: [{ id: "reviewer", name: "Reviewer", description: "", tools: [] }], app: { app_id: "gitlab", name: "GitLab", custom_only: false },
  health: { state: "working" }, agents: [], can: { give_access: true, change_access: true, manage: true }, backs_presences: [], given: true,
};

function serve(grants: Record<string, unknown>) {
  vi.stubGlobal(
    "fetch",
    vi.fn(async (input: Request) => {
      const key = `${input.method} ${new URL(input.url).pathname}`;
      if (key === "GET /v1/agents/a1/grants") return json(200, grants);
      if (key === "GET /v1/workspaces/w1/accounts") return json(200, { items: [account], next_cursor: null });
      return json(404, { error: { code: "not_found", message: "nf" } });
    }),
  );
}
const show = () => wrap(<AccessTab agentId="a1" agentName="Daneel" wsId="w1" orgId="o1" canOwn />);
const at = "2026-12-01T00:00:00Z";

beforeEach(() => vi.unstubAllGlobals());

describe("the converted-by-update notice", () => {
  it("says a role is as before", async () => {
    serve({ secrets: [], connections: [{ connection_id: "c1", mode: "role", role_id: "reviewer", allow_tools: [], ask_tools: [] }], converted_by_app: [{ app_id: "gitlab", connection_id: "c1", converted_at: at }] });
    show();
    const n = await screen.findByTestId("converted-by-update");
    expect(n).toHaveTextContent("Access for GitLab changed with an update");
    expect(n).toHaveTextContent("Reviewer, as before.");
  });

  it("says a custom grant was converted without allowing anything new, and never shows an id", async () => {
    serve({ secrets: [], connections: [{ connection_id: "c1", mode: "custom", allow_tools: ["x"], ask_tools: [] }], converted_by_app: [{ app_id: "gitlab", connection_id: "c1", converted_at: at }] });
    show();
    const n = await screen.findByTestId("converted-by-update");
    expect(n).toHaveTextContent("Custom, converted: nothing is allowed that was not.");
    expect(n.textContent).not.toContain("c1");
  });

  it("shows nothing when the answer has no converted_by_app (an older API)", async () => {
    serve({ secrets: [], connections: [] });
    show();
    await screen.findByRole("heading", { name: "What Daneel can do" });
    expect(screen.queryByTestId("converted-by-update")).toBeNull();
  });
});
