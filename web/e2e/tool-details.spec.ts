import AxeBuilder from "@axe-core/playwright";
import { expect, test, type Page } from "@playwright/test";

import { DEFAULT, MINE, openChat, type Ev, type Fixture } from "./support/chat-mock";
import { overflow } from "./support/open";

// P6-DETAILS (docs/14 §Agent chat): a tool call opens to its full input and output, from the keyboard, in both
// themes and at 390 px without the page scrolling sideways.

const at = (m: number) => new Date(Date.now() - m * 60_000).toISOString();
const events: Ev[] = [
  { seq: 1, type: "turn.queued", ts: at(5), payload: { turn_id: "t1", speaker_label: "Ada Lovelace", door: "dashboard", text: "Run the tests.", attachments: [] } },
  { seq: 2, type: "tool.started", ts: at(4), payload: { turn_id: "t1", call_id: "k1", name: "Bash", summary: "cargo test" } },
  { seq: 3, type: "tool.finished", ts: at(4), payload: { turn_id: "t1", call_id: "k1", ok: false, summary: "exit 101" } },
  { seq: 4, type: "text", ts: at(3), payload: { turn_id: "t1", message_id: "m4", text: "One test failed." } },
  { seq: 5, type: "turn.finished", ts: at(3), payload: { turn_id: "t1", status: "ok" } },
];
const fx: Fixture = { ...DEFAULT, events: { [MINE.id]: events } };

const COMMAND = `cargo test -- ${"--a-very-long-flag-without-any-break".repeat(6)}`;
const OUTPUT = Array.from({ length: 40 }, (_, i) => `line ${i + 1} ${"x".repeat(150)}`).join("\n");

const item = (n: number, part: string, over: Record<string, unknown> = {}) => ({
  id: `d${n}`, turn_id: "t1", n, part, call_id: "k1", parent_call_id: null, name: part === "tool_input" ? "Bash" : null,
  ok: part === "tool_output" ? false : null, preview: "", size: 100, cut: null, children: 0, at: at(4), ...over,
});

async function serveDetails(page: Page) {
  const list = [item(5, "thinking", { call_id: null, preview: "Run them" }), item(6, "thinking", { call_id: null, preview: "Then fix" }), item(1, "tool_input", { children: 2 }), item(2, "tool_output", { cut: 12288 })];
  const under = { call_id: null, parent_call_id: "k1" };
  const thread = [item(3, "prompt", under), item(4, "text", under)];
  const bodies: Record<string, string> = { d5: `Run them ${"z".repeat(200)}`, d6: `Then fix ${"w".repeat(200)}`, d1: COMMAND, d2: OUTPUT, d3: COMMAND, d4: `Found **it** ${"y".repeat(200)}` };
  await page.route("**/v1/conversations/*/turns/*/details**", (route) => {
    const url = new URL(route.request().url());
    const last = url.pathname.split("/").pop() ?? "";
    const found = [...list, ...thread].find((d) => d.id === last);
    const body = found
      ? { ...found, body: bodies[found.id] }
      : { items: url.searchParams.get("parent") ? thread : list, next_after: 4, capped: false, removed: false, withheld: false };
    return route.fulfill({ status: 200, contentType: "application/json", body: JSON.stringify(body) });
  });
}

async function serious(page: Page) {
  const { violations } = await new AxeBuilder({ page }).analyze();
  return violations.filter((v) => v.impact === "serious" || v.impact === "critical").map((v) => `${v.id}: ${v.nodes.map((n) => n.target.join(" ")).slice(0, 3).join(" | ")}`);
}

for (const scheme of ["light", "dark"] as const) {
  for (const width of [1280, 390]) {
    test(`a tool call's details, ${scheme}, ${width} px`, async ({ page }) => {
      await page.setViewportSize({ width, height: 844 });
      await openChat(page, scheme, fx, `?c=${MINE.id}`);
      await serveDetails(page);
      const log = page.getByRole("log");
      await log.getByText("Used 1 tool").click();

      const open = log.getByRole("button", { name: "Show input and output: cargo test" });
      await open.focus();
      await page.keyboard.press("Enter");
      await expect(log.getByRole("button", { name: "Hide input and output: cargo test" })).toHaveAttribute("aria-expanded", "true");

      await expect(log.getByRole("region", { name: "Input" })).toContainText("cargo test --");
      // The subagent's thread, under the call: long words wrap or scroll inside it.
      const thread = log.getByRole("region", { name: "Subagent" });
      await expect(thread.getByRole("region", { name: "Task" })).toContainText("cargo test --");
      await expect(thread.locator("strong")).toHaveText("it");
      const output = log.getByRole("region", { name: "Output" });
      await expect(output).toContainText("line 20 ");
      await expect(output).not.toContainText("line 21 ");
      await expect(log.getByText("12 KB left out of the middle.")).toBeVisible();
      await log.getByRole("button", { name: "Show all 40 lines" }).click();
      await expect(output).toContainText("line 40 ");

      // The turn ran a step after it thought: one row for both blocks, before that step, and after the answer there is none.
      const thinking = log.getByText("Thinking", { exact: true });
      await thinking.click();
      await expect(log.getByText(/^Run them z+$/)).toBeVisible();
      await expect(log.getByText(/^Then fix w+$/)).toBeVisible();

      expect(await overflow(page)).toBeLessThanOrEqual(0);
      expect(await serious(page)).toEqual([]);
    });
  }
}
