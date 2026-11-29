import { act, fireEvent, screen, waitFor } from "@testing-library/react";
import { useEffect, useState } from "react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { MemoryTab } from "@/components/memory/memory-tab";
import { SkillsTab } from "@/components/skills/skills-tab";

import { json } from "./support/api";
import { wrap } from "./support/render";
import { applied, effective, me, routes, skill } from "./support/skills";

// FIX-301 (D-521): the router now sees what a page writes itself (`writeUrl`), so a list's memory of its own last
// write must not outlive the next change: a link back to something the page once wrote is a link like any other.

// The router follows the address, as Next does for a `writeUrl`.
vi.mock("next/navigation", () => ({
  useParams: () => ({ org: "acme", ws: "main" }),
  usePathname: () => "/o/acme/w/main/agents/daneel",
  useRouter: () => ({ push: vi.fn(), replace: vi.fn() }),
  useSearchParams: () => new URLSearchParams(window.location.search),
}));

const START = "/o/acme/w/main/agents/daneel";
/** A link to this page: the address changes and the page renders again. */
const follow = (query: string) =>
  act(() => {
    window.history.replaceState(null, "", `${START}${query}`);
    window.dispatchEvent(new Event("test:navigated"));
  });

/** The page under a parent that renders it again after `follow`. */
function Linked({ children }: { children: () => React.ReactNode }) {
  const [, setRenders] = useState(0);
  useEffect(() => {
    const render = () => setRenders((n) => n + 1);
    window.addEventListener("test:navigated", render);
    return () => window.removeEventListener("test:navigated", render);
  }, []);
  return <>{children()}</>;
}

const memory = (key: string, title: string) => ({
  key, title, description: null, content: `About ${title}.`, index_line: key, revision: 1, locked: false, locked_at: null, locked_by: null,
  created_at: "2026-11-01T00:00:00Z", updated_at: "2026-11-01T00:00:00Z", added_by: { kind: "unknown" }, changed_by: { kind: "unknown" }, last_used: null,
});

beforeEach(() => vi.stubGlobal("scrollTo", () => undefined));
afterEach(() => vi.unstubAllGlobals());

describe("a link followed after the list wrote the address", () => {
  it("?memory=: choose one, follow a link to another, then a link back to the chosen one", async () => {
    window.history.replaceState(null, "", `${START}?tab=memory&memory=tea`);
    routes({
      "GET /v1/me": () => json(200, me()),
      "GET /v1/agents/a1/memories": () => json(200, { items: [memory("tea", "Tea"), memory("coffee", "Coffee")], next_cursor: null }),
    });
    wrap(<Linked>{() => <MemoryTab agentId="a1" agentName="Daneel" />}</Linked>);
    await screen.findByRole("article", { name: "Tea" });
    fireEvent.click(screen.getByRole("button", { name: /Coffee/ }));
    await screen.findByRole("article", { name: "Coffee" });
    expect(window.location.search).toContain("memory=coffee");
    follow("?tab=memory&memory=tea");
    await screen.findByRole("article", { name: "Tea" });
    follow("?tab=memory&memory=coffee");
    await screen.findByRole("article", { name: "Coffee" });
  });

  it("?skill=: the same", async () => {
    window.history.replaceState(null, "", `${START}?tab=skills`);
    const [triage, summarize] = [skill({ id: "s1", name: "triage-alerts" }), skill({ id: "s2", name: "summarize" })];
    routes({
      "GET /v1/me": () => json(200, me()),
      "GET /v1/agents/a1/skills/effective": effective([applied(triage), applied(summarize)]),
    });
    wrap(<Linked>{() => <SkillsTab agentId="a1" orgId="o1" wsId="w1" handle="daneel" agentName="Daneel" />}</Linked>);
    // The panel beside the list is headed by the chosen skill's name.
    const open = (name: RegExp) => waitFor(() => expect(screen.getByRole("heading", { name, level: 3 })).toBeTruthy());
    fireEvent.click(await screen.findByRole("button", { name: "summarize" }));
    await open(/^summarize$/i);
    follow("?tab=skills&skill=s1");
    await open(/^triage.alerts$/i);
    follow("?tab=skills&skill=s2");
    await open(/^summarize$/i);
  });
});
