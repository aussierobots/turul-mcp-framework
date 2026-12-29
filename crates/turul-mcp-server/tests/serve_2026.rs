//! The server on `turul-http`, over real connections: `McpServer::serve` and `shutdown`.
#![cfg(feature = "protocol-2026-07-28")]

mod support;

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
/// Opens a listen stream with request id 7 and returns, once it is acknowledged, what it
/// sends from then until it ends.
async fn listen(url: String) -> impl Future<Output = String> {
    let mut listening = client(async move {
        reqwest::Client::new()
            .post(url)
            .header("Accept", STREAM)
            .header("MCP-Protocol-Version", "2026-07-28")
            .header("Mcp-Method", "subscriptions/listen")
            .json(&json!({
                "jsonrpc": "2.0", "id": 7, "method": "subscriptions/listen",
                "params": { "notifications": {}, "_meta": meta() }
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

    client(async move {
        let mut text = String::new();
        while let Some(chunk) = listening.chunk().await.unwrap() {
            text.push_str(&String::from_utf8_lossy(&chunk));
        }
        text
    })
}

fn meta() -> Value {
    json!({
        "io.modelcontextprotocol/protocolVersion": "2026-07-28",
        "io.modelcontextprotocol/clientInfo": { "name": "test", "version": "1" },
        "io.modelcontextprotocol/clientCapabilities": {}
    })
}

/// The last message of an event stream.
fn last_message(stream: &str) -> Value {
    let last = stream
        .lines()
        .rev()
        .find_map(|l| l.strip_prefix("data: "))
        .unwrap_or_else(|| panic!("no message: {stream}"));
    serde_json::from_str(last).unwrap()
}

fn assert_listen_result(stream: &str) {
    let last = last_message(stream);
    assert_eq!(last["id"], json!(7), "{stream}");
    assert_eq!(last["result"]["resultType"], "complete", "{stream}");
    assert_eq!(
        last["result"]["_meta"]["io.modelcontextprotocol/subscriptionId"],
        json!(7),
        "{stream}"
    );
}

/// The JSON-RPC error a server that is shutting down answers with.
fn assert_shutting_down(body: &str, id: Value) {
    let message: Value = serde_json::from_str(body).unwrap_or_else(|e| panic!("{e}: {body}"));
    assert_eq!(message["error"]["code"], -32603, "{body}");
    assert_eq!(
        message["error"]["message"], "server shutting down",
        "{body}"
    );
    assert_eq!(message.get("id"), Some(&id), "{body}");
}

async fn pause(millis: u64) {
    let runtime = turul_rt::RuntimeHandle::current();
    runtime
        .sleep_until(runtime.now() + Duration::from_millis(millis))
        .await;
}

fn assert_quick(started: std::time::Instant) {
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "shutdown took {:?}",
        started.elapsed()
    );
}

async fn shutdown_ends_a_listen_stream_with_its_result() {
    let (server, url) = serve().await;
    let rest = listen(url).await;
    let started = std::time::Instant::now();
    server.shutdown().await;
    assert_quick(started);
    assert_listen_result(&rest.await);
}

/// An application's own HTTP server over the handler of a started MCP server.
async fn hosted(
    builder: McpServerBuilder,
) -> (RunningMcpServer, turul_http::hyper::Server, String) {
    let listener = TcpListener::bind(([127, 0, 0, 1], 0).into()).await.unwrap();
    let running = builder.build().unwrap().start().await.unwrap();
    let http = turul_http::hyper::Server::builder()
        .listener(listener)
        .handler(running.handler())
        .config(turul_http::hyper::Config::default())
        .build()
        .unwrap();
    let url = format!("http://{}/mcp", http.local_addr());
    (running, http, url)
}

fn tools(grace: Duration) -> McpServerBuilder {
    McpServer::builder()
        .name("serve-hosted")
        .version("0.5.0")
        .tool(Echo::default())
        .tool(Slow::default())
        .tool(Stuck::default())
        .shutdown_grace(grace)
}

async fn a_hosted_server_shuts_down_beside_the_application_s_own() {
    let (running, http, url) = hosted(tools(Duration::from_millis(500))).await;
    let rest = listen(url.clone()).await;
    let answer = call(&url, "application/json", "stuck", json!({}));
    pause(200).await;

    let started = std::time::Instant::now();
    futures::future::join(running.shutdown(), http.shutdown(Duration::from_secs(10))).await;
    assert_quick(started);

    assert_listen_result(&rest.await);
    let (status, body) = answer.await;
    assert_eq!(status, 503, "{body}");
    assert_shutting_down(&body, json!(1));
}

async fn shutting_down_a_hosted_server_waits_for_its_requests() {
    let (running, http, url) = hosted(tools(Duration::from_secs(10))).await;
    let answer = call(&url, "application/json", "slow", json!({}));
    pause(100).await;

    let started = std::time::Instant::now();
    running.shutdown().await;
    assert!(
        started.elapsed() >= Duration::from_millis(100),
        "returned while a request was running"
    );
    assert_quick(started);

    let (status, body) = answer.await;
    assert_eq!(status, 200, "{body}");
    assert!(body.contains("done"), "{body}");
    http.shutdown(Duration::from_secs(1)).await;
}

/// The application may still hold the handler and serve it.
async fn a_handler_that_outlives_its_server_answers_503(dropped: bool) {
    let (running, http, url) = hosted(tools(Duration::from_secs(10))).await;
    if dropped {
        drop(running);
    } else {
        running.shutdown().await;
    }
    let (status, body) = call(&url, "application/json", "echo", json!({ "text": "hi" })).await;
    assert_eq!(status, 503, "{body}");
    assert_shutting_down(&body, Value::Null);
    http.shutdown(Duration::from_secs(1)).await;
}

async fn a_request_still_being_read_is_refused_at_shutdown() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let (server, _) = server(tools(Duration::from_secs(10))).await;
    let addr = server.local_addr().unwrap();
    let mut sending = client(async move {
        let mut socket = tokio::net::TcpStream::connect(addr).await.unwrap();
        let request = format!(
            "POST /mcp HTTP/1.1\r\nHost: {addr}\r\nContent-Type: application/json\r\n\
             Accept: application/json\r\nMCP-Protocol-Version: 2026-07-28\r\n\
             Mcp-Method: tools/call\r\nMcp-Name: echo\r\nContent-Length: 400\r\n\r\n{{\"jsonrpc\":"
        );
        socket.write_all(request.as_bytes()).await.unwrap();
        socket
    })
    .await;
    pause(200).await;
    let answer = client(async move {
        let mut bytes = Vec::new();
        let mut chunk = [0; 1024];
        while let Ok(read @ 1..) = sending.read(&mut chunk).await {
            bytes.extend_from_slice(&chunk[..read]);
        }
        String::from_utf8(bytes).unwrap()
    });

    let started = std::time::Instant::now();
    server.shutdown().await;
    assert_quick(started);

    let answer = answer.await;
    assert!(answer.starts_with("HTTP/1.1 503"), "{answer}");
    let body = answer.split("\r\n\r\n").nth(1).expect("a body");
    assert_shutting_down(body, Value::Null);
}

/// Records that it ran to its end, a while after its 202 has gone.
struct Marks(std::sync::Arc<std::sync::atomic::AtomicBool>);

#[async_trait::async_trait]
impl turul_mcp_server::McpHandler for Marks {
    async fn handle(&self, _params: Option<Value>) -> McpResult<Value> {
        pause(300).await;
        self.0.store(true, std::sync::atomic::Ordering::SeqCst);
        Ok(Value::Null)
    }

    fn supported_methods(&self) -> Vec<String> {
        vec!["notifications/test/marked".to_string()]
    }
}

async fn a_notification_handler_has_the_grace() {
    let ran = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let (server, url) = server(tools(Duration::from_secs(10)).handler(Marks(ran.clone()))).await;
    let status = client(async move {
        reqwest::Client::new()
            .post(url)
            .header("Accept", "application/json")
            .header("MCP-Protocol-Version", "2026-07-28")
            .header("Mcp-Method", "notifications/test/marked")
            .json(&json!({
                "jsonrpc": "2.0", "method": "notifications/test/marked",
                "params": { "_meta": meta() }
            }))
            .send()
            .await
            .unwrap()
            .status()
            .as_u16()
    })
    .await;
    assert_eq!(status, 202);

    server.shutdown().await;
    assert!(
        ran.load(std::sync::atomic::Ordering::SeqCst),
        "shutdown did not wait for the handler"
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
    #[turul_rt::test(runtime = crate::support::Runtime, worker_threads = 2)]
    async fn a_hosted_server_shuts_down_beside_the_application_s_own() {
        super::a_hosted_server_shuts_down_beside_the_application_s_own().await;
    }

    #[turul_rt::test(runtime = crate::support::Runtime, worker_threads = 2)]
    async fn shutting_down_a_hosted_server_waits_for_its_requests() {
        super::shutting_down_a_hosted_server_waits_for_its_requests().await;
    }

    #[turul_rt::test(runtime = crate::support::Runtime, worker_threads = 2)]
    async fn a_handler_answers_503_after_shutdown() {
        super::a_handler_that_outlives_its_server_answers_503(false).await;
    }

    #[turul_rt::test(runtime = crate::support::Runtime, worker_threads = 2)]
    async fn a_handler_answers_503_after_its_server_is_dropped() {
        super::a_handler_that_outlives_its_server_answers_503(true).await;
    }

    #[turul_rt::test(runtime = crate::support::Runtime, worker_threads = 2)]
    async fn a_request_still_being_read_is_refused_at_shutdown() {
        super::a_request_still_being_read_is_refused_at_shutdown().await;
    }

    #[turul_rt::test(runtime = crate::support::Runtime, worker_threads = 2)]
    async fn a_notification_handler_has_the_grace() {
        super::a_notification_handler_has_the_grace().await;
    }

    #[cfg(feature = "ext-tasks")]
    #[turul_rt::test(runtime = crate::support::Runtime, worker_threads = 2)]
    async fn a_task_runs_after_its_request_and_is_read_back() {
        super::a_task_runs_after_its_request_and_is_read_back().await;
    }

    #[turul_rt::test(runtime = crate::support::Runtime, worker_threads = 2)]
    async fn shutdown_ends_a_listen_stream_with_its_result() {
        super::shutdown_ends_a_listen_stream_with_its_result().await;
    }

    #[turul_rt::test(runtime = crate::support::Runtime, worker_threads = 2)]
    async fn shutdown_answers_an_outlasting_json_request() {
        super::shutdown_answers_a_request_that_outlasts_the_grace("application/json").await;
    }

    #[turul_rt::test(runtime = crate::support::Runtime, worker_threads = 2)]
    async fn shutdown_answers_an_outlasting_stream_request() {
        super::shutdown_answers_a_request_that_outlasts_the_grace(super::STREAM).await;
    }

    #[turul_rt::test(runtime = crate::support::Runtime, worker_threads = 2)]
    async fn a_tool_answers_as_json_and_as_a_stream() {
        super::a_tool_answers_as_json_and_as_a_stream().await;
    }

    #[turul_rt::test(runtime = crate::support::Runtime, worker_threads = 2)]
    async fn shutdown_lets_a_request_finish_and_then_refuses_connections() {
        super::shutdown_lets_a_request_finish_and_then_refuses_connections().await;
    }

    #[turul_rt::test(runtime = crate::support::Runtime, worker_threads = 2)]
    async fn a_refusal_carries_cors_headers_and_an_unknown_path_is_404() {
        super::a_refusal_carries_cors_headers_and_an_unknown_path_is_404().await;
    }
}

mod on_native {
    #[turul_rt::test(runtime = turul_rt_native::Runtime, worker_threads = 2)]
    async fn a_hosted_server_shuts_down_beside_the_application_s_own() {
        super::a_hosted_server_shuts_down_beside_the_application_s_own().await;
    }

    #[turul_rt::test(runtime = turul_rt_native::Runtime, worker_threads = 2)]
    async fn shutting_down_a_hosted_server_waits_for_its_requests() {
        super::shutting_down_a_hosted_server_waits_for_its_requests().await;
    }

    #[turul_rt::test(runtime = turul_rt_native::Runtime, worker_threads = 2)]
    async fn a_handler_answers_503_after_shutdown() {
        super::a_handler_that_outlives_its_server_answers_503(false).await;
    }

    #[turul_rt::test(runtime = turul_rt_native::Runtime, worker_threads = 2)]
    async fn a_handler_answers_503_after_its_server_is_dropped() {
        super::a_handler_that_outlives_its_server_answers_503(true).await;
    }

    #[turul_rt::test(runtime = turul_rt_native::Runtime, worker_threads = 2)]
    async fn a_request_still_being_read_is_refused_at_shutdown() {
        super::a_request_still_being_read_is_refused_at_shutdown().await;
    }

    #[turul_rt::test(runtime = turul_rt_native::Runtime, worker_threads = 2)]
    async fn a_notification_handler_has_the_grace() {
        super::a_notification_handler_has_the_grace().await;
    }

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
