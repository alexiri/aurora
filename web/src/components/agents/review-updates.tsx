"use client";

import { useEffect, useState } from "react";

import { ReviewChangesDialog } from "@/components/templates/review-changes-dialog";
import { Button } from "@/components/ui/button";
import { Dialog, DialogClose, DialogContent } from "@/components/ui/dialog";
import {
  agentTemplateKeys,
  useAgentTemplate,
} from "@/lib/api/agent-templates";
import { useQueryClient } from "@tanstack/react-query";

/**
 * (FIX-251, D-488(a)) **Review updates**, the Agents page's walkthrough: each agent that needs an
 * update, one review at a time in the order given. An agent whose offer is gone by the time it is
 * read (applied elsewhere, the template withdrawn) is skipped; closing a review — applied, skipped
 * or stale — moves to the next agent, and the last close ends the walkthrough. Every offer is read
 * fresh from the agent's own template status, so what each review shows is what an apply checks.
 */
export function ReviewUpdates({
  agents,
  agentBaseOf,
  onClose,
}: {
  agents: ReadonlyArray<{ id: string; name: string; handle: string }>;
  /** The per-agent base the review's **Give access** links open (the agent's Access tab). */
  agentBaseOf: (handle: string) => string;
  /** The walkthrough is over: every agent given has been reviewed or skipped. */
  onClose: () => void;
}) {
  const [index, setIndex] = useState(0);
  const done = () => setIndex((i) => i + 1);
  const agent = agents[index];
  useEffect(() => {
    if (index >= agents.length) onClose();
  }, [index, agents.length, onClose]);
  if (!agent) return null;
  return (
    <ReviewUpdatesStep
      key={agent.id}
      agent={agent}
      agentBase={agentBaseOf(agent.handle)}
      remaining={agents.length - index}
      onDone={done}
      onStop={onClose}
    />
  );
}

/** One step: the agent's offer, read fresh; the review dialog when there is one, a skip otherwise. */
function ReviewUpdatesStep({
  agent,
  agentBase,
  remaining,
  onDone,
  onStop,
}: {
  agent: { id: string; name: string; handle: string };
  agentBase: string;
  /** How many agents are still to review, this one included. */
  remaining: number;
  onDone: () => void;
  /** The person stops the walkthrough (while an offer is still being read). */
  onStop: () => void;
}) {
  const { status, read, update } = useFreshOffer(agent.id);
  const qc = useQueryClient();
  // Nothing to review here (the offer is gone, or the status failed to read): the step is over.
  useEffect(() => {
    if (read && (status.isError || !update)) onDone();
  }, [read, status.isError, update, onDone]);
  // (C-1112) A 409 `template_version_changed`: the offer moved on while the person reviewed.
  // The next read answers with the fresh one; this agent's review is over for now.
  const onStale = () => {
    void qc.invalidateQueries({ queryKey: agentTemplateKeys.status(agent.id) });
    onDone();
  };
  if (!read || !update) {
    return (
      <ReadingDialog
        title="Review updates"
        description={`Reading the update for ${agent.name} — ${remaining} to review.`}
        message={status.isError ? "The update could not be read just now." : `Reading ${agent.name}'s update…`}
        closeLabel="Stop for now"
        onClose={onStop}
      />
    );
  }
  return (
    <OfferReview
      agent={agent}
      templateName={status.data?.template?.name ?? ""}
      offer={update}
      agentBase={agentBase}
      onStale={onStale}
      onClose={onDone}
    />
  );
}

/**
 * (D-520) One agent's review, opened where the person is (the chat's line, the header's mark). It reads the offer
 * fresh, then shows the review; an offer gone by then says the agent is up to date. After a 409
 * `template_version_changed` it reads again and reopens on the fresh offer, saying the template moved on.
 */
export function ReviewAgentUpdate({
  agent,
  agentBase,
  onClose,
}: {
  agent: { id: string; name: string };
  agentBase: string;
  onClose: () => void;
}) {
  const { status, read, update } = useFreshOffer(agent.id);
  const qc = useQueryClient();
  const [rereading, setRereading] = useState(false);
  const [stale, setStale] = useState(false);
  // A review that was on screen and whose offer then went away was applied or skipped here: it closes, and never
  // turns into "is up to date" on the way out (the apply's own close may not run once its dialog has unmounted).
  const [shown, setShown] = useState(false);
  const open = read && !rereading && !!update;
  if (open && !shown) setShown(true);
  const finished = shown && read && !rereading && !update;
  useEffect(() => {
    if (finished) onClose();
  }, [finished, onClose]);
  const onStale = () => {
    setRereading(true);
    setShown(false);
    setStale(true);
    void qc.invalidateQueries({ queryKey: agentTemplateKeys.status(agent.id) }).finally(() => setRereading(false));
  };

  if (finished) return null;
  if (!open) {
    const reading = !read || rereading;
    return (
      <ReadingDialog
        title="Review changes"
        message={
          reading
            ? `Reading ${agent.name}'s update…`
            : status.isError
              ? "The update could not be read just now."
              : `${agent.name} is up to date.`
        }
        closeLabel="Close"
        onClose={onClose}
      />
    );
  }
  return (
    <OfferReview
      agent={agent}
      templateName={status.data?.template?.name ?? ""}
      offer={update!}
      agentBase={agentBase}
      stale={stale}
      onStale={onStale}
      onClose={onClose}
    />
  );
}

/** The agent's offer as the server has it now: `read` turns true once the read made on mount has answered. */
function useFreshOffer(agentId: string) {
  const status = useAgentTemplate(agentId, { fresh: true });
  const read = status.isFetchedAfterMount;
  return { status, read, update: status.data?.update ?? null };
}

/** The review itself, keyed on the offer's content: another offer starts with its own ticks and choices. */
function OfferReview({
  agent,
  ...props
}: Omit<Parameters<typeof ReviewChangesDialog>[0], "agentId" | "agentName"> & { agent: { id: string; name: string } }) {
  return <ReviewChangesDialog key={props.offer.content_sha256} agentId={agent.id} agentName={agent.name} {...props} />;
}

/** The small dialog shown while an offer is read, and when there is nothing to review. */
function ReadingDialog({
  title,
  description,
  message,
  closeLabel,
  onClose,
}: {
  title: string;
  description?: string;
  message: string;
  closeLabel: string;
  onClose: () => void;
}) {
  return (
    <Dialog open onOpenChange={(o) => !o && onClose()}>
      <DialogContent
        title={title}
        description={description}
        size="sm"
        footer={
          <DialogClose asChild>
            <Button variant="outline">{closeLabel}</Button>
          </DialogClose>
        }
      >
        <p className="text-sm text-ink-2" role="status" data-testid="review-updates-reading">
          {message}
        </p>
      </DialogContent>
    </Dialog>
  );
}
