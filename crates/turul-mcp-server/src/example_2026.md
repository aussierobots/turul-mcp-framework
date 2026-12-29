```toml
[dependencies]
turul-mcp-server = "0.4"
turul-rt = { version = "0.3", features = ["tokio"] }
```

```rust,no_run
use turul_mcp_server::prelude::*;

#[mcp_tool(name = "add", description = "Add two numbers")]
async fn add(a: f64, b: f64) -> McpResult<f64> {
    Ok(a + b)
}

#[turul_rt::main(backend = "tokio")]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let listener = turul_rt::net::TcpListener::bind("127.0.0.1:8000".parse()?).await?;
    let server = McpServer::builder().name("calculator").tool_fn(add).build()?;
    let mut running = server.serve(listener).await?;
    Err(running.failed().await.into())
}
```

The server answers on `http://127.0.0.1:8000/mcp`. The address is the listener's; change the
path with [`McpServerBuilder::mcp_path`].

