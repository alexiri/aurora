// P6-FRIC-3 (`14 §Tool problems` › Settings and the failed-operations fold, C-1198, C-1204), the rails, and the two new
// shared primitives.
import { render, screen, waitFor, within } from "@testing-library/react";

import { beforeEach, describe, expect, it, vi } from "vitest";

vi.mock("next/navigation", async () => {
  const s = await import("./support/tool-problems");
  return {
    usePathname: () => "/admin/tool-problems",
    useRouter: () => ({ push: vi.fn(), replace: vi.fn() }),
    useSearchParams: s.useAddressSearchParams,
    useParams: () => ({}),
  };
});

import { ProblemList } from "@/components/tool-problems/problem-list";
import { BulkBar } from "@/components/ui/bulk-bar";
import { Sparkline } from "@/components/ui/sparkline";
import { visibleTopics } from "@/lib/api/roles";
import { ADMIN_RAIL_GROUPS, ORG_RAIL_GROUPS, adminRoutes, orgRoutes, sectionTopic, topicHref } from "@/lib/routes";

import { err, json } from "./support/api";
import { wrap } from "./support/render";
import { setupUser } from "./support/user";
import { withFields } from "./support/settings-fields";
import { INSTANCE, ORG, id, listOf, row, stubApi } from "./support/tool-problems";

beforeEach(() => window.history.replaceState(null, "", "/admin/tool-problems"));

const base = { locked: false, list: null, id_field: null, entries: null, secret: null };
const settingsSection = (over: Record<string, unknown> = {}) =>
  withFields({
    section: "tool_problems",
    title: "Tool problems",
    description: "Whether agents may report tools they had trouble with, and how long reports are kept.",
    generation: 2,
    updated_at: null,
    updated_by_label: null,
    extra: null,
    settings: [
      { ...base, key: "tool_problems.enabled", value: true, default: true, source: "default", helm_key: "config.toolProblems.enabled", schema: { kind: "bool", min: null, max: null, max_len: null, options: null, item_kind: null }, ...over },
      { ...base, key: "tool_problems.report_retention_days", value: 90, default: 90, source: "helm", locked: true, helm_key: "config.toolProblems.reportRetentionDays", schema: { kind: "int", min: 7, max: 365, max_len: null, options: null, item_kind: null } },
    ],
  });

const org = (share: boolean, role = "owner") => ({ id: "org-1", slug: "acme", name: "Acme", my_role: role, settings: { previews_enabled: true, share_tool_problems: share } });

describe("the rails and routes (P6-FRIC-3)", () => {
  it("puts Tool problems after Health & runners on Administration", () => {
    const group = ADMIN_RAIL_GROUPS.find((g) => g.label === "This installation")!;
    expect(group.topics.slice(0, 2)).toEqual(["platform", "tool-problems"]);
    expect(visibleTopics("admin", { instanceAdmin: true })).toContain("tool-problems");
    expect(visibleTopics("admin", { instanceAdmin: false })).toEqual([]);
    expect(topicHref("admin", "tool-problems")).toBe("/admin/tool-problems");
    expect(adminRoutes.toolProblem(id(1))).toBe(`/admin/tool-problems/${id(1)}`);
  });

  it("puts it after Data in an organization's Oversight, for owners and admins only", () => {
    const group = ORG_RAIL_GROUPS.find((g) => g.label === "Oversight")!;
    expect(group.topics).toEqual(["agents", "data", "tool-problems"]);
    for (const role of ["owner", "admin"] as const) expect(visibleTopics("org", { org: role, instanceAdmin: false })).toContain("tool-problems");
    expect(visibleTopics("org", { org: "member", instanceAdmin: false })).not.toContain("tool-problems");
    expect(topicHref("org", "tool-problems", "acme")).toBe("/o/acme/tool-problems");
    expect(orgRoutes("acme").toolProblem(id(1))).toBe(`/o/acme/tool-problems/${id(1)}`);
  });

  it("keeps the tool_problems settings on that page", () => {
    expect(adminRoutes.sectionPage("tool_problems")).toBe("/admin/tool-problems");
    expect(sectionTopic("tool_problems").label).toBe("Tool problems");
  });
});

