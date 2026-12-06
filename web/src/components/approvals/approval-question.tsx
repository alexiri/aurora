"use client";

// (P5-UX-16, D-348, D-353, C-982, C-983, docs/14 §Agents, accounts and access §5) The one card an approval is shown in,
// on the Approvals page and in the conversation where the agent paused: the sentence ("Daneel wants to comment on an
// issue in Linear"), the app's details, the account, when it expires and three answers: Allow once, Always allow (only
// where the server says `can_always_allow`) and Block. People who may not answer read who will.
import Link from "next/link";
import { useEffect, useRef, useState } from "react";

import { ParkedChip, ParkedNote } from "@/components/approvals/parked";
import { Avatar } from "@/components/agent-avatar";
import { Button } from "@/components/ui/button";
import { ConfirmDialog } from "@/components/ui/confirm-dialog";
import { QuotedBlock } from "@/components/ui/quoted-block";
import { countdown, type Approval, type Decision } from "@/lib/api/approvals";
import { useOrgMemberOnly } from "@/lib/nav/org-member";
import { wsRoutes, orgRoutes } from "@/lib/routes";
import { cn } from "@/lib/utils";
import { orList } from "@/lib/who-can";

/** "Daneel wants to comment on an issue in Linear": strong agent, action and app (React text nodes only). */
export function Sentence({ a }: { a: Approval }) {
  const { agent, action, app } = a.sentence;
  return (
    <>
      <strong className="font-semibold">{agent.name}</strong> wants to <strong className="font-semibold">{action}</strong>
      {app ? (
        <>
          {" "}
          in <strong className="font-semibold">{app.name}</strong>
        </>
      ) : null}
    </>
  );
}

/** "comments, discussions and replies" -> "Comments, discussions and replies": what a tool covers, to start a sentence. */
export const sentenceCase = (s: string): string => (s.length > 0 ? s[0]!.toUpperCase() + s.slice(1).replace(/\.$/, "") : s);

/** "Always allow: Comment" when the server names the tool the allowance would cover (C-1265); "Always allow" otherwise. */
export function alwaysLabel(a: Pick<Approval, "always_allow">): string {
  const name = a.always_allow?.tool?.name;
  return name ? `Always allow: ${name}` : "Always allow";
}

/**
 * (P6-GL2-4C, C-1264) The card of a request no route describes lists Method, Path and then Query / Body (or a GraphQL
 * Document) as the server wrote them. The server says so with `summary.raw`; an older approval has none and is not raw,
 * and a package's rows named Method and Path never make a raw card.
 */
export function isRawCard(a: Pick<Approval, "summary">): boolean {
  return a.summary?.raw === true;
}

/** The fixed last line of a push card (`09 §3.4`). */
export const PUSH_FIXED_LINE = "A forced update looks like any update; no file is shown.";
export const isPushList = (value: string): boolean => value.split("\n").at(-1) === PUSH_FIXED_LINE;

/**
 * (P6-GL2-4B, SEC-199, D-575) A push card: one row per branch or tag, "created x", "updated x", "deleted x" or "moved x to
 * another commit". A deleted or moved row is in the danger tone **and** says the word. Names are untrusted plain text, each whole
 * and wrapping. The fixed line and the unreadable-push sentence are plain notes.
 */
function PushRows({ text }: { text: string }) {
  const lines = text.split("\n");
  const note = lines.pop();
  const rows = lines.map((l) => /^(created|updated|deleted) (.+)$/s.exec(l) ?? /^(moved) (.+) to another commit$/s.exec(l));
  return (
    <div className="min-w-0 space-y-1" data-testid="push-rows">
      <ul className="min-w-0 space-y-1">
        {lines.map((l, i) => {
          const m = rows[i];
          if (!m) return <li key={i} className="break-words text-ink-2">{l}</li>;
          const danger = m[1] === "deleted" || m[1] === "moved";
          return (
            <li key={i} className={cn("flex min-w-0 flex-wrap items-baseline gap-x-2", danger && "font-medium text-danger-ink")} data-tone={danger ? "danger" : undefined}>
              <span className="shrink-0">{m[1]}</span>
              <span className="min-w-0 break-all font-mono text-xs">{m[2]}</span>
              {m[1] === "moved" ? <span className="shrink-0">to another commit</span> : null}
            </li>
          );
        })}
      </ul>
      <p className="text-xs text-ink-2">{note}</p>
    </div>
  );
}

