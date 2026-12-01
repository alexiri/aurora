/**
 * (P6-BOTTOKEN; C-1233, D-542) An agent's own account whose token a person pastes: the identities the attach form
 * offers, the service-account confirmation, every refusal in words, the presence row and Replace token.
 */
import { fireEvent, screen, waitFor, within } from "@testing-library/react";
import { describe, expect, it, vi } from "vitest";

import { wrap } from "./support/render";
import { err, json } from "./support/api";
import { agentRuleRoutes } from "./support/channel-rules";
import { recordingFetch } from "./support/tracker";

vi.mock("next/navigation", () => ({
  useSearchParams: () => new URLSearchParams(""),
  useRouter: () => ({ push: vi.fn(), replace: vi.fn() }),
  useParams: () => ({}),
  usePathname: () => "/",
}));

import { AgentChannelsTab } from "@/components/channels/agent-channels-tab";

const SECRET = "mm-account-token-SECRET";
const T = "2026-12-01T00:00:00Z";
const HELP =
  "In Mattermost: Integrations › Bot Accounts › Add Bot Account (or an existing bot › Create New Token). Copy the access token, add the bot to Core, and paste it here. Aurora never shows it again.";

const field = { name: "bot_token", label: "Bot access token", type: "secret", required: true, help: "From the manifest." };
const mattermost = {
  id: "mattermost", display_name: "Mattermost", icon_url: "/v1/connectors/mattermost/icon", capabilities: {},
  integration_setup: { fields: [] }, presence_setup: { dedicated: { fields: [field], fields_optional: true } },
};
const option = (over: Record<string, unknown> = {}) => ({
  integration_id: "m1", scope: "org", connector_id: "mattermost", connector_name: "Mattermost",
  tenant_label: "Core on chat.example.org", modes: ["dedicated", "shared"], can_attach: ["dedicated", "shared"],
  dedicated_ways: ["create", "paste"], presence_setup: { dedicated: { fields: [field] } }, connection: null,
  attached: false, ...over,
});
const presence = (over: Record<string, unknown> = {}) => ({
  id: "p1", agent_id: "a1", integration_id: "m1", connector_id: "mattermost", tenant_label: "Core on chat.example.org",
  mode: "dedicated", origin: "pasted", account_kind: "bot", handle: "helper", status: "active", status_reason: null,
  poll: "normal", setup: null, connection: null, served: true, bindings: { count: 0 }, created_at: T, ...over,
});

type Handler = () => Response;
function setup({ options = [option()], presences = [] as unknown[], routes = {} as Record<string, Handler>, canOwn = true } = {}) {
  const calls = recordingFetch({
    ...agentRuleRoutes(),
    "GET /v1/connectors": () => json(200, { items: [mattermost] }),
    "GET /v1/workspaces/w1": () => json(200, { id: "w1", name: "Operations" }),
    "GET /v1/agents/a1/presences": () => json(200, { items: presences }),
    "GET /v1/agents/a1/presence-options": () => json(200, { items: options }),
    "GET /v1/agents/a1/space-bindings": () => json(200, { items: [] }),
    "GET /v1/agents/a1/reach": () => json(200, { items: [], next_cursor: null }),
    ...routes,
  });
  wrap(<AgentChannelsTab agentId="a1" agentName="Daneel" orgId="o1" wsId="w1" canOwn={canOwn} />);
  return calls;
}

const identity = () => screen.findByLabelText("Identity");
const offered = async () => within(await identity()).getAllByRole("option").map((o) => o.textContent).slice(1);
const choose = async (value: string) => fireEvent.change(await identity(), { target: { value } });
const typeToken = (value = SECRET) => fireEvent.change(screen.getByLabelText("Bot access token"), { target: { value } });
const attach = () => fireEvent.click(screen.getByRole("button", { name: "Attach" }));
const sent = (calls: ReturnType<typeof recordingFetch>, key = "POST /v1/agents/a1/presences") =>
  calls.filter((c) => c.key === key).map((c) => c.body);
const BOX = "This is a service account, not a person's account";

