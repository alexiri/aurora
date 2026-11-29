-- (phase 6, P6-FRIC-1A, C-1193..C-1198, D-472, D-527) Tool problems: what agents report about the
-- tools they struggled with, grouped into issues. `friction_issue_states` and
-- `friction_issue_events` are written from P6-FRIC-1B. `platform_tool_calls` is a ledger like
-- `request_log`: ids, the tool and the outcome, never arguments or results.

CREATE TABLE friction_issues (
    id                  uuid PRIMARY KEY,
    number              bigint GENERATED ALWAYS AS IDENTITY,
    title               text NULL,
    automatic_title     text NOT NULL,
    description         text NULL,
    target_kind         text NOT NULL CHECK (target_kind IN
                            ('app_operation', 'app', 'platform_tool', 'aurora_agent', 'app_skill',
                             'library_skill', 'sandbox')),
    category            text NOT NULL,
    signal              text NOT NULL,
    reports             integer NOT NULL DEFAULT 0,
    repeats             integer NOT NULL DEFAULT 0,
    distinct_agents     integer NOT NULL DEFAULT 0,
    distinct_workspaces integer NOT NULL DEFAULT 0,
    distinct_orgs       integer NOT NULL DEFAULT 0,
    first_seen_at       timestamptz NOT NULL,
    last_seen_at        timestamptz NOT NULL,
    versions            jsonb NOT NULL DEFAULT '{}',
    merged_into         uuid NULL REFERENCES friction_issues (id) ON DELETE CASCADE,
    created_at          timestamptz NOT NULL DEFAULT now(),
    UNIQUE (number)
);
CREATE INDEX friction_issues_last_seen_idx ON friction_issues (last_seen_at DESC);
CREATE INDEX friction_issues_agents_idx ON friction_issues (distinct_agents DESC)
    WHERE merged_into IS NULL;
CREATE INDEX friction_issues_merged_idx ON friction_issues (merged_into)
    WHERE merged_into IS NOT NULL;

CREATE TABLE friction_fingerprints (
    fingerprint text PRIMARY KEY,
    issue_id    uuid NOT NULL REFERENCES friction_issues (id) ON DELETE CASCADE,
    target_kind text NOT NULL,
    target      text NOT NULL,
    maintainer  text NOT NULL,
    major       text NOT NULL,
    category    text NOT NULL,
    signal      text NOT NULL,
    created_at  timestamptz NOT NULL DEFAULT now()
);
CREATE INDEX friction_fingerprints_issue_idx ON friction_fingerprints (issue_id);
CREATE INDEX friction_fingerprints_target_idx
    ON friction_fingerprints (target_kind, target, signal);

CREATE TABLE friction_reports (
    id               uuid PRIMARY KEY,
    issue_id         uuid NOT NULL REFERENCES friction_issues (id) ON DELETE CASCADE,
    org_id           uuid NOT NULL REFERENCES organizations (id) ON DELETE CASCADE,
    workspace_id     uuid NOT NULL REFERENCES workspaces (id) ON DELETE CASCADE,
    agent_id         uuid NOT NULL REFERENCES agents (id) ON DELETE CASCADE,
    conversation_id  uuid NOT NULL REFERENCES conversations (id) ON DELETE CASCADE,
    turn_id          uuid NOT NULL,
    turn_started_at  timestamptz NOT NULL,
    target_kind      text NOT NULL,
    target           text NOT NULL,
    maintainer       text NOT NULL,
    package_id       text NULL,
    library_id       uuid NULL REFERENCES skill_libraries (id) ON DELETE SET NULL,
    version          text NOT NULL,
    version_at       timestamptz NULL,
    category         text NOT NULL CHECK (category IN
                         ('error_unclear', 'docs_wrong', 'docs_missing', 'missing_operation',
                          'unexpected_response', 'limits', 'access_confusing', 'other')),
    outcome          text NOT NULL CHECK (outcome IN ('worked_around', 'retried_ok', 'gave_up')),
    tried            text NOT NULL CHECK (char_length(tried) BETWEEN 1 AND 400),
    happened         text NOT NULL CHECK (char_length(happened) BETWEEN 1 AND 400),
    workaround       text NULL CHECK (char_length(workaround) BETWEEN 1 AND 600),
    harness          text NULL,
    model            text NULL,
    signal           text NOT NULL,
    flagged          boolean NOT NULL DEFAULT false,
    evidence         jsonb NOT NULL DEFAULT '{}',
    evidence_summary jsonb NOT NULL DEFAULT '[]',
    repeats          integer NOT NULL DEFAULT 0,
    day              date NOT NULL,
    created_at       timestamptz NOT NULL DEFAULT now(),
    CHECK (outcome <> 'worked_around' OR workaround IS NOT NULL),
    UNIQUE (agent_id, target_kind, target, category, day)
);
CREATE INDEX friction_reports_issue_idx ON friction_reports (issue_id, created_at DESC);
CREATE INDEX friction_reports_agent_day_idx ON friction_reports (agent_id, day);
CREATE INDEX friction_reports_created_idx ON friction_reports (created_at);
CREATE INDEX friction_reports_org_idx ON friction_reports (org_id, issue_id);
CREATE INDEX friction_reports_workspace_idx ON friction_reports (workspace_id);
CREATE INDEX friction_reports_conversation_idx ON friction_reports (conversation_id);
CREATE INDEX friction_reports_library_idx ON friction_reports (library_id)
    WHERE library_id IS NOT NULL;

