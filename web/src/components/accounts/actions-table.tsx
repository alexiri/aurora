"use client";

import Link from "next/link";
import { Altitude } from "@/components/ui/altitude";
import { useParams } from "next/navigation";
import { useMemo, useState } from "react";

import { ErrorState, Loading } from "@/components/states";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { Notice } from "@/components/ui/notice";
import { Select } from "@/components/ui/select";
import { WhoCan } from "@/components/ui/who-can";
import { type Account, type AgentAccess, type AppAccessTool, useAppAccess, usePutAccess } from "@/lib/api/accounts";
import { useGrants } from "@/lib/api/policy";
import { useApp } from "@/lib/api/apps";
import { TechnicalDetails } from "@/components/ui/technical-details";
import { Fold } from "@/components/ui/fold";
import { roleName } from "@/lib/accounts";
import { alwaysAsks, counts, customBody, groupOf, initialDecisions, isOffByDefault, toolChoices, type Decision, type Tool } from "@/lib/grant-editor";
import { useOrgMemberOnly } from "@/lib/nav/org-member";
import { orgRoutes, wsRoutes } from "@/lib/routes";

const DECISION_LABEL: Record<Decision, string> = { allow: "Allowed", ask: "Asks you", block: "Blocked" };
const DECISION_TONE: Record<Decision, "neutral" | "danger"> = { allow: "neutral", ask: "neutral", block: "danger" };

/** The table's starting choices: the saved ones; an `act` choice allows everything; a fresh `custom_only` account allows reads (C-410). */
export function startingDecisions(
  tools: Tool[],
  entry: Pick<AgentAccess, "level"> | undefined,
  saved: { mode: "full" | "custom"; allow_tools: string[]; ask_tools: string[] } | undefined,
  customOnly: boolean,
): Record<string, Decision> {
  // (P5-TOOLASK, C-1043) An Act choice allows everything except what its app asks about first; choosing Allowed on such an action is the override.
  // (P6-GL2-4B) A tool the app leaves off stays off, and one it always asks about is never Allowed.
  if (saved?.mode === "full" || (!saved && entry?.level === "act"))
    return Object.fromEntries(
      tools.map((t) => [t.id, (isOffByDefault(t) ? "block" : t.approval === "ask" || alwaysAsks(t) ? "ask" : "allow") as Decision]),
    );
  const d = initialDecisions(tools, saved);
  if (!saved && customOnly) for (const t of tools) if (groupOf(t) === "read") d[t.id] = "allow";
  return d;
}

/**
 * The actions table (C-938, C-934): every action of an app with what actually happens (Allowed, Asks you, Blocked)
 * and, only when something other than the agent's access decided, why. It opens inside the account's row, from
 * **What exactly?** or **Custom…** (one table, not two). People who may change the access set each action in place
 * (one save, C-980: a change set to Allowed under Ask before changes is the same as Always allow, and the server
 * reads it back as Ask with that change always allowed, not as Custom); everyone else reads it. Methods and host
 * patterns are under Technical details. At least one action must be allowed or asked.
 */
export function ActionsTable({
  account,
  entry,
  agentId,
  agentName,
  workspaceId,
  canChange,
  onClose,
}: {
  account: Account;
  entry?: AgentAccess;
  agentId: string;
  agentName: string;
  workspaceId: string;
  canChange: boolean;
  onClose: () => void;
}) {
  const access = useAppAccess(agentId, account.app?.app_id);
  if (access.isPending) return <Loading />;
  if (access.isError) return <ErrorState error={access.error} onRetry={() => access.refetch()} />;
  const mine = access.data.accounts.find((a) => a.ref.id === account.ref.id);
  const rows = mine?.tools ?? [];
  return (
    <section aria-label={`What ${agentName} can do in ${account.app?.name ?? account.name}`} className="space-y-3 rounded-card border border-line bg-canvas p-3">
      <p className="text-sm text-ink-2">
        What {agentName} can do in {account.app?.name ?? account.name}, action by action.
        {canChange ? " Most people never need this: the three choices cover almost everything." : null}
      </p>
      {rows.length === 0 ? <p className="text-sm text-muted">This app has no actions to list.</p> : null}
      {canChange ? (
        <Editable account={account} entry={entry} agentId={agentId} agentName={agentName} workspaceId={workspaceId} rows={rows} onClose={onClose} />
      ) : (
        <Groups rows={rows} account={account} agentName={agentName} />
      )}
      {canChange ? null : (
        <div className="flex justify-end">
          <Button variant="outline" size="sm" type="button" onClick={onClose}>
            Close
          </Button>
        </div>
      )}
    </section>
  );
}

