"use client";

import { useSearchParams } from "next/navigation";
import { useCallback } from "react";

import type { ListQuery } from "@/lib/api/tool-problems";
import { writeUrl } from "@/lib/url-state";

export const TABS = ["unresolved", "resolved", "ignored", "all"] as const;
export type ListTab = (typeof TABS)[number];

export const SORTS = [
  { value: "agents", label: "Agents" },
  { value: "reports", label: "Reports" },
  { value: "last_seen", label: "Last seen" },
  { value: "first_seen", label: "First seen" },
  { value: "trend", label: "Trend (reports in 7 days)" },
] as const;

export const KINDS = ["app_operation", "app", "platform_tool", "aurora_agent", "app_skill", "library_skill", "sandbox"] as const;
export const BADGES = ["new", "regressed", "back_from_ignore"] as const;

export interface ListView {
  tab: ListTab;
  sort: string;
  q: string;
  kind: string;
  app: string;
  package: string;
  badge: string;
  known_issue: boolean;
  include_quiet: boolean;
  cursor: string;
}

const oneOf = <T extends string>(raw: string | null, valid: readonly T[], fallback: T): T =>
  raw && (valid as readonly string[]).includes(raw) ? (raw as T) : fallback;

/** The view an address names; anything it doesn't know falls back to the default. */
export function readView(params: URLSearchParams): ListView {
  return {
    tab: oneOf(params.get("tab"), TABS, "unresolved"),
    sort: oneOf(params.get("sort"), SORTS.map((s) => s.value), "agents"),
    q: (params.get("q") ?? "").slice(0, 100),
    kind: oneOf(params.get("kind"), [...KINDS, ""], ""),
    app: params.get("app") ?? "",
    package: params.get("package") ?? "",
    badge: oneOf(params.get("badge"), [...BADGES, ""], ""),
    known_issue: params.get("known_issue") === "true",
    include_quiet: params.get("include_quiet") === "true",
    cursor: params.get("cursor") ?? "",
  };
}

/** The view as the API's query (C-1197). */
export const queryOf = (v: ListView): ListQuery => ({
  tab: v.tab,
  sort: v.sort,
  q: v.q.trim(),
  kind: v.kind,
  app: v.app,
  package: v.package,
  badge: v.badge,
  known_issue: v.known_issue ? "true" : "",
  include_quiet: v.include_quiet ? "true" : "",
  cursor: v.cursor,
});

export const filtered = (v: ListView) => !!(v.q || v.kind || v.app || v.package || v.badge || v.known_issue || v.include_quiet);

/**
 * (D-521) The list's state is the address: tab, search, filters, sort and page. A change writes it through `writeUrl`
 * (`push`, so Back returns to the earlier view; `replace` while typing), and the view is read back from the router, so a
 * bookmarked address opens it. Any change but a page's starts at the first page.
 */
export function useListView(): [ListView, (change: Partial<ListView>, mode?: "push" | "replace") => void] {
  const view = readView(new URLSearchParams(useSearchParams().toString()));
  const set = useCallback((change: Partial<ListView>, mode: "push" | "replace" = "push") => {
    const url = new URL(window.location.href);
    const next = { ...readView(url.searchParams), cursor: "", ...change };
    const defaults: Partial<Record<keyof ListView, string>> = { tab: "unresolved", sort: "agents" };
    for (const [key, value] of Object.entries(next)) {
      const text = value === true ? "true" : value === false ? "" : value;
      if (text && text !== defaults[key as keyof ListView]) url.searchParams.set(key, text);
      else url.searchParams.delete(key);
    }
    writeUrl(url, mode);
  }, []);
  return [view, set];
}
