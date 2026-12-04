import { join } from "node:path";

import { describe, expect, it } from "vitest";

import { appRoutes, routeOf } from "../e2e/support/warm-up";

// (FIX-327) The mocked Playwright project requests every page once before its specs, so that no spec waits for
// `next dev` to compile one. A page missing from this list is compiled in the middle of a spec again.

describe("the Playwright warm-up's route list", () => {
  it("turns app directories into addresses: dynamic segments filled, groups and optional segments left out", () => {
    expect(routeOf([])).toBe("/");
    expect(routeOf(["o", "[org]", "w", "[ws]", "apps", "[app]"])).toBe("/o/warm-up/w/warm-up/apps/warm-up");
    expect(routeOf(["(signed-in)", "docs", "[...path]"])).toBe("/docs/warm-up");
    expect(routeOf(["@modal", "docs", "[[...path]]"])).toBe("/docs");
  });

  it("reads every page of src/app", () => {
    const routes = appRoutes(join(__dirname, "..", "src", "app"));
    expect(routes.length).toBeGreaterThan(60);
    expect(routes).toEqual(expect.arrayContaining(["/", "/o/warm-up/w/warm-up/apps", "/o/warm-up/w/warm-up/apps/warm-up", "/auth/login"]));
    for (const r of routes) expect(r).not.toMatch(/\[|\(|@/);
  });
});
