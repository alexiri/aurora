"use client";

import { useSearchParams } from "next/navigation";
import { useCallback, useEffect, useMemo, useRef, useState } from "react";

import { NoModelBar, NoModelCard, useAnswerFix } from "@/components/agents/answer-fix";
import { ConversationActions, RestoreButton } from "@/components/agents/conversation-actions";
import { Avatar } from "@/components/agent-avatar";
import { ErrorState, Loading } from "@/components/states";
import { Button } from "@/components/ui/button";
import { DropZone } from "@/components/ui/drop-zone";
import { Notice } from "@/components/ui/notice";
import { ApiError } from "@/lib/api/client";
import { chatApi, type Conversation } from "@/lib/api/conversations";
import { visibilityLines, type WorkspaceAudience } from "@/lib/chat/audience";
import { automationNotes, conversationTitle, kindLabel } from "@/lib/chat/layout";
import { buildPermalink, permalinkSeq, withoutMessageParam } from "@/lib/chat/permalink";
import { markStopped, useStoppedTurns } from "@/lib/chat/stopped";
import { activeTurnId } from "@/lib/chat/transcript";
import { useTranscript } from "@/lib/chat/use-transcript";
import { writeUrl } from "@/lib/url-state";

import { ChatActionsContext, type ChatActions, type ReplyTarget } from "./chat-actions";
import { AccountsBanner } from "@/components/accounts/attention";
import { Composer } from "./composer";
import { FirstSuccessCards } from "./first-success";
import { TemplateUpdateLine } from "./template-update-line";
import { ThreadHeader } from "./thread-header";
import { DetailsReadable } from "./tool-call-details";
import { TranscriptView } from "./transcript-view";
import type { AgentIdent } from "./types";

const DATE = new Intl.DateTimeFormat("en-GB", { day: "numeric", month: "short", year: "numeric" });

