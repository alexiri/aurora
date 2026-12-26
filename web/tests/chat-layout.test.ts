import { describe, expect, it } from "vitest";

import type { Conversation, TranscriptEvent } from "@/lib/api/conversations";
import {
  automationNotes,
  buildRows,
  conversationTitle,
  dayLabel,
  filterConversations,
  folderRunsLabel,
  groupConversations,
  isWorking,
  listTime,
  toolGroupSummary,
  type Row,
  type ToolCall,
} from "@/lib/chat/layout";
import { applyEvents, emptyTranscript } from "@/lib/chat/transcript";

// Local-time instants, so the day maths holds in any time zone.
const at = (y: number, mo: number, d: number, h = 12, mi = 0, s = 0) => new Date(y, mo - 1, d, h, mi, s).toISOString();
const NOW = new Date(2026, 10, 8, 15, 0, 0); // Sunday 8 Nov 2026

let n = 0;
const ev = (type: string, ts: string, payload: Record<string, unknown>): TranscriptEvent => ({ seq: ++n, type, ts, payload });
const rows = (events: TranscriptEvent[]) => buildRows(applyEvents(emptyTranscript, events), NOW);
const groups = (r: Row[]) => r.filter((x): x is Extract<Row, { kind: "group" }> => x.kind === "group");

describe("sender grouping", () => {
  it("shares one group for the same sender within 5 minutes", () => {
    const g = groups(
      rows([
        ev("turn.queued", at(2026, 11, 8, 12, 0), { turn_id: "t1", speaker_label: "Ann", text: "a" }),
        ev("turn.queued", at(2026, 11, 8, 12, 4, 59), { turn_id: "t2", speaker_label: "Ann", text: "b" }),
      ]),
    );
    expect(g).toHaveLength(1);
    expect(g[0].blocks).toHaveLength(2);
  });

  it("starts a new group after more than 5 minutes", () => {
    const g = groups(
      rows([
        ev("turn.queued", at(2026, 11, 8, 12, 0), { turn_id: "t1", speaker_label: "Ann", text: "a" }),
        ev("turn.queued", at(2026, 11, 8, 12, 5, 1), { turn_id: "t2", speaker_label: "Ann", text: "b" }),
      ]),
    );
    expect(g).toHaveLength(2);
  });

  it("starts a new group when the sender changes, and shows the door of the source", () => {
    const g = groups(
      rows([
        ev("turn.queued", at(2026, 11, 8, 12, 0), { turn_id: "t1", speaker_label: "Ann", door: "dashboard", text: "a" }),
        ev("text", at(2026, 11, 8, 12, 1), { turn_id: "t1", message_id: "m1", text: "hi" }),
        ev("turn.queued", at(2026, 11, 8, 12, 2), { turn_id: "t2", speaker_label: "Nightly report", door: "schedule", text: "b" }),
      ]),
    );
    expect(g.map((x) => x.side)).toEqual(["person", "agent", "person"]);
    expect(g[0].door).toBe("");
    expect(g[2].name).toBe("Nightly report");
    expect(g[2].door).toBe("schedule");
  });

  it("a door that is the sender's own name is not a second chip: 'Webhook' by webhook says it once (webhooks-4)", () => {
    const g = groups(rows([ev("turn.queued", at(2026, 11, 8, 12, 0), { turn_id: "t1", speaker_label: "Webhook", door: "webhook", text: "a" })]));
    expect(g[0].name).toBe("Webhook");
    expect(g[0].door).toBe("");
  });

  it("keeps an agent's text, tool calls and approval in one group", () => {
    const g = groups(
      rows([
        ev("turn.queued", at(2026, 11, 8, 12, 0), { turn_id: "t1", text: "go" }),
        ev("tool.started", at(2026, 11, 8, 12, 0, 1), { turn_id: "t1", call_id: "c1", name: "read_file", summary: "report.md" }),
        ev("tool.started", at(2026, 11, 8, 12, 0, 2), { turn_id: "t1", call_id: "c2", name: "github", summary: "GET /repos" }),
        ev("approval.pending", at(2026, 11, 8, 12, 0, 3), { turn_id: "t1", approval_id: "a1", summary: "Merge" }),
      ]),
    );
    expect(g).toHaveLength(2);
    expect(g[1].blocks.map((b) => b.kind)).toEqual(["tools", "approval"]);
    const tools = g[1].blocks[0];
    expect(tools.kind === "tools" && tools.calls).toHaveLength(2);
  });

  it("a redacted event is its own row and breaks the group", () => {
    const r = rows([
      ev("turn.queued", at(2026, 11, 8, 12, 0), { turn_id: "t1", speaker_label: "Ann", text: "a" }),
      ev("turn.queued", at(2026, 11, 8, 12, 1), { turn_id: "t2", speaker_label: "Ann", redacted: true }),
      ev("turn.queued", at(2026, 11, 8, 12, 2), { turn_id: "t3", speaker_label: "Ann", text: "c" }),
    ]);
    expect(r.map((x) => x.kind)).toEqual(["day", "group", "redacted", "group"]);
  });
});

