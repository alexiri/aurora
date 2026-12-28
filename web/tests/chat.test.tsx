import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import { describe, expect, it, vi } from "vitest";

import { ApprovalCard } from "@/components/chat/approval-card";
import type { TranscriptEvent } from "@/lib/api/conversations";
import {
  activeTurnId,
  applyEvent,
  applyEvents,
  classifySend,
  emptyTranscript,
  errorCopy,
  followupSignal,
  loadHistory,
  sendNowFailures,
} from "@/lib/chat/transcript";

const ev = (seq: number | null, type: string, payload: Record<string, unknown>): TranscriptEvent => ({
  seq, type, ts: "2026-01-01T00:00:00Z", payload,
});

describe("transcript reducer", () => {
  it("dedupes by seq and orders", () => {
    const s = applyEvents(emptyTranscript, [ev(2, "turn.started", { turn_id: "t" }), ev(1, "turn.queued", { turn_id: "t" }), ev(2, "turn.started", { turn_id: "t" })]);
    expect(s.events.map((e) => e.seq)).toEqual([1, 2]);
    expect(s.lastSeq).toBe(2);
  });
  it("accumulates deltas and discards them when durable text arrives", () => {
    let s = applyEvent(emptyTranscript, ev(null, "text.delta", { turn_id: "t", message_id: "m", delta: "Hel" }));
    s = applyEvent(s, ev(null, "text.delta", { turn_id: "t", message_id: "m", delta: "lo" }));
    expect(s.deltas.m.text).toBe("Hello");
    s = applyEvent(s, ev(5, "text", { turn_id: "t", message_id: "m", text: "Hello!" }));
    expect(s.deltas).toEqual({});
  });
  it("clears activity and deltas on turn.finished", () => {
    let s = applyEvent(emptyTranscript, ev(null, "activity", { turn_id: "t", line: "working" }));
    s = applyEvent(s, ev(null, "text.delta", { turn_id: "t", message_id: "m", delta: "x" }));
    s = applyEvent(s, ev(3, "turn.finished", { turn_id: "t", status: "done" }));
    expect(s.activity).toEqual({});
    expect(s.deltas).toEqual({});
  });
  it("ignores unknown types without losing seq", () => {
    const s = applyEvent(emptyTranscript, ev(null, "mystery", {}));
    expect(s).toBe(emptyTranscript);
    expect(applyEvent(emptyTranscript, ev(4, "mystery", {})).lastSeq).toBe(4);
  });
  it("tracks the active turn", () => {
    let s = applyEvent(emptyTranscript, ev(1, "turn.queued", { turn_id: "t" }));
    expect(activeTurnId(s)).toBe("t");
    s = applyEvent(s, ev(2, "turn.finished", { turn_id: "t", status: "done" }));
    expect(activeTurnId(s)).toBeNull();
  });
  it("a follow-up never leaves a turn open (FIX-364)", () => {
    // Promoted: the follow-up `f` becomes the new turn `t2` (its own queued/finished); `f` itself never finishes.
    let s = applyEvents(emptyTranscript, [
      ev(1, "turn.queued", { turn_id: "t" }),
      ev(2, "turn.started", { turn_id: "t" }),
      ev(3, "turn.queued", { turn_id: "f", followup_of: "t" }),
    ]);
    expect(activeTurnId(s)).toBe("t");
    s = applyEvent(s, ev(4, "turn.finished", { turn_id: "t", status: "done" }));
    expect(activeTurnId(s)).toBeNull();
    s = applyEvent(s, ev(5, "turn.queued", { turn_id: "t2", promoted_from: "f" }));
    expect(activeTurnId(s)).toBe("t2");
    s = applyEvent(s, ev(6, "turn.finished", { turn_id: "t2", status: "done" }));
    expect(activeTurnId(s)).toBeNull();
    // Joined into the running turn, or cancelled: no turn of its own either.
    s = applyEvents(s, [
      ev(7, "turn.queued", { turn_id: "t3" }),
      ev(8, "turn.queued", { turn_id: "g", followup_of: "t3" }),
      ev(9, "message.joined", { turn_id: "t3", followup_id: "g" }),
      ev(10, "turn.queued", { turn_id: "h", followup_of: "t3" }),
      ev(11, "followup.cancelled", { followup_id: "h" }),
      ev(12, "turn.finished", { turn_id: "t3", status: "done" }),
    ]);
    expect(activeTurnId(s)).toBeNull();
  });
});

describe("resume", () => {
  it("pages history until last_seq and returns the seq to stream from", async () => {
    const pages = [
      { items: [ev(1, "turn.queued", { turn_id: "t" }), ev(2, "turn.started", { turn_id: "t" })], last_seq: 3 },
      { items: [ev(3, "text", { turn_id: "t", message_id: "m", text: "hi" })], last_seq: 3 },
    ];
    const calls: number[] = [];
    const s = await loadHistory(async (after) => {
      calls.push(after);
      return pages.shift()!;
    });
    expect(calls).toEqual([0, 2]);
    expect(s.lastSeq).toBe(3);
  });
});

