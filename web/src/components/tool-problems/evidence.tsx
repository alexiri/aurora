"use client";

import { useQuery } from "@tanstack/react-query";
import Link from "next/link";
import { useState } from "react";

import { ErrorState, Loading } from "@/components/states";
import { Button } from "@/components/ui/button";
import { api, ApiError } from "@/lib/api/client";
import type { components } from "@/lib/api/schema";
import { unwrap } from "@/lib/api/unwrap";
import { wsRoutes } from "@/lib/routes";

const NO_ACCESS = "You can't open this report's conversation: only people with access to its workspace can.";

/**
 * The addresses of a report's evidence, built only from the ids the API returned (never from report text): the
 * conversation, then its agent, workspace and organization, each read through its own route and checks.
 */
async function resolveEvidence(conversationId: string) {
  const conversation = await unwrap(api.GET("/v1/conversations/{id}", { params: { path: { id: conversationId } } }));
  const agent = await unwrap(api.GET("/v1/agents/{agent}", { params: { path: { agent: conversation.agent_id } } }));
  const ws = await unwrap(api.GET("/v1/workspaces/{ws}", { params: { path: { ws: agent.workspace_id } } }));
  const org = await unwrap(api.GET("/v1/orgs/{org}", { params: { path: { org: ws.org_id } } }));
  const routes = wsRoutes(org.slug, ws.slug);
  return {
    conversation: routes.agent(agent.handle, { c: conversationId }),
    requests: routes.activity({ agent: agent.id }),
  };
}

const refused = (e: unknown) => e instanceof ApiError && (e.status === 403 || e.status === 404);

/** Shown only for a report that carries evidence ids (the API gives them where the report's text is readable). */
export function EvidenceLinks({ evidence }: { evidence: components["schemas"]["ToolProblemEvidence"] }) {
  const [asked, setAsked] = useState(false);
  const q = useQuery({
    queryKey: ["tool-problems", "evidence", evidence.conversation_id],
    queryFn: () => resolveEvidence(evidence.conversation_id),
    enabled: asked,
    retry: false,
  });
  if (!asked) {
    return (
      <Button type="button" variant="ghost" size="sm" onClick={() => setAsked(true)}>
        Show evidence links
      </Button>
    );
  }
  if (q.isPending) return <Loading />;
  if (q.isError) {
    return refused(q.error) ? <p className="text-sm text-ink-2">{NO_ACCESS}</p> : <ErrorState error={q.error} onRetry={() => void q.refetch()} />;
  }
  return (
    <p className="flex flex-wrap gap-x-4 gap-y-1 text-sm">
      <Link href={q.data.conversation} className="font-semibold text-link underline-offset-2 hover:underline">
        Open the conversation
      </Link>
      <Link href={q.data.requests} className="font-semibold text-link underline-offset-2 hover:underline">
        Open the request log
      </Link>
    </p>
  );
}