describe("day dividers", () => {
  it("labels Today, Yesterday, weekday, then the date", () => {
    expect(dayLabel(at(2026, 11, 8, 9), NOW)).toBe("Today");
    expect(dayLabel(at(2026, 11, 7, 9), NOW)).toBe("Yesterday");
    expect(dayLabel(at(2026, 11, 4, 9), NOW)).toBe("Wednesday");
    expect(dayLabel(at(2026, 10, 20, 9), NOW)).toBe("Tue, 20 Oct");
    expect(dayLabel(at(2025, 12, 31, 9), NOW)).toBe("Wed, 31 Dec 2025");
  });

  it("inserts a divider whenever the day changes and breaks the group", () => {
    const r = rows([
      ev("turn.queued", at(2026, 11, 7, 23, 59), { turn_id: "t1", speaker_label: "Ann", text: "a" }),
      ev("turn.queued", at(2026, 11, 8, 0, 1), { turn_id: "t2", speaker_label: "Ann", text: "b" }),
    ]);
    expect(r.map((x) => (x.kind === "day" ? x.label : x.kind))).toEqual(["Yesterday", "group", "Today", "group"]);
  });

  it("formats the list time: clock today, weekday this week, date before", () => {
    expect(listTime(at(2026, 11, 8, 9, 5), NOW)).toBe("09:05");
    expect(listTime(at(2026, 11, 5, 9, 5), NOW)).toBe("Thu");
    expect(listTime(at(2026, 10, 1, 9, 5), NOW)).toBe("1 Oct");
    expect(listTime(null, NOW)).toBe("");
  });
});

const conv = (id: string, over: Partial<Conversation> = {}): Conversation =>
  ({
    id, agent_id: "a", kind: "group", external_ref: `ref-${id}`, title: null, direct_user_id: null, direct_user: null, origin_conversation_id: null,
    last_seq: 0, app_turn_streak: 0, app_turn_capped: false, active_turn: null, last_activity_at: null, created_at: at(2026, 1, 1), ...over,
  }) as Conversation;

