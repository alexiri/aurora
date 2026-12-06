"use client";

import { Notice } from "@/components/ui/notice";
import { TechnicalDetails } from "@/components/ui/technical-details";
import type { components } from "@/lib/api/schema";

type Impact = components["schemas"]["PluginImpact"];

const plural = (n: number, one: string, many: string) => `${n} ${n === 1 ? one : many}`;

/** A tool of the new version: `{ id, name }`; a bare id (an older answer) is its own name. */
function toolRef(t: unknown): { id: string; name: string } {
  if (typeof t === "string") return { id: t, name: t };
  const o = (t ?? {}) as { id?: string; name?: string | null };
  const id = o.id ?? "";
  return { id, name: o.name || id };
}

/** `A`, `A and B`, `A, B and C`. */
const andList = (names: string[]): string => (names.length <= 1 ? names.join("") : `${names.slice(0, -1).join(", ")} and ${names[names.length - 1]}`);

/**
 * (P6-GL2-4B, C-1266, C-1267, `14 §17`) Whether a version changes the tool ids of an app, so that activating it converts
 * access. Read from the counts only; an answer without them (an older API) has none, and the older banner stays.
 */
export function convertsAccess(impact: Impact | null | undefined): boolean {
  if (!impact) return false;
  return [
    impact.tools_converted,
    impact.routes_added,
    impact.grants_asking_more,
    impact.rules_to_convert,
    impact.rules_block_rewritten,
    impact.rules_inert,
    impact.approvals_expired,
  ].some((n) => (n ?? 0) > 0);
}

/**
 * **Switching it on converts access**: the counts of what activating the version does to agents' access, each line only
 * when it is more than 0. Counts only (never an agent, workspace or account); the tools that now ask first are named
 * ("Merge and Delete or overwrite now ask first") with their ids under Technical details.
 */
export function ConversionReview({ impact }: { impact: Impact }) {
  const grants = impact.grants_to_convert ?? 0;
  const workspaces = impact.by_app.reduce((n, a) => n + (a.grant_workspaces ?? 0), 0);
  const asking = impact.grants_asking_more ?? 0;
  // (P6-GL2-4C, C-1266) Each is `{ id, name }`; an answer that still carries bare ids reads them as their own names.
  const askingTools = [...new Map(impact.by_app.flatMap((a) => (a.asking_more_tools ?? []) as unknown[]).map(toolRef).map((t) => [t.id, t] as const)).values()];
  const rows: { key: string; term: string; text: string; extra?: string }[] = [];
  if (grants > 0)
    rows.push({
      key: "grants",
      term: "Grants converted",
      text: `${plural(grants, "agent's access", "agents' access")} will be converted${workspaces > 0 ? `, in ${plural(workspaces, "workspace", "workspaces")}` : ""}.`,
    });
  if (asking > 0)
    rows.push({
      key: "asking",
      term: "Grants that ask more",
      text: `${asking} of them will ask first where they did not.`,
      extra:
        askingTools.length > 0
          ? `${andList(askingTools.map((t) => t.name))} now ${askingTools.length === 1 ? "asks" : "ask"} first, even where an agent changed without asking.`
          : undefined,
    });
  if ((impact.rules_to_convert ?? 0) > 0)
    rows.push({ key: "rules", term: "Rules from Always allow converted", text: `${impact.rules_to_convert} converted.` });
  if ((impact.rules_block_rewritten ?? 0) > 0)
    rows.push({
      key: "block",
      term: "Block rules rewritten",
      text: `${plural(impact.rules_block_rewritten!, "rule is", "rules are")} rewritten. They block at least what they did.`,
    });
  if ((impact.rules_inert ?? 0) > 0)
    rows.push({
      key: "inert",
      term: "Rules that stop matching",
      text: `${plural(impact.rules_inert!, "rule", "rules")}. Rules you wrote that name old tools do nothing afterwards; they are listed under Warnings.`,
    });
  if ((impact.routes_added ?? 0) > 0)
    rows.push({
      key: "routes",
      term: "Actions each tool now also covers",
      text: `Some tools reach further: ${plural(impact.routes_added!, "request that was", "requests that were")} not allowed before belong to tools people have already allowed.`,
    });
  if ((impact.approvals_expired ?? 0) > 0)
    rows.push({
      key: "expire",
      term: "Waiting approvals",
      text: `${plural(impact.approvals_expired!, "request that is", "requests that are")} waiting for an answer will expire; the agents can send them again.`,
    });
  return (
    <Notice tone="pending" role="status" aria-label="Access conversion">
      <h2 className="font-medium">Switching it on converts access</h2>
      <dl className="mt-2 space-y-2 text-sm">
        {rows.map((r) => (
          <div key={r.key} data-testid={`conversion-${r.key}`}>
            <dt className="font-medium text-ink">{r.term}</dt>
            <dd className="text-ink-2">
              {r.text}
              {r.extra ? <span className="block">{r.extra}</span> : null}
            </dd>
          </div>
        ))}
      </dl>
      <p className="mt-2 text-sm">Nothing becomes allowed that was not.</p>
      {askingTools.length > 0 ? (
        <TechnicalDetails className="mt-1 text-xs" bodyClassName="mt-1 break-all font-mono">
          Tools that ask first: {askingTools.map((t) => t.id).join(", ")}
        </TechnicalDetails>
      ) : null}
    </Notice>
  );
}
