// P6-FRIC-3 (SEC-181 (2)): every report field, title, description, note and target is rendered as text. Nothing on
// these pages turns it into HTML, Markdown or a link.
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { render, screen } from "@testing-library/react";
import { readdirSync, readFileSync } from "node:fs";
import { join } from "node:path";
import { describe, expect, it, vi } from "vitest";

vi.mock("next/navigation", async () => {
  const s = await import("./support/tool-problems");
  return {
    usePathname: () => "/admin/tool-problems",
    useRouter: () => ({ push: vi.fn(), replace: vi.fn() }),
    useSearchParams: s.useAddressSearchParams,
    useParams: () => ({}),
  };
});

import { ProblemIssue } from "@/components/tool-problems/problem-issue";
import { ProblemList } from "@/components/tool-problems/problem-list";

import { json } from "./support/api";
import { wrap } from "./support/render";
import { INSTANCE, ORG, id, issue, listOf, report, row, stubApi } from "./support/tool-problems";
import type { ProblemScope } from "@/lib/api/tool-problems";

const EVIL = {
  script: "<script>window.pwned=1</script>",
  img: '<img src=x onerror="window.pwned=1">',
  markdown: "# Heading **bold** [click me](https://evil.test/a) ![i](https://evil.test/i.png)",
  link: "see https://evil.test/b and javascript:alert(1)",
};

/** No element made from the hostile text. */
function expectOnlyText(root: HTMLElement) {
  expect(root.querySelector("script")).toBeNull();
  expect(root.querySelector("img")).toBeNull();
  expect(root.querySelector("strong, b, em, h1 ~ h1")).toBeNull();
  for (const a of root.querySelectorAll("a")) expect(a.getAttribute("href")).not.toMatch(/evil|javascript/);
  expect((window as unknown as { pwned?: number }).pwned).toBeUndefined();
}

describe("report text is only ever text (SEC-181)", () => {
  it("on the list: titles and targets", async () => {
    stubApi({ "GET /v1/admin/tool-problems": () => listOf([row(1, { title: EVIL.script + EVIL.markdown, targets: [EVIL.img, EVIL.link] })]) });
    const { container } = wrap(<ProblemList scope={INSTANCE} />, { moreControls: false });
    expect(await screen.findByText(EVIL.script + EVIL.markdown)).toBeInTheDocument();
    expect(container.textContent).toContain(EVIL.img);
    expectOnlyText(container);
  });

  it("on the issue page: title, description, report fields, notes, targets and maintainers", async () => {
    stubApi({
      [`GET /v1/admin/tool-problems/${id(1)}`]: () =>
        json(
          200,
          issue(1, {
            title: EVIL.script,
            description: EVIL.markdown,
            targets_detail: [{ kind: "app", target: EVIL.img, maintainer: { kind: "publisher", label: EVIL.link, url: "javascript:alert(2)" }, versions: [] }],
            history: [{ at: "2026-11-01T10:00:00Z", kind: "resolved", by: { id: null, display_name: EVIL.img }, resolve: { how: "now", version: null, at: "2026-11-01T10:00:00Z" }, note: EVIL.markdown }],
            signals: [{ signal: EVIL.script, count: 1, policy: false }],
          }),
        ),
      [`GET /v1/admin/tool-problems/${id(1)}/reports`]: () =>
        json(200, {
          items: [report(1, { tried: EVIL.script, happened: EVIL.markdown, workaround: EVIL.link, organization_label: EVIL.img, model: EVIL.img, version: EVIL.script })],
          hidden: { not_shared: 0, deleted: 0 },
        }),
    });
    const { container } = wrap(<ProblemIssue scope={INSTANCE} id={id(1)} />, { moreControls: false });
    await screen.findByText(EVIL.link);
    for (const t of Object.values(EVIL)) expect(container.textContent).toContain(t);
    expect(container.textContent).toContain("javascript:alert(2)");
    expectOnlyText(container);
  });

  it("shows nothing of one organization once the page is another's, even while its list is still loading", async () => {
    stubApi({
      "GET /v1/orgs/org-1/tool-problems": () => listOf([row(1, { title: "Only Acme sees this" })]),
      // The other organization's list never answers.
      "GET /v1/orgs/org-2/tool-problems": () => new Promise<Response>(() => {}),
    });
    const qc = new QueryClient({ defaultOptions: { queries: { retry: false } } });
    const page = (scope: ProblemScope) => (
      <QueryClientProvider client={qc}>
        <ProblemList scope={scope} />
      </QueryClientProvider>
    );
    const view = render(page(ORG));
    await screen.findByText("Only Acme sees this");
    view.rerender(page({ kind: "org", orgId: "org-2", slug: "globex", name: "Globex" }));
    expect(screen.getByRole("heading", { level: 1, name: "Tool problems in Globex" })).toBeInTheDocument();
    expect(screen.queryByText("Only Acme sees this")).toBeNull();
  });

  it("no component of these pages can render HTML or Markdown", () => {
    const dir = join(__dirname, "..", "src", "components", "tool-problems");
    const files = readdirSync(dir).filter((f) => /\.tsx?$/.test(f));
    expect(files.length).toBeGreaterThan(3);
    for (const f of files) {
      const src = readFileSync(join(dir, f), "utf8");
      expect(src, f).not.toMatch(/dangerouslySetInnerHTML|innerHTML|components\/ui\/markdown|ui\/markdown|HighlightedText|react-markdown/);
    }
  });
});
