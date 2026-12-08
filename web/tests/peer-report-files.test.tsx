import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { cleanup, render, screen } from "@testing-library/react";
import { afterEach, describe, expect, it } from "vitest";

import { TranscriptView } from "@/components/chat/transcript-view";
import { emptyTranscript, loadHistory } from "@/lib/chat/transcript";

afterEach(cleanup);

const report = (files: unknown) => ({
  seq: 1,
  type: "notice",
  ts: "2026-12-08T10:00:00Z",
  payload: { code: "peer_task_report", text: "Task to Bravo is complete.", peer_task_id: "pt1", status: "completed", files },
});

async function show(files: unknown, purged: { id: string; reason: string }[] = []) {
  const state = await loadHistory(async () => ({ items: [report(files)], last_seq: 1, purged_attachments: purged }), emptyTranscript);
  return render(
    <QueryClientProvider client={new QueryClient()}>
      <TranscriptView state={state} wsId="w" base="/b" convId="c" />
    </QueryClientProvider>,
  );
}

const file = (id: string, filename: string) => ({ attachment_id: id, filename, content_type: "application/octet-stream", size_bytes: 19 });

describe("a delegated task's report with files", () => {
  it("shows each file as a download under the report", async () => {
    const { container } = await show([file("a1", "table.csv"), file("a2", "notes.txt")]);
    expect(screen.getByText("Task to Bravo is complete.")).toBeTruthy();
    expect(screen.getByRole("link", { name: "table.csv" })).toBeTruthy();
    const links = Array.from(container.querySelectorAll("a")).map((a) => a.getAttribute("href"));
    expect(links).toEqual(["/v1/attachments/a1/content", "/v1/attachments/a2/content"]);
  });

  it("marks a removed file instead of linking to it", async () => {
    const { container } = await show([file("a1", "table.csv")], [{ id: "a1", reason: "deleted" }]);
    expect(screen.getByTestId("attachment-expired")).toBeTruthy();
    expect(container.querySelector("a")).toBeNull();
  });

  it("is the plain line without files", async () => {
    const { container } = await show(undefined);
    expect(screen.getByText("Task to Bravo is complete.")).toBeTruthy();
    expect(container.querySelector("a")).toBeNull();
  });
});
