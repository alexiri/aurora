//! Model selection for hosted agents (docs/08 §Model selection for hosted agents).

use crate::app::AppState;
use crate::domains::secrets::gov;
use aurora_core::ApiError;
use aurora_db::repo::hosted::{self, LlmCandidate};
use aurora_llm::governance::{EffectiveGovernance, OriginStatus, StoredOrigin};
use aurora_llm::{AuthMode, Dialect, Endpoint, ModelRef, ProviderRegistry};
use aurora_protocol::runner::{
    MODEL_ROUTER_CAPABILITY, MODEL_TRANSLATION_CAPABILITY, ModelChoice, ModelMeta, ModelRoleIds,
    ModelRoute,
};
use serde_json::Value;
use sqlx::PgConnection;
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use uuid::Uuid;

/// Dialects each harness speaks, **in preference order** (`12 §Harness selection and adapter
/// contract`, declared by the adapters): the dialect used is the first one the endpoint serves.
pub fn harness_dialects(harness: &str) -> &'static [Dialect] {
    match harness {
        // The pinned Codex CLI (0.167.0) dropped `wire_api = "chat"`: a version that drops a
        // dialect removes it here (`12 §Harness selection`, D-153).
        "codex" => &[Dialect::OpenaiResponses],
        // (phase 5, P5-HARN, D-362(c)) Declared by the adapters; Part A of the brief checks each
        // list against the pinned binary. None declares Bedrock or Vertex: their SDKs sign with
        // cloud credentials, so `litellm` serves those.
        "pi" | "opencode" => &[
            Dialect::AnthropicMessages,
            Dialect::OpenaiResponses,
            Dialect::OpenaiChat,
        ],
        "goose" => &[Dialect::AnthropicMessages, Dialect::OpenaiChat],
        // (D-260(a)) Claude Code reaches Anthropic, and Bedrock and Vertex through their own dialects.
        _ => &[
            Dialect::AnthropicMessages,
            Dialect::AnthropicBedrock,
            Dialect::AnthropicVertex,
        ],
    }
}

/// The dialect used: the **first of the harness's own list** that the endpoint also serves
/// (`12 §Harness selection`, `08 §Model selection`); `None` = no format in common (the key is then
/// `no_shared_dialect`, unless it can be translated, [`upstream_format`]).
pub fn first_shared(harness: &str, endpoint: &[Dialect]) -> Option<Dialect> {
    harness_dialects(harness)
        .iter()
        .copied()
        .find(|d| endpoint.contains(d))
}

/// (P6-MIX-4, C-1214) The formats a computer can translate between, in the order an endpoint's is
/// chosen. Bedrock and Vertex name the model in the address: they are neither side.
const TRANSLATABLE: [Dialect; 3] = [
    Dialect::AnthropicMessages,
    Dialect::OpenaiResponses,
    Dialect::OpenaiChat,
];

/// (C-1214) The format of `endpoint` a computer translates to and from.
fn upstream_format(endpoint: &[Dialect]) -> Option<Dialect> {
    TRANSLATABLE.into_iter().find(|d| endpoint.contains(d))
}

/// How `harness` reaches an endpoint speaking `endpoint`: the format the harness speaks, and the
/// endpoint's when the computer translates between them (only with `translation`, C-1214). `None`:
/// it cannot use the endpoint. The one rule of a key's readiness and of the endpoint lists.
fn harness_route(
    harness: &str,
    endpoint: &[Dialect],
    translation: bool,
) -> Option<(Dialect, Option<Dialect>)> {
    if let Some(shared) = first_shared(harness, endpoint) {
        return Some((shared, None));
    }
    let upstream = upstream_format(endpoint).filter(|_| translation)?;
    let own = *harness_dialects(harness).first()?;
    TRANSLATABLE.contains(&own).then_some((own, Some(upstream)))
}

/// (C-802) Which of the enabled harnesses can use an endpoint.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct EndpointReach {
    /// They speak one of the endpoint's formats.
    pub native: Vec<String>,
    /// They reach it only through translation; empty while it is off.
    pub translated: Vec<String>,
    /// No harness can use it now, and at least one could with translation on.
    pub translation_would_help: bool,
}

pub fn endpoint_reach(
    enabled: &[String],
    endpoint: &[Dialect],
    translation: bool,
) -> EndpointReach {
    let mut out = EndpointReach::default();
    for h in enabled {
        match harness_route(h, endpoint, translation) {
            Some((_, None)) => out.native.push(h.clone()),
            Some((_, Some(_))) => out.translated.push(h.clone()),
            None => {}
        }
    }
    out.translation_would_help = !translation
        && out.native.is_empty()
        && enabled
            .iter()
            .any(|h| harness_route(h, endpoint, true).is_some());
    out
}

#[cfg(test)]
mod dialect_tests {
    use super::*;

    #[test]
    fn dialect_is_the_first_of_the_harness_list_the_endpoint_serves() {
        use Dialect::{AnthropicMessages as A, OpenaiChat as C, OpenaiResponses as R};
        // LiteLLM serves all three (chat listed first): codex still gets `responses`.
        assert_eq!(first_shared("codex", &[C, R, A]), Some(R));
        assert_eq!(first_shared("claude-code", &[C, R, A]), Some(A));
        // Chat-only and anthropic-only endpoints do not serve the pinned Codex.
        assert_eq!(first_shared("codex", &[C]), None);
        assert_eq!(first_shared("codex", &[A]), None);
        assert_eq!(first_shared("claude-code", &[C, R]), None);
        assert_eq!(first_shared("codex", &[]), None);
    }

    /// (P6-MIX-4, C-1214) A harness's first format can be translated from, so a translated key
    /// always has a format on the harness's side.
    #[test]
    fn the_translated_format_order_and_every_harness_first_format() {
        use Dialect::{AnthropicBedrock as B, AnthropicMessages as A, OpenaiChat as C};
        use Dialect::{AnthropicVertex as V, OpenaiResponses as R};
        assert_eq!(upstream_format(&[C, R, A]), Some(A));
        assert_eq!(upstream_format(&[C, R]), Some(R));
        assert_eq!(upstream_format(&[B, C]), Some(C));
        assert_eq!(upstream_format(&[B, V]), None);
        for (id, _) in HARNESSES {
            assert!(TRANSLATABLE.contains(&harness_dialects(id)[0]), "{id}");
        }
    }

    /// Translation never reaches Bedrock or Vertex, so it is not offered as the way to them.
    #[test]
    fn translation_is_offered_only_where_it_would_let_a_harness_in() {
        use Dialect::{AnthropicBedrock as B, OpenaiChat as C};
        let codex = ["codex".to_owned()];
        assert!(endpoint_reach(&codex, &[C], false).translation_would_help);
        assert!(!endpoint_reach(&codex, &[C], true).translation_would_help);
        for on in [true, false] {
            assert_eq!(endpoint_reach(&codex, &[B], on), EndpointReach::default());
        }
        assert_eq!(endpoint_reach(&[], &[C], false), EndpointReach::default());
    }

    #[test]
    fn registry_names_every_known_harness_and_dialects_are_declared() {
        for (id, name) in HARNESSES {
            assert!(!name.is_empty() && !harness_dialects(id).is_empty(), "{id}");
        }
        assert_eq!(harness_dialects("codex"), &[Dialect::OpenaiResponses]);
    }

    #[test]
    fn harness_choices_in_the_settings_words_equal_the_table_without_fake() {
        let table: Vec<(&str, &str)> = HARNESSES
            .iter()
            .filter(|(id, _)| *id != "fake")
            .copied()
            .collect();
        let choices: Vec<(&str, &str)> = aurora_config::HARNESS_CHOICES
            .iter()
            .map(|c| (c.value, c.label))
            .collect();
        assert_eq!(choices, table);
    }

    #[test]
    fn new_harnesses_serve_chat_only_endpoints_and_the_registry_matches_config() {
        use Dialect::{AnthropicMessages as A, OpenaiChat as C, OpenaiResponses as R};
        // `openai_chat`-only endpoints are usable by an enabled harness for the first time.
        for h in ["pi", "goose", "opencode"] {
            assert_eq!(first_shared(h, &[C]), Some(C), "{h}");
            assert_eq!(first_shared(h, &[A, C, R]), Some(A), "{h}");
        }
        assert_eq!(first_shared("goose", &[R]), None);
        assert_eq!(first_shared("pi", &[R]), Some(R));
        let ids: Vec<&str> = HARNESSES.iter().map(|(i, _)| *i).collect();
        let mut known: Vec<&str> = aurora_config::KNOWN_HARNESSES.to_vec();
        known.sort_unstable();
        let mut mine = ids.clone();
        mine.sort_unstable();
        assert_eq!(mine, known);
    }
}

#[cfg(test)]
mod listing_tests {
    //! (FIX-170, D-372) The resolution order of `08 §Model selection`, step by step.
    use super::*;

    fn ep(default: Option<&str>, models: &[&str]) -> Endpoint {
        Endpoint {
            id: "aigw".into(),
            provider: "litellm".into(),
            display_name: String::new(),
            base_url: "http://x".into(),
            dialects: vec![],
            default_model: default.map(str::to_owned),
            models: models.iter().map(|m| (*m).to_owned()).collect(),
            allowed_models: vec![],
            key_origin: None,
            allowed_paths: vec![],
            organization: None,
            project: None,
            auth_header: None,
            models_path: None,
            region: None,
            project_id: None,
            location: None,
            model_roles: Default::default(),
            model_info: Default::default(),
        }
    }

    fn listing(models: &[&str], modes: &[(&str, &str)]) -> KeyListing {
        KeyListing {
            models: models.iter().map(|m| (*m).to_owned()).collect(),
            modes: Some(
                modes
                    .iter()
                    .map(|(a, b)| ((*a).to_owned(), (*b).to_owned()))
                    .collect(),
            ),
        }
    }

    fn pick(
        e: &Endpoint,
        allowed: &[&str],
        l: Option<&KeyListing>,
    ) -> (Option<(String, Source)>, bool) {
        let allowed: Vec<String> = allowed.iter().map(|m| (*m).to_owned()).collect();
        let p = pick_default(e, e.default_model.clone(), &allowed, l);
        (p.pick, p.not_served)
    }

    #[test]
    fn forgetting_a_key_drops_its_failed_listing_and_only_its_own() {
        let (a, b) = (Uuid::now_v7(), Uuid::now_v7());
        listing_put((a, 1, "aigw".into()), None);
        listing_put((b, 1, "aigw".into()), None);
        assert!(
            listing_cached(&(a, 1, "aigw".into())).is_some(),
            "a failed read is remembered"
        );
        forget_listing(a);
        assert!(
            listing_cached(&(a, 1, "aigw".into())).is_none(),
            "the re-check's pass drops it"
        );
        assert!(
            listing_cached(&(b, 1, "aigw".into())).is_some(),
            "other keys keep theirs"
        );
        forget_listing(b);
    }

    #[test]
    fn a_served_default_is_used() {
        let l = listing(&["a", "b"], &[]);
        let (p, warn) = pick(&ep(Some("b"), &[]), &[], Some(&l));
        assert_eq!(p, Some(("b".into(), Source::EndpointDefault)));
        assert!(!warn);
    }

    #[test]
    fn a_default_the_key_does_not_serve_is_skipped_with_a_warning() {
        // The owner's case: `hosted_vllm/glm53-flash-int4` is the other namespace's name.
        let l = listing(&["glm-5.3-flash-int4", "b"], &[]);
        let (p, warn) = pick(
            &ep(Some("hosted_vllm/glm53-flash-int4"), &[]),
            &[],
            Some(&l),
        );
        assert_eq!(p, Some(("glm-5.3-flash-int4".into(), Source::KeyListing)));
        assert!(warn);
    }

    #[test]
    fn the_listing_order_is_kept_and_the_allow_list_filters_it() {
        let l = listing(&["z", "m", "a"], &[]);
        let e = ep(None, &[]);
        assert_eq!(
            pick(&e, &[], Some(&l)).0,
            Some(("z".into(), Source::KeyListing))
        );
        assert_eq!(
            pick(&e, &["a", "m"], Some(&l)).0,
            Some(("m".into(), Source::KeyListing))
        );
    }

    #[test]
    fn a_non_chat_model_is_skipped_and_an_unknown_mode_counts_as_chat() {
        let e = ep(None, &[]);
        let l = listing(
            &["emb", "chat-a"],
            &[("emb", "embedding"), ("chat-a", "chat")],
        );
        assert_eq!(
            pick(&e, &[], Some(&l)).0,
            Some(("chat-a".into(), Source::KeyListing))
        );
        // `/model/info` failed (no modes): the first allowed model is taken.
        let no_modes = KeyListing {
            models: vec!["emb".into(), "chat-a".into()],
            modes: None,
        };
        assert_eq!(
            pick(&e, &[], Some(&no_modes)).0,
            Some(("emb".into(), Source::KeyListing))
        );
        // Not covered by `/model/info`: chat.
        let partial = listing(&["x", "y"], &[("x", "image_generation")]);
        assert_eq!(
            pick(&e, &[], Some(&partial)).0,
            Some(("y".into(), Source::KeyListing))
        );
        let responses = listing(&["r"], &[("r", "responses")]);
        assert_eq!(
            pick(&e, &[], Some(&responses)).0,
            Some(("r".into(), Source::KeyListing))
        );
    }

    #[test]
    fn a_listing_with_no_allowed_chat_model_resolves_nothing_even_with_a_static_list() {
        let e = ep(None, &["static"]);
        let l = listing(&["emb"], &[("emb", "embedding")]);
        assert_eq!(pick(&e, &[], Some(&l)).0, None);
        assert_eq!(pick(&e, &["other"], Some(&listing(&["a"], &[]))).0, None);
    }

