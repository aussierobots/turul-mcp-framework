```rust,no_run
use turul_http_mcp_server::{HttpMcpServerBuilder, JsonRpcHandler, McpError};
use turul_mcp_protocol::tools::{ListToolsResult, Tool, ToolSchema};

struct ToolList;

#[async_trait::async_trait]
impl JsonRpcHandler for ToolList {
    type Error = McpError;

    async fn handle(
        &self,
        _method: &str,
        _params: Option<turul_rpc::RequestParams>,
        _session: Option<turul_rpc::SessionContext>,
    ) -> Result<serde_json::Value, McpError> {
        let tools = ListToolsResult::new(vec![Tool::new("ping", ToolSchema::object())]);
        Ok(serde_json::to_value(tools)?)
    }
}

#[turul_rt::main(backend = "tokio")]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let listener = turul_rt::net::TcpListener::bind("127.0.0.1:8000".parse()?).await?;
    let server = HttpMcpServerBuilder::new()
        .register_handler(vec!["tools/list".to_string()], ToolList)
        .build();
    let mut running = turul_http::hyper::Server::builder()
        .listener(listener)
        .handler(server.handler())
        .build()?;
    Err(running.failed().await.into())
}
```
