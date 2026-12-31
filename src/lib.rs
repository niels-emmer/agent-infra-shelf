//! shelf — content-addressed blob store for agents.
//!
//! Stores bytes under their sha256 with metadata (content type, filename, labels, owner,
//! optional TTL) in SQLite and the bytes on disk. Serves downloads as attachments so
//! nothing ever renders from the store.

pub mod app;
pub mod config;
pub mod server;
pub mod store;
