/**
 * The one place the dashboard writes the address (D-521; guard `scripts/guards/no-raw-history-write.sh`).
 *
 * The App Router patches `history.pushState` and `replaceState` so that `usePathname` and `useSearchParams` follow a
 * write made outside the router. A write whose data carries the router's own `__NA` marker is taken for one of its own
 * and is **not** synced, and `window.history.state` always carries it. So `null` is passed, never the current state:
 * the patch copies its internal state into the new entry itself. A write that skips the sync leaves the router holding
 * the old address, and a later link to that address then does nothing.
 *
 * The patch is installed by an effect of the router, and a child's effects run before its parent's: on a page's first
 * load, a write made by a mount effect (`?tour=1`, the channel link's token) can come before it. Nothing then copies
 * the router's state, and the `null` would leave the entry without it (Back and Forward ignore such an entry). That is
 * seen right after the write: the old state is put back, and the write is made again once the effects have run.
 *
 * `url` is absolute or relative to the current address. Writing the address that is already shown does nothing.
 */
export function writeUrl(url: URL | string, mode: "push" | "replace" = "replace"): void {
  const next = new URL(url, window.location.href);
  if (next.href === window.location.href) return;
  const path = `${next.pathname}${next.search}${next.hash}`;
  const before: unknown = window.history.state;
  if (mode === "push") window.history.pushState(null, "", path);
  else window.history.replaceState(null, "", path);
  if (isRouterState(before) && !isRouterState(window.history.state)) {
    window.history.replaceState(before, "", path);
    window.setTimeout(() => {
      // Only if nothing else has moved the address meanwhile.
      if (window.location.href === next.href) window.history.replaceState(null, "", path);
    }, 0);
  }
}

const isRouterState = (state: unknown): boolean => (state as { __NA?: boolean } | null)?.__NA === true;
