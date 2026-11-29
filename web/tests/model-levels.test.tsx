import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { readFileSync } from "node:fs";
import { join } from "node:path";
import { beforeEach, describe, expect, it, vi } from "vitest";

import { diffFingerprints } from "@/components/agents/evals/fingerprint-diff";
import { InstructionsTab } from "@/components/agents/instructions-tab";
import { ModelReadinessSection } from "@/components/agents/model-readiness";
import { MessageGroup } from "@/components/chat/message-group";
import type { TranscriptEvent } from "@/lib/api/conversations";
import type { components } from "@/lib/api/schema";
import type { Agent } from "@/lib/api/queries";
import { emptyTranscript, type TranscriptState } from "@/lib/chat/transcript";
import { json } from "./support/api";
import { wrap as wrapWith } from "./support/render";

// P6-MIX-3 (D-468, D-528, C-1207, C-1209, C-1210): each of Large, Medium and Small is a key and a model. A person only
// ever sees sizes, keys and models: nothing names the component that carries the requests, and no prefixed id shows.

vi.mock("next/link", () => ({ default: ({ children, href }: { children: React.ReactNode; href?: string }) => <a href={href}>{children}</a> }));
vi.mock("next/navigation", () => ({
  useParams: () => ({ org: "acme", ws: "ops", handle: "scout" }),
  useRouter: () => ({ replace: vi.fn(), push: vi.fn() }),
  usePathname: () => "/o/acme/w/ops/agents/scout",
  useSearchParams: () => new URLSearchParams(),
}));

const wrap = (ui: React.ReactNode) => wrapWith(ui, { moreControls: true });

const agent = (over: Partial<Agent> = {}): Agent =>
  ({
    id: "a1", org_id: "o1", workspace_id: "w1", handle: "bot", name: "Bot", kind: "hosted",
    is_default: false, harness: "claude-code", model_provider: "litellm", model_endpoint_id: "gw", model_id: "claude-sonnet",
    effort: null, proactive_messaging: "ask", brief: "", avatar_url: null, subagent_model: "inherit", model_roles: null,
    created_at: "2026-01-01T00:00:00Z", updated_at: "2026-01-01T00:00:00Z",
    ...over,
  }) as Agent;

const item = (model_id: string, harness_model_id = model_id, display_name: string | null = null) => ({ model_id, harness_model_id, display_name });
const group = (secret_id: string, key_name: string, over: Record<string, unknown> = {}) => ({
  secret_id, key_name, scope: "workspace", endpoint_id: "gw", provider: "litellm", default_key: false, prefix: null, translated: false, items: [], error: null,
  ...over,
});
/** A mixed listing: the default key, a second key (with a translated one before a native one) and a key that failed. */
const byKey = (over: unknown[] | null = null) => ({
  dialect: "anthropic_messages",
  groups: over ?? [
    group("k-def", "Team", { default_key: true, items: [item("claude-sonnet"), item("claude-opus", "claude-opus", "Claude Opus")] }),
    group("k-tr", "Other format", { prefix: "other-format", translated: true, items: [item("gpt-5", "other-format:gpt-5")] }),
    group("k-me", "personal", { prefix: "personal", items: [item("claude-opus-4-5", "personal:claude-opus-4-5"), item("llama3:8b", "personal:llama3:8b", "Llama 3")] }),
    group("k-bad", "Broken", { prefix: "broken", error: "llm_endpoint_unreachable" }),
  ],
});

