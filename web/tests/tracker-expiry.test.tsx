import { fireEvent, screen, waitFor, within } from "@testing-library/react";
import { describe, expect, it, vi } from "vitest";

import { json } from "./support/api";
import { wrap } from "./support/render";
import { recordingFetch, T } from "./support/tracker";

let search = "";
vi.mock("next/navigation", () => ({
  useSearchParams: () => new URLSearchParams(search),
  useRouter: () => ({ push: vi.fn(), replace: vi.fn() }),
  useParams: () => ({}),
  usePathname: () => "/o/acme/w/ops/apps",
}));

import { AgentAttentionChip, AccountsBanner } from "@/components/accounts/attention";
import { AccountsList } from "@/components/accounts/accounts-list";
import { NeedsYouCard } from "@/components/attention/needs-you-feed";
import { NeedsYou } from "@/components/overview/needs-you";
import { NeedsYouOrg } from "@/components/org/needs-you-org";
import type { AttentionItem } from "@/lib/api/attention";

const item = (kind: "account_expiring" | "org_account_expiring", href: string): AttentionItem =>
  ({
    kind,
    id: `${kind}:c1`,
    level: kind === "account_expiring" ? "workspace" : "organization",
    topic: kind === "account_expiring" ? "accounts" : "apps",
    title: "The Night Manager token expires on 2026-12-09",
    detail: "Daneel stops answering on gitlab.example.org then. Paste a new token before it expires.",
    actors: [],
    since: T,
    state: "open",
    own: false,
    decision: false,
    can_decline: false,
    href,
    action: { label: "Replace token", href },
  }) as unknown as AttentionItem;

const WS_HREF = "/o/acme/w/ops/apps?tab=accounts";

describe("the expiry attention items", () => {
  it("offer Replace token in the workspace's Needs you, opening that account's dialog", async () => {
    recordingFetch({
      "GET /v1/workspaces/w1/attention": () => json(200, { items: [item("account_expiring", WS_HREF)], count: 1 }),
      "GET /v1/attention/counts": () => json(200, { workspace: { count: 1, topics: { accounts: 1 } }, organization: null, administration: null }),
    });
    wrap(<NeedsYou wsId="w1" base="/o/acme/w/ops" />);
    expect(await screen.findByText("The Night Manager token expires on 2026-12-09")).toBeInTheDocument();
    expect(screen.getByRole("link", { name: "Replace token" })).toHaveAttribute("href", `${WS_HREF}&reconnect=c1`);
  });

  it("offer it in a level's feed card", () => {
    wrap(<NeedsYouCard id="x" count={1} items={[item("org_account_expiring", "/o/acme/apps?tab=accounts")]} />);
    expect(screen.getByRole("link", { name: /^Replace token:/ })).toHaveAttribute("href", "/o/acme/apps?tab=accounts&reconnect=c1");
  });

  it("offer it in the organization's Needs you", async () => {
    recordingFetch({
      "GET /v1/orgs/o1/attention": () => json(200, { items: [item("org_account_expiring", "/o/acme/apps?tab=accounts")], count: 1 }),
      "GET /v1/orgs/o1/invitations": () => json(200, { items: [], next_cursor: null }),
    });
    wrap(<NeedsYouOrg orgId="o1" orgSlug="acme" />);
    expect(await screen.findByRole("link", { name: /^Replace token:/ })).toHaveAttribute("href", "/o/acme/apps?tab=accounts&reconnect=c1");
  });
});

const account = (token: Record<string, unknown> | null, over: Record<string, unknown> = {}) => ({
  ref: { type: "connection", id: "c1" },
  kind: "app",
  name: "Night Manager",
  scope: "workspace",
  app: { app_id: "gitlab", name: "GitLab" },
  agents: [],
  levels: [],
  given: true,
  health: { state: "working" },
  can: { manage: true, give_access: true, change_access: true },
  backs_presences: [{ id: "p1", agent: { id: "a1", name: "Daneel" }, integration_label: "gitlab.example.org" }],
  token,
  ...over,
});
const soon = new Date(Date.now() + 5 * 86_400_000).toISOString();
const later = new Date(Date.now() + 60 * 86_400_000).toISOString();

