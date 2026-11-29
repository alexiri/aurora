import { cleanup, fireEvent, screen, waitFor, within } from "@testing-library/react";
import { beforeEach, describe, expect, it, vi } from "vitest";

import { InstructionsTab } from "@/components/agents/instructions-tab";
import type { Agent } from "@/lib/api/queries";
import { wrap as wrapWith } from "./support/render";

// The model roles, effort and agent program are Expert (D-406): these tests run with "Show more controls" on.
const wrap = (ui: React.ReactNode) => wrapWith(ui, { moreControls: true });
import { json } from "./support/api";

vi.mock("next/link", () => ({ default: ({ children }: { children: React.ReactNode }) => <a>{children}</a> }));

const agent = (over: Partial<Agent> = {}): Agent =>
  ({
    id: "a1", org_id: "o1", workspace_id: "w1", handle: "bot", name: "Bot", kind: "hosted",
    is_default: false, harness: "claude-code", model_provider: "litellm", model_endpoint_id: "gw", model_id: "claude-sonnet",
    effort: null, proactive_messaging: "ask", brief: "", avatar_url: null, subagent_model: "inherit", model_roles: null,
    created_at: "2026-01-01T00:00:00Z", updated_at: "2026-01-01T00:00:00Z",
    ...over,
  }) as Agent;

const models = {
  items: [
    { endpoint_id: "gw", model_id: "claude-opus", provider: "litellm", dialects: [] },
    { endpoint_id: "gw", model_id: "claude-sonnet", provider: "litellm", dialects: [] },
    { endpoint_id: "other", model_id: "elsewhere", provider: "litellm", dialects: [] },
  ],
};
/** (P6-MIX-3, C-1210) The sizes' lists: the default key's models, and a second key's. */
const keyGroup = (secret_id: string, key_name: string, ids: string[], over: Record<string, unknown> = {}) => ({
  secret_id, key_name, scope: "workspace", endpoint_id: "gw", provider: "litellm", default_key: false, prefix: null, translated: false, error: null,
  items: ids.map((id) => ({ model_id: id, harness_model_id: id, display_name: null })),
  ...over,
});
const byKey = {
  dialect: "anthropic_messages",
  groups: [keyGroup("key-default", "Team", ["claude-opus", "claude-sonnet"], { default_key: true }), keyGroup("key-other", "Other", ["claude-opus"], { prefix: "other" })],
};
/** The option value of a size: the key and the model. */
const pick = (model: string, secret = "key-default") => `${secret}\u0000${model}`;
const harnesses = (roles: string[]) => ({
  default: "claude-code",
  items: [
    { id: "claude-code", display_name: "Claude Code", available: true, dialects: [], model_roles: ["large", "medium", "small"] },
    { id: "codex", display_name: "Codex", available: true, dialects: [], model_roles: roles },
  ],
});
const view = (model_id: string | null, source: string, warning: string | null = null) => ({ model_id, source, warning });
const readiness = (over: Record<string, unknown> = {}) => ({
  keys: [],
  override_dropped: false,
  default: {
    endpoint_id: "gw", model_id: "claude-sonnet", provider: "litellm", source: "override",
    secret_id: "key-default", key_name: "Team",
    roles:{ large: view("claude-opus", "endpoint"), medium: view(null, "none", "role_unset"), small: view(null, "none", "role_unset") },
    roles_dropped: [], subagent_model: "inherit", subagent_warning: null,
    ...over,
  },
});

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
const base = (roles: string[] = ["large", "medium", "small"]) => ({
  "GET /v1/agents/a1/models": () => json(200, models),
  "GET /v1/agents/a1/models/by-key": () => json(200, byKey),
  "GET /v1/harnesses": () => json(200, harnesses(roles)),
  "GET /v1/agents/a1/model-readiness": () => json(200, readiness()),
});

beforeEach(() => {
  calls.length = 0;
});
const patches = () => calls.filter((c) => c.method === "PATCH");
/** A role select once the keys' models have loaded into it. */
async function roleSelect(name: string): Promise<HTMLSelectElement> {
  const el = (await screen.findByLabelText(name)) as HTMLSelectElement;
  // The grouped list, not the stored choice's own option, which is there while it loads.
  await waitFor(() => expect(el.querySelector("optgroup")).not.toBeNull());
  expect(within(el).getByRole("option", { name: "claude-opus" })).toBeInTheDocument();
  return el;
}

