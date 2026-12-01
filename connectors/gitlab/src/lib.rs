//! GitLab connector (connector contract v1, docs/26).
#![forbid(unsafe_code)]

pub mod api;
pub mod connector;
pub mod doorbell;
pub mod graphql;
pub mod history;
pub mod inbound;
pub mod integ;
pub mod managed;
pub mod notes;
pub mod ops;
pub mod place;
pub mod poll;
pub mod refs;
pub mod render;
pub mod rotation;
pub mod todos;
pub mod unsaved;