CREATE TABLE friction_issue_reporters (
    issue_id        uuid NOT NULL REFERENCES friction_issues (id) ON DELETE CASCADE,
    agent_id        uuid NOT NULL,
    org_id          uuid NOT NULL REFERENCES organizations (id) ON DELETE CASCADE,
    workspace_id    uuid NOT NULL,
    reports         integer NOT NULL DEFAULT 0,
    repeats         integer NOT NULL DEFAULT 0,
    first_report_at timestamptz NOT NULL,
    last_report_at  timestamptz NOT NULL,
    PRIMARY KEY (issue_id, agent_id)
);
CREATE INDEX friction_issue_reporters_org_idx ON friction_issue_reporters (org_id, issue_id);

CREATE TABLE friction_issue_states (
    id                uuid PRIMARY KEY,
    issue_id          uuid NOT NULL REFERENCES friction_issues (id) ON DELETE CASCADE,
    org_id            uuid NULL REFERENCES organizations (id) ON DELETE CASCADE,
    status            text NOT NULL DEFAULT 'unresolved'
                          CHECK (status IN ('unresolved', 'resolved', 'ignored')),
    new               boolean NOT NULL,
    regressed         boolean NOT NULL,
    back_from_ignore  boolean NOT NULL,
    resolve           jsonb NULL,
    ignore            jsonb NULL,
    ignore_ends_at    timestamptz NULL,
    version           integer NOT NULL DEFAULT 1,
    updated_at        timestamptz NOT NULL DEFAULT now()
);
CREATE UNIQUE INDEX friction_issue_states_dashboard_uq ON friction_issue_states
    (issue_id, coalesce(org_id, '00000000-0000-0000-0000-000000000000'::uuid));
CREATE INDEX friction_issue_states_org_idx ON friction_issue_states (org_id)
    WHERE org_id IS NOT NULL;
CREATE INDEX friction_issue_states_ignore_idx ON friction_issue_states (ignore_ends_at)
    WHERE ignore_ends_at IS NOT NULL;

CREATE TABLE friction_issue_events (
    id             uuid PRIMARY KEY,
    issue_id       uuid NOT NULL REFERENCES friction_issues (id) ON DELETE CASCADE,
    org_id         uuid NULL REFERENCES organizations (id) ON DELETE CASCADE,
    kind           text NOT NULL,
    action_id      uuid NULL,
    by_user_id     uuid NULL REFERENCES users (id) ON DELETE SET NULL,
    before         jsonb NULL,
    after          jsonb NULL,
    note           text NULL CHECK (char_length(note) <= 300),
    other_issue_id uuid NULL,
    at             timestamptz NOT NULL DEFAULT now()
);
CREATE INDEX friction_issue_events_issue_idx ON friction_issue_events (issue_id, at DESC);
CREATE INDEX friction_issue_events_action_idx ON friction_issue_events (action_id);
CREATE INDEX friction_issue_events_org_idx ON friction_issue_events (org_id)
    WHERE org_id IS NOT NULL;
CREATE INDEX friction_issue_events_user_idx ON friction_issue_events (by_user_id)
    WHERE by_user_id IS NOT NULL;

CREATE TABLE platform_tool_calls (
    id              uuid PRIMARY KEY,
    ts              timestamptz NOT NULL DEFAULT now(),
    org_id          uuid NOT NULL,
    workspace_id    uuid NOT NULL,
    agent_id        uuid NOT NULL,
    conversation_id uuid NOT NULL,
    turn_id         uuid NULL,
    tool            text NOT NULL CHECK (tool ~ '^[a-z0-9_]{1,64}$'),
    ok              boolean NOT NULL,
    error_code      text NULL CHECK (char_length(error_code) <= 64),
    latency_ms      integer NOT NULL
);
CREATE INDEX platform_tool_calls_turn_idx ON platform_tool_calls (turn_id, ts);
CREATE INDEX platform_tool_calls_ts_idx ON platform_tool_calls (ts);
