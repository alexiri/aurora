"use client";

import { useParams } from "next/navigation";

import { OrgProblemScope } from "@/components/tool-problems/org-scope";
import { ProblemIssue } from "@/components/tool-problems/problem-issue";
import { scopeKey } from "@/lib/api/tool-problems";

export default function Page() {
  const { id } = useParams<{ id: string }>();
  return <OrgProblemScope>{(scope) => <ProblemIssue key={`${scopeKey(scope)}:${id}`} scope={scope} id={id} />}</OrgProblemScope>;
}