    #[test]
    fn an_unreadable_listing_falls_back_to_the_allow_list_then_the_static_list_then_nothing() {
        let e = ep(None, &["static"]);
        assert_eq!(
            pick(&e, &["al"], None).0,
            Some(("al".into(), Source::AllowList))
        );
        assert_eq!(
            pick(&e, &[], None).0,
            Some(("static".into(), Source::StaticList))
        );
        assert_eq!(pick(&ep(None, &[]), &[], None).0, None);
        // An unknown listing never marks the default as not served.
        assert_eq!(
            pick(&ep(Some("d"), &[]), &[], None),
            (Some(("d".into(), Source::EndpointDefault)), false)
        );
    }

    #[test]
    fn only_litellm_uses_a_listing() {
        let mut e = ep(None, &[]);
        e.provider = "openai_compatible".into();
        // Another provider's listing is never read, so none is passed; the order is unchanged.
        assert_eq!(pick(&e, &[], None).0, None);
    }

    fn key<'a>(name: &str, ws: bool, ep: &'a Endpoint) -> KeyState<'a> {
        KeyState {
            secret: LlmCandidate {
                id: Uuid::now_v7(),
                name: name.into(),
                status: "active".into(),
                workspace_id: ws.then(Uuid::now_v7),
                llm_provider: "litellm".into(),
                llm_endpoint_id: ep.id.clone(),
                llm_auth_mode: None,
                origin: None,
                value_version: 1,
            },
            ep: Some(ep),
            reason: None,
            dialect: None,
            upstream: None,
            translatable: None,
            listing: None,
        }
    }

    #[test]
    fn on_one_endpoint_the_workspace_key_comes_first_like_the_gateways_pick() {
        let (a, mut b) = (ep(None, &[]), ep(None, &[]));
        b.id = "other".into();
        // Oldest first: org key of A, key of B, workspace key of A.
        let keys = vec![
            key("org-a", false, &a),
            key("b", true, &b),
            key("ws-a", true, &a),
        ];
        let names: Vec<String> = prefer_workspace_keys(keys)
            .into_iter()
            .map(|k| k.secret.name)
            .collect();
        // A's two keys keep A's positions (0 and 2), workspace first; B stays between them.
        assert_eq!(names, ["ws-a", "b", "org-a"]);
        // Two keys of one scope stay oldest first.
        let keys = vec![key("old", false, &a), key("new", false, &a)];
        let names: Vec<String> = prefer_workspace_keys(keys)
            .into_iter()
            .map(|k| k.secret.name)
            .collect();
        assert_eq!(names, ["old", "new"]);
    }

    #[test]
    fn the_listing_reads_the_alias_only() {
        let l = listing(&["glm-5.3-flash-int4"], &[]);
        assert!(l.serves("glm-5.3-flash-int4") && !l.serves("hosted_vllm/glm53-flash-int4"));
    }
}

#[cfg(test)]
mod level_tests {
    //! (P6-MIX-1, C-1208, C-1211) Prefixes and the usage mapping through a turn's routes.
    use super::*;

    fn run(names: &[&str], known: &[&str]) -> Vec<String> {
        let ids: Vec<Uuid> = names.iter().map(|_| Uuid::now_v7()).collect();
        let keys: Vec<(Uuid, &str)> = ids.iter().copied().zip(names.iter().copied()).collect();
        let known: HashSet<String> = known.iter().map(|m| (*m).to_owned()).collect();
        let got = prefixes(&keys, &known);
        ids.iter().map(|i| got[i].clone()).collect()
    }

    #[test]
    fn a_prefix_is_a_lower_case_ascii_slug_of_the_name() {
        assert_eq!(
            run(&["Personal Claude", "  aigw--Team (EU)! "], &[]),
            ["personal-claude", "aigw-team-eu"]
        );
        assert_eq!(run(&["ключ"], &[]), ["key"]);
        assert_eq!(run(&["::"], &[]), ["key"]);
        // Cut to 32, then trimmed again.
        assert_eq!(
            run(&["abcdefghij abcdefghij abcdefghi xyz"], &[]),
            ["abcdefghij-abcdefghij-abcdefghi"]
        );
    }

    #[test]
    fn a_repeat_gets_a_suffix_in_order_and_the_base_is_cut_to_fit() {
        assert_eq!(
            run(&["a", "A", "a!", "a-2"], &[]),
            ["a", "a-2", "a-3", "a-2-2"]
        );
        let long = "x".repeat(40);
        let got = run(&[&long, &long], &[]);
        assert_eq!(got, ["x".repeat(32), format!("{}-2", "x".repeat(30))]);
        assert!(got.iter().all(|p| p.len() <= 32));
    }

    #[test]
    fn a_prefix_the_default_keys_ids_start_with_takes_the_next_suffix() {
        assert_eq!(run(&["Backup"], &["backup:m-x"]), ["backup-2"]);
        assert_eq!(
            run(&["llama3"], &["llama3:8b", "llama3-2:1b"]),
            ["llama3-3"]
        );
        // Only `<prefix>:` counts.
        assert_eq!(
            run(&["backup"], &["backup", "backups:1", "my/backup:1"]),
            ["backup"]
        );
    }

    fn entry(model: &str, input: i64) -> Value {
        serde_json::json!({"model": model, "input_tokens": input})
    }

    #[test]
    fn two_keys_on_the_turns_endpoint_keep_their_own_entries_and_the_default_stays_itself() {
        let basis = serde_json::json!({
            "provider": "litellm", "endpoint_id": "team", "model": "own:default",
            "roles": ["second:m"],
            "routes": [
                {"prefix": "second", "secret_id": "s2", "endpoint_id": "team", "provider": "litellm"},
                {"prefix": "own", "secret_id": "s3", "endpoint_id": "other", "provider": "anthropic"},
            ],
        });
        let claim = serde_json::json!({"by_model": [
            // the default's own id is the default's, whatever it starts with
            entry("own:default", 1), entry("m", 2), entry("second:m", 4),
            // a prefixed id whose model does not fit the pattern is folded
            entry("own:a b", 8),
        ]});
        let u = fold_usage(&basis, &claim, |_, _| true);
        assert_eq!(
            u["by_model"],
            serde_json::json!([
                {"model": "own:default", "input_tokens": 9, "output_tokens": 0,
                 "cache_read_tokens": 0, "cache_write_tokens": 0},
                {"model": "m", "input_tokens": 2, "output_tokens": 0,
                 "cache_read_tokens": 0, "cache_write_tokens": 0},
                // the same model on the other key of the turn's endpoint: its key is named
                {"model": "m", "secret_id": "s2", "input_tokens": 4, "output_tokens": 0,
                 "cache_read_tokens": 0, "cache_write_tokens": 0},
            ]),
            "{u}"
        );
        assert_eq!(u["unverified_models"], true);
    }

    /// (C-1212) A route's `<prefix>:` is reserved: every such id is sent to that key, and the usage count
    /// names the same key, listed or not. No other `:` splits an id.
    #[test]
    fn any_id_of_a_reserved_prefix_counts_on_that_route_and_no_other_colon_does() {
        let basis = serde_json::json!({
            "provider": "litellm", "endpoint_id": "team", "model": "d", "roles": [],
            "routes": [{"prefix": "llama3", "secret_id": "s", "endpoint_id": "team", "provider": "litellm"}],
        });
        let claim = serde_json::json!({"by_model": [
            // never listed anywhere, and the rest keeps its own colons
            entry("llama3:8b", 1), entry("llama3:vendor/m:v1", 2),
            // no route's namespace: the default key's, whole
            entry("llama3-2:8b", 4), entry("other:8b", 8),
        ]});
        let u = fold_usage(&basis, &claim, |_, _| true);
        let got: Vec<(&str, Option<&str>)> = u["by_model"]
            .as_array()
            .unwrap()
            .iter()
            .map(|e| (e["model"].as_str().unwrap(), e["secret_id"].as_str()))
            .collect();
        assert_eq!(
            got,
            [
                ("8b", Some("s")),
                ("vendor/m:v1", Some("s")),
                ("llama3-2:8b", None),
                ("other:8b", None),
            ],
            "{u}"
        );
    }

    #[test]
    fn the_allowed_set_is_asked_for_the_entrys_own_endpoint() {
        let basis = serde_json::json!({
            "provider": "litellm", "endpoint_id": "team", "model": "d", "roles": [],
            "routes": [{"prefix": "own", "secret_id": "s", "endpoint_id": "other", "provider": "anthropic"}],
        });
        let claim = serde_json::json!({"by_model": [entry("own:x", 1), entry("x", 2)]});
        let u = fold_usage(&basis, &claim, |ep, _| ep == "other");
        assert_eq!(u["by_model"][1]["endpoint_id"], "other", "{u}");
        assert_eq!(u["by_model"][1]["provider"], "anthropic");
        assert_eq!(u["by_model"][1]["secret_id"], "s");
        assert_eq!(u["by_model"][0]["input_tokens"], 2, "folded: {u}");
        assert_eq!(u["unverified_models"], true);
    }
}

/// Registry of the harnesses this build knows, `(id, display name)`; `hosted.enabled_harnesses`
/// selects among them (`fake` only with `hosted.allow_fake_harness`).
pub const HARNESSES: [(&str, &str); 6] = [
    ("claude-code", "Claude Code"),
    ("codex", "OpenAI Codex"),
    ("pi", "Pi"),
    ("goose", "goose"),
    ("opencode", "OpenCode"),
    ("fake", "Scripted test harness"),
];

/// Harness ids agents may use on this instance: `hosted.enabled_harnesses`, plus `fake` when it
/// is allowed (tests and dev).
pub fn allowed_harnesses(state: &AppState) -> Vec<String> {
    let h = &state.ops().hosted;
    let mut v = h.enabled_harnesses.clone();
    if h.allow_fake_harness && !v.iter().any(|x| x == "fake") {
        v.push("fake".into());
    }
    v
}

/// A usable granted key together with its endpoint.
pub struct Usable<'a> {
    pub secret: LlmCandidate,
    pub ep: &'a Endpoint,
    /// First dialect both the harness and the endpoint speak.
    pub dialect: Dialect,
}

#[allow(clippy::large_enum_variant)] // one short-lived value per dispatch; the other variants are tiny
pub enum Selection {
    Chosen {
        choice: ModelChoice,
        /// Platform notices for the next turn (e.g. a dropped model override).
        notices: Vec<String>,
        /// (P5-MODELS-1) Set when agent roles were dropped: the dispatcher stores this back
        /// (`Some(None)` clears the agent's roles). Selection itself writes nothing.
        stored_roles: Option<Option<Value>>,
        /// (C-1100) The secret the selection chose; `None` for the scripted `fake` harness. Stored in the basis.
        key_id: Option<Uuid>,
    },
    /// No usable key. The message lists reason counts, never key names (C-501).
    NoKey { message: String },
    /// A usable key but no model resolves (D-136, D-372); the message says why.
    NoDefaultModel { message: String },
}

impl Selection {
    /// `(error_code, message)` of the turn failure this selection implies, if any.
    pub fn failure(&self) -> Option<(&'static str, String)> {
        match self {
            Self::Chosen { .. } => None,
            Self::NoKey { message } => Some(("no_model_key", message.clone())),
            Self::NoDefaultModel { message } => Some(("no_default_model", message.clone())),
        }
    }
}

/// (D-372) No model resolves and the key's listing could not be read (the endpoint is unreachable or refused it).
pub const NO_DEFAULT_MODEL_LISTING_FAILED_MSG: &str = "No model is chosen for this agent, its endpoint has no usable default, \
     and the endpoint's model list could not be read with this agent's key.";
/// (D-372) No model resolves and the key's listing has no allowed chat model.
pub const NO_DEFAULT_MODEL_NONE_SERVED_MSG: &str = "No model is chosen for this agent, and the models this agent's key serves \
     include no allowed chat model.";
/// (D-372) No model resolves on a provider whose models are not picked automatically.
pub const NO_DEFAULT_MODEL_MSG: &str = "An LLM key is usable but no model is chosen for this agent \
                                        and its endpoint has no default model.";

/// Why a granted key is not usable, in the `08 §Model readiness` check order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reason {
    NotActive,
    EndpointUnknown,
    ProviderDisabled,
    ScopeNotPermitted,
    OriginUnverified,
    OriginNotCompliant,
    NoSharedDialect,
}

impl Reason {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::NotActive => "not_active",
            Self::EndpointUnknown => "endpoint_unknown",
            Self::ProviderDisabled => "provider_disabled",
            Self::ScopeNotPermitted => "scope_not_permitted",
            Self::OriginUnverified => "origin_unverified",
            Self::OriginNotCompliant => "origin_not_compliant",
            Self::NoSharedDialect => "no_shared_dialect",
        }
    }
}

/// One granted key with its readiness. `reason = None` means usable.
pub struct KeyState<'a> {
    pub secret: LlmCandidate,
    pub ep: Option<&'a Endpoint>,
    pub reason: Option<Reason>,
    /// The format the harness speaks with this key (set when usable): the first both it and the
    /// endpoint speak, or, for a translated key, the harness's own first.
    pub dialect: Option<Dialect>,
    /// (P6-MIX-4, C-1214) Set for a usable key reached only through translation: the endpoint's
    /// format.
    pub upstream: Option<Dialect>,
    /// (C-1214) The endpoint's format a computer could translate to, set while
    /// `hosted.model_translation` is on: a size may use the key beside a default in another format,
    /// whether or not the harness could use it natively.
    pub translatable: Option<Dialect>,
    /// (D-372) What the key serves, for the key the gateway injects on a `litellm` endpoint (the first
    /// usable key of the endpoint); `None` = not read (other providers, other keys, or the read failed).
    pub listing: Option<Arc<KeyListing>>,
}

