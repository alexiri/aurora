import { cleanup, fireEvent, screen, waitFor } from "@testing-library/react";
import type { ReactNode } from "react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { ChatThread } from "@/components/chat/chat-thread";
import { json, mockFetch } from "./support/api";
import { wrap } from "./support/render";

// (D-520) The chat says that the agent's template has a newer version: one quiet line above the composer with
// **Review changes** (the review opens in place) and **Not now** (hidden for this agent and version, for this viewer).

vi.mock("next/navigation", () => ({
  useParams: () => ({ org: "acme", ws: "main" }),
  useRouter: () => ({ push: vi.fn(), replace: vi.fn() }),
  useSearchParams: () => new URLSearchParams(),
}));
vi.mock("next/link", () => ({
  default: ({ href, children, ...rest }: { href: string; children: ReactNode }) => (
    <a href={href} {...rest}>
      {children}
    </a>
  ),
}));

const KEY = "aurora.templateUpdate.notNow.a1";

const status = (version: string) => ({
  template: { template_id: "schedule-manager", name: "Schedule manager", version: "1.0.0" },
  available: true,
  notes: [],
  update: { version, content_sha256: "c".repeat(64), readme: "", changelog: null, inputs_needed: [], apps_added: [], parts: [] },
});

function serve({ version = "1.4.0", needsUpdate = true, kind = "hosted" } = {}) {
  const template = vi.fn(() => json(200, status(version)));
  mockFetch({
    "GET /v1/conversations/c1/events": () => json(200, { items: [], last_seq: 0 }),
    "GET /v1/agents/a1/answer-readiness": () => json(200, { can_answer: true }),
    "GET /v1/workspaces/w1/agents": () =>
      json(200, { items: [{ id: "a1", handle: "daneel", name: "Daneel", kind, needs_update: needsUpdate }], next_cursor: null }),
    "GET /v1/agents/a1/template": template,
  });
  return { template };
}

function show(props: Record<string, unknown> = {}) {
  return wrap(
    <ChatThread
      agentId="a1"
      wsId="w1"
      base="/o/acme/w/main"
      convId="c1"
      direct={null}
      ownDirect
      agent={{ id: "a1", name: "Daneel", handle: "daneel", avatarUrl: null }}
      {...props}
    />,
  );
}

const line = () => screen.queryByTestId("template-update-line");
/** Gives every read the thread makes the time to answer, so that "not shown" is not just "not shown yet". */
const settle = () => new Promise((r) => setTimeout(r, 60));

beforeEach(() => {
  vi.stubGlobal("matchMedia", (query: string) => ({ matches: false, media: query, addEventListener: () => {}, removeEventListener: () => {} }));
  window.localStorage.clear();
});

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
  window.localStorage.clear();
});

describe("the chat's template update line (D-520)", () => {
  it("names the template, the version and the agent, with Review changes and Not now", async () => {
    serve();
    show();
    const el = await screen.findByTestId("template-update-line");
    expect(el).toHaveTextContent("Schedule manager 1.4.0 is available for Daneel. Daneel keeps working as it is until you apply it.");
    expect(screen.getByRole("button", { name: "Review changes" })).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Not now" })).toBeInTheDocument();
  });

  it("Review changes opens the review where the person is", async () => {
    serve();
    show();
    fireEvent.click(await screen.findByRole("button", { name: "Review changes" }));
    const dialog = await screen.findByRole("dialog", { name: "Review changes" });
    await waitFor(() => expect(dialog.ownerDocument.body).toHaveTextContent("Version 1.4.0 of Schedule manager."));
  });

  it("Not now hides it and remembers the version; a newer version shows it again", async () => {
    serve();
    show();
    fireEvent.click(await screen.findByRole("button", { name: "Not now" }));
    expect(line()).toBeNull();
    expect(window.localStorage.getItem(KEY)).toBe("1.4.0");
    cleanup();
    // The same version stays hidden.
    serve();
    show();
    await settle();
    expect(line()).toBeNull();
    cleanup();
    serve({ version: "1.5.0" });
    show();
    expect(await screen.findByTestId("template-update-line")).toHaveTextContent("Schedule manager 1.5.0 is available");
  });

  it("still shows, and Not now still hides it, when the browser's storage throws", async () => {
    vi.spyOn(Storage.prototype, "getItem").mockImplementation(() => {
      throw new Error("blocked");
    });
    vi.spyOn(Storage.prototype, "setItem").mockImplementation(() => {
      throw new Error("blocked");
    });
    serve();
    show();
    fireEvent.click(await screen.findByRole("button", { name: "Not now" }));
    expect(line()).toBeNull();
  });

  it("is not shown, and the template status is not read, while the agent is up to date", async () => {
    const { template } = serve({ needsUpdate: false });
    show();
    // The composer is up.
    await screen.findByLabelText("Message", { selector: "textarea" });
    await settle();
    expect(line()).toBeNull();
    expect(template).not.toHaveBeenCalled();
  });

  it.each([
    ["an archived conversation", { archived: true }, {}],
    ["another member's direct conversation", { ownerView: "Bob Builder", ownDirect: false }, {}],
    ["emergency read access", { emergency: true, ownDirect: false }, {}],
    ["a BYO agent", {}, { kind: "byo" }],
  ])("is not shown in %s", async (_name, props, over) => {
    serve(over);
    show(props);
    await screen.findByRole("region", { name: "Chat" });
    await settle();
    expect(line()).toBeNull();
  });
});
