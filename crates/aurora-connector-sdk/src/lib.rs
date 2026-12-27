//! aurora-connector-sdk: the connector/1 contract client (`docs/13 §4`), the
//! register / config / ops loops with backoff and lease handling, event
//! batching with ack-after-accept, and the [`Connector`] trait (`docs/13 §8`).
#![forbid(unsafe_code)]

pub mod cache;
mod client;
mod connector;
pub mod integrations;
pub mod net;
pub mod poll;
mod runtime;
pub mod secret;
mod sink;
pub mod unsaved;

pub use client::{ClientError, ConfigPoll, CoreClient, RetryPolicy};
pub use connector::{Connector, ConnectorError, IntegrationHandle};
pub use runtime::{RuntimeConfig, RuntimeError, execute_one, run};
pub use sink::{EventAck, EventSink, SinkClosed, spawn_event_poster};

pub use aurora_protocol::connector as wire;
