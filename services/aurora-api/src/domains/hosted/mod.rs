//! Hosted-agent engine pieces (BE-052): model selection, context credentials, turn lifecycle
//! helpers, home-sync rendering, the due-work arms 4-8, supervisor report handlers, and the
//! sandbox/restart/models routes (contract M4).
pub mod answer;
pub mod computers;
pub mod dispatch;
pub mod dto;
pub mod home;
pub mod home_retention;
pub mod lifecycle;
pub mod model;
pub mod readiness;
pub mod reports;
mod routes;
pub mod warm;
pub mod watches;

pub use routes::router;
