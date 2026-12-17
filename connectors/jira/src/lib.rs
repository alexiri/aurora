//! Jira Data Center connector (connector contract v1, docs/27).
#![forbid(unsafe_code)]

pub mod api;
pub mod connector;
pub mod doorbell;
pub mod history;
pub mod inbound;
pub mod integ;
pub mod ledger;
pub mod managed;
pub mod model;
pub mod ops;
pub mod place;
pub mod poll;
pub mod receipt;
pub mod refs;
pub mod render;
pub mod rotation;
pub mod unsaved;
pub mod wiki;
