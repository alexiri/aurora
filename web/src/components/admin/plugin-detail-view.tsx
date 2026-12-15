"use client";

import Link from "next/link";
import { useRouter } from "next/navigation";
import { useEffect, useState, type ReactNode } from "react";

import { Button } from "@/components/ui/button";
import { AppIcon } from "@/components/ui/app-icon";
import { Badge } from "@/components/ui/badge";
import { TechnicalDetails } from "@/components/ui/technical-details";
import { appSummary } from "@/lib/app-summary";
import { Card } from "@/components/ui/card";
import { Dialog, DialogContent } from "@/components/ui/dialog";
import { Field, inputClass } from "@/components/ui/field";
import { ErrorNotice, Notice } from "@/components/ui/notice";
import { PageHeader } from "@/components/ui/page-header";
import { EmptyState, ErrorState, Loading } from "@/components/states";
import { ApiError } from "@/lib/api/client";
import { errorDetail, errorMessage } from "@/lib/api/errors";
import { adminRoutes } from "@/lib/routes";
import {
  isVersionId,
  usePlugin,
  usePluginAction,
  usePluginVersions,
  useUninstallPlugin,
  type PluginPackage,
} from "@/lib/api/plugins";

import { AGENT_CONTENT_ID, AgentContentSection, SkillsChangedLine, packageHasAgentContent } from "./agent-content-section";
import { ViolationList, packageName, statusTone } from "./plugins-view";
import { ConversionReview, convertsAccess } from "./conversion-review";

// "impact" joins the mandatory review of a pending major upgrade (RFE-022, 09 §10).
// "conversions" joins it when the version converts agent grants (P4-GRANTS, D-123, 09 §10).
// "agents" joins it when the package ships text or skills for agents (C-1139, 24 §9): agents read it, so approving
// means having seen it; it is one more section to expand, not a second confirmation.
type Section = "hooks" | "egress" | "context" | "claims" | "impact" | "conversions" | "agents";

// Why a version waits for an instance admin although it may look like a routine upgrade (FIX-107).
const REASON_TEXT: Record<string, string> = {
  publisher_changed: "A different publisher ships this version of an installed package. Approve it only if you expect the change of publisher.",
  version_downgrade: "This version is older than one you already approved. Approving it rolls the package back.",
  builtin_id_reserved: "This package id belongs to a built-in package, and this version does not come from the built-in source.",
  // (P5-ASRC) addon sources: third-party code never activates on its own.
  first_install: "The first version of an addon from a third-party source. Its permissions are never activated on first sight: review them, then approve.",
  addon_update: "An update from an addon source never activates by itself. Approving it applies the ordinary update rules (connections, grants, host claims).",
  digest_mismatch: "The archive does not match the checksum the addon source's manifest lists, so it was not read.",
  signer_not_source_key: "The package is not signed by the key the addon source published.",
  publisher_mismatch: "The package's publisher is not the addon source's publisher.",
  identity_mismatch: "The package is not the id and version the addon source's manifest lists.",
  package_id_taken: "This package id already belongs to another source or publisher on this instance.",
};

/** A reason code as words: "first_install" → "First install". */
export function reasonLabel(code: string): string {
  const words = code.replace(/_/g, " ").trim();
  return words ? words.charAt(0).toUpperCase() + words.slice(1) : code;
}

/** A host as the manifest writes it, with the `{instance}` placeholder as words. */
export function hostText(host: string): string {
  return host.replace(/\{instance\}/g, "your server's address");
}

/** Widening kinds whose `detail` is a whole sentence: shown without the kind's code in front. */
const PLAIN_WIDENINGS = new Set([
  "untooled",
  "full_grants",
  "new_app",
  "new_tool",
  "read_group",
  "ask_default",
  "body_check",
  "query_check",
  "json_only",
  "projection",
  "tool_reach",
  "tool_escape",
  "card_row",
  "card_cut",
  "card_required",
  "condition",
  "host_rule",
  "default_host",
  "blocklist",
  "scopes",
  "refusal",
  // (P6-GL2-4B, C-1266) A tool that now reaches further, or a role that gains a tool: whole sentences.
  "route",
  "role",
]);

function reconnectLine(n: number): string {
  return `${n} ${n === 1 ? "connection" : "connections"} will need reconnecting`;
}

function convertLine(n: number): string {
  return `${n} agent ${n === 1 ? "grant" : "grants"} will be converted from full to custom access`;
}

