"use client";

import { useInfiniteQuery, useMutation, useQuery, useQueryClient } from "@tanstack/react-query";

import { attentionKeys } from "./attention";
import { api, ApiError } from "./client";
import type { components } from "./schema";
import { retryUnlessClientError } from "./errors";
import { unwrap } from "./unwrap";

export type IssueRow = components["schemas"]["ToolProblemIssueRow"];
export type Issue = components["schemas"]["ToolProblemIssue"];
export type IssueList = components["schemas"]["ToolProblemList"];
export type Report = components["schemas"]["ToolProblemReport"];
export type ReportPage = components["schemas"]["ToolProblemReportPage"];
export type TriageRequest = components["schemas"]["ToolProblemTriageRequest"];
export type TriageResult = components["schemas"]["ToolProblemTriageResult"];
export type UndoResult = components["schemas"]["ToolProblemUndoResult"];
export type ActionResult = components["schemas"]["ToolProblemActionResult"];
export type HistoryEntry = components["schemas"]["ToolProblemHistoryEntry"];
export type FailedOperation = components["schemas"]["ToolProblemFailedOperation"];

/** Which dashboard: Administration's, or one organization's. It picks the routes and what the page can do. */
export type ProblemScope = { kind: "instance" } | { kind: "org"; orgId: string; slug: string; name: string };

export const scopeKey = (s: ProblemScope): string => (s.kind === "instance" ? "instance" : s.orgId);

export const problemKeys = {
  all: (s: ProblemScope) => ["tool-problems", scopeKey(s)] as const,
  list: (s: ProblemScope, q: ListQuery) => ["tool-problems", scopeKey(s), "list", q] as const,
  one: (s: ProblemScope, id: string) => ["tool-problems", scopeKey(s), "one", id] as const,
  reports: (s: ProblemScope, id: string) => ["tool-problems", scopeKey(s), "reports", id] as const,
  failed: (days: number) => ["tool-problems", "instance", "failed-operations", days] as const,
};

/** The list's query, as the API takes it (C-1197). Empty values are left out. */
export interface ListQuery {
  tab?: string;
  q?: string;
  kind?: string;
  app?: string;
  package?: string;
  badge?: string;
  known_issue?: string;
  include_quiet?: string;
  sort?: string;
  cursor?: string;
}

const compact = (q: ListQuery): ListQuery => Object.fromEntries(Object.entries(q).filter(([, v]) => !!v));

export function useProblemList(scope: ProblemScope, query: ListQuery) {
  const q = compact(query);
  return useQuery({
    queryKey: problemKeys.list(scope, q),
    queryFn: () =>
      scope.kind === "instance"
        ? unwrap(api.GET("/v1/admin/tool-problems", { params: { query: q } }))
        : unwrap(api.GET("/v1/orgs/{org}/tool-problems", { params: { path: { org: scope.orgId }, query: q } })),
    retry: retryUnlessClientError,
    // The list stays on screen while a filter, a tab or a page of the same dashboard is fetched, and never another's:
    // an organization's rows must not show under another organization (SEC-181).
    placeholderData: (prev, previous) => (previous?.queryKey[1] === scopeKey(scope) ? prev : undefined),
  });
}

export function useProblem(scope: ProblemScope, id: string) {
  return useQuery({
    queryKey: problemKeys.one(scope, id),
    queryFn: (): Promise<Issue> =>
      scope.kind === "instance"
        ? unwrap(api.GET("/v1/admin/tool-problems/{id}", { params: { path: { id } } }))
        : unwrap(api.GET("/v1/orgs/{org}/tool-problems/{id}", { params: { path: { org: scope.orgId, id } } })),
    retry: retryUnlessClientError,
  });
}

export function useProblemReports(scope: ProblemScope, id: string) {
  return useInfiniteQuery({
    queryKey: problemKeys.reports(scope, id),
    initialPageParam: undefined as string | undefined,
    queryFn: ({ pageParam }) => {
      const query = { limit: 20, cursor: pageParam };
      return scope.kind === "instance"
        ? unwrap(api.GET("/v1/admin/tool-problems/{id}/reports", { params: { path: { id }, query } }))
        : unwrap(api.GET("/v1/orgs/{org}/tool-problems/{id}/reports", { params: { path: { org: scope.orgId, id }, query } }));
    },
    getNextPageParam: (last) => last.next_cursor ?? undefined,
    retry: retryUnlessClientError,
  });
}

export function triageProblems(scope: ProblemScope, body: TriageRequest): Promise<TriageResult> {
  return scope.kind === "instance"
    ? unwrap(api.POST("/v1/admin/tool-problems/triage", { body }))
    : unwrap(api.POST("/v1/orgs/{org}/tool-problems/triage", { params: { path: { org: scope.orgId } }, body }));
}

