//! What `shutdown` does to tasks: a running one gets the grace, what is left becomes
//! `failed`, and no task is created once it has begun.
#![cfg(all(feature = "protocol-2026-07-28", feature = "ext-tasks"))]

use std::sync::{Arc, LazyLock};
use std::time::Duration;

use serde_json::{Value, json};
use turul_mcp_derive::McpTool;
use turul_mcp_ext_tasks::{InMemoryTaskStore, TaskState, TaskStatus, TaskStore};
use turul_mcp_server::RunningMcpServer;
use turul_mcp_server::prelude::*;
use turul_rt::net::TcpListener;

async fn pause(millis: u64) {
    let runtime = turul_rt::RuntimeHandle::current();
    runtime
        .sleep_until(runtime.now() + Duration::from_millis(millis))
        .await;
}

#[derive(McpTool, Clone, Default)]
#[tool(name = "wait", description = "Answers after a wait", output = String)]
struct Wait {
    #[param(description = "How long to wait")]
    millis: u64,
}

impl Wait {
    async fn execute(&self, _session: Option<SessionContext>) -> McpResult<String> {
        pause(self.millis).await;
        Ok("done".into())
    }
}

#[derive(McpTool, Clone, Default)]
#[tool(name = "ask", description = "Waits for an approval that never comes", output = String)]
struct Ask {}

impl Ask {
    async fn execute(&self, _session: Option<SessionContext>) -> McpResult<String> {
        use turul_mcp_protocol::elicitation::{ElicitRequest, ElicitationSchema};
        use turul_mcp_protocol::input_required::{InputRequest, InputRequests};

        let mut requests = InputRequests::new();
        requests.insert(
            "approval".to_string(),
            InputRequest::Elicit(ElicitRequest::new_form(
                "Approve?",
                ElicitationSchema::new(),
            )),
        );
        Err(McpError::InputRequired {
            input_requests: Some(requests),
            request_state: None,
        })
    }
}

struct Started {
    server: RunningMcpServer,
    store: Arc<InMemoryTaskStore>,
    url: String,
}

async fn serve(grace: Duration) -> Started {
    let store = Arc::new(InMemoryTaskStore::new());
    let listener = TcpListener::bind(([127, 0, 0, 1], 0).into()).await.unwrap();
    let server = McpServer::builder()
        .name("shutdown-tasks")
        .version("0.5.0")
        .with_ext_tasks(store.clone())
        .ext_task_tool_required(Wait::default())
        .ext_task_tool_required(Ask::default())
        .shutdown_grace(grace)
        .build()
        .unwrap()
        .serve(listener)
        .await
        .unwrap();
    let url = format!("http://{}/mcp", server.local_addr().unwrap());
    Started { server, store, url }
}

/// Calls a tool and returns the id of the task it became.
async fn start_task(url: &str, tool: &'static str, arguments: Value) -> String {
    let url = url.to_owned();
    // The client runs on a Tokio runtime of its own, whatever the server runs on.
    static TOKIO: LazyLock<tokio::runtime::Runtime> =
        LazyLock::new(|| tokio::runtime::Runtime::new().unwrap());
    let (reply, answered) = tokio::sync::oneshot::channel();
    TOKIO.spawn(async move {
        let body: Value = reqwest::Client::new()
            .post(url)
            .header("Accept", "application/json")
            .header("MCP-Protocol-Version", "2026-07-28")
            .header("Mcp-Method", "tools/call")
            .header("Mcp-Name", tool)
            .json(&json!({
                "jsonrpc": "2.0", "id": 1, "method": "tools/call",
                "params": { "name": tool, "arguments": arguments, "_meta": {
                    "io.modelcontextprotocol/protocolVersion": "2026-07-28",
                    "io.modelcontextprotocol/clientInfo": { "name": "test", "version": "1" },
                    "io.modelcontextprotocol/clientCapabilities": {
                        "extensions": { "io.modelcontextprotocol/tasks": {} },
                        "elicitation": {}
                    }
                } }
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        reply.send(body).ok();
    });
    let body = answered.await.unwrap();
    body["result"]["taskId"]
        .as_str()
        .unwrap_or_else(|| panic!("no task: {body}"))
        .to_owned()
}

async fn read(store: &InMemoryTaskStore, id: &str) -> TaskState {
    store.get(id, None).await.unwrap().expect("the task")
}

async fn a_task_that_finishes_in_the_grace_keeps_its_result() {
    let Started { server, store, url } = serve(Duration::from_secs(10)).await;
    let id = start_task(&url, "wait", json!({ "millis": 300 })).await;

    server.shutdown().await;

    let task = read(&store, &id).await;
    assert_eq!(task.status, TaskStatus::Completed, "{task:?}");
}

async fn a_task_that_outlasts_the_grace_is_failed() {
    let Started { server, store, url } = serve(Duration::from_millis(500)).await;
    let id = start_task(&url, "wait", json!({ "millis": 60_000 })).await;

    let started = std::time::Instant::now();
    server.shutdown().await;
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "shutdown took {:?}",
        started.elapsed()
    );

    let task = read(&store, &id).await;
    assert_eq!(task.status, TaskStatus::Failed, "{task:?}");
    let error = task.error.expect("why it failed");
    assert_eq!(error["code"], -32603, "{error}");
    assert_eq!(error["message"], "server shut down", "{error}");
}

async fn a_task_waiting_for_input_is_failed_without_using_up_the_grace() {
    let Started { server, store, url } = serve(Duration::from_secs(30)).await;
    let id = start_task(&url, "ask", json!({})).await;
    while read(&store, &id).await.status != TaskStatus::InputRequired {
        pause(20).await;
    }

    let started = std::time::Instant::now();
    server.shutdown().await;
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "shutdown waited {:?} for a person",
        started.elapsed()
    );

    let task = read(&store, &id).await;
    assert_eq!(task.status, TaskStatus::Failed, "{task:?}");
}

macro_rules! on {
    ($module:ident, $runtime:ty) => {
        mod $module {
            #[turul_rt::test(runtime = $runtime, worker_threads = 2)]
            async fn a_task_that_finishes_in_the_grace_keeps_its_result() {
                super::a_task_that_finishes_in_the_grace_keeps_its_result().await;
            }

            #[turul_rt::test(runtime = $runtime, worker_threads = 2)]
            async fn a_task_that_outlasts_the_grace_is_failed() {
                super::a_task_that_outlasts_the_grace_is_failed().await;
            }

            #[turul_rt::test(runtime = $runtime, worker_threads = 2)]
            async fn a_task_waiting_for_input_is_failed_without_using_up_the_grace() {
                super::a_task_waiting_for_input_is_failed_without_using_up_the_grace().await;
            }
        }
    };
}

on!(on_tokio, turul_rt_tokio::Runtime);
on!(on_native, turul_rt_native::Runtime);
