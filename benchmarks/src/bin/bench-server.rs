//! The server the baselines measure. Prints `listening ADDR` when it is ready.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use serde_json::{Value, json};
use turul_http_mcp_server::notification_bridge::SharedNotificationBroadcaster;
use turul_mcp_bench::{PROGRESS_EVENTS, wall_us};
use turul_mcp_builders::{PromptBuilder, ResourceBuilder};
use turul_mcp_derive::McpTool;
use turul_mcp_ext_tasks::InMemoryTaskStore;
use turul_mcp_protocol::completion::{
    CompleteArgument, CompleteRequest, CompleteResult, CompletionReference, CompletionResult,
    PromptReference,
};
use turul_mcp_server::prelude::*;
use turul_rpc::JsonRpcNotification;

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

/// `BENCH_BACKEND=native` serves on the native backend, Tokio otherwise.
fn main() -> Result<(), Box<dyn std::error::Error>> {
    match std::env::var("BENCH_BACKEND").as_deref() {
        Err(_) | Ok("tokio") => on_tokio(),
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
    let server = McpServer::builder()
        .name("bench")
        .version(env!("CARGO_PKG_VERSION"))
        .tool(Echo::default())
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
        })
        .build()?;
    println!("listening {addr}");
    let mut running = server.serve(listener).await?;
    Err(running.failed().await.into())
}
