/**
 * Model roles in words (P5-MODELS-3, D-302, D-303; C-875, C-876, C-878): the role vocabulary, the alias `claude-code`
 * maps each role to, the warnings readiness reports, and the client-side check of a model id. The server stays
 * authoritative for every one of them.
 */

export const ROLES = ["large", "medium", "small"] as const;
export type Role = (typeof ROLES)[number];

/** (P5-REFINE-12, D-426) What a person sees for a role everywhere, Administration included: no size words, no alias. */
export const ROLE_NAME: Record<Role, string> = { large: "Strongest model", medium: "Everyday model", small: "Fastest model" };

/** The same words (D-426: one vocabulary on the agent's pages, the endpoint pages and the readiness notes). */
export const ROLE_LABEL: Record<Role, string> = ROLE_NAME;

/** `MODEL_ID_PATTERN` (C-875): `^[A-Za-z0-9._:/@-]{1,200}$`. */
export const MODEL_ID_PATTERN = /^[A-Za-z0-9._:/@-]{1,200}$/;

export const isRole = (v: string): v is Role => (ROLES as readonly string[]).includes(v);

/** A role's readiness warning (`role_unset` | `role_not_allowed` | `role_not_served`) in words. */
export function roleWarning(role: Role, warning: string, model?: string | null): string {
  const name = ROLE_LABEL[role];
  if (warning === "role_not_served") {
    return `${name}${model ? ` (${model})` : ""} is not in your key's model list. It is still used.`;
  }
  if (warning === "role_not_allowed") {
    return `${name}${model ? ` (${model})` : ""} is not allowed for your organization, so it counts as not set.`;
  }
  return `${name} is not set. On this endpoint, subagents and background requests may ask for a model it does not serve.`;
}

/** `subagent_warning` in words. */
export function subagentWarning(subagent: string, warning: string): string {
  const name = isRole(subagent) ? ROLE_LABEL[subagent] : subagent;
  return warning === "subagent_role_unset"
    ? `Subagents use ${name}, which is not set, so they may ask for a model this endpoint does not serve.`
    : warning;
}

/** A role the agent set that is no longer usable and is left out of the next turn; `why` is the reason in words. */
export function droppedRoleWarning(role: string, why?: string): string {
  const name = isRole(role) ? ROLE_LABEL[role] : role;
  return `The ${name} set for this agent is no longer usable, so the next turn leaves it out${why ? `: ${why}` : ""}. Choose another.`;
}

/** (P6-MIX-3, C-1207) A size as the person picks it: a key and one of its models. */
export interface SizeChoice {
  secret_id: string;
  model: string;
}

/** The pair as one option value; neither part can hold U+0000. An unset size is `""`. */
export const encodeSize = (c: SizeChoice | null | undefined): string => (c ? `${c.secret_id}\u0000${c.model}` : "");

export function decodeSize(value: string): SizeChoice | null {
  const at = value.indexOf("\u0000");
  return at < 0 ? null : { secret_id: value.slice(0, at), model: value.slice(at + 1) };
}

/** (C-1214) A key's models reached through another API format: the note under the pickers and the words beside a line. */
export const TRANSLATED_NOTICE =
  "This key's models are reached through a different API format. Some features, such as prompt caching, are lost, so long conversations can cost more.";
export const TRANSLATED_WORDS = "reached through a different API format";

/** (C-1207) A refused size, in words about sizes, keys and models; `null` for a code these sentences do not cover. */
export function sizeRefusalText(code: string, what: { role: Role; keyName: string; program: string; why: string }): string | null {
  const name = ROLE_NAME[what.role];
  if (code === "model_level_key_unusable") return `${name}'s key (${what.keyName}) can't be used now: ${what.why}.`;
  if (code === "model_level_dialect_mismatch") {
    return `${name} needs a key whose AI service speaks the format ${what.program} uses. ${what.keyName} doesn't.`;
  }
  if (code === "model_level_id_collision") {
    return `${what.keyName}'s name clashes with a model of the default key. Rename the key to use it here.`;
  }
  return null;
}

export const SIZES_INVALID_TEXT = "These sizes couldn't be saved. Reload the page and choose again.";

/** The field a 422 `model_id_invalid` / `llm_model_not_allowed` names (`details.field`): a role, `subagent_model` or the model. */
export function errorTarget(field: unknown): { role?: Role; subagent?: true; model?: true } {
  const f = typeof field === "string" ? field : "";
  const role = ROLES.find((r) => f === r || f.endsWith(`.${r}`) || f.endsWith(`/${r}`));
  if (role) return { role };
  if (f.includes("subagent")) return { subagent: true };
  return { model: true };
}

/** Where a resolved role comes from (`RoleView.source`). */
export const ROLE_SOURCE_COPY: Record<string, string> = {
  agent: "set on this agent",
  endpoint: "from the endpoint",
  none: "not set",
};
