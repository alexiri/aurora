-- P6-GL2-1: the route of a tool a request took (docs/03 Roles, routes and the account's role
-- limit). Audit only: no decision reads it. NULL for rows written before routes existed; for a
-- tool without routes the route id is the tool id.
ALTER TABLE request_log ADD COLUMN route_id text;
ALTER TABLE approvals ADD COLUMN route_id text;

-- The decision values of the whole route batch (P6-GL2-1 to -3), so that the later briefs need no
-- migration of their own. The list is `RequestDecision` in aurora-db (`repo/gateway.rs`); a test compares the
-- two. NOT VALID as in 20261201000304: the new list holds every old value, so no stored row can
-- break it, and new rows are checked as usual.
ALTER TABLE request_log DROP CONSTRAINT request_log_decision_check;
ALTER TABLE request_log ADD CONSTRAINT request_log_decision_check CHECK (decision IN (
    'allow', 'blocked', 'default_denied', 'egress_denied', 'governance_refused',
    'rate_limited', 'approval_denied', 'approval_expired', 'approved', 'guard_refused', 'error',
    'approval_parked', 'eval_read_only', 'tool_body_refused', 'tool_query_refused',
    'tool_scope_missing', 'app_untooled_blocked', 'read_only_connection',
    'app_path_refused', 'tool_default_off', 'push_too_many_refs')) NOT VALID;
