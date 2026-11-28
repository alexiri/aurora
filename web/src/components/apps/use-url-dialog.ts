"use client";

import { useSearchParams } from "next/navigation";
import { useCallback, useState } from "react";

import { writeUrl } from "@/lib/url-state";

/**
 * A dialog addressed by a query parameter (C-842: `?connect=<app>`, `?reconnect=<connection>`). It opens when the URL
 * carries the parameter (a deep link) or when `set` is called with a value (a button), and closing it removes the
 * parameter from the URL, so a reload does not reopen it. The URL is rewritten through `writeUrl` (D-521), so
 * `useSearchParams` sees the parameter go: following the same link again is a change, and opens the dialog again.
 */
export function useUrlDialog(name: string): [string | null, (value: string | null) => void] {
  const fromUrl = useSearchParams().get(name);
  const [value, setValue] = useState<string | null>(fromUrl);
  const [seen, setSeen] = useState(fromUrl);
  if (fromUrl !== seen) {
    // A navigation (or an agent's link) changed the parameter, or closing removed it: follow it.
    setSeen(fromUrl);
    setValue(fromUrl);
  }
  const set = useCallback(
    (next: string | null) => {
      setValue(next);
      if (next !== null || typeof window === "undefined") return;
      const url = new URL(window.location.href);
      if (!url.searchParams.has(name)) return;
      url.searchParams.delete(name);
      writeUrl(url);
    },
    [name],
  );
  return [value, set];
}
