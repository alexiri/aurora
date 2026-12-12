import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { cleanup, render, screen } from "@testing-library/react";
import { afterEach, describe, expect, it } from "vitest";

import { TranscriptView } from "@/components/chat/transcript-view";
import type { TranscriptEvent } from "@/lib/api/conversations";
import { pendingFirstSuccesses } from "@/lib/chat/first-success";
import { applyEvent, applyEvents, emptyTranscript } from "@/lib/chat/transcript";

// FIX-378 (D-599, C-1280): the agent's in-between messages are kept, in order, quieter than the answer.

afterEach(cleanup);

const ev = (seq: number | null, type: string, payload: Record<string, unknown>): TranscriptEvent => ({
  seq,
  type,
  ts: "2026-12-12T10:00:00Z",
  payload,
});

const turn = [
  ev(1, "turn.queued", { turn_id: "t", speaker_label: "Ann", text: "go" }),
  ev(2, "text", { turn_id: "t", message_id: "m1", text: "I will look at the log first.", interim: true }),
  ev(3, "tool.started", { turn_id: "t", call_id: "c1", name: "Bash", summary: "tail" }),
  ev(4, "tool.finished", { turn_id: "t", call_id: "c1", ok: true }),
  ev(5, "text", { turn_id: "t", message_id: "m2", text: "Which one do you want?" }),
  ev(6, "turn.finished", { turn_id: "t", status: "done" }),
];

describe("interim text in the reducer", () => {
  it("replaces the streamed text by message id and keeps the durable text across turn.finished", () => {
    let s = applyEvent(emptyTranscript, ev(null, "text.delta", { turn_id: "t", message_id: "m1", delta: "I will look" }));
    expect(s.deltas.m1.text).toBe("I will look");
    s = applyEvent(s, ev(2, "text", { turn_id: "t", message_id: "m1", text: "I will look at the log first.", interim: true }));
    expect(s.deltas).toEqual({});
    s = applyEvent(s, ev(3, "turn.finished", { turn_id: "t", status: "done" }));
    expect(s.events.filter((e) => e.type === "text").map((e) => e.payload.text)).toEqual(["I will look at the log first."]);
  });
});

describe("interim text in the transcript view", () => {
  it("shows it in order between the tool steps, quieter than the answer", () => {
    const state = applyEvents(emptyTranscript, turn);
    const { container } = render(
      <QueryClientProvider client={new QueryClient()}>
        <TranscriptView state={state} wsId="w" base="/b" convId="c" />
      </QueryClientProvider>,
    );
    const interim = screen.getByTestId("interim-message");
    expect(interim.textContent).toContain("I will look at the log first.");
    const answer = screen.getByText("Which one do you want?");
    // In order: the interim line, the tool group, then the answer.
    const all = Array.from(container.querySelectorAll("[data-testid='interim-message'], details, p"));
    const at = (n: Element) => all.findIndex((x) => x === n || x.contains(n));
    expect(at(interim)).toBeLessThan(at(answer));
    // Quieter: no answer bubble, smaller muted text.
    const quiet = interim.querySelector(".border-l-2");
    expect(quiet).not.toBeNull();
    expect(quiet!.className).not.toContain("bg-subtle");
    expect(quiet!.className).toContain("text-xs");
    expect(quiet!.className).toContain("text-ink-2");
    // The answer keeps its bubble.
    expect(answer.closest(".bg-subtle")).not.toBeNull();
    expect(screen.getAllByTestId("interim-message")).toHaveLength(1);
  });
});

describe("what counts as the agent answering", () => {
  it("does not count a turn whose only text is interim", () => {
    const only = turn.filter((e) => e.seq !== 5).map((e) => e);
    const now = new Date("2026-12-12T10:05:00Z");
    expect(pendingFirstSuccesses(only, [], null, now).map((x) => x.key)).not.toContain("first-answer");
    expect(pendingFirstSuccesses(turn, [], null, now).map((x) => x.key)).toContain("first-answer");
  });
});
