import { act, fireEvent, screen, waitFor, within } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { ChatPane, ChatTab } from "@/components/agents/chat-tab";
import { originRunCard } from "@/lib/chat/first-success";
import { listTime } from "@/lib/chat/layout";
import { resetStopped } from "@/lib/chat/stopped";
import { json } from "./support/api";
import { wrap } from "./support/render";

// P5-REFINE-11 items that waited for P5-REFINE-7 (D-409, C-1073..C-1075): several chats per person (New chat, the list,
// Rename, auto-titles), run threads folded under their automation, and the Stop mark.

const st = vi.hoisted(() => ({ events: [] as unknown[] }));
vi.mock("@/lib/chat/use-transcript", () => ({
  useTranscript: () => ({
    state: { events: st.events, deltas: {}, activity: {}, purged: {}, lastSeq: st.events.length },
    loading: false,
    error: null,
    live: true,
  }),
}));

const conv = (id: string, kind: string, over: Record<string, unknown> = {}) => ({
  id, agent_id: "a1", kind, external_ref: id, title: null, title_source: "auto", direct_user_id: null, direct_user: null, origin_conversation_id: null,
  last_seq: 0, app_turn_streak: 0, app_turn_capped: false, active_turn: null, last_activity_at: null, archived_at: null, automation: null, run_at: null,
  created_at: "2026-01-01T00:00:00Z", ...over,
});
interface Call { method: string; path: string; search: string; body: unknown }
function mock(routes: Record<string, (c: Call) => Response> = {}) {
  const calls: Call[] = [];
  vi.stubGlobal(
    "fetch",
    vi.fn(async (input: Request | string | URL, init?: RequestInit) => {
      const req = input instanceof Request ? input : new Request(new URL(String(input), "http://localhost"), init);
      const url = new URL(req.url, "http://localhost");
      const text = req.method === "GET" || req.method === "DELETE" ? "" : await req.clone().text();
      const call = { method: req.method, path: url.pathname, search: url.search, body: text ? JSON.parse(text) : undefined };
      calls.push(call);
      const h = routes[`${req.method} ${url.pathname}`];
      return h ? h(call) : json(404, { error: { code: "not_found", message: "nf" } });
    }),
  );
  return calls;
}

const NOW_ISO = new Date().toISOString();
/** 09:00 local on the given day of November, this year (the zone the list shows). */
const AT = (day: number) => new Date(new Date().getFullYear(), 10, day, 9, 0).toISOString();
// An older chat: far enough back that the list shows its date, not a weekday.
const OLD = new Date(Date.now() - 30 * 86_400_000);
const chats = [
  conv("d2", "direct", { title: "Quarterly planning summary", last_activity_at: NOW_ISO }),
  conv("d1", "direct", { title: "Hello Daneel", last_activity_at: OLD.toISOString() }),
];
const e = (seq: number, type: string, payload: Record<string, unknown>) => ({ seq, type, ts: "2026-11-08T12:00:00Z", payload });

beforeEach(() => {
  st.events = [];
  window.history.replaceState(null, "", "/");
});
afterEach(() => {
  resetStopped();
  vi.unstubAllGlobals();
});

const tab = () => wrap(<ChatTab agentId="a1" wsId="w" base="/o/x/w/y" agent={{ id: "a1", name: "Daneel", handle: "daneel" }} />);

