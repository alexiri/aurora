import { fireEvent, screen } from "@testing-library/react";
import { beforeEach, describe, expect, it, vi } from "vitest";

import { ToolCallGroup } from "@/components/chat/tool-call-group";
import type { ToolCall } from "@/lib/chat/layout";
import { applyEvent, emptyTranscript } from "@/lib/chat/transcript";

import { err, json, mockFetch } from "./support/api";
import { wrap } from "./support/render";

// (P6-DETAILS) A tool call opens to its full input and output. The list carries no bodies; a body is loaded
// when its call is opened. A call with nothing stored, and a reader who may not read details, get no control.

const CALL: ToolCall = {
  callId: "k1",
  name: "Bash",
  summary: "ls -la",
  ok: true,
  result: "total 3",
  durationMs: 1200,
  decision: "TOOL",
};

const item = (id: string, part: string, extra: Record<string, unknown> = {}) => ({
  id,
  turn_id: "t1",
  n: id === "d1" ? 1 : 2,
  part,
  call_id: "k1",
  parent_call_id: null,
  name: part === "tool_input" ? "Bash" : null,
  ok: part === "tool_output" ? true : null,
  preview: "",
  size: 10,
  cut: null,
  children: 0,
  at: "2026-12-01T10:00:00Z",
  ...extra,
});

const page = (items: unknown[], flags: Record<string, boolean> = {}) =>
  json(200, { items, next_after: items.length, capped: false, removed: false, withheld: false, ...flags });

const LIST = "GET /v1/conversations/c1/turns/t1/details";
const LONG = Array.from({ length: 30 }, (_, i) => `line ${i + 1}`).join("\n");

function serve(list: () => Response) {
  return mockFetch({
    [LIST]: list,
    [`${LIST}/d1`]: () => json(200, { ...item("d1", "tool_input"), body: "ls -la <b>/tmp</b>" }),
    [`${LIST}/d2`]: () => json(200, { ...item("d2", "tool_output", { cut: 4096 }), body: LONG }),
  });
}

const group = (running = true) => <ToolCallGroup calls={[CALL]} running={running} convId="c1" turnId="t1" />;

const paths = (fn: ReturnType<typeof mockFetch>) => fn.mock.calls.map(([r]) => new URL((r as Request).url, "http://x").pathname);

beforeEach(() => {
  vi.unstubAllGlobals();
});

describe("a tool call's details (P6-DETAILS)", () => {
  it("opens to the whole input and output, loading the bodies only then", async () => {
    const writeText = vi.fn(async () => undefined);
    Object.defineProperty(navigator, "clipboard", { configurable: true, value: { writeText } });
    const fn = serve(() => page([item("d1", "tool_input"), item("d2", "tool_output", { cut: 4096 })]));
    wrap(group());

    const button = await screen.findByRole("button", { name: "Show input and output: ls -la" });
    expect(button).toHaveAttribute("aria-expanded", "false");
    expect(paths(fn).some((p) => p.endsWith("/d1"))).toBe(false);

    fireEvent.click(button);
    expect(screen.getByRole("button", { name: "Hide input and output: ls -la" })).toHaveAttribute("aria-expanded", "true");

    // Plain text: what looks like markup stays text.
    const input = await screen.findByRole("region", { name: "Input" });
    expect(input).toHaveTextContent("ls -la <b>/tmp</b>");
    expect(input.querySelector("b")).toBeNull();

    const output = await screen.findByRole("region", { name: "Output" });
    expect(output).toHaveTextContent("line 20");
    expect(output).not.toHaveTextContent("line 21");
    fireEvent.click(screen.getByRole("button", { name: "Show all 30 lines" }));
    expect(output).toHaveTextContent("line 30");
    expect(screen.getByText("4 KB left out of the middle.")).toBeInTheDocument();

    fireEvent.click(screen.getByRole("button", { name: "Copy output" }));
    expect(writeText).toHaveBeenCalledWith(LONG);
  });

  it("says there is no output while the call has none", async () => {
    serve(() => page([item("d1", "tool_input")]));
    wrap(group());
    fireEvent.click(await screen.findByRole("button", { name: "Show input and output: ls -la" }));
    expect(screen.getByText("No output yet.")).toBeInTheDocument();
  });

  it.each([
    ["nothing is stored", () => page([])],
    ["the reader may not read details", () => err(403, "details_emergency")],
  ])("has no control when %s", async (_why, list) => {
    const fn = serve(list);
    wrap(group());
    await vi.waitFor(() => expect(paths(fn)).toHaveLength(1));
    await new Promise((r) => setTimeout(r, 20));
    expect(screen.queryByRole("button", { name: /input and output/ })).toBeNull();
    expect(screen.queryByText(/details/i)).toBeNull();
  });

  it.each([
    ["removed", "The details of this turn were removed by a redaction."],
    ["withheld", "No details from here on: the agent read a private chat in this conversation."],
    ["capped", "This turn reached the limit for details; the rest was not kept."],
  ])("says when details are %s", async (flag, sentence) => {
    serve(() => page([], { [flag]: true }));
    wrap(group());
    expect(await screen.findByText(sentence)).toBeInTheDocument();
  });

  it("asks for nothing while the group is folded", async () => {
    const fn = serve(() => page([]));
    wrap(group(false));
    await new Promise((r) => setTimeout(r, 20));
    expect(fn).not.toHaveBeenCalled();
  });

  it("counts the stream's details.changed for the turn", () => {
    const ping = { type: "details.changed", payload: { turn_id: "t1" } };
    const once = applyEvent(emptyTranscript, ping as never);
    const twice = applyEvent(once, ping as never);
    expect(once.details?.t1).toBe(1);
    expect(twice.details?.t1).toBe(2);
    expect(twice.events ?? []).toEqual(emptyTranscript.events ?? []);
  });
});
