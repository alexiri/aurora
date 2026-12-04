import { existsSync, readdirSync, readFileSync, statSync } from "node:fs";
import { join } from "node:path";

import { describe, expect, it } from "vitest";

import { AUDIT_SENTENCE, auditActionLabel, auditActor, auditFilterGroups, auditWords } from "@/lib/labels";

// (P5-REFINE-20, workspace-3, admin-10) Every action the API writes to the audit log has a sentence: the fallback "did
// something (“…”)" is a failure here, for any action on the list the Rust call sites give.

const ROOT = join(__dirname, "..", "..");
const FIXTURE = JSON.parse(readFileSync(join(__dirname, "fixtures", "audit-actions.json"), "utf8")) as { actions: string[] };

/** Every non-test `.rs` file under `dir`. */
function rustFiles(dir: string): string[] {
  if (!existsSync(dir)) return [];
  return readdirSync(dir).flatMap((name) => {
    const p = join(dir, name);
    if (statSync(p).isDirectory()) return name === "tests" || name === "target" ? [] : rustFiles(p);
    return name.endsWith(".rs") ? [p] : [];
  });
}

const ACTION = '"([a-z][a-z0-9_]*(?:\\.[a-z][a-z0-9_]*)+)"';
const NOT_ACTIONS = /^(aurora|http|db|otel|url|email)\./;

/** The actions the Rust call sites name: `AuditEvent::by/new(.., "x")`, `action: "x"` fields and the security-critical set. */
function actionsInRust(): string[] {
  const found = new Set<string>();
  const sources = [join(ROOT, "services", "aurora-api", "src"), ...readdirSync(join(ROOT, "crates")).map((c) => join(ROOT, "crates", c, "src"))];
  for (const file of sources.flatMap(rustFiles)) {
    const text = readFileSync(file, "utf8");
    for (const m of text.matchAll(new RegExp(`AuditEvent::(?:by|new)\\([\\s\\S]{0,400}?${ACTION}`, "g"))) found.add(m[1]!);
    for (const m of text.matchAll(new RegExp(`\\baction:\\s*${ACTION}`, "g"))) found.add(m[1]!);
  }
  const critical = readFileSync(join(ROOT, "crates", "aurora-core", "src", "audit.rs"), "utf8");
  const block = /SECURITY_CRITICAL_ACTIONS[^=]*=\s*&\[([\s\S]*?)\];/.exec(critical)?.[1] ?? "";
  for (const m of block.matchAll(new RegExp(ACTION, "g"))) found.add(m[1]!);
  return [...found].filter((a) => !NOT_ACTIONS.test(a)).sort();
}

