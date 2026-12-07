// P6-FRIC-3 (`14 §Tool problems` › The issue page, C-1196, C-1201, C-1202, C-1204): header and actions, numbers, graph,
// breakdowns, Affected, signals, reports, evidence, history, Split, and what an organization's page leaves out.
import { screen, waitFor, within } from "@testing-library/react";

import { afterEach, describe, expect, it, vi } from "vitest";

const nav = vi.hoisted(() => ({ push: vi.fn() }));

vi.mock("next/navigation", async () => {
  const s = await import("./support/tool-problems");
  return {
    usePathname: () => "/admin/tool-problems/x",
    useRouter: () => ({ push: nav.push, replace: vi.fn() }),
    useSearchParams: s.useAddressSearchParams,
    useParams: () => ({}),
  };
});

import { ProblemIssue } from "@/components/tool-problems/problem-issue";
import { UndoToastHost, dismissUndoToast } from "@/components/ui/undo-toast";

import { err, json } from "./support/api";
import { wrap } from "./support/render";
import { setupUser } from "./support/user";
import { INSTANCE, ORG, id, issue, report, stubApi, type Call } from "./support/tool-problems";

const DECIDES = "This Aurora's administrators decide the status of a problem: when they resolve or ignore it, it is resolved or ignored here too.";
const ONE = `/v1/admin/tool-problems/${id(1)}`;
const ORG_ONE = `/v1/orgs/org-1/tool-problems/${id(1)}`;

const show = (scope = INSTANCE) =>
  wrap(
    <>
      <ProblemIssue scope={scope} id={id(1)} />
      <UndoToastHost />
    </>,
    { moreControls: false },
  );

const page = (items: ReturnType<typeof report>[], over: { next_cursor?: string | null; hidden?: { not_shared: number; deleted: number } } = {}) =>
  json(200, { items, next_cursor: null, hidden: { not_shared: 0, deleted: 0 }, ...over });

function api(over: Parameters<typeof issue>[1] = {}, routes: Record<string, (c: Call) => Response> = {}, path = ONE) {
  return stubApi({
    [`GET ${path}`]: () => json(200, issue(1, over)),
    [`GET ${path}/reports`]: () => page([report(1)]),
    ...routes,
  });
}

const region = (name: string) => screen.getByRole("region", { name });
const ready = () => screen.findByRole("region", { name: "Numbers" });

afterEach(() => {
  dismissUndoToast();
  nav.push.mockClear();
});

