# FIX-458 ledger: Rust tests outside the API

## Files reviewed

- scripts/plugins: all four shell tests
- aurora-registry: every file (src/** inline tests and tests/it/*)
- aurora-hook-wit, aurora-plugin-sdk, aurora-sqlclass, aurora-client, aurora-crypto, aurora-channels, aurora-counters, aurora-connector-sdk, aurora-testkit, services/aurora-connector-host: every file
- aurora-protocol, aurora-secrets, aurora-template, aurora-webhook: every file
- services/aurora-cli, services/aurora-hookhost (nothing dropped), services/aurora-relay, services/aurora-terminator, aurora-config: every file
- aurora-core, aurora-db: every file
- aurora-policy, aurora-llm (nothing dropped): every file
- aurora-summary: every file
- services/aurora-runner: every file
- services/aurora-supervisor: every file
- services/aurora-gateway: every file (nothing dropped outside tests/it)
- connectors/jira, connectors/gitlab, connectors/fake, connectors/mattermost: every test
- tests/conformance, tests/e2e-gateway, tests/e2e-hosted: every test (nothing dropped; shared helper code not reviewed)

## Ledger
History = compares two kept old manifests, or pins what one old version changed.

### aurora-registry tests/it/builtin_versions.rs
| test | what | reason / cover |
|---|---|---|
| github_2_9_0_blocks_untooled_requests_and_reports_only_new_tools_over_2_8_0 | dropped, security | history; that shipped GitHub still blocks untooled requests: `github_3_0_0_converts_from_2_9_0` (seen failing) |
| github_2_8_0_file_warnings_stay_and_going_back_to_2_7_0_reports_them_lost | dropped | history |
| github_2_7_0_keeps_git_out_of_the_enterprise_api_and_reports_only_that_over_2_6_0 | dropped, security | history; that a shipped git route cannot lose `except_path` unnoticed: `web_link_notes_bump_ten_packages_and_widen_nothing` (seen failing) |
| github_2_0_0_upgrades_to_the_shipped_version_widening_only_the_enterprise_git_escape | dropped | history (compared with the kept 2.9.0, not the shipped one) |
| github_2_2_0_and_atlassian_1_1_0_declare_families_widening_only_the_git_escape_and_a_lookup | repaired | history removed; keeps the family members of the shipped packages, renamed `the_shipped_github_and_atlassian_packages_declare_their_families` |
| gitlab_1_11_0_…, 1_12_0_…, 1_14_0_…, 1_15_0_… (without widening / adds LFS) | dropped | history |
| gitlab_1_13_0_refuses_sudo_and_replaces_1_12_0_without_widening | dropped, security | history; that shipped GitLab still refuses `Sudo`: `gitlab_2_0_0_converts_from_1_20_0` (seen failing); that a version which drops the refused headers, parameters or token scope is reported by name: `widening::dropping_refused_headers_params_or_token_scopes_is_reported_by_name` (new) |
| gitlab_1_16_0_adds_file_warnings_…, gitlab_1_17_0_…, 1_18_0_…, 1_19_0_…, 1_20_0_… | dropped | history |
| atlassian_1_8_0_…, 1_9_0_…, 1_9_1_…, 1_9_3_…, 1_10_0_…, 1_11_0_…, 1_12_0_…, 1_13_0_… | dropped | history |
| atlassian_1_14_0_adds_own_comment_edit_and_delete_and_widens_nothing_else_of_1_13_0 | dropped, security | history; that shipped Jira keeps the own-comment conditions: `atlassian_1_15_0_blocks_untooled_jira_writes_and_widens_nothing_of_1_14_0` (seen failing) |
| web_link_notes_bump_ten_packages_and_widen_nothing | repaired | history removed (Atlassian step 1.9.1 to 1.9.3); upgrade checks of the other nine and the notes check unchanged |

Unused `tests/fixtures/previous/` manifests removed with them.

### aurora-registry, other files
| test | what | reason / cover |
|---|---|---|
| semver_precedence::numeric_identifiers_compare_numerically_and_rank_below_alphanumeric_ones | dropped | copy: `the_spec_ordering_example_holds` |
| semver_precedence::a_longer_identifier_list_ranks_above_its_prefix | dropped | copy: `the_spec_ordering_example_holds` |
| github_tools::both_github_apps_refuse_requests_no_tool_covers | dropped, security | a field of a kept old manifest; shipped packages: `builtin_versions::github_3_0_0_converts_from_2_9_0` (seen failing) |
| conditions::a_condition_needs_no_variables | dropped | checks its own fixture; `a_well_formed_condition_is_valid` loads it |
| conditions::an_older_reader_refuses_a_manifest_that_names_conditions | dropped | checks a struct the test defines; the key is asserted by `no_conditions_means_no_key_in_the_snapshot` |
| grants_params::a_boolean_only_reader_refuses_writes | dropped | checks a struct the test defines; the written value is asserted by `block_untooled_takes_false_true_or_writes_and_round_trips` |
| manifests::valid_full_has_no_violations, manifests::minimal_parses | dropped | copy: `every_builtin_and_fixture_validates_and_the_journey_keys_are_set` validates both fixtures |
| package_text::every_builtin_manifest_is_valid_with_its_text | dropped | copy: same test as above validates every built-in manifest |
| fallback_lint::the_valid_package_has_no_violation | dropped | copy: `tool_keys_rules` asserts no code for the same base package |
| app_folder_render::a_built_in_web_link_line_is_in_the_plugin_notes | dropped | copy: notes rendering is in the `full` snapshot; the line in shipped notes is `builtin_versions::web_link_notes_…` |
| library::builtin_github_and_gitlab_carry_no_library_block_and_stay_valid | dropped | history (a removed block) |

### Small crates
| test | what | reason / cover |
|---|---|---|
| aurora-hook-wit `tests::wit_present` | dropped | checks a constant made by `include_str!`; a missing file does not compile |
| aurora-crypto `crypto::aad_rendering` | dropped, security | copy: `crypto::fixture` opens a stored value bound to the rendered AAD (seen failing with the rendering changed) |
| aurora-testkit `harness_upstream::each_dialect_answers_…` | dropped | test of a test helper; its credential assertion checks only for none, and the harness tests fail loudly on a wrong answer |
| aurora-testkit `pool_size_tests::pool_size_defaults_to_five_and_honours_a_valid_override` | dropped | a tuning knob of the test helper |
| aurora-testkit `testkit::migration_set_hash_is_stable_sha256_prefix` | dropped | length and same answer twice: cannot fail for a reason that matters |
| aurora-testkit `testkit::kill_switch_forces_the_legacy_path` | dropped | without the variable set (never in the gates) it is a copy of `clone_carries_the_migrated_schema_and_migration_table` |
| aurora-protocol `protocol::registry_names_are_unique` | dropped | two schemas under one name write one file, which `schemas::checked_in_schemas_match_generated` rejects |
| aurora-protocol `runner::turn_result_usage_carries_by_model_unchanged` | dropped | plain serde round trip of a free JSON value; no wire shape asserted |
| aurora-template `hash::tree_files_agree_with_content_hash_inputs` | dropped | compares the hash of an empty string with itself; `golden_part_hashes` pins the hash |
| aurora-template `problem::codes_are_stable_and_complete` | dropped | checks only a prefix of the constants |
| aurora-template `archive::a_github_folder_is_refused_as_a_hidden_segment` | dropped, security | copy: second half of `validate::the_github_skip_tests_the_path_relative_to_the_template_folder` (seen failing) |
| aurora-webhook `tests::a_valid_config_compiles` | dropped | copy: every render test compiles a valid config through the same validation |

### cli, relay, terminator, config
| test | what | reason / cover |
|---|---|---|
| aurora-terminator `server::tests::client_traffic_touches_once_per_second` | dropped | `>=` cannot fail when the restart is missing; `session::keepalives_alone_keep_a_session_open…` and `the_lifetime_still_ends_a_keepalive_only_session` cover it (seen failing without `touch_client`) |
| aurora-terminator `session::shutdown_says_goodbye_to_every_session` | dropped | copy of `a_stop_signal_ends_open_and_late_sessions_with_the_notice` |
| aurora-relay `limits::tests::midnight_is_within_a_day` | dropped | copy: `limits::share_past_its_daily_quota_answers_429_preview_quota` |
| aurora-relay `edge::round_trip_reaches_the_app` | dropped | copy: `edge::header_hygiene_both_ways` |
| aurora-relay `edge::websocket_echo_round_trip` | dropped | copy: `behaviour::websocket_origin_matrix` |
| aurora-relay `listener_sanity::listener_accepts` | dropped | copy: `listener_survives_probe_and_second_connect` |
| aurora-relay `listener_sanity::fake_app_answers` | dropped | tests the test's own app |
| aurora-cli `examples_repo::pack_examples_templates_twice_is_byte_identical` | dropped | copy: `template::pack_default_name_and_deterministic_bytes` and the repack comparison in `publish_script` |
| aurora-config `config::k8s_core_namespace_is_accepted` | dropped | plain deserialisation of one key; `podman_ops_bind_defaults_to_loopback_and_overlap_is_refused` loads the same key |

### aurora-core
| test | what | reason / cover |
|---|---|---|
| `audit::tests::set_has_no_duplicates` | dropped | a duplicate in the constant list changes nothing |
| `dash_paths::every_path_starts_with_a_route_the_dashboard_knows` | dropped | repeats the `format!` prefixes; `paths_follow_the_information_architecture_table` asserts the exact paths |
| `limits::tests::spot_values` | repaired (`related_limits_fit_each_other`) | compared constants with their own values; the relations between limits stay |
| `sanitize::safe::tests::fix_178_minimal_case` | dropped, security | copy: `defanged_tokens_are_a_fixed_point_raw_and_escaped` sends the same input and asserts more |
| `secret::tests::clone_keeps_value` | dropped | derived `Clone` |
| `telemetry::tests::inject_is_a_noop_when_not_configured` | dropped | with no current span nothing is injected, configured or not: cannot fail |
| `token::tests::prefixes_are_distinct_four_chars` | dropped, security | `generate_shape_and_roundtrip` fails on a shared prefix or a wrong length |

### aurora-db
| test | what | reason / cover |
|---|---|---|
| `authz::tests::law` | dropped, security | asserted that `effective_role`, which returns its argument and has no product caller, returns its argument; the law is proved against the database by `authz_groups::no_binding_no_access_even_for_an_org_owner` and `own_workspace_access::the_two_views_are_equal_…` |
| `repo::timeline::tests::hint_rows_sql_names_a_constant_source` | dropped | checks that a SQL string contains a text written in it |

### aurora-policy, aurora-llm
| test | what | reason / cover |
|---|---|---|
| aurora-policy `ambiguous_bodies::unicode_escapes_are_one_spelling` | repaired, security | its bodies held no escape, so it only repeated the duplicate-name check; they now write the second name and the value with `\u` escapes |

### aurora-summary
| test | what | reason / cover |
|---|---|---|
| `lookup_cards::the_plan_builds_the_path_from_a_valid_value` | dropped, security | same branch as `the_card_path_is_redacted_but_the_variable_reads_the_raw_one` (a valid path segment becomes the read's path) and `a_name_given_twice_in_the_query_or_body_gives_no_read` |
| `lookup_cards::a_card_without_lookups_is_what_it_was` | dropped | an empty map gives an empty plan; its one path row is `template::tests::path_query_header` |

### services/aurora-runner
| test | what | reason / cover |
|---|---|---|
| `kubernetes::tests::invalid_toleration_is_a_startup_error` | dropped | `k8s_mock::settings_come_from_config` rejects a bad toleration through `from_config` |
| `kubernetes::tests::capabilities_advertise_claude_code_and_fake` | dropped | a constant against its own value; the configured list: `registration_carries_the_configured_image_harnesses` |
| `home_delete::without_an_order_nothing_is_deleted` | dropped, security | submits nothing, so it only sees its own setup |
| `files_streams::supervisor_refusals_map_to_4409_and_4502` | dropped, security | `ssh_streams` test of the same name; both legs are `stream_listener::serve_exec_leg` |
| `files_streams::an_older_supervisor_that_ignores_exec_open_is_4502` | dropped | `ssh_streams` test of the same name, same function |
| `files_streams::no_first_message_within_5s_is_4504` | dropped | `ssh_streams` test of the same name, same function |
| `files_streams::channel_loss_ends_the_leg_4503` | dropped | `ssh_streams` test of the same name, same function |

### services/aurora-supervisor
| test | what | reason / cover |
|---|---|---|
| `adapters::codex::config::tests::env_has_placeholders_only_and_no_openai_base_url` | dropped, security | `codex::config::tests::the_whole_environment_is_set_in_order` compares the exact list built from the same options; seen failing |
| `adapters::goose::config::tests::environment_golden_for_the_anthropic_provider` | dropped, security | `goose::config::tests::the_whole_environment_is_set_in_order` compares the exact list; seen failing |
| `adapters::codex::tests::capabilities_are_the_codex_contract` | dropped | constants against their own values |
| `adapters::codex::tests::the_release_supervisor_reads_no_binary_override_from_the_environment` | dropped, security | could not fail: no variable was set and the code returns a constant |
| `adapters::goose::tests::capabilities_are_declared_and_the_roles_equal_the_protocol_table` | dropped | constants; the roles are derived from the protocol table |
| `adapters::claude_code::tests::child_exit_mid_turn_yields_one_error` | repaired | it aborted the turn and never let the child exit; now the child's output ends mid-turn and the one terminal event is `harness_failed` |
| `home_usage::tests::a_link_where_a_folder_was_listed_is_refused_by_the_open` | repaired, security | called its own open instead of the product's; now calls `open_folder`, which the walk uses; seen failing without `NOFOLLOW` |
| `home_usage::tests::a_plain_folder_is_walked_not_statfsed` | dropped | `a_walk_sums_the_blocks_of_every_entry` asserts the walk method and the sum |
| `tool_cache::tests::the_budget_is_two_gib_or_200_000_entries` | dropped | a constant against its own value; the under and over budget tests use it |
| `preview-echo tests::{sha1_known_answers, http_and_websocket_echo}` | dropped | tests of a test helper; the end-to-end tests that use it fail loudly without it |
| `it/pty_env_probe.rs::pty_frame_encoding_is_unsequenced` | dropped | a serde round trip of a derived type |
| `it/home.rs::a_refused_staged_skill_file_keeps_the_installed_generation` | dropped, security | `home::tests::any_swapped_staged_entry_refuses_the_generation` swaps the same staged file and asserts the same outcome; seen failing |

### scripts/plugins

| test | what | reason / cover |
|---|---|---|
| grafana, atlassian, gitlab, indico: `executable`, `py_compile` and python syntax checks | dropped | each script is run directly by the same file, which fails on either |
| grafana_skills_test.sh `datasources: nothing else printed` (security) | dropped | the line before compares the whole output exactly (`datasources: uid, type, name only`) |
| grafana_skills_test.sh `--help` checks (compare, grafana-os, promql) | dropped | only that the argument parser prints its own usage |
| grafana_skills_test.sh `exactly four skills`, `only grafana-query's description says to read it first` | dropped | the package's own text against itself |
| grafana_skills_test.sh `no mention of grafana-api-notes, investigate-a-spike or sweep`, `asks for no notification policy`, `no vague alert cap wording` | dropped | pins removed wording |
| grafana_skills_test.sh `setup.md names Grafana's ...`, `Max Alerts to 10`, `no notification policy is needed` | dropped | repeats sentences of the setup text |
| atlassian_skills_test.sh `no label is forced` | dropped | the exact `--issue-json` body one line above has no labels |
| indico_skills_test.sh `bookings/mine shape` (two) | dropped | compares the test's own fixture with a list in the test |
| indico_skills_test.sh `step 4: book_room, create_booking, ask`, `no claim that bookings show the login` | dropped | greps the skill's prose |

### services/aurora-gateway

| test | what | reason / cover |
|---|---|---|
| tests/it/proxy.rs h1_upstream_sees_synthesized_host_with_non_default_port | dropped | copy of proxy_wire.rs h1_upstream_request_shape_and_host_synthesis_are_exact |
| tests/it/proxy.rs h2_upstream_sees_authority_and_never_a_host_header (security) | dropped | copy of proxy_wire.rs h2_upstream_relayed_header_set_is_exact_and_rfc_clean; seen failing with the Host removal taken out |
| tests/it/proxy.rs websocket_upgrade_through_mitm | dropped | copy of proxy_wire.rs h1_ws_upgrade_relay_shape_and_byte_pipe |
| tests/it/proxy_wire.rs h1_host_synthesis_value_and_default_port_dropping_are_pinned | dropped | copy of h1_upstream_request_shape_and_host_synthesis_are_exact |
| tests/it/open_lane.rs tunnel_row_is_logged_on_the_open_lane | dropped | copy of pipeline.rs open_lane_policy_and_tunnel_row |
| tests/it/tool_conditions.rs a_condition_still_runs_for_every_grant_that_allows_or_asks (security) | dropped | subset of another_authors_comment_is_refused_under_every_grant_and_nothing_is_sent; seen failing with the condition refusal taken out |

### connectors/jira

| test | what | reason / cover |
|---|---|---|
| src/receipt.rs the_transition_to_in_progress_wins | dropped | copy of tests/operations.rs the_step_into_in_progress_is_chosen_among_several |
| src/receipt.rs a_screen_that_asks_for_something_is_not_filled, a_step_to_done_is_never_chosen | dropped | copies of tests/operations.rs no_usable_step_gets_the_working_comment |
| src/rotation.rs a_token_name_fits_jiras_limit | dropped | tests/tokens.rs the_old_token_is_deleted_only_after_the_new_one_is_stored asserts prefix, suffix and length |
| tests/operations.rs long_answers_are_several_comments | dropped | no splitting code in the connector; another_operations_comment_is_not_taken_for_this_one asserts two posts give two comments |
| tests/tokens.rs a_full_token_list_refuses_the_create_and_is_reported (security) | dropped | same 403 branch as a_refused_create_changes_nothing_and_is_not_repeated |
| tests/tokens.rs the_days_the_tests_run_in | dropped | tests a constant of a test helper |

### connectors/gitlab

| test | what | reason / cover |
|---|---|---|
| src/todos.rs every_row_of_the_action_table | dropped | tests/receiving.rs each_action_becomes_its_event_or_nothing and the mention tests |
| src/todos.rs the_note_of_a_target_url | dropped | note ids are asserted by the receiving tests |
| tests/receiving.rs two_mention_comments_by_one_person_are_two_events | dropped | copy of duplicate_todos_are_one_tag |

### connectors/fake

| test | what | reason / cover |
|---|---|---|
| tests/fake.rs spaces_report_a_configurable_member_count | dropped | conformance s26 |
| tests/fake.rs post_defuses_broadcasts_and_threads | dropped | conformance s11; tested the test double itself |
| tests/fake.rs card_degrades_per_declared_capabilities | dropped | conformance s12 and s04 |
| tests/fake.rs maybe_sent_reclaim_does_not_duplicate, lost_result_is_reclaimed_without_duplicate_post | dropped | conformance s10 reclaimed_post_is_not_duplicated |
| tests/fake.rs neutral_errors_and_capability_gating | dropped | conformance s12 and s08; the rest is failure injection of the test double |
| tests/fake.rs control_api_injects_events_through_sdk | dropped | every conformance scenario drives the control API |

### connectors/mattermost

| test | what | reason / cover |
|---|---|---|
| src/connector.rs manifest_copy_and_flags | dropped | labels and flags of the manifest compared with themselves |
| src/render.rs typed_tokens_cannot_forge_mentions (security) | dropped | events.rs people_cannot_forge_neutral_tokens; seen failing with neutralize_tokens doing nothing |

### tests/conformance, tests/e2e-gateway, tests/e2e-hosted

Nothing dropped.
