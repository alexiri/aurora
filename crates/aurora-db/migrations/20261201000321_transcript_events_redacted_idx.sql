-- FIX-389 (D-606, SEC-214): a reply in a direct message asks whether anything in any
-- conversation of the agent was ever redacted before the platform is asked for the thread.
-- Without an index that reads every event of the agent's conversations.
-- Additive only. Plain CREATE INDEX, not CONCURRENTLY: migrations run inside a transaction here.
-- Partial: only redacted events are in it.
CREATE INDEX IF NOT EXISTS transcript_events_redacted_idx
    ON transcript_events (conversation_id)
    WHERE redacted_at IS NOT NULL;
