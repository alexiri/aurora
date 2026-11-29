"use client";

import { Field, inputClass } from "@/components/ui/field";
import { Notice } from "@/components/ui/notice";
import type { components } from "@/lib/api/schema";
import { decodeSize, encodeSize, ROLES, ROLE_NAME, TRANSLATED_NOTICE, type Role } from "@/lib/model-roles";

type KeyGroup = components["schemas"]["ModelKeyGroup"];

/** Per size, the chosen key and model as one value (`encodeSize`); `""` is "Same as the default". */
export type RoleDraft = Record<Role, string>;

export interface RoleFieldErrors {
  /** Whole-group errors (a field the server did not name). */
  group?: string;
  roles: Partial<Record<Role, string>>;
  subagent?: string;
}

/** One option's words: the model, with the key's name when it is not the default model's key. Never a harness id. */
function optionLabel(g: KeyGroup, item: KeyGroup["items"][number]): string {
  const model = item.display_name ?? item.model_id;
  const named = g.default_key ? model : `${g.key_name} · ${model}`;
  return g.translated ? `${named} (other format)` : named;
}

/**
 * The **Model roles** group and **Subagents use** of the Instructions tab (D-302, D-303, C-876; P6-MIX-3, C-1210).
 * Each size lists the models of every key the agent can use, grouped by key. (P5-REFINE-12) Roles are named for what
 * they do, an unset role reads "Same as the default", and no endpoint detail shows here.
 */
export function ModelRolesFields({
  harnessName,
  roleless,
  mapped = null,
  groups,
  listing,
  stored,
  roles,
  onRoles,
  subagent,
  onSubagent,
  errors,
  problems,
  disabled,
}: {
  harnessName: string;
  /** The harness maps no roles (`GET /v1/harnesses` `model_roles = []`). */
  roleless: boolean;
  /** The roles the harness maps (`model_roles`); `null` while unknown. A role it does not map says so (C-1016). */
  mapped?: readonly string[] | null;
  /** The agent's keys with their models (`GET …/models/by-key`), the default model's key first. */
  groups: KeyGroup[];
  listing: "pending" | "failed" | "ready";
  /** What the agent holds: it stays offered, so going back to it never needs the listing. */
  stored: RoleDraft;
  roles: RoleDraft;
  onRoles: (r: RoleDraft) => void;
  subagent: string;
  onSubagent: (s: string) => void;
  errors: RoleFieldErrors;
  /** (D-385) Per size, what is wrong with the chosen model now; nothing for a size that is fine. */
  problems: Partial<Record<Role, string>>;
  disabled: boolean;
}) {
  if (roleless) {
    return (
      <Notice role="status" data-testid="roles-not-used">
        Not used by {harnessName}.
      </Notice>
    );
  }
  // (C-1214) Keys reached through another format come after the others (`sort` is stable).
  const ordered = [...groups].sort((a, b) => Number(a.translated) - Number(b.translated));
  const labels = new Map(
    ordered.flatMap((g) => (g.error ? [] : g.items.map((m) => [encodeSize({ secret_id: g.secret_id, model: m.model_id }), optionLabel(g, m)] as const))),
  );
  /** A size's value that no listed key offers: its key is gone, or its models could not be listed. */
  const unlistedLabel = (value: string) => `${decodeSize(value)?.model ?? ""}${listing === "pending" ? "" : " (not available now)"}`;
  // (P5-POLISH-6, D-385) The role warnings are not on this page; the endpoint shows them (P5-POLISH-10, C-1034).
  return (
    <div className="space-y-4" role="group" aria-labelledby="a-roles-title">
      <div className="space-y-1">
        <h3 id="a-roles-title" className="text-sm font-semibold text-ink">
          Models for different jobs
        </h3>
        <p className="text-xs text-muted">
          The agent picks a model for subagents and background work. Anything left on “Same as the default” uses the
          default model.
        </p>
      </div>
      {listing === "failed" ? (
        <Notice tone="pending" role="status">
          Couldn&apos;t list your keys&apos; models.
        </Notice>
      ) : null}
      {ROLES.map((role) => {
        const id = `a-role-${role}`;
        // (P5-REFINE-12, behaviour-5) Never "Use the endpoint's setting (none)": an unset role follows the default.
        const empty = "Same as the default";
        // (C-1016) "Not used by <display name>" for whichever role the harness does not map.
        const unused = mapped !== null && !mapped.includes(role);
        const unlisted = [...new Set([stored[role], roles[role]])].filter((v) => v !== "" && !labels.has(v));
        const problem = problems[role];
        return (
          <div key={role} className="space-y-1.5">
            <Field id={id} label={ROLE_NAME[role]} error={errors.roles[role]} hint={unused ? `Not used by ${harnessName}.` : undefined}>
              <select
                id={id}
                aria-describedby={problem ? `${id}-problem` : undefined}
                className={`${inputClass} truncate`}
                title={roles[role] ? (labels.get(roles[role]) ?? unlistedLabel(roles[role])) : empty}
                value={roles[role]}
                disabled={disabled || unused}
                onChange={(e) => onRoles({ ...roles, [role]: e.target.value })}>
                <option value="">{empty}</option>
                {unlisted.map((v) => (
                  <option key={v} value={v}>
                    {unlistedLabel(v)}
                  </option>
                ))}
                {ordered.map((g) => (
                  <optgroup key={g.secret_id} label={g.default_key ? `${g.key_name} (default key)` : g.key_name}>
                    {g.error ? (
                      <option value={`error\u0000${g.secret_id}`} disabled>
                        Couldn&apos;t list this key&apos;s models
                      </option>
                    ) : (
                      g.items.map((m) => {
                        const value = encodeSize({ secret_id: g.secret_id, model: m.model_id });
                        return (
                          <option key={value} value={value}>
                            {labels.get(value)}
                          </option>
                        );
                      })
                    )}
                  </optgroup>
                ))}
              </select>
            </Field>
            {problem ? (
              <Notice id={`${id}-problem`} tone="pending" role="status" className="break-words" data-testid="size-problem">
                {problem}
              </Notice>
            ) : null}
          </div>
        );
      })}
      {ordered.some((g) => g.translated) ? <Notice role="status">{TRANSLATED_NOTICE}</Notice> : null}
      {errors.group ? (
        <Notice tone="danger" role="alert">
          {errors.group}
        </Notice>
      ) : null}
      <Field id="a-subagent" label="Subagents use" error={errors.subagent} hint="The model of subagents whose definition names none.">
        <select id="a-subagent" className={inputClass} value={subagent} disabled={disabled} onChange={(e) => onSubagent(e.target.value)}>
          <option value="inherit">Same as the default</option>
          {ROLES.filter((r) => mapped === null || mapped.includes(r)).map((r) => (
            <option key={r} value={r}>
              {ROLE_NAME[r]}
            </option>
          ))}
        </select>
      </Field>
    </div>
  );
}
