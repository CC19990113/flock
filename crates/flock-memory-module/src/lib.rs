//! Standalone Flock Memory v2 module (`flock-memory`).
//!
//! Provides both a standalone CLI for managing the Markdown Vault
//! (`global/`, `shared/`, `workspaces/<name>/`, `agents/<name>/`) and a
//! loopback-only HTTP sidecar server exposing the exact Memory v2 REST API
//! contract with bearer authentication, ETag / `If-Match` optimistic
//! concurrency, Auto-Dream consolidation, startup context building, and
//! SessionGraph SQLite maintenance routes.

pub mod embed;
pub mod refiner;
pub mod semantic;
pub mod server;
pub mod vault;

/// Module version matching the workspace version freeze.
pub const MODULE_VERSION: &str = env!("CARGO_PKG_VERSION");

/// Logical module identifier reported by `/health`.
pub const MODULE_NAME: &str = "memory";
