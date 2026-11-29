"use client";

import { OrgProblemScope } from "@/components/tool-problems/org-scope";
import { ProblemList } from "@/components/tool-problems/problem-list";
import { scopeKey } from "@/lib/api/tool-problems";

export default function Page() {
  return <OrgProblemScope>{(scope) => <ProblemList key={scopeKey(scope)} scope={scope} />}</OrgProblemScope>;
}