describe("several chats (chat-3, D-409)", () => {
  const routes = (extra: Record<string, (c: Call) => Response> = {}) => ({
    "POST /v1/agents/a1/conversations/direct": () => json(200, chats[0]),
    "GET /v1/agents/a1/conversations": () => json(200, { items: chats, next_cursor: null }),
    "GET /v1/agents/a1/conversation-folders": () => json(200, { items: [], next_cursor: null }),
    ...extra,
  });

  it("lists the person's chats newest first under a Conversations heading with a New chat button; the Active list leaves run threads out", async () => {
    const calls = mock(routes());
    tab();
    const nav = await screen.findByRole("navigation", { name: "Conversations" });
    expect(within(nav).getByRole("heading", { name: "Conversations" })).toBeTruthy();
    expect(within(nav).getByRole("button", { name: "New chat" })).toBeTruthy();
    await within(nav).findByText("Hello Daneel");
    const titles = within(nav).getAllByRole("button").map((b) => b.textContent ?? "").filter((t) => /Quarterly|Hello/.test(t));
    expect(titles[0]).toMatch(/Quarterly planning summary/);
    expect(titles[1]).toMatch(/Hello Daneel/);
    // Today's row names the pair and the time; an older one just the date.
    expect(within(nav).getByText(/^You and Daneel · \d\d:\d\d$/)).toBeTruthy();
    expect(within(nav).getByText(listTime(OLD.toISOString(), new Date()))).toBeTruthy();
    expect(calls.some((c) => c.path === "/v1/agents/a1/conversations" && c.search.includes("automation=none") && c.search.includes("archived=false"))).toBe(true);
  });

  it("New chat opens a fresh conversation at once (the previous ones stay), with the composer focused", async () => {
    const calls = mock(routes({ "POST /v1/agents/a1/conversations/direct/new": () => json(201, conv("d3", "direct")) }));
    tab();
    const nav = await screen.findByRole("navigation", { name: "Conversations" });
    await within(nav).findByText("Hello Daneel");
    fireEvent.click(within(nav).getByRole("button", { name: "New chat" }));
    await waitFor(() => expect(calls.some((c) => c.method === "POST" && c.path === "/v1/agents/a1/conversations/direct/new")).toBe(true));
    await waitFor(() => expect(window.location.search).toBe("?c=d3"));
    await screen.findByRole("heading", { name: "Say hello to Daneel" });
    await waitFor(() => expect(document.activeElement).toBe(screen.getByLabelText("Message")));
  });

  it("says why New chat failed past the limit", async () => {
    mock(routes({ "POST /v1/agents/a1/conversations/direct/new": () => json(422, { error: { code: "conversation_limit", message: "limit" } }) }));
    tab();
    const nav = await screen.findByRole("navigation", { name: "Conversations" });
    fireEvent.click(within(nav).getByRole("button", { name: "New chat" }));
    expect(await within(nav).findByRole("alert")).toHaveTextContent(/limit of chats/);
  });

  it("Rename edits the title in place: Enter saves (PATCH), shows Saved; Esc cancels without a call", async () => {
    const calls = mock(
      routes({ "PATCH /v1/conversations/d1": () => json(200, { ...chats[1], title: "Greeting", title_source: "person" }) }),
    );
    tab();
    const nav = await screen.findByRole("navigation", { name: "Conversations" });
    await within(nav).findByText("Hello Daneel");
    const open = () => fireEvent.keyDown(within(nav).getByRole("button", { name: "Actions for Hello Daneel" }), { key: "Enter" });
    open();
    fireEvent.click(screen.getByRole("menuitem", { name: "Rename" }));
    const field = within(nav).getByLabelText("Conversation title");
    expect(field).toHaveValue("Hello Daneel");
    fireEvent.keyDown(field, { key: "Escape" });
    expect(within(nav).queryByLabelText("Conversation title")).toBeNull();
    expect(calls.some((c) => c.method === "PATCH")).toBe(false);

    open();
    fireEvent.click(screen.getByRole("menuitem", { name: "Rename" }));
    const again = within(nav).getByLabelText("Conversation title");
    fireEvent.change(again, { target: { value: "Greeting" } });
    fireEvent.keyDown(again, { key: "Enter" });
    await waitFor(() => expect(calls.find((c) => c.method === "PATCH")?.body).toEqual({ title: "Greeting" }));
    expect(await within(nav).findByText("Saved")).toBeTruthy();
  });

  it("the row menu offers Rename, Archive and Delete this conversation…", async () => {
    mock(routes());
    tab();
    const nav = await screen.findByRole("navigation", { name: "Conversations" });
    await within(nav).findByText("Hello Daneel");
    fireEvent.keyDown(within(nav).getByRole("button", { name: "Actions for Hello Daneel" }), { key: "Enter" });
    expect(screen.getAllByRole("menuitem").map((m) => m.textContent)).toEqual(["Rename", "Archive", "Delete this conversation…"]);
  });

  it("another member's direct chat has no menu; a run thread's menu has no Rename", async () => {
    const run = conv("r1", "schedule", {
      title: "Morning summary", title_source: "automation", last_activity_at: NOW_ISO,
      automation: { kind: "schedule", id: "s1", name: "Morning summary", deleted: false }, run_at: AT(19),
    });
    mock(
      routes({
        "GET /v1/agents/a1/conversations": () =>
          json(200, { items: [...chats, conv("ann", "direct", { direct_user: { id: "u2", display_name: "Ann" }, last_activity_at: NOW_ISO }), run], next_cursor: null }),
      }),
    );
    tab();
    const nav = await screen.findByRole("navigation", { name: "Conversations" });
    await within(nav).findByText("Ann");
    expect(within(nav).queryByRole("button", { name: "Actions for Ann" })).toBeNull();
    fireEvent.keyDown(within(nav).getByRole("button", { name: /^Actions for Morning summary/ }), { key: "Enter" });
    expect(screen.queryByRole("menuitem", { name: "Rename" })).toBeNull();
  });
});

