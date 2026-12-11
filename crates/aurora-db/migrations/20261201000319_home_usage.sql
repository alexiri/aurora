-- FIX-376 (D-597, C-1279): how much a computer's saved files take, as the supervisor measured it
-- inside the sandbox. For display only (the agent's uid can change what it reports). Additive:
-- nullable columns, no rewrite of existing rows, no index. All five are cleared together by a
-- removal of the home.
ALTER TABLE sandboxes
    ADD COLUMN home_used_bytes        bigint,
    ADD COLUMN home_capacity_bytes    bigint,
    ADD COLUMN home_used_method       text
        CONSTRAINT sandboxes_home_used_method_check CHECK (home_used_method IN ('filesystem', 'walk')),
    ADD COLUMN home_used_complete     boolean,
    -- The API's own receive time of the report, not the supervisor's clock.
    ADD COLUMN home_used_measured_at  timestamptz;
