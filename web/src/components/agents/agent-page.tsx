"use client";

import dynamic from "next/dynamic";
import Link from "next/link";
import { useParams, useRouter } from "next/navigation";
import { useEffect, useRef, useState } from "react";

import { AgentAttentionChip } from "@/components/accounts/attention";
import { ByoChats } from "@/components/channels/agent-channels-tab";
import { ChatSummary } from "@/components/channels/chat-summary";
import { AgentFreeze } from "@/components/freeze/freeze-sections";
import { ErrorState, Loading } from "@/components/states";
import { Avatar } from "@/components/agent-avatar";
import { Badge } from "@/components/ui/badge";
import { agentChip } from "@/lib/agent-chip";
import { Altitude, AltitudeScope, MoreControlsLine } from "@/components/ui/altitude";
import { Button } from "@/components/ui/button";
import { useAltitude, useHiddenControls } from "@/lib/altitude";
import { ChevronLeftIcon, SettingsIcon } from "@/components/ui/icons";
import { SubTabs } from "@/components/ui/sub-tabs";
import { Tabs, tabId, tabPanelId } from "@/components/ui/tabs";
import { useCanApprove } from "@/lib/api/approvals";
import { usePresences } from "@/lib/api/channels";
import { useAgents, useMe, useResolve, useWorkspace } from "@/lib/api/queries";
import { useTabParam } from "@/lib/use-tab-param";
import { isEmergencyReader } from "@/lib/emergency";
import { cn } from "@/lib/utils";

import { AccessTab } from "./access-tab";
import { ChatTab } from "./chat-tab";
import { ComputerTab } from "./computer-tab";
import { ComputerStateLine } from "./computer-state";
import { ConnectTab } from "./connect-tab";
import { DeleteAgentDialog } from "./delete-zone";
import { MemoryTab } from "@/components/memory/memory-tab";
import { SkillsTab } from "@/components/skills/skills-tab";
import { AutomationsTab } from "@/components/automations/automations-tab";
import { PeersTab } from "@/components/peers/peers-tab";

import { EvalsTab } from "./evals/evals-tab";
import { FilesTab } from "./files-tab";
import { useLeaveGate } from "./files/leave-gate";
import { useSaveBar } from "@/components/ui/save-bar";
import { InstructionsTab } from "./instructions-tab";
import { PreviewsTab } from "./previews-tab";
import { ReviewAgentUpdate } from "./review-updates";
import { AGENT_PAGE_IDS, availableSections, hiddenPageCount, LEGACY_AUTOMATION_TAB, resolvePage, sectionLanding, SECTION_OF, type AgentPageId, type PageAllows, type PageAvailability, type SectionId } from "./sections";
import { AgentState } from "./agent-state";
import { ManagePage } from "./manage-page";
import { AnswerFixAction } from "./answer-fix";
import { SettingsFrame } from "./settings-shell";
import { SshPage } from "./ssh-page";
import { useInstance, useOrg } from "@/lib/api/queries";

// The terminal emulator is a separate chunk: only the Terminal tab pays for it.
const TerminalTab = dynamic(() => import("./terminal-tab").then((m) => m.TerminalTab), { ssr: false, loading: () => <Loading label="Loading terminal…" /> });

/** (FIX-314) The header's **In chat** lines, each a link to the agent's chats. */
function HeaderChats({ agentId, href, onOpen }: { agentId: string; href: string; onOpen: () => void }) {
  const presences = usePresences(agentId);
  const items = (presences.data?.items ?? []).map((p) => ({ ...p, channels: p.bindings.count }));
  return <ChatSummary items={items} href={href} onOpen={onOpen} />;
}

/** (P5-REFINE-3) Tells the page's scope how many pages the viewer's altitude leaves out of the navigation. */
function HiddenPages({ availability, allows }: { availability: PageAvailability; allows: PageAllows }) {
  useHiddenControls(hiddenPageCount(availability, allows));
  return null;
}

