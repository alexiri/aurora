# FIX-457 ledger: aurora-api tests

## Files reviewed

All files of the area are reviewed. Each test's assertions were read in a condensed view;
candidates were then read in full with the code they test. A file with no line below is unchanged.

- `services/aurora-api/tests/it/`: every file.
- `services/aurora-api/tests/`: `accounts_queries.rs`, `db_spans.rs`, `managed_logs.rs`,
  `sec10_logs.rs`, `ssh_logs.rs`.
- `services/aurora-api/src/**`: every test module.

## Dropped and repaired

Paths are under `services/aurora-api/`.

| File and test | Action | Reason | Covered by |
|---|---|---|---|
| `src/domains/agent_templates/merge.rs::clean_merge_takes_both_edits` | dropped | copy | `adjacent_edits_merge_cleanly` (same file) |
| merge.rs `merging_with_an_unchanged_side_reproduces_the_changed_side` | dropped | same branch as another value | `one_side_unchanged_takes_the_other_whole` |
| merge.rs `the_same_inputs_merge_the_same_way_twice` | dropped | cannot fail: the merge uses no clock, randomness or hashed collection | |
| `src/domains/secrets/service.rs::model_cache_tests::ttl_is_ten_minutes` | dropped | a constant against its own value | expiry: `hit_miss_per_endpoint_and_key_and_ttl` |
| `src/domains/webhooks/service.rs::a_generated_secret_is_64_hex_characters_and_never_repeats` (security) | dropped | copy | `tests/it/webhooks.rs::rotate_secret_replaces_the_secret_at_once` (length, new differs from old) and `a_webhook_is_signed_by_default_with_a_secret_shown_once` (hex); seen failing with a constant secret |
| `tests/it/audit_atomic.rs::best_effort_writer_refuses_critical_events_in_debug_builds` (security) | dropped | only reads the critical list; never reaches the writer | `critical_flag_is_derived_and_filterable` and `aurora-core` `audit::tests::membership`; the first seen failing with `agent.create` made critical |
| `tests/it/main.rs::init_scim_logs` (and its helper `scim_test_logs`) | dropped | no assertion, cannot fail | |
