import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";

import { ComputerStateLine } from "@/components/agents/computer-state";
import { ComputerTab } from "@/components/agents/computer-tab";
import { KeepFilesAction } from "@/components/agents/computer-files";
import { seedMoreControls } from "./support/render";
import { json } from "./support/api";

// (P6-LIM-8, D-593, C-1277) The computer's files on the Computer page: the warning with Keep files, the removal in
// progress, the removed line, Delete files now with the typed handle (administrators; never a frozen agent), and the
// Keep files action of the attention item.

vi.mock("next/navigation", () => ({
  useParams: () => ({ org: "acme", ws: "ops", handle: "dani" }),
  useRouter: () => ({ replace: vi.fn(), push: vi.fn() }),
  usePathname: () => "/o/acme/w/ops/agents/dani",
  useSearchParams: () => new URLSearchParams(),
}));

afterEach(cleanup);

const AGENT = "a1";
/** The date in words as the page writes it, in the test's locale. */
const words = (iso: string) => new Date(iso).toLocaleDateString(undefined, { day: "numeric", month: "long", year: "numeric" });
const files = (over: Record<string, unknown> = {}) => ({
  removal_due_at: null, removal_reason: null, removal_pending: false, removal_failed: null,
  removed_at: null, removed_reason: null, removed_idle_days: null, removed_by: null, retention_days: 30,
  has_files: true, last_used_at: "2026-12-03T10:00:00Z", removal_at: "2027-01-02T10:00:00Z",
  used_bytes: null, capacity_bytes: null, used_complete: true, used_measured_at: null, ...over,
});
const view = (f: Record<string, unknown> = {}) => ({
  agent_id: AGENT, state: "stopped", boot_id: "b1", runner_id: null, image: null, started_at: null,
  keep_awake_reasons: [], failure_code: null, failure_message: null, start_attempt: null, retryable: false, start_log: [],
  processes: [], ports: [], restart_to_update: false, idle_stop_after_secs: 1200,
  computer: { word: "off", ready: false, working: false, asleep: true, phase: null, sleeps_in_secs: null, started_at: null, waiting_for_runner: false },
  files: files(f),
});

type Handler = (req?: Request) => Response | Promise<Response>;
function serve(sandbox: () => Record<string, unknown>, extra: Record<string, Handler> = {}) {
  const routes: Record<string, Handler> = {
    "GET /v1/agents/a1/sandbox": () => json(200, sandbox()),
    "GET /v1/me": () => json(200, { user: { id: "u1", display_name: "Ada", email: "a@b.c", is_instance_admin: false }, memberships: [], groups: [], approval_email: true }),
    "GET /v1/instance": () => json(200, { version: "0", features: { hosted: true, channels: false, previews: false, terminal: true, ssh: true } }),
    "GET /v1/agents/a1/start-failures": () => json(200, { items: [] }),
    "GET /v1/agents/a1/terminal/shell": () => json(200, { shell: "bash", stored: false }),
    ...extra,
  };
  const fn = vi.fn(async (input: Request | string | URL, init?: RequestInit) => {
    const req = input instanceof Request ? input : null;
    const url = new URL(req ? req.url : String(input), "http://localhost");
    const method = req?.method ?? init?.method ?? "GET";
    const h = routes[`${method} ${url.pathname}`];
    return h ? h(req ?? undefined) : json(404, { error: { code: "not_found", message: "nf" } });
  });
  vi.stubGlobal("fetch", fn);
  return fn;
}

function mount(ui: React.ReactNode) {
  const qc = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  seedMoreControls(qc, true);
  return { qc, ...render(<QueryClientProvider client={qc}>{ui}</QueryClientProvider>) };
}