const GROUPS = [
  { id: "read", label: "Looking things up" },
  { id: "write", label: "Changing things" },
] as const;

/** (P5-TOOLASK, C-1042) The app's own default for an action that acts on other people: it asks first until a workspace says Allowed. */
function AsksFirst({ tool, canChange }: { tool: { approval?: string | null }; canChange: boolean }) {
  if (tool.approval !== "ask") return null;
  return (
    <p className="text-xs text-muted">
      Asks first (app default).{canChange ? " Choose Allowed to let the agent do it without asking." : null}
    </p>
  );
}

type RouteLike = {
  summary: string;
  methods: string[];
  path: string;
  /** Only when this route's result differs from its tool's (C-1263). */
  decision?: string | null;
  reason?: { label: string } | null;
};

/**
 * (P6-GL2-4B, D-574) What a tool covers: its routes in plain words, one line each, and under Technical details the
 * methods and path. **Read-only** and never per route: a route's line carries a note only where its result differs for
 * a reason nobody can set here ("Not allowed here: the account's token lacks the permission"). A tool of one route
 * (an old-style app) has no fold; its technical line is shown as before. `routes` absent = nothing to show.
 */
function Covers({ routes, single }: { routes: RouteLike[] | undefined | null; single?: string }) {
  const list = routes ?? [];
  if (list.length <= 1)
    return single ? (
      <Altitude id="tech.details" level="setup">
        <TechnicalDetails className="mt-1 text-xs" bodyClassName="mt-1 break-all font-mono">
          {single}
        </TechnicalDetails>
      </Altitude>
    ) : null;
  return (
    <Fold summary="What it covers" className="mt-1 border-0 bg-transparent px-0 py-1 text-xs">
      <ul className="mt-1 list-disc space-y-0.5 pl-5 text-sm text-ink-2">
        {list.map((r, i) => (
          <li key={`${r.path}-${i}`}>
            {r.summary}
            {r.decision && r.decision !== "allow" && r.reason ? (
              <span className="block text-xs text-muted">
                {r.decision === "block" ? "Not allowed here" : "Asks first here"}: {r.reason.label}
              </span>
            ) : null}
          </li>
        ))}
      </ul>
      <Altitude id="tech.details" level="setup">
        <TechnicalDetails className="mt-1 text-xs" bodyClassName="mt-1 space-y-0.5 break-all font-mono">
          {list.map((r, i) => (
            <span key={`${r.path}-${i}`} className="block">
              {r.methods.join(", ") || "any method"} {r.path}
            </span>
          ))}
        </TechnicalDetails>
      </Altitude>
    </Fold>
  );
}

/** What a tool's state says beyond the choice: Off, or that the app always asks. */
function ToolNotes({ tool }: { tool: { default?: string | null; approval?: string | null } }) {
  return (
    <>
      {isOffByDefault(tool) ? <p className="text-xs text-muted">Off until someone turns it on.</p> : null}
      {alwaysAsks(tool) ? (
        <p className="flex flex-wrap items-center gap-2 text-xs text-muted">
          <Badge>Always asks</Badge>
          The app always asks before this action.
        </p>
      ) : null}
    </>
  );
}