type RoleViewFixture = components["schemas"]["RoleView"];
const roleView = (over: Partial<RoleViewFixture> = {}): RoleViewFixture => ({
  model_id: null, source: "none", warning: null, harness_model_id: null, secret_id: null, key_name: null, endpoint_id: null, provider: null, default_key: false,
  ...over,
});
const keyView = (secret_id: string, name: string, over: Record<string, unknown> = {}) => ({
  secret_id, name, scope: "workspace", endpoint_id: "gw", provider: "litellm", usable: true, reason: null, ...over,
});
const readiness = (dflt: Record<string, unknown> = {}, over: Record<string, unknown> = {}) => ({
  harness: "claude-code",
  override_dropped: false,
  warnings: [],
  keys: [keyView("k-def", "Team"), keyView("k-me", "personal"), keyView("k-bad", "Broken", { usable: false, reason: "not_active" })],
  default: {
    endpoint_id: "gw", model_id: "claude-sonnet", provider: "litellm", source: "override", secret_id: "k-def", key_name: "Team",
    roles: {
      large: roleView({ model_id: "claude-opus-4-5", source: "agent", harness_model_id: "personal:claude-opus-4-5", secret_id: "k-me", key_name: "personal", endpoint_id: "gw", provider: "litellm" }),
      medium: roleView({ model_id: "claude-sonnet", source: "endpoint", harness_model_id: "claude-sonnet", secret_id: "k-def", key_name: "Team", endpoint_id: "gw", provider: "litellm", default_key: true }),
      small: roleView(),
    },
    roles_dropped: [], roles_dropped_reasons: {}, subagent_model: "large", subagent_warning: null,
    ...dflt,
  },
  ...over,
});
const harnesses = (roles: string[] = ["large", "medium", "small"]) => ({
  default: "claude-code",
  items: [{ id: "claude-code", display_name: "Claude Code", available: true, dialects: [], model_roles: roles }],
});
const models = {
  items: [
    { endpoint_id: "gw", model_id: "claude-sonnet", provider: "litellm", dialects: [] },
    { endpoint_id: "gw", model_id: "claude-opus", provider: "litellm", dialects: [] },
  ],
};

const calls: { method: string; path: string; body?: unknown }[] = [];
function mockFetch(routes: Record<string, () => Response>) {
  vi.stubGlobal(
    "fetch",
    vi.fn(async (input: Request | string | URL, init?: RequestInit) => {
      const req = input instanceof Request ? input : null;
      const url = new URL(req ? req.url : String(input), "http://localhost");
      const method = req?.method ?? init?.method ?? "GET";
      const body = req && method !== "GET" ? await req.clone().json().catch(() => undefined) : undefined;
      calls.push({ method, path: url.pathname, body });
      const h = routes[`${method} ${url.pathname}`];
      return h ? h() : json(404, { error: { code: "not_found", message: "nf" } });
    }),
  );
}
const routes = (over: Record<string, () => Response> = {}) => ({
  "GET /v1/agents/a1/models": () => json(200, models),
  "GET /v1/agents/a1/models/by-key": () => json(200, byKey()),
  "GET /v1/harnesses": () => json(200, harnesses()),
  "GET /v1/agents/a1/model-readiness": () => json(200, readiness()),
  "PATCH /v1/agents/a1": () => json(200, agent()),
  ...over,
});

beforeEach(() => {
  calls.length = 0;
});
const patches = () => calls.filter((c) => c.method === "PATCH");
const listingCalls = () => calls.filter((c) => c.path === "/v1/agents/a1/models/by-key");

/** A size select once the grouped listing has loaded into it. */
async function size(name: string): Promise<HTMLSelectElement> {
  const el = (await screen.findByLabelText(name)) as HTMLSelectElement;
  await waitFor(() => expect(el.querySelector("optgroup")).not.toBeNull());
  return el;
}
const optionTexts = (el: Element) => [...el.querySelectorAll("option")].map((o) => o.textContent);
const choose = (el: HTMLSelectElement, text: string) => {
  const option = [...el.querySelectorAll("option")].find((o) => o.textContent === text);
  if (!option) throw new Error(`no option ${text}: ${optionTexts(el).join(", ")}`);
  fireEvent.change(el, { target: { value: option.value } });
};

/** No page text names the component, and no `<prefix>:` id of the mixed fixture is shown. */
function expectTransparent() {
  const text = [
    document.body.textContent ?? "",
    ...[...document.body.querySelectorAll("[title], [aria-label], optgroup")].flatMap((e) => [e.getAttribute("title"), e.getAttribute("aria-label"), e.getAttribute("label")]),
  ].join("\n");
  expect(text).not.toMatch(/router/i);
  expect(text).not.toMatch(/(personal|other-format|broken):[a-z0-9]/i);
}

