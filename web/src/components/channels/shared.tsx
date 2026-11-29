"use client";

import { ApiError } from "@/lib/api/client";
import { detailFields, errorMessage } from "@/lib/api/errors";
import { Badge } from "@/components/ui/badge";
import { ErrorNotice } from "@/components/ui/notice";
import type { FormField } from "@/lib/api/connectors";

/** Messages for the M6 error codes (API_CONTRACTS C-31..C-38). */
const CHANNEL_MESSAGES: Record<string, string> = {
  tenant_already_bound: "This workspace of the chat platform is already connected to another organization.",
  connector_unavailable: "The chat platform host did not answer in time. Try again in a moment.",
  connector_error: "The chat platform host reported an error.",
  no_shared_bot: "This chat platform has no shared bot. Use a dedicated identity instead.",
  mode_unsupported: "This chat platform does not support that mode.",
  link_expired: "This link has expired or was already used. Ask for a new one in the chat.",
  already_linked: "That chat account is already linked to another Aurora user.",
  link_reference_mismatch: "That is not the chat account this link was made for. Ask for a new link in the chat.",
  agent_not_reachable: "You cannot reach that agent from this chat platform.",
  stale_revision: "This request changed in the meantime. The latest version has been loaded.",
  stale_manifest: "The chat platform host announced a different manifest. The latest version has been loaded; review it again.",
  connector_in_use: "Chat platforms are still connected through this one. Remove them first.",
  link_required: "Link your chat account first, so Aurora knows which spaces you are in.",
  bot_not_in_space: "The bot is not in that channel yet. Invite it to the channel, then try again.",
  not_a_member: "You are not a member of that channel, so you cannot bind an agent to it.",
  space_not_bindable: "Direct conversations cannot be bound. Pick a channel.",
  no_shared_presence: "This agent has no shared bot on that chat platform. Attach it first.",
  already_bound: "This agent is already bound to that channel.",
  space_already_bound: "Another agent already listens in that channel.",
  conflict: "That conflicts with the current state. Reload and try again.",
  doorbell_unsupported: "This server has no webhook to make a secret for.",
  identity_provider_unknown: "Choose one of this Aurora's sign-in services.",
};

/**
 * (FIX-305) The server's own field and reason for a refused request: these dialogs mark no field themselves, and the
 * refused one may not be on the form. Undefined when the server named none.
 */
function refusedFields(err: unknown): string | undefined {
  const named = detailFields(err)
    .flatMap(({ path, message }) =>
      typeof path === "string" && typeof message === "string" && message
        ? [`${path.replace(/^\//, "")}: ${message.replace(/\.$/, "")}`]
        : [],
    )
    .slice(0, 3);
  return named.length ? `Some of the values are not valid: ${named.join("; ")}.` : undefined;
}

/** Plain-text message for a channel error; connector messages are shown as text only. */
export function channelError(err: unknown): string {
  if (err instanceof ApiError) {
    if (err.code === "invalid_request") {
      const fields = refusedFields(err);
      if (fields) return fields;
    }
    if (err.code === "credentials_invalid") {
      return `The platform rejected the credentials${err.message ? `: ${err.message}` : "."}`;
    }
    if (err.code === "connector_error" && err.message) return `${CHANNEL_MESSAGES.connector_error} ${err.message}`;
    // The API words the invite hint with the bot's own handle ("Invite @bot to the channel…").
    if (err.code === "bot_not_in_space" && err.message) return err.message;
    const m = CHANNEL_MESSAGES[err.code];
    if (m) return m;
  }
  return errorMessage(err);
}

export function MutationError({ error }: { error: unknown }) {
  return <ErrorNotice error={error} format={channelError} />;
}

const TONE: Record<string, "neutral" | "accent" | "danger"> = {
  active: "accent",
  approved: "accent",
  validating: "neutral",
  pending_setup: "neutral",
  pending: "neutral",
  pending_approval: "neutral",
  awaiting_registration: "neutral",
  needs_attention: "danger",
  blocked: "danger",
  disabled: "neutral",
};

export function StatusChip({ status }: { status: string }) {
  return (
    <Badge data-testid="status-chip" tone={TONE[status] ?? "neutral"}>
      {status.replace(/_/g, " ")}
    </Badge>
  );
}

/** Credentials-store fields are write-only secrets; everything else is plain config. */
export function splitByStore(fields: FormField[], values: Record<string, string>) {
  const config: Record<string, string> = {};
  const credentials: Record<string, string> = {};
  for (const f of fields) {
    const v = values[f.name];
    if (v === undefined || v === "") continue;
    (f.store === "credentials" ? credentials : config)[f.name] = v;
  }
  return { config, credentials };
}
