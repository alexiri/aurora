# P6-MIX-3: Model sizes from several keys — the dashboard: grouped size pickers, readiness lines per key, plain words for every error (phase 6, P6-MODELMIX, D-468, D-528, C-1207, C-1209, C-1210)

## Why
After P6-MIX-1, an agent's Strongest, Everyday and Fastest model can each name any granted key and one of its models.
The person who sets up the agent needs to see and choose that: each size lists the models of every key the agent can
use, grouped by key, and the readiness view says which key each size uses (`docs/tasks/P6-MODELMIX.md`, *Dashboard*;
D-468). P6-MIX-1 already moved the Instructions tab to the v2 shape with the default key only; this brief builds the
real pickers.

**The owner's guiding idea** (D-528(p)): the person can select different models from different keys for large, medium
and small, transparently; everything goes through the router, and the person does not even realize that the router is
there. So the
person picks a key and a model for each size, and that is all they see. Nothing on any page names the component that
carries the requests; errors and readiness speak of sizes, keys and models; no internal prefixed id is ever shown.
**Subagents use** stays as it is: a pointer to a size (D-528(c)).

Read first:
- `P6-MODELMIX.md` *Dashboard*, D-468, **D-528** (b), (c), (n), (p);
- `API_CONTRACTS` **C-1207** (the PATCH and its 422s), **C-1209** (readiness fields), **C-1210** (the grouped listing),
  C-1211 (`by_model[].secret_id`), C-1212 (only the turn error code `model_connection_unavailable`), C-1214's readiness
  and listing additions (only the `translated` flag: render it if present, it is false until P6-MIX-4);
- **`14`** Instructions (the *Model sizes from several keys* paragraph, including *Transparent*) and Access › Model
  readiness; `14 §Visual design`;
- D-406 (Expert altitude), D-426 (the size words); `18 §Model sizes from several keys` › Dashboard, Transparent.

## What you will find (checked 2026-11-29)
- The sizes live in `web/src/components/agents/model-roles-fields.tsx` (the group "Models for different jobs", three
  native `<select>`s with `inputClass` inside `Field`, plus **Subagents use**), driven by
  `web/src/components/agents/instructions-tab.tsx` (`rolesFor`, `rolesPatch`, `endpointModels` filtered from
  `GET /v1/agents/{a}/models`). After P6-MIX-1, `rolesPatch` writes `{ <level>: { secret_id, model } }` on the default
  key; check what that lane left.
- The words are in `web/src/lib/model-roles.ts` (`ROLE_NAME`: "Strongest model", "Everyday model", "Fastest model";
  `roleWarning`, `subagentWarning`, `droppedRoleWarning`, `errorTarget`, `ROLE_SOURCE_COPY`).
- Readiness is `web/src/components/agents/model-readiness.tsx` (keys list, default, roles with source, subagent line).
- Role warnings are deliberately not shown on the Instructions tab (P5-POLISH-6, D-385); keep it so.
- Turn error codes get their copy from one map in the web (`rg -n "harness_unavailable" web/src` finds it).
- Tests that see these: `web/tests/model-roles-instructions.test.tsx`, `agents.test.tsx`, `fix-170.test.tsx`,
  `harness-picker.test.tsx`, `evals-page.test.tsx`, `credential-access.test.tsx`; mocks in `web/e2e/support/mock-api.ts`
  and `web/e2e/support/evals.ts`; journeys `e2e/no-default-model.spec.ts`, `e2e/credential-access.spec.ts`,
  `e2e/stage2-narrow.spec.ts` (`rg -l "model_roles|subagent_model|Strongest model|model-readiness" web/tests web/e2e`).
- The fingerprint diff labels (`web/src/components/agents/evals/fingerprint-diff.ts`) say "Large model" etc.: use the
  D-426 words. Each fingerprint size is now `{ model, key }` (C-1208): show "<model>" or "<model> (key <key name>)",
  never a prefixed id.

## Scope