describe("the state line and the computer's files", () => {
  it("warns with the date and the days and keeps the files on Keep files", async () => {
    let current = view({ removal_due_at: "2026-12-20T10:00:00Z", removal_reason: "idle" });
    const fetchFn = serve(() => current, {
      "POST /v1/agents/a1/sandbox/keep-files": () => {
        current = view();
        return json(200, current);
      },
    });
    mount(<ComputerStateLine agentId={AGENT} agentName="Dani" />);
    const notice = await screen.findByTestId("computer-files-notice");
    expect(notice.textContent).toContain("Its files will be removed on");
    expect(notice.textContent).toContain("2026");
    expect(notice.textContent).toContain("because the computer hasn't been used for 30 days.");
    fireEvent.click(screen.getByTestId("computer-files-keep"));
    await waitFor(() => expect(screen.queryByTestId("computer-files-notice")).toBeNull());
    const posted = fetchFn.mock.calls.filter(([i, init]) => {
      const m = i instanceof Request ? i.method : init?.method;
      return m === "POST";
    });
    expect(posted).toHaveLength(1);
  });

  it("says a removal is under way, and what to expect when no runner can reach the files", async () => {
    serve(() => view({ removal_pending: true, removal_reason: "idle" }));
    mount(<ComputerStateLine agentId={AGENT} agentName="Dani" />);
    const t = (await screen.findByTestId("computer-files-notice")).textContent ?? "";
    expect(t).toContain("Removing its files…");
    expect(t).toContain("It continues when its computer's runner is back, if it is away.");
    expect(screen.queryByTestId("computer-files-keep")).toBeNull();
  });

  it("says after a removal when and why, until the next start", async () => {
    serve(() => view({ removed_at: "2026-12-10T10:00:00Z", removed_reason: "idle", removed_idle_days: 30 }));
    mount(<ComputerStateLine agentId={AGENT} agentName="Dani" />);
    const t = (await screen.findByTestId("computer-files-removed")).textContent ?? "";
    expect(t).toContain("(not used for 30 days)");
    expect(t).toContain("The next start begins with an empty computer.");
    cleanup();
    serve(() => view({ removed_at: "2026-12-10T10:00:00Z", removed_reason: "requested", removed_by: "Ada Admin" }));
    mount(<ComputerStateLine agentId={AGENT} agentName="Dani" />);
    expect((await screen.findByTestId("computer-files-removed")).textContent).toContain("(by Ada Admin)");
  });

  it("says nothing when nothing is due", async () => {
    serve(() => view());
    mount(<ComputerStateLine agentId={AGENT} agentName="Dani" />);
    await screen.findByTestId("computer-state-words");
    expect(screen.queryByTestId("computer-files-notice")).toBeNull();
    expect(screen.queryByTestId("computer-files-removed")).toBeNull();
  });
});

describe("the Files fact line (FIX-375, D-596)", () => {
  const tab = () => <ComputerTab agentId={AGENT} agentName="Dani" agentHandle="dani" administers={false} />;
  const facts = async () => (await screen.findByTestId("computer-files-facts")).textContent ?? "";

  it("says when it was last used and when the files go, for someone who only uses the agent", async () => {
    serve(() => view());
    mount(tab());
    const t = await facts();
    expect(t).toContain(`Last used ${words("2026-12-03T10:00:00Z")} (`);
    expect(t).toContain(`If it isn't used again, its files will be removed on ${words("2027-01-02T10:00:00Z")}.`);
    expect(screen.queryByTestId("computer-files-delete")).toBeNull();
  });

  it("says files are kept until someone deletes them when retention is off", async () => {
    serve(() => view({ retention_days: 0, removal_at: null }));
    mount(tab());
    const t = await facts();
    expect(t).toContain(`Last used ${words("2026-12-03T10:00:00Z")}`);
    expect(t).toContain("Files are kept until someone deletes them.");
    expect(t).not.toContain("removed on");
  });

  it("says what the files take: about, at least, and not measured yet; nothing once the files are removed", async () => {
    const GIB = 1024 ** 3;
    const at = new Date(Date.now() - 2 * 86_400_000).toISOString();
    serve(() => view({ used_bytes: 2.3 * GIB, capacity_bytes: 10 * GIB, used_measured_at: at }));
    mount(tab());
    await facts();
    const size = screen.getByTestId("computer-files-size");
    expect(size.textContent).toContain("About 2.3 GiB of 10.0 GiB");
    expect(size.textContent).toContain("measured 2 days ago");
    expect(size.getAttribute("title")).toContain("Measured");
    cleanup();
    serve(() => view({ used_bytes: 2.3 * GIB, used_complete: false, used_measured_at: at }));
    mount(tab());
    await facts();
    expect(screen.getByTestId("computer-files-size").textContent).toContain("At least 2.3 GiB");
    cleanup();
    serve(() => view());
    mount(tab());
    await facts();
    expect(screen.getByTestId("computer-files-size").textContent).toContain("Not measured yet");
    cleanup();
    // After a removal there is no size to show, however the API answers.
    serve(() => view({ has_files: false, removal_at: null, removed_at: "2026-12-10T10:00:00Z", removed_reason: "idle", removed_idle_days: 30 }));
    mount(tab());
    await facts();
    expect(screen.queryByTestId("computer-files-size")).toBeNull();
  });

  it("says in use now while the computer runs", async () => {
    serve(() => ({ ...view({ removal_at: null }), state: "running", computer: { ...view().computer, word: "on", ready: true, asleep: false, phase: "ready" } }));
    mount(tab());
    expect(await facts()).toContain("In use now.");
  });

  it("says nothing is saved when its computer has not run, and the removal after one", async () => {
    serve(() => view({ has_files: false, last_used_at: null, removal_at: null }));
    mount(tab());
    expect(await facts()).toContain("Nothing saved yet: its computer hasn't run.");
    cleanup();
    serve(() => view({ has_files: false, removal_at: null, removed_at: "2026-12-10T10:00:00Z", removed_reason: "idle", removed_idle_days: 30 }));
    mount(tab());
    expect(await facts()).toContain(`Its files were removed on ${words("2026-12-10T10:00:00Z")}.`);
  });

  it("does not repeat the week warning's date next to Keep files", async () => {
    serve(() => view({ removal_due_at: "2027-01-02T10:00:00Z", removal_reason: "idle" }));
    mount(<ComputerStateLine agentId={AGENT} agentName="Dani" />);
    expect((await screen.findByTestId("computer-files-notice")).textContent).toContain("Its files will be removed on");
    expect(screen.queryByTestId("computer-files-facts")).toBeNull();
  });
});

