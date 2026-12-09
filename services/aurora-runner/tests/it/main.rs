//! Single integration-test binary for this crate (OPS-016): one link instead of one per file.
mod channel;
mod files_streams;
mod home_delete;
mod inbound;
mod k8s_mock;
mod keep_awake_heartbeat;
mod leg_limits;
mod podman;
mod preview_streams_flow;
mod reconcile_adopt;
mod runner;
mod ssh_streams;
mod stream_support;
mod streams;
mod terminal_streams;
