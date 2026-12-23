//! aurora-supervisor: Aurora's only program inside a hosted sandbox (`docs/12-supervisor-harness.md`).
//!
//! Modules: [`inbox`] (inbound attachments), [`outbound`] (`send_file`), [`tools`] (tools socket), [`mcp_bridge`], [`process`] (process manager), [`boot`] (boot document, non-dumpable, files), [`channel`] (W6 client with
//! sequenced/acked frames and reconnect), [`proxy`] (loopback credential-adding forwarders),
//! [`streams`] (preview byte streams, `16 §W18`), [`harness`] (vendor-neutral adapter traits), [`fake`] (scripted adapter), [`supervisor`]
//! (turn execution), [`logging`].
#![forbid(unsafe_code)]

pub mod adapters;
pub mod agent_cli;
pub mod boot;
pub mod channel;
pub mod detail;
pub mod exec;
pub mod fake;
pub mod harness;
pub mod harness_env;
pub mod harvest;
pub mod home;
pub mod home_usage;
pub mod inbox;
pub mod instructions;
pub mod links;
pub mod logging;
pub mod mcp_bridge;
mod nofollow;
pub mod outbound;
pub mod pg;
pub mod pgrelay;
pub mod ports;
pub mod proc_ancestry;
pub mod process;
pub mod proxy;
pub mod pty;
pub mod pty_exec;
pub mod router;
pub mod servers;
pub mod spawn;
pub mod streams;
pub mod supervisor;
pub mod tool_cache;
pub mod tools;
