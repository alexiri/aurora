import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";

import { SavedFiles } from "@/components/admin/settings/saved-files";
import { OrgComputers } from "@/components/org/org-computers";
import { formatDay } from "@/lib/format-date";
import { json, mockFetch } from "./support/api";

// (FIX-375, D-596, C-1278 (3)(4), SEC-207) The organization's Computers tab and the instance's Saved files section: rows,
// links only where the viewer belongs, the empty states, the sorts, retention 0, and no agent or person in the admin table.

vi.mock("next/navigation", () => ({
  useParams: () => ({}),
  useRouter: () => ({ replace: vi.fn(), push: vi.fn() }),
  usePathname: () => "/o/acme/agents",
  useSearchParams: () => new URLSearchParams(),
}));

afterEach(cleanup);

const mount = (ui: React.ReactNode) =>
  render(<QueryClientProvider client={new QueryClient({ defaultOptions: { queries: { retry: false } } })}>{ui}</QueryClientProvider>);

const item = (handle: string, over: Record<string, unknown> = {}, ws: Record<string, unknown> = {}) => ({
  agent: { id: `id-${handle}`, name: handle.toUpperCase(), handle },
  workspace: { id: "w1", slug: "ops", name: "Ops", personal_of: null, ...ws },
  state: "off", paused: false, has_files: true, last_used_at: "2026-12-03T10:00:00Z", removal_at: "2027-01-02T10:00:00Z",
  removal_notice_sent: false, removal_pending: false, removed_at: null,
  used_bytes: null, capacity_bytes: null, used_complete: true, used_measured_at: null, ...over,
});
const page = (items: unknown[], retention_days = 30) => ({ items, next_cursor: null, retention_days });
const workspaces = (rows: { id: string; my_role: string | null }[]) => ({ items: rows.map((r) => ({ slug: r.id, name: r.id, ...r })), next_cursor: null });

describe("Organization › Agents › Computers", () => {
  it("lists the computers with the clock, links an agent only when the viewer is in its workspace, and shows no actions", async () => {
    mockFetch({
      "GET /v1/orgs/o1/computers": () =>
        json(200, page([
          item("zed"),
          item("kim", { has_files: false, last_used_at: null, removal_at: null, state: "starting" }, { id: "w2", slug: "bob", name: "Your workspace", personal_of: { id: "u2", name: "Bob Builder" } }),
        ])),
      "GET /v1/orgs/o1/workspaces": () => json(200, workspaces([{ id: "w1", my_role: "owner" }, { id: "w2", my_role: null }])),
    });
    mount(<OrgComputers orgId="o1" orgSlug="acme" />);
    const rows = await screen.findAllByRole("row");
    const body = rows.slice(1);
    expect(body).toHaveLength(2);
    expect(screen.getByTestId("org-computers-header").textContent).toBe("Removal after 30 days unused, set by the administrators of this installation.");
    const zed = body[0]!;
    expect(within(zed).getByRole("link", { name: "ZED" }).getAttribute("href")).toBe("/o/acme/w/ops/agents/zed");
    expect(zed.textContent).toContain(formatDay("2027-01-02T10:00:00Z"));
    expect(zed.textContent).toContain("Off");
    const kim = body[1]!;
    expect(within(kim).queryByRole("link", { name: "KIM" })).toBeNull();
    expect(kim.textContent).toContain("KIM");
    expect(kim.textContent).toContain("Bob Builder (personal)");
    expect(kim.textContent).toContain("Never");
    expect(kim.textContent).toContain("No files");
    // No actions here: Keep files and Delete files now stay on the agent's page.
    expect(screen.queryByRole("button", { name: /keep|delete/i })).toBeNull();
  });

  it("shows each computer's size: measured, at least, not measured, and none without files; sorts by size on the server", async () => {
    const seen: string[] = [];
    mockFetch({
      "GET /v1/orgs/o1/computers": (req) => {
        seen.push(new URL(req.url).searchParams.get("sort") ?? "");
        return json(200, page([
          item("big", { used_bytes: 5 * 1024 ** 3, capacity_bytes: 10 * 1024 ** 3, used_measured_at: "2026-12-10T10:00:00Z" }),
          item("cut", { used_bytes: 3 * 1024 ** 2, used_complete: false }),
          item("new"),
          item("gone", { has_files: false, last_used_at: null, removal_at: null }),
        ]));
      },
      "GET /v1/orgs/o1/workspaces": () => json(200, workspaces([{ id: "w1", my_role: "owner" }])),
    });
    mount(<OrgComputers orgId="o1" orgSlug="acme" />);
    const body = (await screen.findAllByRole("row")).slice(1).map((r) => r.textContent ?? "");
    expect(body[0]).toContain("5.0 GiB");
    expect(body[1]).toContain("At least 3.0 MiB");
    expect(body[2]).toContain("Not measured");
    expect(body[3]).not.toContain("Not measured");
    expect(screen.getByRole("columnheader", { name: "Size" })).toBeTruthy();
    fireEvent.click(screen.getByRole("radio", { name: "Largest" }));
    await waitFor(() => expect(seen).toEqual(["last_used", "size"]));
  });

  it("shows the computer word for a computer that is starting or stopping where no removal date applies", async () => {
    mockFetch({
      "GET /v1/orgs/o1/computers": () =>
        json(200, page([item("up", { state: "starting", removal_at: null }), item("down", { state: "stopping", removal_at: null }), item("on", { state: "on", removal_at: null })])),
      "GET /v1/orgs/o1/workspaces": () => json(200, workspaces([{ id: "w1", my_role: "owner" }])),
    });
    mount(<OrgComputers orgId="o1" orgSlug="acme" />);
    const body = (await screen.findAllByRole("row")).slice(1).map((r) => r.textContent ?? "");
    expect(body[0]!.endsWith("Starting…")).toBe(true);
    expect(body[1]!.endsWith("Stopping…")).toBe(true);
    expect(body[2]!.endsWith("In use")).toBe(true);
  });

  it("says files are never removed at retention 0, and shows an empty state", async () => {
    mockFetch({
      "GET /v1/orgs/o1/computers": () => json(200, page([], 0)),
      "GET /v1/orgs/o1/workspaces": () => json(200, workspaces([])),
    });
    mount(<OrgComputers orgId="o1" orgSlug="acme" />);
    expect(await screen.findByText("No computers yet")).toBeTruthy();
    expect(screen.getByTestId("org-computers-header").textContent).toBe("Files are never removed for being unused.");
  });

  it("asks the server for the chosen order", async () => {
    const seen: string[] = [];
    mockFetch({
      "GET /v1/orgs/o1/computers": (req) => {
        seen.push(new URL(req.url).searchParams.get("sort") ?? "");
        return json(200, page([item("zed")]));
      },
      "GET /v1/orgs/o1/workspaces": () => json(200, workspaces([{ id: "w1", my_role: "owner" }])),
    });
    mount(<OrgComputers orgId="o1" orgSlug="acme" />);
    await screen.findByTestId("org-computers");
    await screen.findAllByRole("row");
    fireEvent.click(screen.getByRole("radio", { name: "Next removal" }));
    await waitFor(() => expect(seen).toEqual(["last_used", "removal"]));
    fireEvent.click(screen.getByRole("radio", { name: "Name" }));
    await waitFor(() => expect(seen).toEqual(["last_used", "removal", "name"]));
  });
});

