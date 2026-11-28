"use client";

import { useSearchParams } from "next/navigation";
import { useCallback, useEffect, useState } from "react";

import { WORKSPACE_ROOT, normalizePath } from "@/lib/api/files";
import { writeUrl } from "@/lib/url-state";

const fromParam = (raw: string | null): string => normalizePath(raw ?? "") ?? WORKSPACE_ROOT;

const read = (): string => {
  if (typeof window === "undefined") return WORKSPACE_ROOT;
  return fromParam(new URLSearchParams(window.location.search).get("path"));
};

/** The URL that shows `path` on the Files page (`?tab=files&path=`, root = no `path`), for links that survive a new tab. */
export function filesHref(path: string): string {
  const params = new URLSearchParams(typeof window === "undefined" ? "" : window.location.search);
  params.set("tab", "files");
  if (path === WORKSPACE_ROOT) params.delete("path");
  else params.set("path", path);
  return `?${params.toString()}`;
}

/**
 * The folder the Files page shows, kept in the URL (`&path=`, docs/14 §Files item 1) so reload and Back keep the place.
 * Opening a folder pushes a history entry (Back goes up the trail), written through `writeUrl` (D-521). A `path` that is
 * not under `/workspace` falls back to the root.
 *
 * As in `useTabParam`, the router's value comes first: during a client navigation (a link to a folder) the page can
 * mount while `window.location` still shows the previous address. A later change of the router's `path` is followed;
 * this hook's own writes come back as the value it already has.
 */
export function useFilesPath(): [string, (path: string) => void] {
  const routerRaw = useSearchParams()?.get("path") ?? null;
  const [path, setPathState] = useState<string>(() => (routerRaw === null ? read() : fromParam(routerRaw)));
  const [prevRouterRaw, setPrevRouterRaw] = useState(routerRaw);
  if (routerRaw !== prevRouterRaw) {
    setPrevRouterRaw(routerRaw);
    setPathState(fromParam(routerRaw));
  }
  useEffect(() => {
    const onPop = () => setPathState(read());
    window.addEventListener("popstate", onPop);
    return () => window.removeEventListener("popstate", onPop);
  }, []);
  const setPath = useCallback((next: string) => {
    setPathState(next);
    const url = new URL(window.location.href);
    if (next === WORKSPACE_ROOT) url.searchParams.delete("path");
    else url.searchParams.set("path", next);
    writeUrl(url, "push");
  }, []);
  return [path, setPath];
}
