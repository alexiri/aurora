# FIX-458 ledger: Rust tests outside the API

## Files reviewed
- aurora-registry: tests/it/builtin_versions.rs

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
| gitlab_1_13_0_refuses_sudo_and_replaces_1_12_0_without_widening | dropped, security | history; that shipped GitLab still refuses `Sudo`: `gitlab_2_0_0_converts_from_1_20_0` (seen failing) |
| gitlab_1_16_0_adds_file_warnings_…, gitlab_1_17_0_…, 1_18_0_…, 1_19_0_…, 1_20_0_… | dropped | history |
| atlassian_1_8_0_…, 1_9_0_…, 1_9_1_…, 1_9_3_…, 1_10_0_…, 1_11_0_…, 1_12_0_…, 1_13_0_… | dropped | history |
| atlassian_1_14_0_adds_own_comment_edit_and_delete_and_widens_nothing_else_of_1_13_0 | dropped, security | history; that shipped Jira keeps the own-comment conditions: `atlassian_1_15_0_blocks_untooled_jira_writes_and_widens_nothing_of_1_14_0` (seen failing) |
| web_link_notes_bump_ten_packages_and_widen_nothing | repaired | history removed (Atlassian step 1.9.1 to 1.9.3); upgrade checks of the other nine and the notes check unchanged |

Unused `tests/fixtures/previous/` manifests removed with them.
