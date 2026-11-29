// Fixtures and a stubbed API for the Tool problems tests (P6-FRIC-3), shaped by `schema.d.ts` (C-1196, C-1197) and, for
// the failed calls, by C-1204.
import { vi } from "vitest";
import { useSyncExternalStore } from "react";

import type { components } from "@/lib/api/schema";
import type { ProblemScope } from "@/lib/api/tool-problems";

import { err, json } from "./api";

type Row = components["schemas"]["ToolProblemIssueRow"];
type Issue = components["schemas"]["ToolProblemIssue"];
type Report = components["schemas"]["ToolProblemReport"];

export const ORG: ProblemScope = { kind: "org", orgId: "org-1", slug: "acme", name: "Acme" };
export const INSTANCE: ProblemScope = { kind: "instance" };

export const id = (n: number) => `00000000-0000-4000-8000-${String(n).padStart(12, "0")}`;

export const daily = (...last: number[]) => [...Array(30 - last.length).fill(0), ...last] as number[];

export function row(n: number, over: Partial<Row> = {}): Row {
  return {
    id: id(n),
    ref: `TP-${n}`,
    title: `jira-dc/search_issues — error unclear (http_400) #${n}`,
    target_kind: "app_operation",
    targets: ["jira-dc/search_issues"],
    category: "error_unclear",
    signal: "http_400",
    status: "unresolved",
    badges: [],
    ignore: null,
    resolved: null,
    known_issue: false,
    counts: { reports: 12, repeats: 3, agents: 5, workspaces: 4, organizations: 2 },
    daily: daily(1, 0, 4),
    trend: 5,
    first_seen_at: "2026-11-01T10:00:00Z",
    last_seen_at: "2026-11-28T10:00:00Z",
    versions: [{ version: "1.6.0", reports: 10 }, { version: "1.5.0", reports: 2 }],
    ...over,
  };
}

export function issue(n: number, over: Partial<Issue> = {}): Issue {
  return {
    ...row(n),
    description: null,
    automatic_title: `jira-dc/search_issues — error unclear (http_400) #${n}`,
    merged_from: [],
    targets_detail: [
      {
        kind: "app_operation",
        target: "jira-dc/search_issues",
        maintainer: { kind: "addon", label: "addon jira-dc", url: "https://git.example.test/aurora/addons" },
        versions: [{ version: "1.6.0", reports: 10 }],
      },
    ],
    breakdown: {
      outcome: { worked_around: 7, retried_ok: 3, gave_up: 2 },
      versions: [{ version: "1.6.0", reports: 10 }, { version: "1.5.0", reports: 2 }],
      models: [{ harness: "claude-code", model: "claude-sonnet-4", reports: 12 }],
    },
    signals: [
      { signal: "http_400", count: 9, policy: false },
      { signal: "default_denied", count: 1, policy: true },
    ],
    reports_hidden: { not_shared: 0, deleted: 0 },
    can: { triage: true, edit: true, merge: true, split: true, delete: true, publish: false, export: true },
    history: [
      { at: "2026-11-20T10:00:00Z", kind: "resolved", by: { id: id(99), display_name: "Ada Lovelace" }, resolve: { how: "version", version: "1.6.0", at: "2026-11-20T10:00:00Z" }, note: "Fixed in MR 12" },
      { at: "2026-11-25T10:00:00Z", kind: "regressed", by: null },
      { at: "2026-11-01T10:00:00Z", kind: "first_seen", by: null },
    ],
    history_more: false,
    failed_calls: null,
    ...over,
  };
}

export function report(n: number, over: Partial<Report> = {}): Report {
  return {
    id: id(500 + n),
    created_at: "2026-11-28T10:00:00Z",
    category: "error_unclear",
    outcome: "worked_around",
    tried: `tried ${n}`,
    happened: `happened ${n}`,
    workaround: `workaround ${n}`,
    repeats: 0,
    harness: "claude-code",
    model: "claude-sonnet-4",
    version: "1.6.0",
    organization_label: "Acme Labs",
    signals: [],
    flagged: false,
    evidence: null,
    ...over,
  };
}

export interface Call {
  method: string;
  path: string;
  query: URLSearchParams;
  body: unknown;
}

type Answer = (call: Call) => Response | Promise<Response>;

/** Stubs `fetch`: `routes` answer `METHOD /path`; everything else is 404. `calls` records every request. */
export function stubApi(routes: Record<string, Answer>) {
  const calls: Call[] = [];
  vi.stubGlobal(
    "fetch",
    vi.fn(async (input: Request | string | URL) => {
      const req = typeof input === "string" ? new Request(new URL(input, "http://localhost")) : (input as Request);
      const url = new URL(req.url, "http://localhost");
      const text = await req.clone().text();
      const call: Call = { method: req.method, path: url.pathname, query: url.searchParams, body: text ? JSON.parse(text) : undefined };
      calls.push(call);
      const h = routes[`${req.method} ${url.pathname}`];
      return h ? h(call) : err(404, "not_found");
    }),
  );
  return calls;
}

export const listOf = (items: Row[], over: { counts?: components["schemas"]["ToolProblemTabCounts"]; next_cursor?: string | null } = {}) =>
  json(200, { items, counts: { unresolved: items.length, resolved: 2, ignored: 1, all: items.length + 3 }, next_cursor: null, ...over });

export const exportResponse = (text: string, included: number, omitted: number) =>
  new Response(text, {
    status: 200,
    headers: { "content-type": "text/plain; charset=utf-8", "X-Aurora-Reports-Included": String(included), "X-Aurora-Reports-Omitted": String(omitted) },
  });

// The App Router's `useSearchParams` follows a `history` write (D-521): this stands in for it in jsdom.
const listeners = new Set<() => void>();
let patched = false;

function patchHistory() {
  if (patched) return;
  patched = true;
  for (const name of ["pushState", "replaceState"] as const) {
    const original = window.history[name].bind(window.history);
    window.history[name] = (...args: Parameters<History["pushState"]>) => {
      original(...args);
      listeners.forEach((l) => l());
    };
  }
  window.addEventListener("popstate", () => listeners.forEach((l) => l()));
}

export function useAddressSearchParams(): URLSearchParams {
  patchHistory();
  const search = useSyncExternalStore(
    (l) => {
      listeners.add(l);
      return () => {
        listeners.delete(l);
      };
    },
    () => window.location.search,
    () => "",
  );
  return new URLSearchParams(search);
}
