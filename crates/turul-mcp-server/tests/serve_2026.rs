//! The server on `turul-http`, over real connections: `McpServer::serve` and `shutdown`.
#![cfg(feature = "protocol-2026-07-28")]

use std::sync::LazyLock;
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

async fn server(builder: McpServerBuilder) -> (RunningMcpServer, String) {
    let listener = TcpListener::bind(([127, 0, 0, 1], 0).into()).await.unwrap();
    let server = builder.build().unwrap().serve(listener).await.unwrap();
    let url = format!("http://{}/mcp", server.local_addr().unwrap());
    (server, url)
}

async fn serve() -> (RunningMcpServer, String) {
    server(
        McpServer::builder()
            .name("serve-test")
            .version("0.5.0")
            .tool(Echo::default())
            .tool(Slow::default()),
    )
    .await
}

/// Runs a client on a Tokio runtime of its own, whatever the server runs on.
fn client<T: Send + 'static>(
    request: impl Future<Output = T> + Send + 'static,
) -> impl Future<Output = T> {
    static TOKIO: LazyLock<tokio::runtime::Runtime> =
        LazyLock::new(|| tokio::runtime::Runtime::new().unwrap());
    let (reply, answered) = tokio::sync::oneshot::channel();
    TOKIO.spawn(async move { reply.send(request.await).ok() });
    async { answered.await.expect("the client task panicked") }
}

async fn get(url: String) -> reqwest::Result<reqwest::Response> {
    client(async move { reqwest::get(url).await }).await
}

fn call(
    url: &str,
    accept: &'static str,
    tool: &'static str,
    arguments: Value,
) -> impl Future<Output = (u16, String)> + use<> {
    client(post(url.to_owned(), accept, tool, arguments))
}

async fn post(url: String, accept: &str, tool: &str, arguments: Value) -> (u16, String) {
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
                "io.modelcontextprotocol/clientCapabilities": {
                    "extensions": { "io.modelcontextprotocol/tasks": {} }
                },
                "progressToken": "p"
            } }
        }))
        .send()
        .await
        .unwrap();
    (reply.status().as_u16(), reply.text().await.unwrap())
}

const STREAM: &str = "application/json, text/event-stream";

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

async fn shutdown_lets_a_request_finish_and_then_refuses_connections() {
    let (server, url) = serve().await;
    let running = call(&url, STREAM, "slow", json!({}));
    let runtime = turul_rt::RuntimeHandle::current();
    runtime
        .sleep_until(runtime.now() + Duration::from_millis(100))
        .await;
    server.shutdown().await;
    let (status, body) = running.await;
    assert_eq!(status, 200);
    assert!(body.contains("done"), "{body}");
    assert!(get(url).await.is_err(), "still accepting");
}

async fn a_refusal_carries_cors_headers_and_an_unknown_path_is_404() {
    let (server, url) = serve().await;
    let refused = get(url.clone()).await.unwrap();
    assert_eq!(refused.status(), 405);
    assert!(
        refused
            .headers()
            .contains_key("access-control-allow-origin")
    );
    let other = get(url.replace("/mcp", "/other")).await.unwrap();
    assert_eq!(other.status(), 404);
    server.shutdown().await;
}