/** The thread: header, transcript and the pinned composer (or the read-only notice on another member's direct chat). */
export function ChatThread({
  agentId,
  wsId,
  base,
  convId,
  direct,
  conversation = null,
  ownerView = null,
  ownDirect = false,
  archived = false,
  retentionDays = null,
  audience = null,
  myRole = null,
  readerId = null,
  emergency = false,
  onGone,
  onBack,
  onTurn,
  agent,
  agentKind,
  initialDraft,
  onDraftUsed,
  onSeeWhatItDid,
  onOpenConversation,
}: {
  /** The first-run card's "Open the run": opens that conversation (a run thread). */
  onOpenConversation?: (id: string) => void;
  /** (item 9) The first-answer card's "See what it did": opens the rail's "What <Agent> did". */
  onSeeWhatItDid?: () => void;
  /** (P5-REFINE-13) A link's suggested message for the composer. */
  initialDraft?: string;
  onDraftUsed?: () => void;
  agentId: string;
  wsId: string;
  base: string;
  convId: string;
  agent?: AgentIdent;
  /** `hosted` or `byo`, from the agent the page loaded. */
  agentKind?: string;
  /** The caller's own direct conversation, when this is it. */
  direct: Conversation | null;
  /** The listed conversation this thread shows (kind, title, archived date). */
  conversation?: Conversation | null;
  /** Display name of the person whose direct conversation an owner is reading (read-only). */
  ownerView?: string | null;
  ownDirect?: boolean;
  /**
   * (FIX-236, C-1165) The caller reads through emergency access: read-only, and unlike the owner
   * view no Stop and no "…" menu — nothing here may act.
   */
  emergency?: boolean;
  /** The conversation is archived (RFE-010): offer Unarchive instead of Archive. */
  archived?: boolean;
  /** The org's conversation retention window in days, when one is set. */
  retentionDays?: number | null;
  /** (FIX-235, D-479) `Workspace.audience` and the reader's own role/id: the visibility line's inputs. */
  audience?: WorkspaceAudience | null;
  myRole?: string | null;
  readerId?: string | null;
  onGone?: () => void;
  /** Phones: back to the list. */
  onBack?: () => void;
  /** (P5-AGENT-2) Reports whether a turn runs and its latest activity line, for the status rail ("Doing now"). */
  onTurn?: (turn: { active: boolean; line: string | null }) => void;
}) {
  const { state, loading, error, live } = useTranscript(convId);
  const [actionErr, setActionErr] = useState<string | null>(null);
  const [stopErr, setStopErr] = useState<string | null>(null);
  // (chat-2) Counts accepted sends: the transcript goes to the bottom for each one.
  const [sent, setSent] = useState(0);
  // (P5-CHAT-2) Reply target, jump requests and the "not available" notice for a permalink or quote that points nowhere.
  const [reply, setReply] = useState<ReplyTarget | null>(null);
  // Files dropped anywhere on the thread pane go to the composer's uploader (P5-CHAT-3).
  const attachRef = useRef<((files: File[]) => void) | null>(null);
  // (item 9) A first-success card's suggested message goes into the composer, never sent.
  const draftRef = useRef<((text: string) => void) | null>(null);
  // A permalink (`?c=&m=`) is read at mount; the transcript performs the jump once its history is shown.
  const [jump, setJump] = useState<{ seq: number; n: number } | null>(() => {
    const seq = typeof window === "undefined" ? null : permalinkSeq(window.location.search, convId);
    return seq === null ? null : { seq, n: 1 };
  });
  const [missing, setMissing] = useState(false);
  // A permalink to this conversation followed while it is open (the rail's "What <Agent> did") jumps too. The router
  // sees `m` go when it is dropped below (`writeUrl`, D-521), so the same link followed again is a change again.
  const search = useSearchParams();
  const routerSeq = search ? permalinkSeq(search.toString(), convId) : null;
  const [seenSeq, setSeenSeq] = useState(() => jump?.seq ?? null);
  if (routerSeq !== seenSeq) {
    setSeenSeq(routerSeq);
    if (routerSeq !== null) {
      setMissing(false);
      setJump((j) => ({ seq: routerSeq, n: (j?.n ?? 0) + 1 }));
    }
  }
  // (D-414) The agent has no AI key at all: no composer, and the empty chat says "<Agent> has no AI model yet".
  // (FIX-277) Not asked for a reader: the grant doesn't cover it, and they have no composer to disable.
  const { noKey: noModel } = useAnswerFix(agentId, !emergency);
  const readOnly = ownerView !== null || emergency;
  // The one decision whether this conversation can be written: the composer shows, and messages offer Reply.
  const canWrite = !readOnly && !archived && !noModel;
  const actions = useMemo<ChatActions>(
    () => ({
      reply: canWrite ? setReply : null,
      jump: (seq) => {
        setMissing(false);
        setJump((j) => ({ seq, n: (j?.n ?? 0) + 1 }));
      },
      link: (seq) => buildPermalink(window.location.href, convId, seq),
    }),
    [convId, canWrite],
  );
  // The jump is one-shot: drop `m` from the address once the history has loaded, so a reload does not repeat it.
  const ready = !loading && !error;
  useEffect(() => {
    if (ready && permalinkSeq(window.location.search, convId) !== null) {
      writeUrl(withoutMessageParam(window.location.href));
    }
  }, [ready, convId, routerSeq]);
  const onMissing = useCallback(() => setMissing(true), []);
  const active = activeTurnId(state, conversation ?? direct);
  const line = active ? (state.activity[active] ?? null) : null;
  // After Stop the rail's Now dot goes at once too (chat-4).
  const stoppedTurns = useStoppedTurns();
  const railActive = !!active && !stoppedTurns.has(active);
  useEffect(() => {
    onTurn?.({ active: railActive, line: railActive ? line : null });
  }, [railActive, line, onTurn]);
  // A conversation switch unmounts this thread: the rail must not keep its last turn.
  useEffect(() => () => onTurn?.({ active: false, line: null }), [onTurn]);
  const agentName = agent?.name ?? "the agent";
  const isDirect = ownDirect || !!direct || readOnly || conversation?.kind === "direct";
  const empty = !loading && !error && state.events.length === 0 && Object.keys(state.deltas).length === 0;

  const title = conversation ? conversationTitle(conversation) : readOnly ? ownerView || "Direct chat" : "Direct chat";
  // (FIX-235, D-479) Every conversation shows the line: who can use the agent and who can read
  // this conversation, from the server's `audience`. The list has one line today; FIX-236
  // appends the emergency-access line, so join what comes.
  const visibility = visibilityLines({
    kind: conversation?.kind ?? "direct",
    ownDirect,
    ownerView: readOnly ? ownerView || "the member" : null,
    audience,
    readerId,
    myRole,
  }).join(" ");
  // (retention-tooltip) The retention note, said once: below xl it is the meta line's inline segment, from xl the
  // ThreadHeader attaches it to the visibility line as its tooltip, so a desktop width never loses the note either.
  const retention = retentionDays ? `Deleted after ${retentionDays} days without activity` : null;
  const segments = [
    ...(isDirect || !conversation ? [] : [kindLabel(conversation.kind)]),
    // (schedules-7) "Schedule · was "Every minute ping", renamed with it", then "Schedule deleted" / "Webhook deleted".
    ...(conversation ? automationNotes(conversation) : []),
    // (chat-1) "Archived 19 Nov 2026 · read only"
    ...(conversation?.archived_at ? [`Archived ${DATE.format(new Date(conversation.archived_at))}`, "read only"] : archived ? ["Archived", "read only"] : []),
    // (FIX-235) The retention note is the one segment that may drop at xl: with the D-479 line the meta no longer
    // fits the 64 px header pinned by agent-page-p5. Since the owner's decision (2026-11-25) it is not lost: from
    // xl it shows as the visibility line's tooltip (`retention` above), below xl it stays inline here.
    ...(retention ? [{ text: retention, className: "xl:hidden" }] : []),
  ];

  return (
    <ChatActionsContext.Provider value={actions}>
      <DropZone className="flex min-h-0 flex-1 flex-col" disabled={readOnly} onFiles={(files) => attachRef.current?.(files)}>
      <section aria-label="Chat" className="flex min-h-0 flex-1 flex-col">
        <ThreadHeader
          title={title}
          visibility={visibility}
          visibilityIcon={isDirect ? "lock" : "people"}
          retention={retention ?? undefined}
          segments={segments}
          live={loading || error ? null : live}
          onBack={onBack}
          actions={
            onGone && !emergency ? (
              <>
                {archived && !readOnly ? <RestoreButton agentId={agentId} convId={convId} /> : null}
                <ConversationActions
                  agentId={agentId}
                  convId={convId}
                  archived={archived}
                  onGone={onGone}
                  onError={setActionErr}
                  rename={ownDirect && !readOnly ? { title } : undefined}
                />
              </>
            ) : null
          }
        />
        {conversation?.automation?.deleted ? (
          <Notice tone="neutral" role="status" className="m-3 shrink-0" data-testid="automation-deleted">
            {conversation.automation.kind === "webhook"
              ? "It was started by a webhook that no longer exists. No new deliveries."
              : "It was started by a schedule that no longer exists. No new runs."}
          </Notice>
        ) : null}
        {actionErr ? (
          <Notice tone="danger" role="alert" className="m-3 shrink-0">
            {actionErr}
          </Notice>
        ) : null}
        {loading ? (
          <div className="flex-1 p-4">
            <Loading />
          </div>
        ) : error ? (
          <div className="flex-1 p-4">
            <ErrorState error={error} />
          </div>
        ) : (
          <DetailsReadable.Provider value={!emergency}>
            <TranscriptView
              jump={jump}
              onJumpMissing={onMissing}
              state={state}
              wsId={wsId}
              base={base}
              convId={convId}
              agent={agent}
              active={!!active}
              sent={sent}
              after={
                readOnly || archived ? null : (
                  <FirstSuccessCards
                    events={state.events}
                    conversation={conversation ?? direct}
                    agentName={agentName}
                    wsId={wsId}
                    agentId={agentId}
                    onOpenConversation={onOpenConversation}
                    onSeeWhatItDid={onSeeWhatItDid}
                    onTry={(t) => draftRef.current?.(t)}
                  />
                )
              }
              empty={
                empty ? (
                  noModel ? (
                    // (D-414, access-3) No AI key at all: the empty chat says so, with the one action for this viewer.
                    <NoModelCard agentId={agentId} agentName={agentName} wsId={wsId} base={base} />
                  ) : (
                    <div className="mx-auto flex max-w-sm flex-col items-center gap-2 text-center">
                      <Avatar name={agent?.name ?? "Agent"} url={agent?.avatarUrl} tintKey={agent?.id} size={72} />
                      <h3 className="font-display text-lg font-semibold text-ink">Say hello to {agent?.name ?? "the agent"}</h3>
                      {agent?.handle ? <p className="text-sm text-ink-2">@{agent.handle}</p> : null}
                      {/* (FIX-235, D-479) The same visibility line, once, under the greeting. */}
                      <p className="text-xs text-muted">{visibility}</p>
                    </div>
                  )
                ) : undefined
              }
            />
          </DetailsReadable.Provider>
        )}
        {missing ? (
          <Notice role="status" className="mx-3 mb-2 shrink-0 md:mx-5">
            Message not available.
          </Notice>
        ) : null}
        {readOnly ? (
          <div className="shrink-0 space-y-2 border-t border-line p-3 md:px-5">
            {stopErr && !emergency ? (
              <p role="alert" className="text-sm text-danger-ink">
                {stopErr}
              </p>
            ) : null}
            {emergency ? (
              // (FIX-236) Reading through emergency access: the reader's banner above the page says
              // until when; the thread says why it is read-only and that nothing here may act.
              <Notice role="note" data-testid="emergency-thread-notice">
                Read-only. You hold emergency read access: everything you open is recorded, and you can read, not act.
              </Notice>
            ) : (
              <Notice role="note" className="flex flex-wrap items-center gap-2">
                <p className="min-w-0 flex-1">
                  Read-only view. This is {ownerView || "another member"}&apos;s direct conversation. You can read it because you own this workspace; your access
                  is recorded in the audit log. You can stop its turns but cannot write in it.
                </p>
                {active ? (
                  <Button
                    type="button"
                    variant="outline"
                    size="sm"
                    onClick={() => {
                      setStopErr(null);
                      chatApi.abort(active).then(() => markStopped(active)).catch((e: unknown) => setStopErr(e instanceof ApiError ? e.message : "Could not stop the turn."));
                    }}>
                    Stop
                  </Button>
                ) : null}
              </Notice>
            )}
          </div>
        ) : archived ? (
          // (chat-1) An archived conversation is read-only: no composer, one sentence and Restore in the header.
          <div className="shrink-0 border-t border-line p-3 md:px-5">
            <Notice role="note">This conversation is archived. Restore it to write again.</Notice>
          </div>
        ) : (
          <>
            <AccountsBanner workspaceId={wsId} agent={{ id: agentId, name: agentName }} base={base} />
            <TemplateUpdateLine wsId={wsId} agentId={agentId} base={base} />
          {!canWrite ? (
            // Only a missing AI key gets here: the composer gives way to it (the action is in the card above, or in the header).
            <NoModelBar agentId={agentId} agentName={agentName} />
          ) : (
          <Composer
            agentId={agentId}
            convId={convId}
            base={base}
            agentName={agentName}
            hosted={agentKind === "hosted"}
            activeTurn={active}
            state={state}
            autoFocus={empty}
            reply={reply}
            onClearReply={() => setReply(null)}
            onRestoreReply={setReply}
            attachRef={attachRef}
            initialDraft={initialDraft}
            onDraftUsed={onDraftUsed}
            draftRef={draftRef}
            onSent={() => setSent((n) => n + 1)}
          />
          )}
          </>
        )}
      </section>
      </DropZone>
    </ChatActionsContext.Provider>
  );
}