describe("the agent header", () => {
  const accounts = (...items: unknown[]) => ({ "GET /v1/workspaces/w1/accounts": () => json(200, { items }) });

  it("counts a token that expires within 14 days, and the banner above the message box does not", async () => {
    recordingFetch(accounts(account({ renewal: "manual", expires_at: soon, renewal_reason: null })));
    wrap(
      <>
        <AgentAttentionChip workspaceId="w1" agentId="a1" accessHref="/x" />
        <AccountsBanner workspaceId="w1" agent={{ id: "a1", name: "Daneel" }} base="/o/acme/w/ops" />
      </>,
    );
    expect(await screen.findByRole("link", { name: "1 account needs attention" })).toBeInTheDocument();
    expect(screen.queryByRole("list", { name: "Accounts that need attention" })).toBeNull();
  });

  it("does not count one that renews itself or expires later", async () => {
    const calls = recordingFetch(
      accounts(
        account({ renewal: "automatic", expires_at: soon, renewal_reason: null }),
        account({ renewal: "manual", expires_at: later, renewal_reason: null }, { ref: { type: "connection", id: "c2" } }),
      ),
    );
    wrap(<AgentAttentionChip workspaceId="w1" agentId="a1" accessHref="/x" />);
    await waitFor(() => expect(calls.length).toBeGreaterThan(0));
    await new Promise((r) => setTimeout(r, 20));
    expect(screen.queryByRole("link")).toBeNull();
  });
});

describe("replacing a token from the account's list", () => {
  /** Replaces the token in the dialog; the re-attach then answers as `reattach` says. */
  async function replaceToken(reattach: () => Response) {
    search = "reconnect=c1";
    const app = {
      app_id: "gitlab",
      name: "GitLab",
      package_id: "gitlab",
      package_version: "1.0.0",
      available: true,
      connect: [
        {
          id: "token",
          kind: "fields",
          fields: [{ name: "access_token", label: "Token", type: "secret", required: true, store: "credentials" }],
          scopes: [],
          probe_scopes: [],
          access_levels: [],
          default_scopes: [],
        },
      ],
    };
    const conn = {
      id: "c1",
      label: "Night Manager",
      app_id: "gitlab",
      status: "active",
      scopes: [],
      injecting: [],
      metadata: {},
      missing_scopes: [],
      backs_presences: [],
      access: "write",
    };
    const calls = recordingFetch({
      "GET /v1/workspaces/w1/accounts": () => json(200, { items: [account(null)] }),
      "GET /v1/apps/gitlab": () => json(200, app),
      "GET /v1/workspaces/w1/connections": () => json(200, { items: [conn], next_cursor: null }),
      "POST /v1/apps/gitlab/connect": () => json(200, { kind: "connected", missing_scopes: [], connection: conn }),
      "POST /v1/presences/p1/reattach": reattach,
    });
    wrap(<AccountsList scope={{ kind: "workspace", id: "w1" }} orgId="o1" canOwn />);
    const dialog = await screen.findByRole("dialog", { name: /Reconnect GitLab/ });
    fireEvent.change(await within(dialog).findByLabelText(/^Token/), { target: { value: "glpat-new" } });
    expect(calls.some((c) => c.key.endsWith("/reattach"))).toBe(false);
    fireEvent.click(within(dialog).getByRole("button", { name: "Reconnect" }));
    await waitFor(() => expect(calls.some((c) => c.key === "POST /v1/presences/p1/reattach")).toBe(true));
    search = "";
  }

  // An agent that could not start again is named, not silently left off.
  const notice = () => screen.findByText(/The new token is saved, but Daneel didn't start listening again/, { selector: "div" });
  const OWNER = "An owner of the agent's workspace can replace the token from the agent's chats.";

  it("re-attaches the agent that answers with it, after the new token is stored, and says when only an owner may", async () => {
    await replaceToken(() => json(403, { error: { code: "presence_attach_owner_only", message: "x" } }));
    expect((await notice()).textContent).toBe(`The new token is saved, but Daneel didn't start listening again. ${OWNER}`);
  });

  it.each([
    [
      "a 503",
      () => json(503, { error: { code: "connector_unavailable", message: "x" } }),
      "The chat platform host did not answer in time. Try again in a moment.",
    ],
    [
      "a lost connection",
      (): Response => {
        throw new TypeError("Failed to fetch");
      },
      "Could not reach the server. Check your connection and try again.",
    ],
  ])("shows %s as it is, without blaming permissions", async (_what, reattach, said) => {
    await replaceToken(reattach);
    const text = (await notice()).textContent ?? "";
    expect(text).toContain(said);
    expect(text).not.toContain("owner");
  });
});