/// (D-372) The models one key serves, in the order the provider returned them, and, for LiteLLM, the
/// `mode` of each public model name (`None` = neither `/model_group/info` nor `/model/info` gave a mode: every
/// model counts as chat).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct KeyListing {
    pub models: Vec<String>,
    pub modes: Option<HashMap<String, String>>,
}

impl KeyListing {
    pub fn serves(&self, model: &str) -> bool {
        self.models.iter().any(|m| m == model)
    }
    /// A model whose mode is known and is not chat-capable is not a chat model.
    pub fn chat(&self, model: &str) -> bool {
        self.modes
            .as_ref()
            .and_then(|m| m.get(model))
            .is_none_or(|mode| aurora_llm::is_chat_mode(mode))
    }
}

/// Where the default model came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    Override,
    EndpointDefault,
    ProviderDefault,
    /// (D-372) The first allowed chat model of the key's own listing (`litellm` only).
    KeyListing,
    AllowList,
    StaticList,
}

impl Source {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Override => "override",
            Self::EndpointDefault => "endpoint_default",
            Self::ProviderDefault => "provider_default",
            Self::KeyListing => "key_listing",
            Self::AllowList => "allow_list",
            Self::StaticList => "static_list",
        }
    }
}

/// What the next turn would use without further input.
pub struct Resolved {
    /// Index into [`Readiness::keys`] of the key serving the model.
    pub key: usize,
    pub model: String,
    pub source: Source,
}

/// Every granted key's readiness plus the default selection (D-136). The dispatcher and
/// `GET /v1/agents/{agent}/model-readiness` both read this.
pub struct Readiness<'a> {
    /// In `provider_preference` order, oldest first within a provider.
    pub keys: Vec<KeyState<'a>>,
    pub default: Option<Resolved>,
    /// (C-1214) Some usable key could not be the default because this turn's computer cannot
    /// translate; such keys count as `no_shared_dialect` when nothing else is left.
    pub cannot_translate: bool,
    /// The agent has a model override that is not usable (dropped, with a notice, next turn).
    pub override_dropped: Option<String>,
    pub effort: String,
    /// (P5-MODELS-1, C-878) The role resolution of the default selection (`None` with no default).
    pub roles: Option<RoleResolution>,
    /// (D-372) Readiness warning `default_model_not_served`: the endpoint's default is allowed but the key's
    /// known listing does not contain it, so it was skipped.
    pub default_not_served: bool,
    /// (D-372) Readiness warning `override_not_served`: the override is kept (never re-pointed).
    pub override_not_served: bool,
    /// (P6-MIX-1) What the keys of the agent's model sizes serve, when a size uses a key other than the
    /// default one: that key's listing and the default key's (all providers, unlike [`KeyState::listing`]).
    pub listings: HashMap<Uuid, Arc<KeyListing>>,
    /// The agent's stored sizes, as read.
    pub agent_roles: Option<Value>,
}

/// (C-878, C-1209) One model size: its model, the key it uses, where it came from, and why it is not sent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RoleView {
    /// The real model id.
    pub model_id: Option<String>,
    /// The id the harness is given: the real one for the default key, `<prefix>:<id>` for any other.
    pub harness_model_id: Option<String>,
    /// Index into [`Readiness::keys`] of the key the size uses.
    pub key: Option<usize>,
    /// `agent` | `endpoint` | `none`.
    pub source: &'static str,
    /// `role_unset` | `role_not_allowed` | `role_not_served` (D-372: the key's known listing lacks it; still sent)
    /// | `translated` (C-1214: its key is reached through another format; only when there is nothing else to say).
    pub warning: Option<&'static str>,
}

impl RoleView {
    fn none() -> Self {
        Self {
            model_id: None,
            harness_model_id: None,
            key: None,
            source: "none",
            warning: None,
        }
    }
}

/// The roles in resolution order; also the vocabulary.
pub const ROLES: [&str; 3] = ["large", "medium", "small"];
/// What a person reads for each of [`ROLES`] (D-426).
pub const SIZE_NAMES: [&str; 3] = ["Strongest model", "Everyday model", "Fastest model"];

/// A level of the agent that this turn cannot use: removed from the stored value, never re-pointed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Dropped {
    pub size: &'static str,
    /// `not_granted` | `dialect` | `not_allowed` | the key's readiness [`Reason`].
    pub reason: &'static str,
    pub secret_id: Uuid,
    pub model: String,
}

/// One other key a size of the agent uses, with the prefix its models are written with.
#[derive(Debug, Clone)]
pub struct KeyRoute {
    /// Index into [`Readiness::keys`].
    pub key: usize,
    pub prefix: String,
}

/// What `08 §Model roles` makes of the agent's and the endpoint's roles for the turn's default selection.
#[derive(Debug, Clone)]
pub struct RoleResolution {
    /// `large`, `medium`, `small`.
    pub roles: [RoleView; 3],
    /// The endpoint's own role of the default key for each size, as an unset size resolves: what a size on
    /// another key falls back to on a turn that cannot reach that key.
    unset: [RoleView; 3],
    /// Other keys the sizes use, in the dispatcher's order.
    pub routes: Vec<KeyRoute>,
    /// Agent sizes dropped for this turn; never re-pointed.
    pub dropped: Vec<Dropped>,
    /// What to store back after a drop: `Some(None)` clears the agent's roles, `Some(Some(v))` keeps the rest.
    pub stored_after_drop: Option<Option<Value>>,
    /// The agent's `subagent_model` (`inherit` or a role).
    pub subagent_model: String,
    /// `ModelChoice.subagent_role`.
    pub subagent_role: Option<&'static str>,
    /// `subagent_role_unset`.
    pub subagent_warning: Option<&'static str>,
}

/// Whether a role model may be sent: a valid id (SEC-122), allowed for the org and on a static list when the
/// endpoint has one.
fn role_usable(allowed: &dyn Fn(&str) -> bool, ep: &Endpoint, model: &str) -> bool {
    aurora_core::model_id::validate_model_id(model)
        && allowed(model)
        && (ep.models.is_empty() || ep.models.iter().any(|m| m == model))
}

/// Whether a key's model may be offered for a size: [`role_usable`] for its organization and endpoint.
pub fn offerable(eff: &EffectiveGovernance, ep: &Endpoint, model: &str) -> bool {
    role_usable(&|m| model_ok(eff, &ep.id, m), ep, model)
}

// ---- (P6-MIX-1, C-1207..C-1210) sizes on any granted key ----

/// A dialect that carries the model in the request path, where it cannot be rewritten in the body: a turn
/// whose default uses one keeps the direct path and no size can use another key (D-528(h)).
fn path_model_dialect(d: Dialect) -> bool {
    matches!(d, Dialect::AnthropicBedrock | Dialect::AnthropicVertex)
}

/// Whether key `k`'s endpoint speaks `turn` itself.
fn speaks(llm: &ProviderRegistry, k: &KeyState<'_>, turn: Dialect) -> bool {
    k.ep.is_some_and(|ep| {
        llm.provider_for(ep)
            .is_some_and(|p| p.dialects(ep).contains(&turn))
    })
}

/// (C-1214) The format a turn in `turn` is sent to key `k` in: the turn's own when the endpoint
/// speaks it, else the one it is translated to. `None`: the key cannot serve the turn.
fn route_format(llm: &ProviderRegistry, k: &KeyState<'_>, turn: Dialect) -> Option<Dialect> {
    if speaks(llm, k, turn) {
        Some(turn)
    } else {
        k.translatable.filter(|_| TRANSLATABLE.contains(&turn))
    }
}

/// Whether a size on key `k` is reached only through translation on a turn in `turn`.
fn translated_for(llm: &ProviderRegistry, k: &KeyState<'_>, turn: Dialect) -> bool {
    route_format(llm, k, turn).is_some_and(|d| d != turn)
}

