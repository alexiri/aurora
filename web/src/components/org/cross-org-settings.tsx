"use client";

import { useEffect, useState, type FormEvent } from "react";

import { EmptyState, ErrorState, Loading } from "@/components/states";
import { Badge } from "@/components/ui/badge";
import { CheckList } from "@/components/ui/check-list";
import { ChoiceCards } from "@/components/ui/choice-cards";
import { ConfirmDialog } from "@/components/ui/confirm-dialog";
import { Form } from "@/components/ui/form";
import { PlugIcon } from "@/components/ui/icons";
import { LoadMore } from "@/components/ui/load-more";
import { MoreNotShown } from "@/components/ui/more-not-shown";
import { ErrorNotice, Notice } from "@/components/ui/notice";
import { ResponsiveTable } from "@/components/ui/responsive-table";
import { SaveBar, useSaveBar } from "@/components/ui/save-bar";
import { Section } from "@/components/ui/section";
import { SwitchField } from "@/components/ui/switch";
import { When } from "@/components/ui/when";
import {
  ORG_LINKS_MAX,
  PARTNERS_MAX,
  crossOrgSettings,
  useOrgAgentLinks,
  usePartnerOrganizations,
  type CrossOrgLink,
  type CrossOrgPatch,
  type CrossOrgSettings,
} from "@/lib/api/cross-org";
import { errorMessage } from "@/lib/api/errors";
import { usePatchOrg } from "@/lib/api/org";
import type { Org } from "@/lib/api/queries";
import { personName } from "@/lib/workspace-name";

const SEARCH_AFTER_MS = 300;

export const ALLOW_LABEL = "Allow agent links with other organizations";
export const GATE_LABEL = "Only take tasks from organizations whose AI model rules are at least as strict as ours";
const GATE_HELP =
  "On by default. The other organization may permit only AI endpoints, and kinds of key, that this one permits too. A link that breaks this is refused, or paused until it holds again.";

function scopeWords(partners: string[] | null | undefined): string {
  if (partners === null || partners === undefined) return "any organization that also allows it";
  if (partners.length === 0) return "no organization yet (none is named)";
  return partners.length === 1 ? "the organization you named" : `the ${partners.length} organizations you named`;
}

function useDebounced(value: string, ms: number): string {
  const [out, setOut] = useState(value);
  useEffect(() => {
    const t = setTimeout(() => setOut(value), ms);
    return () => clearTimeout(t);
  }, [value, ms]);
  return out;
}

/**
 * The rows of the partner list. An id with no name in `names` belongs to an organization that no longer exists (the API
 * names every stored partner that does). Names aren't unique, so organizations of one name also show their id.
 */
function partnerOptions(ids: string[], names: Map<string, string>) {
  const times = new Map<string, number>();
  for (const id of ids) {
    const n = names.get(id);
    if (n !== undefined) times.set(n, (times.get(n) ?? 0) + 1);
  }
  return ids
    .map((id) => {
      const n = names.get(id);
      if (n === undefined) return { value: id, label: `A removed organization (${id})` };
      return { value: id, label: (times.get(n) ?? 0) > 1 ? `${n} (${id})` : n };
    })
    .sort((a, b) => a.label.localeCompare(b.label));
}

/**
 * (C-1255, D-552) The partner list: every other organization, searched by name on the server. The chosen ones head the
 * unsearched list, whichever page their names are on.
 */
function PartnerPicker({ orgId, stored, chosen, onChange }: { orgId: string; stored: string[]; chosen: string[]; onChange: (ids: string[]) => void }) {
  const [query, setQuery] = useState("");
  const typed = query.trim();
  const term = useDebounced(typed, SEARCH_AFTER_MS);
  const all = usePartnerOrganizations(orgId, "");
  const searched = usePartnerOrganizations(orgId, term, term !== "");
  // The names of organizations chosen here, so one found by a search keeps its name when the search is cleared.
  const [picked, setPicked] = useState<Record<string, string>>({});

  if (all.isPending) return <Loading />;
  if (!all.data) return <ErrorState error={all.error} onRetry={() => void all.refetch()} />;

  const list = term ? searched : all;
  const found = list.data?.pages.flatMap((p) => p.items ?? []) ?? [];
  const names = new Map<string, string>(Object.entries(picked));
  for (const o of [...found, ...all.data.pages.flatMap((p) => [...(p.items ?? []), ...(p.partners ?? [])])]) names.set(o.id, o.name);
  const ids = term ? found.map((o) => o.id) : [...new Set([...stored, ...chosen, ...found.map((o) => o.id)])];
  const options = partnerOptions(ids, names);
  const answered = typed === term && !list.isPlaceholderData && list.isSuccess;

  return (
    <div className="min-w-0 space-y-3">
      <CheckList
        id="xorg-partners"
        searchLabel="Search organizations"
        search={{ query, onChange: setQuery }}
        options={options}
        value={chosen}
        max={PARTNERS_MAX}
        onChange={(v) => {
          setPicked((known) => ({ ...known, ...Object.fromEntries(v.flatMap((id) => (names.has(id) ? [[id, names.get(id)!]] : []))) }));
          onChange(v);
        }}
        status={`${chosen.length} of ${PARTNERS_MAX} chosen`}
        emptyText="There is no other organization."
        noMatchText={answered ? "No organization matches." : ""}
      />
      <ErrorNotice error={list.error} />
      <LoadMore query={list} label="Load more organizations" />
    </div>
  );
}

