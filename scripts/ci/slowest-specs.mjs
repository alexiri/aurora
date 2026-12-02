#!/usr/bin/env node
// FIX-325: the slowest specs of one Playwright run, as a Markdown table for the job summary.
//   node scripts/ci/slowest-specs.mjs <playwright-json-report> [count]
// Reads the JSON reporter's output (PLAYWRIGHT_JSON_OUTPUT_NAME). Also prints the totals and the specs
// that did not end "expected" (failed, timed out, interrupted, or flaky when retries are on).
import { readFileSync } from "node:fs";

const [file, countArg] = process.argv.slice(2);
if (!file) {
  console.error("usage: slowest-specs.mjs <playwright-json-report> [count]");
  process.exit(2);
}
const count = Number(countArg ?? 20);
const report = JSON.parse(readFileSync(file, "utf8"));

const rows = [];
const walk = (suite) => {
  for (const spec of suite.specs ?? []) {
    for (const t of spec.tests ?? []) {
      const ms = (t.results ?? []).reduce((sum, r) => sum + (r.duration ?? 0), 0);
      rows.push({ where: `${spec.file}:${spec.line}`, title: spec.title, ms, status: t.status, project: t.projectName });
    }
  }
  for (const s of suite.suites ?? []) walk(s);
};
for (const s of report.suites ?? []) walk(s);

const total = rows.reduce((sum, r) => sum + r.ms, 0);
const cell = (s) => String(s).replaceAll("|", "\\|");
console.log(`### ${rows.length} specs, ${(total / 60000).toFixed(1)} min of spec time, wall ${((report.stats?.duration ?? 0) / 60000).toFixed(1)} min\n`);
const odd = rows.filter((r) => r.status !== "expected" && r.status !== "skipped");
if (odd.length) {
  console.log("Not green on the first try:\n");
  for (const r of odd) console.log(`- ${r.status}: \`${r.where}\` ${cell(r.title)}`);
  console.log("");
}
console.log(`| # | seconds | spec |\n|---|---|---|`);
rows
  .sort((a, b) => b.ms - a.ms)
  .slice(0, count)
  .forEach((r, i) => console.log(`| ${i + 1} | ${(r.ms / 1000).toFixed(1)} | \`${r.where}\` ${cell(r.title)} |`));
