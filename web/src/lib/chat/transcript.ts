import type { Conversation, Followup, SendResult, TranscriptEvent } from "@/lib/api/conversations";
import { SOMETHING_WENT_WRONG } from "@/lib/labels";

export interface Delta {
  turnId: string;
  messageId: string;
  text: string;
}

export interface TranscriptState {
  /** Durable events ordered by seq, deduplicated. */
  events: TranscriptEvent[];
  lastSeq: number;
  /** Ephemeral partial answers keyed by message id. */
  deltas: Record<string, Delta>;
  /** Latest activity line per turn. */
  activity: Record<string, string>;
  /** (C-1286) How often `details.changed` came for a turn: an open view re-reads its details. */
  details?: Record<string, number>;
  /** (P6-DETAILS) The thinking of a running turn, block by block, from `thinking.delta`: shown until the stored detail covers it. */
  thinking?: Record<string, ThinkingBlock[]>;
  /** Attachments whose bytes are gone (C-196), by id: rendered as an "expired" chip, never a link. Optional so older fixtures stay valid. */
  purged?: Record<string, PurgeReason>;
}

export interface ThinkingBlock {
  text: string;
  /** Something else came after it: the next delta starts a new block. */
  done: boolean;
}

export type PurgeReason = "retention" | "deleted";

export const emptyTranscript: TranscriptState = { events: [], lastSeq: 0, deltas: {}, activity: {}, purged: {} };

const str = (v: unknown): string => (typeof v === "string" ? v : "");

/** Apply one event (history or stream). Unknown types are ignored; durable events dedupe by seq. */
export function applyEvent(state: TranscriptState, ev: TranscriptEvent): TranscriptState {
  const p = ev.payload ?? {};
  if (ev.seq === null || ev.seq === undefined) {
    if (ev.type === "text.delta") {
      const messageId = str(p.message_id);
      if (!messageId) return state;
      state = closeThinking(state, str(p.turn_id));
      const prev = state.deltas[messageId];
      return {
        ...state,
        deltas: { ...state.deltas, [messageId]: { turnId: str(p.turn_id), messageId, text: (prev?.text ?? "") + str(p.delta) } },
      };
    }
    if (ev.type === "activity") {
      return { ...state, activity: { ...state.activity, [str(p.turn_id)]: str(p.line) } };
    }
    if (ev.type === "details.changed") {
      const turnId = str(p.turn_id);
      return { ...state, details: { ...state.details, [turnId]: (state.details?.[turnId] ?? 0) + 1 } };
    }
    if (ev.type === "thinking.delta") {
      const turnId = str(p.turn_id);
      const blocks = state.thinking?.[turnId] ?? [];
      const open = blocks.length > 0 && !blocks[blocks.length - 1].done ? blocks[blocks.length - 1] : null;
      const next = { text: (open?.text ?? "") + str(p.delta), done: false };
      return { ...state, thinking: { ...state.thinking, [turnId]: [...(open ? blocks.slice(0, -1) : blocks), next] } };
    }
    return state; // unknown ephemerals are not rendered
  }
  // A redacted event keeps its seq; a refreshed copy replaces the stale one (RFE-010).
  if (state.events.some((e) => e.seq === ev.seq)) {
    const stale = state.events.find((e) => e.seq === ev.seq);
    if (stale && p.redacted === true && stale.payload.redacted !== true) {
      return { ...state, events: state.events.map((e) => (e.seq === ev.seq ? ev : e)) };
    }
    return state;
  }
  const events = [...state.events, ev].sort((a, b) => (a.seq as number) - (b.seq as number));
  let { deltas, activity } = state;
  if (ev.type === "text") {
    const rest = { ...deltas };
    delete rest[str(p.message_id)];
    deltas = rest;
  } else if (ev.type === "turn.finished") {
    const turnId = str(p.turn_id);
    deltas = Object.fromEntries(Object.entries(deltas).filter(([, d]) => d.turnId !== turnId));
    const a = { ...activity };
    delete a[turnId];
    activity = a;
  }
  const next = { ...state, events, lastSeq: Math.max(state.lastSeq, ev.seq), deltas, activity };
  if (ev.type === "text" || ev.type === "tool.started") return closeThinking(next, str(p.turn_id));
  if (ev.type === "turn.finished" && next.thinking?.[str(p.turn_id)]) {
    const thinking = { ...next.thinking };
    delete thinking[str(p.turn_id)];
    return { ...next, thinking };
  }
  return next;
}

