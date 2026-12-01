import { fireEvent, screen, waitFor, within } from "@testing-library/react";
import { describe, expect, it, vi } from "vitest";

import { err, json } from "./support/api";
import { orgRuleRoutes } from "./support/channel-rules";
import { wrap } from "./support/render";
import { gitlab, instance, integration, mattermost, org, recordingFetch, type Handler } from "./support/tracker";

vi.mock("next/navigation", () => ({
  useSearchParams: () => new URLSearchParams(""),
  useRouter: () => ({ push: vi.fn(), replace: vi.fn() }),
  useParams: () => ({}),
  usePathname: () => "/",
}));

import { ChannelsView } from "@/components/channels/channels-view";

const WARNING =
  "Only turn this on if every account on gitlab.example.org comes from your sign-in service. Someone who creates a local account with a colleague's username could then give that colleague's agents work in their name.";

function setup(items: unknown[] = [], extra: Record<string, Handler> = {}, providers?: { id: string; display_name: string }[]) {
  return recordingFetch({
    ...orgRuleRoutes(),
    "GET /v1/connectors": () => json(200, { items: [gitlab, mattermost] }),
    "GET /v1/instance": () => json(200, instance(providers)),
    "GET /v1/orgs/o1": () => json(200, org),
    "GET /v1/orgs/o1/channel-integrations": () => json(200, { items, next_cursor: null }),
    "GET /v1/orgs/o1/workspaces": () => json(200, { items: [], next_cursor: null }),
    // (FIX-314, C-1231) Each connection lists the organization's agents on it.
    "GET /v1/orgs/o1/channel-integrations/i1/agents": () => json(200, { items: [] }),
    "POST /v1/orgs/o1/channel-integrations:probe": () => json(200, { choices: {}, tenant_label: "gitlab.example.org", warnings: [] }),
    ...extra,
  });
}

async function openStepper() {
  wrap(<ChannelsView orgId="o1" />);
  fireEvent.click(await screen.findByRole("button", { name: "Connect GitLab" }));
  return screen.findByTestId("tracker-connect-server");
}

async function toPeople() {
  fireEvent.change(screen.getByLabelText("Your GitLab server"), { target: { value: "https://gitlab.example.org" } });
  fireEvent.click(screen.getByRole("button", { name: "Check" }));
  await screen.findByText("Reached GitLab at gitlab.example.org.");
}

