"use client";

import { useState, type ComponentProps } from "react";

import { Button } from "@/components/ui/button";
import { ConfirmDialog } from "@/components/ui/confirm-dialog";
import { Field, inputClass } from "@/components/ui/field";
import { SecretInput } from "@/components/ui/secret-input";
import { formatDay } from "@/lib/format-date";

/** The state of a saved repository's access token while it is edited. */
export function useTokenEdit() {
  const [replacing, setReplacing] = useState(false);
  const [token, setToken] = useState("");
  const [username, setUsername] = useState("");
  const [removing, setRemoving] = useState(false);

  /** What a save sends: nothing unless a new token was typed. */
  function body(): { token?: string; token_username?: string } {
    if (!replacing || !token.trim()) return {};
    return { token: token.trim(), ...(username.trim() ? { token_username: username.trim() } : {}) };
  }

  return { replacing, setReplacing, token, setToken, username, setUsername, removing, setRemoving, body };
}

type TokenEdit = ReturnType<typeof useTokenEdit>;

/** The "Access token" block of an edit dialog: what is saved, then Replace, Remove or Add a token. */
export function RepositoryTokenFields({ idPrefix, set, updatedAt, edit }: { idPrefix: string; set: boolean; updatedAt?: string | null; edit: TokenEdit }) {
  return (
    <div className="space-y-2">
      <p className="text-sm font-medium text-ink">Access token</p>
      {set ? (
        <p className="text-sm text-ink-2">A token is saved{updatedAt ? ` (since ${formatDay(updatedAt)})` : ""}.</p>
      ) : (
        <p className="text-sm text-ink-2">No token.</p>
      )}
      {edit.replacing ? (
        <div className="space-y-3">
          <Field id={`${idPrefix}-token`} label="New access token" hint="Use a token that can only read this repository. Aurora only reads.">
            <SecretInput id={`${idPrefix}-token`} value={edit.token} onChange={edit.setToken} aria-label="New access token" />
          </Field>
          <Field id={`${idPrefix}-user`} label="User name" hint="Most hosts accept any name. Bitbucket: x-token-auth">
            <input id={`${idPrefix}-user`} className={inputClass} value={edit.username} autoComplete="off" spellCheck={false} onChange={(e) => edit.setUsername(e.target.value)} />
          </Field>
          <Button
            type="button"
            variant="ghost"
            size="sm"
            onClick={() => {
              edit.setReplacing(false);
              edit.setToken("");
              edit.setUsername("");
            }}
          >
            Keep the current token
          </Button>
        </div>
      ) : (
        <div className="flex flex-wrap gap-2">
          <Button type="button" variant="outline" size="sm" onClick={() => edit.setReplacing(true)}>
            {set ? "Replace" : "Add a token"}
          </Button>
          {set ? (
            <Button type="button" variant="outline" size="sm" onClick={() => edit.setRemoving(true)}>
              Remove
            </Button>
          ) : null}
        </div>
      )}
    </div>
  );
}

export function RemoveTokenDialog({
  edit,
  description,
  busy,
  onConfirm,
}: {
  edit: TokenEdit;
  description: ComponentProps<typeof ConfirmDialog>["description"];
  busy: boolean;
  onConfirm: () => void;
}) {
  return (
    <ConfirmDialog
      open={edit.removing}
      onOpenChange={edit.setRemoving}
      title="Remove the access token?"
      description={description}
      confirmLabel="Remove token"
      danger
      busy={busy}
      onConfirm={onConfirm}
    />
  );
}