describe("Delete files now on the details page", () => {
  const tab = (props: { administers?: boolean; frozen?: boolean }) => (
    <ComputerTab agentId={AGENT} agentName="Dani" agentHandle="dani" administers={props.administers ?? true} frozen={props.frozen ?? false} />
  );

  it("is for administrators only", async () => {
    serve(() => view());
    mount(tab({ administers: false }));
    await screen.findByTestId("computer-facts");
    expect(screen.queryByTestId("computer-files-delete")).toBeNull();
  });

  it("asks for the agent's handle, then deletes", async () => {
    const fetchFn = serve(() => view(), {
      "POST /v1/agents/a1/sandbox/delete-files": () => json(202, view({ removal_pending: true, removal_reason: "requested" })),
    });
    const sent = () => {
      const call = fetchFn.mock.calls.find(([i]) => String(i instanceof Request ? i.url : i).endsWith("/sandbox/delete-files"));
      const init = call?.[1] as RequestInit | undefined;
      return typeof init?.body === "string" ? (JSON.parse(init.body) as unknown) : undefined;
    };
    mount(tab({}));
    fireEvent.click(await screen.findByTestId("computer-files-delete"));
    const dialog = await screen.findByRole("dialog");
    expect(dialog.textContent).toContain("Delete Dani's files?");
    expect(dialog.textContent).toContain("Repositories, installed tools and anything else saved on its computer are removed.");
    expect(dialog.textContent).toContain("This can't be undone.");
    const confirm = screen.getByRole("button", { name: "Delete files" });
    expect(confirm).toBeDisabled();
    const input = screen.getByRole("textbox");
    fireEvent.change(input, { target: { value: "danny" } });
    expect(confirm).toBeDisabled();
    fireEvent.change(input, { target: { value: "dani" } });
    expect(confirm).toBeEnabled();
    fireEvent.click(confirm);
    await waitFor(() => expect(sent()).toEqual({ confirm: "dani" }));
    await waitFor(() => expect(screen.getByTestId("computer-files-delete")).toBeDisabled());
  });

  it("is disabled for a frozen agent, with the reason", async () => {
    serve(() => view());
    mount(tab({ frozen: true }));
    const b = await screen.findByTestId("computer-files-delete");
    expect(b).toBeDisabled();
    expect(document.body.textContent).toContain("A paused agent's files are kept for investigation.");
  });

  it("shows a refused removal to the administrators", async () => {
    serve(() => view({ removal_failed: "container_present" }));
    mount(tab({}));
    expect((await screen.findByTestId("computer-files-failed")).textContent).toContain("container_present");
  });
});

