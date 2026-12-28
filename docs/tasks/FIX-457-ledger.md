# FIX-457 ledger: aurora-api tests

## Files reviewed

All files of the area are reviewed. Each test's assertions were read in a condensed view;
candidates were then read in full with the code they test. A second pass compared the tests by
feature (see below). A file with no line below is unchanged.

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
| `tests/it/main.rs::init_scim_logs` (and its helper `scim_test_logs`) | dropped | no assertion, cannot fail | |
| `tests/it/audit_atomic.rs::best_effort_writer_refuses_critical_events_in_debug_builds` (security) | repaired, now `each_writer_refuses_the_other_class_of_success_in_debug_builds` | cannot fail: only read the critical list, never reached a writer | seen failing with both debug assertions removed, and again with only the one of the critical writer removed |
| `tests/it/conversations.rs::hosted_agent_disabled_is_422` | repaired | cannot fail: hosted agents are on by default, so its `if` skipped the assertion | seen failing with the refusal removed |
| `src/domains/channels/cards/build.rs::label_is_name_handle_workspace` | dropped | copy | `tests/it/channels_inbox.rs::the_dm_picker_names_every_choice_with_its_workspace` (same labels, exact); seen failing |
| `tests/it/oidc.rs::unverified_email_refused_when_required` (security) | dropped | copy | `oidc.rs::unverified_email_is_always_refused_and_never_links` (seen failing) and, with the default setting, `auth.rs::instance_admin_flag_needs_verified_idp_email` |
| `tests/it/oidc.rs::sso_jit_without_rule_is_signup_closed` (security) | dropped | copy | `tests/it/auth.rs::sso_jit_closed_without_jit_or_invitation`; seen failing |
| `tests/it/oidc.rs::listed_verified_email_gets_instance_admin_on_signin` (security) | dropped | copy | `tests/it/auth.rs::instance_admin_flag_needs_verified_idp_email`; seen failing |

## Comparison by feature

Across the files of a group and the unit tests of its domains: one line per test (route or
function, caller, input, asserted result), look-alike pairs then read in full. A file matching two
groups is counted once.

| Group | Compared | Read in full | Dropped | Repaired |
|---|---|---|---|---|
| Channels and connectors | 563 | 24 | 1 | 0 |
| Grants, policy, simulate, approvals | 141 | 7 | 0 | 0 |
| Sign-in, tokens, SCIM, groups, roles, access | 369 | 25 | 3 | 0 |
| Plugins, apps, OAuth, accounts, secrets, keys | 319 | 12 | 0 | 0 |
| Skills, skill libraries, home, agent templates and helpers | 386 | 14 | 0 | 0 |
| Hosted, runner plane, sandbox, previews, SSH, files, terminal | 444 | 12 | 0 | 0 |
| Peers, follow-ups, watches, schedules, webhooks, evals, jobs | 337 | 5 | 0 | 0 |
| Models, usage, limits, admin, settings, audit, timeline, tool problems | 436 | 8 | 0 | 1 |
| The rest (attachments, push, memory, conversations, tools, foundation) | 323 | 22 | 0 | 1 |
| Total | 3,318 | 129 | 4 | 2 |

Named as proof in `docs/tests/*-coverage.md`, so kept although another test covers them:
`hosted::no_model_key_fails_before_any_sandbox_start` and
`home_app_skills::an_agent_without_a_grant_gets_nothing_of_the_app`.
