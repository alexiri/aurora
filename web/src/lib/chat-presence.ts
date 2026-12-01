/**
 * (FIX-314, D-537, `14 §Where an agent is in chat`) The words for one chat an agent is in, written once: the header, the
 * agent cards, Automations and the organization's Chat platforms page read them from here.
 */
import type { StatusTone } from "@/components/ui/status-line";
import type { components } from "@/lib/api/schema";

type S = components["schemas"];
type Mode = S["PresenceMode"];

/** `@handle`, whether or not the platform's value already has the `@`; `null` while there is none. */
export function atHandle(handle: string | null | undefined): string | null {
  return handle ? `@${handle.replace(/^@/, "")}` : null;
}

/**
 * (C-1233, D-542) "Own bot @x · existing bot" or "Own account @x · service account" for an account whose token somebody
 * pasted; "Own bot @x" for one Aurora created, and for a presence that doesn't say.
 */
export function ownAccountText(p: {
  handle?: string | null;
  origin?: S["PresenceOrigin"] | null;
  account_kind?: S["PresenceAccountKind"] | null;
}): string {
  if (p.origin !== "pasted") return botText("dedicated", p.handle);
  const at = atHandle(p.handle);
  const [kind, note] = p.account_kind === "service_account" ? ["Own account", "service account"] : ["Own bot", "existing bot"];
  return `${at ? `${kind} ${at}` : kind} · ${note}`;
}

/** "Shared bot @aurora", "Own bot @ops-helper"; on an issue tracker the agent's own is an account. */
export function botText(mode: Mode, handle: string | null | undefined, tracker = false): string {
  const kind = mode === "shared" ? "Shared bot" : tracker ? "Own account" : "Own bot";
  const at = atHandle(handle);
  return at ? `${kind} ${at}` : kind;
}

/** "in 3 channels". Only the shared bot is bound to channels: `null` for an agent's own bot or account. */
export function channelsText(mode: Mode, count: number): string | null {
  if (mode !== "shared") return null;
  if (count === 0) return "in no channels";
  return `in ${count} ${count === 1 ? "channel" : "channels"}`;
}

/** What a person who may not read the channels' names is told. */
export function answersInText(count: number): string {
  if (count === 0) return "Answers in no channels yet.";
  return `Answers in ${count} ${count === 1 ? "channel" : "channels"}. Workspace owners can see which.`;
}

/** Whether it answers, in a word. Not served (the organization doesn't use the platform) wins over the stored status. */
export function chatState(p: { status: S["PresenceStatus"]; served: boolean }): { label: string; tone: StatusTone } {
  if (!p.served) return { label: "Paused", tone: "idle" };
  switch (p.status) {
    case "active":
      return { label: "On", tone: "ok" };
    case "needs_attention":
      return { label: "Needs attention", tone: "attention" };
    case "pending_setup":
      return { label: "Setting up", tone: "idle" };
    default:
      return { label: "Off", tone: "idle" };
  }
}
