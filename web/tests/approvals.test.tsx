import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { act, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { beforeEach, describe, expect, it, vi } from "vitest";

import { ApprovalsView } from "@/components/approvals/approvals-view";
import { applyApprovalEvent } from "@/lib/api/approvals";
import { json } from "./support/api";
import { seedMoreControls } from "./support/render";

const mk = (id: string, over: Record<string, unknown> = {}) => ({
  id, org_id: "o", workspace_id: "w1", status: "pending", method: "POST", host: "api.x.com", path: "/v1",
  created_at: `2026-01-01T00:00:0${id.length}Z`, deadline: "2099-01-01T00:00:00Z",
  agent: { id: "ag1", handle: "bot", name: "Bot" },
  summary: { title: `Send ${id}`, fields: [{ label: "To", value: "bob" }], source: "generic" },
  sentence: { agent: { id: "ag1", name: "Bot" }, action: `Send ${id}` },
  can_always_allow: false,
  ...over,
});

class FakeES {
  static last: FakeES;
  listeners: Record<string, ((e: MessageEvent) => void)[]> = {};
  onopen: (() => void) | null = null;
  onerror: (() => void) | null = null;
  constructor(public url: string) {
    FakeES.last = this;
  }
  addEventListener(t: string, fn: (e: MessageEvent) => void) {
    (this.listeners[t] ??= []).push(fn);
  }
  emit(t: string, data: unknown) {
    this.listeners[t]?.forEach((f) => f({ data: JSON.stringify(data) } as MessageEvent));
  }
  close() {}
}

let routes: Record<string, () => Response>;
let calls: { key: string; body: unknown }[];

beforeEach(() => {
  calls = [];
  routes = {};
  vi.stubGlobal("EventSource", FakeES);
  vi.stubGlobal(
    "fetch",
    vi.fn(async (input: Request) => {
      const url = new URL(input.url);
      const key = `${input.method} ${url.pathname}`;
      const text = input.method === "POST" ? await input.text() : "";
      calls.push({ key, body: text ? JSON.parse(text) : null });
      return routes[key]?.() ?? json(404, { error: { code: "not_found", message: "nf" } });
    }),
  );
});

function show(moreControls = false) {
  const qc = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  if (moreControls) seedMoreControls(qc, true);
  render(
    <QueryClientProvider client={qc}>
      <ApprovalsView wsId="w1" />
    </QueryClientProvider>,
  );
}

describe("approvals", () => {
  it("reducer adds, and removes on decided", () => {
    const a = mk("a1") as never;
    const d = applyApprovalEvent({ items: [] }, { event: "created", approval: a });
    expect(d?.items).toHaveLength(1);
    expect(applyApprovalEvent(d, { event: "decided", approval: { ...(a as object), status: "approved" } as never })?.items).toHaveLength(0);
    // (FIX-109) A freeze-abandoned approval leaves the pending list like an expired one.
    expect(applyApprovalEvent(d, { event: "abandoned", approval: { ...(a as object), status: "abandoned" } as never })?.items).toHaveLength(0);
  });

  it("SSE events update the list and escape summary text", async () => {
    routes["GET /v1/workspaces/w1/approvals"] = () => json(200, { items: [mk("a1")], next_cursor: null });
    show();
    await screen.findByText("Send a1");
    act(() => FakeES.last.emit("approval", { event: "created", approval: mk("a22", { summary: { title: "<script>alert(1)</script>", fields: [], source: "generic" }, sentence: { agent: { id: "ag1", name: "Bot" }, action: "<script>alert(1)</script>" } }) }));
    expect(await screen.findByText("<script>alert(1)</script>")).toBeInTheDocument();
    expect(document.querySelector("script")).toBeNull();
    act(() => FakeES.last.emit("approval", { event: "decided", approval: mk("a1", { status: "approved" }) }));
    await waitFor(() => expect(screen.queryByText("Send a1")).not.toBeInTheDocument());
    act(() => FakeES.last.emit("approval", { event: "created", approval: mk("zz", { workspace_id: "other" }) }));
    expect(screen.queryByText("Send zz")).not.toBeInTheDocument();
  });

  it("shows already-decided on 409", async () => {
    routes["GET /v1/workspaces/w1/approvals"] = () => json(200, { items: [mk("a1")], next_cursor: null });
    routes["POST /v1/approvals/a1/decision"] = () => json(409, { error: { code: "already_decided", message: "x" } });
    show();
    fireEvent.click(await screen.findByRole("button", { name: "Allow once" }));
    expect(await screen.findByText(/already decided by someone else/i)).toBeInTheDocument();
  });

  it("reads as a sentence with the app and the account, and offers three answers where Always allow is possible", async () => {
    const q = mk("a1", {
      sentence: { agent: { id: "ag1", name: "Daneel" }, action: "comment on an issue", app: { app_id: "linear", name: "Linear" }, account: { ref: { type: "connection", id: "c1" }, name: "Bob's Linear" } },
      can_always_allow: true,
      asked_by: { kind: "access", agent_id: "ag1", connection_id: "c1", tool_id: "comment" },
    });
    routes["GET /v1/workspaces/w1/approvals"] = () => json(200, { items: [q], next_cursor: null });
    show();
    const heading = await screen.findByText("comment on an issue");
    expect(heading.closest("p")?.textContent).toBe("Daneel wants to comment on an issue in Linear");
    expect(screen.getByText("Bob's Linear")).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Allow once" })).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Block" })).toBeInTheDocument();
    routes["POST /v1/approvals/a1/decision"] = () =>
      json(200, { ...q, status: "approved", always_applied: { tool: { id: "comment", name: "Comment on an issue" }, also_approved: 2 } });
    fireEvent.click(screen.getByRole("button", { name: "Always allow" }));
    await waitFor(() => expect(calls.find((c) => c.key === "POST /v1/approvals/a1/decision")?.body).toEqual({ decision: "approve", always: true }));
    const note = await screen.findByTestId("always-allowed");
    expect(note.textContent).toContain("Daneel will no longer ask before it wants to comment on an issue in Linear.");
    expect(note.textContent).toContain("2 other waiting requests of the same kind went ahead too.");
    expect(within(note).getByRole("link").getAttribute("href")).toContain("/agents/bot?tab=access");
  });

  it("a question asked by a rule names the rule and offers no Always allow", async () => {
    const q = mk("a1", { asked_by: { kind: "rule", rule_id: "r1", rule_name: "Ask on status.example.org", scope: "workspace" }, can_always_allow: false });
    routes["GET /v1/workspaces/w1/approvals"] = () => json(200, { items: [q], next_cursor: null });
    show();
    expect(await screen.findByTestId("asked-by-rule")).toHaveTextContent("Asked by the rule Ask on status.example.org");
    expect(screen.queryByRole("button", { name: "Always allow" })).toBeNull();
    expect(screen.getByRole("button", { name: "Allow once" })).toBeInTheDocument();
  });

  it("(P5-TOOLASK) a question held by the app's own default says the app asks, names no rule and offers no Always allow", async () => {
    const q = mk("a1", { asked_by: { kind: "package", app_id: "caldav", tool_id: "send_scheduling_message" }, can_always_allow: false });
    routes["GET /v1/workspaces/w1/approvals"] = () => json(200, { items: [q], next_cursor: null });
    show();
    expect(await screen.findByTestId("asked-by-package")).toHaveTextContent("This app asks before this action.");
    expect(screen.queryByTestId("asked-by-rule")).toBeNull();
    expect(screen.queryByRole("button", { name: "Always allow" })).toBeNull();
    expect(screen.getByRole("button", { name: "Allow once" })).toBeInTheDocument();
  });

  it("an empty list says nothing is waiting, in the words of the page", async () => {
    routes["GET /v1/workspaces/w1/approvals"] = () => json(200, { items: [], next_cursor: null });
    show();
    expect(await screen.findByRole("heading", { name: "Nothing is waiting for you." })).toBeInTheDocument();
    expect(screen.getByText("When one of your agents needs a yes from you, it shows up here and in your notices.")).toBeInTheDocument();
    // (workspace-11) "Nothing is waiting for you." once, not twice; an example card shows what a question looks like.
    expect(screen.queryByTestId("approvals-sentence")).toBeNull();
    // (P5-LAYOUT-4, D-441) The example is a closed fold: no button is visible until it is opened, and it is never amber.
    const example = screen.getByTestId("approval-example");
    expect(example.tagName).toBe("DETAILS");
    expect(example).not.toHaveAttribute("open");
    expect(within(example).getByText("What an approval looks like")).toBeVisible();
    expect(within(example).getByRole("button", { name: "Block" })).not.toBeVisible();
    expect(screen.queryByText(/Example · this is what/)).toBeNull();
    fireEvent.click(within(example).getByText("What an approval looks like"));
    expect(example).toHaveAttribute("open");
    expect(within(example).getByText(/This is what .* asks before it changes something\. Try the buttons: nothing is sent\./)).toBeVisible();
    expect(within(example).getByRole("button", { name: "Block" })).toBeVisible();
    const card = within(example).getByRole("region", { name: "Example approval" }).querySelector("div");
    expect(card?.className).toContain("border-line");
    expect(card?.className).not.toContain("pending-line");
    fireEvent.click(within(example).getByRole("button", { name: "Block" }));
    expect(screen.getByTestId("example-says")).toHaveTextContent("is told no, and carries on without it.");
    fireEvent.click(within(example).getByRole("button", { name: "Always allow" }));
    expect(screen.getByTestId("example-says")).toHaveTextContent("without asking from now on. You can undo it in Apps & accounts.");
    fireEvent.click(within(example).getByRole("button", { name: "Allow once" }));
    expect(screen.getByTestId("example-says")).toHaveTextContent("does it this time, and asks again next time.");
    // The sample calls nothing.
    expect(calls.filter((c) => c.key.startsWith("POST"))).toEqual([]);
    fireEvent.click(screen.getByRole("tab", { name: "History" }));
    expect(await screen.findByText("No questions have been answered yet.")).toBeInTheDocument();
  });

  it("with something waiting, neither the example fold nor its sample is on the page", async () => {
    routes["GET /v1/workspaces/w1/approvals"] = () => json(200, { items: [mk("a1")], next_cursor: null });
    show();
    await screen.findByRole("button", { name: "Allow once" });
    expect(screen.queryByTestId("approval-example")).toBeNull();
    expect(screen.queryByText("What an approval looks like")).toBeNull();
  });

  const batch = { id: "b1", label: "Send emails", total: 3 };
  const batchSent = () => calls.filter((c) => c.key === "POST /v1/approvals/batches/b1/decision").map((c) => c.body);

  // (FIX-331, D-555)
  it("allowing a batch names the requests on the page, and the number on the button follows them", async () => {
    routes["GET /v1/workspaces/w1/approvals"] = () =>
      json(200, { items: [mk("a1", { batch }), mk("a22", { batch })], next_cursor: null });
    routes["POST /v1/approvals/batches/b1/decision"] = () => json(200, { decided: 3, not_decided: [] });
    show();
    await screen.findByRole("button", { name: "Allow all 2 once" });
    // A third member arrives while the page is open: listed and counted before it can be allowed.
    act(() => FakeES.last.emit("approval", { event: "created", approval: mk("a333", { batch }) }));
    const button = await screen.findByRole("button", { name: "Allow all 3 once" });
    expect(screen.getByText("Send a333")).toBeInTheDocument();
    fireEvent.click(button);
    await waitFor(() => expect(batchSent()).toEqual([{ agent_id: "ag1", decision: "approve", ids: ["a1", "a22", "a333"] }]));
  });

  it("a list cut short allows only the requests it shows; Block all names none", async () => {
    // The server keeps offering a next page: the list stops at its ceiling and says so.
    let page = 0;
    routes["GET /v1/workspaces/w1/approvals"] = () => {
      page += 1;
      // Each read of the list is ten pages; the first holds the one request.
      return json(200, { items: page % 10 === 1 ? [mk("a1", { batch })] : [], next_cursor: `p${page}` });
    };
    routes["POST /v1/approvals/batches/b1/decision"] = () => json(200, { decided: 0, not_decided: ["a1"] });
    show();
    fireEvent.click(await screen.findByRole("button", { name: "Allow all 1 once" }));
    expect(screen.getByText(/More pending approvals exist than are shown here/)).toBeInTheDocument();
    expect(await screen.findByText("1 request was no longer waiting for you, so nothing changed for it.")).toBeInTheDocument();
    fireEvent.click(screen.getByRole("button", { name: "Block all" }));
    await waitFor(() =>
      expect(batchSent()).toEqual([
        { agent_id: "ag1", decision: "approve", ids: ["a1"] },
        { agent_id: "ag1", decision: "deny" },
      ]),
    );
  });

  it("Always allow names the agent's other requests on the page", async () => {
    routes["GET /v1/workspaces/w1/approvals"] = () =>
      json(200, { items: [mk("a1", { can_always_allow: true }), mk("a22"), mk("a333", { agent: { id: "ag2", handle: "two", name: "Two" } })], next_cursor: null });
    routes["POST /v1/approvals/a1/decision"] = () => json(200, mk("a1", { status: "approved" }));
    show();
    fireEvent.click(await screen.findByRole("button", { name: "Always allow" }));
    // (P6-GL2-4B) The other waiting requests it would also approve are listed, each with its title, before it is confirmed.
    const dlg = await screen.findByRole("dialog");
    expect(within(within(dlg).getByRole("list", { name: "Also approved" })).getAllByRole("listitem").map((li) => li.textContent)).toEqual(["Send a22"]);
    expect(calls.find((c) => c.key === "POST /v1/approvals/a1/decision")).toBeUndefined();
    fireEvent.click(within(dlg).getByRole("button", { name: "Always allow" }));
    await waitFor(() =>
      expect(calls.find((c) => c.key === "POST /v1/approvals/a1/decision")?.body).toEqual({ decision: "approve", always: true, also_ids: ["a22"] }),
    );
  });

  it("(P6-GL2-4B, C-1265) Always allow names the tool and what it covers; the answer says what is no longer asked", async () => {
    const q = mk("a1", {
      can_always_allow: true,
      always_allow: { tool: { id: "comment", name: "Comment" }, covers: "comments, discussions and replies on issues, merge requests and commits" },
      asked_by: { kind: "access", agent_id: "ag1", connection_id: "c1", tool_id: "comment" },
    });
    routes["GET /v1/workspaces/w1/approvals"] = () => json(200, { items: [q], next_cursor: null });
    routes["POST /v1/approvals/a1/decision"] = () =>
      json(200, { ...q, status: "approved", always_applied: { tool: { id: "comment", name: "Comment" }, also_approved: 0, covers: "comments, discussions and replies on issues, merge requests and commits" } });
    show();
    expect(await screen.findByTestId("always-covers")).toHaveTextContent("Comments, discussions and replies on issues, merge requests and commits.");
    fireEvent.click(screen.getByRole("button", { name: "Always allow: Comment" }));
    const note = await screen.findByTestId("always-allowed");
    expect(note.textContent).toContain("Bot will no longer ask before: comments, discussions and replies on issues, merge requests and commits.");
  });

  it("(P6-GL2-4B) a tool that always asks says so where Always allow would be, and offers Allow once and Block only", async () => {
    const q = mk("a1", { can_always_allow: false, asked_by: { kind: "access", agent_id: "ag1", connection_id: "c1", tool_id: "x", always: true } });
    routes["GET /v1/workspaces/w1/approvals"] = () => json(200, { items: [q], next_cursor: null });
    show();
    expect(await screen.findByTestId("always-asks")).toHaveTextContent("This app always asks before this action.");
    expect(screen.queryByRole("button", { name: /Always allow/ })).toBeNull();
    expect(screen.queryByRole("button", { name: /Answer later/ })).toBeNull();
    expect(screen.getByRole("button", { name: "Allow once" })).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Block" })).toBeInTheDocument();
  });

  it("(P6-GL2-4B, C-1264) the history reads an old row as its tool, or shows the stored id under Technical details", async () => {
    const done = (id: string, over: Record<string, unknown>) => mk(id, { status: "approved", decided_at: "2026-01-02T00:00:00Z", ...over });
    routes["GET /v1/workspaces/w1/approvals"] = () =>
      json(200, { items: [done("h1", { tool_id: "old_comment", tool: { id: "comment", name: "Comment" } }), done("h2", { tool_id: "gone_tool" })], next_cursor: null });
    // Technical details are for Set up altitude and above (Show more controls on).
    show(true);
    fireEvent.click(await screen.findByRole("tab", { name: "History" }));
    expect(await screen.findByText("Comment")).toBeInTheDocument();
    const table = screen.getByRole("table", { name: "Approval history" });
    expect(table.textContent).toContain("Stored as gone_tool");
    expect(table.textContent).not.toContain("old_comment");
    expect(table.textContent).not.toMatch(/unknown/i);
  });

  it("(P6-GL2-4B) an answer without always_allow, covers or asked_by.always reads as before", async () => {
    routes["GET /v1/workspaces/w1/approvals"] = () => json(200, { items: [mk("a1", { can_always_allow: true })], next_cursor: null });
    show();
    expect(await screen.findByRole("button", { name: "Always allow" })).toBeInTheDocument();
    expect(screen.queryByTestId("always-covers")).toBeNull();
    expect(screen.queryByTestId("always-asks")).toBeNull();
  });
});