describe("adding a GitLab server", () => {
  it("walks Server, People, Polling and renewal, Connected, and never asks for the generated webhook secret", async () => {
    const calls = setup([], {
      "POST /v1/orgs/o1/channel-integrations": () => json(201, { ...integration("gitlab"), doorbell: null }),
    });
    const dialog = await openStepper();
    const steps = within(dialog).getByRole("list", { name: "Steps" });
    expect(within(steps).getAllByRole("listitem").map((l) => l.textContent)).toEqual(["Server", "People", "Polling and renewal", "Connected"]);
    expect(screen.queryByLabelText("Webhook secret")).toBeNull();
    await toPeople();
    expect(calls.find((c) => c.key === "POST /v1/orgs/o1/channel-integrations:probe")?.body).toEqual({
      connector_id: "gitlab",
      config: { server_url: "https://gitlab.example.org" },
      credentials: {},
    });

    const box = screen.getByLabelText("Recognise people by their sign-in username") as HTMLInputElement;
    expect(box.checked).toBe(false);
    expect(screen.getByText("Safe only when every account on GitLab is created by single sign-on.")).toBeInTheDocument();
    expect(screen.getByText(WARNING)).toBeInTheDocument();
    expect(screen.getByText("Without it, nobody's tags reach an agent until an admin links their account (Linked chat accounts).")).toBeInTheDocument();
    // One sign-in service: no choice to make.
    expect(screen.queryByLabelText("Sign-in service")).toBeNull();
    fireEvent.click(screen.getByRole("button", { name: "Next" }));

    const polling = await screen.findByText("How often to check, token renewal and the webhook");
    expect(polling.closest("details")).not.toHaveAttribute("open");
    expect(screen.getByText("Optional: a webhook makes agents answer at once instead of within 30 s.")).toBeInTheDocument();
    fireEvent.click(screen.getByRole("button", { name: "Connect" }));
    expect(
      await screen.findByText("GitLab at gitlab.example.org is ready. People who own an agent's workspace can now connect the agent's own GitLab account."),
    ).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Connect an agent's account" })).toBeInTheDocument();
    expect(calls.find((c) => c.key === "POST /v1/orgs/o1/channel-integrations")?.body).toEqual({
      connector_id: "gitlab",
      config: { server_url: "https://gitlab.example.org", poll_seconds: 30, rotate_days_before: 30, token_lifetime_days: 365 },
      credentials: {},
    });
  });

  it("asks before turning the sign-in-username switch on, and sends it with the provider", async () => {
    const calls = setup([], {
      "POST /v1/orgs/o1/channel-integrations": () => json(201, { ...integration("gitlab"), doorbell: null }),
    });
    await openStepper();
    await toPeople();
    fireEvent.click(screen.getByLabelText("Recognise people by their sign-in username"));
    const confirm = await screen.findByRole("dialog", { name: "Recognise people by their sign-in username?" });
    expect(confirm.textContent).toContain(WARNING);
    fireEvent.click(within(confirm).getByRole("button", { name: "Turn on" }));
    await waitFor(() => expect(screen.getByLabelText("Recognise people by their sign-in username")).toBeChecked());
    // The warning stays visible once it is on.
    expect(screen.getByText(WARNING)).toBeInTheDocument();
    fireEvent.click(screen.getByRole("button", { name: "Next" }));
    fireEvent.click(await screen.findByRole("button", { name: "Connect" }));
    await waitFor(() => expect(calls.some((c) => c.key === "POST /v1/orgs/o1/channel-integrations")).toBe(true));
    expect(calls.find((c) => c.key === "POST /v1/orgs/o1/channel-integrations")?.body).toMatchObject({
      config: { sso_username_autolink: true, identity_provider: "sso" },
    });
  });

  it("shows the identity provider select only when there are several", async () => {
    setup([], {}, [
      { id: "sso", display_name: "Company sign-in" },
      { id: "lab", display_name: "Lab sign-in" },
    ]);
    await openStepper();
    await toPeople();
    expect(await screen.findByLabelText("Sign-in service")).toBeInTheDocument();
  });

  it("shows the new webhook address and secret once, in the one-time-secret dialog, then the done screen", async () => {
    setup([], {
      "POST /v1/orgs/o1/channel-integrations": () =>
        json(201, { ...integration("gitlab"), doorbell: { url: "https://aurora.example.org/connectors/gitlab/gl/doorbell/i1", secret: "s3cr3t-value" } }),
    });
    await openStepper();
    await toPeople();
    fireEvent.click(screen.getByRole("button", { name: "Next" }));
    fireEvent.click(await screen.findByRole("button", { name: "Connect" }));
    const dialog = await screen.findByRole("dialog", { name: "Webhook for gitlab.example.org" });
    expect(within(dialog).getByTestId("secret-key").textContent).toBe("s3cr3t-value");
    expect(dialog.textContent).toContain("https://aurora.example.org/connectors/gitlab/gl/doorbell/i1");
    expect(dialog.textContent).toContain("Settings › Webhooks");
    // Closing without a copy asks first.
    fireEvent.click(within(dialog).getByRole("button", { name: "I have saved it" }));
    fireEvent.click(await within(dialog).findByRole("button", { name: "Close anyway" }));
    expect(await screen.findByText(/GitLab at gitlab.example.org is ready\./)).toBeInTheDocument();
    expect(document.body.textContent).not.toContain("s3cr3t-value");
  });

  it("treats the whole address as the secret when the platform puts it in the address", async () => {
    setup([], {
      "POST /v1/orgs/o1/channel-integrations": () =>
        json(201, { ...integration("gitlab"), doorbell: { url: "https://aurora.example.org/connectors/jira/jira/doorbell/i1/zzz", secret: null } }),
    });
    await openStepper();
    await toPeople();
    fireEvent.click(screen.getByRole("button", { name: "Next" }));
    fireEvent.click(await screen.findByRole("button", { name: "Connect" }));
    const dialog = await screen.findByRole("dialog", { name: "Webhook for gitlab.example.org" });
    expect(within(dialog).getByTestId("secret-key").textContent).toContain("/doorbell/i1/zzz");
    expect(dialog.textContent).toContain("This address contains a secret: treat it like a password.");
  });

  it("reads an answer that leaves the secret out the same way (the generated type allows it)", async () => {
    setup([integration("gitlab")], {
      "POST /v1/channel-integrations/i1/doorbell-secret": () =>
        json(200, { url: "https://aurora.example.org/connectors/jira/jira/doorbell/i1/zzz" }),
    });
    wrap(<ChannelsView orgId="o1" />);
    fireEvent.click(await screen.findByRole("button", { name: "Generate a new secret" }));
    fireEvent.click(within(await screen.findByRole("dialog", { name: "Generate a new webhook secret?" })).getByRole("button", { name: "Generate" }));
    const dialog = await screen.findByRole("dialog", { name: "Webhook for gitlab.example.org" });
    expect(within(dialog).getByTestId("secret-key").textContent).toContain("/doorbell/i1/zzz");
    expect(dialog.textContent).toContain("This address contains a secret: treat it like a password.");
    expect(dialog.textContent).not.toContain("Secret token");
  });

  it("words a server that has no webhook after all", async () => {
    setup([integration("gitlab")], {
      "POST /v1/channel-integrations/i1/doorbell-secret": () => err(422, "doorbell_unsupported", "This connector has no webhook."),
    });
    wrap(<ChannelsView orgId="o1" />);
    fireEvent.click(await screen.findByRole("button", { name: "Generate a new secret" }));
    fireEvent.click(within(await screen.findByRole("dialog", { name: "Generate a new webhook secret?" })).getByRole("button", { name: "Generate" }));
    expect((await screen.findByRole("alert")).textContent).toBe("This server has no webhook to make a secret for.");
  });

  it("names the refused field and the reason, even one the form doesn't have", async () => {
    setup([], {
      "POST /v1/orgs/o1/channel-integrations:probe": () =>
        json(400, { error: { code: "invalid_request", message: "Invalid request.", details: { fields: [{ path: "/credentials", message: "must not be empty" }] } } }),
    });
    await openStepper();
    fireEvent.change(screen.getByLabelText("Your GitLab server"), { target: { value: "https://gitlab.example.org" } });
    fireEvent.click(screen.getByRole("button", { name: "Check" }));
    expect((await screen.findByRole("alert")).textContent).toBe("Some of the values are not valid: credentials: must not be empty.");
  });
});

