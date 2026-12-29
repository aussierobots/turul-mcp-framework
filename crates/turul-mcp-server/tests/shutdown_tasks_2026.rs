//! What `shutdown` does to tasks: a running one gets the grace, what is left becomes
//! `failed`, and no task is created once it has begun.
#![cfg(all(feature = "protocol-2026-07-28", feature = "ext-tasks"))]

mod support;

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::Duration;

use serde_json::{Value, json};
use turul_mcp_derive::McpTool;
use turul_mcp_ext_tasks::v2026_07_28::traits::{InputDelivery, TaskStoreError};
use turul_mcp_ext_tasks::{
    InMemoryTaskStore, RetentionPolicy, SweepReport, TaskState, TaskStatus, TaskStore,
};
use turul_mcp_protocol::input_required::InputRequests;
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

/// What the next write of a kind does.
#[derive(Clone, Copy, Default, PartialEq)]
enum Fault {
    #[default]
    None,
    RefuseOnce,
    Hang,
}

/// The in-memory store, with writes that can be made to fail.
#[derive(Default)]
struct Store {
    inner: InMemoryTaskStore,
    create: Mutex<Fault>,
    complete: Mutex<Fault>,
    fail: Mutex<Fault>,
    created: AtomicUsize,
}

impl Store {
    fn faulty(complete: Fault, fail: Fault) -> Arc<Self> {
        Arc::new(Self {
            complete: Mutex::new(complete),
            fail: Mutex::new(fail),
            ..Self::default()
        })
    }
}

async fn strike(fault: &Mutex<Fault>) -> Result<(), TaskStoreError> {
    let now = {
        let mut fault = fault.lock().unwrap();
        let now = *fault;
        if now == Fault::RefuseOnce {
            *fault = Fault::None;
        }
        now
    };
    match now {
        Fault::None => Ok(()),
        Fault::RefuseOnce => Err(TaskStoreError::Backend("unavailable".to_string())),
        Fault::Hang => std::future::pending().await,
    }
}

#[async_trait::async_trait]
impl TaskStore for Store {
    async fn create(&self, state: TaskState) -> Result<(), TaskStoreError> {
        self.created.fetch_add(1, Ordering::SeqCst);
        strike(&self.create).await?;
        self.inner.create(state).await
    }

    async fn get(
        &self,
        task_id: &str,
        owner: Option<&str>,
    ) -> Result<Option<TaskState>, TaskStoreError> {
        self.inner.get(task_id, owner).await
    }

    async fn complete(&self, task_id: &str, result: Value) -> Result<TaskState, TaskStoreError> {
        strike(&self.complete).await?;
        self.inner.complete(task_id, result).await
    }

    async fn fail(&self, task_id: &str, error: Value) -> Result<TaskState, TaskStoreError> {
        strike(&self.fail).await?;
        self.inner.fail(task_id, error).await
    }

    async fn cancel(
        &self,
        task_id: &str,
        owner: Option<&str>,
    ) -> Result<Option<TaskState>, TaskStoreError> {
        self.inner.cancel(task_id, owner).await
    }

    async fn require_input(
        &self,
        task_id: &str,
        requests: InputRequests,
        request_state: Option<String>,
    ) -> Result<TaskState, TaskStoreError> {
        self.inner
            .require_input(task_id, requests, request_state)
            .await
    }

    async fn provide_input(
        &self,
        task_id: &str,
        owner: Option<&str>,
        responses: std::collections::HashMap<String, Value>,
    ) -> Result<InputDelivery, TaskStoreError> {
        self.inner.provide_input(task_id, owner, responses).await
    }

    async fn sweep(
        &self,
        now: chrono::DateTime<chrono::Utc>,
        policy: &RetentionPolicy,
    ) -> Result<SweepReport, TaskStoreError> {
        self.inner.sweep(now, policy).await
    }
}

/// Holds its thread, so cancelling it takes no effect until it returns.
#[derive(McpTool, Clone, Default)]
#[tool(name = "block", description = "Never yields", output = String)]
struct Block {}

impl Block {
    async fn execute(&self, _session: Option<SessionContext>) -> McpResult<String> {
        std::thread::sleep(Duration::from_secs(3));
        Ok("unblocked".into())
    }
}

/// A plain tool that never answers, which keeps `shutdown` in its grace.
#[derive(McpTool, Clone, Default)]
#[tool(name = "hold", description = "Never answers in time", output = String)]
struct Hold {}

impl Hold {
    async fn execute(&self, _session: Option<SessionContext>) -> McpResult<String> {
        pause(60_000).await;
        Ok("late".into())
    }
}

