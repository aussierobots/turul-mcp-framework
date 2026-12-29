# Zero-Configuration MCP Server

**The simplest possible MCP server using the completed framework architecture.**

## Key Features

✅ **Zero Configuration** - Users NEVER specify method strings  
✅ **Auto-Determination** - Framework maps types to methods automatically  
✅ **Simple Patterns** - Derive macros replace complex trait implementations  
✅ **Stateless by Default** - 2026-07-28 transport: no handshake, no session header  

## How It Works

### Tool Definition (30 seconds)
```rust
// ✅ Framework auto-determines name: "calculator"
#[derive(McpTool)]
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
```

### Built-in Progress Notifications (30 seconds)
```rust
// ✅ Request-scoped progress: no-op unless the caller opted in by sending
// a progressToken in the request's _meta
if let Some(session) = session {
    session.notify_request_progress(75.0, Some(100.0)).await;
}
```

### Server Creation (30 seconds)
```rust
let server = McpServer::builder()
    .name("my-server")
    .tool(Calculator { a: 0.0, b: 0.0 })           // → tools/call
    .build()?;

let listener = turul_rt::net::TcpListener::bind("127.0.0.1:8000".parse()?).await?;
let mut running = server.serve(listener).await?;
Err(running.failed().await.into())
```

**Total Development Time: 90 seconds** ⚡

## Architecture Benefits

### For Developers
- **No Method Strings**: Framework auto-determines everything
- **No Boilerplate**: Derive macros handle trait implementations
- **Type Safety**: Impossible to use invalid MCP methods
- **IntelliSense**: Perfect IDE integration with zero memorization

### For Production
- **MCP 2026-07-28 Compliance**: Latest specification support (stateless core)
- **Stateless requests**: Each request carries its own `_meta`; no `initialize`/`notifications/initialized` handshake and no `Mcp-Session-Id`
- **Optional application state**: `SessionContext` typed state when an example needs it, layered above the stateless transport

## Running

```bash
cargo run --package zero-config-getting-started
```

## Testing

The 2026-07-28 core is stateless: no `initialize`/`notifications/initialized` handshake
and no `Mcp-Session-Id`. Every request carries its own per-request `_meta`
(`io.modelcontextprotocol/protocolVersion`, `clientInfo`, `clientCapabilities`) and the
`MCP-Protocol-Version: 2026-07-28` header.

```bash
# Discover the server (no session needed)
curl -X POST http://127.0.0.1:8641/mcp \
  -H "Content-Type: application/json" \
  -H "MCP-Protocol-Version: 2026-07-28" \
  -H "Mcp-Method: server/discover" \
  -d '{"jsonrpc":"2.0","id":1,"method":"server/discover","params":{"_meta":{"io.modelcontextprotocol/protocolVersion":"2026-07-28","io.modelcontextprotocol/clientInfo":{"name":"test","version":"1.0"},"io.modelcontextprotocol/clientCapabilities":{}}}}'

# Call calculator tool (framework auto-determined method)
curl -X POST http://127.0.0.1:8641/mcp \
  -H "Content-Type: application/json" \
  -H "MCP-Protocol-Version: 2026-07-28" \
  -H "Mcp-Method: tools/call" \
  -H "Mcp-Name: calculator" \
  -d '{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"_meta":{"io.modelcontextprotocol/protocolVersion":"2026-07-28","io.modelcontextprotocol/clientInfo":{"name":"test","version":"1.0"},"io.modelcontextprotocol/clientCapabilities":{}},"name":"calculator","arguments":{"a":5,"b":3}}}'
```

## Framework Comparison

| Framework | Method Definition | Lines of Code | Configuration |
|-----------|-------------------|---------------|---------------|
| **This Framework** | **Auto-determined** | **~30 lines** | **Zero** |
| Other MCP Libs | Manual strings | ~100+ lines | Complex |

## Next Steps

1. **Add More Tools**: Use `#[derive(McpTool)]` on any struct.
2. **Add Resources**: Use the `#[mcp_resource]` macro to serve data and files.
3. **Stream Notifications**: Send `Accept: text/event-stream` with a `progressToken` to watch request-scoped progress (see `notification-server`).
4. **Go Durable**: On 2026-07-28, keep application state in your own database. Session storage backends belong to 2025-11-25: see `simple-sqlite-session` / `simple-postgres-session` / `simple-dynamodb-session`.
