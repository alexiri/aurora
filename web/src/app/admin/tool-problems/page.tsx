"use client";

import { AdminGuard } from "@/components/admin/admin-guard";
import { ProblemList } from "@/components/tool-problems/problem-list";

export default function Page() {
  return (
    <AdminGuard>
      <ProblemList scope={{ kind: "instance" }} />
    </AdminGuard>
  );
}