describe("run threads folded under their automation (D-409, C-1074)", () => {
  it("shows 'Morning summary · 3 runs' collapsed; opening it loads that automation's threads, each a line with its date and time", async () => {
    const run = (id: string, at: string) =>
      conv(id, "schedule", { title: "Morning summary", title_source: "automation", automation: { kind: "schedule", id: "s1", name: "Morning summary", deleted: false }, run_at: at, last_activity_at: at });
    const calls = mock({
      "POST /v1/agents/a1/conversations/direct": () => json(200, chats[0]),
      "GET /v1/agents/a1/conversations": (c) =>
        json(200, { items: c.search.includes("automation=only") ? [run("r3", AT(19)), run("r2", AT(18)), run("r1", AT(17))] : chats, next_cursor: null }),
      "GET /v1/agents/a1/conversation-folders": () =>
        json(200, { items: [{ kind: "schedule", id: "s1", name: "Morning summary", deleted: false, thread_count: 3, last_activity_at: AT(19), last_result: "answered" }], next_cursor: null }),
    });
    tab();
    const nav = await screen.findByRole("navigation", { name: "Conversations" });
    const folder = await within(nav).findByRole("button", { name: /Morning summary · 3 runs/ });
    expect(folder).toHaveAttribute("aria-expanded", "false");
    expect(within(nav).queryByText("19 Nov 09:00")).toBeNull();
    expect(calls.some((c) => c.search.includes("automation=only"))).toBe(false);
    fireEvent.click(folder);
    // The folder has the name and the kind, so a row is only the time; its menu still says which automation it is.
    expect((await within(nav).findByRole("button", { name: "19 Nov 09:00" })).textContent).toBe("19 Nov 09:00");
    expect(within(nav).getByRole("button", { name: "18 Nov 09:00" })).toBeTruthy();
    expect(within(nav).getByRole("button", { name: "17 Nov 09:00" })).toBeTruthy();
    expect(within(nav).getByRole("button", { name: "Actions for Morning summary · 19 Nov 09:00" })).toBeTruthy();
    expect(calls.some((c) => c.search.includes("automation=only") && c.search.includes("automation_id=s1"))).toBe(true);
    expect(folder).toHaveAttribute("aria-expanded", "true");
  });

  // (FIX-395) 25 runs, newest first: r25 on 25 Nov … r1 on 1 Nov.
  const run = (n: number) =>
    conv(`r${n}`, "schedule", { title: "Nightly check", title_source: "automation", automation: { kind: "schedule", id: "s1", name: "Nightly check", deleted: false }, run_at: AT(n), last_activity_at: AT(n) });
  const runs = Array.from({ length: 25 }, (_, i) => run(25 - i));
  const nightly = { kind: "schedule", id: "s1", name: "Nightly check", deleted: false, thread_count: 25, last_activity_at: AT(25), last_result: "answered" };
  const many = (folders: unknown[] = [nightly]) =>
    mock({
      "POST /v1/agents/a1/conversations/direct": () => json(200, chats[0]),
      "GET /v1/agents/a1/conversations": (c) =>
        json(200, { items: c.search.includes("automation=only") ? runs : c.search.includes("automation=none") ? chats : [...chats, ...runs], next_cursor: null }),
      "GET /v1/agents/a1/conversation-folders": () => json(200, { items: folders, next_cursor: null }),
    });
  const runRows = (nav: HTMLElement) =>
    within(nav).queryAllByRole("button", { name: /^\d{1,2} Nov 09:00/ }).map((b) => /\d{1,2} Nov/.exec(b.textContent ?? "")?.[0]);

  it("shows the newest 10 runs; Show more adds 10 at a time, moves the focus to the first new one and ends with the list", async () => {
    many();
    tab();
    const nav = await screen.findByRole("navigation", { name: "Conversations" });
    const folder = await within(nav).findByRole("button", { name: /Nightly check · 25 runs/ });
    fireEvent.click(folder);
    const more = await within(nav).findByRole("button", { name: "Show 10 more runs of Nightly check" });
    expect(runRows(nav)).toHaveLength(10);
    expect(runRows(nav)[9]).toBe("16 Nov");
    fireEvent.click(more);
    expect(runRows(nav)).toHaveLength(20);
    expect(document.activeElement?.id).toBe("conversation-r15");
    fireEvent.click(within(nav).getByRole("button", { name: "Show 5 more runs of Nightly check" }));
    expect(runRows(nav)).toHaveLength(25);
    expect(within(nav).queryByRole("button", { name: /^Show \d+ more/ })).toBeNull();
    // Closed and opened again, it starts at 10.
    fireEvent.click(folder);
    fireEvent.click(folder);
    expect(runRows(nav)).toHaveLength(10);
  });

  it("a run's row has a second line only for its state or when someone went on with it on a later day", async () => {
    const auto = { kind: "schedule", id: "s1", name: "Nightly check", deleted: true };
    const turn = { id: "t1", abort_requested: false };
    mock({
      "POST /v1/agents/a1/conversations/direct": () => json(200, chats[0]),
      "GET /v1/agents/a1/conversations": (c) =>
        json(200, {
          items: c.search.includes("automation=only")
            ? [
                conv("r5", "schedule", { automation: auto, run_at: AT(5), last_activity_at: AT(5), active_turn: turn }),
                conv("r2", "schedule", { automation: auto, run_at: AT(2), last_activity_at: AT(4) }),
                conv("r3", "schedule", { automation: auto, run_at: AT(3), last_activity_at: AT(3) }),
              ]
            : chats,
          next_cursor: null,
        }),
      "GET /v1/agents/a1/conversation-folders": () => json(200, { items: [{ ...nightly, deleted: true, thread_count: 3 }], next_cursor: null }),
    });
    tab();
    const nav = await screen.findByRole("navigation", { name: "Conversations" });
    fireEvent.click(await within(nav).findByRole("button", { name: /Nightly check · 3 runs/ }));
    expect((await within(nav).findByRole("button", { name: /^5 Nov 09:00/ })).textContent).toContain("Working");
    expect(within(nav).getByRole("button", { name: /^2 Nov 09:00/ }).textContent).toBe(`2 Nov 09:00Last active ${listTime(AT(4), new Date())}`);
    expect(within(nav).getByRole("button", { name: /^3 Nov 09:00/ }).textContent).toBe("3 Nov 09:00");
    // Said once, on the folder.
    expect(within(nav).getAllByText("Schedule deleted")).toHaveLength(1);
  });

  it("keeps the open run in the list when it is older than the shown ones", async () => {
    window.history.replaceState(null, "", "/?c=r3");
    many();
    tab();
    const nav = await screen.findByRole("navigation", { name: "Conversations" });
    // The open run's folder opens by itself.
    await waitFor(() => expect(runRows(nav)).toHaveLength(11));
    expect(runRows(nav)[10]).toBe("3 Nov");
    expect(within(nav).getByRole("button", { name: /^3 Nov 09:00/ })).toHaveAttribute("aria-current", "true");
  });

  it("the search box finds a run that is not shown, by its date, and offers it as a suggestion", async () => {
    many();
    tab();
    const nav = await screen.findByRole("navigation", { name: "Conversations" });
    await within(nav).findByRole("button", { name: /Nightly check · 25 runs/ });
    const box = within(nav).getByRole("combobox");
    fireEvent.focus(box);
    fireEvent.change(box, { target: { value: "nightly 4 nov" } });
    // A day and its month are one date (FIX-401): not 14 and 24 Nov.
    expect(await within(nav).findByText("1 run matches")).toBeTruthy();
    expect(runRows(nav)).toEqual(["4 Nov"]);
    expect(within(nav).getByRole("option", { name: /Nightly check · 4 Nov/ })).toBeTruthy();
    // A number on its own matches a part.
    fireEvent.change(box, { target: { value: "nightly 4" } });
    expect(await within(nav).findByText("3 runs match")).toBeTruthy();
    expect(runRows(nav)).toEqual(["24 Nov", "14 Nov", "4 Nov"]);
    fireEvent.change(box, { target: { value: "" } });
    await waitFor(() => expect(runRows(nav)).toHaveLength(0));
    expect(within(nav).getByRole("button", { name: /Nightly check · 25 runs/ })).toHaveAttribute("aria-expanded", "false");
  });

  it("caps the automations the same way, and the search box finds the ones not shown", async () => {
    many(Array.from({ length: 13 }, (_, i) => ({ ...nightly, id: `f${i}`, name: `Reminder ${i + 1}`, thread_count: 1 })));
    tab();
    const nav = await screen.findByRole("navigation", { name: "Conversations" });
    await within(nav).findByRole("button", { name: "Show 3 more automations" });
    expect(within(nav).getAllByRole("button", { name: /^Reminder/ })).toHaveLength(10);
    fireEvent.change(within(nav).getByRole("combobox"), { target: { value: "reminder 13" } });
    expect(within(nav).getAllByRole("button", { name: /^Reminder/ }).map((b) => b.id)).toEqual(["folder-f12"]);
    fireEvent.change(within(nav).getByRole("combobox"), { target: { value: "" } });
    fireEvent.click(within(nav).getByRole("button", { name: "Show 3 more automations" }));
    expect(within(nav).getAllByRole("button", { name: /^Reminder/ })).toHaveLength(13);
    expect(document.activeElement?.id).toBe("folder-f10");
  });

  it("marks a folder whose automation was deleted", async () => {
    mock({
      "POST /v1/agents/a1/conversations/direct": () => json(200, chats[0]),
      "GET /v1/agents/a1/conversations": () => json(200, { items: chats, next_cursor: null }),
      "GET /v1/agents/a1/conversation-folders": () =>
        json(200, { items: [{ kind: "webhook", id: "w1", name: "Deploys", deleted: true, thread_count: 1, last_activity_at: "2026-11-10T09:00:00Z", last_result: null }], next_cursor: null }),
    });
    tab();
    const nav = await screen.findByRole("navigation", { name: "Conversations" });
    // An amber chip beside the title and a sentence under it (schedules-7).
    const chip = await within(nav).findByText("Webhook deleted");
    expect(chip.className).toContain("bg-pending-soft");
    // (batch 7, schedules-7) The chip is not inside the title's line clamp (it was clipped in a fixed-width list).
    expect(chip.closest(".line-clamp-2")).toBeNull();
    // (batch 8, schedules-7) It fits its column (wraps inside it) instead of running under the chevron or the "…" button.
    expect(chip.className).toContain("min-w-0");
    expect(chip.className).toContain("max-w-full");
    expect(chip.className).not.toContain("shrink-0");
    expect(within(nav).getByText("It was started by a webhook that no longer exists. No new runs.")).toBeTruthy();
  });

  it("a long automation name wraps and keeps the run count (not cut to one line)", async () => {
    mock({
      "POST /v1/agents/a1/conversations/direct": () => json(200, chats[0]),
      "GET /v1/agents/a1/conversations": () => json(200, { items: chats, next_cursor: null }),
      "GET /v1/agents/a1/conversation-folders": () =>
        json(200, { items: [{ kind: "schedule", id: "s9", name: "Ping every 5 minutes about the overnight build", deleted: false, thread_count: 12, last_activity_at: "2026-11-10T09:00:00Z", last_result: null }], next_cursor: null }),
    });
    tab();
    const nav = await screen.findByRole("navigation", { name: "Conversations" });
    const label = await within(nav).findByText("Ping every 5 minutes about the overnight build · 12 runs");
    expect(label.className).toContain("line-clamp-2");
    expect(label.className).not.toContain("truncate");
  });
});

