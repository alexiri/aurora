"use client";

import { useQueryClient } from "@tanstack/react-query";
import { useCallback } from "react";

import { chatApi } from "@/lib/api/conversations";

/** At most one call per agent and tab in this long (C-1289). */
export const WARM_EVERY_MS = 60_000;
/** After an answered call, the computer's status is read once more this much later. */
export const WARM_REFRESH_MS = 3_000;

/** When each agent was last asked for, for the life of the tab: it outlives the composer (a conversation switch). */
const askedAt = new Map<string, number>();

/**
 * (C-1289, D-608) Call the returned function for every change **the person** makes to the message: it asks for the
 * hosted agent's computer to be started, at most once every 60 s. Fire and forget: nothing waits for it, a failure
 * says nothing and is not retried (it still counts towards the 60 s).
 */
export function useWarm(agentId: string, hosted: boolean): () => void {
  const qc = useQueryClient();
  return useCallback(() => {
    if (!hosted) return;
    const now = Date.now();
    const last = askedAt.get(agentId);
    if (last !== undefined && now - last < WARM_EVERY_MS) return;
    askedAt.set(agentId, now);
    void chatApi.warm(agentId).then(
      () => {
        setTimeout(() => void qc.invalidateQueries({ queryKey: ["agents", agentId, "sandbox"] }), WARM_REFRESH_MS);
      },
      () => undefined,
    );
  }, [agentId, hosted, qc]);
}
