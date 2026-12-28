import { expect, test } from "@playwright/test";

import { expectCleanBothWidths } from "./support/axe";
import { DEFAULT, MINE, openChat, type Ev, type Fixture } from "./support/chat-mock";
import { id, mockApi, ws } from "./support/mock-api";

// P5-UX-17 (D-348, SEC-132, C-984): the access-request card in a conversation, its folded form and the requests banner of the
// Accounts page, as a browser draws them. What they do is tests/access-request-card.test.tsx; the journey against the real
// stack is the API tests' `giving_access_by_each_route_…` plus the hosted suite.

const at = (m: number) => new Date(Date.now() - m * 60_000).toISOString();
const asked: Ev = {
  seq: 2, type: "notice", ts: at(5),
  payload: {
    code: "app_connection_requested", request_id: id(901), app_id: "linear", app_name: "Linear", reason: "to file the bug you described",
    text: "Daneel asks you to connect Linear (linear).", connect_url: "https://x/o/acme/w/main/agents/daneel?tab=access&connect=linear",
  },
};
const said: Ev = { seq: 1, type: "turn.queued", ts: at(6), payload: { turn_id: "t1", speaker_label: "Ada Lovelace", door: "dashboard", text: "File the bug in Linear." } };
const given: Ev = { seq: 3, type: "notice", ts: at(1), payload: { code: "app_access_given", request_id: id(901), app_id: "linear", app_name: "Linear", level: "ask", text: "Daneel can now read Linear, and asks you before each change." } };

const fx = (events: Ev[]): Fixture => ({ ...DEFAULT, events: { [MINE.id]: events } });

for (const scheme of ["light", "dark"] as const) {
  test(`the request card is clean (${scheme})`, async ({ page }) => {
    await openChat(page, scheme, fx([said, asked]), `?c=${MINE.id}`);
    await expect(page.getByTestId("access-request-card")).toContainText("Daneel needs Linear for this");
    await expectCleanBothWidths(page);
  });

  test(`the folded card after access was given is clean (${scheme})`, async ({ page }) => {
    await openChat(page, scheme, fx([said, asked, given]), `?c=${MINE.id}`);
    await expect(page.getByTestId("access-request-outcome")).toBeVisible();
    await expectCleanBothWidths(page);
  });

  test(`the Accounts page with open requests above the list is clean (${scheme})`, async ({ page }) => {
    await mockApi(page);
    await page.route(`**/v1/workspaces/${ws.id}/access-requests**`, (route) =>
      route.fulfill({
        status: 200, contentType: "application/json",
        body: JSON.stringify({
          items: [{
            id: id(901), agent_id: id(11), agent_name: "Daneel", agent_handle: "daneel", conversation_id: id(201), kind: "app",
            app_id: "linear", app_name: "Linear", secret_id: null, host: null, reason: "r", status: "open", created_at: at(3),
          }],
        }),
      }),
    );
    await page.emulateMedia({ colorScheme: scheme });
    await page.goto("/o/acme/w/main/apps?tab=accounts");
    await expect(page.getByTestId("requests-banner")).toContainText("Daneel asked for Linear");
    await expectCleanBothWidths(page);
  });
}