const RULE_LINK_CLASS = "font-medium text-link underline";

/**
 * Where an organization rule is edited: the organization's Internet access; for a member, who doesn't see Manage
 * (D-508(e)), the workspace's, which shows what applies from above.
 */
function OrgRuleLink({ org, ws, name }: { org: string; ws: string; name: string }) {
  const member = useOrgMemberOnly(org);
  return (
    <Link href={member ? wsRoutes(org, ws).internetAccess() : orgRoutes(org).internetAccess()} className={RULE_LINK_CLASS}>
      {name}
    </Link>
  );
}

export interface ApprovalQuestionProps {
  approval: Approval;
  now: number;
  /** Allow once / Block, or Always allow (`always`). */
  onDecide: (d: Decision, always?: boolean) => void;
  pending: boolean;
  message?: string;
  /** `?focus=<id>` (a notification's link): scrolled into view and outlined. */
  focused?: boolean;
  /** Whether the viewer may answer (`can_approve`); others read who will. */
  canApprove: boolean;
  /** The people who may answer, for "Waiting for …". */
  approvers?: string[];
  org: string;
  ws: string;
  /** The conversation's compact variant. */
  compact?: boolean;
  /** False for a sample (no countdown). */
  showExpiry?: boolean;
  /** False for a sample (no method and address line). */
  showRequest?: boolean;
}

