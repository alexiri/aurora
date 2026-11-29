"use client";

import { useParams } from "next/navigation";
import { useMemo, type ReactNode } from "react";

import { OrgGate } from "@/components/org/org-gate";
import type { ProblemScope } from "@/lib/api/tool-problems";
import type { Org } from "@/lib/api/queries";

function Scoped({ org, slug, children }: { org: Org; slug: string; children: (scope: ProblemScope) => ReactNode }) {
  const scope = useMemo<ProblemScope>(() => ({ kind: "org", orgId: org.id, slug, name: org.name }), [org.id, org.name, slug]);
  return <>{children(scope)}</>;
}

/** An organization's Tool problems pages are for its owners and admins (D-527(h)); the API decides on every route. */
export function OrgProblemScope({ children }: { children: (scope: ProblemScope) => ReactNode }) {
  const { org: slug } = useParams<{ org: string }>();
  return (
    <OrgGate slug={slug} allow={["owner", "admin"]}>
      {(org) => (
        <Scoped org={org} slug={slug}>
          {children}
        </Scoped>
      )}
    </OrgGate>
  );
}
