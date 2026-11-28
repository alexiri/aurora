import { act, renderHook } from "@testing-library/react";
import { beforeEach, describe, expect, it, vi } from "vitest";

import { useTabParam } from "@/lib/use-tab-param";

// P5-REFINE-13 (owner's "Try it in chat" bug): a navigation to the same agent that arrives with no `?tab=` leaves the
// page the person was on (Access) because the tab is state. The hook now follows the router back to the default page.

let search = "tab=access";
vi.mock("next/navigation", () => ({ useSearchParams: () => new URLSearchParams(search) }));

const PAGES = ["chat", "instructions", "access"] as const;

beforeEach(() => {
  search = "tab=access";
  window.history.replaceState(null, "", "/o/acme/w/main/agents/daneel?tab=access");
});

describe("useTabParam", () => {
  it("reads ?tab= on load", () => {
    const { result } = renderHook(() => useTabParam(PAGES, "chat"));
    expect(result.current[0]).toBe("access");
  });

  it("a navigation that arrives with no tab resets to the default page", () => {
    const { result, rerender } = renderHook(() => useTabParam(PAGES, "chat"));
    expect(result.current[0]).toBe("access");
    search = "draft=hi";
    window.history.replaceState(null, "", "/o/acme/w/main/agents/daneel?draft=hi");
    rerender();
    expect(result.current[0]).toBe("chat");
  });

  it("uses the default of `initial` when the hook has one", () => {
    const { result, rerender } = renderHook(() => useTabParam(PAGES, "chat", { initial: () => "instructions" }));
    search = "";
    window.history.replaceState(null, "", "/o/acme/w/main/agents/daneel");
    rerender();
    expect(result.current[0]).toBe("instructions");
  });

  it("a person's own tab click (history.replaceState with tab=) is not a reset", () => {
    const { result, rerender } = renderHook(() => useTabParam(PAGES, "chat"));
    act(() => result.current[1]("instructions"));
    search = "tab=instructions";
    rerender();
    expect(result.current[0]).toBe("instructions");
  });

  // (FIX-301, D-521) View on a memory card: the router said `tab=memory`, the person clicked Chat, and the link to
  // `tab=memory` was "no change" to a router that never heard of the click. The mock below does what Next's patch does.
  it("a local setTab followed by a router value equal to the earlier router value switches", () => {
    search = "tab=access";
    window.history.replaceState({ __NA: true }, "", "/o/acme/w/main/agents/daneel?tab=access");
    const original = window.history.replaceState.bind(window.history);
    const patched = vi.spyOn(window.history, "replaceState").mockImplementation((data: unknown, unused: string, url?: string | URL | null) => {
      if ((data as { __NA?: boolean } | null)?.__NA) return original(data, unused, url);
      original({ __NA: true }, unused, url);
      search = new URL(String(url), window.location.href).search.slice(1);
    });
    const { result, rerender } = renderHook(() => useTabParam(PAGES, "chat"));
    act(() => result.current[1]("chat"));
    rerender();
    expect(result.current[0]).toBe("chat");
    // The link's navigation: back to the value the router had before the click.
    search = "tab=access";
    rerender();
    expect(result.current[0]).toBe("access");
    patched.mockRestore();
  });

  // The router applies a write in a transition. A link followed before that has rendered is batched with it, so the
  // router goes from the old address straight to the link's and never shows the tab the person clicked: only the rest
  // of the query tells the two apart (Memory, then Chat, then View).
  it("follows a link whose tab equals the router's last one when the router never showed the click in between", () => {
    const { result, rerender } = renderHook(() => useTabParam(PAGES, "chat"));
    act(() => result.current[1]("instructions"));
    // The urgent render of the click: the router has not moved yet, and the click stands.
    rerender();
    expect(result.current[0]).toBe("instructions");
    search = "tab=access&memory=grafana";
    rerender();
    expect(result.current[0]).toBe("access");
  });

  it("follows the router from one valid tab to another while window.location still shows the old one (Try it in chat from Access)", () => {
    const { result, rerender } = renderHook(() => useTabParam(PAGES, "chat"));
    expect(result.current[0]).toBe("access");
    // The link's navigation renders before the location is updated: the router says chat, window.location still says access.
    search = "tab=chat&draft=hi";
    rerender();
    expect(result.current[0]).toBe("chat");
  });

  it("adopts a new ?tab= from the router", () => {
    const { result, rerender } = renderHook(() => useTabParam(PAGES, "chat"));
    search = "tab=chat";
    // window.location is still the previous page's (no tab) while the router has the link's
    window.history.replaceState(null, "", "/o/acme/w/main/agents/daneel");
    rerender();
    expect(result.current[0]).toBe("chat");
  });
});