fn tools(store: Arc<Store>, grace: Duration) -> McpServerBuilder {
    McpServer::builder()
        .name("shutdown-tasks")
        .version("0.5.0")
        .with_ext_tasks(store)
        .ext_task_tool_required(Wait::default())
        .ext_task_tool_required(Ask::default())
        .ext_task_tool_required(Block::default())
        .tool(Hold::default())
        .shutdown_grace(grace)
}

struct Started {
    server: RunningMcpServer,
    store: Arc<Store>,
    url: String,
}

async fn serve(grace: Duration) -> Started {
    serve_with(Arc::new(Store::default()), grace).await
}

async fn serve_with(store: Arc<Store>, grace: Duration) -> Started {
    let listener = TcpListener::bind(([127, 0, 0, 1], 0).into()).await.unwrap();
    let server = tools(store.clone(), grace)
        .build()
        .unwrap()
        .serve(listener)
        .await
        .unwrap();
    let url = format!("http://{}/mcp", server.local_addr().unwrap());
    Started { server, store, url }
}

/// Calls a tool; the request is sent at once, and the answer is awaited with the future.
fn call(
    url: &str,
    accept: &'static str,
    tool: &'static str,
    arguments: Value,
) -> impl Future<Output = (u16, String)> + use<> {
    let url = url.to_owned();
    // The client runs on a Tokio runtime of its own, whatever the server runs on.
    static TOKIO: LazyLock<tokio::runtime::Runtime> =
        LazyLock::new(|| tokio::runtime::Runtime::new().unwrap());
    let (reply, answered) = tokio::sync::oneshot::channel();
    TOKIO.spawn(async move {
        let response = reqwest::Client::new()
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
                        "extensions": { "io.modelcontextprotocol/tasks": {} },
                        "elicitation": {}
                    },
                    "progressToken": "p"
                } }
            }))
            .send()
            .await
            .unwrap();
        let status = response.status().as_u16();
        reply.send((status, response.text().await.unwrap())).ok();
    });
    async { answered.await.expect("the client task panicked") }
}

/// Calls a tool and returns the id of the task it became.
async fn start_task(url: &str, tool: &'static str, arguments: Value) -> String {
    let (_, body) = call(url, "application/json", tool, arguments).await;
    let reply: Value = serde_json::from_str(&body).unwrap();
    reply["result"]["taskId"]
        .as_str()
        .unwrap_or_else(|| panic!("no task: {body}"))
        .to_owned()
}

async fn read(store: &Store, id: &str) -> TaskState {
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

/// The store is unavailable for the one write that would mark the task `failed`.
async fn a_refused_failure_is_written_again() {
    let store = Store::faulty(Fault::None, Fault::RefuseOnce);
    let Started { server, store, url } = serve_with(store, Duration::from_millis(300)).await;
    let id = start_task(&url, "wait", json!({ "millis": 60_000 })).await;

    server.shutdown().await;

    let task = read(&store, &id).await;
    assert_eq!(task.status, TaskStatus::Failed, "{task:?}");
}

/// A worker's result is refused, which leaves a task nobody is working on.
async fn a_task_whose_result_was_refused_is_failed() {
    let store = Store::faulty(Fault::RefuseOnce, Fault::None);
    let Started { server, store, url } = serve_with(store, Duration::from_secs(10)).await;
    let id = start_task(&url, "wait", json!({ "millis": 300 })).await;

    server.shutdown().await;

    let task = read(&store, &id).await;
    assert_eq!(task.status, TaskStatus::Failed, "{task:?}");
}

async fn shutdown_returns_when_the_store_hangs() {
    let store = Store::faulty(Fault::Hang, Fault::Hang);
    let Started { server, url, .. } = serve_with(store, Duration::from_millis(300)).await;
    start_task(&url, "wait", json!({ "millis": 50 })).await;
    start_task(&url, "wait", json!({ "millis": 60_000 })).await;

    let started = std::time::Instant::now();
    server.shutdown().await;
    assert!(
        started.elapsed() < Duration::from_secs(10),
        "shutdown took {:?}",
        started.elapsed()
    );
}

async fn shutdown_returns_when_a_creation_hangs() {
    let store = Arc::new(Store::default());
    *store.create.lock().unwrap() = Fault::Hang;
    let Started { server, url, .. } = serve_with(store, Duration::from_millis(300)).await;
    let answer = call(&url, "application/json", "wait", json!({ "millis": 1 }));
    pause(200).await;

    let started = std::time::Instant::now();
    server.shutdown().await;
    assert!(
        started.elapsed() < Duration::from_secs(10),
        "shutdown took {:?}",
        started.elapsed()
    );
    let (status, body) = answer.await;
    assert_eq!(status, 503, "{body}");
}

async fn a_tool_that_never_yields_does_not_hold_shutdown() {
    let Started { server, store, url } = serve(Duration::from_millis(300)).await;
    let id = start_task(&url, "block", json!({})).await;
    pause(100).await;

    let started = std::time::Instant::now();
    server.shutdown().await;
    assert!(
        started.elapsed() < Duration::from_millis(2500),
        "shutdown took {:?}",
        started.elapsed()
    );
    assert_eq!(read(&store, &id).await.status, TaskStatus::Failed);
}

/// Another instance, sharing the store, cancels a task whose worker waits for input here.
async fn a_task_cancelled_elsewhere_stays_cancelled_and_holds_nothing_up() {
    let Started { server, store, url } = serve(Duration::from_secs(30)).await;
    let id = start_task(&url, "ask", json!({})).await;
    while read(&store, &id).await.status != TaskStatus::InputRequired {
        pause(20).await;
    }
    store.cancel(&id, None).await.unwrap();
    // Long enough for the worker to have seen it and gone.
    pause(1500).await;

    let started = std::time::Instant::now();
    server.shutdown().await;
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "shutdown waited {:?} for a worker that had gone",
        started.elapsed()
    );
    assert_eq!(read(&store, &id).await.status, TaskStatus::Cancelled);
}

