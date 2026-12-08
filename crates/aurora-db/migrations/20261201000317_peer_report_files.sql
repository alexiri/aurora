-- FIX-368 (D-588, C-1275): files a helper sends with a peer task's report, copied into the asking
-- conversation. Additive only. `peer_task_id` says which task brought a file; it goes null when the
-- task row goes (with either of its conversations), so `from_peer` is what keeps the copy waiting
-- for its turn afterwards. `peer_source` names the sending agent and the task for the notice of
-- the turn that gets the file, and outlives both.
ALTER TABLE attachments
    ADD COLUMN peer_task_id uuid REFERENCES peer_tasks (id) ON DELETE SET NULL,
    ADD COLUMN from_peer boolean NOT NULL DEFAULT false,
    ADD COLUMN peer_source text,
    ADD CONSTRAINT attachments_from_peer_inbound CHECK (NOT from_peer OR direction = 'in');
CREATE INDEX attachments_peer_task_idx ON attachments (peer_task_id)
    WHERE peer_task_id IS NOT NULL;
CREATE INDEX attachments_peer_pending_idx ON attachments (conversation_id)
    WHERE from_peer AND status = 'pending';