/** Which organizations: any that also allows it, or named ones. Saved with the bar. */
function PartnersForm({ org, settings }: { org: Org; settings: CrossOrgSettings }) {
  const patch = usePatchOrg(org.id);
  const bar = useSaveBar();
  const saved = settings.partners ?? null;
  const [named, setNamed] = useState(saved !== null);
  const [chosen, setChosen] = useState<string[]>(saved ?? []);
  const [base, setBase] = useState<string[] | null>(saved);
  const [confirming, setConfirming] = useState(false);
  const next = named ? [...chosen].sort() : null;
  const dirty = JSON.stringify(next) !== JSON.stringify(base === null ? null : [...base].sort());
  // More organizations than before may link: that widens trust and is confirmed while links are allowed.
  const widens = base !== null && (next === null || next.some((id) => !base.includes(id)));

  const save = () => {
    patch.mutate(
      { settings: { agent_links_cross_org: { partners: next } } },
      {
        onSuccess: () => {
          setBase(next);
          setConfirming(false);
          bar.flash();
        },
        onError: () => setConfirming(false),
      },
    );
  };
  const submit = (e: FormEvent) => {
    e.preventDefault();
    bar.clear();
    if (settings.enabled && widens) setConfirming(true);
    else save();
  };

  return (
    <Form onSubmit={submit} noValidate>
      <fieldset disabled={patch.isPending} className="min-w-0 space-y-4">
        <ChoiceCards<"any" | "named">
          legend="Which organizations?"
          value={named ? "named" : "any"}
          onChange={(v) => {
            bar.clear();
            setNamed(v === "named");
          }}
          options={[
            { value: "any", label: "Any organization that also allows it", description: "Every organization that has links switched on and doesn't leave this one out." },
            { value: "named", label: "Only organizations I name", description: "A link needs the other organization to be on this list. Taking one off ends its open tasks and pauses its links." },
          ]}
        />
        {named ? (
          <>
            <PartnerPicker
              orgId={org.id}
              stored={base ?? []}
              chosen={chosen}
              onChange={(v) => {
                bar.clear();
                setChosen(v);
              }}
            />
            {chosen.length === 0 ? (
              <Notice role="status">No organization is named, so no link with another organization can be made.</Notice>
            ) : null}
          </>
        ) : null}
      </fieldset>
      <SaveBar
        dirty={dirty}
        saving={patch.isPending}
        saved={bar.saved}
        error={patch.error ? errorMessage(patch.error) : undefined}
        onDiscard={() => {
          setNamed(base !== null);
          setChosen(base ?? []);
          patch.reset();
        }}
      />
      <ConfirmDialog
        open={confirming}
        onOpenChange={setConfirming}
        title="Allow more organizations?"
        description={`People who use workspaces on both sides will be able to link agents here with agents of ${scopeWords(next)}, once that organization allows it too.`}
        confirmLabel="Save and allow"
        busy={patch.isPending}
        onConfirm={save}
      />
    </Form>
  );
}

type Asking = "allow" | "stop" | "loosen" | null;