describe("the sign-in-username switch on a connected platform", () => {
  const mm = (config: Record<string, unknown>, over: Record<string, unknown> = {}) =>
    integration("mattermost", { tenant_label: "chat.example.org", config, ...over });
  const MM_WARNING =
    "Only turn this on if every account on chat.example.org comes from your sign-in service. Someone who creates a local account with a colleague's username could then give that colleague's agents work in their name.";

  it("is on Mattermost too: off by default, with its help text, warning and without-it line; turning on asks, then patches", async () => {
    const calls = setup([mm({ server_url: "https://chat.example.org", _capabilities: {} })], {
      "PATCH /v1/channel-integrations/i1": () => json(200, mm({ sso_username_autolink: true, identity_provider: "sso" })),
    });
    wrap(<ChannelsView orgId="o1" />);
    const box = (await screen.findByLabelText("Recognise people by their sign-in username")) as HTMLInputElement;
    expect(box.checked).toBe(false);
    expect(screen.getByText("Safe only when every account on Mattermost is created by single sign-on.")).toBeInTheDocument();
    expect(screen.getByText(MM_WARNING)).toBeInTheDocument();
    expect(screen.getByText("Without it, people link their account the first time they write to an agent.")).toBeInTheDocument();
    fireEvent.click(box);
    const confirm = await screen.findByRole("dialog", { name: "Recognise people by their sign-in username?" });
    expect(confirm.textContent).toContain(MM_WARNING);
    expect(calls.some((c) => c.key.startsWith("PATCH"))).toBe(false);
    fireEvent.click(within(confirm).getByRole("button", { name: "Turn on" }));
    await waitFor(() => expect(calls.some((c) => c.key.startsWith("PATCH"))).toBe(true));
    expect(calls.find((c) => c.key.startsWith("PATCH"))?.body).toEqual({
      config: { server_url: "https://chat.example.org", sso_username_autolink: true, identity_provider: "sso" },
    });
  });

  it("turns off at once, and says when nobody has a username from the sign-in service", async () => {
    const calls = setup([mm({ sso_username_autolink: true, identity_provider: "sso" }, { sso_username_seen: false })], {
      "PATCH /v1/channel-integrations/i1": () => json(200, mm({ sso_username_autolink: false })),
    });
    wrap(<ChannelsView orgId="o1" />);
    expect(await screen.findByText("No member of Acme has a username from this sign-in service yet.")).toBeInTheDocument();
    fireEvent.click(screen.getByLabelText("Recognise people by their sign-in username"));
    await waitFor(() => expect(calls.some((c) => c.key.startsWith("PATCH"))).toBe(true));
    expect(screen.queryByRole("dialog")).toBeNull();
  });

  it("a tracker row has no shared bot or credential update, and can make a new webhook secret after a confirmation", async () => {
    const calls = setup([integration("gitlab")], {
      "POST /v1/channel-integrations/i1/doorbell-secret": () =>
        json(200, { url: "https://aurora.example.org/connectors/gitlab/gl/doorbell/i1", secret: "new-secret" }),
    });
    wrap(<ChannelsView orgId="o1" />);
    await screen.findByRole("button", { name: "Generate a new secret" });
    expect(screen.queryByText(/Shared bot/)).toBeNull();
    expect(screen.queryByRole("button", { name: "Update credentials" })).toBeNull();
    fireEvent.click(screen.getByRole("button", { name: "Generate a new secret" }));
    const confirm = await screen.findByRole("dialog", { name: "Generate a new webhook secret?" });
    expect(calls.some((c) => c.key.endsWith("doorbell-secret"))).toBe(false);
    fireEvent.click(within(confirm).getByRole("button", { name: "Generate" }));
    const shown = await screen.findByRole("dialog", { name: "Webhook for gitlab.example.org" });
    expect(within(shown).getByTestId("secret-key").textContent).toBe("new-secret");
  });
});
