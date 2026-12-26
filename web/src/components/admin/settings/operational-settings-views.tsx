"use client";

import Link from "next/link";
import { useState, type ReactNode } from "react";

import { useAppInstances } from "@/lib/api/apps";
import { formatExact } from "@/lib/format-date";
import { adminRoutes } from "@/lib/routes";

import { harnessChoices, harnessControls, harnessName, useMovedDefault } from "@/components/admin/settings/harness-controls";
import {
  SettingsSectionForm,
  SettingsStackForm,
  type SettingControlCtx,
  type SettingsGroup,
} from "@/components/admin/settings/settings-section-form";
import { SavedFiles } from "@/components/admin/settings/saved-files";
import { ErrorState, Loading } from "@/components/states";
import { LockPill } from "@/components/ui/lock-pill";
import { Button } from "@/components/ui/button";
import { Td, Th } from "@/components/ui/data-table";
import { inputClass } from "@/components/ui/field";
import { Notice } from "@/components/ui/notice";
import { PageHeader } from "@/components/ui/page-header";
import { SettingField, SettingsCard, settingControlId } from "@/components/ui/setting-field";
import { Unavailable } from "@/components/ui/unavailable";
import { useSettingsSection, useSettingsSections, type SettingsSection } from "@/lib/api/settings";
import { personName } from "@/lib/workspace-name";

/*
 * The operational Admin › Settings pages (SET-5, C-782): agents & sandboxes, approvals, retention, skill
 * libraries, directory sync, previews, terminal and limits. Each page is self-contained — it fetches its own
 * section and renders its own header — so it can stand alone or be embedded in a topic page later. There is no
 * sidebar link per section: they are reached from the Settings index.
 */

function when(iso: string | null | undefined): string {
  return iso ? formatExact(iso) : "never";
}

export interface OperationalPage {
  groups: SettingsGroup[];
}

export const AGENTS_PAGE: OperationalPage = {
  groups: [
    {
      title: "Defaults for new agents",
      description: "What a workspace or agent created from now on starts with. Existing ones keep what they have.",
      keys: ["agents.default_name", "agents.default_brief", "hosted.default_timezone"],
    },
    {
      title: "Hosted agents",
      description:
        "Hosted agents run in sandboxes on the runners. Only programs a registered runner offers can be ticked.",
      keys: ["hosted.enabled", "hosted.default_harness", "hosted.enabled_harnesses", "hosted.model_translation", "hosted.warm_on_intent"],
    },
    {
      title: "Deadlines",
      description:
        "How long a sandbox may idle, stay awake for background work, or spend on one turn. A change applies to turns and starts begun afterwards.",
      keys: [
        "hosted.idle_stop_secs",
        "hosted.background_cap_secs",
        "hosted.turn_ceiling_secs",
        "hosted.turn_stall_secs",
        "hosted.sandbox_ready_timeout_secs",
      ],
    },
  ],
};

/** (FIX-375, D-596) The unused-computers setting sits beside the totals it governs: Health & runners › Computers. */
export const UNUSED_COMPUTERS_PAGE: OperationalPage = {
  groups: [
    {
      title: "Unused computers",
      description:
        "When an agent's computer hasn't started for this many days, its files are removed. People responsible for the agent are told 7 days and 1 day ahead and can keep them. Memories, skills, instructions and conversations stay. Organization owners see their own agents' computers under their organization's Agents › Computers.",
      keys: ["hosted.home_idle_retention_days"],
    },
  ],
};

export const APPROVALS_PAGE: OperationalPage = {
  groups: [
    {
      title: "Approvals",
      description:
        "How long a held request waits for a decision. The gateway and the API read these for every hold recorded from now on.",
      keys: ["approvals.timeout_secs", "approvals.max_timeout_secs", "approvals.email_notifications"],
    },
  ],
};

