// C-1285: every turn error code of `docs/10-agents-conversations.md` has its own sentence in the dashboard.
// The chat line has the same list (`channels/failure_line.rs`).
import { readFileSync } from "node:fs";
import { join } from "node:path";
import { describe, expect, it } from "vitest";
import { errorCopy } from "@/lib/chat/transcript";

const ROWS = [
  "| Harness/provider terminal errors",
  "| (phase 4, FIX-025, D-158) Sandbox not ready",
  "| (phase 4, P4-HAR) No runner offers",
  "| (phase 6, P6-MODELMIX, D-528(d), C-1212)",
  "| `TURN_CEILING` reached",
];

const codes = () => {
  const doc = readFileSync(join(process.cwd(), "../docs/10-agents-conversations.md"), "utf8");
  const named = doc
    .split("\n")
    .filter((l) => ROWS.some((r) => l.startsWith(r)))
    .flatMap((l) => l.split("`").filter((_, i) => i % 2 === 1))
    .filter((c) => /^[a-z]+(_[a-z]+)+$/.test(c));
  return [...named, "no_model_key", "no_default_model", "turn_stalled", "never_started", "agent_restarted"];
};

const GENERIC = errorCopy("something_new").message;

describe("turn error copy", () => {
  it("has a sentence for every code", () => {
    expect(codes().length).toBeGreaterThan(15);
    for (const code of codes()) expect(errorCopy(code).message, code).not.toBe(GENERIC);
  });

  it("links the AI keys page where a key was refused or spent, and keeps the technical line", () => {
    for (const code of ["provider_auth", "provider_quota"]) {
      expect(errorCopy(code).link, code).toEqual({ label: "Open AI keys", path: "credentials", tab: "llm" });
      expect(errorCopy(code).showServerMessage, code).toBe(true);
    }
    expect(errorCopy("provider_overloaded").link).toBeUndefined();
  });
});
