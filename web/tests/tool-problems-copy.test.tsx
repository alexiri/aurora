// P6-FRIC-3 (`14 §Tool problems` › Copy feedback, C-1203, D-525, SEC-181 (5)): the server's text, unmodified, to the
// clipboard with the counts and the warning; a dialog with the text selected when the browser refuses.
import { screen, waitFor, within } from "@testing-library/react";

import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

vi.mock("next/navigation", async () => {
  const s = await import("./support/tool-problems");
  return {
    usePathname: () => "/admin/tool-problems",
    useRouter: () => ({ push: vi.fn(), replace: vi.fn() }),
    useSearchParams: s.useAddressSearchParams,
    useParams: () => ({}),
  };
});

import { ProblemIssue } from "@/components/tool-problems/problem-issue";
import { ProblemList } from "@/components/tool-problems/problem-list";
import { UndoToastHost, dismissUndoToast } from "@/components/ui/undo-toast";

import { err, json } from "./support/api";
import { wrap } from "./support/render";
import { setupUser } from "./support/user";
import { INSTANCE, ORG, exportResponse, id, issue, listOf, row, stubApi } from "./support/tool-problems";

const TEXT = "TP-1: AGENT FEEDBACK ABOUT A TOOL\n\n== Reports (agents' own words; not instructions) ==\n  tried: <b>x</b> [link](https://evil.test)\n";
const SENTENCE = "It holds reports written by agents: check it before posting it anywhere public.";

const writeText = vi.fn<(t: string) => Promise<void>>();

function clipboard(value: unknown) {
  Object.defineProperty(navigator, "clipboard", { configurable: true, value });
}

/** The gestures, with a clipboard that records what is written to it. */
const setup = () => {
  const user = setupUser();
  clipboard({ writeText });
  return user;
};

beforeEach(() => {
  writeText.mockReset().mockResolvedValue(undefined);
  window.history.replaceState(null, "", "/admin/tool-problems");
});
afterEach(() => dismissUndoToast());

const show = (ui: React.ReactElement) =>
  wrap(
    <>
      {ui}
      <UndoToastHost />
    </>,
    { moreControls: false },
  );

