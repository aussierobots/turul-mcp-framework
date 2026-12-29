//! The server on `turul-http`, over real connections: `McpServer::serve` and `shutdown`.
#![cfg(feature = "protocol-2026-07-28")]

use std::time::Duration;

use serde_json::{Value, json};
use turul_mcp_derive::McpTool;
use turul_mcp_server::RunningMcpServer;
use turul_mcp_server::prelude::*;
use turul_rt::net::TcpListener;

#[derive(McpTool, Clone, Default)]
#[tool(name = "echo", description = "Returns its text", output = String)]
struct Echo {
    #[param(description = "Text to return")]
    text: String,
}

impl Echo {
    async fn execute(&self, _session: Option<SessionContext>) -> McpResult<String> {
        Ok(self.text.clone())
    }
}

/// Sends three progress notifications, then takes a while to answer.
#[derive(McpTool, Clone, Default)]
#[tool(name = "slow", description = "Reports progress, then answers", output = String)]
struct Slow {}

impl Slow {
    async fn execute(&self, session: Option<SessionContext>) -> McpResult<String> {
        let session = session.ok_or_else(|| McpError::tool_execution("no session"))?;
        for step in 1..=3 {
            session
                .notify_request_progress(f64::from(step), Some(3.0))
                .await;
        }
        let runtime = turul_rt::RuntimeHandle::current();
        runtime
            .sleep_until(runtime.now() + Duration::from_millis(300))
            .await;
        Ok("done".into())
    }
}

async fn serve() -> (RunningMcpServer, String) {
    let listener = TcpListener::bind(([127, 0, 0, 1], 0).into()).await.unwrap();
    let server = McpServer::builder()
        .name("serve-test")
        .version("0.5.0")
        .tool(Echo::default())
        .tool(Slow::default())
        .build()
        .unwrap()
        .serve(listener)
        .await
        .unwrap();
    let url = format!("http://{}/mcp", server.local_addr().unwrap());
    (server, url)
}

async fn call(url: &str, accept: &str, tool: &str, arguments: Value) -> (u16, String) {
    let reply = reqwest::Client::new()
        .post(url)
        .header("Accept", accept)
        .header("MCP-Protocol-Version", "2026-07-28")
        .header("Mcp-Method", "tools/call")
        .header("Mcp-Name", tool)
        .json(&json!({
            "jsonrpc": "2.0", "id": 1, "method": "tools/call",
            "params": { "name": tool, "arguments": arguments, "_meta": {
                "io.modelcontextprotocol/protocolVersion": "2026-07-28",
                "io.modelcontextprotocol/clientInfo": { "name": "test", "version": "1" },
                "io.modelcontextprotocol/clientCapabilities": {},
                "progressToken": "p"
            } }
        }))
        .send()
        .await
        .unwrap();
    (reply.status().as_u16(), reply.text().await.unwrap())
}

const STREAM: &str = "application/json, text/event-stream";

#[turul_rt::test(runtime = turul_rt_tokio::Runtime, worker_threads = 2)]
async fn a_tool_answers_as_json_and_as_a_stream() {
    let (server, url) = serve().await;
    let (status, body) = call(&url, "application/json", "echo", json!({ "text": "hi" })).await;
    assert_eq!(status, 200, "{body}");
    let reply: Value = serde_json::from_str(&body).unwrap();
    assert!(
        reply["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("hi")
    );

    let (status, body) = call(&url, STREAM, "slow", json!({})).await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body.matches("notifications/progress").count(), 3, "{body}");
    assert!(
        body.trim_end().lines().last().unwrap().contains("done"),
        "{body}"
    );
    server.shutdown().await;
}

#[turul_rt::test(runtime = turul_rt_tokio::Runtime, worker_threads = 2)]
async fn shutdown_lets_a_request_finish_and_then_refuses_connections() {
    let (server, url) = serve().await;
    let target = url.clone();
    let running = tokio::spawn(async move { call(&target, STREAM, "slow", json!({})).await });
    tokio::time::sleep(Duration::from_millis(100)).await;
    server.shutdown().await;
    let (status, body) = running.await.unwrap();
    assert_eq!(status, 200);
    assert!(body.contains("done"), "{body}");
    assert!(reqwest::get(&url).await.is_err(), "still accepting");
}

#[turul_rt::test(runtime = turul_rt_tokio::Runtime, worker_threads = 2)]
async fn a_refusal_carries_cors_headers_and_an_unknown_path_is_404() {
    let (server, url) = serve().await;
    let get = reqwest::get(&url).await.unwrap();
    assert_eq!(get.status(), 405);
    assert!(get.headers().contains_key("access-control-allow-origin"));
    let other = reqwest::get(url.replace("/mcp", "/other")).await.unwrap();
    assert_eq!(other.status(), 404);
    server.shutdown().await;
}
