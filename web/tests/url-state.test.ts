import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { writeUrl } from "@/lib/url-state";

// FIX-301 (D-521): the one place the dashboard writes the address. Next patches `pushState`/`replaceState` and skips
// the router's sync for a write whose data carries its own `__NA` marker, which `window.history.state` always does,
// so every write passes `null`.

const START = "/o/acme/w/main/agents/daneel?tab=chat&c=1";

beforeEach(() => window.history.replaceState({ __NA: true }, "", START));
afterEach(() => {
  vi.restoreAllMocks();
  vi.useRealTimers();
});

/** Next's patch: a write that carries the router's marker passes through unsynced; any other gets the marker copied in. */
function spies(synced: string[] = []) {
  const wrap = (name: "pushState" | "replaceState") => {
    const original = window.history[name].bind(window.history);
    return vi.spyOn(window.history, name).mockImplementation((data: unknown, unused: string, url?: string | URL | null) => {
      if ((data as { __NA?: boolean } | null)?.__NA) return original(data, unused, url);
      synced.push(String(url));
      original({ __NA: true }, unused, url);
    });
  };
  return { push: wrap("pushState"), replace: wrap("replaceState") };
}

describe("writeUrl", () => {
  it("replaces by default, passing null and never the page's own history state", () => {
    const { push, replace } = spies();
    writeUrl("/o/acme/w/main/agents/daneel?tab=memory");
    expect(replace).toHaveBeenCalledWith(null, "", "/o/acme/w/main/agents/daneel?tab=memory");
    expect(push).not.toHaveBeenCalled();
    expect(window.location.search).toBe("?tab=memory");
  });

  it("pushes when asked, passing null", () => {
    const { push, replace } = spies();
    writeUrl("?tab=files&path=%2Fworkspace%2Fsrc", "push");
    expect(push).toHaveBeenCalledWith(null, "", "/o/acme/w/main/agents/daneel?tab=files&path=%2Fworkspace%2Fsrc");
    expect(replace).not.toHaveBeenCalled();
  });

  it("takes a URL object and keeps its hash", () => {
    const { replace } = spies();
    const url = new URL(window.location.href);
    url.searchParams.set("tab", "instructions");
    url.hash = "a-model";
    writeUrl(url);
    expect(replace).toHaveBeenCalledWith(null, "", "/o/acme/w/main/agents/daneel?tab=instructions&c=1#a-model");
  });

  // A mount effect on a page's first load runs before the router's effect installs the patch.
  it("before the router's patch is installed, keeps the router's state and writes again once it is", () => {
    vi.useFakeTimers();
    writeUrl("/o/acme/w/main/agents/daneel?tab=chat");
    expect(window.location.search).toBe("?tab=chat");
    expect(window.history.state).toEqual({ __NA: true });
    const synced: string[] = [];
    spies(synced);
    vi.runAllTimers();
    expect(synced).toEqual(["/o/acme/w/main/agents/daneel?tab=chat"]);
  });

  it("does not write again over an address that has moved on meanwhile", () => {
    vi.useFakeTimers();
    writeUrl("/o/acme/w/main/agents/daneel?tab=chat");
    window.history.replaceState({ __NA: true }, "", "/o/acme/w/main/agents/daneel?tab=memory");
    const synced: string[] = [];
    spies(synced);
    vi.runAllTimers();
    expect(synced).toEqual([]);
    expect(window.location.search).toBe("?tab=memory");
  });

  it.each(["replace", "push"] as const)("does nothing for the address it is already on (%s)", (mode) => {
    const { push, replace } = spies();
    writeUrl(START, mode);
    writeUrl(new URL(window.location.href), mode);
    expect(push).not.toHaveBeenCalled();
    expect(replace).not.toHaveBeenCalled();
  });
});