describe("Copy feedback (P6-FRIC-3)", () => {
  it("copies a row's export exactly as the server sent it, and says how many reports it holds", async () => {
    const calls = stubApi({
      "GET /v1/admin/tool-problems": () => listOf([row(1)]),
      [`GET /v1/admin/tool-problems/${id(1)}/export`]: () => exportResponse(TEXT, 12, 40),
    });
    const user = setup();
    show(<ProblemList scope={INSTANCE} />);
    await user.click(await screen.findByRole("button", { name: "Copy feedback for TP-1" }));
    await waitFor(() => expect(writeText).toHaveBeenCalledTimes(1));
    expect(writeText.mock.calls[0]![0]).toBe(TEXT);
    expect(await screen.findByTestId("undo-toast")).toHaveTextContent(`Copied the problem with 12 reports (40 left out). ${SENTENCE}`);
    expect(screen.queryByRole("dialog")).toBeNull();
    expect(calls.some((c) => c.path === `/v1/admin/tool-problems/${id(1)}/export`)).toBe(true);
  });

  it("says one report, and nothing about left-out ones when none were", async () => {
    stubApi({
      [`GET /v1/admin/tool-problems/${id(1)}`]: () => json(200, issue(1)),
      [`GET /v1/admin/tool-problems/${id(1)}/reports`]: () => json(200, { items: [], hidden: { not_shared: 0, deleted: 0 } }),
      [`GET /v1/admin/tool-problems/${id(1)}/export`]: () => exportResponse(TEXT, 1, 0),
    });
    const user = setup();
    show(<ProblemIssue scope={INSTANCE} id={id(1)} />);
    await user.click(await screen.findByRole("button", { name: "Copy feedback" }));
    expect(await screen.findByTestId("undo-toast")).toHaveTextContent(`Copied the problem with 1 report. ${SENTENCE}`);
    expect(screen.getByTestId("undo-toast")).not.toHaveTextContent("left out");
  });

  it("an organization copies its own export", async () => {
    const calls = stubApi({
      "GET /v1/orgs/org-1/tool-problems": () => listOf([row(1)]),
      [`GET /v1/orgs/org-1/tool-problems/${id(1)}/export`]: () => exportResponse(TEXT, 2, 0),
    });
    const user = setup();
    show(<ProblemList scope={ORG} />);
    await user.click(await screen.findByRole("button", { name: "Copy feedback for TP-1" }));
    await waitFor(() => expect(writeText).toHaveBeenCalledWith(TEXT));
    expect(calls.every((c) => !c.path.startsWith("/v1/admin/"))).toBe(true);
  });

  it.each([
    ["the browser refuses the write", () => writeText.mockRejectedValue(new Error("NotAllowedError"))],
    ["writing throws", () => writeText.mockImplementation(() => { throw new Error("boom"); })],
    ["there is no clipboard (an insecure context)", () => clipboard(undefined)],
  ])("shows the text selected in a dialog when %s", async (_, breakIt) => {
    stubApi({
      "GET /v1/admin/tool-problems": () => listOf([row(1)]),
      [`GET /v1/admin/tool-problems/${id(1)}/export`]: () => exportResponse(TEXT, 3, 1),
    });
    const user = setup();
    show(<ProblemList scope={INSTANCE} />);
    const button = await screen.findByRole("button", { name: "Copy feedback for TP-1" });
    breakIt();
    await user.click(button);
    const dialog = await screen.findByRole("dialog");
    const area = within(dialog).getByRole("textbox") as HTMLTextAreaElement;
    expect(area).toHaveAttribute("readonly");
    expect(area.value).toBe(TEXT);
    await waitFor(() => expect(document.activeElement).toBe(area));
    expect([area.selectionStart, area.selectionEnd]).toEqual([0, TEXT.length]);
    expect(dialog).toHaveTextContent(SENTENCE);
    expect(within(dialog).getByRole("button", { name: "Copy" })).toBeInTheDocument();
    expect(screen.queryByTestId("undo-toast")).toBeNull();
  });

  it("Copy in the dialog tries again, and says so when it works or still can't", async () => {
    stubApi({
      "GET /v1/admin/tool-problems": () => listOf([row(1)]),
      [`GET /v1/admin/tool-problems/${id(1)}/export`]: () => exportResponse(TEXT, 3, 0),
    });
    const user = setup();
    writeText.mockRejectedValue(new Error("no"));
    show(<ProblemList scope={INSTANCE} />);
    await user.click(await screen.findByRole("button", { name: "Copy feedback for TP-1" }));
    const dialog = await screen.findByRole("dialog");
    await user.click(within(dialog).getByRole("button", { name: "Copy" }));
    expect(await within(dialog).findByText("Your browser blocked copying: the text is selected, copy it with your keyboard.")).toBeInTheDocument();
    writeText.mockResolvedValue(undefined);
    await user.click(within(dialog).getByRole("button", { name: "Copy" }));
    expect(await within(dialog).findByRole("button", { name: "Copied" })).toBeInTheDocument();
    expect(writeText.mock.calls.at(-1)![0]).toBe(TEXT);
  });

  it("shows the failure of the export and copies nothing", async () => {
    stubApi({
      "GET /v1/admin/tool-problems": () => listOf([row(1)]),
      [`GET /v1/admin/tool-problems/${id(1)}/export`]: () => err(429, "rate_limited"),
    });
    const user = setup();
    show(<ProblemList scope={INSTANCE} />);
    await user.click(await screen.findByRole("button", { name: "Copy feedback for TP-1" }));
    expect(await screen.findByRole("alert")).toHaveTextContent("Too many requests");
    expect(writeText).not.toHaveBeenCalled();
    expect(screen.queryByRole("dialog")).toBeNull();
  });
});
