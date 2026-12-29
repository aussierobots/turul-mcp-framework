# turul-mcp-server

[![Crates.io](https://img.shields.io/crates/v/turul-mcp-server.svg)](https://crates.io/crates/turul-mcp-server)
[![Documentation](https://docs.rs/turul-mcp-server/badge.svg)](https://docs.rs/turul-mcp-server)

Build Model Context Protocol (MCP) servers in Rust: write tools as `async fn`s, and the framework generates their schemas and serves them over HTTP. Targets MCP 2026-07-28.

## Overview

`turul-mcp-server` is the core framework crate that provides everything you need to build production-ready MCP servers. It offers four different approaches for tool creation, automatic session management, real-time SSE notifications, and pluggable storage backends.

## Features

- ✅ **MCP 2026-07-28 by default** - stateless Streamable HTTP. The 2025-11-25 server is available from a workspace checkout only.
- ✅ **Typed tools** - define parameters and return values in Rust and let Turul generate the tool schema
- ✅ **Four ways to write a tool** - function macro, derive, builder, or a manual trait impl
- ✅ **Progress and notifications** - streamed to the caller on the request's response
- ✅ **Pluggable storage** - in memory, SQLite, PostgreSQL or DynamoDB, for Tasks-extension tasks and for 2025-11-25 sessions

## Quick Start

Create a project and add the two dependencies it needs:

```bash
cargo new turul-hello
cd turul-hello
cargo add turul-mcp-server
cargo add tokio --features full
```

`use turul_mcp_server::prelude::*;` brings in `McpServer`, `McpResult`, `SessionContext` and
every macro (`#[mcp_tool]`, `#[derive(McpTool)]`, `#[mcp_resource]`, and the rest). The macros
need no other crate. Add `serde_json` (`cargo add serde_json`) when your own code builds JSON,
as the builder and resource examples below do.

### Level 1: Function Macros (Simplest)

Put this in `src/main.rs`:

```rust
use turul_mcp_server::prelude::*;

#[mcp_tool(name = "add", description = "Add two numbers")]
async fn add(
    #[param(description = "First number")] a: f64,
    #[param(description = "Second number")] b: f64,
) -> McpResult<f64> {
    Ok(a + b)
}

#[turul_rt::main(backend = "tokio")]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let server = McpServer::builder()
        .name("calculator-server")
        .version("1.0.0")
        .tool_fn(add) // Use original function name
        .build()?;

    let listener = turul_rt::net::TcpListener::bind("127.0.0.1:8641".parse()?).await?;
    let mut running = server.serve(listener).await?;
    Err(running.failed().await.into())
}
```

**Try it.** Run `cargo run`, then call the tool from another terminal:

```bash
curl -sS http://127.0.0.1:8641/mcp \
  -H 'Content-Type: application/json' \
  -H 'MCP-Protocol-Version: 2026-07-28' \
  -H 'Mcp-Method: tools/call' \
  -H 'Mcp-Name: add' \
  -d '{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"add","arguments":{"a":5,"b":3},"_meta":{"io.modelcontextprotocol/protocolVersion":"2026-07-28","io.modelcontextprotocol/clientCapabilities":{}}}}'
```

The response contains `"structuredContent":{"result":8.0}`. For this `tools/call` request, set
`Mcp-Method: tools/call` and `Mcp-Name: add`. An MCP client library sets both for you.

### Level 2: Derive Macros (Struct-Based)

```rust
use turul_mcp_server::prelude::*;

#[derive(McpTool, Clone)]
#[tool(name = "calculator", description = "Add two numbers")]
struct Calculator {
    #[param(description = "First number")]
    a: f64,
    #[param(description = "Second number")]
    b: f64,
}

impl Calculator {
    async fn execute(&self, _session: Option<SessionContext>) -> McpResult<f64> {
        Ok(self.a + self.b)
    }
}

#[turul_rt::main(backend = "tokio")]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let server = McpServer::builder()
        .name("calculator-server")
        .version("1.0.0")
        .tool(Calculator { a: 0.0, b: 0.0 })
        .build()?;

    let listener = turul_rt::net::TcpListener::bind("127.0.0.1:8641".parse()?).await?;
    let mut running = server.serve(listener).await?;
    Err(running.failed().await.into())
}
```

### Level 3: Builder Pattern (Runtime Flexibility)

```rust
use turul_mcp_server::prelude::*;
use turul_mcp_server::ToolBuilder;
use serde_json::json;

#[turul_rt::main(backend = "tokio")]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let calculator = ToolBuilder::new("calculator")
        .description("Add two numbers")
        .number_param("a", "First number")
        .number_param("b", "Second number")
        .number_output() // Generates {"result": number} schema
        .execute(|args| async move {
            let a = args.get("a").and_then(|v| v.as_f64())
                .ok_or("Missing parameter 'a'")?;
            let b = args.get("b").and_then(|v| v.as_f64())
                .ok_or("Missing parameter 'b'")?;
            
            Ok(json!({"result": a + b}))
        })
        .build()
        .map_err(|e| format!("Failed to build tool: {}", e))?;

    let server = McpServer::builder()
        .name("calculator-server")
        .version("1.0.0")
        .tool(calculator)
        .build()?;

    let listener = turul_rt::net::TcpListener::bind("127.0.0.1:8641".parse()?).await?;
    let mut running = server.serve(listener).await?;
    Err(running.failed().await.into())
}
```

## Architectural Patterns

This framework supports two primary architectural patterns for building MCP servers:

1. **Simple (Integrated Transport):** This is the easiest way to get started. The `McpServer` includes a default HTTP transport layer. You can configure and run the server with a single builder chain, as shown in the Quick Start examples below. This is recommended for most use cases.

2. **Advanced (Pluggable Transport):** For more complex scenarios, such as serverless deployments or custom transports, you can use `McpServer::builder()` to create a transport-agnostic configuration object. This object is then passed to a separate transport crate, like `turul-mcp-aws-lambda` or `turul-http-mcp-server`, for execution. This provides maximum flexibility.

See the `turul-http-mcp-server` README for a detailed example of the pluggable transport pattern.

## Resources

The framework provides powerful resource management with automatic URI template detection and parameter extraction.

### Resource Function Registration

Use `.resource_fn()` to register resources created with the `#[mcp_resource]` macro:

```rust
use turul_mcp_server::prelude::*;
use turul_mcp_server::resources::ResourceContent;

// Static resource
#[mcp_resource(
    uri = "file:///config.json",
    name = "config",
    description = "Application configuration"
)]
async fn get_config() -> McpResult<Vec<ResourceContent>> {
    let config = serde_json::json!({
        "app_name": "My Server",
        "version": "1.0.0",
        "debug": true
    });

    Ok(vec![ResourceContent::blob(
        "file:///config.json",
        serde_json::to_string_pretty(&config).map_err(|e| e.to_string())?,
        "application/json".to_string()
    )])
}

// Template resource - automatic parameter extraction
#[mcp_resource(
    uri = "file:///users/{user_id}.json",
    name = "user_profile",
    description = "User profile data"
)]
async fn get_user_profile(user_id: String) -> McpResult<Vec<ResourceContent>> {
    let profile = serde_json::json!({
        "user_id": user_id,
        "username": format!("user_{}", user_id),
        "email": format!("{}@example.com", user_id)
    });

    Ok(vec![ResourceContent::blob(
        format!("file:///users/{}.json", user_id),
        serde_json::to_string_pretty(&profile).map_err(|e| e.to_string())?,
        "application/json".to_string()
    )])
}

#[turul_rt::main(backend = "tokio")]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let server = McpServer::builder()
        .name("resource-server")
        .version("1.0.0")
        .resource_fn(get_config)       // Static resource
        .resource_fn(get_user_profile) // Template: file:///users/{user_id}.json
        .build()?;

    // Framework automatically:
    // - Detects URI templates ({user_id} patterns)
    // - Registers appropriate resource handlers
    // - Extracts template variables from requests
    // - Maps them to function parameters
    let listener = turul_rt::net::TcpListener::bind("127.0.0.1:8641".parse()?).await?;
    let mut running = server.serve(listener).await?;
    Err(running.failed().await.into())
}
```

### Alternative: Direct Resource Registration

You can also register resource instances directly:

```rust
use turul_mcp_server::prelude::*;
use turul_mcp_server::resources::ResourceContent;

struct ConfigResource;

#[async_trait]
impl McpResource for ConfigResource {
    async fn read(
        &self,
        _params: Option<serde_json::Value>,
        _session: Option<&SessionContext>,
    ) -> McpResult<Vec<ResourceContent>> {
        // Custom implementation
        Ok(vec![])
    }
}

// Implement metadata traits...

let server = McpServer::builder()
    .resource(ConfigResource)  // Direct instance
    .build()?;
```

## Session Management & Storage

### Pluggable Storage Backends

```rust
use turul_mcp_server::prelude::*;
use turul_mcp_session_storage::{SqliteSessionStorage, PostgresSessionStorage};
use std::sync::Arc;

// SQLite for single-instance deployments
let storage = Arc::new(SqliteSessionStorage::new().await?);

// PostgreSQL for multi-instance deployments
let storage = Arc::new(PostgresSessionStorage::new().await?);

let server = McpServer::builder()
    .name("postgres-server")
    .version("1.0.0")
    .with_session_storage(storage)
    // Add your tools here: .tool(your_tool)
    .build()?;

let listener = turul_rt::net::TcpListener::bind("127.0.0.1:8080".parse()?).await?;
let mut running = server.serve(listener).await?;
Err(running.failed().await.into())
```

### Session Context in Tools

```rust
use turul_mcp_server::prelude::*;

#[derive(McpTool, Clone, Default)]
#[tool(name = "stateful_counter", description = "Increment session counter")]
struct StatefulCounter {
    // Derive macros require named fields, so we add a dummy field
    _marker: (),
}

impl StatefulCounter {
    async fn execute(&self, session: Option<SessionContext>) -> McpResult<i32> {
        if let Some(session) = session {
            // Get current counter or start at 0
            let current: i32 = session.get_typed_state("counter").await.unwrap_or(0);
            let new_count = current + 1;
            
            // Save updated counter
            session.set_typed_state("counter", new_count).await
                .map_err(|e| format!("Failed to save state: {}", e))?;
            
            // Report progress to the caller, when it asked for progress
            session
                .notify_request_progress_with_message(new_count as f64, None, "counting")
                .await;
            
            Ok(new_count)
        } else {
            Ok(0) // No session available
        }
    }
}
```

## Real-time Notifications

### SSE Streaming

How the server streams progress and notifications depends on the protocol version:

- **MCP 2026-07-28 (default):** `POST /mcp` only. Progress and notifications for a request
  stream back on that request's response.
- **MCP 2025-11-25 (workspace checkout only):** `GET /mcp` with `Accept: text/event-stream`
  also opens a per-session SSE stream.

```rust
// From inside a tool: progress for this request, then a log message
session.notify_request_progress_with_message(75.0, Some(100.0), "task-123").await;

session.notify_log(LoggingLevel::Info, serde_json::json!({"message": "Operation completed successfully"}), None, None).await;
```

## Server Configuration

### HTTP Server with Custom Port

```rust
use turul_mcp_server::prelude::*;

let server = McpServer::builder()
    .name("my-server")
    .version("1.0.0")
    // Add your tools here: .tool(your_tool)
    .build()?;

let listener = turul_rt::net::TcpListener::bind("127.0.0.1:8080".parse()?).await?;
let mut running = server.serve(listener).await?;
Err(running.failed().await.into())
```

### Production Configuration

```rust
use turul_mcp_server::prelude::*;
use turul_mcp_session_storage::PostgresSessionStorage;
use std::sync::Arc;

let storage = Arc::new(PostgresSessionStorage::new().await?);

let server = McpServer::builder()
    .name("production-server")
    .version("1.0.0")
    .with_session_storage(storage)
    // Add your tools here: .tool(your_tool)
    .build()?;

let listener = turul_rt::net::TcpListener::bind("0.0.0.0:3000".parse()?).await?;
let mut running = server.serve(listener).await?;
Err(running.failed().await.into())
```

### Subscribers that go silent

turul-rt keeps TCP keepalive on for the connections a listener accepts. A subscriber
that stops reading, or vanishes while data is on its way to it, needs a user timeout
as well, which only you can choose: it also ends a live reader that stalls that long.
It exists on Linux-family systems.

```rust,ignore
let net = turul_rt::net::Net::current()?.with_tcp(turul_rt::net::TcpOptions {
    accept_user_timeout: Some(Duration::from_secs(60)),
    ..Default::default()
});
let listener = net.listener().bind("127.0.0.1:8641".parse()?).await?;
```

## Protocol Compliance

> The default build is the MCP 2026-07-28 stateless core. The features below are the MCP 2025-11-25 opt-in spec lane (`--no-default-features --features http,sse,protocol-2025-11-25`); `initialize`/`notifications/initialized`/`Mcp-Session-Id` apply only there.

### MCP 2025-11-25 Features (opt-in)

- ✅ **Initialize/Initialized** - Capability negotiation
- ✅ **Tools** - Dynamic tool calling with schema validation
- ✅ **Resources** - File and data resource access
- ✅ **Prompts** - Template-based prompt management
- ✅ **Sampling** - AI model sampling integration
- ✅ **Completion** - Context-aware autocompletion
- ✅ **Roots** - Secure file system access
- ✅ **Notifications** - Real-time event streaming
- ✅ **Cancellation** - Request cancellation with progress tokens
- ✅ **Logging** - Structured logging with multiple levels

### Server Capabilities

Static servers should advertise truthful capabilities:

```rust
let server = McpServer::builder()
    .name("static-server")
    .version("1.0.0")
    .tool(calculator)
    .build()?;

// Framework automatically sets:
// - tools.listChanged = false (static tool list)
// - prompts.listChanged = false (static prompt list)  
// - resources.subscribe = false (no subscriptions)
// - resources.listChanged = false (static resource list)

// Optional strict lifecycle (2025-11-25 opt-in lane): notifications/initialized after setup
```

## Examples

The [turul-mcp-framework repository](https://github.com/aussierobots/turul-mcp-framework) contains 25+ comprehensive examples:

- **minimal-server** - Simplest possible server
- **stateful-server** - Session management patterns
- **notification-server** - Real-time SSE notifications
- **comprehensive-server** - All MCP features demonstrated
- **lambda-mcp-server** - AWS Lambda deployment

## Architecture

### Framework Layers

```
┌─────────────────────────┐
│     turul-mcp-server    │  ← High-level framework (this crate)
├─────────────────────────┤
│  turul-http-mcp-server  │  ← HTTP transport layer
├─────────────────────────┤
│ turul-mcp-json-rpc-server │ ← JSON-RPC dispatch
├─────────────────────────┤
│  turul-mcp-protocol     │  ← Protocol types & traits
└─────────────────────────┘
```

### Trait-Based Design

All MCP components use consistent trait patterns from `turul-mcp-builders`:

- **Tools** → `ToolDefinition` trait with fine-grained composition
- **Resources** → `ResourceDefinition` trait
- **Prompts** → `PromptDefinition` trait
- **Notifications** → `NotificationDefinition` trait

See [`turul-mcp-builders`](../turul-mcp-builders/README.md) for trait documentation.

## Task Storage (MCP 2025-11-25 opt-in)

Enable long-running task support by adding a `TaskStorage` backend:

```rust
use turul_mcp_server::prelude::*;
use turul_mcp_task_storage::InMemoryTaskStorage;
use std::sync::Arc;

let server = McpServer::builder()
    .name("my-task-server")
    .version("0.3")
    .with_task_storage(Arc::new(InMemoryTaskStorage::new()))
    .tool(MyLongRunningTool::default())
    .build()?;
```

This auto-advertises `tasks` in the server capabilities and enables `tasks/get`, `tasks/list`, `tasks/cancel`, and `tasks/result` handlers.

See `turul-mcp-task-storage` for backend options and the task storage trait.

## Feature Flags

```toml
[dependencies]
turul-mcp-server = { version = "0.4", features = ["sqlite", "postgres"] }
turul-rt = { version = "0.3", features = ["tokio"] }
```

- `default` - All features enabled
- `http` - HTTP transport layer (included by default)
- `sse` - Server-Sent Events streaming (included by default) 
- `sqlite` - SQLite session storage backend
- `postgres` - PostgreSQL session storage backend
- `dynamodb` - DynamoDB session storage backend

## Testing

```bash
# Run all tests
cargo test --package turul-mcp-server

# Test with specific storage backend
cargo test --package turul-mcp-server --features sqlite

# Wire-acceptance suites (one target per behaviour; see tests/ for the full list)
cargo test --package turul-mcp-server --test discover_stateless_2026
```

## License

Licensed under the MIT License. See [LICENSE](../../LICENSE) for details.

## Contributing

See the main repository [CONTRIBUTING.md](../../CONTRIBUTING.md) for contribution guidelines.
