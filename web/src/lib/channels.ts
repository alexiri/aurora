/**
 * The words and rules of an agent's own accounts on issue trackers (`14 §14`, P6-PING-4), written once: the screens of
 * the server stepper, the connect dialog, the account's row and the attention feed read them from here.
 */
import { ApiError } from "@/lib/api/client";
import type { components } from "@/lib/api/schema";

type S = components["schemas"];
/** What a connector reported about an account's token (C-1187, C-1190). */
export type TokenState = S["ConnectionToken"];
export type BackedPresence = S["BackedPresence"];
/** The webhook of a server, shown once (C-1190): without a `secret` the address itself carries it. */
export type Doorbell = S["Doorbell"];

/** An issue tracker: a platform whose spaces anyone can write in, where the agent has its own account (`13 §5.13`). */
export const isTrackerConnector = (c: { capabilities: unknown } | undefined): boolean =>
  (c?.capabilities as Record<string, unknown> | null | undefined)?.open_spaces === true;

/** Whether the platform's server setup has the optional webhook (its secret is a generated setup field, `26`, `27`). */
export const hasDoorbell = (c: { integration_setup: unknown }): boolean =>
  ((c.integration_setup as { fields?: { name: string; type: string }[] } | null)?.fields ?? []).some(
    (f) => f.type === "generated_secret" && f.name === "doorbell_secret",
  );

/** An agent's presence on a platform whose account is an app connection: an issue tracker. */
export const isTrackerPresence = (p: Pick<S["Presence"], "connection">): boolean => !!p.connection;

/** A token that a person has to paste anew within 14 days (or at once, when a new one could not be saved). */
export const TOKEN_WARNING_DAYS = 14;
export function expiringSoon(token: TokenState | null | undefined, now: number = Date.now()): boolean {
  if (!token) return false;
  if (token.renewal_reason === "unsaved_rotation") return true;
  if (token.renewal === "automatic" || !token.expires_at) return false;
  return Date.parse(token.expires_at) - now <= TOKEN_WARNING_DAYS * 86_400_000;
}

export const tagLine = (handle: string, host: string, agent: string): string => `Tag ${handle} on ${host} to talk to ${agent}.`;

export const removeBlockedText = (agent: string, host: string): string => `Disconnect ${agent} from ${host} first.`;

/** The same sentence from a 409 `connection_in_use` of a page that did not know yet; `null` for any other failure. */
export function connectionInUseText(error: unknown): string | null {
  if (!(error instanceof ApiError) || error.code !== "connection_in_use") return null;
  const d = error.details as { agent?: { name?: string }; integration_label?: string } | null;
  return d?.agent?.name && d.integration_label
    ? removeBlockedText(d.agent.name, d.integration_label)
    : "An agent uses this account to answer tags. Disconnect it first.";
}

/** The state of a tracker row, in words. */
export function trackerStateText(p: Pick<S["Presence"], "status" | "status_reason" | "poll">): string {
  if (p.status_reason === "credential_dead") return "The token no longer works";
  if (p.status_reason === "connection_unavailable") return "The account is turned off";
  if (p.status_reason === "account_too_powerful") return "The token can act as other users (sudo scope). Replace it with one without it.";
  if (p.poll === "slowed" || p.status_reason === "poll_slowed") return "Checking more slowly (too many requests)";
  switch (p.status) {
    case "active":
      return "Listening";
    case "pending_setup":
      return "Setting up";
    case "disabled":
      return "Turned off";
    default:
      return "Needs attention";
  }
}

export const ownerOnlyText = (workspace: string, agent: string, platform: string): string =>
  `Only owners of ${workspace} can give ${agent} its own ${platform} account, because everyone there could then give it work.`;

/** `https://<host><path>` of a server shown as "<host><path>", or null when it is not an address. */
function serverUrl(host: string): string | null {
  try {
    const u = new URL(`https://${host}`);
    return `https://${u.host}${u.pathname.replace(/\/+$/, "")}`;
  } catch {
    return null;
  }
}

/**
 * The only per-platform words (`26`, `27`): how to make the token and where. Keyed by the app that backs the account;
 * an app not listed gets the general sentence and no link.
 */
export function tokenHint(appId: string, host: string): { text: string; href: string | null } {
  const base = serverUrl(host);
  if (appId === "gitlab") {
    return {
      text: "Create a personal access token while signed in as the agent's account, with the api scope and an expiry date.",
      href: base ? `${base}/-/user_settings/personal_access_tokens` : null,
    };
  }
  if (appId === "jira-dc") {
    return {
      text: "Create a personal access token in the agent account's Jira profile.",
      href: base ? `${base}/secure/ViewProfile.jspa?selectedTab=com.atlassian.pats.pats-plugin:jira-user-personal-access-tokens` : null,
    };
  }
  return { text: "Create a personal access token while signed in as the agent's account.", href: null };
}

export type DedicatedWay = "create" | "paste";

/**
 * (C-1233) How an own bot can be had on an integration. A server that doesn't say: pasting where the platform takes
 * fields, else creating.
 */