export function ApprovalQuestion({ approval: a, now, onDecide, pending, message, focused = false, canApprove, approvers = [], org, ws, compact = false, showExpiry = true, showRequest = true }: ApprovalQuestionProps) {
  const [confirming, setConfirming] = useState(false);
  const ref = useRef<HTMLDivElement>(null);
  useEffect(() => {
    if (focused) ref.current?.scrollIntoView?.({ block: "center" });
  }, [focused]);
  const left = countdown(a.deadline, now);
  // Several proposed texts in one card are each closed to a few lines.
  const blocks = a.summary.fields.filter((f) => f.block).length;
  const raw = isRawCard(a);
  return (
    <div ref={ref} id={`approval-${a.id}`} tabIndex={focused ? -1 : undefined} aria-current={focused ? "true" : undefined} className="space-y-3 text-ink outline-none">
      <div className="flex flex-wrap items-center gap-x-2 gap-y-1 text-sm">
        <Avatar name={a.sentence.agent.name} tintKey={a.sentence.agent.id} size={24} />
        {a.agent ? <span className="font-mono text-muted">@{a.agent.handle}</span> : null}
        {a.parked ? <ParkedChip /> : null}
        {left && showExpiry ? <span className="ml-auto font-medium tabular-nums text-pending-ink">Expires in {left}</span> : null}
      </div>
      <p className={cn("font-display font-medium", compact ? "text-base" : "text-xl")}>
        <Sentence a={a} />
      </p>
      {a.summary.text ? <p className="whitespace-pre-wrap text-sm text-ink-2">{a.summary.text}</p> : null}
      {raw && a.tool?.name ? (
        <p className="-mt-2 text-sm text-ink-2" data-testid="raw-subtitle">
          {a.tool.name}
          {a.asked_by && "always" in a.asked_by && a.asked_by.always === true ? " · always asks" : ""}
        </p>
      ) : null}
      <dl className="grid grid-cols-[max-content_minmax(0,1fr)] gap-x-4 gap-y-1 text-sm">
        {a.summary.fields.map((f, i) =>
          raw ? (
            // (P6-GL2-4B, SEC-201) A request no route describes: each row whole. Method and Path are untrusted plain text in
            // a monospace value; Query and Body are quoted blocks, never cut.
            f.label === "Method" || f.label === "Path" ? (
              <div key={i} className="contents">
                <dt className="text-muted">{f.label}</dt>
                <dd className="min-w-0 break-all font-mono text-xs">{f.value}</dd>
              </div>
            ) : f.block || f.label === "Query" || f.label === "Body" || f.label === "Document" ? (
              <div key={i} className="col-span-2 min-w-0 space-y-1">
                <dt className="text-muted">{f.label}</dt>
                <dd className="min-w-0">
                  <QuotedBlock label={f.label} heading={f.block?.heading} text={f.value} lines={f.block?.lines ?? f.value.split("\n").length} note={f.block?.note} compact={blocks > 1} />
                </dd>
              </div>
            ) : (
              <div key={i} className="contents">
                <dt className="text-muted">{f.label}</dt>
                <dd className="break-words">{f.value}</dd>
              </div>
            )
          ) : f.block && isPushList(f.value) ? (
            <div key={i} className="col-span-2 min-w-0 space-y-1">
              <dt className="text-muted">{f.label}</dt>
              <dd className="min-w-0">
                <PushRows text={f.value} />
              </dd>
            </div>
          ) : f.block ? (
            // (P6-CARD-4) A proposed text takes the card's whole width, in its own bounded box.
            <div key={i} className="col-span-2 min-w-0 space-y-1">
              <dt className="text-muted">{f.label}</dt>
              <dd className="min-w-0">
                <QuotedBlock label={f.label} heading={f.block.heading} text={f.value} lines={f.block.lines} note={f.block.note} compact={blocks > 1} />
              </dd>
            </div>
          ) : (
            <div key={i} className="contents">
              <dt className="text-muted">{f.label}</dt>
              <dd className="break-words">{f.value}</dd>
            </div>
          ),
        )}
        {a.sentence.account ? (
          <div className="contents">
            <dt className="text-muted">Account</dt>
            <dd className="break-words">{a.sentence.account.name}</dd>
          </div>
        ) : null}
      </dl>
      {showRequest && !raw ? (
        <p className="flex min-w-0 flex-wrap items-center gap-2 rounded-control bg-canvas px-3 py-2 font-mono text-xs text-ink-2">
          <span className="rounded bg-subtle px-1.5 py-0.5 font-semibold text-ink">{a.method}</span>
          <span className="min-w-0 break-all">
            {a.host}
            {a.path}
          </span>
        </p>
      ) : null}
      {a.parked ? <ParkedNote /> : null}
      {a.asked_by?.kind === "rule" ? (
        <p className="text-sm text-ink-2" data-testid="asked-by-rule">
          Asked by the rule{" "}
          {a.asked_by.scope === "organization" ? (
            <OrgRuleLink org={org} ws={ws} name={a.asked_by.rule_name} />
          ) : (
            <Link href={wsRoutes(org, ws).internetAccess()} className={RULE_LINK_CLASS}>
              {a.asked_by.rule_name}
            </Link>
          )}
          .
        </p>
      ) : null}
      {a.asked_by?.kind === "package" && !(canApprove && !a.can_always_allow && "always" in a.asked_by && a.asked_by.always === true) ? (
        // (P6-GL2-4C) Said once: a hold that always asks says it under the buttons, so not here as well.
        <p className="text-sm text-ink-2" data-testid="asked-by-package">
          This app asks before this action.
        </p>
      ) : null}
      {a.context_label ? (
        <p className="text-xs text-muted" data-testid="context-label">
          Run: {a.context_label}
        </p>
      ) : null}
      {message ? (
        <p role="alert" className="rounded-control border border-pending-line bg-pending-panel p-3 text-sm text-pending-ink">
          {message}
        </p>
      ) : null}
      {canApprove ? (
        // At 390 px: Allow once and Block side by side, Always allow under them (44 px targets).
        <div className="grid grid-cols-2 items-center gap-2 sm:flex sm:flex-wrap">
          <Button data-approval-key="allow-once" className="min-h-11 sm:min-h-10" size={compact ? "default" : "lg"} variant="approve" disabled={pending} onClick={() => (a.parked ? setConfirming(true) : onDecide("approve"))}>
            Allow once
          </Button>
          {a.can_always_allow ? (
            <div className="col-span-2 order-last space-y-1 sm:order-none sm:col-auto">
              <Button className="min-h-11 w-full sm:min-h-10 sm:w-auto" size={compact ? "default" : "lg"} variant="outline" disabled={pending} onClick={() => onDecide("approve", true)}>
                {alwaysLabel(a)}
              </Button>
              {a.always_allow?.covers ? (
                <p className="text-xs text-ink-2" data-testid="always-covers">
                  {sentenceCase(a.always_allow.covers)}.
                </p>
              ) : null}
            </div>
          ) : null}
          {!a.can_always_allow && a.asked_by && "always" in a.asked_by && a.asked_by.always === true ? (
            <span className="col-span-2 order-last text-xs text-ink-2 sm:order-none sm:col-auto" data-testid="always-asks">
              This app always asks before this action.
            </span>
          ) : null}
          <Button data-approval-key="block" className="min-h-11 sm:min-h-10" size={compact ? "default" : "lg"} variant="outline" disabled={pending} onClick={() => onDecide("deny")}>
            Block
          </Button>
          {a.asked_by?.kind === "rule" ? <span className="col-span-2 order-last text-xs text-muted sm:order-none sm:col-auto">Always allow is not offered for a rule&apos;s question.</span> : null}
        </div>
      ) : (
        <p role="status" className="text-sm text-ink-2">
          {approvers.length > 0 ? `Waiting for ${orList(approvers)}` : "Waiting for an approver"}
        </p>
      )}
      {a.parked ? (
        <ConfirmDialog
          open={confirming}
          onOpenChange={setConfirming}
          title="Allow this request once?"
          description="The agent's request goes through now. Asking again needs a new approval."
          confirmLabel="Allow once"
          busy={pending}
          onConfirm={() => {
            setConfirming(false);
            onDecide("approve");
          }}
        >
          <ParkedNote className="text-sm text-ink-2" />
        </ConfirmDialog>
      ) : null}
    </div>
  );
}

