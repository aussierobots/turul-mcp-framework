//! HTTP transport for [Model Context Protocol](https://modelcontextprotocol.io) servers:
//! Streamable HTTP routing, CORS, Origin checks and SSE streaming on top of hyper.
//!
//! Most users want [`turul-mcp-server`](https://docs.rs/turul-mcp-server), which
//! builds on this crate and adds tools, resources, prompts and macros. Use this
//! crate directly only to embed the HTTP transport around your own JSON-RPC
//! handlers.
//!
//! # Example
//!
//! ```toml
//! [dependencies]
//! turul-http-mcp-server = "0.4"
//! turul-mcp-protocol = "0.4"
//! turul-rpc = "0.2"
//! async-trait = "0.1"
//! serde_json = "1"
//! tokio = { version = "1", features = ["full"] }
//! ```
//!
#![cfg_attr(feature = "protocol-2026-07-28", doc = include_str!("example_2026.md"))]
#![cfg_attr(feature = "protocol-2025-11-25", doc = include_str!("example_2025.md"))]
//!
//! The endpoint is `http://127.0.0.1:8000/mcp`; change it with
//! [`HttpMcpServerBuilder::mcp_path`].
//!
//! # Features
//!
//! | Feature | Default | Enables |
//! |---|---|---|
//! | `sse` | yes | Server-sent event streams |
//! | `protocol-2026-07-28` | yes | MCP 2026-07-28 (stateless core) |
//! | `protocol-2025-11-25` | no | MCP 2025-11-25 sessions; use `--no-default-features --features sse,protocol-2025-11-25` |
//!
//! # Where next
//!
//! - [`HttpMcpServerBuilder`] for every transport option
//! - [`StreamableHttpHandler`] to mount the transport in your own hyper service
//! - [`turul-mcp-server`](https://docs.rs/turul-mcp-server) for the full server
//! - [Examples](https://github.com/aussierobots/turul-mcp-framework/tree/main/examples)

pub mod cors;
#[cfg_attr(feature = "protocol-2026-07-28", doc(hidden))]
pub mod handler;
#[cfg_attr(feature = "protocol-2026-07-28", doc(hidden))]
pub mod json_rpc_responses;
#[cfg(feature = "protocol-2026-07-28")]
mod lifecycle;
#[cfg_attr(feature = "protocol-2026-07-28", doc(hidden))]
pub mod mcp_session;
pub mod middleware;
pub mod notification_bridge;
pub mod origin;
pub mod prelude;
pub mod protocol;
mod request_body;
pub mod routes;
mod rt;
#[cfg(feature = "protocol-2026-07-28")]
mod serve;
#[cfg_attr(feature = "protocol-2026-07-28", doc(hidden))]
pub mod server;
#[cfg_attr(feature = "protocol-2026-07-28", doc(hidden))]
pub mod session_handler;
#[cfg_attr(feature = "protocol-2026-07-28", doc(hidden))]
pub mod sse;
#[cfg_attr(feature = "protocol-2026-07-28", doc(hidden))]
pub mod stream_manager;
#[cfg_attr(feature = "protocol-2026-07-28", doc(hidden))]
pub mod streamable_http;

#[cfg(test)]
mod tests;

// Re-export main types
pub use cors::CorsLayer;
#[cfg(feature = "protocol-2026-07-28")]
#[doc(hidden)]
pub use lifecycle::{Lifecycle, SHUTTING_DOWN};
pub use notification_bridge::{
    BroadcastError, NotificationBroadcaster, SharedNotificationBroadcaster,
    StreamManagerNotificationBroadcaster,
};
pub use origin::OriginPolicy;
pub use protocol::McpProtocolVersion;
#[cfg_attr(feature = "protocol-2026-07-28", doc(hidden))]
pub use protocol::{extract_last_event_id, extract_protocol_version, extract_session_id};
pub use routes::{RouteBody, RouteHandler, RouteRegistry, RouteValidationError, route_body};
#[cfg(feature = "protocol-2026-07-28")]
pub use serve::McpHandler;
#[cfg(feature = "protocol-2025-11-25")]
pub use server::PreboundListener;
#[cfg_attr(feature = "protocol-2026-07-28", doc(hidden))]
pub use server::{HttpMcpServer, HttpMcpServerBuilder};
/// HTTP MCP server implementation with builder pattern and configuration
pub use server::{ServerConfig, ServerStats};
/// Session-aware request handler with SSE streaming capabilities
#[cfg_attr(feature = "protocol-2026-07-28", doc(hidden))]
pub use session_handler::{SessionMcpHandler, SessionSseStream};
#[cfg_attr(feature = "protocol-2026-07-28", doc(hidden))]
pub use stream_manager::StreamManager;
/// SSE stream management with connection tracking and event delivery
pub use stream_manager::{StreamConfig, StreamError, StreamStats};
#[cfg_attr(feature = "protocol-2026-07-28", doc(hidden))]
pub use streamable_http::{StreamableHttpContext, StreamableHttpHandler};

/// Awaitable notifier for tool change events (restart/redeploy fingerprint mismatch).
/// Implemented by the server layer (backed by SessionManager → dispatcher).
/// Used by HTTP handlers to persist `notifications/tools/list_changed` through
/// the session architecture, not directly via StreamManager.
#[async_trait::async_trait]
pub trait ToolChangeNotifier: Send + Sync {
    /// Sends a `notifications/tools/list_changed` notification to the given session, returning an error message if delivery fails.
    async fn notify_tools_changed(&self, session_id: &str) -> std::result::Result<(), String>;
}

// Re-export foundational types
/// Core MCP protocol types and error handling
pub use turul_mcp_protocol::*;
/// JSON-RPC 2.0 dispatcher and handler trait for protocol operations
pub use turul_rpc::{JsonRpcDispatcher, JsonRpcHandler};

/// Result type for HTTP MCP operations
pub type Result<T> = std::result::Result<T, HttpMcpError>;

/// HTTP MCP specific errors
#[derive(Debug, thiserror::Error)]
pub enum HttpMcpError {
    #[cfg_attr(feature = "protocol-2026-07-28", doc(hidden))]
    #[error("HTTP error: {0}")]
    /// The underlying HTTP transport failed.
    Http(#[cfg_attr(feature = "protocol-2025-11-25", from)] hyper::Error),

    #[error("JSON-RPC error: {0}")]
    /// A JSON-RPC protocol error occurred.
    JsonRpc(#[from] turul_rpc::JsonRpcError),

    #[error("MCP protocol error: {0}")]
    /// An MCP protocol error occurred.
    Mcp(#[from] turul_mcp_protocol::McpError),

    #[error("Serialization error: {0}")]
    /// A JSON value could not be serialized or deserialized.
    Serialization(#[from] serde_json::Error),

    #[error("IO error: {0}")]
    /// An I/O operation failed.
    Io(#[from] std::io::Error),

    #[error("Invalid request: {0}")]
    /// The request was malformed or violated the transport's requirements; the message says why.
    InvalidRequest(String),
}
