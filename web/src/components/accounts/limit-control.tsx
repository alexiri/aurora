"use client";

import { useState } from "react";

import { ErrorState } from "@/components/states";
import { Button } from "@/components/ui/button";
import { ChoiceCards } from "@/components/ui/choice-cards";
import { Dialog, DialogClose, DialogContent } from "@/components/ui/dialog";
import { Notice } from "@/components/ui/notice";
import { ResponsiveTable } from "@/components/ui/responsive-table";
import { hasRoles, LEVEL_LABEL, LEVEL_ORDER, loweredLabel, loweringSentences, roleName, rolesOf, type RoleInfo } from "@/lib/accounts";
import { accountKeys, type Account, type Level } from "@/lib/api/accounts";
import { useApp, useLimitPreview, usePatchConnection } from "@/lib/api/apps";
import { useQueryClient } from "@tanstack/react-query";

/** What each limit means for the agents that can use the account (`14 §2`, the limit). */
const LIMIT_SENTENCE: Record<Level, string> = {
  read: "No agent can change anything with this account.",
  ask: "Agents ask you before each change. No agent can change anything without asking.",
  act: "Agents may be given every choice, up to changing without asking.",
};

/**
 * The limit of an organization's account (C-937, C-990): "Agents may at most: <choice>", opening the three choices.
 * Lowering it shows who goes down (the preview) before it is saved; raising it changes no agent. Shown to organization
 * owners and admins only; everyone else reads the limit in the row's access choices.
 *
 * (P6-GL2-4B, C-1261, `14 §17`) For an app with roles the limit is a **role** ("Agents may at most: Contributor"): the
 * dialog shows the role cards beside the ask limit, and lowering lists who goes down in a table (agent, workspace, from,
 * to) before **Lower the limit**.
 */
