-- (phase 6, P6-FRIC-2, C-1204, D-472(g)) Failed calls without a report: per UTC day, target,
-- version and signal, how many calls of agents failed, and how many of those their turn got past.
-- Counts only: no text, and no id of a request, a turn, an agent or an organization. The daily
-- `friction_signals` job writes a whole day at once and prunes with the report retention.

CREATE TABLE friction_signals (
    day                date NOT NULL,
    target_kind        text NOT NULL CHECK (target_kind IN ('app_operation', 'platform_tool')),
    target             text NOT NULL,
    version            text NOT NULL,
    signal             text NOT NULL,
    failed             integer NOT NULL,
    recovered          integer NOT NULL,
    unrecovered        integer NOT NULL,
    agents             integer NOT NULL,
    organizations      integer NOT NULL,
    fingerprint_prefix text NOT NULL,
    PRIMARY KEY (day, target_kind, target, version, signal)
);
CREATE INDEX friction_signals_day_failed_idx ON friction_signals (day DESC, failed DESC);
