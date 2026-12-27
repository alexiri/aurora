"use client";

import { ROLE_LABEL, TRANSLATED_WORDS, type Role } from "@/lib/model-roles";

/** Why a granted key is not usable, in words, and the fix (`08 §Model readiness`). */
export const REASON_COPY: Record<string, { text: string; fix: string }> = {
  not_active: { text: "The key is not active (a pending proposal or a rejected one).", fix: "Accept it or replace the value." },
  endpoint_unknown: { text: "The key's endpoint is no longer configured.", fix: "Ask your operator, or add a key on a configured endpoint." },
  provider_disabled: { text: "The endpoint's provider is disabled on this instance.", fix: "Ask your operator to enable it." },
  scope_not_permitted: { text: "Your organization does not permit this key scope on the endpoint.", fix: "An organization admin can change this." },
  origin_unverified: { text: "The endpoint requires a verified account and this key is not verified.", fix: "Re-verify the key." },
  origin_not_compliant: { text: "The key is verified, but its account is not an allowed one.", fix: "Use a key from an allowed account." },
  no_shared_dialect: { text: "The endpoint serves no dialect this agent's harness speaks.", fix: "Ask your operator to add a dialect, or use another harness." },
};

/** (FIX-170, C-1026) Readiness warnings of the default selection, one line each. */
export const READINESS_WARNING_COPY: Record<string, string> = {
  default_model_not_served: "The endpoint's default model is not in your key's model list, so it is skipped.",
  override_not_served: "This agent's model is not in your key's model list. It is still used.",
  translated: `This model is ${TRANSLATED_WORDS}.`,
};

/** A key's reason as the end of a sentence: the readiness words above, or what a model listing said. */
function keyReasonWords(reason: string): string | null {
  if (reason === "llm_key_invalid") return "it was refused by its AI service";
  if (reason === "llm_endpoint_unreachable") return "its AI service couldn't be reached";
  const text = REASON_COPY[reason]?.text.replace(/\.$/, "");
  return text ? text.charAt(0).toLowerCase() + text.slice(1) : null;
}

/** (C-1207) Why a size's key was refused at save. */
export function unusableWords(reason: unknown): string {
  if (reason === "not_granted") return "it is not given to this agent";
  return (typeof reason === "string" ? keyReasonWords(reason) : null) ?? "it isn't usable";
}

/**
 * (D-385) The one line Instructions shows under a size the next turn leaves out. `keyName` is undefined when nothing
 * the page holds knows the key's name any more.
 */
export function sizeProblemText(role: Role, reason: string | undefined, what: { keyName?: string; model: string; program: string }): string {
  const key = what.keyName ? `its key ${what.keyName}` : "its key";
  const words = reason ? keyReasonWords(reason) : null;
  const why =
    reason === "not_granted"
      ? `${key} is no longer given to this agent`
      : reason === "dialect"
        ? `the AI service of ${key} no longer speaks the format ${what.program} uses`
        : reason === "not_allowed"
          ? `${what.model} is no longer allowed with ${key}`
          : `${key} isn't usable${words ? `, because ${words}` : ""}`;
  return `${ROLE_LABEL[role]} can't be used: ${why}. Pick another key or model.`;
}

/** (D-385) The line for a size whose key no longer lists the model it names. The size is still used. */
export function unlistedSizeText(role: Role, what: { keyName?: string; model: string }): string {
  return `${ROLE_LABEL[role]}: ${what.keyName ?? "its key"} doesn't list ${what.model} any more. Pick another model.`;
}

