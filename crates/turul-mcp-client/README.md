# turul-mcp-client

[![Crates.io](https://img.shields.io/crates/v/turul-mcp-client.svg)](https://crates.io/crates/turul-mcp-client)
[![Documentation](https://docs.rs/turul-mcp-client/badge.svg)](https://docs.rs/turul-mcp-client)

MCP client library with multi-transport support. Bilingual by default: it negotiates the spec per connection, speaking either the MCP 2026-07-28 stateless core or MCP 2025-11-25.

## Overview

`turul-mcp-client` provides a complete client implementation for the Model Context Protocol (MCP), supporting multiple transport layers and offering both high-level and low-level APIs for interacting with MCP servers.

## Features

- ✅ **Multi-Transport Support** - HTTP and SSE transports
- ✅ **Bilingual Protocol** - Default build negotiates per connection: MCP 2026-07-28 stateless core or 2025-11-25
- ✅ **Session Management** - Automatic session handling with recovery
- ✅ **Streaming Support** - Real-time event streaming and progress tracking
- ✅ **Async/Await** - reqwest on Tokio by default, or your own [turul-http](https://github.com/aussierobots/turul-http) client
- ✅ **Error Recovery** - Comprehensive error types and retry mechanisms
- ✅ **wasm32** - Builds for `wasm32-unknown-unknown` (browser or Node) on the 2026-07-28 HTTP lane

## Quick Start

Add this to your `Cargo.toml`:

```toml
[dependencies]
turul-mcp-client = "0.4"
tokio = { version = "1.0", features = ["full"] }
```

### Basic HTTP Client

```rust
use turul_mcp_client::{McpClient, McpClientBuilder};
use turul_mcp_client::transport::HttpTransport;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    // Create HTTP transport
    let transport = HttpTransport::new("http://localhost:8080/mcp")?;
    
    // Build client
    let client = McpClientBuilder::new()
        .with_transport(Box::new(transport))
        .build()?;

    // Connect and initialize
    client.connect().await?;
    
    // List available tools
    let tools = client.list_tools().await?;
    println!("Available tools: {}", tools.len());
    
    // Call a tool
    let result = client.call_tool("calculator", serde_json::json!({
        "operation": "add",
        "a": 5,
        "b": 3
    })).await?;
    
    println!("Tool result: {:?}", result);
    Ok(())
}
```

## Transport Types

### HTTP Transport (Streamable HTTP)

For modern MCP servers (the client negotiates MCP 2026-07-28 or 2025-11-25 per connection):

```rust
use turul_mcp_client::transport::HttpTransport;

let transport = HttpTransport::new("http://localhost:8080/mcp")?;

let client = McpClientBuilder::new()
    .with_transport(Box::new(transport))
    .build()?;
```

### Your own HTTP client

`McpClientBuilder::http_client` takes any `turul_http::HttpClient`, on either turul-rt
backend or wasm32. Your application builds it, and with it the connector, TLS roots,
crypto provider and limits. Off wasm32, call `build()` inside a turul-rt runtime.

```rust
let client = McpClientBuilder::new()
    .with_url("https://mcp.example.com/mcp")?
    .http_client(std::sync::Arc::new(your_client))
    .build()?;
```

A redirect is returned as an error and proxy variables are not used. HTTP/2, proxies,
redirects, OAuth client credentials and the SSE transport use reqwest, the `reqwest`
feature, which is on by default. With `default-features = false`, add `reqwest` or pass
your own client.

### SSE Transport (HTTP+SSE, deprecated — SEP-2596)

> **Deprecated upstream** (SEP-2596, 2025-03-26): "new implementations
> SHOULD NOT adopt it; existing implementations SHOULD migrate to
> Streamable HTTP." Use `HttpTransport` unless you must talk to an
> unmigrated ≤ 2024-11-05 server.

```rust
#![allow(deprecated)]
use turul_mcp_client::transport::SseTransport;

let transport = SseTransport::new("http://localhost:8080/mcp")?;

let client = McpClientBuilder::new()
    .with_transport(Box::new(transport))
    .build()?;
```

### WebAssembly (wasm32-unknown-unknown)

The client builds for `wasm32-unknown-unknown` under wasm-bindgen (a browser page, or
Node) and speaks the MCP 2026-07-28 stateless HTTP lane ([ADR-040](https://github.com/aussierobots/turul-mcp-framework/blob/main/docs/adr/040-client-wasm32.md)):

```toml
[dependencies]
turul-mcp-client = { version = "0.4.21", default-features = false, features = ["http", "client-2026-07-28-only", "reqwest"] }
```

The API is the same as on native. Run it on wasm-bindgen's executor, for
example with `wasm_bindgen_futures::spawn_local`. On wasm32:

- `reqwest` is the browser's `fetch`. Leave it out to pass `http_client` a
  `turul_http::fetch::FetchClient` or your own.
- futures are not `Send`. A custom `Transport` implementation uses
  `#[cfg_attr(target_arch = "wasm32", async_trait(?Send))]`.
- each request has a 30 s timeout. No `User-Agent` is sent, and the host owns
  connection pooling. `follow_redirects: false` is refused, because fetch
  always follows redirects.
- these fail to compile with a message: the default (bilingual) feature set,
  the 2025-11-25 lane, `oauth-client-credentials`, and wasm32 targets other than
  `unknown`. The SSE transport is not available.
- a page on another origin needs the server to allow it. A turul server
  enables CORS by default and allows the headers the client sends, except
  `Mcp-Param-*`.

### Future Transport Support

Additional transport implementations (stdio) are planned for future releases.

## Client Configuration

### Using ClientConfig

```rust
use turul_mcp_client::{McpClientBuilder, ClientConfig, RetryConfig, TimeoutConfig};
use std::time::Duration;

let config = ClientConfig {
    client_info: ClientInfo {
        name: "My MCP Client".to_string(),
        version: "1.0.0".to_string(),
        description: Some("Custom MCP client".to_string()),
        vendor: None,
        metadata: None,
    },
    timeouts: TimeoutConfig {
        connect: Duration::from_secs(10),
        request: Duration::from_secs(30),
        long_operation: Duration::from_secs(120),
        initialization: Duration::from_secs(15),
        heartbeat: Duration::from_secs(30),
    },
    retry: RetryConfig {
        max_attempts: 3,
        initial_delay: Duration::from_millis(100),
        max_delay: Duration::from_secs(5),
        backoff_multiplier: 2.0,
        jitter: 0.1,
        exponential_backoff: true,
    },
    connection: ConnectionConfig::default(),
    logging: LoggingConfig::default(),
        request_timeout: Duration::from_secs(30),
    },
};

let client = McpClientBuilder::new()
    .with_config(config)
    .with_url("http://localhost:8080/mcp")?
    .build()?;
```

### Using URL Builder

```rust
let client = McpClientBuilder::new()
    .with_url("http://localhost:8080/mcp")?  // Automatically detects transport type
    .build()?;
```

## Session Management

### Connection Status

```rust
use turul_mcp_client::session::SessionState;

// Check connection and session status
let status = client.connection_status().await;
println!("Transport connected: {}", status.transport_connected);
println!("Session state: {:?}", status.session_state);
println!("Transport type: {}", status.transport_type);

if let Some(session_id) = status.session_id {
    println!("Session ID: {}", session_id);
}
```

### Session Information

```rust
// Get detailed session information
let session_info = client.session_info().await;
println!("Session ID: {:?}", session_info.session_id);
println!("Created: {:?}", session_info.created_at);
println!("State: {:?}", session_info.state);
```

### Connection Management

```rust
// Check if client is ready
if !client.is_ready().await {
    client.connect().await?;
}

// Disconnect and cleanup
client.disconnect().await?;
```

## Error Handling

### Error Types

```rust
use turul_mcp_client::{McpClientError, McpClientResult};

async fn robust_operation(client: &McpClient) -> McpClientResult<()> {
    match client.call_tool("my_tool", serde_json::json!({"param": "value"})).await {
        Ok(result) => {
            println!("Success: {:?}", result);
            Ok(())
        }
        Err(McpClientError::Transport(e)) => {
            tracing::warn!("Transport error, attempting reconnect: {}", e);
            client.disconnect().await?;
            client.connect().await?;
            Err(e.into())
        }
        Err(McpClientError::Session(e)) => {
            tracing::error!("Session error: {}", e);
            Err(e.into())
        }
        Err(McpClientError::Protocol(e)) => {
            tracing::error!("Protocol error: {}", e);
            Err(e.into())
        }
        Err(e) => Err(e),
    }
}
```

## Core Operations

### Tools

```rust
// List available tools
let tools = client.list_tools().await?;
for tool in &tools {
    println!("Tool: {}", tool.name);
    if let Some(description) = &tool.description {
        println!("  Description: {}", description);
    }
}

// Call a tool
let result = client.call_tool("calculator", serde_json::json!({
    "operation": "multiply",
    "a": 7,
    "b": 6
})).await?;

println!("Tool result: {:?}", result.content);
```

### Resources

```rust
// List available resources
let resources = client.list_resources().await?;
for resource in &resources {
    println!("Resource: {}", resource.uri);
    if let Some(description) = &resource.description {
        println!("  Description: {}", description);
    }
}

// Read a resource
let content = client.read_resource("file:///path/to/file.txt").await?;
println!("Resource content: {:?}", content);
```

### Prompts

```rust
// List available prompts
let prompts = client.list_prompts().await?;
for prompt in &prompts {
    println!("Prompt: {}", prompt.name);
    if let Some(description) = &prompt.description {
        println!("  Description: {}", description);
    }
}

// Get a prompt with arguments
let prompt_result = client.get_prompt("greeting", Some(serde_json::json!({
    "name": "Alice"
}))).await?;

println!("Prompt messages: {:?}", prompt_result.messages);
```

### Tasks (MCP 2025-11-25 opt-in)

```rust
// Call a tool with task augmentation (long-running)
let task = client.call_tool_with_task(
    "batch_process",
    serde_json::json!({"items": 1000}),
    Some(60_000),  // TTL in milliseconds
).await?;
println!("Task created: {}", task.task_id);

// Poll task status
let task = client.get_task(&task.task_id).await?;
println!("Status: {:?}", task.status);

// Wait for result (blocks until terminal)
let result = client.get_task_result(&task.task_id).await?;

// List all tasks
let tasks = client.list_tasks().await?;

// Cancel a running task
let cancelled = client.cancel_task(&task.task_id).await?;
```

## Streaming and Events

### Stream Handler

```rust
// Access the stream handler for server events
let stream_handler = client.stream_handler().await;

// The stream handler processes server-sent events automatically
// This is primarily for internal use and advanced scenarios
```

## Protocol Headers

### MCP Protocol Version

The client automatically sends the negotiated protocol version header. On a
2026-07-28 connection it is stateless (no session id); the `mcp-session-id`
below is the 2025-11-25 opt-in lane only:

```rust
// On a 2025-11-25 connection the client sends: MCP-Protocol-Version: 2025-11-25
// Server responds with: mcp-session-id: <session-uuid>
// (On a 2026-07-28 connection: MCP-Protocol-Version: 2026-07-28, no session id)

// Access session ID from connection status
let status = client.connection_status().await;
if let Some(session_id) = status.session_id {
    println!("Session ID from server: {}", session_id);
}
```

## Testing and Development

### Health Check

```rust
// Ping the server to check connectivity
match client.ping().await {
    Ok(_) => println!("Server is responsive"),
    Err(e) => println!("Server ping failed: {}", e),
}
```

### Transport Statistics

```rust
// Get transport layer statistics
let stats = client.transport_stats().await;
println!("Requests sent: {}", stats.requests_sent);
println!("Responses received: {}", stats.responses_received);
println!("Average response time: {:.2}ms", stats.avg_response_time_ms);
```

## Transport Detection

### Automatic Transport Selection

```rust
use turul_mcp_client::transport::{TransportFactory, detect_transport_type};

// Detect transport type from URL
let transport_type = detect_transport_type("http://localhost:8080/mcp")?;
println!("Detected transport: {}", transport_type);

// Create transport automatically
let transport = TransportFactory::from_url("http://localhost:8080/mcp")?;

// List available transports
let available = TransportFactory::available_transports();
println!("Available transports: {:?}", available);
```

## Examples

### Complete Application

```rust
use turul_mcp_client::{McpClient, McpClientBuilder, ClientConfig};
use turul_mcp_client::transport::HttpTransport;
use tracing::{info, error};
use std::time::Duration;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    // Initialize logging
    tracing_subscriber::fmt::init();
    
    // Create client with configuration
    let mut config = ClientConfig::default();
    config.timeouts.connect = Duration::from_secs(10);
    config.timeouts.request = Duration::from_secs(30);
    
    let transport = HttpTransport::new("http://localhost:8080/mcp")?;
    let client = McpClientBuilder::new()
        .with_transport(Box::new(transport))
        .with_config(config)
        .build()?;
    
    // Connect
    info!("Connecting to MCP server...");
    client.connect().await?;
    info!("Connected successfully!");
    
    // Check if ready
    if !client.is_ready().await {
        error!("Client not ready after connect");
        return Ok(());
    }
    
    // Discover capabilities
    let tools = client.list_tools().await?;
    info!("Server provides {} tools", tools.len());
    
    for tool in &tools {
        info!("  - {}: {}", tool.name, 
              tool.description.as_deref().unwrap_or("No description"));
    }
    
    // Use first available tool
    if !tools.is_empty() {
        let tool_name = &tools[0].name;
        info!("Calling tool: {}", tool_name);
        
        match client.call_tool(tool_name, serde_json::json!({})).await {
            Ok(result) => {
                info!("Tool result: {:?}", result.content);
            }
            Err(e) => {
                error!("Tool call failed: {}", e);
            }
        }
    }
    
    // Get connection status
    let status = client.connection_status().await;
    info!("Connection status: transport_connected={}, session_state={:?}", 
          status.transport_connected, status.session_state);
    
    // Graceful cleanup
    info!("Disconnecting...");
    client.disconnect().await?;
    
    Ok(())
}
```

### Transport Comparison

```rust
#![allow(deprecated)] // SseTransport: HTTP+SSE is deprecated upstream (SEP-2596)
use turul_mcp_client::transport::{HttpTransport, SseTransport, TransportCapabilities};

// Compare transport capabilities
fn compare_transports() -> Result<(), Box<dyn std::error::Error>> {
    let http_transport = HttpTransport::new("http://localhost:8080/mcp")?;
    let sse_transport = SseTransport::new("http://localhost:8080/mcp")?;
    
    let http_caps = http_transport.capabilities();
    let sse_caps = sse_transport.capabilities();
    
    println!("HTTP - Streaming: {}, Server Events: {}", 
             http_caps.streaming, http_caps.server_events);
    println!("SSE - Streaming: {}, Server Events: {}", 
             sse_caps.streaming, sse_caps.server_events);
             
    Ok(())
}
```

## Feature Flags

```toml
[dependencies]
turul-mcp-client = { version = "0.4", features = ["sse"] }
```

Available features:
- `default` = `["http", "sse", "client-bilingual"]` - HTTP and SSE transport, both wire specs
- `http` - HTTP transport support (included by default)
- `sse` - Server-Sent Events transport (included by default)
- `ext-tasks`, `ext-apps`, `ext-skills` - extension client surfaces (off by default)
- `oauth-client-credentials` - OAuth Client Credentials: the HTTP transport gets
  machine-to-machine tokens itself (off by default; see below)
- `stdio` - *(Planned)* Standard I/O transport for executable servers

## OAuth Client Credentials

The feature signs client assertions with `jsonwebtoken`. Its `aws_lc_rs`
backend is on by default; for RustCrypto set `default-features = false` and add
`rust_crypto` beside the features you need. Enable exactly one across the whole
dependency graph, or the first signature panics. Choosing a backend does not
turn `oauth-client-credentials` on.

With the `oauth-client-credentials` feature, the HTTP transport obtains access
tokens itself, following the MCP OAuth Client Credentials extension. On the
first `401` it reads the server's Protected Resource Metadata and the
authorization server's metadata, then requests a token with
`grant_type=client_credentials`. It caches the token, refreshes it before
expiry, and retries a `401` once.

```rust
use turul_mcp_client::McpClientBuilder;
use turul_mcp_client::oauth_client_credentials::ClientCredentials;

// Read the secret from the environment or a secrets store; never hardcode it.
let secret = std::env::var("MCP_CLIENT_SECRET")?;
let client = McpClientBuilder::new()
    .with_url("https://mcp.example.com/mcp")?
    .with_oauth_client_credentials(
        ClientCredentials::client_secret("https://auth.example.com", "my-client", secret)
            .with_scope("mcp:read"),
    )
    .build()?;
```

`ClientCredentials::private_key_jwt` authenticates with a signed JWT instead
(RFC 7523). The credentials are bound to the issuer you give them. They are sent
only when the resource server lists that issuer and its metadata names the same
`issuer`, so a resource server cannot redirect them elsewhere.

## Error Reference

### McpClientError Types

```rust
use turul_mcp_client::McpClientError;

match error {
    McpClientError::Transport(e) => {
        // Network/transport related errors
        eprintln!("Transport error: {}", e);
    }
    McpClientError::Protocol(e) => {
        // MCP protocol violations or incompatibilities
        eprintln!("Protocol error: {}", e);
    }
    McpClientError::Session(e) => {
        // Session management errors
        eprintln!("Session error: {}", e);
    }
    McpClientError::Timeout => {
        // Request timeout
        eprintln!("Request timed out");
    }
    McpClientError::NotConnected => {
        // Client not connected
        eprintln!("Client not connected");
    }
    McpClientError::InvalidResponse(msg) => {
        // Invalid response from server
        eprintln!("Invalid response: {}", msg);
    }
}
```

## Performance Notes

- **Connection Reuse**: Transport connections are reused across requests
- **Async/Await**: All operations are non-blocking and async
- **Memory Efficient**: Streaming responses avoid large memory allocations
- **Session Cleanup**: Automatic session cleanup on client drop

## Compatibility

### MCP Protocol Versions

The client automatically adapts to server capabilities:

- **2024-11-05**: Basic MCP without streamable HTTP
- **2025-03-26**: Streamable HTTP with SSE support
- **2025-06-18**: Full feature set with meta fields and enhanced capabilities
- **2025-11-25**: Icons, tasks, sampling tools, URL elicitation (opt-in spec lane)
- **2026-07-28**: Stateless core — `server/discover`, per-request `_meta`, no `Mcp-Session-Id` (default)

### Transport Compatibility

- **HTTP**: Works with all MCP servers
- **SSE**: Requires server-sent events support
- **Stdio**: *(Planned)* Executable MCP server support

## Related Crates

- **[turul-mcp-server](../turul-mcp-server)**: Complete MCP server framework
- **[turul-mcp-protocol](../turul-mcp-protocol)**: MCP protocol types and traits
- **[turul-http-mcp-server](../turul-http-mcp-server)**: HTTP transport layer for servers

## License

Licensed under the MIT License. See [LICENSE](../../LICENSE) for details.