/** The read-only table: the chip says what happens; a reason sentence and the agent's own choice follow it when something else decided. */
function Groups({ rows, account, agentName }: { rows: AppAccessTool[]; account: Account; agentName: string }) {
  return (
    <div className="space-y-4">
      {GROUPS.map((g) => {
        const list = rows.filter((t) => t.access === g.id);
        if (list.length === 0) return null;
        return (
          <section key={g.id} aria-label={g.label} className="space-y-2">
            <h4 className="text-sm font-semibold text-ink">{g.label}</h4>
            <ul className="divide-y divide-line rounded-card border border-line bg-surface">
              {list.map((t) => (
                <li key={t.tool_id} className="flex flex-wrap items-start justify-between gap-x-4 gap-y-2 p-3">
                  <div className="min-w-0 flex-1 basis-56">
                    <p className="text-sm font-medium text-ink">{t.name}</p>
                    {t.description ? <p className="text-sm text-ink-2">{t.description}</p> : null}
                    <ToolNotes tool={t} />
                    <Covers routes={t.routes} />
                  </div>
                  <div className="space-y-1 sm:text-right">
                    <Badge tone={DECISION_TONE[t.decision as Decision]}>
                      {isOffByDefault(t) && t.decision === "block" ? "Off" : DECISION_LABEL[t.decision as Decision]}
                    </Badge>
                    <Reason tool={t} account={account} agentName={agentName} showOwn />
                  </div>
                </li>
              ))}
            </ul>
          </section>
        );
      })}
    </div>
  );
}

/** "Limited by Acme", or the rule's name with a link to Internet access; the agent's own choice in small text. */
function Reason({ tool, account, agentName, showOwn }: { tool: AppAccessTool; account: Account; agentName: string; showOwn: boolean }) {
  const params = useParams<{ org?: string; ws?: string }>();
  // (D-508(e)) A member doesn't see Manage: their link is the workspace's page, which shows what applies from above.
  const member = useOrgMemberOnly(params.org);
  const r = tool.reason;
  if (!r) return null;
  const href =
    r.link !== "internet_access"
      ? null
      : (r.layer === "workspace_rule" || member) && params.org && params.ws
        ? wsRoutes(params.org, params.ws).internetAccess()
        : params.org
          ? member
            ? null
            : orgRoutes(params.org).internetAccess()
          : "/admin/internet-access";
  return (
    <div className="space-y-0.5 text-sm text-ink-2">
      <p>
        {r.layer === "org_rule" || r.layer === "workspace_rule" ? "Rule: " : null}
        {r.label}
        {href ? (
          <>
            {" · "}
            <Link href={href} className="underline">
              Internet access
            </Link>
          </>
        ) : null}
      </p>
      {r.layer === "limit" && account.managed_by ? <WhoCan value={account.managed_by} /> : null}
      {showOwn ? (
        <p className="text-xs text-muted">
          {agentName}&apos;s access: {DECISION_LABEL[tool.own as Decision]}
        </p>
      ) : null}
    </div>
  );
}

function Editable({
  account,
  entry,
  agentId,
  agentName,
  workspaceId,
  rows,
  onClose,
}: {
  account: Account;
  entry?: AgentAccess;
  agentId: string;
  agentName: string;
  workspaceId: string;
  rows: AppAccessTool[];
  onClose: () => void;
}) {
  const app = useApp(account.app?.app_id, workspaceId);
  const grants = useGrants(agentId);
  if (app.isPending || grants.isPending) return <Loading />;
  if (app.isError) return <ErrorState error={app.error} onRetry={() => app.refetch()} />;
  if (grants.isError) return <ErrorState error={grants.error} onRetry={() => grants.refetch()} />;
  const saved = grants.data.connections.find((c) => c.connection_id === account.ref.id);
  return (
    <Editor
      account={account}
      entry={entry}
      agentId={agentId}
      agentName={agentName}
      tools={app.data.tools}
      rows={rows}
      // A role grant starts the table as its compiled tools (the role's today); choosing a line converts it to Custom.
      saved={
        saved && saved.mode !== "role"
          ? { ...saved, mode: saved.mode }
          : saved?.compiled
            ? { mode: "custom", allow_tools: saved.compiled.allow_tools, ask_tools: saved.compiled.ask_tools, ask_timeout_secs: saved.ask_timeout_secs }
            : undefined
      }
      customOnly={account.app?.custom_only ?? false}
      onClose={onClose}
    />
  );
}