describe("Stop keeps what was written (chat-4, C-1075)", () => {
  const pane = () => wrap(<ChatPane agentId="a1" wsId="w" base="/o/x/w/y" convId="c1" direct={null} agent={{ id: "a1", name: "Daneel", handle: "daneel" }} />);

  it("shows 'You stopped this answer' under the partial answer", () => {
    st.events = [
      e(1, "turn.queued", { turn_id: "t1", speaker_label: "Bob", text: "Write a long story" }),
      e(2, "text", { turn_id: "t1", text: "Chapter 1. Mara climbed the steps…", partial: true }),
      e(3, "turn.finished", { turn_id: "t1", status: "aborted" }),
      e(4, "notice", { code: "turn_stopped", text: "You stopped this answer.", turn_id: "t1" }),
    ];
    mock();
    pane();
    expect(screen.getByText(/Chapter 1\. Mara climbed the steps/)).toBeTruthy();
    expect(within(screen.getByTestId("turn-stopped")).getByText("You stopped this answer")).toBeTruthy();
  });

  it("Stop is disabled and reads 'Stopping…' once pressed, and stays so until the turn ends", async () => {
    st.events = [e(1, "turn.queued", { turn_id: "t1", speaker_label: "Bob", text: "Write a long story" })];
    const calls = mock({ "POST /v1/turns/t1/abort": () => json(200, { id: "t1", abort_requested: true }) });
    pane();
    fireEvent.click(screen.getByRole("button", { name: "Stop" }));
    await waitFor(() => expect(calls.some((c) => c.path === "/v1/turns/t1/abort")).toBe(true));
    const stopping = await screen.findByRole("button", { name: "Stopping…" });
    expect(stopping).toBeDisabled();
    await act(async () => {});
    expect(screen.getByRole("button", { name: "Stopping…" })).toBeDisabled();
  });
});