describe("the attach form's identities", () => {
  it.each([
    [["create", "paste"], ["Its own bot: create one", "Its own bot: use an existing bot", "Shared bot"]],
    [["paste"], ["Its own bot: use an existing bot", "Shared bot"]],
    [["create"], ["Its own bot: create one", "Shared bot"]],
  ])("offers what the connection offers: %j", async (ways, labels) => {
    setup({ options: [option({ dedicated_ways: ways })] });
    expect(await offered()).toEqual(labels);
  });

  it("creating asks for nothing; pasting asks for the token, with how to get it", async () => {
    const calls = setup({ routes: { "POST /v1/agents/a1/presences": () => json(201, presence()) } });
    await choose("create");
    expect(screen.queryByLabelText("Bot access token")).toBeNull();
    await choose("paste");
    expect(screen.getByLabelText("Bot access token")).toHaveAttribute("type", "password");
    expect(screen.getByText(HELP, { exact: false })).toBeInTheDocument();
    expect(screen.queryByLabelText(BOX)).toBeNull();
    typeToken();
    attach();
    await waitFor(() => expect(sent(calls)).toEqual([{ integration_id: "m1", mode: "dedicated", fields: { bot_token: SECRET } }]));
  });

  it("creating sends no fields", async () => {
    const calls = setup({ routes: { "POST /v1/agents/a1/presences": () => json(201, presence({ origin: "created" })) } });
    await choose("create");
    attach();
    await waitFor(() => expect(sent(calls)).toEqual([{ integration_id: "m1", mode: "dedicated" }]));
  });

  it("asks to confirm a service account only once the server says the account is not a bot", async () => {
    let first = true;
    const calls = setup({
      routes: {
        "POST /v1/agents/a1/presences": () => {
          if (!first) return json(201, presence({ account_kind: "service_account" }));
          first = false;
          return err(422, "attestation_required", "x");
        },
      },
    });
    await choose("paste");
    typeToken();
    attach();
    const box = await screen.findByLabelText(BOX);
    expect(screen.getByRole("alert").textContent).toContain("This isn't a bot account.");
    // A different token may be a different account: the confirmation is asked again.
    typeToken(`${SECRET}-2`);
    expect(screen.queryByLabelText(BOX)).toBeNull();
    expect(box).not.toBeInTheDocument();
    first = true;
    attach();
    fireEvent.click(await screen.findByLabelText(BOX));
    attach();
    await waitFor(() => expect(sent(calls)).toHaveLength(3));
    expect(sent(calls)[1]).not.toHaveProperty("service_account");
    expect(sent(calls)[2]).toEqual({ integration_id: "m1", mode: "dedicated", fields: { bot_token: `${SECRET}-2` }, service_account: true });
  });

  it.each([
    ["linked_person_account", 422, "x", "This account is linked to a person in Aurora. Use a service account or a bot."],
    ["account_too_powerful", 422, "x", "This account is a system administrator. Use an account without that role."],
    ["account_not_in_team", 422, "Add the account to Core first.", "Add the account to Core first."],
    ["bot_in_use", 409, "x", "This account already answers for another agent."],
    ["provision_unavailable", 422, "x", "This connection can't create bots; paste an existing bot's token instead."],
    ["credentials_invalid", 422, "Invalid or expired session.", "Mattermost refused this token. Invalid or expired session."],
  ])("says the refusal %s in words", async (code, status, message, words) => {
    setup({ routes: { "POST /v1/agents/a1/presences": () => err(status, code, message) } });
    await choose("paste");
    typeToken();
    attach();
    expect((await screen.findByRole("alert")).textContent).toContain(words);
  });
});