/// Whether key `i` can serve a turn whose default is key `default` in `turn`.
fn serves_turn(
    llm: &ProviderRegistry,
    keys: &[KeyState<'_>],
    default: usize,
    i: usize,
    turn: Dialect,
) -> bool {
    if i == default {
        return true;
    }
    !path_model_dialect(turn)
        && keys
            .get(i)
            .is_some_and(|k| route_format(llm, k, turn).is_some())
}

/// Why a size cannot use a key.
enum LevelRefusal {
    NotGranted,
    Unusable(Reason),
    Dialect,
    NotAllowed(usize),
}

/// The one check of a size that names a key, for a save, a selection and the listing (SEC-182 (1)):
/// granted, usable ([`key_reason`] through `keys`), serving the turn's dialect, and the model allowed on
/// that key's endpoint. `turn` is the default key's index and dialect, `None` when no default resolves.
fn level_check(
    eff: &EffectiveGovernance,
    llm: &ProviderRegistry,
    keys: &[KeyState<'_>],
    turn: Option<(usize, Dialect)>,
    secret: Uuid,
    model: &str,
) -> Result<usize, LevelRefusal> {
    let i = keys
        .iter()
        .position(|k| k.secret.id == secret)
        .ok_or(LevelRefusal::NotGranted)?;
    if let Some(r) = keys[i].reason {
        return Err(LevelRefusal::Unusable(r));
    }
    if let Some((default, dialect)) = turn
        && !serves_turn(llm, keys, default, i, dialect)
    {
        return Err(LevelRefusal::Dialect);
    }
    let Some(ep) = keys[i].ep else {
        return Err(LevelRefusal::NotGranted);
    };
    if !role_usable(&|m| model_ok(eff, &ep.id, m), ep, model) {
        return Err(LevelRefusal::NotAllowed(i));
    }
    Ok(i)
}

/// A lower-case ASCII slug of a key's name: runs of anything else become one `-`, trimmed, cut to
/// [`aurora_core::limits::MODEL_LEVEL_PREFIX_MAX`]; `key` when nothing is left.
fn slug(name: &str) -> String {
    let mut out = String::new();
    for c in name.chars() {
        if c.is_ascii_alphanumeric() {
            out.push(c.to_ascii_lowercase());
        } else if !out.ends_with('-') {
            out.push('-');
        }
    }
    let mut out = out.trim_matches('-').to_owned();
    out.truncate(aurora_core::limits::MODEL_LEVEL_PREFIX_MAX);
    let out = out.trim_end_matches('-');
    if out.is_empty() {
        "key".to_owned()
    } else {
        out.to_owned()
    }
}

/// (C-1208) The prefix of each key, given in the dispatcher's order as `(secret id, name)`: its [`slug`],
/// with `-2`, `-3`, … for a repeat, and the next suffix too while a model id the default key is known to
/// serve starts with `<prefix>:` — so no prefixed id can ever equal one of the default key's ids.
pub fn prefixes(keys: &[(Uuid, &str)], default_known: &HashSet<String>) -> HashMap<Uuid, String> {
    let taken_by_default = |p: &str| {
        default_known
            .iter()
            .any(|k| k.strip_prefix(p).is_some_and(|rest| rest.starts_with(':')))
    };
    let mut used: HashSet<String> = HashSet::new();
    let mut out = HashMap::new();
    for (id, name) in keys {
        let base = slug(name);
        let mut candidate = base.clone();
        let mut n = 1_u32;
        while used.contains(&candidate) || taken_by_default(&candidate) {
            n += 1;
            let suffix = format!("-{n}");
            let room = aurora_core::limits::MODEL_LEVEL_PREFIX_MAX - suffix.len();
            let head = base[..base.len().min(room)].trim_end_matches('-');
            candidate = format!("{head}{suffix}");
        }
        used.insert(candidate.clone());
        out.insert(*id, candidate);
    }
    out
}

/// The agent's stored sizes, `(size index, key, model)`.
fn stored_levels(roles: Option<&Value>) -> Vec<(usize, Uuid, String)> {
    ROLES
        .iter()
        .enumerate()
        .filter_map(|(i, size)| {
            let l = roles?.get(*size)?;
            let secret = l.get("secret_id")?.as_str()?.parse().ok()?;
            Some((i, secret, l.get("model")?.as_str()?.to_owned()))
        })
        .collect()
}

/// The model ids the default key is known to serve: its default model, the sizes on it (the agent's and
/// the endpoint's), its listing and its endpoint's static list.
fn default_known(
    ep: &Endpoint,
    default_key: Uuid,
    default_model: &str,
    agent_roles: Option<&Value>,
    listing: Option<&KeyListing>,
) -> HashSet<String> {
    let mut known: HashSet<String> = ep.models.iter().cloned().collect();
    known.insert(default_model.to_owned());
    known.extend(ep.model_roles.values().cloned());
    known.extend(
        stored_levels(agent_roles)
            .into_iter()
            .filter(|(_, secret, _)| *secret == default_key)
            .map(|(_, _, m)| m),
    );
    if let Some(l) = listing {
        known.extend(l.models.iter().cloned());
    }
    known
}

/// The prefixes of the keys `others` (indices into `keys`), taken in the dispatcher's order.
fn route_prefixes(
    keys: &[KeyState<'_>],
    others: &HashSet<usize>,
    known: &HashSet<String>,
) -> HashMap<usize, String> {
    let named: Vec<(usize, (Uuid, &str))> = keys
        .iter()
        .enumerate()
        .filter(|(i, _)| others.contains(i))
        .map(|(i, k)| (i, (k.secret.id, k.secret.name.as_str())))
        .collect();
    let by_id = prefixes(&named.iter().map(|(_, k)| *k).collect::<Vec<_>>(), known);
    named
        .iter()
        .filter_map(|(i, (id, _))| by_id.get(id).map(|p| (*i, p.clone())))
        .collect()
}

/// The key's allowed models, from its known listing or, when it could not be read, the endpoint's static
/// list (`08`): valid ids the organization allows, at most [`aurora_core::limits::MODEL_ROUTE_MODELS_MAX`].
fn allowed_models<'m>(
    eff: &EffectiveGovernance,
    ep: &Endpoint,
    ids: impl Iterator<Item = &'m String>,
) -> Vec<String> {
    ids.filter(|m| role_usable(&|m| model_ok(eff, &ep.id, m), ep, m))
        .take(aurora_core::limits::MODEL_ROUTE_MODELS_MAX)
        .cloned()
        .collect()
}

fn size_refusal(size: usize, code: &'static str, message: String, details: Value) -> ApiError {
    let mut d = serde_json::json!({ "field": format!("model_roles.{}", ROLES[size]) });
    if let (Some(into), Some(from)) = (d.as_object_mut(), details.as_object()) {
        into.extend(from.clone());
    }
    ApiError::unprocessable(code, message).with_details(d)
}

/// What a PATCH of the agent's default model changes, as the update stores it (an absent value keeps the
/// current one).
#[derive(Debug, Default)]
pub struct NewDefault<'a> {
    pub provider: Option<&'a str>,
    pub endpoint_id: Option<&'a str>,
    pub model_id: Option<&'a str>,
}

/// (C-1207) Checks a PATCH's sizes against the default selection the agent will have: the same readiness
/// and the same [`level_check`] a turn uses. `ids` = (agent, org, workspace, harness). `conn` may be a
/// transaction: no key listing is read from the network.
pub async fn check_levels(
    state: &AppState,
    conn: &mut PgConnection,
    ids: (Uuid, Uuid, Uuid, &str),
    new_default: &NewDefault<'_>,
    levels: &[(usize, Uuid, &str)],
    stored_after: &Value,
) -> Result<(), ApiError> {
    let (agent, org, workspace, harness) = ids;
    let llm = state.llm();
    let mut prefs = Prefs::load(conn, agent).await?;
    let new = |n: Option<&str>, old: &mut Option<String>| {
        if let Some(n) = n {
            *old = Some(n.to_owned());
        }
    };
    new(new_default.provider, &mut prefs.provider);
    new(new_default.endpoint_id, &mut prefs.endpoint_id);
    new(new_default.model_id, &mut prefs.model_id);
    prefs.roles = Some(stored_after.clone());
    let r = readiness_with(
        state, &llm, conn, agent, org, workspace, harness, prefs, false, true,
    )
    .await?;
    let eff = gov::effective_for(state, org).await?;
    let turn = r
        .default
        .as_ref()
        .and_then(|d| Some((d.key, r.keys.get(d.key)?.dialect?)));
    let mut others: HashSet<usize> = HashSet::new();
    let mut checked: Vec<(usize, usize, &str)> = Vec::new();
    for (size, secret, model) in levels {
        let (size, secret, model) = (*size, *secret, *model);
        let name = SIZE_NAMES[size];
        let unusable = |reason: &str, message: String| {
            size_refusal(
                size,
                "model_level_key_unusable",
                message,
                serde_json::json!({ "secret_id": secret, "reason": reason }),
            )
        };
        let i = match level_check(&eff, &llm, &r.keys, turn, secret, model) {
            Ok(i) => i,
            Err(LevelRefusal::NotGranted) => {
                return Err(unusable(
                    "not_granted",
                    format!("{name}'s key isn't given to this agent."),
                ));
            }
            Err(LevelRefusal::Unusable(reason)) => {
                return Err(unusable(
                    reason.as_str(),
                    format!("{name}'s key can't be used by this agent now."),
                ));
            }
            Err(LevelRefusal::Dialect) => {
                return Err(size_refusal(
                    size,
                    "model_level_dialect_mismatch",
                    format!(
                        "{name} needs a key that works with the same API format as this agent's default model."
                    ),
                    serde_json::json!({
                        "secret_id": secret,
                        "dialect": turn.map(|(_, d)| d.as_str()),
                    }),
                ));
            }
            Err(LevelRefusal::NotAllowed(i)) => {
                let list = r.keys[i].ep.map_or_else(Vec::new, |ep| {
                    match eff.model_allowed(&ep.id, &ModelRef::Model(model.to_owned())) {
                        Ok(()) => ep.models.clone(),
                        Err(list) => list,
                    }
                });
                return Err(size_refusal(
                    size,
                    "llm_model_not_allowed",
                    "This model is not allowed on this key's endpoint.".to_owned(),
                    serde_json::json!({ "model": model, "allowed_models": list }),
                ));
            }
        };
        if turn.is_some_and(|(default, _)| default != i) {
            others.insert(i);
            checked.push((size, i, model));
        }
    }
    let Some(d) = &r.default else { return Ok(()) };
    let Some(default) = r.keys.get(d.key) else {
        return Ok(());
    };
    let Some(ep) = default.ep else { return Ok(()) };
    let known = default_known(
        ep,
        default.secret.id,
        &d.model,
        Some(stored_after),
        r.listings
            .get(&default.secret.id)
            .map(Arc::as_ref)
            .or(default.listing.as_deref()),
    );
    // The prefix each key would take by its name alone: a size written like a default model is refused
    // here; a selection would otherwise move the key to the next prefix.
    let natural = route_prefixes(&r.keys, &others, &HashSet::new());
    for (size, i, model) in checked {
        let Some(prefix) = natural.get(&i) else {
            continue;
        };
        let harness_id = format!("{prefix}:{model}");
        if !aurora_core::model_id::validate_model_id(&harness_id) {
            return Err(size_refusal(
                size,
                "model_id_invalid",
                format!("{}'s model id is too long for this key.", SIZE_NAMES[size]),
                serde_json::json!({}),
            ));
        }
        if known.contains(&harness_id) {
            return Err(size_refusal(
                size,
                "model_level_id_collision",
                format!(
                    "{} ({model} from {}) reads like a model of the default model's key. Rename the key or choose another model.",
                    SIZE_NAMES[size], r.keys[i].secret.name
                ),
                serde_json::json!({ "harness_model_id": harness_id }),
            ));
        }
    }
    Ok(())
}

/// (P5-POLISH-3, C-1034) The roles an endpoint leaves unset or not allowed, as the instance's admin sees
/// them: the same resolution as an agent's unset size on the endpoint ([`endpoint_role`]) with only the
/// endpoint's own allow-list (no organization is involved). `(role, warning)` pairs in role order;
/// `role_not_served` needs a key's listing and is therefore never reported here.
pub fn endpoint_role_warnings(ep: &Endpoint, harness: &str) -> Vec<(&'static str, &'static str)> {
    let allowed =
        |m: &str| ep.allowed_models.is_empty() || ep.allowed_models.iter().any(|a| a == m);
    ROLES
        .iter()
        .filter_map(|role| {
            endpoint_role(&allowed, ep, harness, role, None)
                .warning
                .map(|w| (*role, w))
        })
        .collect()
}

/// An unset size: the endpoint's role (on the default key, `key` left to the caller), else none.
fn endpoint_role(
    allowed: &dyn Fn(&str) -> bool,
    ep: &Endpoint,
    harness: &str,
    role: &str,
    listing: Option<&KeyListing>,
) -> RoleView {
    let maps_roles = !aurora_protocol::runner::harness_model_roles(harness).is_empty();
    let mut view = RoleView::none();
    match ep.model_roles.get(role) {
        Some(m) if role_usable(allowed, ep, m) => {
            view.model_id = Some(m.clone());
            view.harness_model_id = Some(m.clone());
            view.source = "endpoint";
        }
        // Not allowed for this org (or not a valid id): counts as unset, with a warning, and is not sent.
        Some(_) => view.warning = Some("role_not_allowed"),
        None if maps_roles && ep.provider != "anthropic" => view.warning = Some("role_unset"),
        None => {}
    }
    // (D-372) A role the key's known listing does not contain: warned, still sent, never re-pointed.
    if let (Some(m), Some(l)) = (view.model_id.as_deref(), listing)
        && !l.serves(m)
    {
        view.warning = Some("role_not_served");
    }
    view
}

/// What [`resolve_roles`] reads of the default selection.
struct ResolveInput<'r, 'a> {
    eff: &'r EffectiveGovernance,
    llm: &'r ProviderRegistry,
    keys: &'r [KeyState<'a>],
    /// Index of the default key and the turn's dialect.
    default: (usize, Dialect),
    default_model: &'r str,
    harness: &'r str,
    agent_roles: Option<&'r Value>,
    subagent_model: &'r str,
    listings: &'r HashMap<Uuid, Arc<KeyListing>>,
}

/// The one size resolution (`08 §Model roles`, C-1208): the agent's size on its key, then the default
/// endpoint's role on the default key, then none. The allow-list and the key's readiness apply at
/// selection; an agent size that is not usable is dropped, never re-pointed. `None` without a default key
/// endpoint.
fn resolve_roles(i: &ResolveInput<'_, '_>) -> Option<RoleResolution> {
    let (default, dialect) = i.default;
    let default_state = i.keys.get(default)?;
    let ep = default_state.ep?;
    let allowed = |m: &str| model_ok(i.eff, &ep.id, m);
    let unset: [RoleView; 3] = std::array::from_fn(|s| {
        let mut v = endpoint_role(
            &allowed,
            ep,
            i.harness,
            ROLES[s],
            default_state.listing.as_deref(),
        );
        v.key = v.model_id.is_some().then_some(default);
        v
    });
    let mut views = unset.clone();
    let mut dropped: Vec<Dropped> = Vec::new();
    let mut kept = serde_json::Map::new();
    let mut usable: Vec<(usize, usize, String)> = Vec::new();
    for (size, secret, model) in stored_levels(i.agent_roles) {
        let reason = match level_check(
            i.eff,
            i.llm,
            i.keys,
            Some((default, dialect)),
            secret,
            &model,
        ) {
            Ok(k) => {
                usable.push((size, k, model.clone()));
                None
            }
            Err(LevelRefusal::NotGranted) => Some("not_granted"),
            Err(LevelRefusal::Unusable(r)) => Some(r.as_str()),
            Err(LevelRefusal::Dialect) => Some("dialect"),
            Err(LevelRefusal::NotAllowed(_)) => Some("not_allowed"),
        };
        match reason {
            Some(reason) => dropped.push(Dropped {
                size: ROLES[size],
                reason,
                secret_id: secret,
                model,
            }),
            None => {
                kept.insert(
                    ROLES[size].into(),
                    serde_json::json!({ "secret_id": secret, "model": model }),
                );
            }
        }
    }
    let others: HashSet<usize> = usable
        .iter()
        .map(|(_, k, _)| *k)
        .filter(|k| *k != default)
        .collect();
    let known = default_known(
        ep,
        default_state.secret.id,
        i.default_model,
        i.agent_roles,
        i.listings
            .get(&default_state.secret.id)
            .map(Arc::as_ref)
            .or(default_state.listing.as_deref()),
    );
    let by_key = route_prefixes(i.keys, &others, &known);
    let mut routed: HashSet<usize> = HashSet::new();
    for (size, k, model) in usable {
        let key = &i.keys[k];
        let harness_id = if k == default {
            model.clone()
        } else {
            let id = format!("{}:{model}", by_key.get(&k).map_or("", String::as_str));
            // (C-1208) An id that does not fit the pattern is dropped as not allowed.
            if !aurora_core::model_id::validate_model_id(&id) {
                dropped.push(Dropped {
                    size: ROLES[size],
                    reason: "not_allowed",
                    secret_id: key.secret.id,
                    model,
                });
                kept.remove(ROLES[size]);
                continue;
            }
            routed.insert(k);
            id
        };
        // (D-372, C-1209) Judged against the level's own key's listing (`litellm` only).
        let listing = i
            .listings
            .get(&key.secret.id)
            .map(Arc::as_ref)
            .or(key.listing.as_deref())
            .filter(|_| key.ep.is_some_and(|e| e.provider == "litellm"));
        views[size] = RoleView {
            warning: listing
                .is_some_and(|l| !l.serves(&model))
                .then_some("role_not_served"),
            model_id: Some(model),
            harness_model_id: Some(harness_id),
            key: Some(k),
            source: "agent",
        };
    }
    // (C-1214) A key reached only through translation is said so, on every size that uses it.
    let mut unset = unset;
    for view in views.iter_mut().chain(unset.iter_mut()) {
        if view.warning.is_none()
            && view
                .key
                .and_then(|k| i.keys.get(k))
                .is_some_and(|k| translated_for(i.llm, k, dialect))
        {
            view.warning = Some("translated");
        }
    }
    let routes = (0..i.keys.len())
        .filter(|k| routed.contains(k))
        .filter_map(|k| {
            by_key.get(&k).map(|p| KeyRoute {
                key: k,
                prefix: p.clone(),
            })
        })
        .collect();
    let stored_after_drop =
        (!dropped.is_empty()).then(|| (!kept.is_empty()).then_some(Value::Object(kept)));
    let maps_roles = !aurora_protocol::runner::harness_model_roles(i.harness).is_empty();
    let (mut subagent_role, mut subagent_warning) = (None, None);
    if maps_roles && let Some(s) = ROLES.iter().position(|r| *r == i.subagent_model) {
        if views[s].model_id.is_some() || ep.provider == "anthropic" {
            subagent_role = Some(ROLES[s]);
        } else {
            subagent_warning = Some("subagent_role_unset");
        }
    }
    Some(RoleResolution {
        roles: views,
        unset,
        routes,
        dropped,
        stored_after_drop,
        subagent_model: i.subagent_model.to_owned(),
        subagent_role,
        subagent_warning,
    })
}

