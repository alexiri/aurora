-- FIX-308: the gateway logs five refusal decisions the CHECK did not allow. The insert of such a
-- row failed, and its batch with it. The list is `RequestDecision` in aurora-db
-- (`repo/gateway.rs`); a test compares the two. Partitions inherit the constraint.
ALTER TABLE request_log DROP CONSTRAINT request_log_decision_check;
ALTER TABLE request_log ADD CONSTRAINT request_log_decision_check CHECK (decision IN (
    'allow', 'blocked', 'default_denied', 'egress_denied', 'governance_refused',
    'rate_limited', 'approval_denied', 'approval_expired', 'approved', 'guard_refused', 'error',
    'approval_parked', 'eval_read_only', 'tool_body_refused', 'tool_query_refused',
    'tool_scope_missing', 'app_untooled_blocked', 'read_only_connection'));