/**
 * What Always allow did, in the words of the board: "Daneel will no longer ask before creating issues in Linear.
 * Change this on Daneel's Access tab." with the number of other requests it let through.
 */
export function AlwaysAllowedNote({ agentName, agentHandle, action, appName, alsoApproved, org, ws, className, covers }: { agentName: string; agentHandle?: string; action: string; appName?: string; alsoApproved: number; org: string; ws: string; className?: string; covers?: string | null }) {
  const accessHref = agentHandle ? wsRoutes(org, ws).agent(agentHandle, { tab: "access" }) : wsRoutes(org, ws).accounts();
  return (
    <p className={cn("text-sm text-ink-2", className)} data-testid="always-allowed">
      {covers ? (
        // (C-1265) What the allowance covers is the tool's: "will no longer ask before: comments, discussions and replies …".
        <>
          {agentName} will no longer ask before: {covers.replace(/\.$/, "")}.
        </>
      ) : (
        <>
          {agentName} will no longer ask before it wants to {action}
          {appName ? ` in ${appName}` : ""}.
        </>
      )}
      {alsoApproved > 0 ? ` ${alsoApproved} other waiting ${alsoApproved === 1 ? "request" : "requests"} of the same kind went ahead too.` : ""} Change this on{" "}
      <Link href={accessHref} className="font-medium text-link underline">
        {agentName}&apos;s Apps &amp; access tab
      </Link>
      .
    </p>
  );
}
