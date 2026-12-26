"use client";

import { useQueryClient } from "@tanstack/react-query";
import { useSearchParams } from "next/navigation";
import { useCallback, useEffect, useMemo, useRef, useState, useSyncExternalStore, type KeyboardEvent } from "react";

import { ChatPanel } from "@/components/chat/chat-panel";
import { SearchBox } from "@/components/chat/search/search-box";
import { resultKey, SearchResults, type SearchScope, type SearchSort } from "@/components/chat/search/search-results";
import { ApiError } from "@/lib/api/client";
import { errorDetail } from "@/lib/api/errors";
import { useAgents, useOrg } from "@/lib/api/queries";
import { useMessageSearch, type SearchItem } from "@/lib/api/search";
import { extractFilters, queryOf, toSearchParams, type FilterChip } from "@/lib/chat/search-syntax";
import type { WorkspaceAudience } from "@/lib/chat/audience";
import { ChatThread } from "@/components/chat/chat-thread";
import { ConversationList } from "@/components/chat/conversation-list";
import type { AgentIdent } from "@/components/chat/types";
import { ErrorState, Loading } from "@/components/states";
import { ChevronRightIcon } from "@/components/ui/icons";
import { useApprovalsStream, useCanApprove } from "@/lib/api/approvals";
import { chatApi, useConversationById, useConversationFolders, useConversations, useDirectConversation, type Conversation } from "@/lib/api/conversations";
import { lifecycleError, refreshConversations } from "./conversation-actions";
import { useRetention } from "@/lib/api/org";
import { useVerb } from "@/lib/palette-verb";
import { writeUrl } from "@/lib/url-state";
import { conversationTitle, filterConversations, filterFolders, groupConversations, isOwnDirect, sortByActivity, type ListGroups } from "@/lib/chat/layout";

import type { AgentPageId } from "./sections";
import { useRailExpanded } from "./status-rail/rail-state";
import { StatusRail, StatusSheet, type RailContext } from "./status-rail/status-rail";
import { personName } from "@/lib/workspace-name";
import { useAgentStatus, type OpenTurn } from "./status-rail/status-data";

/** Keeps the pending approvals live (the stream refetches the agent-scoped lists); approvers only. */
function ApprovalsLive({ wsId }: { wsId: string }) {
  useApprovalsStream(wsId);
  return null;
}

export type { AgentIdent } from "@/components/chat/types";
/** The thread (header, transcript, composer) for one conversation. */
export { ChatThread as ChatPane } from "@/components/chat/chat-thread";

/** The selected conversation lives in the URL (`?c=<id>`; no param = the caller's direct chat), so back and forward work and a deep link opens it. */
const PARAM = "c";
const URL_EVENT = "aurora:chat-url";

function subscribe(cb: () => void) {
  window.addEventListener("popstate", cb);
  window.addEventListener(URL_EVENT, cb);
  return () => {
    window.removeEventListener("popstate", cb);
    window.removeEventListener(URL_EVENT, cb);
  };
}
const snapshot = (): string | null => new URLSearchParams(window.location.search).get(PARAM);
const serverSnapshot = (): string | null => null;

function useSelectedConversation(): [string | null, (id: string | null, mode?: "push" | "replace", seq?: number) => void] {
  const selected = useSyncExternalStore(subscribe, snapshot, serverSnapshot);
  // A `<Link>` to another conversation of this page (the rail's "What <Agent> did") renders while the address bar still
  // shows the old one, and no event follows: the store is read again once the router's address has changed, when the
  // address bar has it too. (`useSearchParams()` is null outside the app router.)
  const routerQuery = useSearchParams()?.toString() ?? null;
  useEffect(() => {
    window.dispatchEvent(new Event(URL_EVENT));
  }, [routerQuery]);
  // `seq` makes it a permalink (`?c=&m=`, P5-CHAT-2): the thread jumps to that message and highlights it.
  const select = useCallback((id: string | null, mode: "push" | "replace" = "push", seq?: number) => {
    const url = new URL(window.location.href);
    if (id) url.searchParams.set(PARAM, id);
    else url.searchParams.delete(PARAM);
    if (id && seq !== undefined) url.searchParams.set("m", String(seq));
    else url.searchParams.delete("m");
    const next = `${url.pathname}${url.search}${url.hash}`;
    if (next === `${window.location.pathname}${window.location.search}${window.location.hash}`) return;
    writeUrl(next, mode);
    window.dispatchEvent(new Event(URL_EVENT));
  }, []);
  return [selected, select];
}

