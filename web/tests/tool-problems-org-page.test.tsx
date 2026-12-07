// P6-FRIC-3 security review: the organization's issue page starts afresh when the organization in the address changes,
// even for the same issue id and with both organizations already loaded (the gate then never shows its loading state).
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { render, screen, within } from "@testing-library/react";
import { describe, expect, it, vi } from "vitest";

const route = vi.hoisted(() => ({ params: { org: "acme", id: "" } }));

vi.mock("next/navigation", async () => {
  const s = await import("./support/tool-problems");
  return {
    usePathname: () => `/o/${route.params.org}/tool-problems/${route.params.id}`,
    useRouter: () => ({ push: vi.fn(), replace: vi.fn() }),
    useSearchParams: s.useAddressSearchParams,
    useParams: () => route.params,
  };
});

import OrgIssuePage from "@/app/o/[org]/tool-problems/[id]/page";

import { json } from "./support/api";
import { exportResponse, id, issue, stubApi, type Call } from "./support/tool-problems";
import { setupUser } from "./support/user";

const ORGS = { acme: { id: "org-1", name: "Acme" }, globex: { id: "org-2", name: "Globex" } } as const;

function routes() {
  const out: Record<string, (c: Call) => Response> = {
    "GET /v1/resolve": (c) => {
      const slug = c.query.get("org") as keyof typeof ORGS;
      return json(200, { org: { ...ORGS[slug], slug } });
    },
  };
  for (const [slug, o] of Object.entries(ORGS)) {
    const base = `GET /v1/orgs/${o.id}`;
    out[base] = () => json(200, { ...o, slug, my_role: "owner", contacts: [], settings: { share_tool_problems: true } });
    out[`${base}/tool-problems/${id(1)}`] = () => json(200, issue(1, { title: `The problem as ${o.name} sees it` }));
    out[`${base}/tool-problems/${id(1)}/reports`] = () => json(200, { items: [], hidden: { not_shared: 0, deleted: 0 } });
    out[`${base}/tool-problems/${id(1)}/export`] = () => exportResponse(`${o.name}'s copy`, 1, 0);
  }
  return out;
}

describe("the organization's issue page (P6-FRIC-3)", () => {
  it("carries no dialog over when the organization in the address changes", async () => {
    stubApi(routes());
    const user = setupUser();
    const qc = new QueryClient({ defaultOptions: { queries: { retry: false, staleTime: Infinity } } });
    const tree = () => (
      <QueryClientProvider client={qc}>
        <OrgIssuePage />
      </QueryClientProvider>
    );
    // Both organizations are read once, so the later switches find them cached.
    route.params = { org: "globex", id: id(1) };
    const view = render(tree());
    await screen.findByRole("heading", { level: 1, name: "The problem as Globex sees it" });
    route.params = { org: "acme", id: id(1) };
    view.rerender(tree());
    await screen.findByRole("heading", { level: 1, name: "The problem as Acme sees it" });

    // The one dialog an organization's page has: the copy, when the browser has no clipboard to give.
    Object.defineProperty(navigator, "clipboard", { value: undefined, configurable: true });
    await user.click(screen.getByRole("button", { name: "Copy feedback" }));
    const dialog = await screen.findByRole("dialog");
    expect(within(dialog).getByRole("textbox")).toHaveValue("Acme's copy");

    route.params = { org: "globex", id: id(1) };
    view.rerender(tree());
    // By its text: an open dialog would hide the page behind it from the role queries.
    await screen.findByText("The problem as Globex sees it", { selector: "h1 *" });
    expect(screen.queryByRole("dialog")).toBeNull();
    expect(screen.queryByDisplayValue("Acme's copy")).toBeNull();
  });
});
