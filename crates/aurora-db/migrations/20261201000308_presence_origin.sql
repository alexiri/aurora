-- P6-BOTTOKEN (D-541, D-542, C-1233, SEC-185): a dedicated presence's account is one Aurora had
-- created, or one that existed and whose token a person pasted. `account_kind` says whether the
-- platform calls it a bot, or a person confirmed it is a service account.
ALTER TABLE channel_presences
    ADD COLUMN origin text NOT NULL DEFAULT 'created'
        CHECK (origin IN ('created', 'pasted')),
    ADD COLUMN account_kind text NOT NULL DEFAULT 'bot'
        CHECK (account_kind IN ('bot', 'service_account'));
