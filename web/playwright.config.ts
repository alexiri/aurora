import { defineConfig } from "@playwright/test";

// AURORA_E2E_BASE_URL: run against an already-running stack (scripts/e2e/m1.sh --kind: the kind dev stack).
const external = process.env.AURORA_E2E_BASE_URL;

// AURORA_E2E_WEB_PORT (default 4100): the port of the dev server Playwright starts from THIS checkout.
// Several checkouts or lanes may share a machine: give each its own port.
//
// A server that is already listening on that port is never silently reused (it may belong to another
// checkout, and the suite would test the wrong code): Playwright then fails fast with "... is already
// used". Reuse is opt-in with AURORA_E2E_REUSE=1, for a harness that started the dev server of this
// checkout itself (scripts/e2e/m1.sh).
const port = Number(process.env.AURORA_E2E_WEB_PORT ?? "4100");
if (!Number.isInteger(port) || port < 1 || port > 65535) {
  throw new Error(`AURORA_E2E_WEB_PORT must be a TCP port, got "${process.env.AURORA_E2E_WEB_PORT}"`);
}
const webUrl = `http://localhost:${port}`;

// VTL-001: per-file parallelism. Every mock-based suite (support/mock-api.ts and friends: each test
// installs its own `page.route()` mocks, no shared server state) is worker-safe. The real-stack
// journeys stay one test per file, and onboarding-journeys.spec.ts — which mutates the shared
// instance's placement — declares `test.describe.configure({ mode: "serial" })` in-file, so
// parallel workers never reorder its steps. Run the real-stack specs through their scripts
// (scripts/e2e/first-run.sh, m1.sh), one file at a time.
// Default workers: Playwright's own default is "half the cores", which oversubscribes a shared
// 16-core dev host running sibling lanes. The server under test is the single-process `next dev`,
// which the workers share, so 4 is the measured sweet spot. Override: AURORA_E2E_WORKERS.
const defaultWorkers = 4;

// FIX-067: the real-stack specs share ONE kind stack (instance, placement, users) and must never run
// next to each other. They live in their own project with a single worker and no file parallelism;
// every other (mocked) spec stays in the parallel "mocked" project. The real-stack project is
// selected by `--project real-stack` (the scripts/e2e/*.sh wrappers pass spec paths, which match it).
// The project's own `workers: 1` (a per-project cap under the global limit) keeps its files from
// running on different workers at the same time.
const REAL_STACK = [
  /first-run\.spec\.ts$/,
  /m1\.spec\.ts$/,
  /no-default-model\.spec\.ts$/,
  /onboarding-journeys\.spec\.ts$/,
  /add-people-journey\.spec\.ts$/,
  // (P6-ICH-4) Needs real Mattermost and GitLab CE too: scripts/e2e/instance-integrations.sh. Skipped without them.
  /instance-integrations-(mattermost|gitlab)\.spec\.ts$/,
  // (P6-GL2-7) The screens of GitLab 2.0 on a throwaway stack with a real GitLab CE; skipped without AURORA_GL27_STATE.
  /p6-gl2-7-gitlab2\.spec\.ts$/,
];

// FIX-098: a project that runs against the PRODUCTION build (`next build` + `next start`), the only
// place the real Content-Security-Policy applies (dev adds 'unsafe-inline'/'unsafe-eval' and hid the
// terminal's stripped style attributes). Playwright starts every webServer for every run, so the
// production mode is a switch, not a second project of the default run: `pnpm e2e:prod` (or
// AURORA_E2E_PROD=1) runs ONLY the `production` project — specs named `*.prod.spec.ts` — against a
// production build of this checkout in its own dist dir. Port: AURORA_E2E_WEB_PROD_PORT (default
// 4110, never 4000).
const PROD_SPEC = /\.prod\.spec\.ts$/;
const prodMode = process.env.AURORA_E2E_PROD === "1";
const prodPort = Number(process.env.AURORA_E2E_WEB_PROD_PORT ?? "4110");
if (!Number.isInteger(prodPort) || prodPort < 1 || prodPort > 65535) {
  throw new Error(`AURORA_E2E_WEB_PROD_PORT must be a TCP port, got "${process.env.AURORA_E2E_WEB_PROD_PORT}"`);
}
const prodUrl = `http://localhost:${prodPort}`;
const prodDist = ".next-e2e-prod";