/// How a turn's model traffic leaves the sandbox.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TurnPath {
    /// A computer that reports `model_router`: every request is routed, the default key's included.
    /// With `translates` (`model_translation`, C-1214) a key in another format can serve it too.
    Router { translates: bool },
    /// A computer on an older image: the endpoint's own base URL.
    Direct,
    /// The web terminal, which always takes the endpoint's own base URL.
    Terminal,
}

impl TurnPath {
    /// The path of the agent's current boot (`SupervisorReady.harness.capabilities`).
    pub async fn of_boot(conn: &mut PgConnection, agent: Uuid) -> Result<Self, ApiError> {
        if !hosted::boot_reports(conn, agent, MODEL_ROUTER_CAPABILITY).await? {
            return Ok(Self::Direct);
        }
        let translates = hosted::boot_reports(conn, agent, MODEL_TRANSLATION_CAPABILITY).await?;
        Ok(Self::Router { translates })
    }

    /// Whether a key reached only through translation can serve a turn on this path.
    pub fn translates(self) -> bool {
        self == Self::Router { translates: true }
    }
}

/// A size on another key that this turn cannot reach (it is not dropped).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Waiting {
    pub size: usize,
    pub model: String,
    pub key_name: String,
}

/// The sizes of one turn, in the ids the harness is given.
#[derive(Debug, Clone, Default)]
pub struct TurnRoles {
    /// `ModelChoice.roles`; empty for a harness that maps none.
    pub ids: ModelRoleIds,
    pub subagent_role: Option<&'static str>,
    /// Metadata of the default model and of the sent sizes, keyed by harness id.
    pub model_meta: Vec<ModelMeta>,
    /// `ModelChoice.routes` (empty unless routed).
    pub routes: Vec<ModelRoute>,
    /// `ModelChoice.default_secret_id` is sent.
    pub routed: bool,
    pub waiting: Vec<Waiting>,
}

fn auth_mode(c: &LlmCandidate) -> AuthMode {
    c.llm_auth_mode
        .as_deref()
        .and_then(AuthMode::parse)
        .unwrap_or(AuthMode::ApiKey)
}

/// The base URL and the placeholder environment a harness gets for a key on `ep` in `dialect`.
fn endpoint_access(
    llm: &ProviderRegistry,
    ep: &Endpoint,
    dialect: Dialect,
    mode: &AuthMode,
) -> (String, Vec<(String, String)>) {
    let client_env = llm
        .provider_for(ep)
        .map(|p| p.client_env(ep, dialect, mode))
        .unwrap_or_default();
    (ep.base_url.clone(), client_env)
}

fn meta_of(ep: &Endpoint, model: &str, harness_id: &str) -> Option<ModelMeta> {
    ep.model_info.get(model).map(|i| ModelMeta {
        model: harness_id.to_owned(),
        context_window: i.context_window.and_then(|w| u32::try_from(w).ok()),
        capabilities: i.capabilities.clone(),
    })
}

/// What a turn on `path` sends of the resolved sizes: the dispatcher's, the Models line's and the
/// terminal's. A turn that cannot reach another key leaves its sizes as unset for that turn.
pub fn turn_roles(
    llm: &ProviderRegistry,
    eff: &EffectiveGovernance,
    r: &Readiness<'_>,
    harness: &str,
    path: TurnPath,
) -> TurnRoles {
    let mut out = TurnRoles::default();
    let (Some(d), Some(rr)) = (&r.default, &r.roles) else {
        return out;
    };
    let Some(default) = r.keys.get(d.key) else {
        return out;
    };
    let (Some(ep), Some(dialect)) = (default.ep, default.dialect) else {
        return out;
    };
    out.routed = matches!(path, TurnPath::Router { .. }) && !path_model_dialect(dialect);
    let maps_roles = !aurora_protocol::runner::harness_model_roles(harness).is_empty();
    if !maps_roles {
        return out;
    }
    let mut sent: [RoleView; 3] = rr.roles.clone();
    for (s, view) in sent.iter_mut().enumerate() {
        // A size on another key waits for a computer that routes and, when its key is in another
        // format (C-1214), one that translates.
        if let (Some(k), Some(model)) = (view.key, view.model_id.as_deref())
            && k != d.key
            && (!out.routed || (!path.translates() && translated_for(llm, &r.keys[k], dialect)))
        {
            out.waiting.push(Waiting {
                size: s,
                model: model.to_owned(),
                key_name: r.keys[k].secret.name.clone(),
            });
            *view = rr.unset[s].clone();
        }
    }
    let id = |s: usize| sent[s].harness_model_id.clone();
    out.ids = ModelRoleIds {
        large: id(0),
        medium: id(1),
        small: id(2),
    };
    if let Some(s) = ROLES.iter().position(|x| *x == rr.subagent_model)
        && (sent[s].model_id.is_some() || ep.provider == "anthropic")
    {
        out.subagent_role = Some(ROLES[s]);
    }
    out.model_meta
        .extend(meta_of(ep, &d.model, d.model.as_str()));
    for view in &sent {
        let (Some(model), Some(hid), Some(k)) = (&view.model_id, &view.harness_model_id, view.key)
        else {
            continue;
        };
        if out.model_meta.iter().any(|m| &m.model == hid) {
            continue;
        }
        if let Some(key_ep) = r.keys.get(k).and_then(|k| k.ep) {
            out.model_meta.extend(meta_of(key_ep, model, hid));
        }
    }
    for route in &rr.routes {
        if !out.routed || out.routes.len() == aurora_core::limits::MODEL_ROUTES_MAX {
            break;
        }
        let key = &r.keys[route.key];
        let Some(key_ep) = key.ep else { continue };
        let Some(sent_in) = route_format(llm, key, dialect) else {
            continue;
        };
        // No size sent this turn uses the key: it waits.
        if !sent.iter().any(|v| v.key == Some(route.key)) {
            continue;
        }
        // The key's sizes first, then what its listing says it serves.
        let mut models: Vec<String> = Vec::new();
        for view in &sent {
            if let Some(m) = &view.model_id
                && view.key == Some(route.key)
                && !models.contains(m)
            {
                models.push(m.clone());
            }
        }
        let listed = r.listings.get(&key.secret.id);
        let ids = listed.map_or(&key_ep.models, |l| &l.models);
        for m in allowed_models(eff, key_ep, ids.iter()) {
            if models.len() == aurora_core::limits::MODEL_ROUTE_MODELS_MAX {
                break;
            }
            let fits = aurora_core::model_id::validate_model_id(&format!("{}:{m}", route.prefix));
            if fits && !models.contains(&m) {
                models.push(m);
            }
        }
        // (C-1214) The route's format, and its placeholders, are the endpoint's.
        let (base_url, client_env) = endpoint_access(llm, key_ep, sent_in, &auth_mode(&key.secret));
        out.routes.push(ModelRoute {
            prefix: route.prefix.clone(),
            secret_id: key.secret.id,
            endpoint_id: key_ep.id.clone(),
            provider: key_ep.provider.clone(),
            base_url,
            dialect: sent_in.as_str().to_owned(),
            client_env,
            models,
        });
    }
    out
}

/// One key of the grouped model listing (C-1210), before its models are read.
pub struct KeyGroup {
    /// Index into [`Readiness::keys`].
    pub key: usize,
    pub default_key: bool,
    /// The prefix the next turn would write this key's models with; `None` for the default key.
    pub prefix: Option<String>,
    /// (C-1214) Reached only through translation on the turn's format.
    pub translated: bool,
}

/// (C-1210) The default key, then every other usable key that serves the turn dialect, in the
/// dispatcher's order, then the keys reached through translation (C-1214), with the prefix each would
/// have on the next turn if a size used it. Empty without a default.
pub fn key_groups(llm: &ProviderRegistry, r: &Readiness<'_>) -> Vec<KeyGroup> {
    let (Some(d), Some(rr)) = (&r.default, &r.roles) else {
        return Vec::new();
    };
    let Some(default) = r.keys.get(d.key) else {
        return Vec::new();
    };
    let (Some(ep), Some(dialect)) = (default.ep, default.dialect) else {
        return Vec::new();
    };
    let kept: Option<Value> = match &rr.stored_after_drop {
        Some(rest) => rest.clone(),
        None => r.agent_roles.clone(),
    };
    let known = default_known(
        ep,
        default.secret.id,
        &d.model,
        kept.as_ref(),
        r.listings
            .get(&default.secret.id)
            .map(Arc::as_ref)
            .or(default.listing.as_deref()),
    );
    let used: HashSet<usize> = rr.routes.iter().map(|x| x.key).collect();
    let mut out = vec![KeyGroup {
        key: d.key,
        default_key: true,
        prefix: None,
        translated: translated_for(llm, default, dialect),
    }];
    for i in 0..r.keys.len() {
        if i == d.key || r.keys[i].reason.is_some() || !serves_turn(llm, &r.keys, d.key, i, dialect)
        {
            continue;
        }
        let mut with = used.clone();
        with.insert(i);
        out.push(KeyGroup {
            key: i,
            default_key: false,
            prefix: route_prefixes(&r.keys, &with, &known).remove(&i),
            translated: translated_for(llm, &r.keys[i], dialect),
        });
    }
    // Stable, the default's first whatever it is: the translated ones go last.
    out[1..].sort_by_key(|g| g.translated);
    out.truncate(aurora_core::limits::MODEL_KEY_GROUPS_MAX);
    out
}

impl Readiness<'_> {
    pub fn any_usable(&self) -> bool {
        self.keys.iter().any(|k| k.reason.is_none())
    }

    /// `No LLM key is granted…` or `No usable LLM key: 1 granted key not usable (reason)`.
    /// Reason counts only; never key names (participants who are not owners read it).
    pub fn no_key_message(&self) -> String {
        // (C-1214) A key this turn's computer cannot translate to is one with no format in common.
        let reason = |k: &KeyState<'_>| {
            let unreachable = self.cannot_translate && k.upstream.is_some();
            k.reason
                .or_else(|| unreachable.then_some(Reason::NoSharedDialect))
        };
        if self.keys.is_empty() {
            return "No LLM key is granted to this agent.".to_owned();
        }
        let n = self.keys.len();
        let order = [
            Reason::NotActive,
            Reason::EndpointUnknown,
            Reason::ProviderDisabled,
            Reason::ScopeNotPermitted,
            Reason::OriginUnverified,
            Reason::OriginNotCompliant,
            Reason::NoSharedDialect,
        ];
        let parts: Vec<String> = order
            .iter()
            .filter_map(|r| {
                let c = self.keys.iter().filter(|k| reason(k) == Some(*r)).count();
                match c {
                    0 => None,
                    1 => Some(r.as_str().to_owned()),
                    c => Some(format!("{} ×{c}", r.as_str())),
                }
            })
            .collect();
        format!(
            "No usable LLM key: {n} granted key{} not usable ({}).",
            if n == 1 { "" } else { "s" },
            parts.join(", ")
        )
    }
}

/// What [`key_reason`] found of one granted key.
struct Checked<'a> {
    ep: Option<&'a Endpoint>,
    reason: Option<Reason>,
    dialect: Option<Dialect>,
    upstream: Option<Dialect>,
    translatable: Option<Dialect>,
}

impl<'a> Checked<'a> {
    fn refused(ep: Option<&'a Endpoint>, reason: Reason) -> Self {
        Self {
            ep,
            reason: Some(reason),
            dialect: None,
            upstream: None,
            translatable: None,
        }
    }
}

/// Readiness of one granted key, first failing check in the `08` order.
fn key_reason<'a>(
    state: &AppState,
    llm: &'a ProviderRegistry,
    eff: &EffectiveGovernance,
    harness: &str,
    c: &LlmCandidate,
) -> Checked<'a> {
    let ep = llm.endpoint(&c.llm_endpoint_id);
    if c.status != "active" {
        return Checked::refused(ep, Reason::NotActive);
    }
    let Some(ep) = ep else {
        return Checked::refused(None, Reason::EndpointUnknown);
    };
    // The key's provider is no longer the one this endpoint serves, or is not enabled.
    let enabled = state
        .settings
        .snapshot()
        .effective
        .raw
        .llm
        .enabled_providers
        .clone();
    let provider = llm
        .provider_for(ep)
        .filter(|_| ep.provider == c.llm_provider)
        .filter(|_| enabled.contains(&c.llm_provider));
    let Some(provider) = provider else {
        return Checked::refused(Some(ep), Reason::ProviderDisabled);
    };
    let scope = if c.workspace_id.is_some() {
        "workspace"
    } else {
        "organization"
    };
    if !eff.key_permitted(&ep.id, scope) {
        return Checked::refused(Some(ep), Reason::ScopeNotPermitted);
    }
    if eff
        .endpoints
        .get(&ep.id)
        .is_some_and(|e| e.origin_rule.is_some())
    {
        let origin = c.origin.clone().unwrap_or(serde_json::Value::Null);
        let stored = serde_json::from_value::<StoredOrigin>(origin.clone()).ok();
        // A stored `mismatch` is a verified-but-wrong account (governance re-evaluation or a
        // re-verify), which the owner fixes with another key, not with Re-verify.
        let judged = stored.as_ref().is_some_and(|o| {
            o.value_version == i64::from(c.value_version)
                && matches!(o.status, OriginStatus::Verified | OriginStatus::Mismatch)
        });
        if !judged {
            return Checked::refused(Some(ep), Reason::OriginUnverified);
        }
        if !eff.origin_complies(&ep.id, &origin, i64::from(c.value_version)) {
            return Checked::refused(Some(ep), Reason::OriginNotCompliant);
        }
    }
    let eps = provider.dialects(ep);
    // (P6-MIX-4, C-1214) With translation on, an endpoint that shares no format with the harness
    // serves it translated, from the harness's own first format.
    let translation = state.ops().hosted.model_translation;
    let Some((dialect, upstream)) = harness_route(harness, &eps, translation) else {
        return Checked::refused(Some(ep), Reason::NoSharedDialect);
    };
    Checked {
        ep: Some(ep),
        reason: None,
        dialect: Some(dialect),
        upstream,
        translatable: upstream_format(&eps).filter(|_| translation),
    }
}