describe("audit actions in words", () => {
  it("has a sentence template for every action the API writes, and none says 'did something'", () => {
    const missing = FIXTURE.actions.filter((a) => !(a in AUDIT_SENTENCE));
    expect(missing, "an action the API writes needs its template in lib/labels.ts (AUDIT_SENTENCE)").toEqual([]);
    for (const action of FIXTURE.actions) {
      const w = auditWords({ action, actor_label: "alice@example.test", actor_kind: "user", actor_name: "Alice Admin", metadata: {} }, null);
      expect(w.known, action).toBe(true);
      expect(w.sentence, action).not.toMatch(/did something/);
      // No dotted key, no machine slug and no e-mail address in what a person reads.
      expect(w.sentence, action).not.toMatch(/[a-z]\.[a-z]|_|@/);
      expect(w.sentence.startsWith("Alice ") || /^(A|An|The|Attachment|Aurora)\b/.test(w.sentence), `${action}: ${w.sentence}`).toBe(true);
    }
  });

  it("fails on the fallback: an action nobody wrote a template for says so", () => {
    const w = auditWords({ action: "made_up.thing_happened", actor_label: "bob@example.test", actor_name: "Bob Builder", metadata: {} }, null);
    expect(w).toMatchObject({ known: false, sentence: "Bob did something (“made up thing happened”)" });
  });

  it("lists every action the Rust call sites name, and the list is complete (drift test)", () => {
    const named = actionsInRust();
    expect(named.length, "the scan found the call sites").toBeGreaterThan(150);
    const unlisted = named.filter((a) => !FIXTURE.actions.includes(a));
    expect(unlisted, "add the action to tests/fixtures/audit-actions.json and its template to lib/labels.ts").toEqual([]);
  });

  it("names the actor: people by display name, a key, an agent and the platform's own jobs in words", () => {
    expect(auditActor({ actor_kind: "user", actor_label: "alice@example.test", actor_name: "Alice Admin" })).toEqual({ name: "Alice", full: "Alice Admin" });
    // No display name yet: the address's first part, never the address.
    expect(auditActor({ actor_kind: "user", actor_label: "alice@example.test", actor_name: null })).toEqual({ name: "Alice", full: "Alice" });
    // (batch 8) A display name that is itself the address (a person who never set one): the address's first part, never the address.
    expect(auditActor({ actor_kind: "user", actor_label: "erin@example.test", actor_name: "erin@example.test" })).toEqual({ name: "Erin", full: "Erin" });
    expect(auditWords({ action: "user.login", actor_label: "erin@example.test", actor_kind: "user", actor_name: "erin@example.test", metadata: {} }, null).sentence).toBe("Erin signed in");
    expect(auditActor({ actor_kind: "instance_admin", actor_label: "root@example.test", actor_name: "Root Admin" }).name).toBe("Root");
    expect(auditActor({ actor_kind: "service", actor_label: "bob@example.test", actor_name: "Bob Builder" })).toEqual({ name: "Bob", full: "Bob Builder (through an API key)" });
    expect(auditActor({ actor_kind: "service", actor_label: "bob@example.test", actor_name: null })).toEqual({ name: "An API key", full: "An API key" });
    // A machine actor in words: "Aurora", with the job named underneath; a slug never shows.
    expect(auditActor({ actor_kind: "service", actor_label: "scim:okta" })).toEqual({ name: "Directory sync", full: "Directory sync" });
    expect(auditActor({ actor_kind: "service", actor_label: "idp:corp" }).name).toBe("The sign-in provider");
    expect(auditActor({ actor_kind: "system", actor_label: "placement" })).toEqual({ name: "Aurora", full: "New-user placement" });
    expect(auditActor({ actor_kind: "system", actor_label: "connector:0194-abc" })).toEqual({ name: "Aurora", full: "A chat platform" });
    expect(auditActor({ actor_kind: "system", actor_label: "some-new-job" })).toEqual({ name: "Aurora", full: "Aurora" });
    expect(auditWords({ action: "grant.create", actor_kind: "system", actor_label: "placement", critical: true, metadata: {} }, "Grumpy").sentence).toBe(
      "Aurora gave Grumpy access to an account",
    );
    // An agent is never called an account; the retired word "eval" is in no sentence.
    const by = { actor_kind: "user", actor_label: "alice@example.test", actor_name: "Alice Admin", critical: false } as const;
    expect(auditWords({ ...by, action: "grant.delete", metadata: {} }, "Rex").sentence).toBe("Alice took away Rex's access to an account");
    // (batch 7 c) A person with no display name is stored by their address: the sentence never shows an e-mail.
    const added = { ...by, action: "workspace_access.set", metadata: { role: "approver", previous_role: null } };
    expect(auditWords(added, "dave@example.test").sentence).toBe("Alice added Dave as Approver");
    expect(auditWords({ ...added, metadata: { role: "approver", previous_role: null, email: "dave@example.test" } }, null).sentence).toBe("Alice added Dave as Approver");
    expect(auditWords(added, "Dave Smith").sentence).toBe("Alice added Dave Smith as Approver");
    for (const a of ["eval.question.create", "eval.run.start", "eval.schedule.update", "eval.settings.update"]) {
      expect(auditWords({ ...by, action: a, metadata: {} }, null).sentence, a).not.toMatch(/eval/i);
    }
    expect(auditWords({ ...by, action: "eval.question.create", metadata: {} }, null).sentence).toBe("Alice added a test question");
    // Adding a person (no earlier binding) is "added … as Member", never "changed Carol to Member".
    expect(auditWords({ ...by, action: "workspace_access.set", metadata: { role: "member", previous_role: null } }, "Carol").sentence).toBe("Alice added Carol as Member");
    expect(auditWords({ ...by, action: "workspace_access.set", metadata: { role: "owner", previous_role: "member" } }, "Carol").sentence).toBe("Alice changed Carol to Owner");
  });

  it("says which skill was switched off or back on for an agent, by name and never by id", () => {
    // The row carries the skill's name, its scope and the agent's id: no agent name.
    const row = { actor_kind: "user", actor_label: "alice@example.test", actor_name: "Alice Admin", metadata: { name: "triage", scope: "workspace", agent_id: "0194a7c2-0000-7000-8000-000000000001" } };
    expect(auditWords({ ...row, action: "skill.agent_off" }, null).sentence).toBe("Alice turned off the skill triage for an agent");
    expect(auditWords({ ...row, action: "skill.agent_on" }, null).sentence).toBe("Alice turned the skill triage back on for an agent");
    expect(auditActionLabel("skill.agent_off")).toBe("Turned off a skill for an agent");
    expect(auditActionLabel("skill.agent_on")).toBe("Turned a skill back on for an agent");
  });

  it("says a link or task across organizations from the reading organization's side, naming the other as the row does", () => {
    const say = (action: string, metadata: Record<string, unknown>, who: { actor_kind: string; actor_label: string }) =>
      auditWords({ action, metadata, ...who }, null).sentence;
    const job = { actor_kind: "system", actor_label: "cross-org-links" };
    const sender = { agent: "Rex (@rex)", other_agent: "Dani (@dani)", other_organization: "Globex", side: "sender" };
    const receiver = { agent: "Dani (@dani)", other_agent: "Rex (@rex)", other_organization: "Acme", side: "receiver" };
    const rex = { actor_kind: "agent", actor_label: "Rex (@rex)" };
    expect(auditActor(job)).toEqual({ name: "Aurora", full: "Links between organizations" });
    expect(say("agent_link.pause", sender, job)).toBe("Aurora paused the link between Rex (@rex) and Dani (@dani) of Globex");
    expect(say("agent_link.resume", receiver, job)).toBe("Aurora resumed the link between Dani (@dani) and Rex (@rex) of Acme");
    expect(say("peer_task.cross_org.open", sender, rex)).toBe("Rex (@rex) sent a task to Dani (@dani) of Globex");
    expect(say("peer_task.cross_org.open", receiver, rex)).toBe("Rex (@rex) of Acme sent a task to Dani (@dani)");
    expect(say("peer_task.cross_org.report", sender, rex)).toBe("The task Rex (@rex) sent to Dani (@dani) of Globex was completed");
    for (const [outcome, end] of [["cancelled", "was cancelled"], ["expired", "ran out of time"], ["budget", "was closed after using up its messages"]]) {
      expect(say("peer_task.cross_org.close", { ...receiver, outcome }, rex), outcome).toBe(`The task Rex (@rex) of Acme sent to Dani (@dani) ${end}`);
    }
  });

  it("offers one 'All actions' filter in words, never a dotted key", () => {
    for (const level of ["workspace", "organization", "instance"] as const) {
      const groups = auditFilterGroups(level);
      expect(groups.length).toBeGreaterThan(2);
      for (const g of groups) {
        expect(g.group).not.toMatch(/[._]/);
        for (const o of g.options) {
          expect(o.label, o.value).not.toMatch(/[a-z]\.[a-z]|_/);
          expect(o.label).toBe(auditActionLabel(o.value));
        }
      }
    }
    // Two different actions never read the same in the list.
    for (const level of ["workspace", "instance"] as const) {
      const labels = auditFilterGroups(level).flatMap((g) => g.options.map((o) => o.label));
      expect(labels.filter((l, i) => labels.indexOf(l) !== i), `${level}: labels that repeat`).toEqual([]);
    }
    // The workspace's list leaves out what only an instance administrator does.
    const workspace = auditFilterGroups("workspace").flatMap((g) => g.options.map((o) => o.value));
    expect(workspace).toContain("api_key.revoke");
    expect(workspace).not.toContain("instance_settings.update");
    expect(auditFilterGroups("instance").flatMap((g) => g.options.map((o) => o.value))).toContain("instance_settings.update");
    expect(auditActionLabel("api_key.revoke")).toBe("Revoked an API key");
    expect(auditActionLabel("memory.save")).toBe("Saved a memory");
  });
});