export function LimitControl({ account, orgId }: { account: Account; orgId: string }) {
  // (P6-GL2-4C, C-1259) The limit offers every role of the app (raise and lower); `Account.roles` is cut to the current limit and is only the fallback.
  const app = useApp(hasRoles(account) ? account.app?.app_id : undefined, undefined);
  const all = (app.data?.roles ?? []) as RoleInfo[];
  const roles = all.length > 0 ? all : rolesOf(account);
  const roleMode = hasRoles(account) && account.ref.type === "connection";
  const current: Level | null = account.limit ?? null;
  // No role limit set = the widest role the account offers.
  const currentRole = roleMode ? (account.max_role_id ?? roles[roles.length - 1]!.id) : null;
  const [open, setOpen] = useState(false);
  const [pick, setPick] = useState<Level | null>(null);
  const [rolePick, setRolePick] = useState<string | null>(null);
  const qc = useQueryClient();
  const patch = usePatchConnection({ kind: "organization", id: orgId });
  const idx = (id: string | null) => roles.findIndex((r) => r.id === id);
  const lowering = pick !== null && current !== null && LEVEL_ORDER.indexOf(pick) < LEVEL_ORDER.indexOf(current);
  const roleLowering = roleMode && rolePick !== null && rolePick !== currentRole && idx(rolePick) < idx(currentRole);
  const changed = (pick !== null && pick !== current) || (roleMode && rolePick !== null && rolePick !== currentRole);
  const preview = useLimitPreview(account.ref.id, lowering ? pick : null, roleLowering ? rolePick : null);
  if (account.ref.type !== "connection" || (current === null && !roleMode)) return null;
  const choices = LEVEL_ORDER.filter((l) => !(l === "act" && account.app?.custom_only));
  const selected: Level | null = pick ?? current;
  const selectedRole = rolePick ?? currentRole;
  const lowered = preview.data?.lowered ?? [];
  const roleSet = { roles };
  const sentences = loweringSentences(lowered, roleSet);
  const anyLowering = lowering || roleLowering;

  function close() {
    setOpen(false);
    setPick(null);
    setRolePick(null);
    patch.reset();
  }

  return (
    <>
      <p className="flex flex-wrap items-center gap-2 text-sm text-ink-2">
        <span>
          Agents may at most:{" "}
          <span className="font-medium text-ink">{roleMode ? roleName(roleSet, currentRole) : LEVEL_LABEL[current!]}</span>
        </span>
        <Button size="sm" variant="outline" aria-label={`Change the limit of ${account.name}`} onClick={() => setOpen(true)}>
          Change
        </Button>
      </p>
      <Dialog open={open} onOpenChange={(o) => (o ? setOpen(true) : close())}>
        <DialogContent title={`Limit for ${account.name}`} description="No agent in any workspace can have more access than this.">
          <div className="space-y-3">
            {roleMode ? (
              <ChoiceCards<string>
                legend="Agents may at most:"
                value={selectedRole ?? ""}
                onChange={setRolePick}
                options={roles.map((r) => ({ value: r.id, label: r.name, description: r.description }))}
              />
            ) : null}
            {selected !== null ? (
              <ChoiceCards<Level>
                legend={roleMode ? "When it changes something, agents may at most:" : "Agents may at most:"}
                value={selected}
                onChange={setPick}
                options={choices.map((l) => ({ value: l, label: LEVEL_LABEL[l], description: LIMIT_SENTENCE[l] }))}
              />
            ) : null}
            {anyLowering ? (
              preview.isPending ? (
                <p className="text-sm text-muted" role="status">
                  Checking which agents change…
                </p>
              ) : preview.isError ? (
                <ErrorState error={preview.error} />
              ) : sentences.length > 0 ? (
                <Notice tone="pending" role="status">
                  <p className="font-medium text-ink">Lowering the limit changes agents that are above it:</p>
                  <ul className="list-disc pl-5">
                    {sentences.map((s) => (
                      <li key={s}>{s}</li>
                    ))}
                  </ul>
                  {roleMode ? (
                    <ResponsiveTable
                      className="mt-2"
                      caption="Agents the lower limit changes"
                      title={{ header: "Agent", cell: (l) => l.agent.name }}
                      columns={[
                        { key: "ws", header: "Workspace", cell: (l) => l.workspace.name },
                        { key: "from", header: "From", cell: (l) => loweredLabel(l.from, roleSet) },
                        { key: "to", header: "To", cell: (l) => loweredLabel(l.to, roleSet) },
                      ]}
                      rows={lowered}
                      rowKey={(l) => `${l.agent.id}-${l.workspace.id}`}
                    />
                  ) : null}
                </Notice>
              ) : (
                <p className="text-sm text-ink-2" role="status">
                  No agent changes.
                </p>
              )
            ) : null}
            {patch.error ? <ErrorState error={patch.error} /> : null}
            <div className="flex flex-wrap justify-end gap-2">
              <DialogClose asChild>
                <Button variant="outline" type="button">
                  Cancel
                </Button>
              </DialogClose>
              <Button
                type="button"
                disabled={!changed || patch.isPending || (anyLowering && !preview.isSuccess)}
                onClick={() => {
                  patch.mutate(
                    {
                      id: account.ref.id,
                      ...(pick !== null && pick !== current ? { limit: pick } : {}),
                      ...(roleMode && rolePick !== null && rolePick !== currentRole ? { max_role_id: rolePick } : {}),
                    },
                    {
                      onSuccess: () => {
                        void qc.invalidateQueries({ queryKey: accountKeys.all });
                        close();
                      },
                    },
                  );
                }}
              >
                {patch.isPending
                  ? "Saving…"
                  : anyLowering && lowered.length > 0
                    ? roleMode
                      ? "Lower the limit"
                      : `Lower to ${LEVEL_LABEL[selected!]}`
                    : "Save"}
              </Button>
            </div>
          </div>
        </DialogContent>
      </Dialog>
    </>
  );
}