/** The turn's last block of thinking is over. */
function closeThinking(state: TranscriptState, turnId: string): TranscriptState {
  const blocks = state.thinking?.[turnId];
  const last = blocks?.[blocks.length - 1];
  if (!blocks || !last || last.done) return state;
  return { ...state, thinking: { ...state.thinking, [turnId]: [...blocks.slice(0, -1), { ...last, done: true }] } };
}

export function applyEvents(state: TranscriptState, evs: TranscriptEvent[]): TranscriptState {
  return evs.reduce(applyEvent, state);
}

/** Resume: fetch every durable event after `afterSeq`, paging until exhausted. */
export async function loadHistory(
  fetchPage: (afterSeq: number) => Promise<{ items: TranscriptEvent[]; last_seq: number; purged_attachments?: { id: string; reason: string }[] }>,
  state: TranscriptState = emptyTranscript,
): Promise<TranscriptState> {
  let s = state;
  for (let guard = 0; guard < 1000; guard++) {
    const page = await fetchPage(s.lastSeq);
    if (page.items.length === 0) break;
    const before = s.lastSeq;
    s = applyEvents(s, page.items);
    if (page.purged_attachments?.length) {
      const purged = { ...s.purged };
      for (const p of page.purged_attachments) purged[p.id] = p.reason === "deleted" ? "deleted" : "retention";
      s = { ...s, purged };
    }
    if (s.lastSeq <= before || s.lastSeq >= page.last_seq) break;
  }
  return s;
}

export const STREAM_EVENT_TYPES = [
  "turn.queued", "turn.started", "text.delta", "thinking.delta", "activity", "details.changed", "text",
  "tool.started", "tool.finished", "correction", "message.joined", "message.sent_now",
  "followup.steer_requested", "followup.steer_failed", "followup.edited", "followup.cancelled", "turn.send_now_failed",
  "approval.pending", "approval.decided", "approval.expired",
  "action_approval.pending", "action_approval.decided", "attachment", "notice", "error", "turn.finished",
  // (P5-MEMORY-4, C-1172) What the agent remembered, or could not.
  "memory.saved", "memory.refused",
  // (FIX-253, part B) What the idle harness child did after the turn.
  "after_turn.text", "after_turn.tool", "after_turn.tool_end",
  "event.redacted",
] as const;

export function parseStreamEvent(raw: string): TranscriptEvent | null {
  try {
    const v = JSON.parse(raw) as TranscriptEvent;
    if (v && typeof v.type === "string" && typeof v.payload === "object") return v;
  } catch {
    /* ignore malformed frames */
  }
  return null;
}

/**
 * Id of the turn currently in flight (queued/started without turn.finished), or the conversation's active turn.
 * (FIX-364) A follow-up's `turn.queued` (it carries `followup_of`) is not a turn: it never gets a `turn.finished`
 * (it is joined, cancelled, or promoted into a new turn whose own `turn.queued` has `promoted_from`), so it never
 * opens one — otherwise the chat showed "Working…" forever after any message sent while the agent worked.
 */
export function activeTurnId(state: TranscriptState, conv?: Pick<Conversation, "active_turn"> | null): string | null {
  const open: string[] = [];
  for (const e of state.events) {
    const id = str(e.payload.turn_id);
    if (!id) continue;
    if (e.type === "turn.queued" && str(e.payload.followup_of) !== "") continue;
    if (e.type === "turn.queued" || e.type === "turn.started") {
      if (!open.includes(id)) open.push(id);
    } else if (e.type === "turn.finished") {
      const i = open.indexOf(id);
      if (i >= 0) open.splice(i, 1);
    }
  }
  if (open.length) return open[open.length - 1];
  if (state.events.length === 0 && conv?.active_turn) return conv.active_turn.id;
  return null;
}

/** Composer outcome of POST /messages (C-25: exactly one of turn / followup). */
export type SendOutcome = { kind: "turn"; turnId: string } | { kind: "followup"; followup: Followup } | { kind: "unknown" };

export function classifySend(res: SendResult): SendOutcome {
  if (res.turn) return { kind: "turn", turnId: res.turn.id };
  if (res.followup) return { kind: "followup", followup: res.followup };
  return { kind: "unknown" };
}

/**
 * (FIX-225, C-1154) The seq of the latest event that changes the list of waiting follow-ups: a follow-up was queued,
 * joined, steered, edited, cancelled or its steer failed, a send-now failed, or a turn ended (its follow-ups run next).
 * The composer refetches `GET …/followups` whenever this number changes. 0 when there is none.
 */