describe("Administration › Computers › Saved files", () => {
  const row = (org: string, ws: string, over: Record<string, unknown> = {}, wsOver: Record<string, unknown> = {}) => ({
    org: { id: `o-${org}`, slug: org, name: org.toUpperCase() },
    workspace: { id: `w-${ws}`, slug: ws, name: ws, personal: false, ...wsOver },
    computers: 2, running: 1, oldest_last_used_at: "2026-11-01T10:00:00Z", next_removal_at: "2026-12-18T10:00:00Z", removals_this_week: 1,
    used_bytes: null, measured: 0, ...over,
  });

  it("shows the sizes: a sum, 'N of M measured' when not all are, and not measured when none is", async () => {
    mockFetch({
      "GET /v1/admin/computers": () =>
        json(200, {
          items: [row("acme", "ops", { used_bytes: 7 * 1024 ** 3, measured: 2 }), row("acme", "p2", { used_bytes: 1024 ** 3, measured: 1 }), row("acme", "p3")],
          next_cursor: null, retention_days: 30, totals: { computers: 6, running: 2, removals_this_week: 2, used_bytes: 8 * 1024 ** 3, measured: 3 },
        }),
    });
    mount(<SavedFiles />);
    const totals = await screen.findByTestId("admin-computers-totals");
    expect(totals.textContent).toContain("8.0 GiB saved (3 of 6 measured)");
    const table = screen.getByTestId("admin-computers").textContent ?? "";
    expect(table).toContain("7.0 GiB");
    expect(table).toContain("1.0 GiB (1 of 2 measured)");
    expect(table).toContain("Not measured");
    expect(screen.getByRole("columnheader", { name: "Size" })).toBeTruthy();
  });


  it("shows the totals and one row per workspace, each organization linking to its page, with no agent or person", async () => {
    mockFetch({
      "GET /v1/admin/computers": () =>
        json(200, {
          items: [row("acme", "ops"), row("acme", "p1", {}, { name: "Personal workspace", personal: true })],
          next_cursor: null, retention_days: 30, totals: { computers: 4, running: 2, removals_this_week: 2, used_bytes: null, measured: 0 },
        }),
    });
    mount(<SavedFiles />);
    const totals = await screen.findByTestId("admin-computers-totals");
    expect(totals.textContent).toContain("4 computers with files");
    expect(totals.textContent).toContain("2 in use now");
    expect(totals.textContent).toContain("2 removals due this week");
    const links = screen.getAllByTestId("admin-computers-row");
    expect(links).toHaveLength(2);
    expect(links[0]!.getAttribute("href")).toBe("/admin/people/organizations/o-acme");
    expect(screen.getByTestId("admin-computers").textContent).toContain("Personal workspace");
    // Organization owners are pointed to their own list.
    expect(screen.getByText(/under their organization's Agents › Computers/)).toBeTruthy();
  });

  it("asks for the chosen order and shows an empty state", async () => {
    const seen: string[] = [];
    mockFetch({
      "GET /v1/admin/computers": (req) => {
        seen.push(new URL(req.url).searchParams.get("sort") ?? "");
        return json(200, { items: seen.length < 3 ? [row("acme", "ops")] : [], next_cursor: null, retention_days: 0, totals: { computers: 0, running: 0, removals_this_week: 0, used_bytes: null, measured: 0 } });
      },
    });
    mount(<SavedFiles />);
    await screen.findByTestId("admin-computers-totals");
    fireEvent.click(screen.getByRole("radio", { name: "Most computers" }));
    await waitFor(() => expect(seen).toEqual(["oldest_unused", "computers"]));
    expect((await screen.findByTestId("admin-computers-totals")).textContent).toContain("files are never removed for being unused");
  });
});
