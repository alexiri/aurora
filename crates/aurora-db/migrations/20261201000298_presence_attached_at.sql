-- (phase 6, C-1180) When a presence was last re-attached; NULL until then (it was attached when
-- it was created). A tracker connector sends no tag made before it.
ALTER TABLE channel_presences
    ADD COLUMN attached_at timestamptz NULL;
