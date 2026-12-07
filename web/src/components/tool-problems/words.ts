// The sentences of the Tool problems pages (`14 §Tool problems`) and the small rules behind them. Everything built here
// from API data is shown as plain text (SEC-181).
import type { ActionResult, HistoryEntry, ProblemScope } from "@/lib/api/tool-problems";
import { adminRoutes, orgRoutes } from "@/lib/routes";
import { HARNESS, label, TOOL_PROBLEM_STATUS } from "@/lib/labels";

/** The most issues one action takes (C-1200). */
export const BULK_MAX = 100;
export const NOTE_MAX = 300;
export const TITLE_MAX = 200;
export const DESCRIPTION_MAX = 2000;
export const IGNORE_AGENTS_DEFAULT = 10;
export const IGNORE_AGENTS_MAX = 1000;
export const SPLIT_MAX = 100;
export const SHARE_NOTICE = "It holds reports written by agents: check it before posting it anywhere public.";
export const NO_UNDO = "This can't be undone.";
export const WHO_DECIDES =
  "This Aurora's administrators decide the status of a problem: when they resolve or ignore it, it is resolved or ignored here too.";

export const plural = (n: number, one: string, many = `${one}s`) => `${n.toLocaleString("en-US")} ${n === 1 ? one : many}`;
export const problems = (n: number) => plural(n, "problem");

export const listHref = (s: ProblemScope) => (s.kind === "instance" ? adminRoutes.toolProblems() : orgRoutes(s.slug).toolProblems());
export const issueHref = (s: ProblemScope, id: string) =>
  s.kind === "instance" ? adminRoutes.toolProblem(id) : orgRoutes(s.slug).toolProblem(id);

/** A library's version is a commit: its first 12 characters are enough to tell them apart (the full one is the title). */
export const shortVersion = (v: string) => (/^[0-9a-f]{40}$/i.test(v) ? v.slice(0, 12) : v);

/** A harness in words; one this build has no word for is shown as the server sent it. */
export const harnessWords = (h: string | null | undefined) =>
  !h ? "" : h in HARNESS ? label(HARNESS, h) : h;

/** A signal is an error code: `http_400` reads "HTTP 400", any other code is shown as it is, as code. */
export const signalWords = (s: string) => {
  const m = /^http_(\d{3})$/.exec(s);
  return m ? `HTTP ${m[1]}` : s;
};

const SEMVER = /^(0|[1-9]\d*)\.(0|[1-9]\d*)\.(0|[1-9]\d*)(-[0-9A-Za-z.-]+)?(\+[0-9A-Za-z.-]+)?$/;
const COMMIT = /^[0-9a-f]{40}$/i;

/** The problem with a "resolved in version" field, or null. The server still decides (C-1200). */
export function versionProblem(version: string, targetKind: string): string | null {
  const v = version.trim();
  if (targetKind === "library_skill") return COMMIT.test(v) ? null : "Write the full 40-character commit.";
  return SEMVER.test(v) && v.length <= 100 ? null : "Write a version like 1.7.0.";
}

const FAILURE: Record<string, string> = {
  not_found: "no longer there",
  no_change: "was already like that",
  version_invalid: "that version isn't valid for it",
  changed: "changed since, so it was left as it is",
};

/** "TP-2: was already like that." for each issue an action or an Undo left alone. */
export function failureLines(results: readonly ActionResult[], names: ReadonlyMap<string, string>): string[] {
  return results
    .filter((r) => !r.ok)
    .map((r) => `${names.get(r.id) ?? "One problem"}: ${FAILURE[r.code ?? ""] ?? "could not be changed"}.`);
}

export const resolveWords = (r: { how: string; version?: string | null } | null | undefined): string => {
  if (!r) return "Resolved";
  if (r.how === "next_version") return "Resolved in the next version";
  if (r.how === "version" && r.version) return `Resolved in version ${shortVersion(r.version)}`;
  return "Resolved";
};

export function ignoreWords(i: { until: string; ends_at?: string | null; agents?: number | null } | null | undefined, when: (iso: string) => string): string {
  if (!i) return "Ignored";
  if (i.until === "date") return i.ends_at ? `Ignored until ${when(i.ends_at)}` : "Ignored for a while";
  if (i.until === "agents") return `Ignored until ${plural(i.agents ?? 0, "more agent reports it", "more agents report it")}`;
  return "Ignored forever";
}

/** One history entry as a sentence (C-1202). */
export function historyWords(e: HistoryEntry, when: (iso: string) => string): string {
  switch (e.kind) {
    case "first_seen":
      return "First seen";
    case "resolved":
      return resolveWords(e.resolve);
    case "ignored":
      return ignoreWords(e.ignore, when);
    case "unresolved":
      return "Reopened";
    case "reviewed":
      return "Marked reviewed";
    case "regressed":
      return "Came back: reported again after it was resolved";
    case "back_from_ignore":
      return "Back from ignore";
    case "undone":
      return "Undid the last change";
    case "merged_from":
      return e.other_issue ? `Merged ${e.other_issue} into this problem` : "Merged another problem into this one";
    case "merged_into":
      return e.other_issue ? `Merged into ${e.other_issue}` : "Merged into another problem";
    case "split":
      return e.other_issue ? `Split with ${e.other_issue}` : "Split";
    case "known_issue_published":
      return "Published a known issue";
    case "known_issue_removed":
      return "Removed the known issue";
    default:
      return "Changed";
  }
}

export const statusWords = (status: string) => label(TOOL_PROBLEM_STATUS, status);
