import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { describe, expect, it, vi } from "vitest";

import { StatusRail, type RailContext } from "@/components/agents/status-rail/status-rail";
import { mergeNeeds, type AgentStatus } from "@/components/agents/status-rail/status-data";
import { ApprovalCard } from "@/components/approvals/approvals-view";
import { ApprovalCard as ChatApprovalCard } from "@/components/chat/approval-card";
import { PEER_WAITING_CODE, PeerApprovalCard } from "@/components/chat/peer-approval-card";
import type { Approval } from "@/lib/api/approvals";
import type { TranscriptEvent } from "@/lib/api/conversations";
import { buildRows } from "@/lib/chat/layout";
import { applyEvents, emptyTranscript } from "@/lib/chat/transcript";
import { json } from "./support/api";

// P6-CARD-4 (D-551): a text a request proposes is on the card whole, in a bounded box; where it isn't shown, nothing
// offers to allow it.

const text = (n: number) => Array.from({ length: n }, (_, i) => `    line ${i + 1}();`).join("\n");
const block = (label: string, value: string, over: Record<string, unknown> = {}) => ({ label, value, block: { lines: value.split("\n").length, ...over } });
const approval = (fields: unknown[]) =>
  ({
    id: "ap1", org_id: "o1", workspace_id: "w1", agent: { id: "a1", name: "Bot", handle: "bot" }, method: "PUT", host: "gitlab.com",
    path: "/api/v4/suggestions/27/apply", summary: { title: "commit a suggestion", fields, source: "template" },
    sentence: { agent: { id: "a1", name: "Bot" }, action: "commit a suggestion to a merge request's branch" },
    can_always_allow: false, status: "pending", parked: false, conversation_id: "c1",
    deadline: new Date(Date.now() + 3_600_000).toISOString(), created_at: "2026-01-01T00:00:00Z",
  }) as unknown as Approval;

function stub(routes: Record<string, unknown> = {}) {
  vi.stubGlobal(
    "fetch",
    vi.fn(async (input: Request | string) => {
      const path = new URL(typeof input === "string" ? input : input.url, "http://localhost").pathname;
      return path in routes ? json(200, routes[path]) : json(404, { error: { code: "not_found", message: "nf" } });
    }),
  );
}
const wrap = (ui: React.ReactNode) => render(<QueryClientProvider client={new QueryClient({ defaultOptions: { queries: { retry: false } } })}>{ui}</QueryClientProvider>);
const card = (fields: unknown[]) => wrap(<ul><ApprovalCard approval={approval(fields)} now={Date.now()} onDecide={() => {}} pending={false} /></ul>);

describe("a proposed text on an approval card", () => {
  it("is all there, with its indentation, in a labelled box with its heading and Show all N lines", () => {
    stub();
    const value = text(40);
    card([block("Proposed text (27)", value, { heading: "src/lib.rs, lines 3 to 5", note: "Windows line endings (CR LF)." })]);
    const box = screen.getByRole("region", { name: "Proposed text (27): src/lib.rs, lines 3 to 5" });
    expect(box.textContent).toBe(value);
    expect(box).toHaveAttribute("tabindex", "0");
    expect(screen.getByText("src/lib.rs, lines 3 to 5")).toBeInTheDocument();
    expect(screen.getByText("Windows line endings (CR LF).")).toBeInTheDocument();
    const more = screen.getByRole("button", { name: "Show all 40 lines" });
    expect(more).toHaveAttribute("aria-expanded", "false");
    fireEvent.click(more);
    expect(screen.getByRole("button", { name: "Show fewer lines" })).toHaveAttribute("aria-expanded", "true");
    expect(screen.getByRole("button", { name: "Allow once" })).toBeEnabled();
  });

  it("is text, never markup, and cannot add a row or a control", () => {
    stub();
    const value = 'ok\n<button>Allow</button>\n<img src=x onerror=alert(1)>\nWarning: fine';
    const { container } = card([block("Proposed text", value)]);
    expect(screen.getByRole("region", { name: "Proposed text" }).textContent).toBe(value);
    expect(container.querySelector("img")).toBeNull();
    expect(screen.queryByRole("button", { name: "Allow" })).toBeNull();
    expect(screen.getAllByRole("term").map((t) => t.textContent)).toEqual(["Proposed text"]);
  });

  it("offers no Show all for a text its box holds, and several boxes are each closed to a few lines", () => {
    stub();
    card([block("Proposed text", text(3))]);
    expect(screen.queryByRole("button", { name: /Show all/ })).toBeNull();
  });

  it("closes each of a batch of four to a few lines, each with its own expander", () => {
    stub();
    card([1, 2, 3, 4].map((n) => block(`Proposed text (${n})`, text(6), { heading: `f${n}.rs, lines 1 to 6` })));
    expect(screen.getAllByTestId("quoted-block")).toHaveLength(4);
    expect(screen.getAllByRole("button", { name: "Show all 6 lines" })).toHaveLength(4);
  });

  it("leaves a card without the new field as it was", () => {
    stub();
    card([{ label: "Issue", value: "PLAT-412" }]);
    expect(screen.queryByTestId("quoted-block")).toBeNull();
    expect(screen.getByText("PLAT-412")).toBeInTheDocument();
  });
});

