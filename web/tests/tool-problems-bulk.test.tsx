// P6-FRIC-3 (`14 §Tool problems` › the bulk bar, C-1200, C-1201): bulk actions, their exact bodies and confirmations,
// Undo with per-issue "changed" and "undo_expired".
import { screen, waitFor, within } from "@testing-library/react";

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
import { INSTANCE, ORG, id, listOf, row, stubApi, type Call } from "./support/tool-problems";

const show = (scope = INSTANCE) =>
  wrap(
    <>
      <ProblemList scope={scope} />
      <UndoToastHost />
    </>,
    { moreControls: false },
  );

const ok = (...ns: number[]) => json(200, { action_id: id(900), results: ns.map((n) => ({ id: id(n), ok: true, state: { status: "resolved", badges: [] } })) });

/** A list whose rows leave once an action has been sent. */
function api(extra: Record<string, (c: Call) => Response> = {}, rows = [row(1), row(2), row(3)]) {
  let gone = false;
  const calls = stubApi({
    "GET /v1/admin/tool-problems": () => listOf(gone ? [] : rows),
    "POST /v1/admin/tool-problems/triage": (c) => {
      gone = true;
      return ok(...(c.body as { ids: string[] }).ids.map((i) => Number(i.slice(-12))));
    },
    "POST /v1/admin/tool-problems/actions/00000000-0000-4000-8000-000000000900/undo": () => {
      gone = false;
      return json(200, { results: rows.map((r) => ({ id: r.id, ok: true })) });
    },
    ...extra,
  });
  return calls;
}

const posts = (calls: Call[], path = "/v1/admin/tool-problems/triage") => calls.filter((c) => c.method === "POST" && c.path === path);

async function tickAll(user: ReturnType<typeof setupUser>) {
  await user.click(await screen.findByRole("checkbox", { name: "Select TP-1" }));
  await user.click(screen.getByRole("button", { name: "Select all on this page" }));
}

const bar = () => screen.getByRole("region", { name: "Bulk actions" });

beforeEach(() => window.history.replaceState(null, "", "/admin/tool-problems"));
afterEach(() => {
  dismissUndoToast();
  nav.push.mockClear();
});