export const RETENTION_PAGE: OperationalPage = {
  groups: [
    {
      title: "Logs and conversations",
      description:
        "Lowering a ceiling clamps every organization above it, from the next daily sweep. Their stored values stay and apply again if the ceiling is raised.",
      keys: ["retention.request_log_days", "retention.conversation_days_max"],
    },
    {
      title: "Attachments",
      description: "Uploaded files: the default quota of an organization that set none, and the ceilings above which none may go.",
      keys: ["attachments.default_org_quota_mib", "attachments.org_quota_mib_max", "attachments.days_max"],
    },
  ],
};

export const SKILLS_PAGE: OperationalPage = {
  groups: [
    {
      title: "Library settings",
      description: "Whether skill libraries are on, how often Aurora reads them and how much a library skill may hold.",
      keys: ["skills.library.enabled", "skills.library.refresh_interval_secs", "skills.library.bytes_per_agent"],
    },
  ],
};

export const SCIM_PAGE: OperationalPage = {
  groups: [
    {
      title: "Directory sync (SCIM)",
      description: "Provisioning of users and groups from an organization's identity provider.",
      keys: ["scim.enabled", "scim.allowed_email_domains", "scim.rate_per_minute", "scim.token_max_days"],
    },
  ],
};

export const PREVIEWS_PAGE: OperationalPage = {
  groups: [
    {
      title: "Port previews",
      description: "Limits for shared previews of ports in sandboxes. Read each time a preview is used.",
      keys: [
        "previews.session_ttl_secs",
        "previews.session_idle_secs",
        "previews.awake_cap_secs",
        "previews.shares_per_agent",
        "previews.shares_per_org",
        "previews.bytes_per_share_day",
      ],
    },
  ],
};

export const TERMINAL_PAGE: OperationalPage = {
  groups: [
    {
      title: "Web terminal",
      description:
        "An interactive shell in a sandbox from the dashboard. Turning it off closes new sessions at once; open ones end at their next wake check.",
      keys: ["terminal.enabled", "terminal.awake_cap_secs", "terminal.wake_window_secs", "terminal.wake_wait_secs"],
    },
  ],
};

export const LIMITS_PAGE: OperationalPage = {
  groups: [
    {
      title: "API rate limits",
      description:
        "Token buckets of the management API. A change applies from the next request; nobody's remaining budget is reset.",
      keys: ["ratelimit.api.multiplier", "ratelimit.api.org_per_minute", "ratelimit.api.classes"],
    },
    {
      title: "Gateway",
      description: "Where agents may connect and how much of a request the gateway reads. Applies to requests begun afterwards.",
      keys: ["gateway.allowed_private", "gateway.condition_body_bytes", "gateway.upstream_header_timeout_secs"],
    },
  ],
};

/** The shared page: header, optional notices, the form, optional content beneath. */
function OperationalView({
  sectionId,
  page,
  notice,
  unavailable,
  controls,
  below,
  bare = false,
}: {
  sectionId: string;
  page: OperationalPage;
  notice?: (s: SettingsSection) => ReactNode;
  /** A card when the deployment lacks the feature: it replaces the form (the settings cannot take effect). */
  unavailable?: (s: SettingsSection) => ReactNode;
  controls?:
    | Record<string, (ctx: SettingControlCtx) => ReactNode>
    | ((s: SettingsSection) => Record<string, (ctx: SettingControlCtx) => ReactNode>);
  below?: (s: SettingsSection) => ReactNode;
  /** Part of a topic page's tab (P5-IA-3): no page header of its own, only the titled groups. */
  bare?: boolean;
}) {
  const q = useSettingsSection(sectionId);
  if (q.isPending) return <Loading />;
  if (q.isError) return <ErrorState error={q.error} onRetry={() => q.refetch()} />;
  const section = q.data;
  const missing = unavailable ? unavailable(section) : null;
  return (
    <div className="space-y-6">
      {bare ? null : (
        <PageHeader
          breadcrumb={[{ label: "Settings", href: "/admin/settings" }, { label: section.title }]}
          title={section.title}
          description={`${section.description} Last change: ${section.updated_by ? `${personName(section.updated_by.display_name)}, ` : ""}${when(section.updated_at)}.`}
        />
      )}
      {notice ? notice(section) : null}
      {missing ?? (
        <SettingsSectionForm
          key={section.generation}
          section={section}
          groups={page.groups}
          controls={typeof controls === "function" ? controls(section) : controls}
          onReload={() => void q.refetch()}
        />
      )}
      {missing ? null : below ? below(section) : null}
    </div>
  );
}

