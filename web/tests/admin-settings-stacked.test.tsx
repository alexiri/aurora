import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { describe, expect, it, vi } from "vitest";
import { json } from "./support/api";

vi.mock("next/navigation", () => ({
  usePathname: () => "/admin/internet-access",
  useRouter: () => ({ push: vi.fn(), replace: vi.fn() }),
  useSearchParams: () => new URLSearchParams(),
  useParams: () => ({}),
}));

import { AgentsDefaultsView, ComputersView } from "@/components/admin/settings/operational-settings-views";
import { withFields } from "./support/settings-fields";

// eslint-disable-next-line @typescript-eslint/no-explicit-any -- request bodies are inspected loosely
type Json = Record<string, any>;
type Handler = (req: Request) => Response | Promise<Response>;
function mockFetch(routes: Record<string, Handler>) {
  vi.stubGlobal(
    "fetch",
    vi.fn(async (input: Request | string | URL) => {
      const req = typeof input === "string" ? new Request(new URL(input, "http://localhost")) : (input as Request);
      const url = new URL(req.url, "http://localhost");
      // The viewer of Administration is an instance administrator, who sees the Technical details folds.
      const admin = url.pathname === "/v1/me" ? () => json(200, { user: { id: "u1", display_name: "Root", email: "root@x.io", is_instance_admin: true } }) : undefined;
      const h = routes[`${req.method} ${url.pathname}`] ?? admin;
      return h ? h(req) : json(404, { error: { code: "not_found", message: "nf" } });
    }),
  );
}

const schema = (kind: string, o: Json = {}) => ({ kind, min: null, max: null, max_len: null, options: null, item_kind: null, ...o });
const base = { locked: false, helm_key: "config.x", list: null, id_field: null, entries: null, default: null, secret: null };
const bodyOf = async (req: Request) => (await req.clone().json()) as Json;
const view = (ui: React.ReactElement) =>
  render(<QueryClientProvider client={new QueryClient({ defaultOptions: { queries: { retry: false } } })}>{ui}</QueryClientProvider>);

function section(id: string, title: string, settings: Json[], extra: unknown = null): Json {
  return withFields({ section: id, title, description: `${title} description.`, generation: 3, updated_at: null, updated_by_label: null, extra, settings });
}

const agents = () =>
  section(
    "agents",
    "Agents & sandboxes",
    [
      { ...base, key: "hosted.idle_stop_secs", value: 1800, source: "helm", locked: true, schema: schema("int") },
      { ...base, key: "hosted.turn_ceiling_secs", value: 21600, source: "default", default: 21600, schema: schema("int") },
    ],
    { runners: [] },
  );
const approvals = () =>
  section("approvals", "Approvals", [
    { ...base, key: "approvals.timeout_secs", value: 3600, source: "default", default: 3600, schema: schema("int") },
  ]);
const noComputers = { items: [], next_cursor: null, retention_days: 30, totals: { computers: 0, running: 0, removals_this_week: 0, used_bytes: null, measured: 0 } };
const clean = { generation: 3, diff: [], loosening: [], affected_orgs: [], affected_orgs_total: 0, warnings: [] };