/// Usable keys in `provider_preference` order, for the model pickers.
pub fn usable<'a>(
    state: &AppState,
    llm: &'a ProviderRegistry,
    eff: &EffectiveGovernance,
    harness: &str,
    cands: Vec<LlmCandidate>,
) -> Vec<Usable<'a>> {
    keys_of(state, llm, eff, harness, cands)
        .into_iter()
        .filter_map(|k| match (k.reason, k.ep, k.dialect) {
            (None, Some(ep), Some(dialect)) => Some(Usable {
                secret: k.secret,
                ep,
                dialect,
            }),
            _ => None,
        })
        .collect()
}

/// (FIX-249) Every candidate key with the dispatcher's own per-key readiness, in the dispatcher's
/// order (`provider_preference`, oldest first; the workspace key first on its endpoint) — including
/// the keys that cannot be used, with their [`Reason`]. Used by `GET /v1/agents/{agent}/ai-keys`,
/// which explains the unusable ones instead of dropping them; never a copy of the check.
pub fn key_states<'a>(
    state: &AppState,
    llm: &'a ProviderRegistry,
    eff: &EffectiveGovernance,
    harness: &str,
    cands: Vec<LlmCandidate>,
) -> Vec<KeyState<'a>> {
    keys_of(state, llm, eff, harness, cands)
}

fn keys_of<'a>(
    state: &AppState,
    llm: &'a ProviderRegistry,
    eff: &EffectiveGovernance,
    harness: &str,
    cands: Vec<LlmCandidate>,
) -> Vec<KeyState<'a>> {
    // enabled providers the list does not name are appended (`08 §Phase 4 providers`)
    let pref = state
        .settings
        .snapshot()
        .effective
        .raw
        .llm
        .effective_provider_preference();
    let mut out: Vec<(usize, KeyState<'a>)> = cands
        .into_iter()
        .map(|c| {
            let k = key_reason(state, llm, eff, harness, &c);
            let rank =
                k.ep.and_then(|e| pref.iter().position(|p| *p == e.provider))
                    .unwrap_or(usize::MAX);
            (
                rank,
                KeyState {
                    secret: c,
                    ep: k.ep,
                    reason: k.reason,
                    dialect: k.dialect,
                    upstream: k.upstream,
                    translatable: k.translatable,
                    listing: None,
                },
            )
        })
        .collect();
    // Stable: oldest key first within a provider. (C-1214) Every key the harness can use as it is
    // comes before every translated one, so a working agent keeps its path.
    out.sort_by_key(|(r, k)| (k.upstream.is_some(), *r));
    prefer_workspace_keys(out.into_iter().map(|(_, k)| k).collect())
}

/// (D-372 step 0) On one endpoint the gateway injects the workspace-scoped key over the organization's
/// (`06` step 6), so that key comes first among the endpoint's keys here, too: readiness, the model lists
/// and the dispatcher read the key whose value the gateway will inject. The endpoint's keys keep the
/// positions they had, so the order across endpoints (provider preference, oldest first) is unchanged.
fn prefer_workspace_keys(keys: Vec<KeyState<'_>>) -> Vec<KeyState<'_>> {
    let ids: Vec<Option<String>> = keys.iter().map(|k| k.ep.map(|e| e.id.clone())).collect();
    let mut slots: Vec<Option<KeyState<'_>>> = keys.into_iter().map(Some).collect();
    let mut out: Vec<Option<KeyState<'_>>> = (0..slots.len()).map(|_| None).collect();
    let mut done: Vec<&String> = Vec::new();
    for id in ids.iter().flatten() {
        if done.contains(&id) {
            continue;
        }
        done.push(id);
        let at: Vec<usize> = ids
            .iter()
            .enumerate()
            .filter(|(_, i)| i.as_ref() == Some(id))
            .map(|(i, _)| i)
            .collect();
        let mut group: Vec<KeyState<'_>> = at.iter().filter_map(|i| slots[*i].take()).collect();
        // Stable: workspace keys first, each group still oldest first.
        group.sort_by_key(|k| k.secret.workspace_id.is_none());
        for (slot, k) in at.iter().zip(group) {
            out[*slot] = Some(k);
        }
    }
    for (o, s) in out.iter_mut().zip(slots.iter_mut()) {
        if o.is_none() {
            *o = s.take();
        }
    }
    out.into_iter().flatten().collect()
}

fn model_ok(eff: &EffectiveGovernance, ep: &str, model: &str) -> bool {
    eff.model_allowed(ep, &ModelRef::Model(model.to_owned()))
        .is_ok()
}

/// The endpoint's default model (or the first allowed one when the default is not allowed),
/// with where it came from.
fn default_model(
    llm: &ProviderRegistry,
    eff: &EffectiveGovernance,
    ep: &Endpoint,
    listing: Option<&KeyListing>,
) -> DefaultPick {
    let none = DefaultPick::default();
    let Some(provider) = llm.provider_for(ep) else {
        return none;
    };
    let allowed = eff
        .endpoints
        .get(&ep.id)
        .map(|e| e.allowed_models.clone())
        .unwrap_or_default();
    pick_default(ep, provider.default_model(ep), &allowed, listing)
}

/// The order of `08 §Model selection` (D-372), without the registry: the endpoint's default, the provider
/// default, the first allowed chat model of the key's listing (`litellm`), the allow-list, the static list.
fn pick_default(
    ep: &Endpoint,
    provider_default: Option<String>,
    allowed: &[String],
    listing: Option<&KeyListing>,
) -> DefaultPick {
    let none = DefaultPick::default();
    let ok = |m: &String| allowed.is_empty() || allowed.contains(m);
    // (D-372) Only a `litellm` key's listing is used; for the others `listing` is never set.
    let litellm = ep.provider == "litellm";
    let served = |m: &String| listing.is_none_or(|l| l.serves(m));
    let mut not_served = false;
    // 1. The endpoint's default, unless the key's known listing lacks it (warning, not a failure).
    if let Some(m) = ep.default_model.clone().filter(ok) {
        if served(&m) {
            return DefaultPick::of(m, Source::EndpointDefault, false);
        }
        not_served = true;
    }
    // 2. The provider default (for `litellm` the same field).
    if let Some(m) = provider_default.filter(ok).filter(served) {
        return DefaultPick::of(m, Source::ProviderDefault, not_served);
    }
    // 3. The first allowed chat model of the key's listing, in the provider's order.
    if litellm && let Some(l) = listing {
        return match l.models.iter().find(|m| ok(m) && l.chat(m)) {
            Some(m) => DefaultPick::of(m.clone(), Source::KeyListing, not_served),
            None => DefaultPick { not_served, ..none },
        };
    }
    // 4. Listing unknown (or another provider): the allow-list, then the static list.
    if let Some(m) = allowed.first() {
        return DefaultPick::of(m.clone(), Source::AllowList, not_served);
    }
    match ep.models.first() {
        Some(m) => DefaultPick::of(m.clone(), Source::StaticList, not_served),
        None => DefaultPick { not_served, ..none },
    }
}

/// What [`default_model`] found.
#[derive(Default)]
struct DefaultPick {
    pick: Option<(String, Source)>,
    /// The endpoint's default was skipped because the key's listing does not contain it.
    not_served: bool,
}

impl DefaultPick {
    fn of(model: String, source: Source, not_served: bool) -> Self {
        Self {
            pick: Some((model, source)),
            not_served,
        }
    }
}

// ---- (D-372) what a key serves: one read per (key, value version), cached like the model lists ----

type ListingKey = (Uuid, i32, String);
type ListingMap = HashMap<ListingKey, (Instant, Option<Arc<KeyListing>>)>;

/// A failed read is remembered briefly so an unreachable endpoint is not asked once per agent per poll; so
/// is a listing whose modes could not be read (D-474).
const LISTING_FAILED_TTL: Duration = Duration::from_secs(30);

fn listings() -> &'static Mutex<ListingMap> {
    static C: std::sync::OnceLock<Mutex<ListingMap>> = std::sync::OnceLock::new();
    C.get_or_init(|| Mutex::new(HashMap::new()))
}

fn listing_key(c: &LlmCandidate) -> ListingKey {
    (c.id, c.value_version, c.llm_endpoint_id.clone())
}

/// `Some(Some(l))` cached, `Some(None)` a recent failure, `None` unknown.
fn listing_cached(k: &ListingKey) -> Option<Option<Arc<KeyListing>>> {
    let mut m = listings().lock().unwrap_or_else(|p| p.into_inner());
    match m.get(k) {
        Some((at, v)) => {
            // (FIX-231, D-474) A listing without modes is kept only as long as a failed read: a pick from
            // it may be a non-chat model, so the next readiness asks again soon.
            let ttl = if v.as_ref().is_some_and(|l| l.modes.is_some()) {
                crate::domains::secrets::service::MODEL_CACHE_TTL
            } else {
                LISTING_FAILED_TTL
            };
            if at.elapsed() < ttl {
                return Some(v.clone());
            }
            m.remove(k);
            None
        }
        None => None,
    }
}

fn listing_put(k: ListingKey, v: Option<Arc<KeyListing>>) {
    let mut m = listings().lock().unwrap_or_else(|p| p.into_inner());
    if m.len() > 1_000 {
        m.retain(|_, (at, _)| at.elapsed() < crate::domains::secrets::service::MODEL_CACHE_TTL);
    }
    m.insert(k, (Instant::now(), v));
}

/// (C-1210) How long a key's failed read for the grouped listing is remembered. A read that worked is
/// cached by `secrets::service::models` for the model cache's time; without this a key that fails would be
/// read from its provider again on every page view.
const GROUP_FAILED_TTL: Duration = Duration::from_secs(60);

type GroupFailures = HashMap<ListingKey, (Instant, &'static str)>;

fn group_failures() -> &'static Mutex<GroupFailures> {
    static C: std::sync::OnceLock<Mutex<GroupFailures>> = std::sync::OnceLock::new();
    C.get_or_init(Default::default)
}

/// One key's models for the grouped listing (C-1210): its allowed models with their names, or the
/// group's error code. A new key value is a new entry.
pub async fn group_listing(
    state: &AppState,
    key: &LlmCandidate,
) -> Result<crate::domains::secrets::dto::Models, &'static str> {
    let cached = listing_key(key);
    if let Some((at, code)) = group_failures()
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .get(&cached)
        && at.elapsed() < GROUP_FAILED_TTL
    {
        return Err(code);
    }
    let read = async {
        let row = aurora_db::repo::secrets::get(&state.pool, key.id)
            .await?
            .ok_or_else(|| ApiError::not_found("Key not found."))?;
        crate::domains::secrets::service::models(state, &row).await
    }
    .await;
    read.map_err(|e| {
        tracing::warn!(error = %e.code(), "model listing failed");
        let code = if e.code() == "llm_key_invalid" {
            "llm_key_invalid"
        } else {
            "llm_endpoint_unreachable"
        };
        let mut failures = group_failures().lock().unwrap_or_else(|p| p.into_inner());
        if failures.len() > 1_000 {
            failures.retain(|_, (at, _)| at.elapsed() < GROUP_FAILED_TTL);
        }
        failures.insert(cached, (Instant::now(), code));
        code
    })
}

/// (P5-REFINE-20) Drop what is remembered about what a key serves, a failed read included: the
/// background re-check of a key saved while its endpoint was down just reached the endpoint, so
/// the next readiness (and Try it on the setup checklist) reads the listing again instead of
/// waiting out `LISTING_FAILED_TTL`.
pub fn forget_listing(secret: Uuid) {
    listings()
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .retain(|(id, _, _), _| *id != secret);
    group_failures()
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .retain(|(id, _, _), _| *id != secret);
}

/// What the key serves: from the cache; with `fetch`, read from the endpoint with the key (on a miss) and
/// cached. Never called with a transaction open when `fetch` is set (D-372); `None` = unknown.
async fn key_listing(state: &AppState, c: &LlmCandidate, fetch: bool) -> Option<Arc<KeyListing>> {
    let k = listing_key(c);
    if let Some(hit) = listing_cached(&k) {
        return hit;
    }
    if !fetch {
        return None;
    }
    let read = async {
        let row = aurora_db::repo::secrets::get(&state.pool, c.id)
            .await
            .ok()??;
        crate::domains::secrets::service::fetch_listing(state, &row)
            .await
            .ok()
    }
    .await
    .map(|(models, modes)| {
        // (D-474) Only LiteLLM has modes to wait for: another provider's listing without them is
        // complete, and is kept for the full cache time.
        let modes = modes.or_else(|| (c.llm_provider != "litellm").then(HashMap::new));
        Arc::new(KeyListing { models, modes })
    });
    listing_put(k, read.clone());
    read
}

