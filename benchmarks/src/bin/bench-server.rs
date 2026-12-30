//! The server the baselines measure. Prints `listening ADDR` when it is ready.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};

use serde_json::{Value, json};
use turul_http::hyper::{Client, ClientConfig};
use turul_http::{Body, HttpClient, Request, SendOptions, TcpConnector};
use turul_http_mcp_server::notification_bridge::SharedNotificationBroadcaster;
use turul_mcp_bench::{PROGRESS_EVENTS, wall_us};
use turul_mcp_builders::{PromptBuilder, ResourceBuilder};
use turul_mcp_derive::McpTool;
use turul_mcp_ext_tasks::InMemoryTaskStore;
use turul_mcp_protocol::completion::{
    CompleteArgument, CompleteRequest, CompleteResult, CompletionReference, CompletionResult,
    PromptReference,
};
use turul_mcp_server::TaskClass;
use turul_mcp_server::prelude::*;
use turul_rpc::JsonRpcNotification;
use turul_rt::net::Net;

/// When each cancelled `wait` call was dropped, by its nonce.
static DROPPED: Mutex<Option<HashMap<String, u64>>> = Mutex::new(None);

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

/// The same work as `echo`, run as a task when the client declares the extension.
#[derive(McpTool, Clone, Default)]
#[tool(name = "job", description = "Returns its text", output = String)]
struct Job {
    #[param(description = "Text to return")]
    text: String,
}

impl Job {
    async fn execute(&self, _session: Option<SessionContext>) -> McpResult<String> {
        Ok(self.text.clone())
    }
}

#[derive(McpTool, Clone, Default)]
#[tool(name = "stream", description = "Sends progress, then returns", output = String)]
struct Stream {}

impl Stream {
    async fn execute(&self, session: Option<SessionContext>) -> McpResult<String> {
        let session = session.ok_or_else(|| McpError::tool_execution("no session"))?;
        for i in 1..=PROGRESS_EVENTS {
            session
                .notify_request_progress(i as f64, Some(PROGRESS_EVENTS as f64))
                .await;
        }
        Ok("done".into())
    }
}

/// Calls `echo` on the server at `BENCH_PEER` over a connection it keeps, as a tool that
/// waits on another service does.
#[derive(McpTool, Clone, Default)]
#[tool(name = "fetch", description = "Calls another server", output = String)]
struct Fetch {
    #[param(description = "Text the other server returns")]
    text: String,
}

/// The client of `fetch`, made on the runtime that serves.
static PEER: OnceLock<(Client<TcpConnector<Net>>, String)> = OnceLock::new();

impl Fetch {
    async fn execute(&self, _session: Option<SessionContext>) -> McpResult<String> {
        let failed = |e: &dyn std::fmt::Display| McpError::tool_execution(&e.to_string());
        let (client, url) = PEER
            .get()
            .ok_or_else(|| McpError::tool_execution("no peer"))?;
        let call = json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {
            "name": "echo", "arguments": { "text": self.text }, "_meta": {
                "io.modelcontextprotocol/protocolVersion": "2026-07-28",
                "io.modelcontextprotocol/clientInfo": { "name": "bench", "version": "0" },
                "io.modelcontextprotocol/clientCapabilities": {} } } });
        let request = Request::post(url.as_str())
            .header("content-type", "application/json")
            .header("accept", "application/json, text/event-stream")
            .header("mcp-protocol-version", "2026-07-28")
            .header("mcp-method", "tools/call")
            .header("mcp-name", "echo")
            .body(Body::from(call.to_string()))
            .map_err(|e| failed(&e))?;
        let response = client
            .send(request, SendOptions::default())
            .await
            .map_err(|e| failed(&e))?;
        let body = response.into_body().collect(64 * 1024).await;
        let reply: Value =
            serde_json::from_slice(&body.map_err(|e| failed(&e))?).map_err(|e| failed(&e))?;
        reply["result"]["content"][0]["text"]
            .as_str()
            .filter(|text| text.contains(&self.text))
            .map(|_| self.text.clone())
            .ok_or_else(|| McpError::tool_execution(&format!("the peer answered {reply}")))
    }
}

/// About a millisecond of work that does not yield.
#[derive(McpTool, Clone, Default)]
#[tool(name = "compute", description = "Computes, then returns", output = String)]
struct Compute {}

/// Steps of [`Compute`], each a few dependent instructions.
const COMPUTE_STEPS: u64 = 1_300_000;

fn work() -> u64 {
    let mut x = 0x2545_f491_4f6c_dd1d_u64;
    for _ in 0..COMPUTE_STEPS {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        x = std::hint::black_box(x);
    }
    x
}

/// `BENCH_TUNED=1` runs `compute` as each backend advises for work that does not yield.
fn tuned() -> bool {
    std::env::var("BENCH_TUNED").as_deref() == Ok("1")
}

impl Compute {
    async fn execute(&self, _session: Option<SessionContext>) -> McpResult<String> {
        let on_tokio = std::env::var("BENCH_BACKEND").as_deref() != Ok("native");
        let result = if tuned() && on_tokio {
            tokio::task::block_in_place(work)
        } else {
            work()
        };
        Ok(if result == 0 { "zero" } else { "computed" }.into())
    }
}

/// Reports that it runs, then waits to be cancelled.
#[derive(McpTool, Clone, Default)]
#[tool(name = "wait", description = "Waits to be cancelled", output = String)]
struct Wait {
    #[param(description = "Names this call for `dropped`")]
    nonce: String,
}

struct RecordDrop(String);

impl Drop for RecordDrop {
    fn drop(&mut self) {
        let now = wall_us();
        DROPPED
            .lock()
            .expect("dropped lock")
            .get_or_insert_default()
            .insert(std::mem::take(&mut self.0), now);
    }
}

