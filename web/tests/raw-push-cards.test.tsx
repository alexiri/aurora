import { render, screen, within } from "@testing-library/react";
import { describe, expect, it, vi } from "vitest";

import { ApprovalQuestion, isRawCard } from "@/components/approvals/approval-question";
import type { Approval } from "@/lib/api/approvals";

// (P6-GL2-4B, SEC-199, SEC-201, 14 §17) The raw card (Method, Path, Query, Body, each whole) and the push card (one row per ref).

vi.mock("next/navigation", () => ({
  useParams: () => ({ org: "acme", ws: "ops" }),
  useRouter: () => ({ replace: vi.fn(), push: vi.fn() }),
  usePathname: () => "/",
  useSearchParams: () => new URLSearchParams(),
}));

const FIXED = "A forced update looks like any update; no file is shown.";
const base = (title: string, fields: Approval["summary"]["fields"], over: Record<string, unknown> = {}): Approval =>
  ({
    id: "a1", org_id: "o", workspace_id: "w", status: "pending", method: "POST", host: "gitlab.example.org", path: "/api/v4/x",
    created_at: "2026-01-01T00:00:00Z", deadline: "2099-01-01T00:00:00Z", parked: false, can_always_allow: false,
    agent: { id: "ag1", handle: "bot", name: "Daneel" },
    sentence: { agent: { id: "ag1", name: "Daneel" }, action: title, app: { app_id: "gitlab", name: "GitLab" } },
    summary: { title, fields, source: "template" },
    ...over,
  }) as unknown as Approval;
const show = (a: Approval) =>
  render(<ApprovalQuestion approval={a} now={0} pending={false} canApprove onDecide={() => undefined} org="acme" ws="ops" />);

describe("(FIX-361) a read whose route has no card", () => {
  it("is titled in the tool's words, has no empty Body row, keeps Method, Host and Path (a chat card has no request line) and the request line stays", () => {
    const fields = [
      { label: "Method", value: "GET" },
      { label: "Host", value: "gitlab.example.org" },
      { label: "Path", value: "/api/v4/projects/1" },
    ];
    const read = base("look up people, groups and projects", fields, { method: "GET", host: "gitlab.example.org", path: "/api/v4/projects/1", summary: { title: "look up people, groups and projects", fields, source: "generic" } });
    show(read);
    expect(screen.getByText(/look up people, groups and projects/)).toBeInTheDocument();
    expect(screen.queryByText("Body")).toBeNull();
    for (const label of ["Method", "Host", "Path"]) expect(screen.getByText(label)).toBeInTheDocument();
    // The request line is the spec's: the method chip and the host and path.
    expect(screen.getAllByText("GET").length).toBeGreaterThan(0);
    expect(screen.getAllByText(/gitlab\.example\.org/).length).toBeGreaterThan(0);
  });
});

