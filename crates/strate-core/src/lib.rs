//! Core model for strate: discovery of Claude Code projects, sessions,
//! subagents and teams from a config dir, an incremental tail of their
//! transcripts, the live registry poll and optional hook receiver, the
//! SQLite store, cost and time accounting, cloud sessions from the
//! company's roster comment ([`cloud`]), and the ingest [`engine`] that
//! runs them all for a host.

pub mod charge;
pub mod cloud;
pub mod cost;
pub mod discovery;
pub mod engine;
pub mod github;
pub mod health;
mod history;
pub mod hooks;
mod proc;
pub mod registry;
pub mod store;
pub mod tail;
pub mod time;
