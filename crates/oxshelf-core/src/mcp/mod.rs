//! Persistence and policy primitives for the OAuth-backed MCP server.

pub mod attribution;
pub mod config;
pub(crate) mod schema;
pub mod store;

pub use attribution::{McpAttribution, McpClientVerdict, with_mcp_attribution};
pub use config::{McpConfig, SUPPORTED_SCOPES, urls};
pub use store::McpOAuthStore;