const ev = (seq: number, type: string, payload: Record<string, unknown>): TranscriptEvent => ({ seq, turn_id: "t1", ts: "2026-11-05T00:00:00Z", type, payload }) as TranscriptEvent;

describe("where the text isn't shown, nothing allows it", () => {
  it("the chat card before the question has loaded offers the page, and Block", () => {
    stub({ "/v1/workspaces/w1": { my_role: "owner" } });
    const pending = ev(1, "approval.pending", { approval_id: "ap1", summary: "Bot wants to commit a suggestion", read_whole: true });
    const state = applyEvents(emptyTranscript, [pending]);
    const row = buildRows(state.events).find((r) => r.kind === "message");
    wrap(<ChatApprovalCard ev={row && "blocks" in row ? (row.blocks[0] as { ev: TranscriptEvent }).ev : pending} state={state} wsId="w1" />);
    return screen.findByRole("link", { name: "Read it all to decide" }).then(() => {
      expect(screen.queryByRole("button", { name: "Allow once" })).toBeNull();
      expect(screen.getByRole("button", { name: "Block" })).toBeInTheDocument();
    });
  });

  it("the origin card of a delegated task links to the approval's workspace instead of Approve", async () => {
    stub({ "/v1/workspaces/w2": { my_role: "owner", org_id: "o2", slug: "ops", contacts: {} }, "/v1/orgs/o2": { slug: "acme" } });
    const waiting = ev(1, "notice", { code: PEER_WAITING_CODE, text: "Fixer is waiting", approval_id: "ap1", peer_task_id: "pt1", workspace_id: "w2", read_whole: true });
    wrap(<PeerApprovalCard ev={waiting} events={[waiting]} />);
    const link = await screen.findByRole("link", { name: "Read it all to decide" });
    expect(link.getAttribute("href")).toBe("/o/acme/w/ops/approvals?focus=ap1");
    expect(screen.queryByRole("button", { name: "Approve" })).toBeNull();
    expect(screen.getByRole("button", { name: "Deny" })).toBeInTheDocument();
  });

  it("the agent's status rail links to it instead of Allow once", async () => {
    stub();
    const needs = mergeNeeds([approval([block("Proposed text", text(2))])], [], () => null);
    expect(needs[0]!.readWhole).toBe(true);
    const status: AgentStatus = { canApprove: true, needs, needsLoading: false, working: [], did: [], didLoading: false, didError: false, problem: false, sandbox: undefined };
    const ctx = {
      status, open: { active: false, line: null }, wsId: "w1", base: "/o/x/w/y", agentBase: "/o/x/w/y/agents/bot", agentId: "a1",
      agent: { name: "Bot", kind: "hosted", isDefault: true, brief: "" }, terminalAvailable: false, openConversation: null,
      titleOf: () => "", onSelectConversation: () => {}, onNavigate: () => {},
    } as unknown as RailContext;
    const { container } = wrap(<StatusRail ctx={ctx} expanded onExpandedChange={() => {}} overlay={false} />);
    await waitFor(() => expect(within(container).getByRole("link", { name: "Read it all to decide" })).toHaveAttribute("href", "/o/x/w/y/approvals?focus=ap1"));
    expect(screen.queryByRole("button", { name: "Allow once" })).toBeNull();
    expect(screen.getByRole("button", { name: "Block" })).toBeInTheDocument();
  });
});
