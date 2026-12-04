import { readdirSync } from "node:fs";
import { join } from "node:path";

import type { FullConfig } from "@playwright/test";

// FIX-327: `next dev` compiles a route the first time something visits it. A spec that reaches a not-yet-compiled
// route by a click waits for that compile inside its own 5 s expectation (connect-dialog.spec.ts "Details leads to
// the app's setup page" on a cold shard runner). So before the first spec, every page of `src/app` is requested once.
// The list is read from the files, so a new page is warmed up without anyone adding it here.
//
// The mocked specs stay on `next dev` and not on a production build: React reports its warnings as console errors
// only in development (`openRoute` fails a spec on any of them), and the "fake" harness only shows there.

/** Stands in for every dynamic segment: the page is compiled whatever the value is. */
const PLACEHOLDER = "warm-up";
/** One route's compile; far above the slowest seen, so that a hung server fails the run with the route's name. */
const ROUTE_LIMIT_MS = 180_000;

/** The URL path of the page in `segments` (the directories under `src/app`). */
export function routeOf(segments: readonly string[]): string {
  const path = segments
    // Route groups and parallel slots are not part of the address; an optional catch-all may be left out.
    .filter((s) => !(s.startsWith("(") && s.endsWith(")")) && !s.startsWith("@") && !s.startsWith("[["))
    .map((s) => (s.startsWith("[") ? PLACEHOLDER : s));
  return `/${path.join("/")}`;
}

/** Every page of the app, as a URL path, from the files under `appDir`. */
export function appRoutes(appDir: string, segments: readonly string[] = []): string[] {
  const entries = readdirSync(join(appDir, ...segments), { withFileTypes: true });
  const here = entries.some((e) => e.isFile() && /^page\.(tsx|ts|jsx|js)$/.test(e.name)) ? [routeOf(segments)] : [];
  return [...here, ...entries.filter((e) => e.isDirectory() && !e.name.startsWith("_")).flatMap((e) => appRoutes(appDir, [...segments, e.name]))].sort();
}

/** Requests `path` and reads the whole answer, so the page has been compiled and rendered. Returns the time taken. */
async function visit(base: string, path: string): Promise<{ path: string; ms: number }> {
  const started = Date.now();
  const res = await fetch(new URL(path, base), { redirect: "manual", headers: { accept: "text/html" }, signal: AbortSignal.timeout(ROUTE_LIMIT_MS) });
  await res.text();
  // A page that cannot be built must stop the run here, with its name. 404 and a redirect are ordinary answers.
  if (res.status >= 500) throw new Error(`warm-up: ${path} answered ${res.status}`);
  return { path, ms: Date.now() - started };
}

export default async function warmUp(config: FullConfig) {
  const project = config.projects.find((p) => p.name === "mocked");
  const base = project?.use.baseURL;
  if (!base) return;
  // The last one is no page of ours: it compiles the not-found page.
  const routes = [...appRoutes(join(__dirname, "..", "..", "src", "app")), `/${PLACEHOLDER}-no-such-page`];
  const started = Date.now();
  const done: { path: string; ms: number }[] = [];
  // One at a time: a compile already uses every CPU, and the times then name the slow routes.
  for (const path of routes) done.push(await visit(base, path));
  const slowest = done.sort((a, b) => b.ms - a.ms).slice(0, 5);
  console.log(`warm-up: ${routes.length} routes in ${((Date.now() - started) / 1000).toFixed(1)} s; slowest: ${slowest.map((r) => `${r.path} ${(r.ms / 1000).toFixed(1)} s`).join(", ")}`);
}