export function dedicatedWays(o: { modes: string[]; dedicated_ways?: DedicatedWay[] }, takesFields: boolean): DedicatedWay[] {
  if (!o.modes.includes("dedicated")) return [];
  return o.dedicated_ways ?? [takesFields ? "paste" : "create"];
}

/** The Mattermost team of a connection, from its label "<team> on <host>". */
const teamOf = (tenantLabel: string): string => {
  const at = tenantLabel.lastIndexOf(" on ");
  return at > 0 ? tenantLabel.slice(0, at) : tenantLabel;
};

export const mattermostTokenHelp = (team: string): string =>
  `In Mattermost: Integrations › Bot Accounts › Add Bot Account (or an existing bot › Create New Token). Copy the access token, add the bot to ${team}, and paste it here. Aurora never shows it again. For a service account, create a personal access token while signed in as it.`;

/** (C-1233) The fields that paste an existing account's token; Mattermost's help names the team. */
export function pasteFields<F extends { name: string }>(fields: F[], connectorId: string, tenantLabel: string): F[] {
  if (connectorId !== "mattermost") return fields;
  return fields.map((f) => (f.name === "bot_token" ? { ...f, help: mattermostTokenHelp(teamOf(tenantLabel)) } : f));
}

export const MAX_PROJECTS = 50;

/** What the screens need to say why a probe or an attach was refused (C-1185). */
export interface AttachContext {
  agent: string;
  workspace: string;
  platform: string;
  host: string;
  /** The account Check read from the token, when it ran. */
  checked?: string | null;
  /** The account of the existing connection the person picked. */
  picked?: string | null;
}

const at = (h: string) => (h.startsWith("@") ? h : `@${h}`);

/** The sentence for a refusal, or `null` to let the general channel messages word it. */
export function attachErrorText(error: unknown, c: AttachContext): string | null {
  if (!(error instanceof ApiError)) return null;
  switch (error.code) {
    case "presence_account_mismatch":
      return c.checked && c.picked && at(c.checked) !== at(c.picked)
        ? `The token belongs to ${at(c.checked)}, but the account you picked is ${at(c.picked)}.`
        : "The token belongs to a different account than the one you picked.";
    case "presence_server_mismatch":
      return `This account is on another server. Use an account of ${c.host}.`;
    case "presence_connection_kind":
      return `Accounts signed in with ${c.platform} can't be used here; use a token.`;
    case "connection_not_givable":
      return `You can't give this account to ${c.agent}.`;
    case "presence_connection_read_only":
      return error.message || "Your organization limits this account to reading.";
    case "credentials_invalid":
      return `${c.platform} refused this token.${error.message ? ` ${error.message}` : ""}`;
    case "setup_invalid":
      return "Some of these settings aren't valid. Check them and try again.";
    // (C-1233, D-542) A pasted account's refusals. None of them says who uses an account.
    case "attestation_required":
      return "This isn't a bot account. If it is a service account, confirm that below and try again.";
    case "linked_person_account":
      return "This account is linked to a person in Aurora. Use a service account or a bot.";
    case "account_too_powerful":
      return "This account is a system administrator. Use an account without that role.";
    case "account_not_in_team":
      return error.message || `Add the account to your team on ${c.platform} first.`;
    case "bot_in_use":
      return "This account already answers for another agent.";
    case "provision_unavailable":
      return "This connection can't create bots; paste an existing bot's token instead.";
    case "different_bot":
      return "That token belongs to a different account. Paste a token of the account this agent already uses.";
    case "not_pasted":
      return "Aurora created this bot, so there is no token to replace.";
    case "conflict":
      return `${c.agent} is already connected to ${c.host}.`;
    case "presence_attach_owner_only":
    case "forbidden":
      return ownerOnlyText(c.workspace, c.agent, c.platform);
    default:
      return null;
  }
}

export const ssoHelpText = (platform: string): string => `Safe only when every account on ${platform} is created by single sign-on.`;
export const ssoWarningText = (server: string): string =>
  `Only turn this on if every account on ${server} comes from your sign-in service. Someone who creates a local account with a colleague's username could then give that colleague's agents work in their name.`;
export const ssoWithoutText = (tracker: boolean): string =>
  tracker
    ? "Without it, nobody's tags reach an agent until an admin links their account (Linked chat accounts)."
    : "Without it, people link their account the first time they write to an agent.";

/** How a chat account came to be linked, as the lists show it. */
export const linkMethodLabel = (method: string): string => (method === "sso_username" ? "Signed-in username" : method.replace(/_/g, " "));

/**
 * The address of an attention item's action. The two expiry items open the account's Replace dialog (`?reconnect=`,
 * C-842) rather than only the list they point at; every other item keeps the server's address.
 */
export function attentionActionHref(item: { kind: string; id: string }, action: { href: string }): string {
  if (item.kind !== "account_expiring" && item.kind !== "org_account_expiring") return action.href;
  const id = item.id.startsWith(`${item.kind}:`) ? item.id.slice(item.kind.length + 1) : "";
  if (!id) return action.href;
  const [path, hash] = action.href.split("#");
  const joined = `${path}${path!.includes("?") ? "&" : "?"}reconnect=${encodeURIComponent(id)}`;
  return hash ? `${joined}#${hash}` : joined;
}