/**
 * Several sections as one run of titled groups with one Save (P5-IA-3): the page loads each section, and
 * `SettingsStackForm` keeps a draft per section and writes the changed ones from a single Save.
 */
function OperationalStack({
  parts,
  above,
}: {
  /** Shown before the settings, whatever they do (and while they load). */
  above?: ReactNode;
  parts: {
    sectionId: string;
    page: OperationalPage;
    notice?: (s: SettingsSection) => ReactNode;
    unavailable?: (s: SettingsSection) => ReactNode;
    controls?: (s: SettingsSection) => Record<string, (ctx: SettingControlCtx) => ReactNode>;
    below?: (s: SettingsSection) => ReactNode;
  }[];
}) {
  const qs = useSettingsSections(parts.map((p) => p.sectionId));
  const failed = qs.find((q) => q.isError);
  if (failed?.isError) return <ErrorState error={failed.error} onRetry={() => void Promise.all(qs.map((q) => q.refetch()))} />;
  const sections = qs.map((q) => q.data);
  if (sections.some((s) => !s))
    return (
      <div className="space-y-6">
        {above}
        <Loading />
      </div>
    );
  // A part whose feature is missing shows its card and no form; the other parts keep their one Save.
  const missing = parts.map((p, i) => p.unavailable?.(sections[i] as SettingsSection) ?? null);
  const shown = parts.flatMap((p, i) => (missing[i] ? [] : [{ p, s: sections[i] as SettingsSection }]));
  return (
    <div className="space-y-6">
      {above}
      {missing.map((m, i) => (m ? <div key={parts[i]!.sectionId}>{m}</div> : null))}
      {shown.length > 0 ? (
        <SettingsStackForm
          parts={shown.map(({ p, s }) => ({ section: s, groups: p.page.groups, controls: p.controls?.(s), above: p.notice?.(s), below: p.below?.(s) }))}
          onReload={() => void Promise.all(qs.map((q) => q.refetch()))}
        />
      ) : null}
    </div>
  );
}

interface RunnerRow {
  id: string;
  name: string;
  sandbox_memory_mib: number | null;
  sandbox_cpus: number | null;
  sandbox_pids: number | null;
  home_gib: number | null;
  max_sandboxes: number | null;
  harnesses: string[] | null;
}

function runnersOf(section: SettingsSection): RunnerRow[] {
  const extra = section.extra as { runners?: RunnerRow[] } | null | undefined;
  return extra?.runners ?? [];
}

function cell(v: number | null | undefined): string {
  return v === null || v === undefined ? "—" : String(v);
}

/** The runners' sizes and limits, read-only (D-235(a)): they stay in Helm. */
export function RunnersTable({ section }: { section: SettingsSection }) {
  const runners = runnersOf(section);
  const choices = harnessChoices(section.fields);
  return (
    <SettingsCard
      title="Runners and sandbox sizes"
      description={
        <>
          Reported by each registered runner. Set in Helm: <code className="font-mono">runner.sandbox_cpus</code>,{" "}
          <code className="font-mono">runner.sandbox_memory_mib</code>, <code className="font-mono">runner.sandbox_pids</code>,{" "}
          <code className="font-mono">runner.max_sandboxes</code>.
        </>
      }
    >
      {runners.length === 0 ? (
        <p className="py-4 text-sm text-ink-2">No runner has registered yet.</p>
      ) : (
        // (P5-POLISH-10, E7) The table spans the card edge to edge; it scrolls inside itself only when a column would not fit.
        <div role="region" aria-label="Runners and sandbox sizes" tabIndex={0} className="-mx-4 overflow-x-auto sm:-mx-5">
        <table className="w-full min-w-max text-left text-sm text-ink">
          <caption className="sr-only">Runners and sandbox sizes</caption>
          <thead>
            <tr>
              <Th>Runner</Th>
              <Th>Memory (MiB)</Th>
              <Th>CPUs</Th>
              <Th>Processes</Th>
              <Th>Home (GiB)</Th>
              <Th>Max sandboxes</Th>
              <Th>Harnesses</Th>
            </tr>
          </thead>
          <tbody>
            {runners.map((r) => (
              <tr key={r.id}>
                <Td className="font-medium">{r.name}</Td>
                <Td>{cell(r.sandbox_memory_mib)}</Td>
                <Td>{cell(r.sandbox_cpus)}</Td>
                <Td>{cell(r.sandbox_pids)}</Td>
                <Td>{cell(r.home_gib)}</Td>
                <Td>{cell(r.max_sandboxes)}</Td>
                <Td>{(r.harnesses ?? []).map((h) => harnessName(choices, h)).join(", ") || "—"}</Td>
              </tr>
            ))}
          </tbody>
        </table>
        </div>
      )}
    </SettingsCard>
  );
}

