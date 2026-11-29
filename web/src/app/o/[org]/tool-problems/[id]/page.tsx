"use client";

import { useParams } from "next/navigation";

import { OrgProblemScope } from "@/components/tool-problems/org-scope";
import { ProblemIssue } from "@/components/tool-problems/problem-issue";

export default function Page() {
  const { id } = useParams<{ id: string }>();
  return <OrgProblemScope>{(scope) => <ProblemIssue key={id} scope={scope} id={id} />}</OrgProblemScope>;
}