describe("Administration's settings fold (P6-FRIC-3)", () => {
  it("is closed, and holds the section's settings with the Helm lock", async () => {
    const calls = stubApi({
      "GET /v1/admin/tool-problems": () => listOf([row(1)]),
      "GET /v1/admin/settings/tool_problems": () => json(200, settingsSection()),
      "POST /v1/admin/settings/tool_problems/preview": () => json(200, { generation: 2, diff: [], loosening: [], affected_orgs: [], affected_orgs_total: 0, warnings: [] }),
      "PUT /v1/admin/settings/tool_problems": () => json(200, settingsSection({ value: false, source: "dashboard" })),
    });
    const user = setupUser();
    wrap(<ProblemList scope={INSTANCE} />, { moreControls: false });
    const summary = await screen.findByText("Settings", { selector: "summary" });
    const fold = summary.parentElement as HTMLDetailsElement;
    expect(fold.open).toBe(false);
    await user.click(summary);
    await within(fold).findByText("Set by the installation");
    expect(within(fold).getByTestId("tool_problems.report_retention_days-locked-value")).toHaveTextContent("90");
    await user.click(within(fold).getByRole("switch"));
    await user.click(await screen.findByRole("button", { name: "Save" }));
    await waitFor(() => expect(calls.some((c) => c.method === "PUT")).toBe(true));
    expect(calls.find((c) => c.method === "PUT")!.body).toMatchObject({ generation: 2, values: { "tool_problems.enabled": false } });
  });

  it("opens when the address names one of its settings", async () => {
    window.history.replaceState(null, "", "/admin/tool-problems#tool_problems.enabled");
    stubApi({ "GET /v1/admin/tool-problems": () => listOf([]), "GET /v1/admin/settings/tool_problems": () => json(200, settingsSection()) });
    wrap(<ProblemList scope={INSTANCE} />, { moreControls: false });
    const summary = await screen.findByText("Settings", { selector: "summary" });
    expect((summary.parentElement as HTMLDetailsElement).open).toBe(true);
  });
});

describe("the organization's sharing switch (P6-FRIC-3)", () => {
  const LABEL = "Share report text with this Aurora's administrators";
  // The consent control says what happens: sharing is decided when a report is read (C-1196, C-1198).
  const HELP = "When it's off, they still see how many agents reported each problem, never what they wrote. Turning it on also shares the reports written while it was off.";

  it("has its label and help, and saves the one setting", async () => {
    let share = true;
    const calls = stubApi({
      "GET /v1/orgs/org-1/tool-problems": () => listOf([]),
      "GET /v1/orgs/org-1": () => json(200, org(share)),
      "PATCH /v1/orgs/org-1": () => {
        share = false;
        return json(200, org(false));
      },
    });
    const user = setupUser();
    wrap(<ProblemList scope={ORG} />, { moreControls: false });
    const sw = await screen.findByRole("switch", { name: LABEL });
    expect(sw).toBeChecked();
    expect(screen.getByText(HELP)).toBeInTheDocument();
    await user.click(sw);
    await waitFor(() => expect(screen.getByRole("switch", { name: LABEL })).not.toBeChecked());
    expect(calls.find((c) => c.method === "PATCH")!.body).toEqual({ settings: { share_tool_problems: false } });
  });

  it("says when saving failed, and stays as it was", async () => {
    stubApi({
      "GET /v1/orgs/org-1/tool-problems": () => listOf([]),
      "GET /v1/orgs/org-1": () => json(200, org(false)),
      "PATCH /v1/orgs/org-1": () => err(403, "forbidden"),
    });
    const user = setupUser();
    wrap(<ProblemList scope={ORG} />, { moreControls: false });
    await user.click(await screen.findByRole("switch", { name: LABEL }));
    expect(await screen.findByRole("alert")).toHaveTextContent("You do not have permission to do that.");
    expect(screen.getByRole("switch", { name: LABEL })).not.toBeChecked();
  });

  it("is not shown to someone who isn't an owner or admin", async () => {
    stubApi({ "GET /v1/orgs/org-1/tool-problems": () => listOf([]), "GET /v1/orgs/org-1": () => json(200, org(true, "member")) });
    wrap(<ProblemList scope={ORG} />, { moreControls: false });
    await screen.findByText(/No unresolved problems/);
    expect(screen.queryByRole("switch", { name: LABEL })).toBeNull();
  });
});