/** Admin › Settings › Agents & sandboxes (SET-5). */
export function AgentsSettingsView() {
  const [moved, setMoved] = useMovedDefault();
  return (
    <OperationalView
      sectionId="agents"
      page={AGENTS_PAGE}
      controls={(s) => harnessControls(s, moved, setMoved)}
      below={(s) => <RunnersTable section={s} />}
    />
  );
}

/** Admin › Settings › Approvals (SET-5). */
export function ApprovalsSettingsView() {
  return <OperationalView sectionId="approvals" page={APPROVALS_PAGE} />;
}

/** Administration › What agents may do › Defaults (C-967): the agents and approvals sections as one run of titled groups. */
export function AgentsDefaultsView() {
  const [moved, setMoved] = useMovedDefault();
  return (
    <OperationalStack
      parts={[
        {
          sectionId: "agents",
          page: AGENTS_PAGE,
          controls: (s) => harnessControls(s, moved, setMoved),
          below: (s) => <RunnersTable section={s} />,
        },
        { sectionId: "approvals", page: APPROVALS_PAGE },
      ]}
    />
  );
}

/** Admin › Settings › Retention (SET-5). */
export function RetentionSettingsView() {
  return <OperationalView sectionId="retention" page={RETENTION_PAGE} />;
}

/** Admin › Settings › Skill libraries (SET-5). */
export function SkillsSettingsView({ bare = false }: { bare?: boolean }) {
  return <OperationalView bare={bare} sectionId="skills" page={SKILLS_PAGE} />;
}

/** Admin › Settings › Previews (SET-5). */
export function PreviewsSettingsView({ bare = false }: { bare?: boolean }) {
  return (
    <OperationalView
      bare={bare}
      sectionId="previews"
      page={PREVIEWS_PAGE}
      notice={() => previewsNotice(bare)}
    />
  );
}

function previewsNotice(bare: boolean): ReactNode {
  return (
    <Notice tone="neutral" role="status">
      Whether previews are on and their domain are set in Helm (<code className="font-mono">relay.enabled</code>,{" "}
      <code className="font-mono">relay.domain</code>); {bare ? "these are" : "this page sets"} their limits.
    </Notice>
  );
}

function availableOf(section: SettingsSection): boolean {
  return (section.extra as { available?: boolean } | null | undefined)?.available === true;
}

/** (P5-POLISH-2, D-392) One card instead of a notice over a disabled form: the settings render only when they can take effect. */
function terminalUnavailable(s: SettingsSection): ReactNode {
  return availableOf(s) ? null : (
    <Unavailable
      title="The web terminal isn't available on this Aurora"
      fixer="An operator installs it."
      guide={<>Guide: “Terminal”. Set <code className="font-mono">terminal.enabled: true</code> in your Helm values.</>}>
      This deployment does not provide the terminal&apos;s wiring (the runner&apos;s stream listener and the network flows to it).
    </Unavailable>
  );
}

/** Admin › Settings › Directory sync (SET-5). */
export function ScimSettingsView() {
  return (
    <OperationalView
      sectionId="scim"
      page={SCIM_PAGE}
      unavailable={(s) =>
        availableOf(s) ? null : (
          <Unavailable
            title="Directory sync isn't available on this Aurora"
            fixer="An operator installs it."
            guide={<>Guide: “Directory sync”. Set <code className="font-mono">scim.enabled: true</code> in your Helm values.</>}>
            This deployment does not route <code className="font-mono">/scim/v2</code> to Aurora.
          </Unavailable>
        )
      }
    />
  );
}

