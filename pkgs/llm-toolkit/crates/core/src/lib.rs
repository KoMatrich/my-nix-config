//! Shared plumbing for the llm-toolkit modules.
//!
//! A *module* (the proxy, the OCR queue, ...) is a crate that exports two
//! things: a [`Module`] the daemon hosts, and a [`Panel`] the TUI draws from the
//! module's JSON snapshot. The daemon and the TUI only meet over the control
//! socket ([`proto`]), so watching costs nothing while nobody watches.

pub mod client;
pub mod daemon;
pub mod fmt;
pub mod http;
pub mod log;
pub mod module;
pub mod panel;
pub mod paths;
pub mod proto;

pub use module::{BoxFuture, Module, Shutdown};
pub use panel::{Panel, Summary};
