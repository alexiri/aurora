"use client";

import { useState } from "react";

import { ReviewAgentUpdate } from "@/components/agents/review-updates";
import { Button } from "@/components/ui/button";
import { Notice } from "@/components/ui/notice";
import { useAgentTemplate } from "@/lib/api/agent-templates";
import { useAgents } from "@/lib/api/queries";

/* ---- the viewer's own "Not now" (local storage, with try/catch) ---- */

const notNowKey = (agentId: string) => `aurora.templateUpdate.notNow.${agentId}`;

/** The version this browser put off for the agent; blocked storage reads as none. */
function putOffVersion(agentId: string): string | null {
  try {
    return window.localStorage.getItem(notNowKey(agentId));
  } catch {
    return null;
  }
}

function putOff(agentId: string, version: string): void {
  try {
    window.localStorage.setItem(notNowKey(agentId), version);
  } catch {
    // Storage is blocked: the line stays hidden while this thread is open.
  }
}

/**
 * (D-520) One quiet line above the message box of an agent whose template offers a newer version: **Review changes**
 * opens the review here, **Not now** hides the line for this viewer until a newer version is offered. The thread shows
 * it only where it can be written, so everyone who sees it may apply; a BYO agent has none.
 */
export function TemplateUpdateLine({ wsId, agentId, base }: { wsId: string; agentId: string; base: string }) {
  const agent = useAgents(wsId).data?.items.find((a) => a.id === agentId);
  const behind = !!agent?.needs_update && agent.kind !== "byo";
  // The status is read only while the agent is behind.
  const status = useAgentTemplate(behind ? agentId : undefined);
  const version = behind ? (status.data?.update?.version ?? null) : null;
  const templateName = status.data?.template?.name;
  // "Not now" in this thread, which holds even when storage does not.
  const [hidden, setHidden] = useState<string | null>(null);
  const [reviewing, setReviewing] = useState(false);
  if (!agent) return null;
  const shown = version !== null && !!templateName && hidden !== version && putOffVersion(agentId) !== version;
  return (
    <>
      {shown ? (
        <Notice tone="pending" role="status" data-testid="template-update-line" className="flex shrink-0 flex-wrap items-center gap-x-4 gap-y-2">
          <p className="min-w-0 flex-1 basis-64">
            <span className="font-semibold">
              {templateName} {version}
            </span>{" "}
            is available for {agent.name}. {agent.name} keeps working as it is until you apply it.
          </p>
          <div className="flex flex-wrap gap-2">
            <Button type="button" variant="pending" size="sm" className="pointer-coarse:min-h-11" onClick={() => setReviewing(true)}>
              Review changes
            </Button>
            <Button
              type="button"
              variant="ghost"
              size="sm"
              className="pointer-coarse:min-h-11"
              onClick={() => {
                putOff(agentId, version);
                setHidden(version);
              }}
            >
              Not now
            </Button>
          </div>
        </Notice>
      ) : null}
      {/* Outside the line: applying hides it while the review is still closing. */}
      {reviewing ? (
        <ReviewAgentUpdate agent={{ id: agent.id, name: agent.name }} agentBase={`${base}/agents/${agent.handle}`} onClose={() => setReviewing(false)} />
      ) : null}
    </>
  );
}