export function followupSignal(state: TranscriptState): number {
  let seq = 0;
  for (const e of state.events) {
    const t = e.type;
    const changes =
      t.startsWith("followup.") ||
      t === "message.joined" ||
      t === "message.sent_now" ||
      t === "turn.send_now_failed" ||
      t === "turn.finished" ||
      (t === "turn.queued" && str(e.payload.followup_of) !== "");
    if (changes && typeof e.seq === "number") seq = Math.max(seq, e.seq);
  }
  return seq;
}

/** What a send-now that did nothing came to, per turn (the latest `turn.send_now_failed`): shown on that turn's queued rows. */
export function sendNowFailures(state: TranscriptState): Map<string, "nothing_running" | "unsupported"> {
  const out = new Map<string, "nothing_running" | "unsupported">();
  for (const e of state.events) {
    if (e.type !== "turn.send_now_failed") continue;
    const o = str(e.payload.outcome);
    if (o === "nothing_running" || o === "unsupported") out.set(str(e.payload.turn_id), o);
  }
  return out;
}

/** Approval status derived from the durable decided/expired events. */
export interface ApprovalStatus {
  status: "pending" | "approve" | "deny" | "expired";
  by?: string;
  /** (P4-011B-4, C-825) The approval was parked: the agent stopped waiting. */
  parked?: boolean;
  /** (C-825) Approved and parked: the agent's repeat is welcome until this time. */
  resumeExpiresAt?: string;
  /** (C-825) `approval.expired { reason: "resume_window" }`: approved, but the repeat never came. */
  windowEnded?: boolean;
}

export function approvalStatus(state: TranscriptState, approvalId: string): ApprovalStatus {
  let out: ApprovalStatus = { status: "pending" };
  let parked = false;
  for (const e of state.events) {
    if (str(e.payload.approval_id) !== approvalId) continue;
    if (e.type === "approval.pending") parked = e.payload.parked === true;
    if (e.type === "approval.expired") {
      if (str(e.payload.reason) === "resume_window") out = { ...out, windowEnded: true };
      else if (out.status === "pending") out = { status: "expired" };
    }
    if (e.type === "approval.decided" && out.status === "pending") {
      const d = str(e.payload.decision);
      out = {
        status: d === "deny" || d === "denied" ? "deny" : "approve",
        by: str(e.payload.decided_by_label) || undefined,
        resumeExpiresAt: str(e.payload.resume_expires_at) || undefined,
      };
    }
  }
  return parked ? { ...out, parked } : out;
}

/** Where an error link goes: the Credentials page (with `?tab=`), or a tab of the agent page the chat sits on (C-506). */
export type ErrorLinkPath = "credentials" | "computer" | "instructions" | "access";

export interface ErrorLink {
  label: string;
  path: ErrorLinkPath;
  /** `?tab=` of the Credentials page. */
  tab?: string;
  /** Only workspace owners get the link (the Access tab's readiness is `can_own`). */
  ownerOnly?: boolean;
}

export interface ErrorCopy {
  message: string;
  link?: ErrorLink;
  /** A second link next to the first. */
  extra?: ErrorLink;
  /** Show the server `message` (reason counts, never key names, C-501) under the copy. */
  showServerMessage?: boolean;
  /** (P4-ONB-2) The getting-started guide step that fixes it; the block links to it on the Welcome page. */
  guideStep?: "key" | "access" | "model";
}

/** (C-1285) The sentence for a failure nobody can name better; the chat platforms say the same. */
const FAILED_WHILE_WORKING = "Something went wrong while working on that.";

/** (C-1285) A provider or runtime failure: the sentence here, its technical line under Details. */
const failure = (message: string, link?: ErrorLink): ErrorCopy => ({ message, link, showServerMessage: true });

const AI_KEYS: ErrorLink = { label: "Open AI keys", path: "credentials", tab: "llm" };

