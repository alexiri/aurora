/**
 * The words of "Where agents answer" (`14 §16`, P6-CHL-3, D-534), written once: the member limit, the allow and deny
 * lists of the four levels, and why a channel is closed for an agent.
 */
import { channelError } from "@/components/channels/shared";
import type { Closed, RuleLevel } from "@/lib/api/channel-rules";
import { ApiError } from "@/lib/api/client";

export const CARD_TITLE = "Where agents answer";
export const LIMIT_LABEL = "Answer only in channels with at most … members";
export const DM_SENTENCE = "Direct messages are always answered.";
/** The instance's own default (`channels.max_members`). */
export const INSTANCE_HINT = `Default 100. Applies to every platform. ${DM_SENTENCE}`;
export const PRIVATE_CHANNEL = "A private channel";
/** The most entries one list holds (the server's limit). */
export const MAX_ENTRIES = 200;

/** A limit and the level that sets it. */
export interface Limit {
  value: number;
  level: RuleLevel;
}

/** The level's short name, as in "(the organization limit)". */
export const LEVEL_WORD: Record<RuleLevel, string> = { instance: "instance", org: "organization", workspace: "workspace", agent: "agent" };

const ALLOWS: Record<RuleLevel, string> = {
  instance: "The instance",
  org: "Your organization",
  workspace: "Your workspace",
  agent: "This agent",
};

/**
 * The limit field's hint below the instance. `ceiling` is the limit in force above this level: `null` while it is not
 * known to this viewer (only the instance's own value can be unknown, to an organization that set a lower one).
 */
export function limitHint(ceiling: Limit | null, unknownCeiling = ""): string {
  const first = ceiling ? `${ALLOWS[ceiling.level]} allows at most ${ceiling.value}.` : unknownCeiling;
  return first ? `${first} ${DM_SENTENCE}` : DM_SENTENCE;
}

/** The limit in force, for the effective rule: "At most 50 members (set by your workspace)." */
export function effectiveLimitText(limit: Limit, agent: string): string {
  const by: Record<RuleLevel, string> = { instance: "the instance", org: "your organization", workspace: "your workspace", agent: `${agent}'s own limit` };
  return `At most ${limit.value} members (set by ${by[limit.level]}). ${DM_SENTENCE}`;
}

/** Who made an entry of the effective rule. */
export function entryLevelText(level: string, agent: string): string {
  const by: Record<string, string> = { instance: "the instance", org: "your organization", workspace: "your workspace", agent };
  return `Set by ${by[level] ?? "another level"}`;
}

/** A channel as the lists name it: `~name` on a chat platform, the name as it is on an issue tracker. */
export function channelName(label: string | null | undefined, tracker = false): string {
  if (!label) return PRIVATE_CHANNEL;
  return tracker || label.startsWith("~") ? label : `~${label}`;
}

export const allowLine = (platform: string): string => `Agents here answer only in allowed channels on ${platform}.`;

export const memberCountText = (count: number | null | undefined): string | undefined =>
  count === null || count === undefined ? undefined : `${count} ${count === 1 ? "member" : "members"}`;

function ownerOf(level: RuleLevel, agent: string): string {
  const by: Record<RuleLevel, string> = { instance: "the instance's", org: "your organization's", workspace: "your workspace's", agent: `${agent}'s` };
  return by[level];
}

/** Why a channel is closed for an agent, in one sentence. */
export function closedText(closed: Closed, { space, agent }: { space?: string | null; agent: string }): string {
  const level = closed.level ?? null;
  switch (closed.reason) {
    case "denied": {
      const by: Record<RuleLevel, string> = { instance: "for the whole instance", org: "by your organization", workspace: "by your workspace", agent: `for ${agent}` };
      return level ? `Blocked ${by[level]}.` : "Blocked.";
    }
    case "not_allowed":
      return level ? `Not on ${ownerOf(level, agent)} allowed channels.` : "Not on the allowed channels.";
    case "too_many_members": {
      const who = space ? channelName(space) : "This channel";
      // A bound space that isn't a public channel comes without its count: the sentence then has no number at all.
      if (closed.member_count == null || closed.limit == null) return `${who} has more members than agents here answer.`;
      const at = level ? ` (${LEVEL_WORD[level]})` : "";
      return `${who} has ${closed.member_count} members; agents here answer in channels of at most ${closed.limit}${at}.`;
    }
    case "member_count_unknown":
      return "Member count couldn't be read.";
    default:
      return "Agents don't answer here.";
  }
}

/** The `Closed` in the details of a 422 `space_closed`, or `null` for any other failure. */
export function closedFromError(error: unknown): Closed | null {
  if (!(error instanceof ApiError) || error.code !== "space_closed") return null;
  const d = error.details as Partial<Closed> | null | undefined;
  return d && typeof d.reason === "string" ? (d as Closed) : null;
}

const detail = (error: ApiError, key: string): unknown =>
  typeof error.details === "object" && error.details !== null ? (error.details as Record<string, unknown>)[key] : undefined;

/** The field error of a limit the server refused. */
export function limitErrorText(error: unknown): string | undefined {
  if (!(error instanceof ApiError) || error.code !== "channel_limit_above_ceiling") return undefined;
  const ceiling = detail(error, "ceiling");
  const level = detail(error, "level");
  if (typeof ceiling !== "number") return error.message;
  const word = typeof level === "string" ? LEVEL_WORD[level as RuleLevel] : undefined;
  return word ? `Can't be more than ${ceiling} (the ${word} limit).` : `Can't be more than ${ceiling}.`;
}

/** A refused entry, in words; `name` is the channel as the dialog showed it. */
export function ruleErrorText(error: unknown, name: string): string {
  if (error instanceof ApiError) {
    if (error.code === "already_listed") return `${name} is already on this list.`;
    if (error.code === "too_many_entries") return `A list holds at most ${MAX_ENTRIES} channels.`;
    if (error.code === "space_not_listable") return "This channel can't be put on a list.";
  }
  return channelError(error);
}
