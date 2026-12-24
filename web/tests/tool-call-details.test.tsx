import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { fireEvent, render, screen, within } from "@testing-library/react";
import { beforeEach, describe, expect, it, vi } from "vitest";

import { DetailsReadable, TurnThinking } from "@/components/chat/tool-call-details";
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

  it("opens a subagent's thread under its call, one level at a time", async () => {
    const row = (id: string, part: string, call: string | null, extra: Record<string, unknown> = {}) =>
      item(id, part, { call_id: call, preview: `${id} preview`, name: part === "tool_input" ? "Agent" : null, ...extra });
    const threads: Record<string, ReturnType<typeof row>[]> = {
      "": [row("d1", "tool_input", "k1", { children: 3 })],
      k1: [
        row("p1", "prompt", null),
        row("m1", "text", null),
        row("i2", "tool_input", "k2", { children: 1 }),
      ],
      k2: [row("m2", "text", null)],
    };
    const bodies: Record<string, string> = {
      d1: "{}",
      p1: "Find the *bug*",
      m1: "I found **it** ![x](https://evil.example/x.png)",
      m2: "The third says hello",
      i2: "{}",
    };
    mockFetch({
      [LIST]: (req) => page(threads[new URL(req.url, "http://x").searchParams.get("parent") ?? ""] ?? []),
      ...Object.fromEntries(Object.entries(bodies).map(([id, body]) => [`${LIST}/${id}`, () => json(200, { ...item(id, "text"), body })])),
    });
    wrap(group());
    fireEvent.click(await screen.findByRole("button", { name: "Show input and output: ls -la" }));

    const thread = await screen.findByRole("region", { name: "Subagent" });
    // The task is plain text; what the subagent wrote is Markdown without pictures.
    expect(await within(thread).findByRole("region", { name: "Task" })).toHaveTextContent("Find the *bug*");
    expect((await within(thread).findByText("it")).tagName).toBe("STRONG");
    expect(thread.querySelector("img")).toBeNull();
    fireEvent.click(within(thread).getByRole("button", { name: "Show input and output: i2 preview" }));
    expect(within(thread).getByText("running…")).toBeInTheDocument();

    fireEvent.click(within(thread).getByRole("button", { name: "Open its subagent" }));
    expect(await screen.findByText("The third says hello")).toBeInTheDocument();
    // The deeper level replaces the thread: still one indent, with a way back.
    expect(screen.getAllByRole("region", { name: "Subagent" })).toHaveLength(1);
    expect(screen.queryByRole("region", { name: "Task" })).toBeNull();
    fireEvent.click(screen.getByRole("button", { name: "Back" }));
    expect(await screen.findByRole("region", { name: "Task" })).toBeInTheDocument();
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

describe("thinking (P6-DETAILS)", () => {
  const thought = (id: string, text: string) => item(id, "thinking", { call_id: null, preview: text });

  it("sits folded before the step that followed it, and after the last step on its own", async () => {
    const rows = [thought("h1", "Look first"), item("d1", "tool_input"), thought("h2", "All read")];
    const fn = mockFetch({
      [LIST]: () => page(rows),
      [`${LIST}/h1`]: () => json(200, { ...rows[0], body: "Look **first**" }),
      [`${LIST}/h2`]: () => json(200, { ...rows[2], body: "All read" }),
    });
    const { unmount } = wrap(group());
    const summary = await screen.findByText("Thinking");
    expect(summary.closest("details")).not.toHaveAttribute("open");
    expect(paths(fn).some((p) => p.endsWith("/h1"))).toBe(false);
    fireEvent.click(summary);
    expect((await screen.findByText("first")).tagName).toBe("STRONG");
    expect(screen.queryByText("All read")).toBeNull();
    unmount();

    wrap(<TurnThinking convId="c1" turnId="t1" />);
    fireEvent.click(await screen.findByText("Thinking"));
    expect(await screen.findByText("All read")).toBeInTheDocument();
    expect(screen.queryByText("first")).toBeNull();
  });

  it("folds a run of blocks into one row: before a step, after the last one, and what still streams (FIX-394)", async () => {
    const rows = [
      thought("h1", "Look first"),
      thought("h2", "Then read"),
      item("d1", "tool_input"),
      item("d2", "tool_output"),
      thought("h3", "All read"),
      thought("h4", "Now answer"),
    ];
    const bodies = Object.fromEntries(
      rows.filter((r) => r.part === "thinking").map((r) => [`${LIST}/${r.id}`, () => json(200, { ...r, body: r.preview })]),
    );
    mockFetch({ [LIST]: () => page(rows), ...bodies });
    const { unmount } = wrap(group());
    fireEvent.click(await screen.findByText("Thinking"));
    const first = await screen.findByText("Look first");
    expect(first.compareDocumentPosition(await screen.findByText("Then read"))).toBe(Node.DOCUMENT_POSITION_FOLLOWING);
    expect(screen.queryByText("All read")).toBeNull();
    unmount();

    wrap(<TurnThinking convId="c1" turnId="t1" live={[{ text: "One more thing to check" }, { text: "And another" }]} />);
    await vi.waitFor(() => expect(screen.getAllByText("Thinking")).toHaveLength(1));
    fireEvent.click(screen.getByText("Thinking"));
    for (const text of ["All read", "Now answer", "One more thing to check", "And another"]) {
      expect(await screen.findByText(text)).toBeInTheDocument();
    }
    expect(screen.getAllByText("Thinking")).toHaveLength(1);
  });

  it("folds a subagent's run of blocks into one row, and starts a new one after a step (FIX-394)", async () => {
    const thread = [
      thought("h1", "Look first"),
      thought("h2", "Then read"),
      item("i2", "tool_input", { call_id: "k2", preview: "ls" }),
      thought("h3", "While it runs"),
      item("o2", "tool_output", { call_id: "k2" }),
      thought("h4", "All read"),
    ];
    mockFetch({
      [LIST]: (req) => page(new URL(req.url, "http://x").searchParams.get("parent") ? thread : [item("d1", "tool_input", { children: 6 })]),
      [`${LIST}/d1`]: () => json(200, { ...item("d1", "tool_input"), body: "{}" }),
    });
    wrap(group());
    fireEvent.click(await screen.findByRole("button", { name: "Show input and output: ls -la" }));
    const region = await screen.findByRole("region", { name: "Subagent" });
    await vi.waitFor(() => expect(within(region).getAllByText("Thinking")).toHaveLength(2));
  });

  it("shows what streams until the stored row covers it, once", async () => {
    const stored: unknown[] = [];
    mockFetch({ [LIST]: () => page(stored) });
    const live = [{ text: "The   build fails because of the lock file" }];
    const view = (version: number) => <TurnThinking convId="c1" turnId="t1" version={version} live={live} />;
    const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
    const inside = (version: number) => <QueryClientProvider client={client}>{view(version)}</QueryClientProvider>;
    const { rerender } = render(inside(0));
    fireEvent.click(await screen.findByText("Thinking"));
    expect(await screen.findByText(/build fails because/)).toBeInTheDocument();

    stored.push(thought("h1", "The build fails because of the lock file"));
    rerender(inside(1));
    await vi.waitFor(() => expect(screen.getAllByText("Thinking")).toHaveLength(1));
    // Still open, now the stored row.
    expect(screen.getByText("Thinking").closest("details")).toHaveAttribute("open");
  });

  it("has no row for a turn without thinking, or for a reader who may not read it", async () => {
    for (const list of [() => page([item("d1", "tool_input")]), () => err(403, "details_emergency")]) {
      const fn = mockFetch({ [LIST]: list });
      const { unmount } = wrap(<TurnThinking convId="c1" turnId="t1" />);
      await vi.waitFor(() => expect(fn).toHaveBeenCalled());
      await new Promise((r) => setTimeout(r, 20));
      expect(screen.queryByText("Thinking")).toBeNull();
      unmount();
    }
  });

  it("asks for nothing when the reader may not read details", async () => {
    const fn = serve(() => page([item("d1", "tool_input"), item("d2", "tool_output")]));
    wrap(
      <DetailsReadable.Provider value={false}>
        {group()}
        <TurnThinking convId="c1" turnId="t1" />
      </DetailsReadable.Provider>,
    );
    await new Promise((r) => setTimeout(r, 20));
    expect(fn).not.toHaveBeenCalled();
  });

  it("collects thinking.delta block by block and drops it when the turn ends", () => {
    const delta = (text: string) => ({ type: "thinking.delta", payload: { turn_id: "t1", delta: text } });
    const durable = (seq: number, type: string) => ({ seq, type, ts: "2026-12-01T10:00:00Z", payload: { turn_id: "t1", call_id: "k1" } });
    let state = [delta("Look "), delta("first"), durable(1, "tool.started"), delta("Then")].reduce(
      (s, e) => applyEvent(s, e as never),
      emptyTranscript,
    );
    expect(state.thinking?.t1).toEqual([
      { text: "Look first", done: true },
      { text: "Then", done: false },
    ]);
    state = applyEvent(state, durable(2, "turn.finished") as never);
    expect(state.thinking?.t1).toBeUndefined();
  });
});