// A new turn error code needs a sentence here and in the chat line (`10 §Turn lifecycle`).
const ERROR_COPY: Record<string, ErrorCopy> = {
  provider_auth: failure("The AI provider rejected the API key this agent uses.", AI_KEYS),
  provider_quota: failure("The AI key this agent uses has run out of credit or quota.", AI_KEYS),
  provider_rate_limited: failure("The AI provider is limiting requests right now. Try again in a few minutes."),
  provider_overloaded: failure("The AI provider is overloaded right now. Try again in a few minutes."),
  provider_refusal: failure("The AI provider refused to answer this request."),
  harness_failed: failure(FAILED_WHILE_WORKING),
  gateway_refused: failure(FAILED_WHILE_WORKING),
  turn_stalled: failure("The agent stopped making progress."),
  time_limit: failure("The agent ran out of time on this."),
  never_started: failure("The agent's computer did not start on this. Send your message again."),
  agent_restarted: failure("The agent's computer restarted while working. Send your message again."),
  harness_unavailable: failure("No computer that can run this agent is available right now."),
  no_model_key: {
    message: "This agent has no usable AI key.",
    link: { label: "Open AI keys", path: "credentials", tab: "llm" },
    extra: { label: "Agent access", path: "access", ownerOnly: true },
    showServerMessage: true,
    guideStep: "key",
  },
  // (FIX-170, D-372) The agent works without a chosen model when its key serves a chat model, so this is
  // left for a key whose model list could not be read or serves no allowed chat model. The server message says which.
  // The guide link is dropped: the direct link opens this agent's Default model field, which is the fix.
  no_default_model: {
    message: "This agent has an AI key, but Aurora could not pick a model for it.",
    link: { label: "Choose a model", path: "instructions" },
    showServerMessage: true,
  },
  model_not_allowed: { message: "The selected model is not allowed. Choose another model." },
  hosted_disabled: { message: "Hosted agents are not enabled on this instance." },
  turn_finished: { message: "That turn has already finished." },
  sandbox_failed: { message: "The agent's computer failed to start.", link: { label: "Open Computer tab", path: "computer" } },
  start_failed: { message: "The agent's computer failed to start.", link: { label: "Open Computer tab", path: "computer" } },
  // (FIX-025, D-158) Sandbox start failures: the server message carries the specific reason.
  sandbox_start_failed: {
    message: "The agent's computer did not start in time.",
    link: { label: "Open Computer tab", path: "computer" },
    showServerMessage: true,
  },
  supervisor_unreachable: {
    message: "The agent's computer started but could not reach Aurora.",
    link: { label: "Open Computer tab", path: "computer" },
    showServerMessage: true,
  },
  supervisor_boot_failed: {
    message: "The agent's computer started but its agent runtime did not boot.",
    link: { label: "Open Computer tab", path: "computer" },
    showServerMessage: true,
  },
  runner_unavailable: {
    message: "No runner is connected, so the agent's computer cannot start.",
    link: { label: "Open Computer tab", path: "computer" },
    showServerMessage: true,
  },
  pod_refused: {
    message: "The cluster refused to create the agent's computer.",
    link: { label: "Open Computer tab", path: "computer" },
    showServerMessage: true,
  },
  pod_failed: {
    message: "The agent's computer ended while it was starting.",
    link: { label: "Open Computer tab", path: "computer" },
    showServerMessage: true,
  },
  home_volume_unbound: {
    message: "The agent's computer's home volume could not be attached.",
    link: { label: "Open Computer tab", path: "computer" },
    showServerMessage: true,
  },
  image_unavailable: {
    message: "The agent's computer's image could not be pulled.",
    link: { label: "Open Computer tab", path: "computer" },
    showServerMessage: true,
  },
  // (FIX-099, C-581) The runner's capacity answer and the catch-all the API records for any other start failure.
  at_capacity: {
    message: "The cluster has no room to start the agent's computer right now. Try again in a few minutes.",
    link: { label: "Open Computer tab", path: "computer" },
    showServerMessage: true,
  },
  agent_start_failed: {
    message: "The agent's computer failed to start.",
    link: { label: "Open Computer tab", path: "computer" },
    showServerMessage: true,
  },
  harness_unsupported: {
    message: "The agent's computer image does not support this agent's harness.",
    link: { label: "Open Computer tab", path: "computer" },
    showServerMessage: true,
  },
};

/** (P6-MIX-3, C-1212) The turn could not reach the agent's models; restarting its computer is the fix. */
export const MODEL_CONNECTION_CODE = "model_connection_unavailable";
const modelConnectionMessage = (agentName?: string) =>
  `${agentName ? `${agentName}'s` : "The agent's"} computer couldn't reach its AI models. Restart the computer.`;

/** Known code → copy (+ deep link); unknown → generic. `agentName` names the agent where the sentence does. */
export function errorCopy(code: string | null | undefined, fallback?: string, agentName?: string): ErrorCopy {
  if (code === MODEL_CONNECTION_CODE) return { message: modelConnectionMessage(agentName) };
  if (code && ERROR_COPY[code]) return ERROR_COPY[code];
  // Unknown code (WEBX-9): generic main copy; the server's sentence, if any, goes in the secondary line.
  return { message: SOMETHING_WENT_WRONG, showServerMessage: !!fallback };
}
