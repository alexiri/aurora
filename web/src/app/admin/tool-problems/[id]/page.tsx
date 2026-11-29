"use client";

import { useParams } from "next/navigation";

import { AdminGuard } from "@/components/admin/admin-guard";
import { ProblemIssue } from "@/components/tool-problems/problem-issue";

export default function Page() {
  const { id } = useParams<{ id: string }>();
  return (
    <AdminGuard>
      <ProblemIssue key={id} scope={{ kind: "instance" }} id={id} />
    </AdminGuard>
  );
}