export function AgentPage() {
  const { org, ws, handle } = useParams<{ org: string; ws: string; handle: string }>();
  const altitude = useAltitude();
  // (P5-REFINE-15, computer-4) Leaving an unsaved Files editor by the page's own links asks first.
  const leave = useLeaveGate();
  const router = useRouter();
  const resolved = useResolve(org, ws);
  const wsId = resolved.data?.workspace?.id;
  const agents = useAgents(wsId);
  const workspace = useWorkspace(wsId);
  // (FIX-235, D-479) The visibility line names the reader only to exclude them from the owners.
  const me = useMe();
  const canApprove = useCanApprove(wsId);
  // (P4-PRV-1) The Previews tab exists only for hosted agents when the instance runs previews AND
  // the organization has switched Port previews on (docs/14 §Previews): without the org switch the
  // API answers 409 and the Computer tab shows no Share action.
  const instance = useInstance();
  const orgQ = useOrg(resolved.data?.org.id);
  const previewsEnabled = instance.data?.features.previews === true && orgQ.data?.settings.previews_enabled === true;
  // (P4-TERM, C-622) The Terminal tab exists only for hosted agents while the instance's
  // `terminal.enabled` is on. `can_use` is the tab's own authority (the API re-checks it on
  // every open; a caller without it gets 403/404 there and this tab's notices say so).
  const terminalEnabled = instance.data?.features.terminal === true;
  // (P4-SSH-1, C-795) The SSH page: hosted agents while `ssh.enabled` is on (independent of the terminal).
  const sshEnabled = instance.data?.features.ssh === true;
  // A deep link to a conversation (`?c=<id>`, D-102) opens the Chat page. `?tab=` selects a page by its id (C-506: the
  // chat error links use `?tab=access` and `?tab=instructions`); an unknown or unavailable value falls back to the
  // agent's default page (Chat for a hosted agent, Instructions for a BYO one, D-200).
  const [requestedTab, setTab] = useTabParam<AgentPageId>(AGENT_PAGE_IDS, "chat", {
    initial: (p) => (p.has("c") ? "chat" : null),
    // `c` belongs to Chat and `path` to Files (P5-FILES-2): leaving a page takes its own parameter along.
    // `memory` and `history` belong to Memory, `skill` to Skills (C-1177).
    drop: (t) => [
      ...(t === "chat" ? [] : ["c"]),
      ...(t === "files" ? [] : ["path"]),
      ...(t === "memory" ? [] : ["memory", "history"]),
      ...(t === "skills" ? [] : ["skill"]),
    ],
  });
  const [deleteOpen, setDeleteOpen] = useState(false);
  const [statusOpen, setStatusOpen] = useState(false);
  // (D-520) The agent whose template update is being reviewed from the header's mark.
  const [reviewingUpdate, setReviewingUpdate] = useState<string | null>(null);
  // (behaviour-6) The Instructions form remounts when a save refreshes `updated_at`; its "Saved" flash lives here so it survives.
  const instructionsBar = useSaveBar();
  const [instructionsSig, setInstructionsSig] = useState<string | null>(null);
  // The page last open in each section, so a section's switcher button returns to it.
  const lastPage = useRef<Partial<Record<SectionId, AgentPageId>>>({});

  // (FIX-153, C-894) The segment may be the agent's id (the gateway's Access-tab link carries one): replace it with
  // the handle, keeping the query (`?tab=access`). An unknown value is the not-found state below.
  const byId = agents.data?.items.find((a) => a.id === handle && a.handle !== handle);
  const byIdHandle = byId?.handle;
  useEffect(() => {
    if (byIdHandle) router.replace(`/o/${org}/w/${ws}/agents/${byIdHandle}${window.location.search}`);
  }, [byIdHandle, org, ws, router]);

  // (FIX-277) The workspace answer too: it says whether the viewer only reads (`emergency_reader`), so until it is
  // here no part of the page may be drawn as writable or ask for what a reader may not read.
  if (resolved.isPending || (wsId && (agents.isPending || workspace.isPending))) return <Loading />;
  if (resolved.isError) return <ErrorState error={resolved.error} onRetry={() => resolved.refetch()} />;
  if (agents.isError) return <ErrorState error={agents.error} onRetry={() => agents.refetch()} />;
  const agent = agents.data?.items.find((a) => a.handle === handle);
  if (!agent && byId) return <Loading />;
  if (!agent) return <ErrorState error={{ code: "not_found" }} />;

  const byo = agent.kind === "byo";
  const chip = agentChip(agent);
  // (FIX-236, C-1165) Emergency read access: the pages narrow to what may be read, and nothing acts.
  const emergency = isEmergencyReader(workspace.data);
  const availability = { byo, previews: previewsEnabled, terminal: terminalEnabled, ssh: sshEnabled, owner: workspace.data?.my_role === "owner", emergency };
  const tab = resolvePage(requestedTab, availability);
  // The viewer's altitude leaves pages out of the navigation; the open page stays listed (a direct `?tab=` still opens).
  const sections = availableSections(availability, altitude.allows, tab);
  const sectionId = SECTION_OF[tab];
  const section = sections.find((s) => s.id === sectionId)!;
  const choosePage = (p: AgentPageId) =>
    leave.ask(() => {
      lastPage.current[SECTION_OF[p]] = p;
      setTab(p);
    });
  const goSection = (id: string) => {
    const next = sections.find((s) => s.id === id);
    if (!next) return;
    const remembered = lastPage.current[next.id];
    choosePage(remembered && next.pages.some((p) => p.id === remembered) ? remembered : sectionLanding(next.id, next.pages)!);
  };
  const base = `/o/${org}/w/${ws}`;
  const canOwn = workspace.data?.my_role === "owner";
  const freezeProps = workspace.data
    ? {
        agentId: agent.id,
        name: agent.name,
        orgId: workspace.data.org_id,
        frozen: agent.frozen,
        canOwn,
      }
    : null;
  const chatPage = tab === "chat" && !byo;
  const isConfig = sectionId === "settings";
  // The phone's Status button belongs to Chat: a hosted agent has one, an emergency reader doesn't.
  const hasStatus = !byo && !emergency;

  return (
    // The agent page uses the full content width (FIX-129); long-form panels keep a readable width inside themselves.
    <AltitudeScope>
    <div className="min-w-0 space-y-3">
      <HiddenPages availability={availability} allows={altitude.allows} />
      {/* (D-507, 14 §Agent page) One header on every section: the breadcrumb above the name beside the avatar, with the
          handle and state on the name's line (on a phone: back, avatar, name with the state under it), then the one row
          of tabs. It takes the same room on every section, so the tabs never move. */}
      <header className="flex flex-wrap items-center gap-x-3 gap-y-1 md:gap-y-3">
        <div className="order-1 flex min-h-11 min-w-0 flex-1 items-center gap-2 md:gap-3.5">
          <Link href={`${base}/agents`} aria-label="Back to agents" className="-ml-2 inline-flex size-11 shrink-0 items-center justify-center rounded-control text-ink-2 hover:text-ink md:hidden">
            <ChevronLeftIcon className="size-5" />
          </Link>
          <span className="shrink-0 md:hidden">
            <Avatar name={agent.name} url={agent.avatar_url} tintKey={agent.id} size={32} />
          </span>
          <span className="hidden shrink-0 md:block">
            <Avatar name={agent.name} url={agent.avatar_url} tintKey={agent.id} size={44} />
          </span>
          <div className="min-w-0">
            <nav aria-label="Breadcrumb" className="hidden text-xs leading-4 text-muted md:block">
              <Link href={`${base}/agents`} className="hover:text-ink hover:underline">
                Agents
              </Link>{" "}
              <span aria-hidden="true">/</span>
            </nav>
            <div className="flex min-w-0 flex-col md:flex-row md:flex-wrap md:items-baseline md:gap-x-2.5">
              <h1 className="min-w-0 max-w-full truncate font-display text-base font-semibold leading-5 text-ink md:text-xl md:leading-7">{agent.name}</h1>
              {/* Each item keeps its words on one line, except a state with a reason ("Can't answer: no AI key"): it wraps inside the
                  name column so all of it shows and nothing runs under the Status button. */}
              <span className="flex min-w-0 flex-wrap items-center gap-x-2 whitespace-nowrap text-sm text-ink-2">
                <Altitude id="agent.handle" level="expert">
                  <span className="hidden font-mono text-muted md:inline">@{agent.handle}</span>
                </Altitude>
                {/* The kind and Default badges live in the rail's About part; a BYO agent has no rail. */}
                {byo && chip ? <Badge tone={chip.tone}>{chip.text}</Badge> : null}
                {/* (FIX-277) A reader gets no state line, attention chip or update mark: the first two read the agent's
                    computer, readiness and accounts, which the grant doesn't cover, and the third leads to Manage. */}
                {byo || !wsId || emergency ? null : (
                  <AgentState
                    agentId={agent.id}
                    wsId={wsId}
                    canOwn={canOwn}
                    canApprove={canApprove}
                    hosted
                  />
                )}
                {wsId && !emergency ? <AgentAttentionChip workspaceId={wsId} agentId={agent.id} accessHref={`${base}/agents/${agent.handle}?tab=access`} /> : null}
                {/* (FIX-251, D-488(a); D-520) The Update available mark opens the review over the page. On touch the
                    target is 44 px; the negative margin keeps the header's height. */}
                {!byo && !emergency && agent.needs_update ? (
                  <button
                    type="button"
                    onClick={() => setReviewingUpdate(agent.id)}
                    className="inline-flex shrink-0 items-center justify-center rounded-full focus-visible:outline focus-visible:outline-2 focus-visible:outline-accent pointer-coarse:-my-3 pointer-coarse:min-h-11"
                    aria-label={`Update available: review the update for ${agent.name}`}
                  >
                    <Badge tone="accent" data-testid="agent-header-needs-update">
                      Update available
                    </Badge>
                  </button>
                ) : null}
              </span>
            </div>
          </div>
        </div>
        {hasStatus ? (
          <Button
            type="button"
            variant="outline"
            size="sm"
            // Off Chat it keeps its place, hidden from sight and from assistive technology: without it a long state would
            // wrap differently and the tabs would move between sections.
            {...(chatPage ? {} : { "aria-hidden": true, tabIndex: -1 })}
            className={cn("order-2 min-h-11 shrink-0 md:hidden", !chatPage && "invisible")}
            onClick={() => setStatusOpen(true)}>
            Status
          </Button>
        ) : null}
        {/* (access-3) The one action for "Can't answer: no AI key" (give it the Company key, add a key, or ask an admin) on its
            own row under the name and state, so the name is never pushed out at 1256 and nothing runs under Status at 390.
            Empty (no row) unless the agent cannot answer. */}
        {byo || !wsId || emergency ? null : (
          <div className="order-3 w-full min-w-0 max-w-full basis-full empty:hidden">
            <AnswerFixAction agentId={agent.id} agentName={agent.name} wsId={wsId} base={base} />
          </div>
        )}
        {/* (FIX-314, D-537) Where the agent is in chat, on every section; no row when it is in none. A reader's grant
            doesn't cover chats. */}
        {emergency ? null : (
          <div className="order-3 w-full min-w-0 basis-full empty:hidden">
            <HeaderChats
              agentId={agent.id}
              href={`${base}/agents/${agent.handle}?tab=${byo ? "connect" : "channels"}`}
              onOpen={() => choosePage(byo ? "connect" : "channels")}
            />
          </div>
        )}
        {/* This box draws the line and the strip overlaps it by 1 px: the strip clips what leaves it, so a tab's 2 px
            underline stays whole only inside it. */}
        <div className="order-4 w-full min-w-0 basis-full border-b border-line">
          <Tabs
            variant="underline"
            current
            items={sections.map((s) => ({
              value: s.id,
              label:
                s.id === "settings" ? (
                  <>
                    <SettingsIcon width={16} height={16} aria-hidden="true" />
                    {s.label}
                  </>
                ) : (
                  s.label
                ),
            }))}
            value={sectionId}
            onValueChange={goSection}
            label="Agent sections"
            idBase="agent-section"
            className="-mb-px gap-5 border-b-0 md:gap-6"
            tabClassName="mb-0 min-h-11 px-0 focus-visible:-outline-offset-2 md:min-h-10"
          />
        </div>
      </header>
      {/* The banner of a paused agent, full width under the header (with Resume for owners; members see it read-only). Pause
          itself lives in the Settings danger zone. */}
      {freezeProps && agent.frozen ? <AgentFreeze {...freezeProps} /> : null}
      {freezeProps && canOwn ? (
        <DeleteAgentDialog
          agentId={agent.id}
          handle={agent.handle}
          wsId={wsId!}
          open={deleteOpen}
          onOpenChange={setDeleteOpen}
          onDeleted={() => router.replace(`${base}/agents`)}
        />
      ) : null}
      <div role="tabpanel" id={tabPanelId("agent-section", sectionId)} aria-labelledby={tabId("agent-section", sectionId)} className="space-y-5">
        <SettingsFrame shell={isConfig ? { agentName: agent.name, page: tab, pages: section.pages, onPage: choosePage } : null}>
        {section.pages.length > 1 && !isConfig ? (
          <SubTabs
            items={section.pages.map((p) => ({ value: p.id, label: p.label }))}
            value={tab}
            onValueChange={(v) => choosePage(v as AgentPageId)}
            label={`${section.label} pages`}
            idBase="agent"
          />
        ) : null}
        <div
          {...(section.pages.length > 1 ? { role: "tabpanel", id: tabPanelId("agent", tab), "aria-labelledby": tabId("agent", tab) } : {})}
          // Under the second row the gap is the panel's own; without one the page starts a little below the tab row.
          className={section.pages.length > 1 && !isConfig ? undefined : "pt-1"}
        >
          {/* (P5-REFINE-15, D-408) One line of state above every Computer sub-page, the one the header shows. */}
          {sectionId === "computer" && !byo ? (
            <div className="pb-4">
              <ComputerStateLine agentId={agent.id} agentName={agent.name} frozen={agent.frozen !== null} />
            </div>
          ) : null}
          {tab === "chat" && !byo ? (
            <ChatTab
              agentId={agent.id}
              wsId={wsId!}
              base={base}
              orgId={workspace.data?.org_id}
              agent={{ id: agent.id, name: agent.name, handle: agent.handle, avatarUrl: agent.avatar_url, brief: agent.brief, frozen: agent.frozen !== null }}
              agentKind={agent.kind}
              isDefault={agent.is_default}
              audience={workspace.data?.audience ?? null}
              myRole={workspace.data?.my_role ?? null}
              readerId={me.data?.user.id ?? null}
              emergency={emergency}
              terminalAvailable={terminalEnabled}
              sshAvailable={sshEnabled && !byo}
              onNavigate={choosePage}
              statusSheetOpen={statusOpen}
              onStatusSheetOpenChange={setStatusOpen}
            />
          ) : null}
          {tab === "memory" && !byo ? <MemoryTab agentId={agent.id} agentName={agent.name} readOnly={emergency} /> : null}
          {tab === "skills" && !byo && workspace.data ? (
            <SkillsTab agentId={agent.id} orgId={workspace.data.org_id} wsId={workspace.data.id} handle={agent.handle} agentName={agent.name} readOnly={emergency} />
          ) : null}
          {tab === "evals" && !byo ? <EvalsTab agentId={agent.id} frozen={agent.frozen !== null} canOwn={canOwn} defaultTimezone={workspace.data?.timezone} /> : null}
          {/* (P5-REFINE-14) Schedules, Webhooks and Channels are one page; the old ids open it filtered to their kind. */}
          {tab === "automations" && !byo && workspace.data ? (
            <AutomationsTab
              key={requestedTab ?? "automations"}
              agentId={agent.id}
              agentName={agent.name}
              agentFrozen={agent.effective_frozen}
              agentBase={`${base}/agents/${agent.handle}`}
              orgId={workspace.data.org_id}
              wsId={workspace.data.id}
              canOwn={canOwn}
              defaultTimezone={workspace.data.timezone}
              workspaceName={workspace.data.name}
              narrationCards={agent.narration_cards}
              initialFilter={(requestedTab && LEGACY_AUTOMATION_TAB[requestedTab]) || "all"}
              readOnly={emergency}
            />
          ) : null}
          {tab === "automations" && !byo && workspace.isPending ? <Loading /> : null}
          {tab === "peers" && !byo ? <PeersTab agentId={agent.id} agentName={agent.name} agentsHref={`${base}/agents`} wsId={wsId} frozen={agent.frozen !== null} /> : null}
          {tab === "details" && !byo ? (
            <ComputerTab agentId={agent.id} agentName={agent.name} agentHandle={agent.handle} workspaceId={workspace.data?.id} frozen={agent.frozen !== null} administers={workspace.data?.administers === true || workspace.data?.my_role === "owner"} terminal={terminalEnabled} />
          ) : null}
          {tab === "terminal" && !byo && terminalEnabled ? <TerminalTab agentId={agent.id} frozen={agent.frozen !== null} /> : null}
          {tab === "files" && !byo && terminalEnabled ? (
            <FilesTab agentId={agent.id} agentName={agent.name} frozen={agent.frozen !== null} onOpenInstructions={() => choosePage("instructions")} />
          ) : null}
          {tab === "previews" && !byo ? <PreviewsTab agentId={agent.id} frozen={agent.frozen !== null} /> : null}
          {tab === "ssh" && !byo && sshEnabled ? <SshPage agentId={agent.id} agentName={agent.name} agentHandle={agent.handle} frozen={agent.frozen !== null} /> : null}
          {tab === "instructions" ? <InstructionsTab
              key={agent.updated_at}
              agent={agent}
              wsId={wsId!}
              saveState={{ bar: instructionsBar, sig: instructionsSig, setSig: setInstructionsSig }}
              readOnly={emergency}
            /> : null}
          {tab === "access" && workspace.data ? (
            <AccessTab agentId={agent.id} agentName={agent.name} wsId={wsId!} orgId={workspace.data.org_id} canOwn={canOwn} hosted={!byo} base={base} agentBase={`${base}/agents/${agent.handle}`} />
          ) : null}
          {tab === "access" && workspace.isPending ? <Loading /> : null}
          {tab === "manage" && workspace.data ? <ManagePage agent={agent} orgId={workspace.data.org_id} byo={byo} agentBase={`${base}/agents/${agent.handle}`} onDelete={() => setDeleteOpen(true)} /> : null}
          {tab === "connect" && byo ? (
            <div className="space-y-8">
              <ConnectTab agent={agent} wsId={wsId} canOwn={canOwn} />
              {/* `my_role` is the viewer's own access; an administrator who has none uses nothing here. */}
              {emergency ? null : <ByoChats agentId={agent.id} agentName={agent.name} orgId={workspace.data?.org_id} canOwn={canOwn} canUse={!!workspace.data?.my_role} wsId={wsId} />}
            </div>
          ) : null}
        </div>
        </SettingsFrame>
      </div>
      {leave.dialog}
      {/* Not under the mark's own condition: applying removes the mark while the review is still closing. */}
      {reviewingUpdate === agent.id && !emergency ? (
        <ReviewAgentUpdate agent={{ id: agent.id, name: agent.name }} agentBase={`${base}/agents/${agent.handle}`} onClose={() => setReviewingUpdate(null)} />
      ) : null}
      {chatPage ? null : <MoreControlsLine className="pt-2" />}
    </div>
    </AltitudeScope>
  );
}
