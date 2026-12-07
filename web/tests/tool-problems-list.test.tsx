// P6-FRIC-3 (`14 §Tool problems` › The list, `18 §Tool problems` › Dashboard): the tabs, search, filters and sorts with
// their state in the address, the rows, the states, and what an organization's dashboard does not have.
import { act, fireEvent, screen, waitFor, within } from "@testing-library/react";

import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

const nav = vi.hoisted(() => ({ push: vi.fn() }));

vi.mock("next/navigation", async () => {
  const s = await import("./support/tool-problems");
  return {
    usePathname: () => "/admin/tool-problems",
    useRouter: () => ({ push: nav.push, replace: vi.fn() }),
    useSearchParams: s.useAddressSearchParams,
    useParams: () => ({}),
  };
});

import { ProblemList } from "@/components/tool-problems/problem-list";
import { UndoToastHost, dismissUndoToast } from "@/components/ui/undo-toast";

import { err, json } from "./support/api";
import { wrap } from "./support/render";
import { setupUser } from "./support/user";
import { INSTANCE, ORG, daily, id, listOf, row, stubApi } from "./support/tool-problems";

const ADMIN = "GET /v1/admin/tool-problems";
const ORG_LIST = "GET /v1/orgs/org-1/tool-problems";

const show = (scope = INSTANCE) =>
  wrap(
    <>
      <ProblemList scope={scope} />
      <UndoToastHost />
    </>,
    { moreControls: false },
  );

const lists = (calls: ReturnType<typeof stubApi>, path = "/v1/admin/tool-problems") => calls.filter((c) => c.method === "GET" && c.path === path);

beforeEach(() => window.history.replaceState(null, "", "/admin/tool-problems"));
afterEach(() => {
  dismissUndoToast();
  nav.push.mockClear();
});