describe("Administration › What agents may do › Defaults: stacked settings sections have one Save (P5-IA-3)", () => {
  it("shows one Save for the page and writes every changed section from it, a locked key staying read-only", async () => {
    const puts: Record<string, Json> = {};
    mockFetch({
      "GET /v1/admin/settings/agents": () => json(200, agents()),
      "GET /v1/admin/settings/approvals": () => json(200, approvals()),
      "POST /v1/admin/settings/agents/preview": () => json(200, clean),
      "POST /v1/admin/settings/approvals/preview": () => json(200, clean),
      "PUT /v1/admin/settings/agents": async (req) => {
        puts.agents = await bodyOf(req);
        return json(200, agents());
      },
      "PUT /v1/admin/settings/approvals": async (req) => {
        puts.approvals = await bodyOf(req);
        return json(200, approvals());
      },
    });
    view(<AgentsDefaultsView />);
    await screen.findByText("Words of approvals.timeout_secs");
    // One Save and one Discard for both sections; nothing to save yet.
    // The save bar is hidden until the first change (P5-REFINE-2); one Save for both sections once something changed.
    expect(screen.queryByRole("button", { name: "Save" })).toBeNull();
    fireEvent.change(document.getElementById("approvals.timeout_secs-c")!, { target: { value: "901" } });
    expect(screen.getAllByRole("button", { name: "Save" })).toHaveLength(1);
    fireEvent.click(screen.getByRole("button", { name: "Discard" }));
    expect(screen.queryByRole("button", { name: "Save" })).toBeNull();
    // The Helm-locked deadline has no control.
    expect(document.getElementById("hosted.idle_stop_secs-c")).toBeNull();
    expect(screen.getByTestId("hosted.idle_stop_secs-locked-value").textContent).toBe("1800");

    fireEvent.change(document.getElementById("hosted.turn_ceiling_secs-c")!, { target: { value: "7200" } });
    fireEvent.change(document.getElementById("approvals.timeout_secs-c")!, { target: { value: "900" } });
    fireEvent.click(screen.getByRole("button", { name: "Save" }));
    await waitFor(() => expect(puts.approvals).toBeDefined());
    expect(puts.agents).toEqual({ generation: 3, values: { "hosted.turn_ceiling_secs": 7200 } });
    expect(puts.approvals).toEqual({ generation: 3, values: { "approvals.timeout_secs": 900 } });
    expect(await screen.findByText("Saved. New agents use these defaults.")).toBeTruthy();
  });

  it("keeps Unused computers on Health & runners › Computers, beside the saved files, and off Defaults (FIX-375, D-596)", async () => {
    const withRetention = () =>
      section(
        "agents",
        "Agents & sandboxes",
        [
          { ...base, key: "hosted.turn_ceiling_secs", value: 21600, source: "default", default: 21600, schema: schema("int") },
          { ...base, key: "hosted.home_idle_retention_days", value: 30, source: "default", default: 30, schema: schema("int") },
        ],
        { runners: [] },
      );
    const terminal = () => section("terminal", "Terminal", [{ ...base, key: "terminal.awake_cap_secs", value: 14400, source: "default", default: 14400, schema: schema("int") }], { available: true });
    const previews = () => section("previews", "Previews", [{ ...base, key: "previews.shares_per_agent", value: 5, source: "default", default: 5, schema: schema("int") }]);
    mockFetch({
      "GET /v1/admin/settings/agents": () => json(200, withRetention()),
      "GET /v1/admin/settings/approvals": () => json(200, approvals()),
      "GET /v1/admin/settings/terminal": () => json(200, terminal()),
      "GET /v1/admin/settings/previews": () => json(200, previews()),
      "GET /v1/admin/computers": () => json(200, noComputers),
    });
    const { unmount } = view(<ComputersView />);
    await screen.findByText("Words of previews.shares_per_agent");
    expect(document.getElementById("hosted.home_idle_retention_days-c")).not.toBeNull();
    expect(await screen.findByTestId("admin-computers-totals")).toBeTruthy();
    expect(screen.getByText("Unused computers")).toBeTruthy();
    // The Saved files section comes before the setting it governs.
    const saved = screen.getByText("Saved files");
    const unused = screen.getByText("Unused computers");
    expect(saved.compareDocumentPosition(unused) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
    // The Defaults page no longer carries it, nor the other agents settings it shares a section with.
    unmount();
    view(<AgentsDefaultsView />);
    await screen.findByText("Words of approvals.timeout_secs");
    expect(document.getElementById("hosted.home_idle_retention_days-c")).toBeNull();
    expect(screen.queryByText("Unused computers")).toBeNull();
  });

  it("writes only the section that changed", async () => {
    const puts: string[] = [];
    mockFetch({
      "GET /v1/admin/settings/agents": () => json(200, agents()),
      "GET /v1/admin/settings/approvals": () => json(200, approvals()),
      "POST /v1/admin/settings/approvals/preview": () => json(200, clean),
      "PUT /v1/admin/settings/approvals": () => {
        puts.push("approvals");
        return json(200, approvals());
      },
      "PUT /v1/admin/settings/agents": () => {
        puts.push("agents");
        return json(200, agents());
      },
    });
    view(<AgentsDefaultsView />);
    await screen.findByText("Words of approvals.timeout_secs");
    fireEvent.change(document.getElementById("approvals.timeout_secs-c")!, { target: { value: "900" } });
    fireEvent.click(screen.getByRole("button", { name: "Save" }));
    await screen.findByText(/Saved\. New agents use these defaults/);
    expect(puts).toEqual(["approvals"]);
  });

  it("asks once, naming each section's consequences, and writes nothing until it is confirmed", async () => {
    const puts: string[] = [];
    const terminal = () =>
      section(
        "terminal",
        "Terminal",
        [{ ...base, key: "terminal.awake_cap_secs", value: 14400, source: "default", default: 14400, schema: schema("int") }],
        { available: true },
      );
    const previews = () =>
      section("previews", "Previews", [
        { ...base, key: "previews.shares_per_agent", value: 5, source: "default", default: 5, schema: schema("int") },
      ]);
    mockFetch({
      "GET /v1/admin/settings/terminal": () => json(200, terminal()),
      "GET /v1/admin/settings/previews": () => json(200, previews()),
      "GET /v1/admin/settings/agents": () => json(200, agents()),
      "GET /v1/admin/computers": () => json(200, noComputers),
      "POST /v1/admin/settings/terminal/preview": () => json(200, clean),
      "POST /v1/admin/settings/previews/preview": () =>
        json(200, { ...clean, loosening: [{ key: "previews.shares_per_agent", entry_id: null, reason: "more shares per agent" }] }),
      "PUT /v1/admin/settings/terminal": () => {
        puts.push("terminal");
        return json(200, terminal());
      },
      "PUT /v1/admin/settings/previews": () => {
        puts.push("previews");
        return json(200, previews());
      },
    });
    view(<ComputersView />);
    await screen.findByText("Words of previews.shares_per_agent");
    expect(screen.queryByRole("button", { name: "Save" })).toBeNull();
    fireEvent.change(document.getElementById("terminal.awake_cap_secs-c")!, { target: { value: "7200" } });
    fireEvent.change(document.getElementById("previews.shares_per_agent-c")!, { target: { value: "20" } });
    fireEvent.click(screen.getByRole("button", { name: "Save" }));
    const dialog = await screen.findByRole("dialog");
    // The server's reason is in the dialog's Technical details, which needs the viewer's role (`GET /v1/me`).
    await waitFor(() => expect(dialog.textContent).toContain("more shares per agent"));
    expect(puts).toEqual([]);
    fireEvent.click(within(dialog).getByRole("button", { name: "Yes, save" }));
    await waitFor(() => expect(puts).toEqual(["terminal", "previews"]));
  });

  it("puts a server error under its field in words, and the config names only under Technical details (P5-REFINE-18 #4)", async () => {
    mockFetch({
      "GET /v1/admin/settings/agents": () => json(200, agents()),
      "GET /v1/admin/settings/approvals": () => json(200, approvals()),
      "POST /v1/admin/settings/agents/preview": () => json(200, clean),
      "POST /v1/admin/settings/approvals/preview": () => json(200, clean),
      "PUT /v1/admin/settings/approvals": () =>
        json(422, {
          error: {
            code: "settings_invalid",
            message: "Some settings are not valid.",
            details: { fields: [{ path: "/approvals.timeout_secs", code: "out_of_range", message: "0 is out of range; expected 60..=86400 (APPROVAL_TIMEOUT)" }] },
          },
        }),
    });
    view(<AgentsDefaultsView />);
    await screen.findByText("Words of approvals.timeout_secs");
    fireEvent.change(document.getElementById("approvals.timeout_secs-c")!, { target: { value: "5" } });
    fireEvent.click(screen.getByRole("button", { name: "Save" }));
    const field = await screen.findByText(/Enter a number from 60 to 86400/);
    expect(field.textContent).not.toMatch(/APPROVAL_TIMEOUT|approvals\.timeout_secs/);
    expect(screen.getByText("1 field needs fixing")).toBeTruthy();
    expect((await screen.findAllByText("Technical details")).length).toBeGreaterThan(0);
  });

  it("says beside the terminal switch what people see when it is off, neutrally (P5-REFINE-18 #10, admin-9)", async () => {
    const terminal = (on: boolean) =>
      section(
        "terminal",
        "Terminal",
        [{ ...base, key: "terminal.enabled", value: on, source: "dashboard", default: false, schema: schema("bool") }],
        { available: true },
      );
    const previews = () => section("previews", "Previews", [{ ...base, key: "previews.shares_per_agent", value: 5, source: "default", default: 5, schema: schema("int") }]);
    mockFetch({
      "GET /v1/admin/settings/terminal": () => json(200, terminal(false)),
      "GET /v1/admin/settings/previews": () => json(200, previews()),
      "GET /v1/admin/settings/agents": () => json(200, agents()),
      "GET /v1/admin/computers": () => json(200, noComputers),
    });
    view(<ComputersView />);
    await screen.findByText("Words of previews.shares_per_agent");
    expect(screen.getByText("Lets people open a terminal on their agent's computer.")).toBeTruthy();
    const off = screen.getByTestId("terminal.enabled-off");
    expect(off).toHaveTextContent("Off: people see that the terminal isn't available");
    // Off is a state, not a problem: no alert role and no danger or amber styling.
    expect(off.className).not.toMatch(/danger|pending|amber/);
    fireEvent.click(document.getElementById("terminal.enabled-c")!);
    expect(screen.queryByTestId("terminal.enabled-off")).toBeNull();
  });

  it("draws the terminal switch from the effective value Helm provides, with aria-checked, and a Reset line that wraps (P5-REFINE-20 batch 5, admin-9)", async () => {
    let row: Json = { ...base, key: "terminal.enabled", value: true, source: "helm", default: true, schema: schema("bool") };
    const terminal = () => section("terminal", "Terminal", [row], { available: true });
    const previews = () => section("previews", "Previews", [{ ...base, key: "previews.shares_per_agent", value: 5, source: "default", default: 5, schema: schema("int") }]);
    mockFetch({
      "GET /v1/admin/settings/terminal": () => json(200, terminal()),
      "GET /v1/admin/settings/previews": () => json(200, previews()),
      "GET /v1/admin/settings/agents": () => json(200, agents()),
      "GET /v1/admin/computers": () => json(200, noComputers),
    });
    const { unmount } = view(<ComputersView />);
    await screen.findByText("Words of previews.shares_per_agent");
    // Helm provides the terminal (C-782): the switch is on, says so in aria-checked, and stays usable.
    const sw = document.getElementById("terminal.enabled-c") as HTMLInputElement;
    expect(sw.checked).toBe(true);
    expect(sw).toHaveAttribute("aria-checked", "true");
    expect(sw).not.toBeDisabled();
    expect(screen.queryByTestId("terminal.enabled-off")).toBeNull();
    fireEvent.click(sw);
    expect(sw).toHaveAttribute("aria-checked", "false");
    expect(screen.getByTestId("terminal.enabled-off")).toHaveTextContent("Off: people see that the terminal isn't available");
    unmount();

    // Turned off in the dashboard: off, and Reset returns to the deployment's value (on). The Reset line wraps.
    row = { ...row, value: false, source: "dashboard" };
    view(<ComputersView />);
    await screen.findByText("Words of previews.shares_per_agent");
    const off = document.getElementById("terminal.enabled-c") as HTMLInputElement;
    expect(off).toHaveAttribute("aria-checked", "false");
    const reset = screen.getByRole("button", { name: /^Reset to default/ });
    expect(reset.className).toContain("whitespace-normal");
    expect(reset.className).not.toContain("whitespace-nowrap");
    fireEvent.click(reset);
    expect(document.getElementById("terminal.enabled-c")).toHaveAttribute("aria-checked", "true");
  });

  it("keeps a failing section's draft and shows its error there, after the ones that saved", async () => {
    mockFetch({
      "GET /v1/admin/settings/agents": () => json(200, agents()),
      "GET /v1/admin/settings/approvals": () => json(200, approvals()),
      "POST /v1/admin/settings/agents/preview": () => json(200, clean),
      "POST /v1/admin/settings/approvals/preview": () => json(200, clean),
      "PUT /v1/admin/settings/agents": () => json(200, agents()),
      "PUT /v1/admin/settings/approvals": () => json(422, { error: { code: "settings_invalid", message: "The timeout is too long." } }),
    });
    view(<AgentsDefaultsView />);
    await screen.findByText("Words of approvals.timeout_secs");
    fireEvent.change(document.getElementById("hosted.turn_ceiling_secs-c")!, { target: { value: "7200" } });
    fireEvent.change(document.getElementById("approvals.timeout_secs-c")!, { target: { value: "99999999" } });
    fireEvent.click(screen.getByRole("button", { name: "Save" }));
    expect((await screen.findAllByText("The timeout is too long.")).length).toBeGreaterThan(0);
    expect((document.getElementById("approvals.timeout_secs-c") as HTMLInputElement).value).toBe("99999999");
    expect(screen.queryByText(/^Saved\./)).toBeNull();
  });
});