describe("Instructions: model sizes from several keys (P6-MIX-3)", () => {
  it("lists every key's models grouped by key: the default key first and marked, translated keys last, a failed key as one disabled option", async () => {
    mockFetch(routes());
    wrap(<InstructionsTab agent={agent()} wsId="w1" />);
    const large = await size("Strongest model");
    const groups = [...large.querySelectorAll("optgroup")];
    expect(groups.map((g) => g.label)).toEqual(["Team (default key)", "personal", "Broken", "Other format"]);
    expect(optionTexts(groups[0]!)).toEqual(["claude-sonnet", "Claude Opus"]);
    expect(optionTexts(groups[1]!)).toEqual(["personal · claude-opus-4-5", "personal · Llama 3"]);
    expect(optionTexts(groups[2]!)).toEqual(["Couldn't list this key's models"]);
    expect(groups[2]!.querySelector("option")!.disabled).toBe(true);
    expect(optionTexts(groups[3]!)).toEqual(["Other format · gpt-5 (other format)"]);
    expect(within(large).getAllByRole("option")[0]).toHaveTextContent("Same as the default");
    expect(
      screen.getByText("This key's models are reached through a different API format. Some features, such as prompt caching, are lost, so long conversations can cost more."),
    ).toBeInTheDocument();
    // Subagents use stays a pointer to a size.
    expect(optionTexts(screen.getByLabelText("Subagents use"))).toEqual(["Same as the default", "Strongest model", "Everyday model", "Fastest model"]);
    expectTransparent();
  });

  it("says nothing about another format when no key is translated", async () => {
    mockFetch(routes({ "GET /v1/agents/a1/models/by-key": () => json(200, byKey([group("k-def", "Team", { default_key: true, items: [item("claude-sonnet")] })])) }));
    wrap(<InstructionsTab agent={agent()} wsId="w1" />);
    await size("Strongest model");
    expect(screen.queryByText(/different API format/)).toBeNull();
  });

  it("saves a size on another key and one on the default key, and clears a size, without touching Subagents use", async () => {
    mockFetch(routes());
    const stored = agent({ model_roles: { large: null, medium: null, small: { secret_id: "k-def", model: "claude-sonnet" } }, subagent_model: "small" });
    wrap(<InstructionsTab agent={stored} wsId="w1" />);
    choose(await size("Strongest model"), "personal · claude-opus-4-5");
    choose(screen.getByLabelText("Everyday model") as HTMLSelectElement, "Claude Opus");
    fireEvent.change(screen.getByLabelText("Fastest model"), { target: { value: "" } });
    fireEvent.click(screen.getByRole("button", { name: "Save" }));
    await waitFor(() => expect(patches()).toHaveLength(1));
    expect((patches()[0]!.body as { model_roles: unknown }).model_roles).toEqual({
      large: { secret_id: "k-me", model: "claude-opus-4-5" },
      medium: { secret_id: "k-def", model: "claude-opus" },
    });
    expect(patches()[0]!.body).not.toHaveProperty("subagent_model");
  });

  it("keeps a model whose id contains a colon whole, and sends null when every size is cleared", async () => {
    mockFetch(routes());
    wrap(<InstructionsTab agent={agent()} wsId="w1" />);
    choose(await size("Fastest model"), "personal · Llama 3");
    fireEvent.click(screen.getByRole("button", { name: "Save" }));
    await waitFor(() => expect(patches()).toHaveLength(1));
    expect((patches()[0]!.body as { model_roles: unknown }).model_roles).toEqual({ small: { secret_id: "k-me", model: "llama3:8b" } });
    cleanup();
    calls.length = 0;
    wrap(<InstructionsTab agent={agent({ model_roles: { large: { secret_id: "k-me", model: "claude-opus-4-5" }, medium: null, small: null } })} wsId="w1" />);
    await size("Strongest model");
    fireEvent.change(screen.getByLabelText("Strongest model"), { target: { value: "" } });
    fireEvent.click(screen.getByRole("button", { name: "Save" }));
    await waitFor(() => expect(patches()).toHaveLength(1));
    expect(patches()[0]!.body).toMatchObject({ model_roles: null });
  });

  it("keeps a stored size whose key or model is not listed selected, so saving another field never clears it", async () => {
    mockFetch(routes());
    const stored = agent({
      model_roles: { large: { secret_id: "k-gone", model: "old-model" }, medium: { secret_id: "k-bad", model: "claude-sonnet" }, small: null },
    });
    wrap(<InstructionsTab agent={stored} wsId="w1" />);
    const large = await size("Strongest model");
    expect(large.selectedOptions[0]).toHaveTextContent("old-model (not available now)");
    // The same model id under another key does not stand in for it.
    expect((screen.getByLabelText("Everyday model") as HTMLSelectElement).selectedOptions[0]).toHaveTextContent("claude-sonnet (not available now)");
    fireEvent.change(screen.getByLabelText("Instructions"), { target: { value: "Changed" } });
    fireEvent.click(screen.getByRole("button", { name: "Save" }));
    await waitFor(() => expect(patches()).toHaveLength(1));
    expect(patches()[0]!.body).not.toHaveProperty("model_roles");
    // Changing another size keeps both unlisted ones as they were.
    choose(screen.getByLabelText("Fastest model") as HTMLSelectElement, "claude-sonnet");
    fireEvent.click(screen.getByRole("button", { name: "Save" }));
    await waitFor(() => expect(patches()).toHaveLength(2));
    expect((patches()[1]!.body as { model_roles: unknown }).model_roles).toEqual({
      large: { secret_id: "k-gone", model: "old-model" },
      medium: { secret_id: "k-bad", model: "claude-sonnet" },
      small: { secret_id: "k-def", model: "claude-sonnet" },
    });
  });

  it("keeps the stored sizes when the listing fails", async () => {
    mockFetch(routes({ "GET /v1/agents/a1/models/by-key": () => json(500, { error: { code: "internal", message: "boom" } }) }));
    wrap(<InstructionsTab agent={agent({ model_roles: { large: { secret_id: "k-me", model: "claude-opus-4-5" }, medium: null, small: null } })} wsId="w1" />);
    expect(await screen.findByText("Couldn't list your keys' models.")).toBeInTheDocument();
    expect((screen.getByLabelText("Strongest model") as HTMLSelectElement).selectedOptions[0]).toHaveTextContent("claude-opus-4-5 (not available now)");
    expect(screen.queryByRole("button", { name: "Save" })).toBeNull();
  });

  it("asks for the listing again when the saved default model changes", async () => {
    mockFetch(routes());
    const qc = new QueryClient({ defaultOptions: { queries: { retry: false, staleTime: 30_000 } } });
    const { seedMoreControls } = await import("./support/render");
    seedMoreControls(qc);
    const ui = (a: Agent) => (
      <QueryClientProvider client={qc}>
        <InstructionsTab agent={a} wsId="w1" />
      </QueryClientProvider>
    );
    const view = render(ui(agent()));
    await size("Strongest model");
    expect(listingCalls()).toHaveLength(1);
    view.rerender(ui(agent({ model_id: "claude-opus" })));
    await waitFor(() => expect(listingCalls()).toHaveLength(2));
  });

  it("fetches no listing for a program that maps no sizes", async () => {
    mockFetch(routes({ "GET /v1/harnesses": () => json(200, harnesses([])) }));
    wrap(<InstructionsTab agent={agent()} wsId="w1" />);
    expect(await screen.findByTestId("roles-not-used")).toHaveTextContent("Not used by Claude Code.");
    expect(listingCalls()).toHaveLength(0);
  });

  const refusals: [string, Record<string, unknown>, string][] = [
    ["model_level_key_unusable", { secret_id: "k-me", reason: "not_active" }, "Strongest model's key (personal) can't be used now: the key is not active (a pending proposal or a rejected one)."],
    ["model_level_key_unusable", { secret_id: "k-me", reason: "not_granted" }, "Strongest model's key (personal) can't be used now: it is not given to this agent."],
    ["model_level_key_unusable", { secret_id: "k-me", reason: "llm_key_invalid" }, "Strongest model's key (personal) can't be used now: it was refused by its AI service."],
    ["model_level_key_unusable", { secret_id: "k-me", reason: "something_new" }, "Strongest model's key (personal) can't be used now: it isn't usable."],
    ["model_level_dialect_mismatch", { secret_id: "k-me", dialect: "anthropic_messages" }, "Strongest model needs a key whose AI service speaks the format Claude Code uses. personal doesn't."],
    ["model_level_id_collision", { harness_model_id: "personal:claude-opus-4-5" }, "personal's name clashes with a model of the default key. Rename the key to use it here."],
  ];
  for (const [code, details, sentence] of refusals) {
    it(`puts ${code} (${String(details.reason ?? "")}) at its size in words about sizes, keys and models`, async () => {
      mockFetch(
        routes({
          "PATCH /v1/agents/a1": () => json(422, { error: { code, message: "router said personal:claude-opus-4-5", details: { field: "model_roles.large", ...details } } }),
        }),
      );
      wrap(<InstructionsTab agent={agent()} wsId="w1" />);
      choose(await size("Strongest model"), "personal · claude-opus-4-5");
      fireEvent.click(screen.getByRole("button", { name: "Save" }));
      expect(await screen.findByText(sentence)).toBeInTheDocument();
      expect(screen.getByLabelText("Strongest model")).toHaveAttribute("aria-invalid", "true");
      expect(screen.getByLabelText("Everyday model")).not.toHaveAttribute("aria-invalid", "true");
      expect(document.getElementById("a-role-large-error")).toHaveTextContent(sentence);
      expectTransparent();
    });
  }

  it("puts model_roles_invalid at the group", async () => {
    mockFetch(routes({ "PATCH /v1/agents/a1": () => json(422, { error: { code: "model_roles_invalid", message: "Model sizes now name a key and a model.", details: { field: "model_roles" } } }) }));
    wrap(<InstructionsTab agent={agent()} wsId="w1" />);
    choose(await size("Strongest model"), "Claude Opus");
    fireEvent.click(screen.getByRole("button", { name: "Save" }));
    const sentence = "These sizes couldn't be saved. Reload the page and choose again.";
    const alert = await screen.findByText(sentence);
    expect(within(screen.getByRole("group", { name: "Models for different jobs" })).getByText(sentence)).toBe(alert);
    for (const label of ["Strongest model", "Everyday model", "Fastest model", "Model"]) {
      expect(screen.getByLabelText(label)).not.toHaveAttribute("aria-invalid", "true");
    }
    expect(screen.queryByText("Model sizes now name a key and a model.")).toBeNull();
  });
});