/** Admin › Settings › Terminal (SET-5). */
export function TerminalSettingsView({ bare = false }: { bare?: boolean }) {
  return (
    <OperationalView
      bare={bare}
      sectionId="terminal"
      page={TERMINAL_PAGE}
      unavailable={terminalUnavailable}
    />
  );
}

/** Administration › Health & runners › Computers (C-967): the terminal and the previews as one run of titled groups, one Save. */
export function ComputersView() {
  return (
    <OperationalStack
      above={<SavedFiles />}
      parts={[
        { sectionId: "agents", page: UNUSED_COMPUTERS_PAGE },
        { sectionId: "terminal", page: TERMINAL_PAGE, unavailable: terminalUnavailable },
        { sectionId: "previews", page: PREVIEWS_PAGE, notice: () => previewsNotice(true) },
      ]}
    />
  );
}

/**
 * (FIX-290, D-511) The private hosts an administrator's own self-hosted app registrations open, each for that app
 * only. Read-only: they follow the registrations, and are not entries of the allowed-private list above.
 */
function SelfHostedAppHosts() {
  const q = useAppInstances({ kind: "instance" });
  const hosts = (q.data?.items ?? []).filter((i) => !i.org_id && !i.builtin && i.status === "active");
  return (
    <SettingsCard
      title="Private hosts opened by self-hosted apps"
      description="A server you register for all organizations may be on a private address. Only that app can reach it, with an account connected to it, over HTTPS on port 443. Your network rules still apply."
    >
      {q.isPending ? (
        <Loading />
      ) : q.isError ? (
        <ErrorState error={q.error} onRetry={() => void q.refetch()} />
      ) : (
        <>
          {hosts.length === 0 ? (
            <p className="py-4 text-sm text-ink-2">None. Registering a server for all organizations adds its host here.</p>
          ) : (
            hosts.map((i) => (
              <div key={i.id} className="flex min-w-0 flex-wrap items-baseline justify-between gap-x-4 gap-y-1 py-3">
                <code className="min-w-0 break-all font-mono text-sm text-ink">{i.host}</code>
                <span className="min-w-0 break-words text-sm text-ink-2">Allowed for {i.label} only</span>
              </div>
            ))
          )}
          <p className="py-3 text-sm text-ink-2">
            {q.data.next_cursor ? "More servers are registered. " : "Add or remove servers in "}
            <Link href={adminRoutes.selfHosted()} className="text-link underline">
              Self-hosted apps
            </Link>
            .
          </p>
        </>
      )}
    </SettingsCard>
  );
}

/** Admin › Settings › Limits (SET-5): rate limits with the keyed class list, and the gateway's address and size limits. */
export function LimitsSettingsView() {
  return (
    <OperationalView
      sectionId="limits"
      page={LIMITS_PAGE}
      notice={() => (
        // (P5-REFINE-18 admin-14) Neutral text, never a standing red banner: red is for a limit that is being hit.
        <p className="max-w-3xl text-sm text-ink-2">
          Entries in the allowed-private list open an address range to agents, apps and sign-in. Add only ranges you trust.
        </p>
      )}
      controls={{ "ratelimit.api.classes": (ctx) => <RateClassesControl ctx={ctx} /> }}
      below={() => <SelfHostedAppHosts />}
    />
  );
}

/** The rate classes of `05 §Conventions` an override may name. */
export const RATE_CLASSES = ["general", "write", "message", "upload", "simulate", "search", "export", "telemetry"] as const;

interface RateEntry {
  class: string;
  per_minute?: number;
  per_hour?: number;
  burst?: number;
}