describe("Tool problems, the list (P6-FRIC-3)", () => {
  it("opens on Unresolved with each tab's count, and sorts by agents", async () => {
    const calls = stubApi({ [ADMIN]: () => listOf([row(1)], { counts: { unresolved: 7, resolved: 2, ignored: 1, all: 10 } }) });
    show();
    expect(await screen.findByRole("tab", { name: "Unresolved 7" })).toHaveAttribute("aria-selected", "true");
    for (const name of ["Resolved 2", "Ignored 1", "All 10"]) expect(screen.getByRole("tab", { name })).toBeInTheDocument();
    const first = lists(calls)[0]!;
    expect(first.query.get("tab") ?? "unresolved").toBe("unresolved");
    expect(first.query.get("sort") ?? "agents").toBe("agents");
    expect(screen.getByRole("heading", { level: 1, name: "Tool problems" })).toBeInTheDocument();
    expect(screen.getByText("Problems agents reported with their tools, grouped and ranked by how many agents hit them.")).toBeInTheDocument();
    expect(screen.getByRole("searchbox", { name: "Search titles and targets" })).toHaveAttribute("placeholder", "Search titles and targets");
  });

  it("writes the tab, sort, search and filters to the address, and asks the API with them", async () => {
    const user = setupUser();
    const calls = stubApi({ [ADMIN]: () => listOf([row(1)]), "GET /v1/apps": () => json(200, { items: [{ app_id: "jira-dc", name: "Jira DC", package_id: "jira-dc" }] }) });
    show();
    await screen.findByRole("link", { name: /jira-dc\/search_issues/ });
    await user.click(screen.getByRole("tab", { name: /^Resolved/ }));
    await user.selectOptions(screen.getByLabelText("Sort"), "trend");
    await user.selectOptions(screen.getByLabelText("Kind"), "app_operation");
    await user.selectOptions(screen.getByLabelText("Badge"), "regressed");
    await user.selectOptions(await screen.findByLabelText("App or package"), "app:jira-dc");
    await user.click(screen.getByRole("checkbox", { name: "Has a known issue" }));
    await user.click(screen.getByRole("checkbox", { name: "Include problems with no report in 60 days" }));
    await user.type(screen.getByRole("searchbox"), "search_issues");
    await waitFor(() => expect(new URLSearchParams(window.location.search).get("q")).toBe("search_issues"));
    const address = new URLSearchParams(window.location.search);
    expect(Object.fromEntries(address)).toEqual({
      tab: "resolved", sort: "trend", kind: "app_operation", badge: "regressed", app: "jira-dc",
      known_issue: "true", include_quiet: "true", q: "search_issues",
    });
    await waitFor(() => {
      const last = lists(calls).at(-1)!.query;
      expect(last.get("q")).toBe("search_issues");
      expect(last.get("tab")).toBe("resolved");
      expect(last.get("app")).toBe("jira-dc");
    });
  });

  it("shows each active filter as a chip that removes it", async () => {
    window.history.replaceState(null, "", "/admin/tool-problems?kind=sandbox&badge=new");
    const calls = stubApi({ [ADMIN]: () => listOf([row(1)]) });
    show();
    await setupUser().click(await screen.findByRole("button", { name: "Remove filter Computer" }));
    expect(new URLSearchParams(window.location.search).get("kind")).toBeNull();
    expect(screen.getByRole("button", { name: "Remove filter New" })).toBeInTheDocument();
    await waitFor(() => expect(lists(calls).at(-1)!.query.get("kind")).toBeNull());
  });

  it("opens a bookmarked address as that view, and Back returns to the earlier one", async () => {
    window.history.replaceState(null, "", "/admin/tool-problems?tab=ignored&sort=reports&q=jira&cursor=abc");
    const calls = stubApi({ [ADMIN]: () => listOf([row(1, { status: "ignored" })]) });
    show();
    expect(await screen.findByRole("tab", { name: /^Ignored/ })).toHaveAttribute("aria-selected", "true");
    const first = lists(calls)[0]!.query;
    expect([first.get("tab"), first.get("sort"), first.get("q"), first.get("cursor")]).toEqual(["ignored", "reports", "jira", "abc"]);
    expect(screen.getByRole("searchbox")).toHaveValue("jira");
    expect(screen.getByLabelText("Sort")).toHaveValue("reports");

    await setupUser().click(screen.getByRole("tab", { name: /^All/ }));
    expect(new URLSearchParams(window.location.search).get("tab")).toBe("all");
    // A new view starts at its first page.
    expect(new URLSearchParams(window.location.search).get("cursor")).toBeNull();
    act(() => window.history.back());
    await waitFor(() => expect(screen.getByRole("tab", { name: /^Ignored/ })).toHaveAttribute("aria-selected", "true"));
  });

  it("pages with the cursor in the address", async () => {
    const user = setupUser();
    const calls = stubApi({
      [ADMIN]: (c) => (c.query.get("cursor") === "p2" ? listOf([row(2)]) : listOf([row(1)], { next_cursor: "p2" })),
    });
    show();
    await user.click(await screen.findByRole("button", { name: "Next page" }));
    expect(new URLSearchParams(window.location.search).get("cursor")).toBe("p2");
    await screen.findByRole("link", { name: /#2$/ });
    await user.click(screen.getByRole("button", { name: "First page" }));
    expect(new URLSearchParams(window.location.search).get("cursor")).toBeNull();
    expect(lists(calls).some((c) => c.query.get("cursor") === "p2")).toBe(true);
  });

  it("draws a row: link, target, badges, the sparkline's text, the counts, versions and, in All, the status", async () => {
    window.history.replaceState(null, "", "/admin/tool-problems?tab=all");
    stubApi({ [ADMIN]: () => listOf([row(1, { badges: ["new", "regressed", "back_from_ignore"], status: "resolved", daily: daily(2, 3) })]) });
    show();
    const link = await screen.findByRole("link", { name: /jira-dc\/search_issues/ });
    expect(link).toHaveAttribute("href", `/admin/tool-problems/${id(1)}`);
    const table = screen.getByRole("table");
    const tr = within(table).getAllByRole("row")[1]!;
    for (const text of ["New", "Regressed", "Back from ignore", "jira-dc/search_issues", "Resolved", "1.6.0"]) {
      expect(within(tr).getAllByText(text, { exact: false }).length).toBeGreaterThan(0);
    }
    expect(within(tr).getByRole("img", { name: /^Reports per day, last 30 days: (0, ){28}2, 3$/ })).toBeInTheDocument();
    expect(within(table).getByRole("columnheader", { name: "Organizations" })).toBeInTheDocument();
    // The status sits with the ref, in the row's first cell: a column of its own would push the actions out of view.
    expect(within(tr).getByText("Resolved", { exact: true })).toBeInTheDocument();
    expect(within(tr).getByRole("button", { name: "Copy feedback for TP-1" })).toBeInTheDocument();
    expect(within(tr).getByRole("button", { name: "More actions for TP-1" })).toBeInTheDocument();
    expect(within(tr).getByRole("checkbox", { name: "Select TP-1" })).toBeInTheDocument();
  });

  it("leaves the status out of the other tabs", async () => {
    stubApi({ [ADMIN]: () => listOf([row(1)]) });
    show();
    expect(within(await screen.findByRole("table")).queryByText("Unresolved", { exact: true })).toBeNull();
  });

  it("offers Resolve, Ignore and Copy feedback in a row's menu, and Unresolve instead of Ignore once it is ignored", async () => {
    const user = setupUser();
    stubApi({ [ADMIN]: () => listOf([row(1), row(2, { status: "ignored" })]) });
    show();
    await user.click(await screen.findByRole("button", { name: "More actions for TP-1" }));
    expect((await screen.findAllByRole("menuitem")).map((m) => m.textContent)).toEqual(["Resolve…", "Ignore…", "Copy feedback"]);
    await user.escape();
    await waitFor(() => expect(screen.queryByRole("menuitem")).toBeNull());
    await user.click(screen.getByRole("button", { name: "More actions for TP-2" }));
    expect((await screen.findAllByRole("menuitem")).map((m) => m.textContent)).toEqual(["Resolve…", "Unresolve", "Copy feedback"]);
  });

  it("an organization's dashboard is named for it, uses its routes, and has no organizations column and no instance-only parts", async () => {
    const calls = stubApi({
      [ORG_LIST]: () => listOf([row(1)]),
      "GET /v1/orgs/org-1": () => json(200, { id: "org-1", slug: "acme", name: "Acme", my_role: "owner", settings: { previews_enabled: true, share_tool_problems: true } }),
    });
    show(ORG);
    expect(await screen.findByRole("heading", { level: 1, name: "Tool problems in Acme" })).toBeInTheDocument();
    const link = await screen.findByRole("link", { name: /jira-dc\/search_issues/ });
    expect(link).toHaveAttribute("href", `/o/acme/tool-problems/${id(1)}`);
    expect(screen.queryByRole("columnheader", { name: "Organizations" })).toBeNull();
    expect(screen.queryByText("Most failed operations (7 days)")).toBeNull();
    expect(screen.queryByText("Settings", { selector: "summary" })).toBeNull();
    // No triage: no ticks, no bar, no row menu. Copy feedback stays, and the page says who decides.
    expect(screen.queryByRole("checkbox", { name: "Select TP-1" })).toBeNull();
    expect(screen.queryByRole("region", { name: "Bulk actions" })).toBeNull();
    expect(screen.queryByRole("button", { name: "More actions for TP-1" })).toBeNull();
    expect(screen.getByRole("button", { name: "Copy feedback for TP-1" })).toBeInTheDocument();
    expect(screen.getByRole("status", { name: "Who decides the status" })).toHaveTextContent(
      "This Aurora's administrators decide the status of a problem: when they resolve or ignore it, it is resolved or ignored here too.",
    );
    expect(calls.every((c) => !c.path.startsWith("/v1/admin/"))).toBe(true);
  });

  it.each([
    ["unresolved", "No unresolved problems. Agents report problems here when a tool makes them struggle."],
    ["resolved", "No resolved problems."],
    ["ignored", "No ignored problems."],
    ["all", "No problems yet. Agents report problems here when a tool makes them struggle."],
  ])("says what an empty %s tab means", async (tab, text) => {
    window.history.replaceState(null, "", `/admin/tool-problems?tab=${tab}`);
    stubApi({ [ADMIN]: () => listOf([]) });
    show();
    expect(await screen.findByText(text)).toBeInTheDocument();
  });

  it("says that nothing matches when a search or a filter is on", async () => {
    window.history.replaceState(null, "", "/admin/tool-problems?q=zzz");
    stubApi({ [ADMIN]: () => listOf([]) });
    show();
    expect(await screen.findByText("No problems match.")).toBeInTheDocument();
  });

  it("shows loading, then an error with Try again", async () => {
    let fail = true;
    stubApi({ [ADMIN]: () => (fail ? err(500, "internal", "Boom") : listOf([row(1)])) });
    show();
    expect(screen.getAllByRole("status").some((e) => /Loading/.test(e.textContent ?? ""))).toBe(true);
    const retry = await screen.findByRole("button", { name: "Try again" });
    fail = false;
    fireEvent.click(retry);
    expect(await screen.findByRole("link", { name: /jira-dc/ })).toBeInTheDocument();
  });
});