/// (P5-APIGAP-3, C-1048) The model an agent gets on this key with no override (D-372's rule, over this key's own
/// listing for `litellm`): `None` when the key is not active, its endpoint or provider is gone, or nothing
/// resolves. Reads the listing from the cache or, on a miss, from the endpoint.
pub async fn key_default_model(
    state: &AppState,
    llm: &ProviderRegistry,
    eff: &EffectiveGovernance,
    s: &aurora_db::repo::secrets::SecretRow,
) -> Option<String> {
    if s.status != "active" {
        return None;
    }
    let ep = llm.endpoint(s.llm_endpoint_id.as_deref()?)?;
    let cand = LlmCandidate {
        id: s.id,
        name: s.name.clone(),
        status: s.status.clone(),
        workspace_id: s.workspace_id,
        llm_provider: s.llm_provider.clone().unwrap_or_default(),
        llm_endpoint_id: ep.id.clone(),
        llm_auth_mode: s.llm_auth_mode.clone(),
        origin: s.origin.clone(),
        value_version: s.value_version,
    };
    // (P5-REFINE-20 batch 6) A list never waits for an endpoint: the cache only. A miss goes to a background read that
    // warms the cache for the next list (an unreachable endpoint made `GET …/accounts` take 10 s per key).
    let listing = if ep.provider == "litellm" {
        let k = listing_key(&cand);
        match listing_cached(&k) {
            Some(hit) => hit,
            None => {
                warm_listing(state, cand);
                None
            }
        }
    } else {
        None
    };
    default_model(llm, eff, ep, listing.as_deref())
        .pick
        .map(|(m, _)| m)
}

/// The keys whose listing is being read in the background on this replica (one read per key).
fn warming() -> &'static Mutex<std::collections::HashSet<Uuid>> {
    static W: std::sync::OnceLock<Mutex<std::collections::HashSet<Uuid>>> =
        std::sync::OnceLock::new();
    W.get_or_init(Default::default)
}

/// Read what a key serves in the background and cache it (a failed read too, for `LISTING_FAILED_TTL`), so a request that
/// found the cache empty answers at once and the next one finds it filled.
fn warm_listing(state: &AppState, cand: LlmCandidate) {
    if !warming()
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .insert(cand.id)
    {
        return;
    }
    let state = state.clone();
    tokio::spawn(async move {
        let _ = key_listing(&state, &cand, true).await;
        warming()
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .remove(&cand.id);
    });
}

/// The one readiness function (D-136, `08 §Model readiness`): every granted key's `usable`
/// or first failing reason, plus the default selection with its source. Keeps the selection
/// semantics: the override first, never re-pointed, dropped when no longer usable.
///
/// (D-372) For `litellm` this reads what the endpoint's gateway key serves, from the cache or, in this
/// variant, from the endpoint. Use [`readiness_cached`] while a database transaction is open: it never
/// makes a network call.
pub async fn readiness<'a>(
    state: &AppState,
    llm: &'a ProviderRegistry,
    conn: &mut PgConnection,
    agent: Uuid,
    org: Uuid,
    workspace: Uuid,
    harness: &str,
) -> Result<Readiness<'a>, ApiError> {
    let prefs = Prefs::load(conn, agent).await?;
    readiness_with(
        state, llm, conn, agent, org, workspace, harness, prefs, true, true,
    )
    .await
}

/// [`readiness`] that reads the key listings from the cache only (a miss is "listing unknown"), for callers
/// that hold a transaction. The dispatcher's poll warms the cache before it opens its transaction.
pub async fn readiness_cached<'a>(
    state: &AppState,
    llm: &'a ProviderRegistry,
    conn: &mut PgConnection,
    agent: Uuid,
    org: Uuid,
    workspace: Uuid,
    harness: &str,
) -> Result<Readiness<'a>, ApiError> {
    let prefs = Prefs::load(conn, agent).await?;
    readiness_with(
        state, llm, conn, agent, org, workspace, harness, prefs, false, true,
    )
    .await
}

/// [`readiness_cached`] for one turn on `path`: a key reached only through translation can be its
/// default only where the turn can be translated (C-1214). The sizes are resolved as ever;
/// [`turn_roles`] leaves out what the path cannot reach.
#[allow(clippy::too_many_arguments)]
pub async fn readiness_for_turn<'a>(
    state: &AppState,
    llm: &'a ProviderRegistry,
    conn: &mut PgConnection,
    agent: Uuid,
    org: Uuid,
    workspace: Uuid,
    harness: &str,
    path: TurnPath,
) -> Result<Readiness<'a>, ApiError> {
    let prefs = Prefs::load(conn, agent).await?;
    let translates = path.translates();
    readiness_with(
        state, llm, conn, agent, org, workspace, harness, prefs, false, translates,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn readiness_with<'a>(
    state: &AppState,
    llm: &'a ProviderRegistry,
    conn: &mut PgConnection,
    agent: Uuid,
    org: Uuid,
    workspace: Uuid,
    harness: &str,
    prefs: Prefs,
    fetch: bool,
    translate_default: bool,
) -> Result<Readiness<'a>, ApiError> {
    let eff = gov::effective_for(state, org).await?;
    let cands = hosted::granted_llm_secrets(conn, agent, org, workspace).await?;
    let Prefs {
        provider: prov,
        endpoint_id: epid,
        model_id: mid,
        effort,
        roles: agent_roles,
        subagent_model,
    } = prefs;
    let effort = effort.unwrap_or_else(|| "medium".to_owned());
    let mut keys = keys_of(state, llm, &eff, harness, cands);
    // (D-372 step 0) The key the gateway injects is the first usable one of its endpoint: read what it serves.
    let mut seen: Vec<&str> = Vec::new();
    let mut first_of_endpoint = vec![false; keys.len()];
    for (i, k) in keys.iter().enumerate() {
        if let (None, Some(ep)) = (k.reason, k.ep)
            && !seen.contains(&ep.id.as_str())
        {
            seen.push(ep.id.as_str());
            first_of_endpoint[i] = true;
        }
    }
    for (i, k) in keys.iter_mut().enumerate() {
        if first_of_endpoint[i] && k.ep.is_some_and(|ep| ep.provider == "litellm") {
            k.listing = key_listing(state, &k.secret, fetch).await;
        }
    }
    let mut override_dropped = None;
    let mut override_not_served = false;
    let mut default = None;
    let mut default_not_served = false;
    // (C-1214) Whether a key can be this selection's default.
    let can_default =
        |k: &KeyState<'_>| k.reason.is_none() && (translate_default || k.upstream.is_none());
    let cannot_translate = !translate_default && keys.iter().any(|k| k.upstream.is_some());
    if let (Some(p), Some(e), Some(m)) = (prov, epid, mid) {
        // An explicit model is stamped with provider + endpoint; never re-pointed.
        let hit = keys
            .iter()
            .position(|k| can_default(k) && k.ep.is_some_and(|ep| ep.provider == p && ep.id == e));
        match hit {
            Some(i) if model_ok(&eff, &e, &m) => {
                // (D-372) Warned when the key's known listing lacks it; the override is still used.
                override_not_served = keys[i].listing.as_ref().is_some_and(|l| !l.serves(&m));
                default = Some(Resolved {
                    key: i,
                    model: m,
                    source: Source::Override,
                });
            }
            _ => override_dropped = Some(m),
        }
    }
    if default.is_none() {
        for (i, k) in keys.iter().enumerate() {
            let (None, Some(ep)) = (k.reason, k.ep) else {
                continue;
            };
            if !first_of_endpoint[i] || !can_default(k) {
                continue;
            }
            let found = default_model(llm, &eff, ep, k.listing.as_deref());
            if let Some((model, source)) = found.pick {
                default_not_served = found.not_served;
                default = Some(Resolved {
                    key: i,
                    model,
                    source,
                });
                break;
            }
            default_not_served |= found.not_served;
        }
    }
    // (P6-MIX-1) A size on a key other than the default one: read what that key and the default key serve
    // (the route's table, the prefixes' collision check, `role_not_served`).
    let mut listings: HashMap<Uuid, Arc<KeyListing>> = HashMap::new();
    if let Some(d) = &default {
        let others: Vec<usize> = stored_levels(agent_roles.as_ref())
            .into_iter()
            .filter_map(|(_, secret, _)| keys.iter().position(|k| k.secret.id == secret))
            .filter(|i| *i != d.key && keys[*i].reason.is_none())
            .collect();
        if !others.is_empty() {
            for i in others.into_iter().chain([d.key]) {
                let secret = &keys[i].secret;
                if !listings.contains_key(&secret.id)
                    && let Some(l) = key_listing(state, secret, fetch).await
                {
                    listings.insert(secret.id, l);
                }
            }
        }
    }
    // (P5-MODELS-1) Roles of the default selection: the same function serves the dispatcher and the report.
    let roles = default.as_ref().and_then(|d| {
        resolve_roles(&ResolveInput {
            eff: &eff,
            llm,
            keys: &keys,
            default: (d.key, keys.get(d.key)?.dialect?),
            default_model: &d.model,
            harness,
            agent_roles: agent_roles.as_ref(),
            subagent_model: &subagent_model,
            listings: &listings,
        })
    });
    Ok(Readiness {
        keys,
        default,
        cannot_translate,
        override_dropped,
        effort,
        roles,
        default_not_served,
        override_not_served,
        listings,
        agent_roles,
    })
}

/// (C-1210) The default key's listing, for the prefixes of the grouped listing: the next turn with a size
/// on another key reads it too.
pub async fn read_default_listing(state: &AppState, r: &mut Readiness<'_>) {
    let Some(secret) = r
        .default
        .as_ref()
        .and_then(|d| r.keys.get(d.key))
        .map(|k| k.secret.clone())
    else {
        return;
    };
    if !r.listings.contains_key(&secret.id)
        && let Some(l) = key_listing(state, &secret, true).await
    {
        r.listings.insert(secret.id, l);
    }
}

/// What selection reads about the agent; a save passes what its PATCH would store.
struct Prefs {
    provider: Option<String>,
    endpoint_id: Option<String>,
    model_id: Option<String>,
    effort: Option<String>,
    roles: Option<Value>,
    subagent_model: String,
}

impl Prefs {
    async fn load(conn: &mut PgConnection, agent: Uuid) -> Result<Self, ApiError> {
        let (provider, endpoint_id, model_id, effort) = hosted::model_prefs(conn, agent).await?;
        let (roles, subagent_model) = hosted::model_role_prefs(conn, agent).await?;
        Ok(Self {
            provider,
            endpoint_id,
            model_id,
            effort,
            roles,
            subagent_model,
        })
    }
}

impl Readiness<'_> {
    /// (D-372) Why no model resolves (call only when [`Self::default`] is `None` and a key is usable): the
    /// listing could not be read, or the key serves no allowed chat model.
    pub fn no_default_message(&self) -> String {
        let first = self
            .keys
            .iter()
            .find(|k| k.reason.is_none() && k.ep.is_some_and(|e| e.provider == "litellm"));
        match first {
            Some(k) if k.listing.is_none() => NO_DEFAULT_MODEL_LISTING_FAILED_MSG.to_owned(),
            Some(_) => NO_DEFAULT_MODEL_NONE_SERVED_MSG.to_owned(),
            None => NO_DEFAULT_MODEL_MSG.to_owned(),
        }
    }
}

/// (D-372) Reads what each usable `litellm` key of the agents with queued hosted turns serves into the
/// cache, **before** the dispatcher's poll opens its transaction (no database transaction spans the network
/// call). One read per (key, value version) per cache lifetime, however many agents share the key.
pub async fn prewarm_queued(state: &AppState, pages: usize, page: i64) -> Result<(), ApiError> {
    let mut conn = state
        .pool
        .acquire()
        .await
        .map_err(aurora_db::DbError::from)?;
    let mut cursor = None;
    let mut agents: Vec<Uuid> = Vec::new();
    for _ in 0..pages {
        let batch = hosted::queued_hosted_agents(&mut conn, cursor, page).await?;
        let Some(last) = batch.last().copied() else {
            break;
        };
        cursor = Some((last.1, last.0));
        agents.extend(batch.iter().map(|p| p.0));
        if (batch.len() as i64) < page {
            break;
        }
    }
    let llm = state.llm();
    for agent in agents {
        let Some(a) = aurora_db::repo::agents::get(&mut *conn, agent).await? else {
            continue;
        };
        let harness = a
            .harness
            .clone()
            .unwrap_or_else(|| state.ops().hosted.default_harness.clone());
        // A failure here is the same failure the dispatcher's own pass reports; it must not stop the poll.
        if let Err(e) = readiness(
            state,
            &llm,
            &mut conn,
            agent,
            a.org_id,
            a.workspace_id,
            &harness,
        )
        .await
        {
            tracing::warn!(%agent, error = %e.code(), "model listing prewarm skipped");
        }
    }
    Ok(())
}

fn choice(
    llm: &ProviderRegistry,
    ep: &Endpoint,
    // The harness's format, and the endpoint's when it is another one (C-1214).
    (dialect, upstream): (Dialect, Option<Dialect>),
    key: &LlmCandidate,
    model: String,
    effort: &str,
    turn: TurnRoles,
) -> ModelChoice {
    // The address and the placeholders are the endpoint's, in the format it is sent.
    let sent_in = upstream.unwrap_or(dialect);
    let (base_url, client_env) = endpoint_access(llm, ep, sent_in, &auth_mode(key));
    ModelChoice {
        // (C-877) Roles travel only to a harness that maps them (`turn_roles`), and only the resolved ones.
        roles: (!turn.ids.is_empty()).then_some(turn.ids),
        subagent_role: turn.subagent_role.map(str::to_owned),
        model_meta: (!turn.model_meta.is_empty()).then_some(turn.model_meta),
        provider: ep.provider.clone(),
        endpoint_id: ep.id.clone(),
        base_url,
        dialect: dialect.as_str().to_owned(),
        model,
        effort: effort.to_owned(),
        client_env,
        routes: (!turn.routes.is_empty()).then_some(turn.routes),
        default_secret_id: turn.routed.then_some(key.id),
        upstream_dialect: upstream.map(|d| d.as_str().to_owned()),
    }
}