/** The keyed list of rate-class overrides (C-782): `{ class, per_minute | per_hour, burst }` per class. */
export function RateClassesControl({ ctx }: { ctx: SettingControlCtx }) {
  const s = ctx.setting;
  const helm = (s.entries ?? []).filter((e) => e.source === "helm");
  const own = ctx.own as unknown as RateEntry[];
  const taken = new Set<string>([...helm.map((e) => e.id), ...own.map((e) => e.class)]);
  const free = RATE_CLASSES.filter((c) => !taken.has(c));
  const [pick, setPick] = useState<string>("");
  const cid = settingControlId(s.key);

  function commit(next: RateEntry[]) {
    if (next.length === 0) ctx.resetValue(s.key);
    else ctx.setValue(s.key, next);
  }
  function patch(i: number, p: Partial<RateEntry>) {
    commit(own.map((e, j) => (j === i ? { ...e, ...p } : e)));
  }
  const num = (v: string): number | undefined => (v === "" ? undefined : Number(v));

  return (
    <SettingField
      id={s.key}
      label="Rate classes"
      hint="Override the limit of one request class. The default of each class is in the API reference; the multiplier above scales it."
      source={own.length > 0 ? "dashboard" : "default"}
      error={ctx.error ?? ctx.entryErrors.find(([, m]) => m)?.[1]}
    >
      <div id={cid} className="space-y-2">
        <ul aria-label="Rate class overrides" className="space-y-2">
          {helm.map((e) => (
            <li key={`h-${e.id}`} className="flex flex-wrap items-center gap-2 rounded-control border border-line p-2 text-sm">
              <span className="font-medium text-ink">{e.id}</span>
              <code className="font-mono text-xs text-ink-2">{JSON.stringify(e.value)}</code>
              <LockPill owner="Set by the installation" />
            </li>
          ))}
          {own.map((e, i) => {
            const unit = e.per_hour !== undefined ? "per_hour" : "per_minute";
            return (
              <li key={e.class} className="flex flex-wrap items-center gap-2 rounded-control border border-line p-2 text-sm">
                <span className="min-w-20 font-medium text-ink">{e.class}</span>
                <input
                  aria-label={`${e.class}: limit`}
                  type="number"
                  min={1}
                  className={`${inputClass} max-w-28`}
                  value={String(e[unit] ?? "")}
                  onChange={(ev) => patch(i, { per_minute: undefined, per_hour: undefined, [unit]: num(ev.target.value) })}
                />
                <select
                  aria-label={`${e.class}: unit`}
                  className={`${inputClass} max-w-32`}
                  value={unit}
                  onChange={(ev) => {
                    const v = e[unit];
                    patch(i, ev.target.value === "per_hour" ? { per_minute: undefined, per_hour: v } : { per_hour: undefined, per_minute: v });
                  }}
                >
                  <option value="per_minute">per minute</option>
                  <option value="per_hour">per hour</option>
                </select>
                <label className="flex items-center gap-1 text-xs text-ink-2">
                  Burst
                  <input
                    aria-label={`${e.class}: burst`}
                    type="number"
                    min={1}
                    className={`${inputClass} max-w-24`}
                    value={String(e.burst ?? "")}
                    onChange={(ev) => patch(i, { burst: num(ev.target.value) })}
                  />
                </label>
                <Button type="button" variant="ghost" size="sm" onClick={() => commit(own.filter((_, j) => j !== i))}>
                  Remove
                </Button>
              </li>
            );
          })}
          {helm.length + own.length === 0 ? <li className="text-sm text-ink-2">No class is overridden.</li> : null}
        </ul>
        {free.length > 0 ? (
          <div className="flex flex-wrap items-center gap-2">
            <select aria-label="Class to override" className={`${inputClass} max-w-40`} value={pick} onChange={(e) => setPick(e.target.value)}>
              <option value="">Choose a class…</option>
              {free.map((c) => (
                <option key={c} value={c}>
                  {c}
                </option>
              ))}
            </select>
            <Button
              type="button"
              variant="outline"
              size="sm"
              disabled={pick === ""}
              onClick={() => {
                commit([...own, { class: pick, per_minute: 60, burst: 10 }]);
                setPick("");
              }}
            >
              Add override
            </Button>
          </div>
        ) : null}
      </div>
    </SettingField>
  );
}