describe("the attention item's Keep files", () => {
  it("keeps the files of the agent named by the item", async () => {
    const fetchFn = serve(() => view(), { "POST /v1/agents/a1/sandbox/keep-files": () => json(200, view()) });
    mount(<KeepFilesAction agentId={AGENT} title="Dani's computer files will be removed on 2026-12-20" />);
    fireEvent.click(screen.getByRole("button", { name: /Keep files: Dani's computer files/ }));
    await waitFor(() => {
      const posts = fetchFn.mock.calls.filter(([i]) => i instanceof Request && i.method === "POST" && i.url.endsWith("/sandbox/keep-files"));
      expect(posts.length + fetchFn.mock.calls.filter(([i, init]) => !(i instanceof Request) && init?.method === "POST").length).toBe(1);
    });
  });
});

describe("the attention item in the feed", () => {
  const item = {
    id: `computer_files_expiring:${AGENT}`, kind: "computer_files_expiring", level: "workspace", topic: "agents", subject_id: AGENT,
    title: "Dani's computer files will be removed on 2026-12-20", detail: "Dani's computer hasn't been used for 23 days.",
    since: "2026-12-13T10:00:00Z", href: "/o/acme/w/ops/agents/a1?tab=computer", decision: false, actors: [], actors_total: 0, reason: null,
    own: false, action: { label: "Keep files", href: "/o/acme/w/ops/agents/a1?tab=computer" }, can_decline: false, state: "open",
    closed_at: null, message: null, closed_by_role: null, closed_by: null,
  };

  it("shows Keep files for someone who can use the agent", async () => {
    const { AttentionRow } = await import("@/components/attention/needs-you-feed");
    serve(() => view());
    mount(<ul><AttentionRow item={item as never} /></ul>);
    expect(await screen.findByTestId("computer-files-keep")).toBeTruthy();
    expect(screen.queryByRole("link", { name: /Open computer/ })).toBeNull();
  });

  it("links to the agent for an administrator who cannot use it (Keep would answer 404)", async () => {
    const { AttentionRow } = await import("@/components/attention/needs-you-feed");
    serve(() => view(), { "GET /v1/agents/a1/sandbox": () => json(404, { error: { code: "not_found", message: "nf" } }) });
    mount(<ul><AttentionRow item={item as never} /></ul>);
    const link = await screen.findByRole("link", { name: /Open computer/ });
    expect(link.getAttribute("href")).toBe("/o/acme/w/ops/agents/a1?tab=computer");
    expect(screen.queryByTestId("computer-files-keep")).toBeNull();
  });
});

describe("withdrawing a person's order", () => {
  it("offers Cancel deletion to administrators while a requested removal is ordered, and sends the DELETE", async () => {
    let current = view({ removal_pending: true, removal_reason: "requested" });
    const fetchFn = serve(() => current, {
      "DELETE /v1/agents/a1/sandbox/delete-files": () => {
        current = view();
        return json(200, current);
      },
    });
    mount(<ComputerTab agentId={AGENT} agentName="Dani" agentHandle="dani" administers frozen={false} />);
    fireEvent.click(await screen.findByTestId("computer-files-withdraw"));
    await waitFor(() => expect(screen.queryByTestId("computer-files-withdraw")).toBeNull());
    const deleted = fetchFn.mock.calls.filter(([, init]) => (init as RequestInit | undefined)?.method === "DELETE");
    expect(deleted).toHaveLength(1);
    expect(screen.getByTestId("computer-files-delete")).toBeEnabled();
  });

  it("is not offered for an idle removal", async () => {
    serve(() => view({ removal_pending: true, removal_reason: "idle" }));
    mount(<ComputerTab agentId={AGENT} agentName="Dani" agentHandle="dani" administers frozen={false} />);
    await screen.findByTestId("computer-files-delete");
    expect(screen.queryByTestId("computer-files-withdraw")).toBeNull();
  });
});