describe("the presence row", () => {
  it.each([
    [{ origin: "created" }, "Own bot @helper", false],
    [{}, "Own bot @helper · existing bot", true],
    [{ account_kind: "service_account" }, "Own account @helper · service account", true],
    // A server that doesn't say reads as before.
    [{ origin: undefined, account_kind: undefined }, "Own bot @helper", false],
  ])("names %j and offers Replace token only for a pasted account", async (over, text, replace) => {
    setup({ presences: [presence(over)], options: [option({ attached: true })] });
    const list = await screen.findByRole("list", { name: "Presence list" });
    expect(within(list).getByText(text, { exact: true })).toBeInTheDocument();
    await within(list).findByRole("button", { name: "Re-attach" });
    expect(within(list).queryByRole("button", { name: "Replace token…" }) !== null).toBe(replace);
  });

  it("replaces the token of a pasted account, and says why it was refused", async () => {
    let first = true;
    const calls = setup({
      presences: [presence({ status: "disabled", status_reason: "credential_dead" })],
      options: [option({ attached: true })],
      routes: {
        "PUT /v1/presences/p1/credentials": () => {
          if (!first) return json(200, presence());
          first = false;
          return err(422, "different_bot", "x");
        },
      },
    });
    fireEvent.click(await screen.findByRole("button", { name: "Replace token…" }));
    typeToken();
    expect(screen.getByText(HELP, { exact: false })).toBeInTheDocument();
    fireEvent.click(screen.getByRole("button", { name: "Replace token" }));
    expect((await screen.findByRole("alert")).textContent).toContain("That token belongs to a different account.");
    fireEvent.click(screen.getByRole("button", { name: "Replace token" }));
    await waitFor(() => expect(screen.queryByLabelText("Bot access token")).toBeNull());
    expect(sent(calls, "PUT /v1/presences/p1/credentials")).toHaveLength(2);
    expect(sent(calls, "PUT /v1/presences/p1/credentials")[1]).toEqual({ fields: { bot_token: SECRET } });
  });

  it.each([
    ["Replace token…", "Replace token", "PUT /v1/presences/p1/credentials"],
    ["Re-attach", "Re-attach with these values", "POST /v1/presences/p1/reattach"],
  ])("%s asks to confirm a service account when the server says it is not a bot", async (opener, submit, route) => {
    let first = true;
    const calls = setup({
      presences: [presence()],
      options: [option({ attached: true })],
      routes: {
        [route]: () => {
          if (!first) return json(200, presence({ account_kind: "service_account" }));
          first = false;
          return err(422, "attestation_required", "x");
        },
      },
    });
    fireEvent.click(await screen.findByRole("button", { name: opener }));
    typeToken();
    expect(screen.queryByLabelText(BOX)).toBeNull();
    fireEvent.click(screen.getByRole("button", { name: submit }));
    fireEvent.click(await screen.findByLabelText(BOX));
    fireEvent.click(screen.getByRole("button", { name: submit }));
    await waitFor(() => expect(sent(calls, route)).toHaveLength(2));
    expect(sent(calls, route)).toEqual([{ fields: { bot_token: SECRET } }, { fields: { bot_token: SECRET }, service_account: true }]);
  });

  // (D-538) An administrator without own access gets neither field.
  it("reads a summary without origin or kind as an own bot, with or without a handle", async () => {
    setup({ presences: [presence({ origin: null, account_kind: null, handle: null })], options: [option({ attached: true })] });
    const list = await screen.findByRole("list", { name: "Presence list" });
    expect(within(list).getByText("Own bot", { exact: true })).toBeInTheDocument();
    expect(within(list).queryByRole("button", { name: "Replace token…" })).toBeNull();
  });

  it("re-attaching a pasted account asks for its token; a bot Aurora made takes none", async () => {
    const calls = setup({
      presences: [presence({ origin: "created" })],
      options: [option({ attached: true })],
      routes: { "POST /v1/presences/p1/reattach": () => json(200, presence({ origin: "created" })) },
    });
    fireEvent.click(await screen.findByRole("button", { name: "Re-attach" }));
    await waitFor(() => expect(sent(calls, "POST /v1/presences/p1/reattach")).toEqual([{}]));
    expect(screen.queryByLabelText("Bot access token")).toBeNull();
  });

  it("re-attach of a pasted account opens the token field", async () => {
    setup({ presences: [presence()], options: [option({ attached: true })] });
    fireEvent.click(await screen.findByRole("button", { name: "Re-attach" }));
    expect(screen.getByLabelText("Bot access token")).toBeInTheDocument();
  });

  it("a member can't replace the token", async () => {
    setup({ presences: [presence()], options: [option({ attached: true, can_attach: ["shared"] })], canOwn: false });
    expect(await screen.findByRole("button", { name: "Replace token…" })).toBeDisabled();
  });
});