function Collapsible({
  id,
  title,
  open,
  onToggle,
  children,
}: {
  id: Section;
  title: string;
  open: boolean;
  onToggle: (id: Section) => void;
  children: ReactNode;
}) {
  return (
    <section className="overflow-hidden rounded-card border border-line bg-surface shadow-card">
      <h3>
        <button
          type="button"
          aria-expanded={open}
          aria-controls={`sec-${id}`}
          className="min-h-11 w-full px-4 py-2 text-left text-sm font-medium text-ink hover:bg-subtle"
          onClick={() => onToggle(id)}
        >
          {open ? "▾" : "▸"} {title}
        </button>
      </h3>
      {open ? (
        <div id={`sec-${id}`} className="border-t border-line px-4 py-3 text-sm text-ink-2">
          {children}
        </div>
      ) : null}
    </section>
  );
}

const none = <p className="text-muted">None.</p>;

export function PluginReview({ plugin }: { plugin: PluginPackage }) {
  const act = usePluginAction(plugin.id);
  const uninstall = useUninstallPlugin(plugin.id);
  // (P5-POLISH-10, E5) Every section is open at first; Approve does not wait for the admin to open them.
  const [closed, setClosed] = useState<Set<Section>>(new Set());
  const opened = { has: (s: Section) => !closed.has(s) };
  const router = useRouter();
  const [reason, setReason] = useState("");
  const [rejecting, setRejecting] = useState(false);
  const [liveCount, setLiveCount] = useState<number | null>(null);
  const [uninstalled, setUninstalled] = useState(false);

  const onToggle = (s: Section) =>
    setClosed((prev) => {
      const n = new Set(prev);
      if (n.has(s)) n.delete(s);
      else n.add(s);
      return n;
    });
  const impact = plugin.impact ?? null;
  const majorImpact = impact !== null && (impact.major_upgrade || impact.connections_needing_reauth > 0);
  // (P6-GL2-4B) A version that changes an app's tool ids converts access (its own review); the older full-to-custom banner stays for the rest.
  const toolConversion = convertsAccess(impact);
  const converting = impact !== null && (impact.grants_to_convert ?? 0) > 0 && !toolConversion;
  const hasAgentContent = packageHasAgentContent(plugin);

  const doUninstall = (force: boolean) =>
    uninstall.mutate(force, {
      onSuccess: () => {
        setLiveCount(null);
        setUninstalled(true);
      },
      onError: (e) => {
        if (e instanceof ApiError && e.status === 409 && e.code === "live_connections") {
          const c = errorDetail(e, "count");
          setLiveCount(typeof c === "number" ? c : 0);
        }
      },
    });

  if (uninstalled) {
    return (
      <Notice tone="accent" role="status" className="max-w-page-narrow">
        App package uninstalled. <Link href={adminRoutes.apps("apps")} className="font-medium underline">Back to apps</Link>
      </Notice>
    );
  }

  const pending = plugin.status === "pending_approval";
  const appName = packageName(plugin);
  const hooks = plugin.permissions.hooks ?? [];
  const context = plugin.permissions.context ?? [];
  const egress = Object.entries(plugin.permissions.egress ?? {});
  const actionError = act.isError ? act.error : null;
  const uninstallErr =
    uninstall.isError && liveCount === null ? uninstall.error : null;

  return (
    <div className="max-w-page-narrow space-y-5">
      <PageHeader
        title={
          <>
            {appName} <span className="font-mono text-xl font-normal text-muted">{plugin.version}</span>
          </>
        }
        breadcrumb={[{ label: "Apps", href: adminRoutes.apps("apps") }, { label: appName }]}
        className="mb-6"
      />
      {/* (P5-REFINE-18 #8, admin-7) The tile, what the app does in plain sentences, and the decision, before any machinery. */}
      <Card className="space-y-4" aria-label="Summary">
        {/* (C-1139) A pending version says above Approve when its skills for agents changed. */}
        {pending ? <SkillsChangedLine plugin={plugin} /> : null}
        <div className="flex flex-wrap items-center gap-3">
          <AppIcon appId={plugin.apps[0]?.app_id ?? plugin.package_id} name={appName} hasIcon={Boolean(plugin.apps[0])} />
          <div className="min-w-0 flex-1 basis-48">
            <p className="break-words font-semibold text-ink">{appName}</p>
            <p className="text-sm text-ink-2">App package, version {plugin.version}</p>
          </div>
          <div className="flex flex-wrap gap-2">
            {pending ? (
              <>
                <Button
                  variant="approve"
                  disabled={act.isPending}
                  onClick={() =>
                    act.mutate(
                      { action: "approve" },
                      {
                        // The toast rides on the list's address; an approval that marks connections for reconnecting stays
                        // here, where its notice says what happens next.
                        onSuccess: (res) => {
                          if ((res?.connections_reauth ?? 0) === 0) router.push(adminRoutes.apps("apps", { approved: appName }));
                        },
                      },
                    )
                  }
                >
                  {toolConversion ? "Approve and convert" : "Approve"}
                </Button>
                <Button variant="danger" disabled={act.isPending} onClick={() => setRejecting(true)}>
                  Reject
                </Button>
              </>
            ) : null}
            {plugin.status === "active" ? (
              <Button variant="outline" disabled={act.isPending} onClick={() => act.mutate({ action: "disable" })}>
                Turn off
              </Button>
            ) : null}
            {plugin.status === "disabled" ? (
              <Button variant="outline" disabled={act.isPending} onClick={() => act.mutate({ action: "enable" })}>
                Turn on
              </Button>
            ) : null}
          </div>
        </div>
        <div className="space-y-1">
          <h2 className="font-display text-base font-semibold text-ink">What this app does</h2>
          <ul className="list-disc space-y-0.5 pl-5 text-sm text-ink-2">
            {appSummary(plugin).map((s) => (
              <li key={s}>{s}</li>
            ))}
          </ul>
        </div>
      </Card>

      {plugin.violations.length > 0 ? <ViolationList violations={plugin.violations} /> : null}

      {plugin.widenings.length > 0 ? (
        <Notice tone="pending">
          <h2 className="font-medium">Changes versus the previously approved version</h2>
          <ul className="list-disc pl-5">
            {plugin.widenings.map((w, i) => (
              <li key={i} className="break-words">
                {PLAIN_WIDENINGS.has(w.kind) ? null : (
                  <>
                    <strong>{w.kind}</strong>:{" "}
                  </>
                )}
                {w.detail}
              </li>
            ))}
          </ul>
        </Notice>
      ) : null}

      {majorImpact && impact.connections_needing_reauth > 0 ? (
        <Notice tone="danger" role="status" aria-label="Upgrade impact">
          <h2 className="font-medium">{reconnectLine(impact.connections_needing_reauth)}</h2>
          <p>
            {impact.major_upgrade ? "This is a major upgrade" : "This upgrade"}
            {impact.from_version ? ` from ${impact.from_version}` : ""} that changes the credential
            fields of {impact.connections_needing_reauth === 1 ? "a connection" : "these connections"}. Approving marks
            {impact.connections_needing_reauth === 1 ? " it" : " them"} as needing reconnection; agents using{" "}
            {impact.connections_needing_reauth === 1 ? "it" : "them"} are refused until a user reconnects.
          </p>
        </Notice>
      ) : null}

      {toolConversion && impact ? <ConversionReview impact={impact} /> : null}

      {converting ? (
        <Notice tone="pending" role="status" aria-label="Grant conversion">
          <h2 className="font-medium">{convertLine(impact.grants_to_convert ?? 0)}</h2>
          <p>
            This version allows only custom access to its apps. Approving converts each full grant to a custom grant that
            allows exactly the tools the app has today, so agents keep what they can do with listed tools and lose only
            requests outside the tool list and tools added later. Nothing is converted back.
          </p>
        </Notice>
      ) : null}

      {/* (P5-REFINE-18 #8) The machinery, closed: the sentences above carry the decision. Sections stay open inside. */}
      <TechnicalDetails
        title="Technical details"
        className="space-y-3"
        summaryClassName="min-h-11 py-2 font-medium text-ink"
        bodyClassName="space-y-5 text-sm text-ink-2"
        data-testid="app-technical-details"
      >
      <Card>
        <dl className="grid grid-cols-[max-content_1fr] gap-x-6 gap-y-2 text-sm">
          <dt className="text-muted">Status</dt>
          <dd>
            <Badge tone={statusTone(plugin.status)}>{plugin.status.replace("_", " ")}</Badge>
            {plugin.status_reason ? <span className="ml-2 text-ink-2">{reasonLabel(plugin.status_reason)}</span> : null}
            {plugin.status_reason && REASON_TEXT[plugin.status_reason] ? (
              <p className="mt-1 text-ink-2">{REASON_TEXT[plugin.status_reason]}</p>
            ) : null}
          </dd>
          <dt className="text-muted">Package</dt>
          <dd className="break-all font-mono text-xs text-ink-2">{plugin.package_id}</dd>
          <dt className="text-muted">Publisher</dt>
          <dd className="text-ink">{plugin.publisher}</dd>
          <dt className="text-muted">Signer</dt>
          <dd className="text-ink">
            {plugin.signer.kind === "trusted_key"
              ? `Trusted key ${plugin.signer.name ?? ""} ${plugin.signer.key_id ?? ""}`
              : plugin.signer.kind}
            {plugin.signer.kind === "unsigned" ? (
              <span className="ml-2 text-pending-ink">Unsigned package: development use only.</span>
            ) : null}
          </dd>
          <dt className="text-muted">Digest</dt>
          <dd className="break-all font-mono text-xs text-ink-2">{plugin.digest}</dd>
          <dt className="text-muted">Apps</dt>
          <dd className="text-ink">{plugin.apps.map((a) => a.name).join(", ") || "None"}</dd>
          {/* (P5-UX-9, C-933) Administration has no setup page: the catalogue entry leads to the package's OAuth clients. */}
          <dt className="text-muted">Sign-in</dt>
          <dd className="text-ink">
            <Link href={adminRoutes.oauthClients({ package: plugin.package_id })} className="font-medium text-link underline">
              Sign-in apps for this app
            </Link>
          </dd>
          {plugin.apps.some((a) => a.library_host) ? (
            <>
              <dt className="text-muted">Skill library</dt>
              <dd className="text-ink">
                {plugin.apps
                  .filter((a) => a.library_host)
                  .map((a) => `${a.name}: can serve a skill library, reads repository files from ${a.library_host}`)
                  .join("; ")}
              </dd>
            </>
          ) : null}
        </dl>
      </Card>

      {converting ? (
        <div className="space-y-2">
          <Collapsible id="conversions" title="Grants to convert" open={opened.has("conversions")} onToggle={onToggle}>
            <p>{convertLine(impact.grants_to_convert ?? 0)}. The count is advisory; approval recomputes it.</p>
            <ul className="mt-2 list-disc pl-5">
              {impact.by_app
                .filter((a) => (a.grants_to_convert ?? 0) > 0)
                .map((a) => (
                  <li key={a.app_id}>
                    <strong>{a.app_id}</strong>: {a.grants_to_convert} {a.grants_to_convert === 1 ? "grant" : "grants"} in{" "}
                    {a.grant_workspaces ?? 0} {a.grant_workspaces === 1 ? "workspace" : "workspaces"}
                  </li>
                ))}
            </ul>
          </Collapsible>
        </div>
      ) : null}

      {majorImpact ? (
        <div className="space-y-2">
          <Collapsible id="impact" title="Impact on connections" open={opened.has("impact")} onToggle={onToggle}>
            <p>
              {reconnectLine(impact.connections_needing_reauth)} (of {impact.connections_total} live). The count is
              advisory; approval recomputes it.
            </p>
            {impact.by_app.length ? (
              <ul className="mt-2 list-disc pl-5">
                {impact.by_app.map((a) => (
                  <li key={a.app_id}>
                    <strong>{a.app_id}</strong>: {a.needing_reauth} of {a.connections} to reconnect
                  </li>
                ))}
              </ul>
            ) : null}
          </Collapsible>
        </div>
      ) : null}

      <div className="space-y-2">
        <h2 className="font-display text-base font-semibold text-ink">Permissions</h2>
        <Collapsible id="hooks" title="Hooks" open={opened.has("hooks")} onToggle={onToggle}>
          {hooks.length ? (
            <ul className="list-disc pl-5">
              {hooks.map((h) => (
                <li key={h}>{h}</li>
              ))}
            </ul>
          ) : (
            none
          )}
        </Collapsible>
        <Collapsible id="egress" title="Egress per hook" open={opened.has("egress")} onToggle={onToggle}>
          {egress.length ? (
            <ul className="space-y-1">
              {egress.map(([hook, hosts]) => (
                <li key={hook}>
                  <strong>{hook}</strong>: {hosts.map(hostText).join(", ") || "no hosts"}
                </li>
              ))}
            </ul>
          ) : (
            none
          )}
        </Collapsible>
        <Collapsible id="context" title="Context variables" open={opened.has("context")} onToggle={onToggle}>
          {context.length ? (
            <ul className="list-disc pl-5">
              {context.map((c) => (
                <li key={c}>{c}</li>
              ))}
            </ul>
          ) : (
            none
          )}
        </Collapsible>
        <Collapsible id="claims" title="Host claims" open={opened.has("claims")} onToggle={onToggle}>
          {plugin.host_claims.length ? (
            <ul className="list-disc pl-5">
              {plugin.host_claims.map((c) => (
                <li key={c.claim_key}>
                  {hostText(c.host)}
                  {c.path_prefix ?? ""} ({c.app_id})
                </li>
              ))}
            </ul>
          ) : (
            none
          )}
        </Collapsible>
      </div>
      </TechnicalDetails>

      {hasAgentContent ? (
        <div className="scroll-mt-4 space-y-2" id={AGENT_CONTENT_ID}>
          <h2 className="font-display text-base font-semibold text-ink">For agents</h2>
          <Collapsible id="agents" title="What agents get" open={opened.has("agents")} onToggle={onToggle}>
            <AgentContentSection plugin={plugin} />
          </Collapsible>
        </div>
      ) : null}

      <div className="flex flex-wrap gap-2">
        <Button variant="danger" disabled={uninstall.isPending} onClick={() => doUninstall(false)}>
          Uninstall
        </Button>
      </div>
      {actionError ? (
        <Notice tone="danger" role="alert">
          {actionError instanceof ApiError && actionError.code === "claim_conflict_unresolved"
            ? "Resolve the host claim conflicts first."
            : errorMessage(actionError)}
          {actionError instanceof ApiError && actionError.code === "claim_conflict_unresolved" ? (
            <>
              {" "}
              <Link href={adminRoutes.advanced("host-conflicts")} className="font-medium underline">
                Host conflicts
              </Link>
            </>
          ) : null}
        </Notice>
      ) : null}
      {act.isSuccess && (act.data?.connections_reauth ?? 0) > 0 ? (
        <Notice tone="accent" role="status">
          Approved. {reconnectLine(act.data.connections_reauth)}: their owners see a Reconnect action on the connections page.
        </Notice>
      ) : null}
      <ErrorNotice error={uninstallErr} />

      <Dialog open={rejecting} onOpenChange={setRejecting}>
        <DialogContent title="Reject plugin" description="Optionally tell others why.">
          <form
            className="space-y-3"
            onSubmit={(e) => {
              e.preventDefault();
              act.mutate({ action: "reject", reason: reason.trim() }, { onSuccess: () => setRejecting(false) });
            }}
          >
            <Field id="reject-reason" label="Reason">
              <input
                id="reject-reason"
                className={inputClass}
                value={reason}
                onChange={(e) => setReason(e.target.value)}
              />
            </Field>
            <div className="flex justify-end">
              <Button type="submit" variant="danger" disabled={act.isPending}>
                Confirm reject
              </Button>
            </div>
          </form>
        </DialogContent>
      </Dialog>

      <Dialog open={liveCount !== null} onOpenChange={(o) => !o && setLiveCount(null)}>
        <DialogContent
          title="Plugin has live connections"
          description={`${liveCount ?? 0} connection(s) use this plugin. Uninstalling will mark them orphaned.`}
        >
          <div className="flex flex-wrap justify-end gap-2">
            <Button variant="outline" onClick={() => setLiveCount(null)}>
              Cancel
            </Button>
            <Button variant="danger" disabled={uninstall.isPending} onClick={() => doUninstall(true)}>
              Uninstall anyway
            </Button>
          </div>
        </DialogContent>
      </Dialog>
    </div>
  );
}