export function undoAction(scope: ProblemScope, actionId: string): Promise<UndoResult> {
  return scope.kind === "instance"
    ? unwrap(api.POST("/v1/admin/tool-problems/actions/{action_id}/undo", { params: { path: { action_id: actionId } } }))
    : unwrap(
        api.POST("/v1/orgs/{org}/tool-problems/actions/{action_id}/undo", {
          params: { path: { org: scope.orgId, action_id: actionId } },
        }),
      );
}

/**
 * Reads every view of a dashboard again: an action moves issues between tabs, counts and histories. The rail's badge is the
 * Unresolved count (C-1271), so the attention counts and feeds are read again too: triage and Undo are plain calls, not
 * mutations, so the app-wide refresh on a mutation never sees them.
 */
export function useRefreshProblems(scope: ProblemScope) {
  const qc = useQueryClient();
  return () => Promise.all([qc.invalidateQueries({ queryKey: problemKeys.all(scope) }), qc.invalidateQueries({ queryKey: attentionKeys.all })]);
}

// Administration only (C-1201). An organization's dashboard has none of these.

export function useEditProblem(scope: ProblemScope, id: string) {
  const refresh = useRefreshProblems(scope);
  return useMutation({
    mutationFn: (body: components["schemas"]["ToolProblemPatch"]) =>
      unwrap(api.PATCH("/v1/admin/tool-problems/{id}", { params: { path: { id } }, body })),
    onSuccess: refresh,
  });
}

export function useMergeProblems(scope: ProblemScope) {
  const refresh = useRefreshProblems(scope);
  return useMutation({
    mutationFn: (body: components["schemas"]["ToolProblemMergeRequest"]) => unwrap(api.POST("/v1/admin/tool-problems/merge", { body })),
    onSuccess: refresh,
  });
}

export function useDeleteProblems(scope: ProblemScope) {
  const refresh = useRefreshProblems(scope);
  return useMutation({
    mutationFn: (ids: string[]) =>
      unwrap(api.POST("/v1/admin/tool-problems/delete", { body: { ids, confirm_count: ids.length } })),
    onSuccess: refresh,
  });
}

/** Delete the issue a page shows. Nothing is read again while that page is still up (it would only find it gone). */
export function useDeleteProblem(scope: ProblemScope, id: string) {
  const qc = useQueryClient();
  return useMutation({
    mutationFn: () => unwrap(api.DELETE("/v1/admin/tool-problems/{id}", { params: { path: { id } } })),
    onSuccess: () => qc.invalidateQueries({ queryKey: problemKeys.all(scope), refetchType: "none" }),
  });
}

export function useSplitProblem(scope: ProblemScope, id: string) {
  const refresh = useRefreshProblems(scope);
  return useMutation({
    mutationFn: (reportIds: string[]) =>
      unwrap(api.POST("/v1/admin/tool-problems/{id}/split", { params: { path: { id } }, body: { report_ids: reportIds } })),
    onSuccess: refresh,
  });
}

/** The merge dialog's search: issues of every status, by title or target. */
export function useProblemSearch(scope: ProblemScope, q: string, enabled: boolean) {
  const query = compact({ tab: "all", q, include_quiet: "true" });
  return useQuery({
    queryKey: [...problemKeys.all(scope), "search", q] as const,
    queryFn: () => unwrap(api.GET("/v1/admin/tool-problems", { params: { query: { ...query, limit: 20 } } })),
    enabled,
    retry: retryUnlessClientError,
  });
}

export interface ExportText {
  text: string;
  included: number;
  omitted: number;
}

/** (C-1203) Copy feedback: the server's text, exactly as it sends it, and the counts from its headers. */
export async function fetchExport(scope: ProblemScope, id: string): Promise<ExportText> {
  const res =
    scope.kind === "instance"
      ? await api.GET("/v1/admin/tool-problems/{id}/export", { params: { path: { id } }, parseAs: "text" })
      : await api.GET("/v1/orgs/{org}/tool-problems/{id}/export", {
          params: { path: { org: scope.orgId, id } },
          parseAs: "text",
        });
  const { data, error, response } = res;
  if (error !== undefined || !response.ok || typeof data !== "string") {
    // With `parseAs: "text"` a refusal's body is still parsed as the JSON envelope by openapi-fetch.
    throw ApiError.fromBody(typeof error === "string" ? safeJson(error) : error, response.status);
  }
  const count = (name: string) => Number.parseInt(response.headers.get(name) ?? "", 10) || 0;
  return { text: data, included: count("X-Aurora-Reports-Included"), omitted: count("X-Aurora-Reports-Omitted") };
}

function safeJson(s: string): unknown {
  try {
    return JSON.parse(s);
  } catch {
    return s;
  }
}

/** (C-1204) Administration only. `agents` and `organizations` are the peak of any one day, not a count over the window. */
export function useFailedOperations(days: number, enabled: boolean) {
  return useQuery({
    queryKey: problemKeys.failed(days),
    queryFn: () => unwrap(api.GET("/v1/admin/tool-problems/failed-operations", { params: { query: { days } } })),
    enabled,
    retry: retryUnlessClientError,
  });
}