describe("conversation list", () => {
  it("puts the person's own direct chats first (newest first: there can be several), then the rest by last_activity_at desc", () => {
    const g = groupConversations([
      conv("old", { last_activity_at: at(2026, 11, 1) }),
      conv("mine-old", { kind: "direct", last_activity_at: at(2026, 10, 1) }),
      conv("new", { last_activity_at: at(2026, 11, 7) }),
      conv("mine-new", { kind: "direct", last_activity_at: at(2026, 11, 2) }),
      conv("none"),
    ]);
    expect(g.mine.map((c) => c.id)).toEqual(["mine-new", "mine-old"]);
    expect(g.others.map((c) => c.id)).toEqual(["new", "old", "none"]);
  });

  it("keeps other members' direct chats in their own group", () => {
    const g = groupConversations([
      conv("mine", { kind: "direct" }),
      conv("ann", { kind: "direct", direct_user: { id: "u", display_name: "Ann" } as never }),
    ]);
    expect(g.mine.map((c) => c.id)).toEqual(["mine"]);
    expect(g.memberDirects.map((c) => c.id)).toEqual(["ann"]);
    expect(g.others).toEqual([]);
  });

  it("titles a run thread with its automation and its time, and folds the runs line", () => {
    const run = conv("r1", {
      kind: "schedule",
      title: "Morning summary",
      automation: { kind: "schedule", id: "s1", name: "Morning summary", deleted: false, previous_name: null },
      run_at: at(2026, 11, 7, 9, 0),
    });
    expect(conversationTitle(run, NOW)).toBe("Morning summary · 7 Nov 09:00");
    // A rename of the automation shows at once (the name is read now); a person's title wins for a plain chat.
    expect(conversationTitle({ ...run, automation: { ...run.automation!, name: "Daily digest" } }, NOW)).toBe("Daily digest · 7 Nov 09:00");
    expect(conversationTitle(conv("c", { kind: "direct", title: "Lighthouse story" }), NOW)).toBe("Lighthouse story");
    expect(folderRunsLabel("Morning summary", 3)).toBe("Morning summary · 3 runs");
    expect(folderRunsLabel("Morning summary", 1)).toBe("Morning summary · 1 run");
  });

  it("a run thread's header notes the first rename, then a deleted automation (schedules-7, C-1098)", () => {
    const a = { kind: "schedule", id: "s1", name: "Every 5 minutes ping", deleted: false, previous_name: null };
    expect(automationNotes({ automation: a })).toEqual([]);
    expect(automationNotes({ automation: { ...a, previous_name: "Every minute ping" } })).toEqual(['was "Every minute ping", renamed with it']);
    expect(automationNotes({ automation: { ...a, previous_name: "Every minute ping", deleted: true } })).toEqual(['was "Every minute ping", renamed with it', "Schedule deleted"]);
    expect(automationNotes({ automation: { ...a, kind: "webhook", deleted: true } })).toEqual(["Webhook deleted"]);
    expect(automationNotes({})).toEqual([]);
  });

  it("filters by title on the client, case-insensitively", () => {
    const all = [conv("1", { title: "Team room" }), conv("2", { title: "Release notes" }), conv("3", { kind: "direct" })];
    expect(filterConversations(all, "ROOM").map((c) => c.id)).toEqual(["1"]);
    expect(filterConversations(all, "direct").map((c) => c.id)).toEqual(["3"]);
    expect(filterConversations(all, "  ")).toHaveLength(3);
    // Every word, in any order and with anything between them.
    expect(filterConversations(all, "notes release").map((c) => c.id)).toEqual(["2"]);
    expect(filterConversations(all, "release room")).toEqual([]);
    expect(conversationTitle(all[2])).toBe("Direct chat");
  });

  it("takes a day and its month in the query as one date (FIX-401)", () => {
    const all = ["Report 1 Dec 06:00", "Report 11 Dec 06:00", "Report 21 Dec 06:00", "Report 5 Dec 11:01", "Report 1 Nov 06:00", "OPS-41 disk full"].map((title, i) => conv(String(i + 1), { title }));
    const found = (q: string) => filterConversations(all, q).map((c) => c.id);
    expect(found("report 1 dec")).toEqual(["1"]);
    expect(found("1 Dec report")).toEqual(["1"]);
    expect(found("01 dec")).toEqual(["1"]);
    expect(found("11 dec")).toEqual(["2"]);
    expect(found("5 dec 11:01")).toEqual(["4"]);
    // Any other number still matches a part, also while a date is being typed.
    expect(found("ops 4")).toEqual(["6"]);
    expect(found("1 de")).toEqual(["1", "2", "3", "4"]);
  });

  it("names a person's direct chat by their name, never by their address (batch 9)", () => {
    const direct = (display_name: string) => conv("d", { kind: "direct", direct_user: { id: "u", display_name } } as Partial<Conversation>);
    expect(conversationTitle(direct("Bob Builder"))).toBe("Bob Builder");
    expect(conversationTitle(direct("dave@example.test"))).toBe("Dave");
  });

  it("shows the Working dot only while a turn is active", () => {
    expect(isWorking(conv("1"))).toBe(false);
    expect(isWorking(conv("2", { active_turn: { id: "t" } as never }))).toBe(true);
  });

  it("is not working once Stop was pressed or the abort was requested, before the list refetches (chat-4)", () => {
    const c = conv("2", { active_turn: { id: "t", abort_requested: false } as never });
    expect(isWorking(c, new Set(["t"]))).toBe(false);
    expect(isWorking(c, new Set(["other"]))).toBe(true);
    expect(isWorking(conv("3", { active_turn: { id: "u", abort_requested: true } as never }))).toBe(false);
  });
});

