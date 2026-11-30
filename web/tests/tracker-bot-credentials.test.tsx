import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import { describe, expect, it, vi } from "vitest";

import { err, json } from "./support/api";
import { agentRuleRoutes } from "./support/channel-rules";
import { seedMoreControls } from "./support/render";
import { mattermost, recordingFetch, workspace } from "./support/tracker";

vi.mock("next/navigation", () => ({
  useSearchParams: () => new URLSearchParams(""),
  useRouter: () => ({ push: vi.fn(), replace: vi.fn() }),
  useParams: () => ({}),
  usePathname: () => "/",
}));

import { AgentChannelsTab } from "@/components/channels/agent-channels-tab";

// The chat form for an agent's own bot sends the bot's credentials: the query client must not keep them afterwards.

const SECRET = "xoxb-bot-credential-9876";

const option = {
  integration_id: "m1",
  connector_id: "mattermost",
  connector_name: "Mattermost",
  tenant_label: "chat.example.org",
  modes: ["dedicated"],
  can_attach: ["dedicated"],
  presence_setup: { dedicated: { fields: [{ name: "bot_token", label: "Bot token", type: "secret", required: true, store: "credentials" }] } },
  connection: null,
  attached: false,
};

async function attach(answer: () => Response) {
  const calls = recordingFetch({
    ...agentRuleRoutes(),
    "GET /v1/connectors": () => json(200, { items: [mattermost] }),
    "GET /v1/workspaces/w1": () => json(200, workspace),
    "GET /v1/agents/a1/presences": () => json(200, { items: [] }),
    "GET /v1/agents/a1/presence-options": () => json(200, { items: [option] }),
    "GET /v1/agents/a1/space-bindings": () => json(200, { items: [] }),
    "GET /v1/agents/a1/reach": () => json(200, { items: [], next_cursor: null }),
    "POST /v1/agents/a1/presences": answer,
  });
  const qc = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  seedMoreControls(qc);
  const view = render(
    <QueryClientProvider client={qc}>
      <AgentChannelsTab agentId="a1" agentName="Daneel" orgId="o1" wsId="w1" canOwn />
    </QueryClientProvider>,
  );
  fireEvent.change(await screen.findByLabelText("Identity"), { target: { value: "dedicated" } });
  fireEvent.change(await screen.findByLabelText("Bot token"), { target: { value: SECRET } });
  fireEvent.click(screen.getByRole("button", { name: "Attach" }));
  await waitFor(() => expect(calls.some((c) => c.key === "POST /v1/agents/a1/presences")).toBe(true));
  const kept = () => JSON.stringify(qc.getMutationCache().getAll().map((m) => m.state.variables ?? null));
  return { view, kept };
}

describe("the chat bot's credentials", () => {
  it("are not kept in the mutation cache after the agent is attached", async () => {
    const { kept } = await attach(() => json(201, {}));
    await waitFor(() => expect(kept()).not.toContain(SECRET));
  });

  it("leave the mutation cache with the form after a refused attach", async () => {
    const { view, kept } = await attach(() => err(422, "credentials_invalid", "no"));
    await screen.findByRole("alert");
    view.unmount();
    await waitFor(() => expect(kept()).not.toContain(SECRET));
  });
});