impl Wait {
    async fn execute(&self, session: Option<SessionContext>) -> McpResult<String> {
        let _record = RecordDrop(self.nonce.clone());
        let session = session.ok_or_else(|| McpError::tool_execution("no session"))?;
        session.notify_request_progress(1.0, None).await;
        std::future::pending().await
    }
}

#[derive(McpTool, Clone, Default)]
#[tool(name = "dropped", description = "When each `wait` call was dropped", output = Value)]
struct Dropped {}

impl Dropped {
    async fn execute(&self, _session: Option<SessionContext>) -> McpResult<Value> {
        Ok(json!(*DROPPED.lock().expect("dropped lock")))
    }
}

/// Sends one stamped notification to every `subscriptions/listen` stream.
#[derive(McpTool, Clone, Default)]
#[tool(name = "broadcast", description = "Notifies every listener", output = String)]
struct Broadcast {}

impl Broadcast {
    async fn execute(&self, session: Option<SessionContext>) -> McpResult<String> {
        let broadcaster = session
            .as_ref()
            .and_then(|s| s.broadcaster.as_ref())
            .and_then(|any| any.downcast_ref::<SharedNotificationBroadcaster>())
            .ok_or_else(|| McpError::tool_execution("no broadcaster"))?
            .clone();
        let params = HashMap::from([("sentUs".to_string(), json!(wall_us()))]);
        broadcaster
            .broadcast_to_all_sessions(JsonRpcNotification::new_with_object_params(
                "notifications/tools/list_changed".to_string(),
                params,
            ))
            .await
            .map_err(|e| McpError::tool_execution(&e.to_string()))?;
        Ok("sent".into())
    }
}

struct Languages {
    reference: CompletionReference,
    argument: CompleteArgument,
}

impl HasCompletionMetadata for Languages {
    fn method(&self) -> &str {
        "completion/complete"
    }
    fn reference(&self) -> &CompletionReference {
        &self.reference
    }
}

impl HasCompletionContext for Languages {
    fn argument(&self) -> &CompleteArgument {
        &self.argument
    }
}

impl HasCompletionHandling for Languages {}

#[async_trait::async_trait]
impl turul_mcp_server::McpCompletion for Languages {
    async fn complete(&self, request: CompleteRequest) -> McpResult<CompleteResult> {
        let prefix = &request.params.argument.value;
        let values = ["python", "ruby", "rust"]
            .into_iter()
            .filter(|language| language.starts_with(prefix.as_str()))
            .map(str::to_owned)
            .collect();
        Ok(CompleteResult::new(CompletionResult::new(values)))
    }
}

/// `BENCH_BACKEND=native` serves on the native backend, Tokio otherwise. With `BENCH_TUNED=1`
/// the native backend has compute workers and `compute` runs on them.
fn main() -> Result<(), Box<dyn std::error::Error>> {
    match std::env::var("BENCH_BACKEND").as_deref() {
        Err(_) | Ok("tokio") => on_tokio(),
        Ok("native") if tuned() => {
            let options = turul_rt_native::Options::new().compute_workers(4);
            turul_rt_native::Runtime::multi_thread_with(options, 4)?.block_on(serve())
        }
        Ok("native") => on_native(),
        Ok(other) => Err(format!("BENCH_BACKEND is `tokio` or `native`, not `{other}`").into()),
    }
}

#[turul_rt::main(backend = "tokio")]
async fn on_tokio() -> Result<(), Box<dyn std::error::Error>> {
    serve().await
}

// Tokio takes its worker count from TOKIO_WORKER_THREADS, which run.py sets to 4.
#[turul_rt::main(backend = "native", worker_threads = 4)]
async fn on_native() -> Result<(), Box<dyn std::error::Error>> {
    serve().await
}

async fn serve() -> Result<(), Box<dyn std::error::Error>> {
    let listener = turul_rt::net::TcpListener::bind(([127, 0, 0, 1], 0).into()).await?;
    let addr = listener.local_addr()?;
    if let Ok(url) = std::env::var("BENCH_PEER") {
        // As many idle connections as the load has, so that none is opened while measuring.
        let config = ClientConfig {
            max_idle_per_authority: 128,
            ..ClientConfig::default()
        };
        let client = Client::builder()
            .connector(TcpConnector::new(Net::current()?))
            .config(config)
            .build()?;
        PEER.set((client, url)).map_err(|_| "a second peer")?;
    }
    let mut builder = McpServer::builder()
        .name("bench")
        .version(env!("CARGO_PKG_VERSION"))
        .tool(Echo::default())
        .tool(Fetch::default())
        .tool(Compute::default())
        .tool(Stream::default())
        .tool(Wait::default())
        .tool(Dropped::default())
        .tool(Broadcast::default())
        .with_ext_tasks(Arc::new(InMemoryTaskStore::new()))
        .ext_task_tool(Job::default())
        .resource(
            ResourceBuilder::new("bench://text")
                .name("text")
                .description("A short text")
                .text_content("text")
                .build()?,
        )
        .prompt(
            PromptBuilder::new("review")
                .description("Reviews code in one language")
                .string_argument("language", "The language")
                .template_user_message("Review this {language} code")
                .build()?,
        )
        .completion_provider(Languages {
            reference: CompletionReference::Prompt(PromptReference::new("review")),
            argument: CompleteArgument::new("language", ""),
        });
    if tuned() {
        builder = builder.tool_class("compute", TaskClass::Cpu);
    }
    let server = builder.build()?;
    println!("listening {addr}");
    let mut running = server.serve(listener).await?;
    Err(running.failed().await.into())
}
