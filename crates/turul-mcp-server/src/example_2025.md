```toml
[dependencies]
turul-mcp-server = "0.4"
tokio = { version = "1", features = ["full"] }
```

```rust,no_run
use turul_mcp_server::prelude::*;

#[mcp_tool(name = "add", description = "Add two numbers")]
async fn add(a: f64, b: f64) -> McpResult<f64> {
    Ok(a + b)
}

#[tokio::main]
async fn main() -> McpResult<()> {
    McpServer::builder()
        .name("calculator")
        .tool_fn(add)
        .build()?
        .run()
        .await
}
```

The server listens on `http://127.0.0.1:8000/mcp`. Change it with
[`McpServerBuilder::bind_address`] and [`McpServerBuilder::mcp_path`].

