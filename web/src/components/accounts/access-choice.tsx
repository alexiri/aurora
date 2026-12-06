"use client";

import { WhoCan } from "@/components/ui/who-can";
import { ChoiceCards } from "@/components/ui/choice-cards";
import type { Account, Level } from "@/lib/api/accounts";
import { useApp } from "@/lib/api/apps";
import {
  hasRoles,
  isLimited,
  isNarrowestRole,
  levelLabel,
  LEVEL_ORDER,
  levelSentence,
  roleName,
  rolesOf,
  type RoleInfo,
  type RolePick,
} from "@/lib/accounts";

type ChoiceAccount = Pick<Account, "levels" | "limit" | "app" | "managed_by"> & { roles?: RoleInfo[] | null; max_role_id?: string | null };

/**
 * The choices as cards (`14 §2`, `14 §17`), one component with two modes. **Levels**: the three choices cut to the
 * account's `levels`. **Roles** (an app whose account has `roles`, when the caller passes `onRoleChange`): **Role**,
 * one card per role with its sentence, and beside it **When it changes something** (Ask before changes / Change
 * without asking), not shown for the narrowest role. Presentational: the row, the picker and the journey each own what
 * "choose" saves. A cut by an organization's limit says "Limited by <org>" with who can change it; no choices at all
 * renders nothing (websites, AI keys and read-only apps have none to make).
 */
export function AccessChoice({
  account,
  agentName,
  value,
  onChange,
  disabled = false,
  legend = "Access",
  orgName,
  sendOnly = false,
  none,
  role,
  onRoleChange,
  workspaceId,
}: {
  /**
   * (P6-PING-4) A first card that gives no access at all ("Only answer tags"): chosen while `value` is `null`, and
   * `onChoose` is called when it is picked.
   */
  none?: { label: string; description: string; onChoose: () => void };
  account: ChoiceAccount;
  /** A send-only app (D-419): "Ask before each send" (recommended) and "Send without asking". Read only is never shown. */
  sendOnly?: boolean;
  agentName: string;
  /** `null` when the saved choice is not one of the three (custom): no card is chosen. */
  value: Level | null;
  onChange: (level: Level) => void;
  disabled?: boolean;
  legend?: string;
  /** The organization that sets the limit: "Limited by <org>". */
  orgName?: string;
  /** (P6-GL2-4B) The role mode: the chosen role and ask choice; the mode is on when the account has roles and `onRoleChange` is given. */
  role?: RolePick | null;
  onRoleChange?: (pick: RolePick) => void;
  /** The workspace the app's catalogue is read for (the tools that ask anyway). */
  workspaceId?: string;
}) {
  if (onRoleChange && hasRoles(account) && !none)
    return (
      <RoleChoice
        account={account}
        agentName={agentName}
        role={role ?? null}
        onRoleChange={onRoleChange}
        disabled={disabled}
        legend={legend}
        orgName={orgName}
        workspaceId={workspaceId}
      />
    );
  sendOnly = sendOnly || account.app?.send_only === true;
  const levels = LEVEL_ORDER.filter((l) => account.levels.includes(l) && !(sendOnly && l === "read"));
  if (levels.length === 0) return null;
  return (
    <div className="space-y-2">
      <ChoiceCards<Level | "none">
        legend={legend}
        legendHidden
        value={value ?? "none"}
        disabled={disabled}
        onChange={(v) => {
          if (v !== "none") onChange(v);
          else none?.onChoose();
        }}
        options={[
          ...(none ? [{ value: "none" as const, label: none.label, description: none.description }] : []),
          ...levels.map((l) => ({
            value: l,
            label: levelLabel(l, sendOnly),
            description: levelSentence(l, agentName, sendOnly),
            badge: !none && l === (sendOnly ? "ask" : "read") ? "Recommended" : undefined,
          })),
        ]}
      />
      {isLimited(account) ? (
        <div className="text-sm text-ink-2">
          <p>Limited by {orgName ?? "your organization"}.</p>
          {account.managed_by ? <WhoCan value={account.managed_by} /> : null}
        </div>
      ) : null}
    </div>
  );
}

function joinNames(names: string[]): string {
  return names.length <= 1 ? (names[0] ?? "") : `${names.slice(0, -1).join(", ")} and ${names[names.length - 1]}`;
}

/** The sentence under the ask choice: what the app asks about whatever the choice (`approval`), from the catalogue. */
function AsksAnyway({ account, roleId, workspaceId }: { account: ChoiceAccount; roleId: string; workspaceId?: string }) {
  const app = useApp(account.app?.app_id, workspaceId);
  const tools = app.data?.tools ?? [];
  const mine = new Set(rolesOf(account).find((r) => r.id === roleId)?.tools ?? []);
  const names = tools.filter((t) => mine.has(t.id) && (t.approval === "ask" || t.approval === "always")).map((t) => t.name);
  if (names.length === 0) return null;
  const rest = tools.some((t) => t.fallback === true) ? ", and so does anything the app has no description for" : "";
  return (
    <p className="text-sm text-ink-2" data-testid="asks-anyway">
      {joinNames(names)} {names.length === 1 ? "always asks" : "always ask"} first{rest}.
    </p>
  );
}

function RoleChoice({
  account,
  agentName,
  role,
  onRoleChange,
  disabled,
  legend,
  orgName,
  workspaceId,
}: {
  account: ChoiceAccount;
  agentName: string;
  role: RolePick | null;
  onRoleChange: (pick: RolePick) => void;
  disabled: boolean;
  legend: string;
  orgName?: string;
  workspaceId?: string;
}) {
  const roles = rolesOf(account);
  const narrowest = roles[0]!.id;
  const chosen = role?.roleId ?? null;
  const ask = role?.ask ?? true;
  const askLevels = (["ask", "act"] as const).filter((l) => account.levels.length === 0 || account.levels.includes(l));
  return (
    <div className="space-y-3">
      <ChoiceCards<string>
        legend={legend}
        legendHidden
        value={chosen ?? ""}
        disabled={disabled}
        onChange={(id) => onRoleChange({ roleId: id, ask })}
        options={roles.map((r) => ({
          value: r.id,
          label: r.name,
          description: r.description,
          badge: r.id === narrowest ? "Recommended" : undefined,
        }))}
      />
      {chosen && !isNarrowestRole(account, chosen) && askLevels.length > 0 ? (
        <div className="space-y-2">
          <ChoiceCards<"ask" | "act">
            legend="When it changes something"
            value={ask ? "ask" : "act"}
            disabled={disabled}
            onChange={(v) => onRoleChange({ roleId: chosen, ask: v === "ask" })}
            options={askLevels.map((l) => ({
              value: l,
              label: levelLabel(l),
              description: levelSentence(l, agentName),
              badge: l === "ask" ? "Recommended" : undefined,
            }))}
          />
          <AsksAnyway account={account} roleId={chosen} workspaceId={workspaceId} />
        </div>
      ) : null}
      {account.max_role_id ? (
        <div className="text-sm text-ink-2">
          <p>
            Limited by {orgName ?? "your organization"}: at most {roleName(account, account.max_role_id)}.
          </p>
          {account.managed_by ? <WhoCan value={account.managed_by} /> : null}
        </div>
      ) : null}
    </div>
  );
}