/// The notice about a size the turn does not use: it names the size, the model and the key.
async fn size_notice(
    conn: &mut PgConnection,
    org: Uuid,
    workspace: Uuid,
    d: &Dropped,
) -> Result<String, ApiError> {
    let size = ROLES
        .iter()
        .position(|r| *r == d.size)
        .map_or(d.size, |i| SIZE_NAMES[i]);
    let from = match hosted::llm_key_name(conn, d.secret_id, org, workspace).await? {
        Some(name) => format!("from {name}"),
        None => "from a key that is gone".to_owned(),
    };
    Ok(format!(
        "{size} ({} {from}) is no longer usable and was removed.",
        d.model
    ))
}

/// Pick the model for an agent's next turn.
pub async fn select(
    state: &AppState,
    conn: &mut PgConnection,
    agent: Uuid,
    org: Uuid,
    workspace: Uuid,
    harness: &str,
    path: TurnPath,
) -> Result<Selection, ApiError> {
    // The scripted `fake` harness talks to no LLM: no key, no model (12 §Adapter fake).
    if harness == "fake" && state.ops().hosted.allow_fake_harness {
        return Ok(Selection::Chosen {
            choice: ModelChoice {
                provider: "fake".into(),
                endpoint_id: "fake".into(),
                base_url: String::new(),
                dialect: Dialect::AnthropicMessages.as_str().into(),
                model: "fake".into(),
                effort: "medium".into(),
                client_env: vec![],
                roles: None,
                subagent_role: None,
                model_meta: None,
                routes: None,
                default_secret_id: None,
                upstream_dialect: None,
            },
            notices: vec![],
            stored_roles: None,
            key_id: None,
        });
    }
    let llm = state.llm();
    // (D-372) `conn` may be the poll's transaction: the listings come from the cache the poll warmed first.
    let r = readiness_for_turn(state, &llm, conn, agent, org, workspace, harness, path).await?;
    let any_for_turn = r
        .keys
        .iter()
        .any(|k| k.reason.is_none() && (path.translates() || k.upstream.is_none()));
    if !any_for_turn {
        return Ok(Selection::NoKey {
            message: r.no_key_message(),
        });
    }
    let Some(d) = &r.default else {
        return Ok(Selection::NoDefaultModel {
            message: r.no_default_message(),
        });
    };
    let k = &r.keys[d.key];
    let (Some(ep), Some(dialect)) = (k.ep, k.dialect) else {
        return Ok(Selection::NoDefaultModel {
            message: r.no_default_message(),
        });
    };
    let mut notices = Vec::new();
    if let Some(m) = &r.override_dropped {
        notices.push(format!(
            "The model override `{m}` is no longer usable (key, endpoint or model not permitted); \
             the default model is used instead."
        ));
    }
    for dropped in r.roles.iter().flat_map(|rr| &rr.dropped) {
        notices.push(size_notice(conn, org, workspace, dropped).await?);
    }
    let eff = gov::effective_for(state, org).await?;
    let turn = turn_roles(&llm, &eff, &r, harness, path);
    // (C-1208, C-1214) A computer on an older image: the sizes it cannot reach wait for a restart, and
    // stay set. (The terminal says nothing.)
    if path != TurnPath::Terminal && !turn.waiting.is_empty() {
        let name = aurora_db::repo::agents::get(&mut *conn, agent)
            .await?
            .map_or_else(|| "the agent".to_owned(), |a| a.name);
        for w in &turn.waiting {
            notices.push(format!(
                "{} ({} from {}) is used once {name}'s computer restarts.",
                SIZE_NAMES[w.size], w.model, w.key_name
            ));
        }
    }
    Ok(Selection::Chosen {
        choice: choice(
            &llm,
            ep,
            (dialect, k.upstream),
            &k.secret,
            d.model.clone(),
            &r.effort,
            turn,
        ),
        notices,
        stored_roles: r.roles.as_ref().and_then(|rr| rr.stored_after_drop.clone()),
        key_id: Some(k.secret.id),
    })
}

/// (P5-MODELS-2, D-304) What the dispatcher chose for a turn, stored with it (`turns.model_basis`): the
/// trust rule at turn end reads the default and the roles from here, never from the harness.
pub fn basis_of(c: &ModelChoice, key_id: Option<Uuid>) -> Value {
    let mut b = serde_json::json!({
        "provider": c.provider, "endpoint_id": c.endpoint_id, "model": c.model,
    });
    // (C-1100) Which key the turn ran on; `finish_turn` turns it into the class `turn.finished.ai_key`.
    if let Some(k) = key_id {
        b["key_id"] = serde_json::json!(k);
    }
    // (C-1208) The ids as the harness is given them, and the routes usage is mapped through (C-1211).
    if let Some(r) = &c.roles {
        b["roles"] = serde_json::json!(r.set().map(|(_, m)| m).collect::<Vec<_>>());
    }
    b["routes"] = c
        .routes
        .iter()
        .flatten()
        .map(|r| {
            serde_json::json!({
                "prefix": r.prefix, "secret_id": r.secret_id,
                "endpoint_id": r.endpoint_id, "provider": r.provider,
            })
        })
        .collect();
    b["routed"] = c.default_secret_id.is_some().into();
    b
}

/// Token counters of one `by_model` entry: input, output, cache read, cache write.
type Counts = [i64; 4];

fn counts_of(e: &Value) -> Counts {
    let n = |k: &str| e.get(k).and_then(Value::as_i64).unwrap_or(0).max(0);
    [
        n("input_tokens"),
        n("output_tokens"),
        n("cache_read_tokens"),
        n("cache_write_tokens"),
    ]
}

/// Where a kept usage entry ran: the turn's own key, or a route's.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Ran {
    provider: String,
    endpoint_id: String,
    model: String,
    /// The route's key; `None` for the turn's own.
    secret_id: Option<String>,
}

impl Ran {
    /// Entries of one key, endpoint and model are one entry. Two keys of one endpoint stay apart, so a
    /// view can name each (the ledger has no key and sums them).
    fn same_place(&self, other: &Ran) -> bool {
        self == other
    }
}

/// (D-304, C-879, C-1211, `08` *Error classification and usage*) The usage the API stores for a turn: the
/// harness's claim, reduced by the trust rule. Where an entry ran comes from the turn's basis, never from
/// the claim: an id `<prefix>:<model>` of one of the basis's routes ran on that route's key, anything else on
/// the default key. An entry is kept when its model is the default, a resolved size, or accepted by
/// `allowed(endpoint_id, model)` (that key's endpoint's effective allow-list at turn end; any pattern-valid id
/// when none applies). Every other entry, and every entry past `USAGE_BY_MODEL_MAX`, is folded into the default
/// model's entry and sets `unverified_models`. Models are stored as real ids. The totals are the sum of the
/// kept entries. A claim with no breakdown becomes one entry for the default.
pub fn fold_usage(basis: &Value, claim: &Value, allowed: impl Fn(&str, &str) -> bool) -> Value {
    let text = |k: &str| basis.get(k).and_then(Value::as_str).unwrap_or_default();
    let default = text("model").to_owned();
    let default_ran = Ran {
        provider: text("provider").to_owned(),
        endpoint_id: text("endpoint_id").to_owned(),
        model: default.clone(),
        secret_id: None,
    };
    let roles: Vec<&str> = basis
        .get("roles")
        .and_then(Value::as_array)
        .map(|a| a.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();
    // (prefix, secret id, endpoint id, provider), the longest prefix first.
    let mut routes: Vec<[&str; 4]> = basis
        .get("routes")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|r| {
            let f = |k: &str| r.get(k).and_then(Value::as_str);
            Some([
                f("prefix")?,
                f("secret_id")?,
                f("endpoint_id")?,
                f("provider")?,
            ])
        })
        .collect();
    routes.sort_by_key(|r| std::cmp::Reverse(r[0].len()));
    // Where a claimed id ran, `None` when the turn could not have used it.
    let map = |id: &str| -> Option<Ran> {
        if id == default {
            return Some(default_ran.clone());
        }
        let route = routes.iter().find_map(|r| {
            let rest = id.strip_prefix(r[0])?.strip_prefix(':')?;
            Some((r, rest))
        });
        let (ran, ok) = match route {
            Some(([_, secret, endpoint, provider], rest)) => {
                let ran = Ran {
                    provider: (*provider).to_owned(),
                    endpoint_id: (*endpoint).to_owned(),
                    model: rest.to_owned(),
                    secret_id: Some((*secret).to_owned()),
                };
                let ok = aurora_core::model_id::validate_model_id(rest)
                    && (roles.contains(&id) || allowed(endpoint, rest));
                (ran, ok)
            }
            None => {
                let ran = Ran {
                    model: id.to_owned(),
                    ..default_ran.clone()
                };
                let ok = roles.contains(&id)
                    || (aurora_core::model_id::validate_model_id(id)
                        && allowed(&default_ran.endpoint_id, id));
                (ran, ok)
            }
        };
        ok.then_some(ran)
    };
    let claimed: Vec<(String, Counts)> = match claim
        .get("by_model")
        .and_then(Value::as_array)
        .filter(|a| !a.is_empty())
    {
        Some(a) => a
            .iter()
            .map(|e| {
                let m = e.get("model").and_then(Value::as_str).unwrap_or_default();
                (m.to_owned(), counts_of(e))
            })
            .collect(),
        None => vec![(default.clone(), counts_of(claim))],
    };
    let add = |into: &mut Counts, c: Counts| {
        for (t, d) in into.iter_mut().zip(c) {
            *t = t.saturating_add(d);
        }
    };
    let (mut kept, mut folded): (Vec<(Ran, Counts)>, Counts) = (Vec::new(), [0; 4]);
    let mut unverified = false;
    for (m, c) in claimed {
        let Some(ran) = map(&m) else {
            add(&mut folded, c);
            unverified = true;
            continue;
        };
        if let Some((_, k)) = kept.iter_mut().find(|(k, _)| k.same_place(&ran)) {
            add(k, c);
        } else if ran.same_place(&default_ran) {
            kept.insert(0, (ran, c)); // the default is first, so the limit never drops it
        } else {
            kept.push((ran, c));
        }
    }
    // The limit counts the default's entry, which exists whenever something was folded.
    let room = aurora_core::limits::USAGE_BY_MODEL_MAX
        - usize::from(!kept.iter().any(|(k, _)| k.same_place(&default_ran)));
    while kept.len() > room {
        if let Some((_, c)) = kept.pop() {
            add(&mut folded, c);
            unverified = true;
        }
    }
    if unverified {
        match kept.iter_mut().find(|(k, _)| k.same_place(&default_ran)) {
            Some((_, c)) => add(c, folded),
            None => kept.insert(0, (default_ran.clone(), folded)),
        }
    }
    let mut total = [0_i64; 4];
    for (_, c) in &kept {
        add(&mut total, *c);
    }
    let entries: Vec<Value> = kept
        .iter()
        .map(|(ran, c)| {
            let mut e = serde_json::json!({
                "model": ran.model, "input_tokens": c[0], "output_tokens": c[1],
                "cache_read_tokens": c[2], "cache_write_tokens": c[3],
            });
            if let Some(secret) = &ran.secret_id {
                e["secret_id"] = secret.clone().into();
            }
            if (&ran.provider, &ran.endpoint_id)
                != (&default_ran.provider, &default_ran.endpoint_id)
            {
                e["provider"] = ran.provider.clone().into();
                e["endpoint_id"] = ran.endpoint_id.clone().into();
            }
            e
        })
        .collect();
    let mut out = serde_json::json!({
        "input_tokens": total[0], "output_tokens": total[1],
        "cache_read_tokens": total[2], "cache_write_tokens": total[3],
        "provider": text("provider"), "endpoint_id": text("endpoint_id"), "model": default,
        "by_model": entries,
    });
    if let Some(r) = claim.get("reasoning_tokens").and_then(Value::as_i64) {
        out["reasoning_tokens"] = r.max(0).into();
    }
    if unverified {
        out["unverified_models"] = true.into();
    }
    out
}

/// (FIX-392) The most one claimed token count is stored as: far above what a turn can use within
/// its time limit, and millions of such claims still fit the usage ledger's `bigint`.
const CLAIMED_TOKENS_MAX: u64 = 1_000_000_000_000;

/// The claim with every token count between 0 and [`CLAIMED_TOKENS_MAX`]: a sandbox's word.
fn bounded_claim(claim: &Value) -> Value {
    fn bound(entry: &mut Value) {
        for key in [
            "input_tokens",
            "output_tokens",
            "cache_read_tokens",
            "cache_write_tokens",
            "reasoning_tokens",
        ] {
            let Some(count) = entry.get_mut(key) else {
                continue;
            };
            let Value::Number(n) = count else {
                continue;
            };
            // Negative, fractional and beyond-`u64` numbers come through `f64`, which saturates.
            let whole = n
                .as_u64()
                .unwrap_or_else(|| n.as_f64().unwrap_or(0.0) as u64);
            *count = whole.min(CLAIMED_TOKENS_MAX).into();
        }
    }
    let mut out = claim.clone();
    bound(&mut out);
    if let Some(entries) = out.get_mut("by_model").and_then(Value::as_array_mut) {
        entries.iter_mut().for_each(bound);
    }
    out
}

/// The usage to store at turn end (see [`fold_usage`]): the turn's basis and the effective allow-list now.
/// A turn without a recorded basis keeps its totals and loses the breakdown it cannot verify.
pub async fn usage_for_turn(
    state: &AppState,
    conn: &mut PgConnection,
    turn: Uuid,
    claim: &Value,
) -> Result<Value, ApiError> {
    let mut claim = bounded_claim(claim);
    let Some((org, Some(basis))) = hosted::model_basis(conn, turn).await? else {
        if let Some(o) = claim.as_object_mut() {
            o.remove("by_model");
        }
        return Ok(claim);
    };
    let eff = gov::effective_for(state, org).await?;
    Ok(fold_usage(&basis, &claim, |ep, m| model_ok(&eff, ep, m)))
}