describe("Tool problems, the issue page (P6-FRIC-3)", () => {
  it("heads the page with the title, ref, badges, status and actions", async () => {
    api({ badges: ["regressed"] });
    show();
    expect(await screen.findByRole("heading", { level: 1, name: /jira-dc\/search_issues/ })).toBeInTheDocument();
    const head = screen.getByTestId("issue-meta");
    for (const t of ["TP-1", "Regressed", "Unresolved"]) expect(within(head).getByText(t)).toBeInTheDocument();
    for (const name of ["Copy feedback", "Resolve", "Ignore"]) expect(screen.getByRole("button", { name })).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "Unresolve" })).toBeNull();
    const crumbs = screen.getByRole("navigation", { name: "Breadcrumb" });
    expect(within(crumbs).getByRole("link", { name: "Tool problems" })).toHaveAttribute("href", "/admin/tool-problems");
  });

  it("offers Unresolve for a resolved issue, and the menu's actions", async () => {
    const user = setupUser();
    api({ status: "resolved" });
    show();
    expect(await screen.findByRole("button", { name: "Unresolve" })).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "Resolve" })).toBeNull();
    await user.click(screen.getByRole("button", { name: "More actions" }));
    expect((await screen.findAllByRole("menuitem")).map((m) => m.textContent)).toEqual([
      "Mark reviewed",
      "Edit title and description",
      "Merge into…",
      "Split…",
      "Delete…",
    ]);
  });

  it("resolves with In the next version and a note, and offers Undo", async () => {
    const user = setupUser();
    const calls = api({}, { "POST /v1/admin/tool-problems/triage": () => json(200, { action_id: id(900), results: [{ id: id(1), ok: true }] }) });
    show();
    await user.click(await screen.findByRole("button", { name: "Resolve" }));
    const dialog = await screen.findByRole("dialog");
    await user.click(within(dialog).getByRole("radio", { name: "In the next version" }));
    await user.type(within(dialog).getByLabelText("The commit or merge request with the fix (optional)"), "abc");
    await user.click(within(dialog).getByRole("button", { name: "Resolve" }));
    await waitFor(() => expect(calls.some((c) => c.method === "POST")).toBe(true));
    expect(calls.find((c) => c.method === "POST")!.body).toEqual({ ids: [id(1)], action: "resolve", resolve: { how: "next_version" }, note: "abc" });
    expect(await screen.findByTestId("undo-toast")).toHaveTextContent("Resolved TP-1");
  });

  it("ignores with Forever first, 7, 30 or 90 days, or N more agents", async () => {
    const user = setupUser();
    const calls = api({}, { "POST /v1/admin/tool-problems/triage": () => json(200, { action_id: id(900), results: [{ id: id(1), ok: true }] }) });
    show();
    await user.click(await screen.findByRole("button", { name: "Ignore" }));
    const dialog = await screen.findByRole("dialog");
    expect(within(dialog).getByRole("radio", { name: "Forever" })).toBeChecked();
    for (const name of ["For 7 days", "For 30 days", "For 90 days", "Until more agents report it"]) {
      expect(within(dialog).getByRole("radio", { name })).toBeInTheDocument();
    }
    await user.click(within(dialog).getByRole("radio", { name: "For 30 days" }));
    await user.click(within(dialog).getByRole("button", { name: "Ignore" }));
    await waitFor(() => expect(calls.some((c) => c.method === "POST")).toBe(true));
    expect(calls.find((c) => c.method === "POST")!.body).toEqual({ ids: [id(1)], action: "ignore", ignore: { until: "date", days: 30 } });
  });

  it("shows the server's own refusal of a version", async () => {
    const user = setupUser();
    api({}, { "POST /v1/admin/tool-problems/triage": () => json(200, { action_id: id(900), results: [{ id: id(1), ok: false, code: "version_invalid" }] }) });
    show();
    await user.click(await screen.findByRole("button", { name: "Resolve" }));
    await user.click(within(await screen.findByRole("dialog")).getByRole("button", { name: "Resolve" }));
    expect(await screen.findByTestId("action-failures")).toHaveTextContent("TP-1: that version isn't valid for it.");
  });

  it("has the numbers, with Administration's failed calls", async () => {
    api({ failed_calls: { days: 7, failed: 40, recovered: 31, unrecovered: 9 } });
    show();
    await ready();
    const n = region("Numbers");
    for (const [label, value] of [["Reports", "12"], ["Repeats", "3"], ["Agents", "5"], ["Workspaces", "4"], ["Organizations", "2"]]) {
      const tile = within(n).getByText(label!, { exact: true }).parentElement!;
      expect(tile).toHaveTextContent(value!);
    }
    expect(n).toHaveTextContent("Calls in the last 7 days: 40 failed, 31 recovered, 9 not recovered.");
    expect(n).toHaveTextContent("First seen");
    expect(n).toHaveTextContent("Last seen");
  });

  it("draws the 30-day graph with a bar per day and its text", async () => {
    api();
    show();
    await ready();
    const g = region("Reports, last 30 days");
    expect(within(g).getAllByRole("listitem").length).toBeGreaterThanOrEqual(30);
    expect(within(g).getByRole("img", { name: /^Reports per day: 30 bars, total 5, highest 4$/ })).toBeInTheDocument();
  });

  it("breaks reports down, says who maintains each target and lists the error signals with policy ones marked", async () => {
    api();
    show();
    await ready();
    const b = region("Breakdowns");
    for (const t of ["Worked around", "Worked after a retry", "Gave up", "1.6.0", "claude-sonnet-4", "Claude Code"]) {
      expect(b).toHaveTextContent(t);
    }
    const a = region("Affected");
    expect(a).toHaveTextContent("App operation");
    expect(a).toHaveTextContent("jira-dc/search_issues");
    expect(a).toHaveTextContent("addon jira-dc");
    // The address is shown as text, never as a link.
    expect(a).toHaveTextContent("https://git.example.test/aurora/addons");
    expect(within(a).queryByRole("link")).toBeNull();
    const s = region("Error signals");
    expect(s).toHaveTextContent("HTTP 400");
    expect(s).toHaveTextContent("default_denied");
    // The vocabulary guard keeps "Policy" out of labels: the mark is a phrase about the decision.
    expect(within(s).getByText("A policy decision")).toBeInTheDocument();
  });

  it("lists the 20 newest readable reports and loads more", async () => {
    const user = setupUser();
    const calls = api({ reports_hidden: { not_shared: 4, deleted: 2 } }, {
      [`GET ${ONE}/reports`]: (c) => (c.query.get("cursor") === "c2" ? page([report(2)]) : page([report(1)], { next_cursor: "c2", hidden: { not_shared: 4, deleted: 2 } })),
      // How long reports are kept is the instance's setting; the page names the days only once it has read them.
      "GET /v1/admin/settings/tool_problems": () => json(200, { settings: [{ key: "tool_problems.report_retention_days", value: 90 }] }),
    });
    show();
    expect(await screen.findByText("tried 1")).toBeInTheDocument();
    expect(calls.find((c) => c.path.endsWith("/reports"))!.query.get("limit")).toBe("20");
    const r = region("Reports");
    for (const t of ["Error unclear", "Worked around", "happened 1", "workaround 1", "Claude Code", "claude-sonnet-4", "1.6.0", "Acme Labs"]) {
      expect(r).toHaveTextContent(t);
    }
    expect(r).toHaveTextContent("4 reports are from organizations that don't share their text");
    expect(await within(r).findByText("2 were deleted after 90 days.")).toBeInTheDocument();
    await user.click(within(r).getByRole("button", { name: "Load more" }));
    expect(await screen.findByText("tried 2")).toBeInTheDocument();
    expect(within(r).queryByRole("button", { name: "Load more" })).toBeNull();
  });

  it("says nothing about hidden reports when there are none", async () => {
    api();
    show();
    await screen.findByText("tried 1");
    expect(region("Reports")).not.toHaveTextContent("don't share");
    expect(region("Reports")).not.toHaveTextContent("were deleted");
  });

  it("uses the retention setting's days on Administration", async () => {
    api({}, {
      [`GET ${ONE}/reports`]: () => page([report(1)], { hidden: { not_shared: 0, deleted: 1 } }),
      "GET /v1/admin/settings/tool_problems": () => json(200, { settings: [{ key: "tool_problems.report_retention_days", value: 30 }] }),
    });
    show();
    expect(await screen.findByText("1 was deleted after 30 days.")).toBeInTheDocument();
  });

  it("warns about a flagged report", async () => {
    api({}, { [`GET ${ONE}/reports`]: () => page([report(1, { flagged: true }), report(2)]) });
    show();
    await screen.findByText("tried 2");
    expect(screen.getAllByText("This turn also met a policy refusal. The workaround may describe a way around a refusal; check it against the policy.")).toHaveLength(1);
  });

  it("offers evidence links only where the report has evidence, built from the ids after the views' own checks", async () => {
    const user = setupUser();
    const calls = api({}, {
      [`GET ${ONE}/reports`]: () =>
        page([report(1, { evidence: { conversation_id: id(70), turn_id: id(71), request_log_ids: [id(72)], tool_call_ids: [] } }), report(2)]),
      [`GET /v1/conversations/${id(70)}`]: () => json(200, { id: id(70), agent_id: id(80) }),
      [`GET /v1/agents/${id(80)}`]: () => json(200, { id: id(80), handle: "daneel", workspace_id: id(81) }),
      [`GET /v1/workspaces/${id(81)}`]: () => json(200, { id: id(81), org_id: id(82), slug: "main" }),
      [`GET /v1/orgs/${id(82)}`]: () => json(200, { id: id(82), slug: "acme" }),
    });
    show();
    await screen.findByText("tried 2");
    const buttons = screen.getAllByRole("button", { name: "Show evidence links" });
    expect(buttons).toHaveLength(1);
    // Nothing is read before the person asks.
    expect(calls.some((c) => c.path.startsWith("/v1/conversations"))).toBe(false);
    await user.click(buttons[0]!);
    expect(await screen.findByRole("link", { name: "Open the conversation" })).toHaveAttribute("href", `/o/acme/w/main/agents/daneel?c=${id(70)}`);
    expect(screen.getByRole("link", { name: "Open the request log" })).toHaveAttribute("href", `/o/acme/w/main/activity?agent=${id(80)}`);
  });

  it("says so when the viewer may not open the conversation", async () => {
    const user = setupUser();
    api({}, {
      [`GET ${ONE}/reports`]: () => page([report(1, { evidence: { conversation_id: id(70), turn_id: id(71), request_log_ids: [], tool_call_ids: [] } })]),
      [`GET /v1/conversations/${id(70)}`]: () => err(404, "not_found"),
    });
    show();
    await user.click(await screen.findByRole("button", { name: "Show evidence links" }));
    expect(await screen.findByText("You can't open this report's conversation: only people with access to its workspace can.")).toBeInTheDocument();
    expect(screen.queryByRole("link", { name: "Open the conversation" })).toBeNull();
  });

  it("tells the history newest first, with who, when, what and the note; automatic ones say Automatically", async () => {
    api({
      history: [
        { at: "2026-11-27T10:00:00Z", kind: "merged_from", by: { id: id(99), display_name: "Ada Lovelace" }, other_issue: "TP-7" },
        { at: "2026-11-25T10:00:00Z", kind: "regressed", by: null },
        { at: "2026-11-20T10:00:00Z", kind: "resolved", by: { id: id(99), display_name: "Ada Lovelace" }, resolve: { how: "version", version: "1.6.0", at: "2026-11-20T10:00:00Z" }, note: "Fixed in MR 12" },
        { at: "2026-11-10T10:00:00Z", kind: "ignored", by: { id: null, display_name: "Grace Hopper" }, ignore: { until: "agents", agents: 5, agents_seen: 2 } },
        { at: "2026-11-01T10:00:00Z", kind: "first_seen", by: null },
      ],
      history_more: true,
    });
    show();
    await ready();
    const items = within(region("History")).getAllByRole("listitem").map((li) => li.textContent ?? "");
    expect(items).toHaveLength(5);
    expect(items[0]).toContain("Merged TP-7 into this problem");
    expect(items[0]).toContain("Ada Lovelace");
    expect(items[1]).toContain("Came back: reported again after it was resolved");
    expect(items[1]).toContain("Automatically");
    expect(items[2]).toContain("Resolved in version 1.6.0");
    expect(items[2]).toContain("Fixed in MR 12");
    expect(items[3]).toContain("Ignored until 5 more agents report it");
    expect(items[3]).toContain("Grace Hopper");
    expect(items[4]).toContain("First seen");
    expect(region("History")).toHaveTextContent("Older entries are not shown.");
  });

  it("edits the title and description, and a cleared title restores the automatic one", async () => {
    const user = setupUser();
    const calls = api({ title: "My title", description: "Old" }, { [`PATCH ${ONE}`]: () => json(200, issue(1)) });
    show();
    await user.click(await screen.findByRole("button", { name: "More actions" }));
    await user.click(await screen.findByRole("menuitem", { name: "Edit title and description" }));
    const dialog = await screen.findByRole("dialog");
    await user.clear(within(dialog).getByLabelText("Title (optional)"));
    await user.clear(within(dialog).getByLabelText("Description (optional)"));
    await user.type(within(dialog).getByLabelText("Description (optional)"), "New");
    await user.click(within(dialog).getByRole("button", { name: "Save" }));
    await waitFor(() => expect(calls.some((c) => c.method === "PATCH")).toBe(true));
    expect(calls.find((c) => c.method === "PATCH")!.body).toEqual({ title: null, description: "New" });
  });

  it("splits ticked reports into a new problem and opens it", async () => {
    const user = setupUser();
    const calls = api({}, {
      [`GET ${ONE}/reports`]: () => page([report(1), report(2)]),
      [`POST ${ONE}/split`]: () => json(201, issue(2)),
    });
    show();
    await screen.findByText("tried 2");
    expect(screen.queryByRole("checkbox", { name: /Select report/ })).toBeNull();
    await user.click(screen.getByRole("button", { name: "Split…" }));
    await user.click(screen.getByRole("checkbox", { name: "Select report 2" }));
    await user.click(screen.getByRole("button", { name: "Move 1 report to a new problem" }));
    const dialog = await screen.findByRole("dialog");
    expect(within(dialog).getByText("This can't be undone.")).toBeInTheDocument();
    await user.click(within(dialog).getByRole("button", { name: "Move" }));
    await waitFor(() => expect(nav.push).toHaveBeenCalledWith(`/admin/tool-problems/${id(2)}`));
    expect(calls.find((c) => c.method === "POST")!.body).toEqual({ report_ids: [report(2).id] });
  });

  it("deletes with the exact warning, then goes back to the list", async () => {
    const user = setupUser();
    const calls = api({}, { [`DELETE ${ONE}`]: () => new Response(null, { status: 204 }) });
    show();
    await user.click(await screen.findByRole("button", { name: "More actions" }));
    await user.click(await screen.findByRole("menuitem", { name: "Delete…" }));
    const dialog = await screen.findByRole("dialog");
    expect(
      within(dialog).getByText("Deletes 1 problem and its reports. A later report opens a problem again as new. To hide it instead, Ignore it."),
    ).toBeInTheDocument();
    expect(within(dialog).getByRole("button", { name: "Ignore instead" })).toBeInTheDocument();
    await user.click(within(dialog).getByRole("button", { name: "Delete" }));
    await waitFor(() => expect(nav.push).toHaveBeenCalledWith("/admin/tool-problems"));
    expect(calls.some((c) => c.method === "DELETE" && c.path === ONE)).toBe(true);
  });

  it("merges this problem into another and opens that one", async () => {
    const user = setupUser();
    const calls = api({}, {
      "GET /v1/admin/tool-problems": () => json(200, { items: [issue(1), issue(5)], counts: { unresolved: 2, resolved: 0, ignored: 0, all: 2 } }),
      "POST /v1/admin/tool-problems/merge": () => json(200, issue(5)),
    });
    show();
    await user.click(await screen.findByRole("button", { name: "More actions" }));
    await user.click(await screen.findByRole("menuitem", { name: "Merge into…" }));
    const dialog = await screen.findByRole("dialog");
    await user.type(within(dialog).getByLabelText("Find another problem"), "jira");
    await user.click(await within(dialog).findByRole("radio", { name: /TP-5/ }));
    expect(within(dialog).queryByRole("radio", { name: /TP-1/ })).toBeNull();
    await user.click(within(dialog).getByRole("button", { name: "Merge" }));
    await waitFor(() => expect(nav.push).toHaveBeenCalledWith(`/admin/tool-problems/${id(5)}`));
    expect(calls.find((c) => c.method === "POST")!.body).toEqual({ ids: [id(1)], into: id(5) });
  });

  it("an organization's page shows its own figures beside all organizations', without triage, instance-only actions or names", async () => {
    const calls = api(
      {
        global: { reports: 100, agents: 40, organizations: 6 },
        badges: ["back_from_ignore"],
        can: { triage: false, edit: false, merge: false, split: false, delete: false, publish: false, export: true },
      },
      { [`GET ${ORG_ONE}/reports`]: () => page([report(1, { organization_label: null })]) },
      ORG_ONE,
    );
    show(ORG);
    await ready();
    const n = region("Numbers");
    expect(n).toHaveTextContent("All organizations: 100 reports from 40 agents in 6 organizations");
    expect(within(n).queryByText("Organizations", { exact: true })).toBeNull();
    expect(n).not.toHaveTextContent("Calls in the last 7 days");
    await screen.findByText("tried 1");
    for (const name of ["Split…", "Resolve", "Ignore", "Unresolve", "More actions"]) {
      expect(screen.queryByRole("button", { name })).toBeNull();
    }
    expect(screen.getByRole("button", { name: "Copy feedback" })).toBeInTheDocument();
    expect(screen.getByRole("status", { name: "Who decides the status" })).toHaveTextContent(DECIDES);
    // The badge shows as it comes, without the amber that would ask for an action.
    const meta = screen.getByTestId("issue-meta");
    expect(within(meta).getByText("Back from ignore")).not.toHaveAttribute("data-attention-for");
    expect(calls.every((c) => !c.path.startsWith("/v1/admin/"))).toBe(true);
  });

  it("shows the description as text on Administration", async () => {
    api({ description: "**bold** <b>x</b>" });
    show();
    expect(await screen.findByText("**bold** <b>x</b>")).toBeInTheDocument();
  });

  it("shows an error for an issue the caller can't see", async () => {
    stubApi({ [`GET ${ONE}`]: () => err(404, "not_found") });
    show();
    expect(await screen.findByRole("alert")).toHaveTextContent("We could not find what you were looking for.");
  });
});