describe("tool call group summary", () => {
  const call = (over: Partial<ToolCall> = {}): ToolCall => ({ callId: "c", name: "n", summary: "", ok: true, result: "", durationMs: 1000, decision: "TOOL", ...over });

  it("counts the calls and adds up the durations", () => {
    const s = toolGroupSummary([call({ durationMs: 1200 }), call({ durationMs: 3000 })]);
    expect(s).toMatchObject({ count: 2, totalMs: 4200, hasDeny: false, label: "Used 2 tools · 4.2 s" });
    expect(toolGroupSummary([call({ durationMs: 40 })]).label).toBe("Used 1 tool · 40 ms");
  });

  it("omits the duration while unknown", () => {
    expect(toolGroupSummary([call({ ok: null, durationMs: null })]).label).toBe("Used 1 tool");
  });

  it("says Deny only for a policy DENY; a call that failed is Failed", () => {
    expect(toolGroupSummary([call(), call({ decision: "DENY" })])).toMatchObject({ hasDeny: true, hasFailed: false });
    expect(toolGroupSummary([call(), call({ ok: false })])).toMatchObject({ hasDeny: false, hasFailed: true });
    expect(toolGroupSummary([call({ ok: false, decision: "ALLOW" })])).toMatchObject({ hasDeny: false, hasFailed: true });
    // A denied call is not also counted as failed; both badges show when a group holds both.
    expect(toolGroupSummary([call({ ok: false, decision: "DENY" })])).toMatchObject({ hasDeny: true, hasFailed: false });
    expect(toolGroupSummary([call({ ok: false }), call({ ok: false, decision: "DENY" })])).toMatchObject({ hasDeny: true, hasFailed: true });
  });

  it("does not read a failed call with an unknown decision word as a policy deny", () => {
    const r = rows([
      ev("tool.started", at(2026, 11, 8, 12, 0, 0), { turn_id: "t1", call_id: "c1", name: "x", summary: "", decision: "error" }),
      ev("tool.finished", at(2026, 11, 8, 12, 0, 1), { turn_id: "t1", call_id: "c1", ok: false, summary: "boom" }),
      ev("after_turn.tool", at(2026, 11, 8, 12, 0, 2), { turn_id: "t1", call_id: "c2", name: "Bash", summary: "ls" }),
      ev("after_turn.tool_end", at(2026, 11, 8, 12, 0, 3), { turn_id: "t1", call_id: "c2", ok: false, summary: "exit 1" }),
    ]);
    const calls = groups(r)[0].blocks.flatMap((b) => (b.kind === "tools" || b.kind === "after_turn" ? b.calls : []));
    expect(calls.map((c) => c.decision)).toEqual(["TOOL", "TOOL"]);
  });

  it("builds durations and results from tool.started and tool.finished", () => {
    const r = rows([
      ev("tool.started", at(2026, 11, 8, 12, 0, 0), { turn_id: "t1", call_id: "c1", name: "read_file", summary: "report.md" }),
      ev("tool.finished", at(2026, 11, 8, 12, 0, 2), { turn_id: "t1", call_id: "c1", ok: true, summary: "12 KiB" }),
      ev("tool.started", at(2026, 11, 8, 12, 0, 3), { turn_id: "t1", call_id: "c2", name: "write_file", summary: "out.md" }),
      ev("tool.finished", at(2026, 11, 8, 12, 0, 4), { turn_id: "t1", call_id: "c2", ok: false, summary: "denied" }),
    ]);
    const block = groups(r)[0].blocks[0];
    if (block.kind !== "tools") throw new Error("expected a tools block");
    expect(block.calls.map((c) => c.durationMs)).toEqual([2000, 1000]);
    expect(toolGroupSummary(block.calls)).toMatchObject({ label: "Used 2 tools · 3.0 s", hasDeny: false, hasFailed: true });
  });
});

