#!/usr/bin/env node
// FIX-325: the slowest tests of one nextest shard, from its JUnit file, as Markdown for the job summary.
//   node scripts/ci/slowest-tests.mjs <junit.xml> [count]
// Also lists every test that failed or was flaky (nextest's JUnit marks a test that failed and then passed on a
// retry with <flakyFailure>; retries are off in this repository, so that list should stay empty).
import { readFileSync } from "node:fs";

const [file, countArg] = process.argv.slice(2);
if (!file) {
  console.error("usage: slowest-tests.mjs <junit.xml> [count]");
  process.exit(2);
}
const count = Number(countArg ?? 20);
const xml = readFileSync(file, "utf8");

const cases = [];
for (const m of xml.matchAll(/<testcase\b([^>]*?)(\/>|>([\s\S]*?)<\/testcase>)/g)) {
  const attr = (name) => new RegExp(`\\b${name}="([^"]*)"`).exec(m[1])?.[1] ?? "";
  const body = m[3] ?? "";
  cases.push({
    name: `${attr("classname")} ${attr("name")}`.trim(),
    secs: Number(attr("time")) || 0,
    flaky: body.includes("<flakyFailure") || body.includes("<flakyError"),
    failed: body.includes("<failure") || body.includes("<error"),
  });
}

const total = cases.reduce((sum, c) => sum + c.secs, 0);
console.log(`### ${cases.length} tests, ${(total / 60).toFixed(1)} min of test time\n`);
for (const c of cases.filter((c) => c.failed || c.flaky)) console.log(`- ${c.flaky ? "flaky" : "failed"}: \`${c.name}\``);
console.log(`\n| # | seconds | test |\n|---|---|---|`);
cases
  .sort((a, b) => b.secs - a.secs)
  .slice(0, count)
  .forEach((c, i) => console.log(`| ${i + 1} | ${c.secs.toFixed(1)} | \`${c.name}\` |`));
