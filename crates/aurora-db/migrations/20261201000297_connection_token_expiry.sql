-- The expiry of a pasted token that backs an issue-tracker presence (docs/03, docs/08 §8.1). Not the
-- OAuth `credentials_expires_at`, which drives the gateway's refresh. The gateway role gets no new
-- grant: it never reads these.
ALTER TABLE app_connections
    ADD COLUMN token_expires_at timestamptz NULL,
    ADD COLUMN token_renewal text NULL CHECK (token_renewal IN ('automatic', 'manual')),
    ADD COLUMN token_renewal_reason text NULL CHECK (token_renewal_reason IN
        ('not_supported', 'refused', 'missing_scope', 'no_expiry', 'failed', 'unsaved_rotation')),
    ADD COLUMN token_expiry_notified_for timestamptz NULL,
    -- Since when the stored token has had to be replaced (a rotation that could not be stored,
    -- reason `unsaved_rotation`), and when its one e-mail went. Both end when a token is stored.
    ADD COLUMN token_unsaved_at timestamptz NULL,
    ADD COLUMN token_unsaved_notified_at timestamptz NULL;

-- A connector writing a rotated token back (`connection.credential_rotate`) is its own kind of
-- actor in the audit log. NOT VALID: adding a validated check reads the whole log under an
-- exclusive lock, and there is nothing to find, since every row satisfies the narrower list this
-- one replaces. New rows are checked all the same.
ALTER TABLE audit_log DROP CONSTRAINT audit_log_actor_kind_check;
ALTER TABLE audit_log
    ADD CONSTRAINT audit_log_actor_kind_check
        CHECK (actor_kind IN ('user', 'service', 'agent', 'system', 'instance_admin', 'connector'))
        NOT VALID;
