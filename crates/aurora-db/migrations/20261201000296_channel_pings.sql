-- Issue trackers as channels (docs/13 §5.13, docs/03).

-- The SSO username from the provider's `username_claim`, written at every sign-in. Not unique: a
-- provider may repeat a username, and the auto-link then links nobody.
ALTER TABLE user_identities
    ADD COLUMN username text NULL CHECK (username IS NULL OR char_length(username) BETWEEN 1 AND 255);
CREATE INDEX user_identities_provider_username_idx ON user_identities (provider_id, lower(username));

ALTER TABLE user_links DROP CONSTRAINT user_links_method_check;
ALTER TABLE user_links
    ADD CONSTRAINT user_links_method_check
        CHECK (method IN ('verified_email', 'sign_in_link', 'admin', 'sso_username'));
-- A username can be taken over by renaming a platform account to it: on one integration a person
-- is found by username once. A second account with that username links nobody until the first
-- link is removed.
CREATE UNIQUE INDEX user_links_one_sso_username_uq ON user_links (integration_id, user_id)
    WHERE method = 'sso_username';

-- The app connection whose token a presence uses. NO ACTION, checked at commit (deferred): one
-- delete that removes the presence and the connection together passes even though a cascade
-- removes the connection first; a plain delete of the connection is refused first by the API.
ALTER TABLE channel_presences
    ADD COLUMN connection_id uuid NULL REFERENCES app_connections (id) ON DELETE NO ACTION
        DEFERRABLE INITIALLY DEFERRED,
    ADD COLUMN setup jsonb NULL,
    ADD CONSTRAINT channel_presences_one_credential_check
        CHECK (connection_id IS NULL OR credentials_ref IS NULL);
CREATE INDEX channel_presences_connection_idx ON channel_presences (connection_id)
    WHERE connection_id IS NOT NULL;

-- The message of the last turn the agent answered in a thread: the next read starts after it.
ALTER TABLE thread_links ADD COLUMN history_after text NULL;
