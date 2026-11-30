"use client";

import Link from "next/link";
import type { MouseEvent, ReactNode } from "react";

import { MessageIcon } from "@/components/ui/icons";
import type { components } from "@/lib/api/schema";
import { useConnectors } from "@/lib/api/connectors";
import { isTrackerConnector } from "@/lib/channels";
import { atHandle, botText, channelsText, chatState } from "@/lib/chat-presence";
import { cn } from "@/lib/utils";

type S = components["schemas"];

/** What the summary shows of one chat: a `Presence` and a `PresenceSummary` both give it. */
export interface ChatSummaryItem {
  integration_id: string;
  connector_id: string;
  tenant_label: string;
  mode: S["PresenceMode"];
  handle?: string | null;
  status: S["PresenceStatus"];
  served: boolean;
  channels: number;
}

function PlatformIcon({ src, name }: { src?: string; name: string }) {
  // The line is 20 px high; the icon sits in its middle.
  return src ? (
    // eslint-disable-next-line @next/next/no-img-element
    <img src={src} alt={name} width={16} height={16} className="mt-0.5 size-4 shrink-0" />
  ) : (
    <span role="img" aria-label={name} className="mt-0.5 shrink-0 text-muted">
      <MessageIcon aria-hidden="true" className="size-4" />
    </span>
  );
}

/**
 * (FIX-314, D-537) The compact **In chat** summary, one line per chat: the platform's icon, the platform's label, the
 * bot's `@handle`, the state in a word and, for the shared bot, the channel count. With `href` each line is a link.
 * Nothing when the agent is in no chat.
 */
export function ChatSummary({
  items,
  href,
  onOpen,
  className,
}: {
  items: readonly ChatSummaryItem[];
  href?: string;
  /** A plain click on a line, instead of following `href` (the agent page changes its own tab). */
  onOpen?: () => void;
  className?: string;
}) {
  const connectors = useConnectors();
  if (items.length === 0) return null;
  const open = (e: MouseEvent) => {
    if (!onOpen || e.metaKey || e.ctrlKey || e.shiftKey || e.button !== 0) return;
    e.preventDefault();
    onOpen();
  };
  return (
    <ul aria-label="In chat" className={cn("flex min-w-0 flex-wrap gap-x-4 gap-y-1", className)}>
      {items.map((p) => {
        const connector = connectors.data?.items.find((c) => c.id === p.connector_id);
        const state = chatState(p);
        // (D-538) A tracker's account without a handle (an administrator without own access reads none) says what it is.
        const handle = atHandle(p.handle) ?? (isTrackerConnector(connector) ? botText(p.mode, null, true) : null);
        const words = [p.tenant_label, handle, state.label, channelsText(p.mode, p.channels)].filter(Boolean).join(" · ");
        const line: ReactNode = (
          <>
            <PlatformIcon src={connector?.icon_url} name={connector?.display_name ?? p.connector_id} />
            <span className={cn("min-w-0 break-words", state.tone === "attention" && "text-pending-ink")}>{words}</span>
          </>
        );
        return (
          <li key={p.integration_id} className="flex min-w-0 max-w-full text-sm leading-5 text-ink-2">
            {href ? (
              <Link href={href} onClick={open} className="flex min-w-0 items-start gap-1.5 rounded-control py-0.5 underline-offset-2 hover:text-ink hover:underline pointer-coarse:min-h-11 pointer-coarse:items-center">
                {line}
              </Link>
            ) : (
              <span className="flex min-w-0 items-start gap-1.5">{line}</span>
            )}
          </li>
        );
      })}
    </ul>
  );
}