/**
 * (FIX-201, D-438, C-1120) `/admin/apps/packages/<package id>`: an app's name links by package id (stable across
 * upgrades). The API's `{id}` is a version's UUID, so resolve the package id to its active version (else the newest)
 * and replace the address, so Back and the page are as when opened from the package list.
 */
function ResolvePackage({ packageId }: { packageId: string }) {
  const router = useRouter();
  const q = usePluginVersions(packageId);
  const items = q.data?.items;
  const target = items ? (items.find((v) => v.status === "active") ?? items[0]) : undefined;
  const targetId = target?.id;
  useEffect(() => {
    if (targetId) router.replace(adminRoutes.package(targetId));
  }, [targetId, router]);
  if (q.isError) return <ErrorState error={q.error} onRetry={() => q.refetch()} />;
  if (items && items.length === 0) {
    return (
      <EmptyState title={`No app package called ${packageId} is installed.`}>
        <Link className="text-link underline" href={adminRoutes.apps("apps")}>
          Back to Administration › Apps
        </Link>
      </EmptyState>
    );
  }
  return <Loading />;
}

export function PluginDetailView({ id }: { id: string }) {
  if (!isVersionId(id)) return <ResolvePackage packageId={id} />;
  return <PluginVersionView id={id} />;
}

function PluginVersionView({ id }: { id: string }) {
  const q = usePlugin(id);
  if (q.isPending) return <Loading />;
  if (q.isError) return <ErrorState error={q.error} onRetry={() => q.refetch()} />;
  return <PluginReview key={`${q.data.id}`} plugin={q.data} />;
}