describe("memory events (mem-5, C-1172)", () => {
  const T = (s: number) => at(2026, 11, 8, 12, 0, s);
  const started = (s: number, call: string, turn = "t1") => ev("tool.started", T(s), { turn_id: turn, call_id: call, name: "mcp__aurora__memory_save", summary: "(2 args)" });
  const saved = (s: number, key = "grafana") => ev("memory.saved", T(s), { turn_id: "t1", key, title: "Grafana", preview: "p", revision: 1, created: true, previous_revision: null });
  const refused = (s: number) => ev("memory.refused", T(s), { turn_id: "t1", key: "jira", title: "Jira", preview: "p", code: "memory_locked", message: "locked" });
  const kinds = (r: Row[]) => groups(r).flatMap((g) => g.blocks.map((b) => (b.kind === "bubble" ? "text" : b.kind === "tools" ? `tools:${b.calls.length}` : b.kind)));

  it("puts the card after the tool group of its turn, and keeps the group as the record of the call", () => {
    expect(kinds(rows([started(0, "c1"), saved(1), ev("text", T(2), { turn_id: "t1", message_id: "m", text: "Saved." })]))).toEqual(["tools:1", "memory", "text"]);
    expect(kinds(rows([started(0, "c1"), refused(1)]))).toEqual(["tools:1", "memory"]);
  });

  it("keeps the cards after the group when the agent calls again right after a save", () => {
    expect(kinds(rows([started(0, "c1"), saved(1), started(2, "c2"), refused(3)]))).toEqual(["tools:2", "memory", "memory"]);
  });

  it("puts the tool group before a card whose event overtook the tool report", () => {
    expect(kinds(rows([ev("text", T(0), { turn_id: "t1", message_id: "m", text: "Saving." }), saved(1), started(2, "c1")]))).toEqual(["text", "tools:1", "memory"]);
  });

  it("does not merge the calls of another turn across a card", () => {
    expect(kinds(rows([started(0, "c1"), saved(1), started(2, "c2", "t2")]))).toEqual(["tools:1", "memory", "tools:1"]);
  });

  it("renders a redacted memory event as the removed row, never a card", () => {
    const r = rows([ev("memory.saved", T(0), { turn_id: "t1", redacted: true })]);
    expect(r.some((x) => x.kind === "redacted")).toBe(true);
    expect(groups(r)).toHaveLength(0);
  });
});

describe("after the turn (FIX-253, part B)", () => {
  it("folds the idle child's text and tool calls into one block", () => {
    const r = rows([
      ev("turn.queued", at(2026, 11, 8, 12, 0), { turn_id: "t1", speaker_label: "Ann", text: "run the suite" }),
      ev("after_turn.text", at(2026, 11, 8, 12, 1), { turn_id: "t1", message_id: "m1", text: "The run failed; I pushed a fix." }),
      ev("after_turn.tool", at(2026, 11, 8, 12, 1, 5), { turn_id: "t1", call_id: "c1", name: "Bash", summary: "npm run e2e:full" }),
      ev("after_turn.tool_end", at(2026, 11, 8, 12, 2), { turn_id: "t1", call_id: "c1", ok: false, summary: "exit 1" }),
    ]);
    const g = groups(r);
    const agent = g.find((x) => x.side === "agent");
    expect(agent?.blocks.map((b) => b.kind)).toEqual(["after_turn"]);
    const b = agent!.blocks[0];
    if (b.kind !== "after_turn") throw new Error("expected an after_turn block");
    expect(b.turnId).toBe("t1");
    expect(b.texts).toEqual(["The run failed; I pushed a fix."]);
    expect(b.calls).toHaveLength(1);
    expect(b.calls[0]).toMatchObject({ name: "Bash", ok: false, result: "exit 1", decision: "TOOL" });
  });

  it("shares one fold between runs that follow one another, and counts their steps", () => {
    const r = rows([
      ev("after_turn.text", at(2026, 11, 8, 12, 1), { turn_id: "t1", message_id: "m1", text: "first run" }),
      ev("after_turn.text", at(2026, 11, 8, 12, 3), { turn_id: "t1", message_id: "m2", text: "second run" }),
    ]);
    const b = groups(r)[0].blocks[0];
    if (b.kind !== "after_turn") throw new Error("expected an after_turn block");
    expect(b.texts).toEqual(["first run", "second run"]);
  });
});