### 1. Grouped size pickers (Instructions › Advanced, Expert)
- Read `GET /v1/agents/{a}/models/by-key` (C-1210) with the existing query helper; refetch when the default model
  changes (the turn dialect may change).
- Each size select: "Same as the default" (unset, the one unset choice, as since P5-REFINE-12; amended 2026-11-29: the
  second option this brief listed did not exist and would have saved the same null), then one
  `<optgroup>` per key, labelled with the key's name, the default key first with "(default key)" appended. Options of
  the default key show the model's display name or id; options of another key read "<key name> · <model>". Never show
  `harness_model_id`. The value is the pair `{ secret_id, model }` (encode it in the option value the way
  `instructions-tab.tsx` already encodes endpoint and model, with `\u0000`).
- A stored level whose key or model is not listed (key gone, listing failed) stays selected as its own option "<model>
  (not available now)", so saving other fields never clears it silently.
- A group with `error` shows one disabled option "Couldn't list this key's models".
- `translated: true` groups come after the others, options marked "(other format)", with the inline `Notice` text of
  `14` ("This key's models are reached through a different API format. Some features, such as prompt caching, are lost,
  so long conversations can cost more.").
- **Subagents use** is unchanged ("Same as the default" or one of the three sizes).
- Each 422 of C-1207 shows at the size its `details.field` names (`errorTarget` learns the new codes);
  `model_roles_invalid` shows at the group. Sentences, in sizes, keys and models:
  - `model_level_key_unusable`: "<Size>'s key (<key name>) can't be used now: <reason in words>." (reuse the readiness
    reason words, e.g. "it was refused by its AI service");
  - `model_level_dialect_mismatch`: "<Size> needs a key whose AI service speaks the format <program> uses. <key name>
    doesn't.";
  - `model_level_id_collision`: "<key name>'s name clashes with a model of the default key. Rename the key to use it
    here.";
  - `model_roles_invalid`: "These sizes couldn't be saved. Reload the page and choose again.".
- When the harness maps no roles, the existing "Not used by <harness>" note stays and nothing is fetched.

### 2. Readiness lines (Access › Model readiness)
(Amended 2026-11-29: the section has been on no page since P5-POLISH-6, D-385, and stays unmounted; Access is unchanged.
The component says the lines below. On Instructions, one problem line shows under a size picker only when readiness
leaves that size out of the next turn; no list, no ready lines, no role warnings. The mocked journey sets Strongest
from a second key, saves, reloads, sees it still chosen, then breaks that key and sees the one line.)
- The default line names the default key ("from the key <key name>").
- Each size: "<Size>: <model>, from the key <key name>" (and "from the endpoint" / "set on this agent" as today).
- A dropped size: `droppedRoleWarning` plus its reason in words (`not_granted` "its key is no longer given to this
  agent", `dialect` "its key's AI service no longer speaks the program's format", `not_allowed` "the model is no longer
  allowed", a key reason in the existing words).
- `translated` (P6-MIX-4): "reached through a different API format" beside the size or the default.

### 3. Turn error and usage
- `model_connection_unavailable`: "<Agent>'s computer couldn't reach its AI models. Restart the computer." with the
  existing Restart action, in the turn error copy map.
- Wherever a turn's or a usage view's `by_model` shows a model with a `secret_id`, it shows the real model name and the
  key's name (the API never sends a prefixed id; do not build one).

### 4. Nothing names the component (D-528(p))
No page text, label, tooltip, error or notice contains "router" or describes requests being "sent through" anything. A
vitest greps the copy files this brief touches (and `model-roles.ts`) for `/router/i` and for a `<prefix>:` id pattern
in rendered output from a mixed fixture.

### 5. Shared primitives
Use `Field`, the existing select styling, `Notice` and the type tokens only. If grouped selects need a style the shared
set lacks, add it to the shared set, not inline. Both themes; no horizontal scroll at 390 px (long labels wrap or
truncate with the full text in `title`).

## Not in this brief
Any API change (P6-MIX-1 owns the contract; if it is wrong, report it and stop); the router (P6-MIX-2); translation
itself (P6-MIX-4). No change to the default model select or to **Subagents use**.

## Tests that fail first
Write each test before the code and see it fail. `18 §Model sizes from several keys` › **Dashboard**, **Transparent**,
in `web/tests/model-levels.test.tsx` (new) and the existing `model-roles-instructions.test.tsx`:
- the groups in order with the default key marked; "<key name> · <model>" for another key; a failed group's disabled
  option; a stored level not in the list stays selected;
- the PATCH body for a mixed save and for clearing a size; **Subagents use** unchanged;
- each 422 at its size in the sentences above, `model_roles_invalid` at the group;
- the readiness lines for a mixed agent and a dropped size with each reason;
- a `translated` group and line (fixture flag);
- the `model_connection_unavailable` copy;
- no "router" and no prefixed id in the rendered pages of a mixed fixture;
- the mocked Playwright journey (`e2e/model-levels.spec.ts`, `--project=mocked`): set Strongest from a second key, save,
  see it in readiness; at 390 px and in dark mode, axe clean.

## Tests move with the UI
- Every test and fixture that sees the size selects, their labels, the readiness lines, the turn error copy or the
  mocks of `models/by-key` and `model-readiness` is updated in the same commit (the files listed above, and anything
  `rg -l "Models for different jobs|by-key" web/tests web/e2e` finds).
- Never skip, loosen or delete a test.

## Placement
- **Third** (beside P6-MIX-2), size **M**. One Sonnet lane (`nextjs-developer`).
- **Depends on**: P6-MIX-1 merged (the v2 DTOs, `models/by-key`, readiness fields in `schema.d.ts`).
- **Owns**: `web/src/components/agents/{model-roles-fields.tsx, instructions-tab.tsx (the sizes only),
  model-readiness.tsx, evals/fingerprint-diff.ts}`, `web/src/lib/model-roles.ts`, the turn error copy entry, the new and
  touched tests and mocks above, any shared primitive it adds.
- Runs beside P6-MIX-2 (supervisor only); P6-MIX-4 starts after both merge.
- No security review (no new data reaches the browser beyond what readiness already returns to `can_own`).
- **Lane gates** (D-491): `scripts/dev/test.sh <lane> web vitest` for the new and touched files and the drift guards
  (`arbitrary-values`, `ui-text`, `labels`); `scripts/dev/test.sh <lane> web playwright e2e/model-levels.spec.ts
  --project=mocked` and the touched journeys; `pnpm typecheck` and lint through `scripts/dev/heavy.sh`;
  `bash scripts/guards/run-all.sh`. CI is the full gate.

## Numbers
- D-468, D-528.
- C-1207, C-1209, C-1210, C-1211, C-1212 (read only).
- No SEC, no migration.

## Completion report
(lane: screenshots or the axe and 390 px results; how the pair is encoded in the option value; the error sentences as
shipped; anything in `14` that differs as built, amended in place.)

**Built (lane `p6-mix-3`, 2026-11-29).** No API or Rust change.
- Pickers: `model-roles-fields.tsx`, `instructions-tab.tsx`, `useModelsByKey` (`lib/api/conversations.ts`). The
  query key holds the saved default model and program. A grant change also refreshes the agent's model lists, and saving
  the agent now refreshes readiness (it did not, so a problem line could outlive the choice it was about). Changing the
  default model in the form no longer resets or disables the sizes: each choice carries its key, and the server checks.
- Option value: `<secret_id>\u0000<model>` (`encodeSize`/`decodeSize`, `lib/model-roles.ts`); `""` is unset.
- Readiness component, turn error with **Restart** (`RestartComputer`, `chat/status-rows.tsx`), fingerprint diff
  ("<model> (key <name>)", the D-426 size names; the "Subagent model" value now reads as a size name or "Same as the
  default" instead of `large`/`inherit`). No new primitive.

**Decisions during the lane (coordinator, 2026-11-29).** One unset option, "Same as the default" (§1 amended). The full
readiness section stays unmounted (D-385); Instructions shows only per-size problem lines (§2 amended; `14` amended).

**Error sentences as shipped** (`<Size>` is Strongest, Everyday or Fastest model):
- `model_level_key_unusable`: "<Size>'s key (<key>) can't be used now: <reason>." The reason is "it is not given to
  this agent", "it was refused by its AI service", "its AI service couldn't be reached", the readiness reason
  sentence in lower case, or "it isn't usable".
- `model_level_dialect_mismatch`: "<Size> needs a key whose AI service speaks the format <program> uses. <key> doesn't."
- `model_level_id_collision`: "<key>'s name clashes with a model of the default key. Rename the key to use it here."
- `model_roles_invalid`, and a key refusal that names no size (group): "These sizes couldn't be saved. Reload the page
  and choose again." The server's message is never shown for these, since it could hold a prefixed id.
- `model_id_invalid` and `llm_model_not_allowed` keep their earlier sentences.
- Turn: "<Agent>'s computer couldn't reach its AI models. Restart the computer."
- Problem line: "<Size> can't be used: <why>. Pick another key or model.", where <why> is "its key <key> is no longer
  given to this agent", "the AI service of its key <key> no longer speaks the format <program> uses", "<model> is no
  longer allowed with its key <key>", or "its key <key> isn't usable[, because <reason>]".

**Limits to know.**
- A model the key no longer lists (`role_not_served`) gets **no** problem line: the API still sends it (C-1026), so
  "can't be used" would be untrue, and D-385 keeps role warnings off Instructions. The coordinator's example sentence
  "<key> doesn't serve <model> any more" is therefore not shipped. The picker shows such a stored model as "(not
  available now)" when the key's listing lacks it.
- A dropped size's key is not named by readiness. For a key no longer granted, the line says "its key" unless the page
  still knows the name.
- The next turn removes a dropped size from the agent, so its line goes with it. With no default model, readiness
  reports no dropped sizes and no line shows.
- §3 usage: no view renders a turn's `by_model`, and the aggregate `UsageModel` has no `secret_id`, so there is nothing
  per key to show. The coordinator will brief the API side as a follow-up.
- `translated` (P6-MIX-4): the groups' flag is typed and rendered. `DefaultModel`/`RoleView` have no such field yet;
  the component reads a `translated` field or warning if one is there (tested with a fixture).

**Fail-first.** `tests/model-levels.test.tsx` before the code: 23 failed; 8 passed (the 7 file greps for "router",
which guard against adding it, and "fetches no listing for a program that maps no sizes"). The problem-line round before
its code: all 8 new tests failed.

**Tests (all passed; the full pipeline is left to CI).**
- `test.sh web vitest`: the 28 files that match the touched surfaces plus `audit-actions`, `arbitrary-values`,
  `ui-text` and `labels`: 365 passed. After a last type-only fix in `model-levels.test.tsx`, that file and the four
  guards again: 64 passed.
- Moved with the UI: `model-roles-instructions` (grouped listing, pair values, the new sentences), `credential-access`
  ("<Size>: <model>"), `evals-page` (size names, "(key …)", "Same as the default"), `e2e/support/mock-api.ts`
  (`models/by-key`). Nothing skipped or loosened.
- `test.sh web playwright e2e/model-levels.spec.ts --project=mocked`: 4 passed (light and dark, 1280 and 390 px; no
  horizontal scroll, no serious or critical axe violation, no "router" or prefixed id in the page text). Screenshots
  checked at dark 390 and light 1280: the long chosen model is cut short in the select (whole in `title`), and the
  problem line wraps under Strongest. No other Playwright spec was run.
- `pnpm typecheck` clean; `pnpm lint` 0 errors (7 warnings, none from this change); eslint on the touched folders and
  new tests clean; `extract-schema.py --check` up to date; `guards/run-all.sh` all passed. No Rust, schema or generated
  file touched.
- No security review (the brief asks for none).