/**
 * The agent's Chat tab (D-102): a thin composition of the messaging panel from `components/chat`: the conversation
 * list (title filter, Active/Archived) and the thread of the selected conversation.
 */
/** (P5-REFINE-19) The palette's "New chat with <Agent>" and the `n` shortcut start the chat the New chat button starts. */
function NewChatVerb({ run }: { run: () => void }) {
  useVerb("new-chat", run);
  return null;
}

export function ChatTab({
  agentId,
  wsId,
  base,
  orgId,
  agent,
  agentKind = "hosted",
  isDefault = false,
  audience = null,
  myRole = null,
  readerId = null,
  emergency = false,
  terminalAvailable = false,
  sshAvailable = false,
  onNavigate,
  statusSheetOpen = false,
  onStatusSheetOpenChange,
}: {
  agentId: string;
  wsId: string;
  base: string;
  orgId?: string;
  agent?: AgentIdent;
  /** The About part's kind badge. */
  agentKind?: string;
  isDefault?: boolean;
  /** (FIX-235, D-479) The workspace's audience and the reader's own role/id, for the visibility line. */
  audience?: WorkspaceAudience | null;
  myRole?: string | null;
  readerId?: string | null;
  /** (FIX-236, C-1165) The caller reads through emergency access: every action in the panel is hidden. */
  emergency?: boolean;
  /** The Terminal page is available (the Computer part offers it). */
  terminalAvailable?: boolean;
  /** (P4-SSH-2, C-795) The SSH page is available (the Computer part links to it). */
  sshAvailable?: boolean;
  /** Switch the agent page to another page (the rail's "Open computer", "Edit instructions"). */
  onNavigate?: (page: AgentPageId) => void;
  /** Phones: the status sheet (opened by the header's Status button or the banner). */
  statusSheetOpen?: boolean;
  onStatusSheetOpenChange?: (open: boolean) => void;
}) {
  const qc = useQueryClient();
  // (FIX-277) Opening the person's own chat creates it: an emergency reader has none, and picks one to read.
  const direct = useDirectConversation(agentId, !emergency);
  const [archived, setArchived] = useState(false);
  // (chat-11) The phone's list is shown only after the person taps back.
  const [listShown, setListShown] = useState(false);
  // (P5-CHAT-4) The search box: `text` filters titles as you type; Enter submits a message search (`submitted`).
  const [query, setQuery] = useState("");
  const [chips, setChips] = useState<FilterChip[]>([]);
  const [submitted, setSubmitted] = useState<{ q: string; chips: FilterChip[] } | null>(null);
  const [scope, setScope] = useState<SearchScope>("agent");
  const [sort, setSort] = useState<SearchSort>("recent");
  const [selectedResult, setSelectedResult] = useState<string | null>(null);
  const [openNonce, setOpenNonce] = useState(0);
  const searchInput = useRef<HTMLInputElement>(null);
  const params = useMemo(
    () => (submitted ? toSearchParams(submitted.q, submitted.chips, { agentId: scope === "agent" ? agentId : undefined, sort }) : null),
    [submitted, scope, sort, agentId],
  );
  const search = useMessageSearch(wsId, params);
  // Other agents' results link to their own page: their handles come from the workspace's agent list.
  const agents = useAgents(submitted && scope === "all" ? wsId : undefined);
  // (D-409, C-1074) The Active list leaves the run threads out: they sit in their automation's folder below it.
  const list = useConversations(agentId, archived, archived ? {} : { automation: "none" });
  const folderList = useConversationFolders(agentId, !archived);
  // The rail's "Doing now" and the header's state read every active conversation, run threads included, even while the Archived list is shown.
  const activeList = useConversations(agentId, false);
  // The retention rule is for organization owners and admins (a member gets 403): ask only for them.
  const orgRole = useOrg(orgId).data?.my_role;
  const retention = useRetention(orgId, orgRole === "owner" || orgRole === "admin");
  const [pickedRaw, selectRaw] = useSelectedConversation();
  // (P5-REFINE-13, C-1035) `?draft=` is read from the router (not `window.location`, which still shows the previous
  // page during a client-side navigation) and kept here until the person edits the box or sends, so a remount of the
  // composer (the direct chat resolving, the transcript loading) cannot lose it. A draft opens the direct chat.
  // `useSearchParams()` is null outside the app router (tests rendering the tab alone), as approvals-view handles.
  const routerDraft = useSearchParams()?.get("draft") ?? null;
  const [draft, setDraft] = useState<string | null>(null);
  const [seenDraft, setSeenDraft] = useState<string | null>(null);
  if (routerDraft !== seenDraft) {
    setSeenDraft(routerDraft);
    if (routerDraft) setDraft(routerDraft.slice(0, 500));
  }
  const picked = draft !== null ? null : pickedRaw;
  const select = useCallback(
    (id: string | null, mode?: "push" | "replace", seq?: number) => {
      setDraft(null);
      selectRaw(id, mode, seq);
    },
    [selectRaw],
  );
  const onDraftUsed = useCallback(() => setDraft(null), []);
  useEffect(() => {
    if (draft !== null && pickedRaw) selectRaw(null, "replace");
  }, [draft, pickedRaw, selectRaw]);
  const now = useMemo(() => new Date(), []);
  const canApprove = useCanApprove(wsId);
  const [railExpanded, setRailExpanded] = useRailExpanded();
  const [openTurn, setOpenTurn] = useState<OpenTurn>({ active: false, line: null });

  // (a response without an id is not a conversation: render the list alone rather than a row with no identity)
  // The person's latest active chat (C-1073): what the Chat tab opens when no `?c=` is given. It is never injected into the lists.
  const directConv = direct.data && typeof direct.data.id === "string" ? direct.data : null;
  const convs = useMemo(() => list.data?.items ?? [], [list.data]);
  const activeConvs = useMemo(() => activeList.data?.items ?? [], [activeList.data]);
  // Every run thread, also the ones the list does not show: the search box finds them by title.
  const runs = useMemo(() => activeConvs.filter((c) => c.automation), [activeConvs]);
  const folders = useMemo(() => filterFolders(folderList.data?.items ?? [], runs, query), [folderList.data, runs, query]);
  // The person's chats come before the runs, so a frequent automation does not push them out of the suggestions.
  const searchable = useMemo(() => (archived ? convs : [...convs, ...runs]), [archived, convs, runs]);
  // The conversation list carries `active_turn` but is not streamed: look again while the page is visible.
  useEffect(() => {
    const id = window.setInterval(() => {
      if (document.visibilityState !== "hidden") void qc.invalidateQueries({ queryKey: ["agents", agentId, "conversations", false] });
    }, 15_000);
    return () => window.clearInterval(id);
  }, [qc, agentId]);
  const groups: ListGroups = useMemo(() => {
    if (archived) return { mine: [], others: sortByActivity(filterConversations(convs, query)), memberDirects: [] };
    return groupConversations(filterConversations(convs, query));
  }, [archived, convs, query]);

  const searchError = (() => {
    const e = search.error;
    if (!(e instanceof ApiError) || e.code !== "search_query_invalid") return null;
    const reason = errorDetail(e, "reason");
    return reason === "too_long" ? "Searches are limited to 200 characters." : reason === "too_many_terms" ? "Use at most 12 words." : "Type something to search for.";
  })();
  /** Enter: the finished filters become chips, the rest is `q`; nothing is sent without words. */
  const runSearch = (text: string, current: FilterChip[]) => {
    const r = extractFilters(text, current, true);
    setChips(r.chips);
    setQuery(r.rest);
    const q = queryOf(r.rest);
    if (!q) return;
    setSelectedResult(null);
    setSubmitted({ q, chips: r.chips });
  };
  const clearSearch = () => {
    setQuery("");
    setChips([]);
    setSubmitted(null);
    setSelectedResult(null);
  };
  const changeChips = (next: FilterChip[]) => {
    setChips(next);
    // removing a chip of a running search runs it again without that filter
    if (submitted && next.length < chips.length) setSubmitted({ ...submitted, chips: next });
  };
  const handleOf = (id: string) => agents.data?.items.find((a) => a.id === id)?.handle;
  const hrefOf = (i: SearchItem) => {
    const q = `?c=${i.conversation.id}&m=${i.seq}`;
    if (i.agent.id === agentId) return q;
    const handle = handleOf(i.agent.id);
    return handle ? `${base}/agents/${handle}${q}` : `${base}/agents`;
  };
  const openResult = (i: SearchItem) => {
    setSelectedResult(resultKey(i));
    select(i.conversation.id, "push", i.seq);
    setOpenNonce((n) => n + 1);
  };
  // `/` (not in a text field) and Ctrl/Cmd+F, with focus anywhere in the panel, go to the search box.
  const panelKey = (e: KeyboardEvent<HTMLDivElement>) => {
    if (e.defaultPrevented) return;
    const typing = (e.target as HTMLElement).closest("input, textarea, select, [contenteditable]:not([contenteditable='false'])");
    const plain = !e.ctrlKey && !e.metaKey && !e.altKey;
    if ((e.key === "/" && plain && !typing) || ((e.ctrlKey || e.metaKey) && !e.altKey && !e.shiftKey && e.key.toLowerCase() === "f")) {
      e.preventDefault();
      searchInput.current?.focus();
      searchInput.current?.select();
    }
  };

  const ownId = directConv?.id ?? null;
  const convId = picked ?? (archived ? null : ownId);
  const inList = convId ? convs.some((c) => c.id === convId) : false;
  // A deep link to a conversation past the loaded pages (or a run thread, which the list leaves out) is fetched by id so its
  // title and kind still show (FIX-117).
  const fetched = useConversationById(convId, !!convId && convId !== ownId && list.isSuccess && !inList);
  // The chat the API just created (the first one) may be missing from a list that was fetched at the same time: look again once.
  const refetchedFor = useRef<string | null>(null);
  useEffect(() => {
    if (!directConv || directConv.archived_at || !list.isSuccess || refetchedFor.current === directConv.id) return;
    if (convs.some((c) => c.id === directConv.id)) return;
    refetchedFor.current = directConv.id;
    refreshConversations(qc, agentId);
  }, [directConv, list.isSuccess, convs, qc, agentId]);
  // (D-409) New chat: a fresh conversation, opened at once with the composer focused (an empty thread focuses it).
  const [newChatBusy, setNewChatBusy] = useState(false);
  const [newChatError, setNewChatError] = useState<string | null>(null);
  const status = useAgentStatus({ wsId, agentId, canApprove, conversations: activeConvs, computer: !emergency });
  const waitingIds = useMemo(
    () => (canApprove ? new Set(status.needs.flatMap((n) => (n.conversationId ? [n.conversationId] : []))) : undefined),
    [canApprove, status.needs],
  );

  if (!emergency && direct.isPending) return <Loading />;
  if (direct.isError) return <ErrorState error={direct.error} onRetry={() => void direct.refetch()} />;

  const conv = convId
    ? (convs.find((c) => c.id === convId) ?? activeConvs.find((c) => c.id === convId) ?? (convId === ownId ? directConv : null) ?? fetched.data ?? null)
    : null;
  // RFE-009: another member's direct conversation (owners only; the API returns it with `direct_user`) is read-only.
  const memberDirect = conv && conv.kind === "direct" && conv.direct_user ? conv : null;
  // One of the person's own chats (there can be several, C-1073): the thread's composer is theirs.
  const ownDirect = conv ? isOwnDirect(conv) : false;
  const done = () => {
    setArchived(false);
    select(null, "replace");
  };
  // (chat-11) On a phone the Chat tab opens the person's conversation (the composer ready); the list is one tap back.
  // Picking, deep links and the Archived view keep working; the desktop shows both panes whatever this says.
  const threadOpen = picked !== null || (!listShown && !archived && convId !== null);
  // (D-409, C-1073) New chat: 201 a fresh conversation, 200 the latest one while it is still empty (no pile of empty chats).
  const newChat = () => {
    setArchived(false);
    setNewChatBusy(true);
    setNewChatError(null);
    chatApi
      .newDirect(agentId)
      .then((c) => {
        refreshConversations(qc, agentId);
        setListShown(false);
        select(c.id);
      })
      .catch((e: unknown) => setNewChatError(lifecycleError(e)))
      .finally(() => setNewChatBusy(false));
  };
  const titleOf = (c: Conversation) => conversationTitle(c);
  const ctx: RailContext = {
    status,
    open: openTurn,
    wsId,
    base,
    agentBase: `${base}/agents/${agent?.handle ?? agentId}`,
    agentId,
    agent: { name: agent?.name, kind: agentKind, isDefault, brief: agent?.brief },
    terminalAvailable,
    sshAvailable,
    openConversation: convId ? { id: convId, title: conv ? conversationTitle(conv) : "Direct chat" } : null,
    titleOf,
    onSelectConversation: (id) => select(id),
    onNavigate: (page) => onNavigate?.(page),
  };
  const waiting = status.needs.length;

  return (
    <>
      {canApprove ? <ApprovalsLive wsId={wsId} /> : null}
      {canApprove && waiting > 0 ? (
        <button
          type="button"
          onClick={() => onStatusSheetOpenChange?.(true)}
          className="mb-2 flex min-h-11 w-full items-center justify-between gap-2 rounded-control border border-pending-line bg-pending-panel px-3 text-sm font-semibold text-pending-ink md:hidden"
        >
          <span>
            {waiting} {waiting === 1 ? "approval" : "approvals"} waiting
          </span>
          <ChevronRightIcon aria-hidden="true" width={16} height={16} />
        </button>
      ) : null}
      {/* (FIX-236) Emergency access: no status sheet and no rail — both carry actions (Stop, Open computer), and nothing may act. */}
      {emergency ? null : <StatusSheet ctx={ctx} open={statusSheetOpen} onOpenChange={(o) => onStatusSheetOpenChange?.(o)} />}
      {emergency ? null : <NewChatVerb run={newChat} />}
    <ChatPanel
      threadOpen={threadOpen}
      listWide={!!submitted}
      onKeyDown={panelKey}
      railExpanded={railExpanded}
      rail={emergency ? undefined : (overlay) => <StatusRail ctx={ctx} expanded={railExpanded} onExpandedChange={setRailExpanded} overlay={overlay} />}
      list={
        <ConversationList
          className="flex-1"
          waitingIds={waitingIds}
          groups={groups}
          folders={folders}
          selectedId={convId}
          selectedAutomationId={conv?.automation?.id ?? null}
          agentId={agentId}
          agentName={agent?.name}
          onNewChat={emergency ? undefined : newChat}
          newChatBusy={newChatBusy}
          newChatError={emergency ? null : newChatError}
          onGone={(id) => {
            if (id === convId) done();
          }}
          archived={archived}
          onArchivedChange={(a) => {
            setListShown(true);
            setArchived(a);
            select(null, "replace");
          }}
          query={query}
          searchBox={
            <SearchBox
              text={query}
              onTextChange={setQuery}
              chips={chips}
              onChipsChange={changeChips}
              conversations={searchable}
              onSelectConversation={(id) => {
                setQuery("");
                select(id);
              }}
              onSubmit={runSearch}
              onClear={clearSearch}
              inputRef={searchInput}
              error={searchError}
              searching={!!submitted}
            />
          }
          results={
            submitted ? (
              <SearchResults
                query={search}
                text={submitted.q}
                scope={scope}
                onScopeChange={setScope}
                sort={sort}
                onSortChange={setSort}
                now={now}
                selectedKey={selectedResult}
                hrefOf={hrefOf}
                isLocal={(i) => i.agent.id === agentId}
                onOpen={openResult}
              />
            ) : undefined
          }
          onSelect={(id) => select(id)}
          now={now}
          status={list.isError ? <ErrorState error={list.error} onRetry={() => void list.refetch()} /> : list.isPending ? <Loading /> : undefined}
        />
      }
      thread={
        convId ? (
          <ChatThread
            key={`${convId}:${openNonce}`}
            agent={agent}
            agentKind={agentKind}
            agentId={agentId}
            wsId={wsId}
            base={base}
            convId={convId}
            direct={ownDirect ? conv : null}
            conversation={conv}
            ownerView={memberDirect ? (memberDirect.direct_user?.display_name ? personName(memberDirect.direct_user.display_name) : "") : null}
            ownDirect={ownDirect}
            archived={archived || !!conv?.archived_at}
            retentionDays={retention.data?.conversations_days ?? null}
            audience={audience}
            myRole={myRole}
            readerId={readerId}
            emergency={emergency}
            onGone={done}
            onBack={() => {
              setListShown(true);
              select(null);
            }}
            onTurn={setOpenTurn}
            onOpenConversation={(id) => select(id)}
            initialDraft={draft ?? undefined}
            onDraftUsed={onDraftUsed}
            onSeeWhatItDid={() => (window.innerWidth < 768 ? onStatusSheetOpenChange?.(true) : setRailExpanded(true))}
          />
        ) : (
          <div className="flex flex-1 items-center justify-center p-6 text-center text-sm text-ink-2">
            {archived ? (
              <p>
                <span className="font-semibold text-ink">Archived conversations</span>
                <br />
                Pick one to read it, export it or unarchive it.
              </p>
            ) : (
              <p>Pick a conversation from the list.</p>
            )}
          </div>
        )
      }
    />
    </>
  );
}