async fn no_task_is_created_once_shutdown_has_begun() {
    let store = Arc::new(Store::default());
    let listener = TcpListener::bind(([127, 0, 0, 1], 0).into()).await.unwrap();
    let running = tools(store.clone(), Duration::from_secs(2))
        .build()
        .unwrap()
        .start()
        .await
        .unwrap();
    // The application's own server, which still accepts while the MCP server stops.
    let http = turul_http::hyper::Server::builder()
        .listener(listener)
        .handler(running.handler())
        .config(turul_http::hyper::Config::default())
        .build()
        .unwrap();
    let url = format!("http://{}/mcp", http.local_addr());
    let held = call(&url, "application/json", "hold", json!({}));
    pause(200).await;

    let refused = async {
        pause(100).await;
        for accept in ["application/json", "application/json, text/event-stream"] {
            let (status, body) = call(&url, accept, "wait", json!({ "millis": 1 })).await;
            let message = if accept == "application/json" {
                assert_eq!(status, 503, "{body}");
                body.as_str()
            } else {
                assert_eq!(status, 200, "{body}");
                body.lines()
                    .rev()
                    .find_map(|l| l.strip_prefix("data: "))
                    .expect("a last message")
            };
            let message: Value = serde_json::from_str(message).unwrap();
            assert_eq!(message["id"], 1, "{body}");
            assert_eq!(message["error"]["code"], -32603, "{body}");
            assert_eq!(
                message["error"]["message"], "server shutting down",
                "{body}"
            );
        }
    };
    futures::future::join(running.shutdown(), refused).await;
    assert_eq!(
        store.created.load(Ordering::SeqCst),
        0,
        "a task was written"
    );
    held.await;
    http.shutdown(Duration::from_secs(1)).await;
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

            #[turul_rt::test(runtime = $runtime, worker_threads = 2)]
            async fn a_refused_failure_is_written_again() {
                super::a_refused_failure_is_written_again().await;
            }

            #[turul_rt::test(runtime = $runtime, worker_threads = 2)]
            async fn a_task_whose_result_was_refused_is_failed() {
                super::a_task_whose_result_was_refused_is_failed().await;
            }

            #[turul_rt::test(runtime = $runtime, worker_threads = 2)]
            async fn shutdown_returns_when_the_store_hangs() {
                super::shutdown_returns_when_the_store_hangs().await;
            }

            #[turul_rt::test(runtime = $runtime, worker_threads = 2)]
            async fn shutdown_returns_when_a_creation_hangs() {
                super::shutdown_returns_when_a_creation_hangs().await;
            }

            #[turul_rt::test(runtime = $runtime, worker_threads = 4)]
            async fn a_tool_that_never_yields_does_not_hold_shutdown() {
                super::a_tool_that_never_yields_does_not_hold_shutdown().await;
            }

            #[turul_rt::test(runtime = $runtime, worker_threads = 2)]
            async fn a_task_cancelled_elsewhere_stays_cancelled_and_holds_nothing_up() {
                super::a_task_cancelled_elsewhere_stays_cancelled_and_holds_nothing_up().await;
            }

            #[turul_rt::test(runtime = $runtime, worker_threads = 2)]
            async fn no_task_is_created_once_shutdown_has_begun() {
                super::no_task_is_created_once_shutdown_has_begun().await;
            }
        }
    };
}

on!(on_tokio, turul_rt_tokio::Runtime);
on!(on_native, turul_rt_native::Runtime);