describe("composer", () => {
  it("classifies turn vs follow-up", () => {
    const turn = { id: "t1" } as never;
    const followup = { id: "f1", parent_turn_id: "t0", status: "joining", text: "x", created_at: "" } as never;
    expect(classifySend({ turn, followup: null })).toEqual({ kind: "turn", turnId: "t1" });
    expect(classifySend({ turn: null, followup }).kind).toBe("followup");
  });
  // (FIX-225) The queued rows come from the server; the transcript only says when to read them again.
  it("signals a refetch of the queued rows on the events that change them, and on no others", () => {
    expect(followupSignal(emptyTranscript)).toBe(0);
    let s = applyEvents(emptyTranscript, [ev(1, "turn.queued", { turn_id: "t" }), ev(2, "turn.started", { turn_id: "t" }), ev(3, "text", { turn_id: "t" })]);
    expect(followupSignal(s)).toBe(0);
    s = applyEvent(s, ev(4, "turn.queued", { turn_id: "f", followup_of: "t" }));
    expect(followupSignal(s)).toBe(4);
    for (const [seq, type] of [
      [5, "followup.steer_requested"],
      [6, "followup.steer_failed"],
      [7, "followup.edited"],
      [8, "followup.cancelled"],
      [9, "message.joined"],
      [10, "turn.send_now_failed"],
      [11, "turn.finished"],
    ] as const) {
      s = applyEvent(s, ev(seq, type, { turn_id: "t" }));
      expect(followupSignal(s), type).toBe(seq);
    }
    s = applyEvent(s, ev(12, "text", { turn_id: "t" }));
    expect(followupSignal(s)).toBe(11);
  });
  it("remembers the latest failed send-now per turn", () => {
    let s = applyEvent(emptyTranscript, ev(1, "turn.send_now_failed", { turn_id: "t", outcome: "nothing_running" }));
    s = applyEvent(s, ev(2, "turn.send_now_failed", { turn_id: "u", outcome: "unsupported" }));
    s = applyEvent(s, ev(3, "turn.send_now_failed", { turn_id: "t", outcome: "unsupported" }));
    s = applyEvent(s, ev(4, "turn.send_now_failed", { turn_id: "v", outcome: "weird" }));
    expect(Object.fromEntries(sendNowFailures(s))).toEqual({ t: "unsupported", u: "unsupported" });
  });
});

describe("error mapping", () => {
  it("maps known codes with link and falls back for unknown", () => {
    expect(errorCopy("no_model_key").link?.path).toBe("credentials");
    expect(errorCopy("weird").message).toMatch(/Something went wrong/);
    expect(errorCopy(null).link).toBeUndefined();
  });
});

describe("ApprovalCard", () => {
  it("posts the decision", async () => {
    const fn = vi.fn(async (r: Request) =>
      new Response(JSON.stringify(r.url.endsWith("/v1/workspaces/w1") ? { my_role: "approver" } : {}), {
        status: 200,
        headers: { "content-type": "application/json" },
      }),
    );
    vi.stubGlobal("fetch", fn);
    const pending = ev(1, "approval.pending", { approval_id: "ap1", summary: "Call example.com" });
    const state = applyEvent(emptyTranscript, pending);
    render(
      <QueryClientProvider client={new QueryClient()}>
        <ApprovalCard ev={pending} state={state} wsId="w1" />
      </QueryClientProvider>,
    );
    fireEvent.click(await screen.findByRole("button", { name: "Allow once" }));
    await waitFor(() => expect(fn.mock.calls.some((c) => c[0].url.includes("/decision"))).toBe(true));
    const req = fn.mock.calls.find((c) => c[0].url.includes("/decision")) as unknown as [Request];
    expect(req[0].url).toContain("/v1/approvals/ap1/decision");
    expect(await req[0].clone().json()).toEqual({ decision: "approve" });
  });
  // (RFE-012) The card before the pending list has loaded, which an emergency reader sees for good.
  it.each([
    ["a plain member", "member"],
    ["a person with no role in the workspace", null],
  ])("shows %s a read-only card (RFE-012)", async (_who, role) => {
    const fn = vi.fn(async () =>
      new Response(JSON.stringify({ my_role: role }), { status: 200, headers: { "content-type": "application/json" } }),
    );
    vi.stubGlobal("fetch", fn);
    const pending = ev(1, "approval.pending", { approval_id: "ap1", summary: "Call example.com" });
    const state = applyEvent(emptyTranscript, pending);
    const qc = new QueryClient();
    render(
      <QueryClientProvider client={qc}>
        <ApprovalCard ev={pending} state={state} wsId="w1" />
      </QueryClientProvider>,
    );
    await waitFor(() => expect(fn).toHaveBeenCalled());
    await waitFor(() => expect(qc.isFetching()).toBe(0));
    expect(screen.getByText("Waiting for an approver")).toBeTruthy();
    expect(screen.queryByRole("button", { name: "Allow once" })).toBeNull();
    expect(screen.queryByRole("button", { name: "Block" })).toBeNull();
  });
  it("shows the decided state without buttons", () => {
    const pending = ev(1, "approval.pending", { approval_id: "ap1", summary: "s" });
    const state = applyEvents(emptyTranscript, [pending, ev(2, "approval.decided", { approval_id: "ap1", decision: "deny", decided_by_label: "Ann" })]);
    render(
      <QueryClientProvider client={new QueryClient()}>
        <ApprovalCard ev={pending} state={state} wsId="w1" />
      </QueryClientProvider>,
    );
    expect(screen.queryByRole("button", { name: "Allow once" })).toBeNull();
    expect(screen.getByText(/Denied by Ann/)).toBeTruthy();
  });
});