/// Tasks workers run on the server's own scope, not in the request that made them.
#[cfg(feature = "ext-tasks")]
async fn a_task_runs_after_its_request_and_is_read_back() {
    use turul_mcp_ext_tasks::{InMemoryTaskStore, TaskStore};
    let store = std::sync::Arc::new(InMemoryTaskStore::new());
    let (server, url) = server(
        McpServer::builder()
            .name("serve-tasks")
            .version("0.5.0")
            .with_ext_tasks(store.clone())
            .ext_task_tool_required(Slow::default()),
    )
    .await;
    let (status, body) = call(&url, "application/json", "slow", json!({})).await;
    assert_eq!(status, 200, "{body}");
    let reply: Value = serde_json::from_str(&body).unwrap();
    let id = reply["result"]["taskId"].as_str().expect(&body).to_owned();
    assert_eq!(reply["result"]["status"], "working", "{body}");

    let runtime = turul_rt::RuntimeHandle::current();
    let done = async {
        loop {
            let task = store.get(&id, None).await.unwrap().expect("the task");
            if task.status.is_terminal() {
                break task;
            }
            runtime
                .sleep_until(runtime.now() + Duration::from_millis(20))
                .await;
        }
    };
    let task = runtime
        .timeout(Duration::from_secs(5), done)
        .await
        .expect("the worker finishes");
    assert!(task.result.expect("a result").to_string().contains("done"));
    server.shutdown().await;
}
async fn shutdown_ends_a_listen_stream_with_its_result() {
    let (server, url) = serve().await;
    let mut listening = client(async move {
        reqwest::Client::new()
            .post(url)
            .header("Accept", "application/json, text/event-stream")
            .header("MCP-Protocol-Version", "2026-07-28")
            .header("Mcp-Method", "subscriptions/listen")
            .json(&json!({
                "jsonrpc": "2.0", "id": 7, "method": "subscriptions/listen",
                "params": { "notifications": {}, "_meta": {
                    "io.modelcontextprotocol/protocolVersion": "2026-07-28",
                    "io.modelcontextprotocol/clientInfo": { "name": "test", "version": "1" },
                    "io.modelcontextprotocol/clientCapabilities": {}
                } }
            }))
            .send()
            .await
            .unwrap()
    })
    .await;
    assert_eq!(listening.status().as_u16(), 200);
    let (mut listening, ack) = client(async move {
        let ack = listening.chunk().await.unwrap().unwrap();
        (listening, ack)
    })
    .await;
    assert!(String::from_utf8_lossy(&ack).contains("subscriptions/acknowledged"));

    let rest = client(async move {
        let mut text = String::new();
        while let Some(chunk) = listening.chunk().await.unwrap() {
            text.push_str(&String::from_utf8_lossy(&chunk));
        }
        text
    });
    let started = std::time::Instant::now();
    server.shutdown().await;
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "an open listen stream held shutdown for {:?}",
        started.elapsed()
    );

    let rest = rest.await;
    let last = rest
        .lines()
        .rev()
        .find_map(|l| l.strip_prefix("data: "))
        .expect("a message after the acknowledgement");
    let last: Value = serde_json::from_str(last).unwrap();
    assert_eq!(last["id"], json!(7), "{rest}");
    assert_eq!(last["result"]["resultType"], "complete", "{rest}");
    assert_eq!(
        last["result"]["_meta"]["io.modelcontextprotocol/subscriptionId"],
        json!(7),
        "{rest}"
    );
}

#[derive(McpTool, Clone, Default)]
#[tool(name = "stuck", description = "Never answers in time", output = String)]
struct Stuck {}

impl Stuck {
    async fn execute(&self, _session: Option<SessionContext>) -> McpResult<String> {
        let runtime = turul_rt::RuntimeHandle::current();
        runtime
            .sleep_until(runtime.now() + Duration::from_secs(60))
            .await;
        Ok("late".into())
    }
}

/// A request still running when the grace ends is answered with an error, not dropped.
async fn shutdown_answers_a_request_that_outlasts_the_grace(accept: &'static str) {
    let (server, url) = server(
        McpServer::builder()
            .name("serve-cut")
            .version("0.5.0")
            .tool(Stuck::default())
            .shutdown_grace(Duration::from_millis(500)),
    )
    .await;
    let answer = call(&url, accept, "stuck", json!({}));
    let runtime = turul_rt::RuntimeHandle::current();
    runtime
        .sleep_until(runtime.now() + Duration::from_millis(200))
        .await;

    let started = std::time::Instant::now();
    server.shutdown().await;
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "shutdown took {:?}",
        started.elapsed()
    );

    let (status, body) = answer.await;
    let message = if accept == STREAM {
        assert_eq!(status, 200, "{body}");
        body.lines()
            .rev()
            .find_map(|l| l.strip_prefix("data: "))
            .expect("a last message")
    } else {
        assert_eq!(status, 503, "{body}");
        &body
    };
    let message: Value = serde_json::from_str(message).unwrap();
    assert_eq!(message["error"]["code"], -32603, "{body}");
    assert_eq!(
        message["error"]["message"], "server shutting down",
        "{body}"
    );
    assert_eq!(message["id"], 1, "{body}");
}

