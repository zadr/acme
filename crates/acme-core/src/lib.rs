//! Platform-independent core of `acme`.
//!
//! - `#![no_std]` and no `alloc`: the core never allocates. It reads borrowed
//!   input and writes output to a [`sink::Sink`] the caller provides.
//! - `#![forbid(unsafe_code)]`.
//! - It holds every piece of logic that makes a decision: parsing, permission
//!   policy, AGENTS.md handling, personas, and the MCP and ACP protocols.
//!   The `acme` binary only does I/O around it.
//!
//! Fixed limits (each is an explicit error when exceeded):
//! - JSON nesting: [`json::MAX_DEPTH`] levels.
//! - Path length: [`path::MAX_PATH`] bytes (macOS itself allows 1024).

#![no_std]
#![forbid(unsafe_code)]
#![deny(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::unreachable,
    clippy::todo
)]
#![cfg_attr(
    test,
    allow(clippy::unwrap_used, clippy::panic, clippy::indexing_slicing, unused_imports)
)]

#[cfg(test)]
extern crate std;

pub mod acp;
pub mod agents_md;
pub mod cli;
pub mod config;
pub mod json;
pub mod mcp;
pub mod models;
pub mod path;
pub mod persona;
pub mod policy;
pub mod prompt;
pub mod rpc;
pub mod shell;
pub mod sink;
pub mod text;
pub mod time;
pub mod tools;

pub const NAME: &str = "acme";
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