describe("Most failed operations (P6-FRIC-3, C-1204)", () => {
  const items = [
    { target_kind: "app_operation", target: "jira-dc/search_issues", version: "1.6.0", signal: "http_400", failed: 40, recovered: 31, unrecovered: 9, agents: 6, organizations: 2, issue: { id: id(1), ref: "TP-1", title: "t" } },
    { target_kind: "platform_tool", target: "aurora/files", version: null, signal: "timeout", failed: 3, recovered: 0, unrecovered: 3, agents: 1, organizations: 1, issue: null },
  ];

  it("is a closed fold above the list that reads only when opened, with a link or No reports", async () => {
    const calls = stubApi({
      "GET /v1/admin/tool-problems": () => listOf([row(1)]),
      "GET /v1/admin/tool-problems/failed-operations": () => json(200, { items }),
    });
    const user = setupUser();
    wrap(<ProblemList scope={INSTANCE} />, { moreControls: false });
    const summary = await screen.findByText("Most failed operations (7 days)");
    const fold = summary.closest("details") as HTMLDetailsElement;
    expect(fold.open).toBe(false);
    expect(calls.some((c) => c.path.endsWith("failed-operations"))).toBe(false);
    await user.click(summary);
    const table = await within(fold).findByRole("table");
    expect(calls.find((c) => c.path.endsWith("failed-operations"))!.query.get("days")).toBe("7");
    // `agents` and `organizations` are the largest count of any one day, not a count over the week: the headers say so.
    for (const h of ["Failed", "Recovered", "Not recovered", "Peak per day", "Problem"]) {
      expect(within(table).getByRole("columnheader", { name: h })).toBeInTheDocument();
    }
    for (const h of ["Agents", "Organizations"]) expect(within(table).queryByRole("columnheader", { name: h })).toBeNull();
    const first = within(table).getAllByRole("row")[1]!;
    expect(first).toHaveTextContent("Version 1.6.0");
    expect(first).toHaveTextContent("6 agents");
    expect(first).toHaveTextContent("2 organizations");
    expect(within(table).getByRole("link", { name: "TP-1" })).toHaveAttribute("href", `/admin/tool-problems/${id(1)}`);
    expect(within(table).getByText("No reports")).toBeInTheDocument();
  });

  it("shows its own error and an empty state", async () => {
    let items_: unknown[] | null = null;
    stubApi({
      "GET /v1/admin/tool-problems": () => listOf([]),
      "GET /v1/admin/tool-problems/failed-operations": () => (items_ === null ? err(500, "internal", "Boom") : json(200, { items: items_ })),
    });
    const user = setupUser();
    wrap(<ProblemList scope={INSTANCE} />, { moreControls: false });
    await user.click(await screen.findByText("Most failed operations (7 days)"));
    // The read is tried again by itself first; the button appears once it has given up.
    const retry = await screen.findByRole("button", { name: "Try again" });
    items_ = [];
    await user.click(retry);
    expect(await screen.findByText("No failed calls in the last 7 days.")).toBeInTheDocument();
  });
});

describe("Sparkline and BulkBar (shared primitives)", () => {
  it("gives a Sparkline a text alternative listing the values, drawn with tokens only", () => {
    const { container } = render(<Sparkline label="Reports per day, last 30 days" values={[0, 2, 5]} />);
    const img = screen.getByRole("img", { name: "Reports per day, last 30 days: 0, 2, 5" });
    expect(img.querySelectorAll("rect").length).toBe(3);
    expect(container.innerHTML).not.toMatch(/#[0-9a-f]{3,6}|style=/i);
  });

  it("copes with no reports at all", () => {
    render(<Sparkline label="Days" values={[0, 0]} />);
    expect(screen.getByRole("img", { name: "Days: 0, 0" })).toBeInTheDocument();
  });

  it("shows a plain BulkBar to everyone, with select all on this page, and stays sticky", () => {
    wrap(
      <BulkBar count={2} onClear={() => {}} alwaysOn sticky onSelectAll={() => {}}>
        <button type="button">Go</button>
      </BulkBar>,
      { moreControls: false },
    );
    const bar = screen.getByRole("region", { name: "Bulk actions" });
    expect(within(bar).getByText("2 selected")).toBeInTheDocument();
    expect(within(bar).getByRole("button", { name: "Select all on this page" })).toBeInTheDocument();
    expect(bar.className).toContain("sticky");
  });
});