function Editor({
  account,
  entry,
  agentId,
  agentName,
  tools,
  rows,
  saved,
  customOnly,
  onClose,
}: {
  account: Account;
  entry?: AgentAccess;
  agentId: string;
  agentName: string;
  tools: Tool[];
  rows: AppAccessTool[];
  saved: { mode: "full" | "custom"; allow_tools: string[]; ask_tools: string[]; ask_timeout_secs?: number | null } | undefined;
  customOnly: boolean;
  onClose: () => void;
}) {
  const put = usePutAccess();
  const [decisions, setDecisions] = useState(() => startingDecisions(tools, entry, saved, customOnly));
  const c = counts(decisions);
  const byId = useMemo(() => new Map(rows.map((r) => [r.tool_id, r])), [rows]);
  const groups = useMemo(
    () => GROUPS.map((g) => ({ ...g, tools: tools.filter((t) => groupOf(t) === g.id) })),
    [tools],
  );
  const empty = c.allow + c.ask === 0;
  return (
    <div className="space-y-4">
      {entry?.level === "role" ? (
        <Notice tone="pending" role="status">
          This turns {roleName(account, entry.role_id)} into Custom: the actions below are the role&apos;s today, and the role is gone from this
          account until you pick it again.
        </Notice>
      ) : null}
      {groups.map((g) =>
        g.tools.length === 0 ? null : (
          <section key={g.id} aria-label={g.label} className="space-y-2">
            <h4 className="text-sm font-semibold text-ink">{g.label}</h4>
            <ul className="divide-y divide-line rounded-card border border-line bg-surface">
              {g.tools.map((t) => {
                const row = byId.get(t.id);
                return (
                  <li key={t.id} className="flex flex-wrap items-start justify-between gap-x-4 gap-y-2 p-3">
                    <div className="min-w-0 flex-1 basis-56">
                      <p className="text-sm font-medium text-ink">{t.name}</p>
                      {t.description ? <p className="text-sm text-ink-2">{t.description}</p> : null}
                      {alwaysAsks(t) ? null : <AsksFirst tool={t} canChange />}
                      <ToolNotes tool={t} />
                      <Covers
                        routes={(t.routes ?? []).map((r) => {
                          // The route's own result (C-1263) comes from the effective view, matched by id; never a control.
                          const own = row?.routes?.find((x) => x.route_id === r.id);
                          return { summary: r.summary, methods: r.methods, path: r.path, decision: own?.decision, reason: own?.reason };
                        })}
                        single={`${t.methods.join(", ") || "any method"} · ${t.host}${t.path}`}
                      />
                    </div>
                    <div className="space-y-1 sm:text-right">
                      <Select
                        aria-label={`${t.name}: what happens`}
                        className="min-h-9 w-auto px-2 py-1"
                        value={decisions[t.id] ?? "block"}
                        onChange={(v) => setDecisions({ ...decisions, [t.id]: v as Decision })}
                        options={toolChoices(t)}
                      />
                      {/* Something else decided: what actually happens, and why. The select above is the agent's own choice. */}
                      {row?.reason ? (
                        <div className="space-y-1">
                          <p>
                            <Badge tone={DECISION_TONE[row.decision as Decision]}>{DECISION_LABEL[row.decision as Decision]}</Badge>
                          </p>
                          <Reason tool={row} account={account} agentName={agentName} showOwn={false} />
                        </div>
                      ) : null}
                    </div>
                  </li>
                );
              })}
            </ul>
          </section>
        ),
      )}
      {empty ? <Notice tone="pending">Allow or ask for at least one action, or remove the access instead.</Notice> : null}
      {put.isError ? <ErrorState error={put.error} /> : null}
      <div className="flex flex-wrap justify-end gap-2">
        <Button variant="outline" size="sm" type="button" onClick={onClose}>
          Cancel
        </Button>
        <Button
          type="button"
          size="sm"
          disabled={empty || put.isPending}
          onClick={() =>
            put.mutate(
              {
                agentId,
                connectionId: account.ref.id,
                body: customBody(decisions, saved?.ask_timeout_secs != null ? String(saved.ask_timeout_secs) : ""),
              },
              { onSuccess: onClose },
            )
          }
        >
          {put.isPending ? "Saving…" : "Save"}
        </Button>
      </div>
    </div>
  );
}