/** (P6-XORG-2, D-543) The organization's rules for agent links with other organizations: owners and admins. */
export function CrossOrgRules({ org }: { org: Org }) {
  const patch = usePatchOrg(org.id);
  const settings = crossOrgSettings(org);
  const [asking, setAsking] = useState<Asking>(null);
  const send = (body: CrossOrgPatch) =>
    patch.mutate({ settings: { agent_links_cross_org: body } }, { onSettled: () => setAsking(null) });

  return (
    <Section
      id="xorg-rules"
      title="Agent links with other organizations"
      description="An agent here can hand tasks to an agent of another organization, or take them, only when both organizations allow it."
      card
    >
      <div className="space-y-5">
        <div className="space-y-2 text-sm text-ink-2">
          <p>
            Whoever links two agents needs access of their own to both agents&apos; workspaces; an organization role doesn&apos;t count. Each
            organization&apos;s rules apply to its own side.
          </p>
          <p>
            <span className="font-medium text-ink">What is shared:</span> a task&apos;s text, the messages inside the task and its one report;
            while a task waits for an approval, the person who asked also sees which agent wants to do what. Nothing else: no conversations,
            files, tools, credentials or memory.
          </p>
          <p>
            <span className="font-medium text-ink">What the other organization&apos;s owners and admins see:</span> the agents&apos; names, this
            organization&apos;s name, the direction, the state and who linked them. Never the task text. Both audit logs record each link and task.
          </p>
        </div>
        <SwitchField
          id="xorg-enabled"
          label={ALLOW_LABEL}
          hint={settings.enabled ? "On. Switching it off ends open tasks and pauses the links." : "Off. No agent here can be linked with another organization."}
          checked={settings.enabled}
          disabled={patch.isPending}
          onChange={(v) => setAsking(v ? "allow" : "stop")}
        />
        <PartnersForm org={org} settings={settings} />
        <SwitchField
          id="xorg-gate"
          label={GATE_LABEL}
          hint={GATE_HELP}
          checked={settings.governance_gate}
          disabled={patch.isPending}
          onChange={(v) => {
            if (v) send({ governance_gate: true });
            else setAsking("loosen");
          }}
        />
        <ErrorNotice error={patch.error} />
      </div>
      <ConfirmDialog
        open={asking === "allow"}
        onOpenChange={(o) => !o && setAsking(null)}
        title={`${ALLOW_LABEL}?`}
        description={`People who use workspaces on both sides will be able to link agents here with agents of ${scopeWords(settings.partners)}. Linked agents hand each other tasks without a person carrying the text across: a task, its messages and its report reach the other organization and its AI models.`}
        confirmLabel="Allow links"
        busy={patch.isPending}
        onConfirm={() => send({ enabled: true })}
      />
      <ConfirmDialog
        open={asking === "stop"}
        onOpenChange={(o) => !o && setAsking(null)}
        title="Stop agent links with other organizations?"
        description="Open tasks with other organizations end now and new ones are refused. The links are kept and read as paused until links are allowed again."
        confirmLabel="Stop links"
        danger
        busy={patch.isPending}
        onConfirm={() => send({ enabled: false })}
      />
      <ConfirmDialog
        open={asking === "loosen"}
        onOpenChange={(o) => !o && setAsking(null)}
        title="Take tasks from organizations with looser AI model rules?"
        description="Agents of an organization that permits AI endpoints or kinds of key that this one doesn't could then hand tasks to agents here, and get their reports."
        confirmLabel="Turn the rule off"
        danger
        busy={patch.isPending}
        onConfirm={() => send({ governance_gate: false })}
      />
    </Section>
  );
}

function directionWords(l: CrossOrgLink): string {
  if (l.direction === "outgoing") return `${l.agent.name} hands tasks to ${l.other_agent.name}`;
  if (l.direction === "incoming") return `${l.other_agent.name} hands tasks to ${l.agent.name}`;
  return "Both ways";
}

function linkedBy(l: CrossOrgLink): string {
  if (l.created_by.kind !== "person") return "An agent";
  return l.created_by.display_name ? personName(l.created_by.display_name) : "Someone who has left";
}

function AgentName({ name, handle }: { name: string; handle: string }) {
  return (
    <span className="block min-w-0 break-words">
      <span className="font-medium text-ink">{name}</span> <span className="text-xs text-muted">@{handle}</span>
    </span>
  );
}

/** (P6-XORG-2, C-1251) The links between this organization's agents and other organizations': names and state, no conversations. */
export function CrossOrgLinks({ org }: { org: Org }) {
  const q = useOrgAgentLinks(org.id);
  return (
    <Section
      id="xorg-links"
      title="Links of this organization's agents"
      description="Every link between an agent here and an agent of another organization. Names and state only; the conversations stay with the people who use the workspaces."
    >
      {q.isPending ? (
        <Loading />
      ) : q.isError ? (
        <ErrorState error={q.error} onRetry={() => void q.refetch()} />
      ) : q.data.items.length === 0 ? (
        <EmptyState title="No agent here is linked with another organization" icon={<PlugIcon />}>
          Links appear here when someone links an agent of this organization with an agent of another.
        </EmptyState>
      ) : (
        <>
          <ResponsiveTable<CrossOrgLink>
            caption="Links with other organizations"
            fit
            rows={q.data.items}
            rowKey={(l) => l.id}
            title={{ header: "Agent", cell: (l) => <AgentName name={l.agent.name} handle={l.agent.handle} /> }}
            columns={[
              { key: "org", header: "Other organization", cell: (l) => l.other_organization_name },
              { key: "agent", header: "Other agent", cell: (l) => <AgentName name={l.other_agent.name} handle={l.other_agent.handle} /> },
              { key: "direction", header: "Direction", cell: directionWords },
              {
                key: "state",
                header: "State",
                cell: (l) => (
                  <div className="space-y-1">
                    <Badge tone={l.state === "paused" ? "neutral" : "accent"}>{l.state === "paused" ? "Paused" : "Active"}</Badge>
                    {l.paused ? <p className="text-xs text-ink-2">{l.paused.line}</p> : null}
                  </div>
                ),
              },
              {
                key: "by",
                header: "Linked by",
                cell: (l) => (
                  <span>
                    {linkedBy(l)} · <When value={l.created_at} />
                  </span>
                ),
              },
            ]}
          />
          {q.data.items.length >= ORG_LINKS_MAX ? <MoreNotShown what="links" /> : null}
        </>
      )}
    </Section>
  );
}

/** Settings › Agent links of an organization. */
export function CrossOrgSettingsTab({ org }: { org: Org }) {
  return (
    <div className="space-y-8">
      <div className="max-w-page-narrow">
        <CrossOrgRules org={org} />
      </div>
      <CrossOrgLinks org={org} />
    </div>
  );
}