mod on_tokio {
    #[cfg(feature = "ext-tasks")]
    #[turul_rt::test(runtime = turul_rt_tokio::Runtime, worker_threads = 2)]
    async fn a_task_runs_after_its_request_and_is_read_back() {
        super::a_task_runs_after_its_request_and_is_read_back().await;
    }

    #[turul_rt::test(runtime = turul_rt_tokio::Runtime, worker_threads = 2)]
    async fn shutdown_ends_a_listen_stream_with_its_result() {
        super::shutdown_ends_a_listen_stream_with_its_result().await;
    }

    #[turul_rt::test(runtime = turul_rt_tokio::Runtime, worker_threads = 2)]
    async fn shutdown_answers_an_outlasting_json_request() {
        super::shutdown_answers_a_request_that_outlasts_the_grace("application/json").await;
    }

    #[turul_rt::test(runtime = turul_rt_tokio::Runtime, worker_threads = 2)]
    async fn shutdown_answers_an_outlasting_stream_request() {
        super::shutdown_answers_a_request_that_outlasts_the_grace(super::STREAM).await;
    }

    #[turul_rt::test(runtime = turul_rt_tokio::Runtime, worker_threads = 2)]
    async fn a_tool_answers_as_json_and_as_a_stream() {
        super::a_tool_answers_as_json_and_as_a_stream().await;
    }

    #[turul_rt::test(runtime = turul_rt_tokio::Runtime, worker_threads = 2)]
    async fn shutdown_lets_a_request_finish_and_then_refuses_connections() {
        super::shutdown_lets_a_request_finish_and_then_refuses_connections().await;
    }

    #[turul_rt::test(runtime = turul_rt_tokio::Runtime, worker_threads = 2)]
    async fn a_refusal_carries_cors_headers_and_an_unknown_path_is_404() {
        super::a_refusal_carries_cors_headers_and_an_unknown_path_is_404().await;
    }
}

mod on_native {
    #[cfg(feature = "ext-tasks")]
    #[turul_rt::test(runtime = turul_rt_native::Runtime, worker_threads = 2)]
    async fn a_task_runs_after_its_request_and_is_read_back() {
        super::a_task_runs_after_its_request_and_is_read_back().await;
    }

    #[turul_rt::test(runtime = turul_rt_native::Runtime, worker_threads = 2)]
    async fn shutdown_ends_a_listen_stream_with_its_result() {
        super::shutdown_ends_a_listen_stream_with_its_result().await;
    }

    #[turul_rt::test(runtime = turul_rt_native::Runtime, worker_threads = 2)]
    async fn shutdown_answers_an_outlasting_json_request() {
        super::shutdown_answers_a_request_that_outlasts_the_grace("application/json").await;
    }

    #[turul_rt::test(runtime = turul_rt_native::Runtime, worker_threads = 2)]
    async fn shutdown_answers_an_outlasting_stream_request() {
        super::shutdown_answers_a_request_that_outlasts_the_grace(super::STREAM).await;
    }

    #[turul_rt::test(runtime = turul_rt_native::Runtime, worker_threads = 2)]
    async fn a_tool_answers_as_json_and_as_a_stream() {
        super::a_tool_answers_as_json_and_as_a_stream().await;
    }

    #[turul_rt::test(runtime = turul_rt_native::Runtime, worker_threads = 2)]
    async fn shutdown_lets_a_request_finish_and_then_refuses_connections() {
        super::shutdown_lets_a_request_finish_and_then_refuses_connections().await;
    }

    #[turul_rt::test(runtime = turul_rt_native::Runtime, worker_threads = 2)]
    async fn a_refusal_carries_cors_headers_and_an_unknown_path_is_404() {
        super::a_refusal_carries_cors_headers_and_an_unknown_path_is_404().await;
    }
}