describe("the raw request card", () => {
  const raw = base(
    "send a request Aurora has no description for",
    [
      { label: "Method", value: "POST" },
      { label: "Path", value: "/api/v4/projects/1/some/very/long/path/that/must/wrap/at/narrow/widths" },
      { label: "Query", value: "a=1" },
      { label: "Body", value: '{"x":1}' },
    ],
    { tool: { id: "other_changes", name: "Other changes" }, asked_by: { kind: "package", app_id: "gitlab", tool_id: "other_changes", always: true }, summary: { title: "send a request Aurora has no description for", fields: [], source: "template", raw: true } },
  );
  raw.summary.fields = [
    { label: "Method", value: "POST" },
    { label: "Path", value: "/api/v4/projects/1/some/very/long/path/that/must/wrap/at/narrow/widths" },
    { label: "Query", value: "a=1" },
    { label: "Body", value: '{"x":1}' },
  ];

  it("shows Method and Path in monospace and Query and Body as quoted blocks, with the package's title and its subtitle", () => {
    show(raw);
    expect(isRawCard(raw)).toBe(true);
    expect(screen.getByText(/send a request Aurora has no description for/)).toBeInTheDocument();
    expect(screen.getByTestId("raw-subtitle")).toHaveTextContent("Other changes · always asks");
    expect(screen.getByText("POST").className).toContain("font-mono");
    expect(screen.getByText(/\/api\/v4\/projects\/1/).className).toContain("break-all");
    expect(screen.getAllByTestId("quoted-block")).toHaveLength(2);
    expect(screen.getByRole("group", { name: "Body" })).toHaveTextContent('{"x":1}');
    // One whole request line, not a second one under the rows; and the answers are Allow once and Block only.
    expect(screen.queryByRole("button", { name: /Always allow|Answer later/ })).toBeNull();
    expect(screen.getByRole("button", { name: "Allow once" })).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Block" })).toBeInTheDocument();
  });

  it("says that the app asks once, under the buttons", () => {
    show(raw);
    expect(screen.getAllByText(/asks before this action/)).toHaveLength(1);
    expect(screen.getByTestId("always-asks")).toHaveTextContent("This app always asks before this action.");
    expect(screen.queryByTestId("asked-by-package")).toBeNull();
  });

  it("is the raw card by the server's flag, not by its row labels; a card without the flag is not raw", () => {
    const rows = [
      { label: "Method", value: "POST" },
      { label: "Path", value: "/x" },
    ];
    const named = base("Close issue", rows);
    expect(isRawCard(named)).toBe(false);
    expect(isRawCard({ ...named, summary: { ...named.summary, raw: false } })).toBe(false);
    expect(isRawCard({ ...named, summary: { ...named.summary, raw: true } })).toBe(true);
  });

  it("a card of another kind, or an answer with no fields, is not the raw card", () => {
    expect(isRawCard(base("Close issue", [{ label: "Issue", value: "1" }]))).toBe(false);
    expect(isRawCard({ summary: undefined } as unknown as Approval)).toBe(false);
  });
});

describe("the push card", () => {
  const push = (lines: string[]) =>
    base("Delete or overwrite", [
      { label: "Repository", value: "acme/web" },
      { label: "Branches and tags", value: [...lines, FIXED].join("\n"), block: { lines: lines.length + 1 } },
    ]);

  it("lists one row per ref; a deleted or moved row is in the danger tone and says the word", () => {
    show(push(["created refs/heads/new", "updated refs/heads/main", "deleted refs/heads/old", "moved refs/tags/v1 to another commit"]));
    const rows = within(screen.getByTestId("push-rows")).getAllByRole("listitem");
    expect(rows.map((r) => r.textContent)).toEqual([
      "createdrefs/heads/new",
      "updatedrefs/heads/main",
      "deletedrefs/heads/old",
      "movedrefs/tags/v1to another commit",
    ]);
    expect(rows.map((r) => r.getAttribute("data-tone"))).toEqual([null, null, "danger", "danger"]);
    expect(rows[2]!.className).toContain("text-danger-ink");
    expect(within(rows[2]!).getByText("deleted")).toBeInTheDocument();
    expect(screen.getByText(FIXED).className).toContain("text-ink-2");
    expect(screen.getByText("refs/heads/old").className).toContain("break-all");
  });

  it("says when the branches could not be read, with the fixed line", () => {
    show(push(["The branches of this push could not be read."]));
    expect(screen.getByText("The branches of this push could not be read.")).toBeInTheDocument();
    expect(screen.getByText(FIXED)).toBeInTheDocument();
    expect(screen.getByText(/Delete or overwrite/)).toBeInTheDocument();
  });

  it("an ordinary block of text is still a quoted block", () => {
    show(base("Comment", [{ label: "Message", value: "line one\nline two", block: { lines: 2 } }]));
    expect(screen.getByTestId("quoted-block")).toBeInTheDocument();
    expect(screen.queryByTestId("push-rows")).toBeNull();
  });
});
