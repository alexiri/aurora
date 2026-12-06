import type { Account } from "@/lib/api/accounts";
import { healthClause, needsAttention } from "@/lib/account-health";
import { isNarrowestRole, roleName, rolesOf } from "@/lib/accounts";

import { askSentence, reachSentence, type InternetAccess } from "./internet";

/**
 * (P5-UX-7, C-986, D-350) What one agent can do, in a few sentences computed from its accounts and the workspace's
 * Internet access: exactly the table of `14 §8`, in its order, with no wording of its own. Pure; the unit tests walk
 * the table. Every sentence must be true under `07 §Evaluation`:
 *
 * - An account an agent can use is *given* to it (a list read with `agent_id`: `given !== false`) and *working* (an
 *   account that needs attention is said in its own sentence and in no other: the agent cannot use it right now).
 * - `read`, `ask` and `act` all allow reads, as does `use` (an app with no choice is read only, a website is reached
 *   with its token); so those accounts are "can read". `custom` is any choice that is not a level: it may not allow
 *   reads, so it is said as "custom access" and never as "can read".
 * - `ask` asks before every change except the ones saved as always allowed; `act` makes changes without asking.
 * - An AI key is not an app: it is not listed and counts for nothing here.
 * - The website sentences are the workspace's (a request without an account); the reach sentence is always said and
 *   the ask sentence only when a rule asks (`internet.ts`). When the viewer cannot read them (`internet: null`) the
 *   summary says nothing about websites rather than guess.
 */

export interface AgentSummaryInput {
  /**
   * (P6-GL2-4C) For a role that changes without asking: the names of the write tools of the role that still ask, by the
   * account's `ref.id` ("except Merge"). Optional: an account with no entry says nothing of exceptions.
   */
  asking?: Map<string, string[]>;
  /** The agent's name. */
  agent: string;
  /** The agent's id: the entry of each account's `agents` that is this agent's. */
  agentId: string;
  /** The accounts list read for the agent (`GET …/accounts?agent_id=`), or any list that carries the agent's entries. */
  accounts: Account[];
  /** The workspace's Internet access; `null` when the viewer cannot read it. */
  internet: InternetAccess | null;
  /**
   * (firstday-5) Welcome's variant of the reach clause: "It can reach any website." reads as a warning with no way out, so
   * Welcome says "It can reach websites; you can limit that." (owners; `LIMIT_THAT` is the link) or "It can reach websites."
   * (members). Every other sentence, and every other page, is exactly the table of `14 §8`.
   */
  welcome?: { canLimit: boolean };
}

/** The words that link to Internet access in Welcome's reach sentence. */
export const LIMIT_THAT = "you can limit that";

/** "GitHub", "GitHub and Linear", "GitHub, Linear and Notion", "GitHub, Linear and 3 more". */
export function nameList(names: string[]): string {
  if (names.length <= 1) return names.join("");
  if (names.length <= 3) return `${names.slice(0, -1).join(", ")} and ${names[names.length - 1]}`;
  return `${names.slice(0, 2).join(", ")} and ${names.length - 2} more`;
}

/**
 * What a row is called in a sentence: the account when a person named it ("Team calendar" for the Calendar link app),
 * else the app ("GitHub" for "GitHub account"; a website is its account). Same names are told apart by the account.
 */
function labels(accounts: Account[]): Map<Account, string> {
  const base = (a: Account) => a.app?.name ?? a.name;
  const count = new Map<string, number>();
  for (const a of accounts) count.set(base(a), (count.get(base(a)) ?? 0) + 1);
  const label = (a: Account) => {
    // A send-only app's accounts are destinations: the name alone says where it sends ("Ops alerts 2"), never "Outgoing webhook (Ops alerts 2)".
    if (a.app?.send_only === true && a.name) return a.name;
    if ((count.get(base(a)) ?? 0) > 1 && a.name !== base(a)) return `${base(a)} (${a.name})`;
    // A name that does not carry the app's own ("Team calendar", not "GitHub account") is what people know it by.
    return a.app && a.name && !a.name.toLowerCase().includes(a.app.name.toLowerCase()) ? a.name : base(a);
  };
  return new Map(accounts.map((a) => [a, label(a)]));
}

const unique = (xs: string[]) => [...new Set(xs)];

/** "creating issues" / "creating issues and closing issues" / "3 kinds of change you always allow". */
function exceptions(names: string[]): string {
  if (names.length <= 2) return names.length === 2 ? `${names[0]} and ${names[1]}` : (names[0] ?? "");
  return `${names.length} kinds of change you always allow`;
}

