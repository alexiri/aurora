"use client";

import Link from "next/link";

import { NeedsYouRow } from "@/components/attention/needs-you-feed";
import { Notice } from "@/components/ui/notice";
import { buttonVariants } from "@/components/ui/button";
import { AppIcon } from "@/components/ui/app-icon";
import type { AppSetup } from "@/lib/api/apps";
import type { SetupCheck } from "@/lib/api/onboarding";
import { adminRoutes } from "@/lib/routes";
import { cn } from "@/lib/utils";

/** An app people cannot sign in to for lack of an OAuth client (C-924). */
export type SignInGap = {
  appId: string;
  name: string;
  /** The package and OAuth client key the **Register an OAuth client** form is prefilled with. */
  pkg?: string;
  clientKey?: string;
  /** Another way to connect works (a token): informational only. */
  tokenOnly: boolean;
};

/** The setup status' `app_needs_oauth_client` / `app_token_only` checks (C-924), instance level. */
export function gapsFromChecks(checks: SetupCheck[]): SignInGap[] {
  return checks
    .filter((c) => (c.reason === "app_needs_oauth_client" || c.reason === "app_token_only") && c.app_id)
    .map((c) => ({
      appId: c.app_id!,
      name: c.value ?? c.app_id!,
      pkg: c.package ?? undefined,
      clientKey: c.client_key ?? undefined,
      tokenOnly: c.reason === "app_token_only",
    }));
}

/**
 * The same rule as the server's, for one organization's view of an app (C-931): a person's method
 * that needs only an OAuth client makes a gap; it is informational when another person's method works.
 */
export function gapFromSetup(s: AppSetup, pkg?: string): SignInGap | null {
  const people = s.methods.filter((m) => m.audience === "person");
  const only = (m: (typeof people)[number]) => m.needs.length === 1 && m.needs[0] === "oauth_client";
  const blocked = people.find((m) => only(m) && m.client_key);
  if (!blocked) return null;
  const works = people.some((m) => m.needs.length === 0);
  if (!works && !people.every((m) => m.needs.length === 0 || only(m))) return null;
  return { appId: s.app_id, name: s.name, pkg, clientKey: blocked.client_key ?? undefined, tokenOnly: works };
}

/** Apps of one package share one sign-in (Google Calendar, Drive, Gmail): one group, in the catalogue's order. */
export function groupGaps(gaps: SignInGap[]): SignInGap[][] {
  const groups = new Map<string, SignInGap[]>();
  for (const g of gaps) {
    const key = g.pkg ?? g.appId;
    groups.set(key, [...(groups.get(key) ?? []), g]);
  }
  return [...groups.values()];
}

/** "A", "A and B", "A, B and C". */
function joinNames(names: string[]): string {
  return names.length < 2 ? (names[0] ?? "") : `${names.slice(0, -1).join(", ")} and ${names[names.length - 1]}`;
}

/** The **Register an OAuth client** form, prefilled. */
function registerHref(g: SignInGap) {
  return adminRoutes.oauthClients({ ...(g.pkg ? { package: g.pkg } : {}), ...(g.clientKey ? { client_key: g.clientKey } : {}) });
}

/**
 * "Apps people can't sign in to yet" (C-924, P5-UX-6), on Administration › Overview: one informational line for the
 * apps people can connect with a token (`gaps` are those). The blocked ones are `SignInGapRows`.
 */
export function SignInGaps({ gaps }: { gaps: SignInGap[] }) {
  if (gaps.length === 0) return null;
  return (
    <section aria-labelledby="sign-in-gaps-h" data-testid="sign-in-gaps" className="space-y-3">
      <h2 id="sign-in-gaps-h" className="font-display text-base font-semibold text-ink">
        Apps people can&apos;t sign in to yet
      </h2>
      <Notice tone="neutral" role="status">
        People can connect {gaps.map((g) => g.name).join(", ")} with a token. Signing in with{" "}
        {gaps.length === 1 ? "it" : "them"} needs a sign-in app.{" "}
        {gaps.map((g, i) => (
          <span key={g.appId}>
            {i > 0 ? " · " : ""}
            <Link href={registerHref(g)} className="font-medium text-ink underline underline-offset-2">
              Register a sign-in app for {g.name}
            </Link>
          </span>
        ))}
      </Notice>
    </section>
  );
}

/**
 * (P5-REFINE-20, setup-5) The blocked gaps as rows of the one Needs you list (`NeedsYouRow`): one per package, with **Register a
 * sign-in app**. The token-only ones stay informational and are not rows.
 */
export function SignInGapRows({ gaps }: { gaps: SignInGap[] }) {
  return (
    <>
      {groupGaps(gaps.filter((g) => !g.tokenOnly)).map((group) => {
        const g = group[0]!;
        return (
          <NeedsYouRow
            key={g.pkg ?? g.appId}
            data-app={g.appId}
            data-apps={group.map((x) => x.appId).join(" ")}
            icon={<AppIcon appId={g.appId} name={g.name} />}
            title={`People can't sign in to ${joinNames(group.map((x) => x.name))} yet`}
            detail={`${group.length === 1 ? `${g.name} has no other way to connect.` : "They share one sign-in and have no other way to connect."} Register a sign-in app so people can sign in.`}
            action={
              <Link href={registerHref(g)} className={cn(buttonVariants({ size: "sm" }), "text-on-primary!")}>
                Register a sign-in app
              </Link>
            }
          />
        );
      })}
    </>
  );
}