describe("an error shows once with its technical line under Details (chat-7, C-1076)", () => {
  const pane = () => wrap(<ChatPane agentId="a1" wsId="w" base="/o/x/w/y" convId="c1" direct={null} agent={{ id: "a1", name: "Daneel", handle: "daneel" }} />);

  it("reads the harness text from `detail`, not from the sentence, and shows no repeating bubble", () => {
    st.events = [
      e(1, "turn.queued", { turn_id: "t1", speaker_label: "Bob", text: "go" }),
      e(2, "error", { turn_id: "t1", code: "turn_failed", message: "The turn failed.", detail: "API Error: 400 No connected db." }),
      e(3, "turn.finished", { turn_id: "t1", status: "failed", error_code: "turn_failed" }),
    ];
    mock();
    pane();
    expect(screen.getAllByRole("alert")).toHaveLength(1);
    expect(screen.queryByText("API Error: 400 No connected db.")).toBeNull();
    fireEvent.click(screen.getByRole("button", { name: "Details" }));
    expect(screen.getByText("API Error: 400 No connected db.")).toBeTruthy();
    expect(screen.getByRole("button", { name: "Hide details" })).toBeTruthy();
  });
});

describe("the first-run card's Open the run (C-1074, C-1077)", () => {
  it("is built from the schedule made in this chat and its newest run's thread; none while running or old", () => {
    const now = new Date("2026-11-20T10:00:00Z");
    const run = { fired_at: "2026-11-20T09:00:00Z", conversation_id: "r1", result: "answered" };
    expect(originRunCard({ name: "Morning summary" }, run, now)).toEqual({ key: "first-run", title: "Morning summary", at: run.fired_at, conversationId: "r1" });
    expect(originRunCard({ name: "Morning summary" }, { ...run, result: "running" }, now)).toBeNull();
    expect(originRunCard({ name: "Morning summary" }, { ...run, conversation_id: null }, now)).toBeNull();
    expect(originRunCard({ name: "Morning summary" }, { ...run, fired_at: "2026-11-01T09:00:00Z" }, now)).toBeNull();
    expect(originRunCard(undefined, run, now)).toBeNull();
  });
});