describe("Instructions: model roles (P5-MODELS-3)", () => {
  it("labels the default model, lists the keys' models per role named by what they do (behaviour-5)", async () => {
    mockFetch(base());
    wrap(<InstructionsTab agent={agent()} wsId="w1" />);
    expect(screen.getByLabelText("Model")).toBeInTheDocument();
    expect(screen.getByText("The model Bot starts with.")).toBeInTheDocument();
    expect(screen.getByText("Advanced is for admins and power users. Most people never need it.")).toBeInTheDocument();
    const large = await roleSelect("Strongest model");
    expect(screen.getByLabelText("Everyday model")).toBeInTheDocument();
    expect(screen.getByLabelText("Fastest model")).toBeInTheDocument();
    const names = within(large).getAllByRole("option").map((o) => o.textContent);
    expect(names).toContain("claude-opus");
    expect(names).not.toContain("elsewhere");
    // An unset role is "Same as the default", never "Use the endpoint's setting (none)"; no "(litellm)" suffix on models.
    for (const label of ["Strongest model", "Everyday model", "Fastest model"]) {
      expect(within(screen.getByLabelText(label)).getByRole("option", { name: "Same as the default" })).toBeInTheDocument();
    }
    expect(document.body.textContent).not.toMatch(/endpoint's setting|\(litellm\)|\(opus\)|\(none\)/);
    // (P5-POLISH-6, D-385) The role warnings are not on this page; the endpoint shows them.
    expect(screen.queryAllByTestId("role-warning")).toHaveLength(0);
  });

  it("saves a size with its key and the subagent default", async () => {
    mockFetch({ ...base(), "PATCH /v1/agents/a1": () => json(200, agent()) });
    wrap(<InstructionsTab agent={agent()} wsId="w1" />);
    fireEvent.change(await roleSelect("Fastest model"), { target: { value: pick("claude-sonnet") } });
    fireEvent.change(screen.getByLabelText("Subagents use"), { target: { value: "small" } });
    fireEvent.click(screen.getByRole("button", { name: "Save" }));
    await waitFor(() => expect(patches()).toHaveLength(1));
    expect((patches()[0]!.body as { model_roles: unknown }).model_roles).toEqual({ small: { secret_id: "key-default", model: "claude-sonnet" } });
    expect(patches()[0]!.body).toMatchObject({ subagent_model: "small" });
  });

  it("keeps the key of a size that was not changed (P6-MIX-1)", async () => {
    mockFetch({ ...base(), "PATCH /v1/agents/a1": () => json(200, agent()) });
    const stored = agent({ model_roles: { large: { secret_id: "key-other", model: "claude-opus" }, medium: null, small: null } });
    wrap(<InstructionsTab agent={stored} wsId="w1" />);
    await roleSelect("Strongest model");
    fireEvent.change(screen.getByLabelText("Fastest model"), { target: { value: pick("claude-sonnet") } });
    fireEvent.click(screen.getByRole("button", { name: "Save" }));
    await waitFor(() => expect(patches()).toHaveLength(1));
    expect((patches()[0]!.body as { model_roles: unknown }).model_roles).toEqual({
      large: { secret_id: "key-other", model: "claude-opus" },
      small: { secret_id: "key-default", model: "claude-sonnet" },
    });
  });

  it("clears stored roles with null and leaves an untouched group out of the request", async () => {
    mockFetch({ ...base(), "PATCH /v1/agents/a1": () => json(200, agent()) });
    const stored = agent({ model_roles: { large: null, medium: null, small: { secret_id: "key-default", model: "claude-sonnet" } }, subagent_model: "small" });
    wrap(<InstructionsTab agent={stored} wsId="w1" />);
    // Only the instructions change: the roles and the subagent model stay out of the request.
    fireEvent.change(await screen.findByLabelText("Instructions"), { target: { value: "Changed" } });
    fireEvent.click(await screen.findByRole("button", { name: "Save" }));
    await waitFor(() => expect(patches()).toHaveLength(1));
    expect(patches()[0]!.body).not.toHaveProperty("model_roles");
    expect(patches()[0]!.body).not.toHaveProperty("subagent_model");
    fireEvent.change(screen.getByLabelText("Fastest model"), { target: { value: "" } });
    fireEvent.click(screen.getByRole("button", { name: "Save" }));
    await waitFor(() => expect(patches()).toHaveLength(2));
    expect(patches()[1]!.body).toMatchObject({ model_roles: null });
  });

  it("shows the Codex note instead of the group when the harness maps no roles", async () => {
    mockFetch(base([]));
    wrap(<InstructionsTab agent={agent({ harness: "codex" })} wsId="w1" />);
    expect(await screen.findByTestId("roles-not-used")).toHaveTextContent("Not used by Codex");
    expect(screen.queryByLabelText("Subagents use")).toBeNull();
  });

  it("lists every harness by its display name and says 'Not used by <name>' for each role it does not map (C-1016)", async () => {
    const items = [
      { id: "claude-code", display_name: "Claude Code", available: true, dialects: [], model_roles: ["large", "medium", "small"] },
      { id: "codex", display_name: "Codex", available: true, dialects: [], model_roles: [] },
      { id: "pi", display_name: "Pi", available: true, dialects: [], model_roles: [] },
      { id: "goose", display_name: "goose", available: true, dialects: [], model_roles: ["large", "medium", "small"] },
      { id: "opencode", display_name: "OpenCode", available: true, dialects: [], model_roles: ["small"] },
    ];
    mockFetch({ ...base(), "GET /v1/harnesses": () => json(200, { default: "claude-code", items }) });
    wrap(<InstructionsTab agent={agent({ harness: "opencode" })} wsId="w1" />);
    await waitFor(() => expect(screen.getByLabelText("Agent program").tagName).toBe("SELECT"));
    const picker = screen.getByLabelText("Agent program");
    expect(within(picker).getAllByRole("option").map((o) => o.textContent)).toEqual(["Claude Code", "Codex", "Pi", "goose", "OpenCode"]);
    // OpenCode (as configured here) maps `small` only: the other two roles say so and cannot be set.
    const large = (await screen.findByLabelText("Strongest model")) as HTMLSelectElement;
    await waitFor(() => expect(large).toBeDisabled());
    expect(screen.getAllByText("Not used by OpenCode.")).toHaveLength(2);
    expect(screen.getByLabelText("Fastest model")).not.toBeDisabled();
    const subagent = screen.getByLabelText("Subagents use");
    expect(within(subagent).getAllByRole("option").map((o) => o.textContent)).toEqual(["Same as the default", "Fastest model"]);
    // A harness that maps none still shows the group note with its own name.
    cleanup();
    wrap(<InstructionsTab agent={agent({ harness: "pi" })} wsId="w1" />);
    expect(await screen.findByTestId("roles-not-used")).toHaveTextContent("Not used by Pi");
  });

  it("puts a refused size's error on its field, in words about the size", async () => {
    mockFetch({
      ...base(),
      "PATCH /v1/agents/a1": () =>
        json(422, { error: { code: "llm_model_not_allowed", message: "no", details: { field: "model_roles.large", model: "claude-opus", allowed_models: [] } } }),
    });
    wrap(<InstructionsTab agent={agent()} wsId="w1" />);
    fireEvent.change(await roleSelect("Strongest model"), { target: { value: pick("claude-opus") } });
    fireEvent.click(screen.getByRole("button", { name: "Save" }));
    const field = await screen.findByLabelText("Strongest model");
    await waitFor(() => expect(field).toHaveAttribute("aria-invalid", "true"));
    expect(screen.getByText("claude-opus is not allowed on this endpoint.")).toBeInTheDocument();

    // (P6-MIX-3, C-1207) The key's refusals name the size's field in the dashboard's own words, not the API's.
    const sentences = {
      model_level_key_unusable: "Strongest model's key (Team) can't be used now: it isn't usable.",
      model_level_dialect_mismatch: "Strongest model needs a key whose AI service speaks the format Claude Code uses. Team doesn't.",
      model_level_id_collision: "Team's name clashes with a model of the default key. Rename the key to use it here.",
    };
    for (const [code, sentence] of Object.entries(sentences)) {
      cleanup();
      mockFetch({
        ...base(),
        "PATCH /v1/agents/a1": () => json(422, { error: { code, message: `refused: ${code}`, details: { field: "model_roles.large" } } }),
      });
      wrap(<InstructionsTab agent={agent()} wsId="w1" />);
      fireEvent.change(await roleSelect("Strongest model"), { target: { value: pick("claude-opus") } });
      fireEvent.click(screen.getByRole("button", { name: "Save" }));
      await waitFor(() => expect(screen.getByLabelText("Strongest model")).toHaveAttribute("aria-invalid", "true"));
      expect(screen.getByText(sentence)).toBeInTheDocument();
      expect(screen.queryByText(`refused: ${code}`)).toBeNull();
    }
  });

  it("shows no role warning on the page, even when readiness reports a drop or a not-allowed role (D-385)", async () => {
    mockFetch({
      ...base(),
      "GET /v1/agents/a1/model-readiness": () =>
        json(200, readiness({
          roles: { large: view("claude-opus", "agent", "role_not_allowed"), medium: view("claude-sonnet", "endpoint"), small: view("claude-sonnet", "endpoint") },
          roles_dropped: ["small"],
          subagent_model: "medium",
        })),
    });
    wrap(<InstructionsTab agent={agent({ model_roles: { large: { secret_id: "key-default", model: "claude-opus" }, medium: null, small: null }, subagent_model: "medium" })} wsId="w1" />);
    await roleSelect("Strongest model");
    expect(screen.queryAllByTestId("role-warning")).toHaveLength(0);
    expect(screen.queryByText(/is not allowed for your organization/)).toBeNull();
  });
});

describe("Instructions at Use (D-406)", () => {
  it("shows Name, Instructions and Model and one collapsed line in place of the Expert group; Show opens it in place", async () => {
    mockFetch(base());
    wrapWith(<InstructionsTab agent={agent()} wsId="w1" />, { moreControls: false });
    expect(screen.getByLabelText("Name")).toBeInTheDocument();
    expect(screen.getByLabelText("Instructions")).toBeInTheDocument();
    expect(screen.getByLabelText("Model")).toBeInTheDocument();
    // Expert strings never render at Use: the harness, the roles, Subagents use and Effort.
    expect(screen.queryByLabelText("Agent program")).toBeNull();
    expect(screen.queryByLabelText("Effort")).toBeNull();
    expect(screen.queryByLabelText("Strongest model")).toBeNull();
    expect(screen.getByText("Advanced")).toBeInTheDocument();
    fireEvent.click(screen.getByRole("button", { name: "Show" }));
    expect(await screen.findByLabelText("Effort")).toBeInTheDocument();
  });
});
