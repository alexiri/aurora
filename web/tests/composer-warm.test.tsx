import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import type { ComponentProps } from "react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { Composer } from "@/components/chat/composer";
import { saveDraft } from "@/components/chat/composer/drafts";
import type { TranscriptState } from "@/lib/chat/transcript";
import { json } from "./support/api";

// (C-1289) Typing asks for the agent's computer to be started: once, then at most every 60 s, only for a change the
// person makes. Every test has its own agent: the 60 s are kept per agent for the life of the tab.

const state = { events: [], deltas: {}, activity: {}, purged: {}, lastSeq: 0 } as unknown as TranscriptState;

let warmed: string[];
let sent: string[];
/** What the warm route answers; `"offline"` rejects the fetch itself. */
let warmAnswer: 204 | 404 | "offline";

beforeEach(() => {
  vi.useFakeTimers();
  window.localStorage.clear();
  window.history.replaceState(null, "", "/");
  warmed = [];
  sent = [];
  warmAnswer = 204;
  vi.stubGlobal(
    "fetch",
    vi.fn(async (input: Request | string | URL, init?: RequestInit) => {
      const req = input instanceof Request ? input : new Request(new URL(String(input), "http://localhost"), init);
      const path = new URL(req.url, "http://localhost").pathname;
      const warm = /^\/v1\/agents\/([^/]+)\/sandbox\/warm$/.exec(path);
      if (req.method === "POST" && warm) {
        warmed.push(warm[1]!);
        if (warmAnswer === "offline") throw new TypeError("Failed to fetch");
        return warmAnswer === 204 ? new Response(null, { status: 204 }) : json(404, { error: { code: "not_found", message: "nf" } });
      }
      if (path === "/v1/me") return json(200, { user: { id: "u1", display_name: "Ada", email: "a@x.test" } });
      if (req.method === "POST" && path === "/v1/conversations/c1/messages") {
        sent.push((JSON.parse(await req.clone().text()) as { text: string }).text);
        return json(202, { turn: { id: "t1" }, followup: null });
      }
      return json(404, { error: { code: "not_found", message: "nf" } });
    }),
  );
});
afterEach(() => {
  cleanup();
  vi.useRealTimers();
  vi.restoreAllMocks();
});

const settle = (ms = 0) => act(() => vi.advanceTimersByTimeAsync(ms));

function mount(agentId: string, props: Partial<ComponentProps<typeof Composer>> = {}) {
  const qc = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  const invalidate = vi.spyOn(qc, "invalidateQueries");
  render(
    <QueryClientProvider client={qc}>
      <Composer agentId={agentId} convId="c1" base="/o/x/w/y" agentName="Daneel" hosted activeTurn={null} state={state} {...props} />
    </QueryClientProvider>,
  );
  const sandboxRefreshes = () => invalidate.mock.calls.filter(([f]) => f?.queryKey?.[2] === "sandbox").length;
  return { box: screen.getByLabelText("Message") as HTMLTextAreaElement, sandboxRefreshes };
}

const type = (box: HTMLTextAreaElement, value: string) => fireEvent.change(box, { target: { value } });

describe("warm on typing", () => {
  it("calls at the first change, not again within 60 s, and again after", async () => {
    const { box } = mount("w1");
    type(box, "h");
    expect(warmed).toEqual(["w1"]);
    type(box, "he");
    await settle(59_000);
    type(box, "hel");
    expect(warmed).toHaveLength(1);
    await settle(1_000);
    expect(warmed).toHaveLength(1); // only a change calls, never the passing of time
    type(box, "hell");
    expect(warmed).toHaveLength(2);
  });

  it("counts a formatting button, an emoji and a smart paste as changes", async () => {
    const bold = mount("w2");
    fireEvent.click(screen.getByRole("button", { name: "Bold (Ctrl+B)" }));
    expect(bold.box.value).toBe("**bold text**");
    expect(warmed).toEqual(["w2"]);
    cleanup();

    const paste = mount("w3");
    type(paste.box, "see this");
    await settle(60_000);
    paste.box.setSelectionRange(4, 8);
    fireEvent.paste(paste.box, { clipboardData: { files: [], getData: () => "https://example.test/x" } });
    expect(paste.box.value).toBe("see [this](https://example.test/x)");
    expect(warmed).toEqual(["w2", "w3", "w3"]);
  });

  it("does not call on opening, focus, a restored draft or a reply target", async () => {
    saveDraft("u1", "c1", { text: "kept", reply: null, attachments: [] });
    const { box } = mount("w4", { autoFocus: true, reply: { seq: 3, author: "Daneel", excerpt: "Hi" } });
    await settle(120_000);
    expect(box.value).toBe("kept");
    box.blur();
    fireEvent.focus(box);
    await settle();
    expect(warmed).toEqual([]);
  });

  it("does not call for a ?draft= text or a suggested message, until the person changes it", async () => {
    window.history.replaceState(null, "", "/?draft=Hello");
    const draftRef: { current: ((t: string) => void) | null } = { current: null };
    const { box } = mount("w5", { draftRef });
    await settle(120_000);
    expect(box.value).toBe("Hello");
    act(() => draftRef.current?.("Try this"));
    expect(box.value).toBe("Try this");
    expect(warmed).toEqual([]);
    type(box, "Try this!");
    expect(warmed).toEqual(["w5"]);
  });

  it("does not call for an agent that is not hosted", async () => {
    const { box } = mount("w6", { hosted: false });
    type(box, "hello");
    fireEvent.click(screen.getByRole("button", { name: "Bold (Ctrl+B)" }));
    await settle();
    expect(warmed).toEqual([]);
  });

  it("reads the computer's status once, a few seconds after an answered call", async () => {
    const { box, sandboxRefreshes } = mount("w7");
    type(box, "h");
    await settle(2_000);
    expect(sandboxRefreshes()).toBe(0);
    await settle(1_000);
    expect(sandboxRefreshes()).toBe(1);
    await settle(60_000);
    expect(sandboxRefreshes()).toBe(1);
  });

  it.each([404, "offline"] as const)("a failed call (%s) shows nothing, is not retried and never holds up Send", async (answer) => {
    warmAnswer = answer;
    const error = vi.spyOn(console, "error");
    const agent = `w8-${answer}`;
    const { box, sandboxRefreshes } = mount(agent);
    type(box, "hello");
    await settle(10_000);
    type(box, "hello there");
    expect(warmed).toEqual([agent]); // the failed call counts towards the 60 s
    expect(sandboxRefreshes()).toBe(0);
    expect(screen.queryByRole("alert")).toBeNull();
    expect(error).not.toHaveBeenCalled();
    fireEvent.click(screen.getByRole("button", { name: "Send" }));
    await settle();
    expect(sent).toEqual(["hello there"]);
    expect(box.value).toBe("");
    // Sending is not a change: nothing more is asked, even a minute later.
    await settle(60_000);
    expect(warmed).toEqual([agent]);
  });
});