// FIX-146 (D-232 (i)): browser tracing is on only when the web workload has AURORA_TRACING_SAMPLE_RATIO, which
// the root layout reads at request time. `tracing.spec.ts` therefore runs in its own project against a second dev
// server of this checkout (own port, own dist dir) started with the variable; the default server has none, so the
// same spec also proves that without it nothing loads and nothing is sent. Port: AURORA_E2E_WEB_TRACING_PORT
// (default 4120).
const TRACING_SPEC = /tracing\.spec\.ts$/;
const tracingPort = Number(process.env.AURORA_E2E_WEB_TRACING_PORT ?? "4120");
if (!Number.isInteger(tracingPort) || tracingPort < 1 || tracingPort > 65535) {
  throw new Error(`AURORA_E2E_WEB_TRACING_PORT must be a TCP port, got "${process.env.AURORA_E2E_WEB_TRACING_PORT}"`);
}
const tracingUrl = `http://localhost:${tracingPort}`;

export default defineConfig({
  testDir: "./e2e",
  timeout: 90_000,
  // FIX-327: every page is requested once from the fresh `next dev` before the first spec, so that no spec waits for a
  // route to compile (e2e/support/warm-up.ts). Not for a production build or a stack that is already running.
  globalSetup: prodMode || external ? undefined : "./e2e/support/warm-up.ts",
  // Per-project parallelism below.
  fullyParallel: true,
  // Locally no retries (a retry hides a flake); CI keeps its own explicit value via AURORA_E2E_RETRIES.
  retries: process.env.AURORA_E2E_RETRIES ? Number(process.env.AURORA_E2E_RETRIES) : 0,
  workers: process.env.AURORA_E2E_WORKERS ? Number(process.env.AURORA_E2E_WORKERS) : defaultWorkers,
  projects: prodMode
    ? [{ name: "production", testMatch: PROD_SPEC, fullyParallel: true, use: { baseURL: prodUrl } }]
    : [
        { name: "mocked", testIgnore: [...REAL_STACK, PROD_SPEC, TRACING_SPEC], fullyParallel: true },
        { name: "tracing", testMatch: TRACING_SPEC, fullyParallel: true, use: { baseURL: tracingUrl } },
        // One worker, files and tests strictly in order: they share one stack.
        { name: "real-stack", testMatch: REAL_STACK, fullyParallel: false, workers: 1 },
      ],
  // FIX-325: under CI a failed spec keeps its trace and screenshot (uploaded by the job), so a flake can be told
  // from a regression without a second run. Not `on-first-retry`: retries stay off.
  use: {
    baseURL: external ?? webUrl,
    ...(process.env.CI ? { trace: "retain-on-failure" as const, screenshot: "only-on-failure" as const } : {}),
  },
  webServer: prodMode
    ? {
        command: `AURORA_NEXT_DIST_DIR=${prodDist} pnpm exec next build && AURORA_NEXT_DIST_DIR=${prodDist} pnpm exec next start -p ${prodPort}`,
        url: prodUrl,
        timeout: 600_000,
        reuseExistingServer: false,
      }
    : external
      ? undefined
      : [
          {
            command: `pnpm exec next dev -p ${port}`,
            url: webUrl,
            reuseExistingServer: process.env.AURORA_E2E_REUSE === "1",
          },
          {
            command: `AURORA_TRACING_SAMPLE_RATIO=1 AURORA_NEXT_DIST_DIR=.next-e2e-tracing pnpm exec next dev -p ${tracingPort}`,
            url: tracingUrl,
            reuseExistingServer: process.env.AURORA_E2E_REUSE === "1",
          },
        ],
});
