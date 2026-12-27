//! HTTP foundation shared by every domain module (BE-010).

pub mod apilimit;
pub mod auth;
pub mod client_ip;
pub mod counters;
pub mod csrf;
pub mod error;
pub mod json;
pub mod machine;
pub mod pagination;
pub mod ratelimit;
pub mod trace_trust;
pub mod who_can;