describe("Instructions: one line under a size that can't be used now (P6-MIX-3, D-385)", () => {
  const stored = (large: { secret_id: string; model: string } | null = { secret_id: "k-me", model: "claude-opus-4-5" }) =>
    agent({ model_roles: { large, medium: null, small: null } });
  const dropped = (reason: string) => () => json(200, readiness({ roles_dropped: ["large"], roles_dropped_reasons: { large: reason } }));
  const problems = () => screen.queryAllByTestId("size-problem");

  const cases: [string, string][] = [
    ["not_granted", "Strongest model can't be used: its key personal is no longer given to this agent. Pick another key or model."],
    ["dialect", "Strongest model can't be used: the AI service of its key personal no longer speaks the format Claude Code uses. Pick another key or model."],
    ["not_allowed", "Strongest model can't be used: claude-opus-4-5 is no longer allowed with its key personal. Pick another key or model."],
    ["not_active", "Strongest model can't be used: its key personal isn't usable, because the key is not active (a pending proposal or a rejected one). Pick another key or model."],
    ["something_new", "Strongest model can't be used: its key personal isn't usable. Pick another key or model."],
  ];
  for (const [reason, sentence] of cases) {
    it(`says it under that size only: ${reason}`, async () => {
      mockFetch(routes({ "GET /v1/agents/a1/model-readiness": dropped(reason) }));
      wrap(<InstructionsTab agent={stored()} wsId="w1" />);
      const large = await size("Strongest model");
      const line = await screen.findByTestId("size-problem");
      expect(line).toHaveTextContent(sentence);
      expect(problems()).toHaveLength(1);
      // It belongs to its picker: between it and the next one, and read out with it.
      expect(large.getAttribute("aria-describedby")?.split(" ")).toContain(line.id);
      expect(large.compareDocumentPosition(line) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
      expect(line.compareDocumentPosition(screen.getByLabelText("Everyday model")) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
      // No readiness list and no role warnings come with it.
      expect(screen.queryByRole("list", { name: "Model roles" })).toBeNull();
      expect(screen.queryAllByTestId("role-warning")).toHaveLength(0);
      expectTransparent();
    });
  }

  it("names no key when nothing the page holds knows its name any more", async () => {
    mockFetch(routes({ "GET /v1/agents/a1/model-readiness": dropped("not_granted") }));
    wrap(<InstructionsTab agent={stored({ secret_id: "k-gone", model: "old-model" })} wsId="w1" />);
    expect(await screen.findByTestId("size-problem")).toHaveTextContent(
      "Strongest model can't be used: its key is no longer given to this agent. Pick another key or model.",
    );
  });

  // (FIX-307) A dropped size's key is named from readiness, which knows it after the grant is gone.
  it("names a dropped size's key from readiness once nothing else on the page knows it", async () => {
    mockFetch(
      routes({
        "GET /v1/agents/a1/model-readiness": () =>
          json(200, readiness({ roles_dropped: ["large"], roles_dropped_reasons: { large: "not_granted" }, roles_dropped_keys: { large: { secret_id: "k-gone", key_name: "Team LiteLLM" } } })),
      }),
    );
    wrap(<InstructionsTab agent={stored({ secret_id: "k-gone", model: "old-model" })} wsId="w1" />);
    expect(await screen.findByTestId("size-problem")).toHaveTextContent(
      "Strongest model can't be used: its key Team LiteLLM is no longer given to this agent. Pick another key or model.",
    );
    expectTransparent();
  });

  // (FIX-307) A model the key no longer lists is still used, and the person is told at its size.
  it("says a size's key doesn't list its model any more, until another one is picked", async () => {
    const gone = readiness();
    gone.default.roles.large = { ...gone.default.roles.large, warning: "role_not_served" };
    mockFetch(routes({ "GET /v1/agents/a1/model-readiness": () => json(200, gone) }));
    wrap(<InstructionsTab agent={stored()} wsId="w1" />);
    const large = await size("Strongest model");
    const line = await screen.findByTestId("size-problem");
    expect(line).toHaveTextContent("Strongest model: personal doesn't list claude-opus-4-5 any more. Pick another model.");
    expect(problems()).toHaveLength(1);
    expect(large.getAttribute("aria-describedby")?.split(" ")).toContain(line.id);
    expectTransparent();
    choose(large, "Claude Opus");
    expect(problems()).toHaveLength(0);
  });

  it("goes once another model is picked, and shows nothing for sizes that are fine, warned or not set by the agent", async () => {
    mockFetch(routes({ "GET /v1/agents/a1/model-readiness": dropped("not_granted") }));
    wrap(<InstructionsTab agent={stored()} wsId="w1" />);
    await screen.findByTestId("size-problem");
    choose(await size("Strongest model"), "Claude Opus");
    expect(problems()).toHaveLength(0);
    cleanup();
    // Fine sizes, a role warning of the endpoint's, and a drop for a size the agent no longer holds: no line.
    const quiet = readiness({ roles_dropped: ["small"], roles_dropped_reasons: { small: "not_granted" } });
    quiet.default.roles.large = { ...quiet.default.roles.large, source: "endpoint", warning: "role_not_served" };
    quiet.default.roles.medium = { ...quiet.default.roles.medium, source: "none", model_id: null, warning: "role_not_allowed" };
    mockFetch(routes({ "GET /v1/agents/a1/model-readiness": () => json(200, quiet) }));
    wrap(<InstructionsTab agent={stored()} wsId="w1" />);
    await size("Strongest model");
    await waitFor(() => expect(calls.some((c) => c.path.endsWith("/model-readiness"))).toBe(true));
    await new Promise((r) => setTimeout(r, 50));
    expect(problems()).toHaveLength(0);
  });

  it("asks readiness again after a save, so the line never outlives the choice it was about", async () => {
    let saved = false;
    mockFetch(
      routes({
        "GET /v1/agents/a1/model-readiness": () => (saved ? json(200, readiness()) : dropped("not_granted")()),
        "PATCH /v1/agents/a1": () => {
          saved = true;
          return json(200, agent());
        },
      }),
    );
    wrap(<InstructionsTab agent={stored()} wsId="w1" />);
    await screen.findByTestId("size-problem");
    choose(await size("Strongest model"), "Claude Opus");
    fireEvent.click(screen.getByRole("button", { name: "Save" }));
    await waitFor(() => expect(calls.filter((c) => c.path.endsWith("/model-readiness"))).toHaveLength(2));
  });
});

describe("Model readiness: each size names its key (P6-MIX-3, C-1209)", () => {
  const section = () => wrap(<ModelReadinessSection agentId="a1" base="/o/acme/w/ops" />);
  const lines = async () => {
    const list = await screen.findByRole("list", { name: "Model roles" });
    return within(list).getAllByRole("listitem").map((li) => li.textContent);
  };

  it("names the default key and each size's key", async () => {
    mockFetch(routes());
    section();
    expect(await screen.findByTestId("next-model")).toHaveTextContent("The next turn uses claude-sonnet from the key Team");
    expect(await lines()).toEqual([
      "Strongest model: claude-opus-4-5, from the key personalset on this agent",
      "Everyday model: claude-sonnet, from the key Teamfrom the endpoint",
      "Fastest model: nonenot set",
    ]);
    expectTransparent();
  });

  const reasons: [string, string][] = [
    ["not_granted", "its key is no longer given to this agent"],
    ["dialect", "its key's AI service no longer speaks the program's format"],
    ["not_allowed", "the model is no longer allowed"],
    ["provider_disabled", "the endpoint's provider is disabled on this instance"],
  ];
  for (const [reason, words] of reasons) {
    it(`says why a size was left out: ${reason}`, async () => {
      mockFetch(routes({ "GET /v1/agents/a1/model-readiness": () => json(200, readiness({ roles_dropped: ["small"], roles_dropped_reasons: { small: reason } })) }));
      section();
      await screen.findByTestId("next-model");
      expect(screen.getByTestId("role-warning")).toHaveTextContent(
        `The Fastest model set for this agent is no longer usable, so the next turn leaves it out: ${words}. Choose another.`,
      );
      expectTransparent();
    });
  }

  it("says a size or the default is reached through a different API format, only when the API says so", async () => {
    const mixed = readiness({ translated: true });
    mixed.default.roles.large = roleView({ model_id: "gpt-5", source: "agent", secret_id: "k-tr", key_name: "Other format", harness_model_id: "other-format:gpt-5", warning: "translated" });
    mockFetch(routes({ "GET /v1/agents/a1/model-readiness": () => json(200, { ...mixed, warnings: ["translated"] }) }));
    section();
    expect(await screen.findByTestId("next-model")).toHaveTextContent("reached through a different API format");
    const all = await lines();
    expect(all[0]).toContain("Strongest model: gpt-5, from the key Other format");
    expect(all[0]).toContain("reached through a different API format");
    expect(all[1]).not.toContain("different API format");
    // The flag is words beside the line, never a warning of its own ("is not set", or the raw value).
    expect(screen.queryAllByTestId("role-warning")).toHaveLength(0);
    expect(screen.queryAllByTestId("readiness-warning")).toHaveLength(0);
    expectTransparent();
    cleanup();
    mockFetch(routes());
    section();
    await screen.findByTestId("next-model");
    expect(screen.queryByText(/different API format/)).toBeNull();
  });
});

describe("chat: the computer could not reach its AI models (C-1212)", () => {
  const ev = (seq: number, type: string, payload: Record<string, unknown>): TranscriptEvent =>
    ({ seq, type, ts: "2026-11-29T10:00:00Z", payload }) as TranscriptEvent;
  const state: TranscriptState = {
    ...emptyTranscript,
    events: [ev(1, "turn.queued", { turn_id: "t1", text: "hello" }), ev(2, "error", { turn_id: "t1", code: "model_connection_unavailable", message: "the connection failed" })],
  };
  const row = {
    kind: "group" as const, key: "g", side: "agent" as const, senderKey: "agent", name: "", door: "", ts: "2026-11-29T10:00:00Z",
    blocks: [{ kind: "error" as const, ev: state.events[1]! }],
  };
  const chat = (frozen = false) => <MessageGroup row={row} state={state} wsId="w1" base="/o/acme/w/ops" convId="c1" agent={{ id: "a1", name: "Scout", frozen }} />;
  const chatRoutes = (over: Record<string, unknown> = {}) => ({
    "GET /v1/workspaces/w1": () => json(200, { id: "w1", org_id: "o1", my_role: "owner", ...over }),
    "POST /v1/agents/a1/restart": () => json(202, { agent_id: "a1", state: "stopping" }),
  });

  it("names the agent and restarts its computer after a confirmation", async () => {
    mockFetch(chatRoutes());
    wrap(chat());
    expect(await screen.findByRole("alert")).toHaveTextContent("Scout's computer couldn't reach its AI models. Restart the computer.");
    fireEvent.click(await screen.findByRole("button", { name: "Restart" }));
    const dialog = await screen.findByRole("dialog", { name: "Restart this computer?" });
    expect(calls.some((c) => c.method === "POST")).toBe(false);
    fireEvent.click(within(dialog).getByRole("button", { name: "Restart" }));
    await waitFor(() => expect(calls.some((c) => c.method === "POST" && c.path === "/v1/agents/a1/restart")).toBe(true));
    expectTransparent();
  });

  it("offers no restart for a frozen agent or an emergency reader", async () => {
    mockFetch(chatRoutes());
    wrap(chat(true));
    expect(await screen.findByRole("alert")).toHaveTextContent("couldn't reach its AI models");
    expect(screen.queryByRole("button", { name: "Restart" })).toBeNull();
    cleanup();
    mockFetch(chatRoutes({ emergency_reader: true }));
    wrap(chat());
    // Once the workspace has answered (the role is what decides), there is still no button.
    await waitFor(() => expect(calls.some((c) => c.path === "/v1/workspaces/w1")).toBe(true));
    await new Promise((r) => setTimeout(r, 50));
    expect(screen.queryByRole("button", { name: "Restart" })).toBeNull();
  });
});

describe("Tests page: a size's change of key reads in words (C-1208)", () => {
  it("uses the size names and names the key", () => {
    const fp = (large: unknown, subagent = "inherit") => ({ model_roles: { large, medium: { model: "m", key: null }, small: null }, subagent_model: subagent });
    const diff = diffFingerprints(fp({ model: "claude-big", key: null }), {
      ...fp({ model: "claude-big", key: "personal" }, "large"),
      model_roles: { large: { model: "claude-big", key: "personal" }, medium: { model: "m2", key: null }, small: { model: "s", key: null } },
    });
    expect(diff.map((c) => [c.field, c.before, c.after])).toEqual([
      ["Strongest model", "claude-big", "claude-big (key personal)"],
      ["Everyday model", "m", "m2"],
      ["Fastest model", "not set", "s"],
      ["Subagent model", "Same as the default", "Strongest model"],
    ]);
  });
});

describe("nothing names the component that carries the requests (D-528(p))", () => {
  const files = [
    "src/lib/model-roles.ts",
    "src/lib/chat/transcript.ts",
    "src/components/agents/model-roles-fields.tsx",
    "src/components/agents/instructions-tab.tsx",
    "src/components/agents/model-readiness.tsx",
    "src/components/agents/evals/fingerprint-diff.ts",
    "src/components/chat/status-rows.tsx",
  ];
  it.each(files)("%s never says router", (file) => {
    expect(readFileSync(join(__dirname, "..", file), "utf8")).not.toMatch(/router/i);
  });
});
