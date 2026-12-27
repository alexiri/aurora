//! aurora-core: dependency-light foundation shared by every Aurora crate.
//!
//! See `docs/02-engineering-conventions.md` (coding rules, error envelope,
//! identifiers and tokens, untrusted text, limits registry).
#![forbid(unsafe_code)]

pub mod audit;
pub mod canonical_json;
pub mod cidr;
pub mod dash_paths;
pub mod error;
pub mod git_ref;
pub mod git_url;
pub mod ids;
pub mod limits;
pub mod llm_classify;
pub mod memory_index;
pub mod meta_paths;
pub mod model_id;
pub mod names;
pub mod pgservice;
pub mod ranges;
pub mod sanitize;
pub mod secret;
#[cfg(feature = "service")]
pub mod service;
pub mod skill_rules;
pub mod suggestion;
#[cfg(feature = "service")]
pub mod telemetry;
pub mod token;
pub mod yaml_guard;

pub use error::{ApiError, FieldError};
pub use secret::Secret;
pub use token::TokenPrefix;
