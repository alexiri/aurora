"use client";

import { Badge } from "@/components/ui/badge";
import type { Presence } from "@/lib/api/channels";
import { useOrg } from "@/lib/api/queries";

/** The agent's organization doesn't use the platform at the moment (`13 §5.14`); `served` absent means it does. */
export const isPaused = (p: Pick<Presence, "served">): boolean => p.served === false;

/** (P6-ICH-3, `14 §15`) The badge and sentence of a presence that is not served: "Paused for <Org>". No Re-attach. */
export function PausedPresence({ orgId, label }: { orgId?: string; label: string }) {
  const org = useOrg(orgId).data?.name ?? "this organization";
  return (
    <div className="space-y-1" data-testid="presence-not-served">
      <Badge>Paused for {org}</Badge>
      <p className="text-sm text-ink-2">
        {org} doesn&apos;t use {label} at the moment.
      </p>
    </div>
  );
}