describe("Tool problems, bulk actions (P6-FRIC-3)", () => {
  it("shows the bar only while rows are ticked, counts them and selects all on the page (without Show more controls)", async () => {
    const user = setupUser();
    api();
    show();
    await screen.findByRole("table");
    expect(screen.queryByRole("region", { name: "Bulk actions" })).toBeNull();
    await user.click(screen.getByRole("checkbox", { name: "Select TP-2" }));
    expect(within(bar()).getByText("1 selected")).toBeInTheDocument();
    await user.click(within(bar()).getByRole("button", { name: "Select all on this page" }));
    expect(within(bar()).getByText("3 selected")).toBeInTheDocument();
    for (const n of [1, 2, 3]) expect(screen.getByRole("checkbox", { name: `Select TP-${n}` })).toBeChecked();
  });

  it("never selects more than the 100 an action takes", async () => {
    const user = setupUser();
    api({}, Array.from({ length: 120 }, (_, i) => row(i + 1)));
    show();
    await tickAll(user);
    expect(within(bar()).getByText("100 selected")).toBeInTheDocument();
  });

  it.each([
    ["Resolve", "Now", { action: "resolve", resolve: { how: "now" } }],
    ["Resolve", "In the next version", { action: "resolve", resolve: { how: "next_version" } }],
    ["Ignore", "Forever", { action: "ignore", ignore: { until: "forever" } }],
    ["Ignore", "For 7 days", { action: "ignore", ignore: { until: "date", days: 7 } }],
    ["Ignore", "For 90 days", { action: "ignore", ignore: { until: "date", days: 90 } }],
  ])("sends %s › %s for the ticked issues", async (menu, item, body) => {
    const user = setupUser();
    const calls = api();
    show();
    await tickAll(user);
    await user.click(within(bar()).getByRole("button", { name: menu }));
    await user.click(await screen.findByRole("menuitem", { name: item }));
    await waitFor(() => expect(posts(calls)).toHaveLength(1));
    expect(posts(calls)[0]!.body).toEqual({ ids: [id(1), id(2), id(3)], ...body });
    // The rows left the tab.
    await waitFor(() => expect(screen.queryByRole("checkbox", { name: "Select TP-1" })).toBeNull());
  });

  it("asks how many more agents for Until N more agents (10 to start with)", async () => {
    const user = setupUser();
    const calls = api();
    show();
    await tickAll(user);
    await user.click(within(bar()).getByRole("button", { name: "Ignore" }));
    await user.click(await screen.findByRole("menuitem", { name: "Until N more agents…" }));
    const dialog = await screen.findByRole("dialog");
    const n = within(dialog).getByLabelText("More agents");
    expect(n).toHaveValue(10);
    await user.clear(n);
    await user.type(n, "3");
    await user.click(within(dialog).getByRole("button", { name: "Ignore" }));
    await waitFor(() => expect(posts(calls)).toHaveLength(1));
    expect(posts(calls)[0]!.body).toMatchObject({ action: "ignore", ignore: { until: "agents", agents: 3 } });
  });

  it.each([
    ["Unresolve", "unresolve"],
    ["Mark reviewed", "review"],
  ])("sends %s", async (button, action) => {
    const user = setupUser();
    const calls = api();
    show();
    await tickAll(user);
    await user.click(within(bar()).getByRole("button", { name: button }));
    await waitFor(() => expect(posts(calls)).toHaveLength(1));
    expect(posts(calls)[0]!.body).toEqual({ ids: [id(1), id(2), id(3)], action });
  });

  it("offers Undo, which puts the issues back", async () => {
    const user = setupUser();
    const calls = api();
    show();
    await tickAll(user);
    await user.click(within(bar()).getByRole("button", { name: "Mark reviewed" }));
    const toast = await screen.findByTestId("undo-toast");
    expect(toast).toHaveTextContent("Marked 3 problems as reviewed");
    await user.click(within(toast).getByRole("button", { name: "Undo" }));
    await waitFor(() => expect(posts(calls, `/v1/admin/tool-problems/actions/${id(900)}/undo`)).toHaveLength(1));
    expect(await screen.findByRole("checkbox", { name: "Select TP-1" })).toBeInTheDocument();
  });

  it("lists in words the issues an Undo left alone because they changed", async () => {
    const user = setupUser();
    api({
      [`POST /v1/admin/tool-problems/actions/${id(900)}/undo`]: () =>
        json(200, { results: [{ id: id(1), ok: true }, { id: id(2), ok: false, code: "changed" }, { id: id(3), ok: false, code: "not_found" }] }),
    });
    show();
    await tickAll(user);
    await user.click(within(bar()).getByRole("button", { name: "Unresolve" }));
    await user.click(within(await screen.findByTestId("undo-toast")).getByRole("button", { name: "Undo" }));
    const note = await screen.findByTestId("action-failures");
    expect(note).toHaveTextContent("TP-2: changed since, so it was left as it is.");
    expect(note).toHaveTextContent("TP-3: no longer there.");
  });

  it("says an Undo came too late", async () => {
    const user = setupUser();
    api({ [`POST /v1/admin/tool-problems/actions/${id(900)}/undo`]: () => err(409, "undo_expired") });
    show();
    await tickAll(user);
    await user.click(within(bar()).getByRole("button", { name: "Unresolve" }));
    await user.click(within(await screen.findByTestId("undo-toast")).getByRole("button", { name: "Undo" }));
    expect(await screen.findByText("Too late to undo: change it back by hand.")).toBeInTheDocument();
  });

  it("lists per issue what an action could not change", async () => {
    const user = setupUser();
    api({
      "POST /v1/admin/tool-problems/triage": () =>
        json(200, {
          action_id: id(900),
          results: [
            { id: id(1), ok: true, state: { status: "resolved", badges: [] } },
            { id: id(2), ok: false, code: "no_change" },
            { id: id(3), ok: false, code: "version_invalid" },
          ],
        }),
    });
    show();
    await tickAll(user);
    await user.click(within(bar()).getByRole("button", { name: "Unresolve" }));
    const note = await screen.findByTestId("action-failures");
    expect(note).toHaveTextContent("TP-2: was already like that.");
    expect(note).toHaveTextContent("TP-3: that version isn't valid for it.");
    // One issue changed: the toast names it.
    expect(await screen.findByTestId("undo-toast")).toHaveTextContent("Reopened TP-1");
  });

  it("offers no Undo when nothing changed", async () => {
    const user = setupUser();
    api({ "POST /v1/admin/tool-problems/triage": () => json(200, { action_id: id(900), results: [{ id: id(1), ok: false, code: "no_change" }] }) });
    show();
    await user.click(await screen.findByRole("checkbox", { name: "Select TP-1" }));
    await user.click(within(bar()).getByRole("button", { name: "Unresolve" }));
    expect(await screen.findByTestId("action-failures")).toBeInTheDocument();
    expect(screen.queryByTestId("undo-toast")).toBeNull();
  });

  it("shows a failed request and keeps the selection", async () => {
    const user = setupUser();
    api({ "POST /v1/admin/tool-problems/triage": () => err(429, "rate_limited") });
    show();
    await tickAll(user);
    await user.click(within(bar()).getByRole("button", { name: "Unresolve" }));
    expect(await screen.findByRole("alert")).toHaveTextContent("Too many requests");
    expect(within(bar()).getByText("3 selected")).toBeInTheDocument();
  });

  it("merges the ticked issues into one of them, saying which status it keeps, and that there is no Undo", async () => {
    const user = setupUser();
    const calls = api(
      { "POST /v1/admin/tool-problems/merge": () => json(200, {}) },
      [row(1), row(2, { status: "resolved", title: "Second" }), row(3)],
    );
    show();
    await tickAll(user);
    await user.click(within(bar()).getByRole("button", { name: "Merge…" }));
    const dialog = await screen.findByRole("dialog");
    expect(within(dialog).getByRole("button", { name: "Merge" })).toBeDisabled();
    await user.click(within(dialog).getByRole("radio", { name: /TP-2/ }));
    expect(within(dialog).getByText("Reports join TP-2 Second, which keeps its status: Resolved.")).toBeInTheDocument();
    expect(within(dialog).getByText("This can't be undone.")).toBeInTheDocument();
    await user.click(within(dialog).getByRole("button", { name: "Merge" }));
    await waitFor(() => expect(posts(calls, "/v1/admin/tool-problems/merge")).toHaveLength(1));
    expect(posts(calls, "/v1/admin/tool-problems/merge")[0]!.body).toEqual({ ids: [id(1), id(3)], into: id(2) });
    // Merge has no Undo.
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
    expect(screen.queryByRole("button", { name: "Undo" })).toBeNull();
  });

  it("can merge into a problem found by search", async () => {
    const user = setupUser();
    const calls = api({ "POST /v1/admin/tool-problems/merge": () => json(200, {}) });
    show();
    await user.click(await screen.findByRole("checkbox", { name: "Select TP-1" }));
    // The search asks the same list route for all tabs.
    await user.click(within(bar()).getByRole("button", { name: "Merge…" }));
    const dialog = await screen.findByRole("dialog");
    await user.type(within(dialog).getByLabelText("Find another problem"), "jira");
    await waitFor(() => expect(calls.some((c) => c.query.get("q") === "jira" && c.query.get("tab") === "all")).toBe(true));
    await user.click(await within(dialog).findByRole("radio", { name: /TP-3/ }));
    await user.click(within(dialog).getByRole("button", { name: "Merge" }));
    await waitFor(() => expect(posts(calls, "/v1/admin/tool-problems/merge")).toHaveLength(1));
    expect(posts(calls, "/v1/admin/tool-problems/merge")[0]!.body).toEqual({ ids: [id(1)], into: id(3) });
  });

  it("warns before deleting, with the count, and offers Ignore instead", async () => {
    const user = setupUser();
    const calls = api({ "POST /v1/admin/tool-problems/delete": () => json(200, { deleted: 3 }) });
    show();
    await tickAll(user);
    await user.click(within(bar()).getByRole("button", { name: "Delete…" }));
    const dialog = await screen.findByRole("dialog");
    expect(
      within(dialog).getByText("Deletes 3 problems and their reports. A later report opens a problem again as new. To hide them instead, Ignore them."),
    ).toBeInTheDocument();
    expect(within(dialog).getByText("This can't be undone.")).toBeInTheDocument();
    await user.click(within(dialog).getByRole("button", { name: "Ignore instead" }));
    await waitFor(() => expect(posts(calls)).toHaveLength(1));
    expect(posts(calls)[0]!.body).toEqual({ ids: [id(1), id(2), id(3)], action: "ignore", ignore: { until: "forever" } });
    expect(posts(calls, "/v1/admin/tool-problems/delete")).toHaveLength(0);
  });

  it("deletes with confirm_count equal to the number of ids", async () => {
    const user = setupUser();
    const calls = api({ "POST /v1/admin/tool-problems/delete": () => json(200, { deleted: 1 }) });
    show();
    await user.click(await screen.findByRole("checkbox", { name: "Select TP-1" }));
    await user.click(within(bar()).getByRole("button", { name: "Delete…" }));
    const dialog = await screen.findByRole("dialog");
    expect(
      within(dialog).getByText("Deletes 1 problem and its reports. A later report opens a problem again as new. To hide it instead, Ignore it."),
    ).toBeInTheDocument();
    await user.click(within(dialog).getByRole("button", { name: "Delete" }));
    await waitFor(() => expect(posts(calls, "/v1/admin/tool-problems/delete")).toHaveLength(1));
    expect(posts(calls, "/v1/admin/tool-problems/delete")[0]!.body).toEqual({ ids: [id(1)], confirm_count: 1 });
  });

  it("an organization's bar has no Merge and no Delete, and posts to its own routes", async () => {
    const user = setupUser();
    const calls = stubApi({
      "GET /v1/orgs/org-1/tool-problems": () => listOf([row(1)]),
      "POST /v1/orgs/org-1/tool-problems/triage": () => ok(1),
      "POST /v1/orgs/org-1/tool-problems/actions/00000000-0000-4000-8000-000000000900/undo": () => json(200, { results: [{ id: id(1), ok: true }] }),
    });
    show(ORG);
    await user.click(await screen.findByRole("checkbox", { name: "Select TP-1" }));
    expect(within(bar()).queryByRole("button", { name: "Merge…" })).toBeNull();
    expect(within(bar()).queryByRole("button", { name: "Delete…" })).toBeNull();
    await user.click(within(bar()).getByRole("button", { name: "Unresolve" }));
    await user.click(within(await screen.findByTestId("undo-toast")).getByRole("button", { name: "Undo" }));
    await waitFor(() => expect(posts(calls, `/v1/orgs/org-1/tool-problems/actions/${id(900)}/undo`)).toHaveLength(1));
    expect(calls.every((c) => !c.path.startsWith("/v1/admin/"))).toBe(true);
  });

  it("resolves one row from its menu with a version, validated by the target's kind, and a one-line note", async () => {
    const user = setupUser();
    const calls = api();
    show();
    await user.click(await screen.findByRole("button", { name: "More actions for TP-1" }));
    await user.click(await screen.findByRole("menuitem", { name: "Resolve…" }));
    const dialog = await screen.findByRole("dialog");
    expect(within(dialog).getByRole("radio", { name: "Now" })).toBeChecked();
    await user.click(within(dialog).getByRole("radio", { name: "In version…" }));
    await user.type(within(dialog).getByLabelText("Version"), "soon");
    await user.click(within(dialog).getByRole("button", { name: "Resolve" }));
    expect(await within(dialog).findByText("Write a version like 1.7.0.")).toBeInTheDocument();
    expect(posts(calls)).toHaveLength(0);
    await user.clear(within(dialog).getByLabelText("Version"));
    await user.type(within(dialog).getByLabelText("Version"), "1.7.0");
    const note = within(dialog).getByLabelText("The commit or merge request with the fix (optional)");
    expect(note).toHaveAttribute("maxlength", "300");
    expect(note.tagName).toBe("INPUT");
    await user.type(note, "MR 14");
    await user.click(within(dialog).getByRole("button", { name: "Resolve" }));
    await waitFor(() => expect(posts(calls)).toHaveLength(1));
    expect(posts(calls)[0]!.body).toEqual({ ids: [id(1)], action: "resolve", resolve: { how: "version", version: "1.7.0" }, note: "MR 14" });
  });

  it("asks a library skill for a 40-character commit", async () => {
    const user = setupUser();
    const calls = api({}, [row(1, { target_kind: "library_skill" })]);
    show();
    await user.click(await screen.findByRole("button", { name: "More actions for TP-1" }));
    await user.click(await screen.findByRole("menuitem", { name: "Resolve…" }));
    const dialog = await screen.findByRole("dialog");
    await user.click(within(dialog).getByRole("radio", { name: "In version…" }));
    await user.type(within(dialog).getByLabelText("Version"), "1.7.0");
    await user.click(within(dialog).getByRole("button", { name: "Resolve" }));
    expect(await within(dialog).findByText("Write the full 40-character commit.")).toBeInTheDocument();
    expect(posts(calls)).toHaveLength(0);
  });
});