export function agentSummary({ agent, agentId, accounts, internet, welcome, asking: askingTools }: AgentSummaryInput): string[] {
  const given = accounts.filter((a) => a.given !== false && a.kind !== "ai_key" && a.health.state !== "disabled");
  const name = labels(given);
  const entry = (a: Account) => a.agents.find((e) => e.agent.id === agentId);
  const broken = given.filter(needsAttention);
  const usable = given.filter((a) => !needsAttention(a));

  // (P6-GL2-4B, C-1260) A role entry reads as the level it behaves as: the narrowest role reads, a wider one asks or acts.
  const roleOf = (a: Account) => {
    const e = entry(a);
    return e?.level === "role" && e.role_id ? e : undefined;
  };
  const level = (a: Account) => {
    const r = roleOf(a);
    if (!r) return entry(a)?.level ?? "use";
    return isNarrowestRole(a, r.role_id) ? "read" : r.ask_changes === false ? "act" : "ask";
  };
  const asRole = (a: Account) => {
    const r = roleOf(a);
    if (!r || isNarrowestRole(a, r.role_id)) return "";
    if (!rolesOf(a).some((x) => x.id === r.role_id)) return "";
    const n = roleName(a, r.role_id);
    return `, as ${/^[aeiou]/i.test(n) ? "an" : "a"} ${n}`;
  };
  // (access summary) A send-only app (the Outgoing webhook) has nothing to read: it is "can send to …", never "can read".
  const isSend = (a: Account) => a.app?.send_only === true && (level(a) === "ask" || level(a) === "act");
  const sending = usable.filter(isSend);
  const rest = usable.filter((a) => !isSend(a));
  const reads = rest.filter((a) => level(a) !== "custom");
  const asking = rest.filter((a) => level(a) === "ask" && !roleOf(a));
  const acting = rest.filter((a) => level(a) === "act" && !roleOf(a));
  const roleAsking = rest.filter((a) => level(a) === "ask" && roleOf(a));
  const roleActing = rest.filter((a) => level(a) === "act" && roleOf(a));
  const custom = rest.filter((a) => level(a) === "custom");

  const out: string[] = [];
  // The first sentence names the agent; the rest say "It".
  const subject = () => (out.length === 0 ? agent : "It");

  if (reads.length > 0) out.push(`${agent} can read ${nameList(unique(reads.map((a) => name.get(a)!)))}.`);

  const sendAsk = sending.filter((a) => level(a) === "ask");
  if (sendAsk.length > 0) out.push(`${subject()} can send to ${nameList(unique(sendAsk.map((a) => name.get(a)!)))}, and asks you first.`);
  const sendAct = sending.filter((a) => level(a) === "act");
  if (sendAct.length > 0) out.push(`${subject()} can send to ${nameList(unique(sendAct.map((a) => name.get(a)!)))} without asking.`);

  // Ask before changes: one sentence for the accounts with nothing always allowed, one for each with exceptions.
  const plainAsk = asking.filter((a) => (entry(a)?.always_allowed ?? []).length === 0);
  if (plainAsk.length > 0) out.push(`${subject()} asks you before changing anything in ${nameList(unique(plainAsk.map((a) => name.get(a)!)))}.`);
  for (const a of asking) {
    const always = unique((entry(a)?.always_allowed ?? []).map((x) => x.name));
    if (always.length > 0) out.push(`${subject()} asks you before changing anything in ${name.get(a)!}, except ${exceptions(always)}.`);
  }

  if (acting.length > 0) out.push(`${subject()} can change ${nameList(unique(acting.map((a) => name.get(a)!)))} without asking.`);

  // A role names itself: "It asks you before changing anything in GitLab, as a Contributor."
  for (const a of roleAsking) {
    const always = unique((entry(a)?.always_allowed ?? []).map((x) => x.name));
    out.push(`${subject()} asks you before changing anything in ${name.get(a)!}${asRole(a)}${always.length > 0 ? `, except ${exceptions(always)}` : ""}.`);
  }
  for (const a of roleActing) {
    // (P6-GL2-4C) "…without asking, as a Maintainer, except Merge." the role's write tools that still ask, by name (absent = not said).
    const still = unique(askingTools?.get(a.ref.id) ?? []);
    out.push(`${subject()} can change ${name.get(a)!} without asking${asRole(a)}${still.length > 0 ? `, except ${still.length <= 2 ? still.join(" and ") : `${still.length} kinds of change that still ask`}` : ""}.`);
  }

  for (const a of custom) out.push(`In ${name.get(a)!} ${out.length === 0 ? agent : "it"} has custom access.`);

  for (const a of broken) out.push(`${subject()} can't use ${name.get(a)!} right now: ${healthClause(a)}.`);

  if (internet) {
    const plain = reachSentence(internet, "It");
    // Welcome only, and only where the plain sentence says "any website" with no exception.
    const sentence = welcome && plain === "It can reach any website." ? (welcome.canLimit ? `It can reach websites; ${LIMIT_THAT}.` : "It can reach websites.") : plain;
    const lead = given.length === 0 ? `${agent} can't use any app yet. ` : "";
    out.push(`${lead}${sentence}`);
    const ask = askSentence(internet);
    // The ask sentence is said only when a rule asks.
    if (ask !== "Nothing asks you first.") out.push(ask);
  } else if (given.length === 0) {
    out.push(`${agent} can't use any app yet.`);
  }
  return out;
}
