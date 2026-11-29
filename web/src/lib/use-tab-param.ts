"use client";

import { useSearchParams } from "next/navigation";
import { useCallback, useState } from "react";

import { writeUrl } from "@/lib/url-state";

/** The tab a `?tab=` value selects: the value when it is one of `valid`, otherwise `fallback`. */
export function resolveTab<T extends string>(raw: string | null | undefined, valid: readonly T[], fallback: T): T {
  return raw && (valid as readonly string[]).includes(raw) ? (raw as T) : fallback;
}

const currentSearch = () => (typeof window === "undefined" ? "" : window.location.search);

/**
 * Tab state addressable by `?tab=` (C-506): read on load, and every change *replaces* the URL (no history entry). An
 * unknown value falls back. Other query parameters are kept, except those in `drop`.
 *
 * The initial read prefers `useSearchParams`: during a client-side navigation (a `<Link>` click) the component can
 * mount while `window.location` still shows the previous page, so a plain read races the router and the tab from the
 * link's `?tab=` was lost (the guide's "Say hello" landed on Instructions). `useSearchParams` follows the navigation.
 *
 * Changes are written through `writeUrl` (D-521), which keeps `useSearchParams` in step (the chat's `?c=` does the
 * same). `router.replace` would start a navigation transition that races with those writes: the chat's Back button lost
 * its `?c=` removal to it.
 */
export function useTabParam<T extends string>(
  valid: readonly T[],
  fallback: T,
  opts: { initial?: (params: URLSearchParams) => T | null; drop?: (tab: T) => string[] } = {},
): [T, (tab: T) => void] {
  const searchParams = useSearchParams();
  const [tab, setTabState] = useState<T>(() => {
    const params = new URLSearchParams(currentSearch());
    // The router's value first: during a client navigation `window.location` can still show the previous page.
    const raw = searchParams.get("tab") ?? params.get("tab");
    if (raw) return resolveTab(raw, valid, fallback);
    return opts.initial?.(params) || fallback;
  });
  // (P5-REFINE-17, org-2) The URL and the visible tab always agree: whenever the router's `?tab=` changes (a `<Link>`
  // that only changes the search parameter, such as Set up on Google Drive), the tab follows it. A local `setTab`
  // comes back through the router too (`writeUrl`), as the value the tab already has, so adopting it changes nothing;
  // and a later link to the tab the person left is a change again, so it is followed.
  const routerRaw = searchParams.get("tab");
  // (P5-REFINE-13) A navigation that arrives with *no* `tab` after one that had it (a link to the same agent without
  // `?tab=`) lands on the default page, not on the page the person was on. A person's own tab click writes `tab=`
  // into the URL, so it never looks like this.
  // Both react only to a *change* of the router's address, so a render before a local setTab's write has reached the
  // router never undoes the click. A change is a change of the whole query, not of `tab` alone: the router applies a
  // write in a transition, and a link followed before that has rendered is batched with it, so the router can go from
  // `tab=memory` straight to `tab=memory&memory=…` without ever showing the Chat tab the person clicked in between.
  const routerQuery = searchParams.toString();
  const [prevRouter, setPrevRouter] = useState({ query: routerQuery, raw: routerRaw });
  if (routerQuery !== prevRouter.query) {
    setPrevRouter({ query: routerQuery, raw: routerRaw });
    if (routerRaw && (valid as readonly string[]).includes(routerRaw)) {
      if (routerRaw !== tab) setTabState(routerRaw as T);
    } else if (prevRouter.raw && !routerRaw) {
      const target = opts.initial?.(new URLSearchParams(searchParams.toString())) || fallback;
      if (target !== tab) setTabState(target);
    }
  }
  const setTab = useCallback(
    (next: T) => {
      setTabState(next);
      const url = new URL(window.location.href);
      url.searchParams.set("tab", next);
      for (const k of opts.drop?.(next) ?? []) url.searchParams.delete(k);
      writeUrl(url);
    },
    // `opts` is a per-render literal; only its behaviour matters.
    // eslint-disable-next-line react-hooks/exhaustive-deps
    [],
  );
  return [tab, setTab];
}
