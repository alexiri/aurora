import { fireEvent, screen, waitFor, within } from "@testing-library/react";
import { describe, expect, it, vi } from "vitest";

import { err, json } from "./support/api";
import { wrap } from "./support/render";
import { recordingFetch } from "./support/tracker";

vi.mock("next/navigation", () => ({
  useSearchParams: () => new URLSearchParams(""),
  useRouter: () => ({ push: vi.fn(), replace: vi.fn() }),
  useParams: () => ({}),
  usePathname: () => "/",
}));

import { RenewalLine } from "@/components/accounts/renewal-line";
import { AccountMenu } from "@/components/accounts/account-menu";
import { attentionActionHref, expiringSoon, linkMethodLabel, type TokenState } from "@/lib/channels";
import type { Account } from "@/lib/api/accounts";

const tok = (over: Partial<TokenState>): TokenState => ({ expires_at: "2027-03-01T12:00:00Z", renewal: "manual", renewal_reason: null, renews_at: null, ...over });
const text = () => screen.getByTestId("account-renewal-line").textContent ?? "";

describe("the renewal line", () => {
  it("says when it renews next", () => {
    wrap(<RenewalLine token={tok({ renewal: "automatic", renews_at: "2027-01-30T12:00:00Z" })} />);
    expect(text()).toMatch(/Renewed automatically, next on .*2027/);
    expect(text()).toMatch(/30/);
  });

  it("says Renewed automatically when the date is not known", () => {
    wrap(<RenewalLine token={tok({ renewal: "automatic", expires_at: null })} />);
    expect(text()).toBe("Renewed automatically");
  });

  it.each([["manual"], [null]])("asks for a new token before %s renewal expires", (renewal) => {
    wrap(<RenewalLine token={tok({ renewal })} />);
    expect(text()).toMatch(/^Expires on .*2027; renew it by pasting a new token$/);
  });

  it.each([
    ["not_supported", "This server doesn't let a token renew itself."],
    ["refused", "This server doesn't let a token renew itself."],
    ["missing_scope", "The token needs the api scope to renew itself."],
    ["failed", "The last renewal failed."],
  ])("gives the reason %s as a second line", (renewal_reason, line) => {
    wrap(<RenewalLine token={tok({ renewal_reason })} />);
    expect(screen.getByText(line)).toBeInTheDocument();
    expect(text()).toMatch(/Expires on/);
  });

  it("says Never expires", () => {
    wrap(<RenewalLine token={tok({ expires_at: null, renewal_reason: "no_expiry" })} />);
    expect(text()).toBe("Never expires");
  });

  it.each([["2027-03-01T12:00:00Z"], [null]])("replaces the expiry with the unsaved rotation (%s)", (expires_at) => {
    wrap(<RenewalLine token={tok({ expires_at, renewal_reason: "unsaved_rotation" })} />);
    expect(text()).toBe("A new token couldn't be saved. Paste a new token now.");
  });

  it("is nothing for an account with no report", () => {
    const { container } = wrap(<RenewalLine token={null} />);
    expect(container.querySelector('[data-testid="account-renewal-line"]')).toBeNull();
  });

  it("names who an account answers tags for", () => {
    wrap(<RenewalLine token={tok({})} backs={[{ id: "p1", agent: { id: "a1", name: "Daneel" }, integration_label: "gitlab.example.org" }]} />);
    expect(screen.getByText("Used by Daneel to answer tags on gitlab.example.org")).toBeInTheDocument();
  });
});

describe("the helpers", () => {
  const now = Date.parse("2027-02-20T00:00:00Z");

  it("counts a token that needs a person from 14 days before it expires, or when it could not be saved", () => {
    expect(expiringSoon(tok({ expires_at: "2027-03-01T00:00:00Z" }), now)).toBe(true);
    expect(expiringSoon(tok({ expires_at: "2027-03-10T00:00:00Z" }), now)).toBe(false);
    expect(expiringSoon(tok({ renewal: "automatic", expires_at: "2027-02-22T00:00:00Z" }), now)).toBe(false);
    expect(expiringSoon(tok({ expires_at: null, renewal_reason: "unsaved_rotation" }), now)).toBe(true);
    expect(expiringSoon(null, now)).toBe(false);
  });

  it("labels the sign-in username link method", () => {
    expect(linkMethodLabel("sso_username")).toBe("Signed-in username");
    expect(linkMethodLabel("sign_in_link")).toBe("sign in link");
  });

  it("sends the Replace token action to that account's dialog", () => {
    const item = { kind: "account_expiring" as const, id: "account_expiring:c1", action: { label: "Replace token", href: "/o/acme/w/ops/accounts" } };
    expect(attentionActionHref(item, item.action)).toBe("/o/acme/w/ops/accounts?reconnect=c1");
    expect(attentionActionHref({ kind: "org_account_expiring", id: "org_account_expiring:c2" }, { href: "/o/acme/apps?tab=accounts" })).toBe(
      "/o/acme/apps?tab=accounts&reconnect=c2",
    );
    expect(attentionActionHref({ kind: "approval", id: "approval:x" }, { href: "/o/acme" })).toBe("/o/acme");
  });
});

const account = (backs: unknown[]) =>
  ({
    ref: { type: "connection", id: "c1" },
    kind: "app",
    name: "Night Manager",
    scope: "workspace",
    agents: [],
    levels: ["read"],
    health: { state: "working" },
    can: { manage: true, give_access: true, change_access: true },
    backs_presences: backs,
    token: null,
  }) as unknown as Account;

const menu = (a: Account) => (
  <AccountMenu account={a} scope={{ kind: "workspace", id: "w1" }} orgId="o1" replacing={false} onReplacingChange={() => {}} />
);
const open = () => fireEvent.keyDown(screen.getByRole("button", { name: "More for Night Manager" }), { key: "Enter" });

describe("an account that backs an agent's tags", () => {
  it("cannot be removed, with the reason", async () => {
    recordingFetch({});
    wrap(menu(account([{ id: "p1", agent: { id: "a1", name: "Daneel" }, integration_label: "gitlab.example.org" }])));
    open();
    const item = await screen.findByRole("menuitem", { name: /Remove/ });
    expect(item).toHaveAttribute("aria-disabled", "true");
    expect(within(item).getByText("Disconnect Daneel from gitlab.example.org first.")).toBeInTheDocument();
  });

  it("words a stale page's 409 the same way", async () => {
    const calls = recordingFetch({
      "DELETE /v1/connections/c1": () =>
        json(409, { error: { code: "connection_in_use", message: "x", details: { agent: { id: "a1", name: "Daneel" }, integration_label: "gitlab.example.org" } } }),
      "GET /v1/orgs/o1": () => err(404, "not_found"),
    });
    wrap(menu(account([])));
    open();
    fireEvent.click(await screen.findByRole("menuitem", { name: "Remove" }));
    fireEvent.click(within(await screen.findByRole("dialog")).getByRole("button", { name: "Remove" }));
    await waitFor(() => expect(calls.some((c) => c.key === "DELETE /v1/connections/c1")).toBe(true));
    expect(await screen.findByText("Disconnect Daneel from gitlab.example.org first.")).toBeInTheDocument();
  });
});
