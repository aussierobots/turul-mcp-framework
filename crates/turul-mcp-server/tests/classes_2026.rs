//! The class each request and tool runs as, and where that puts it.
//!
//! A tool that names its thread tells which executor ran it: the native backend's compute
//! workers are called `turul-rt-native-compute-N`.
#![cfg(all(feature = "protocol-2026-07-28", feature = "ext-tasks"))]

mod support;

use std::collections::HashSet;
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use serde_json::{Value, json};
use turul_mcp_derive::McpTool;
use turul_mcp_ext_tasks::{InMemoryTaskStore, TaskStore};
use turul_mcp_server::middleware::{
    McpMiddleware, MiddlewareError, RequestContext, SessionInjection,
};
use turul_mcp_server::prelude::*;
use turul_mcp_server::{McpHandler, RunningMcpServer, SessionView, TaskClass};
use turul_rt::net::TcpListener;

fn thread_name() -> String {
    std::thread::current()
        .name()
        .unwrap_or_default()
        .to_string()
}

async fn pause(millis: u64) {
    let runtime = turul_rt::RuntimeHandle::current();
    runtime
        .sleep_until(runtime.now() + Duration::from_millis(millis))
        .await;
}

#[derive(McpTool, Clone, Default)]
#[tool(name = "here", description = "Names its thread", output = String)]
struct Here {}

impl Here {
    async fn execute(&self, _session: Option<SessionContext>) -> McpResult<String> {
        Ok(thread_name())
    }
}

#[derive(McpTool, Clone, Default)]
#[tool(name = "crunch", description = "Names its thread", output = String)]
struct Crunch {}

impl Crunch {
    async fn execute(&self, _session: Option<SessionContext>) -> McpResult<String> {
        Ok(thread_name())
    }
}

#[derive(McpTool, Clone, Default)]
#[tool(name = "crunch_task", description = "Names its thread, as a task", output = String)]
struct CrunchTask {}

impl CrunchTask {
    async fn execute(&self, _session: Option<SessionContext>) -> McpResult<String> {
        Ok(thread_name())
    }
}

/// Computes for a while without yielding.
#[derive(McpTool, Clone, Default)]
#[tool(name = "spin", description = "Holds its thread", output = String)]
struct Spin {}

impl Spin {
    async fn execute(&self, _session: Option<SessionContext>) -> McpResult<String> {
        std::thread::sleep(Duration::from_secs(2));
        Ok(thread_name())
    }
}

/// What the `linger` calls have done, as `"started:<key>"` and `"dropped:<key>"`.
static LINGERED: LazyLock<Mutex<HashSet<String>>> = LazyLock::new(Mutex::default);

struct Dropped(String);

impl Drop for Dropped {
    fn drop(&mut self) {
        LINGERED
            .lock()
            .unwrap()
            .insert(format!("dropped:{}", self.0));
    }
}

/// Waits until it is cancelled, and says when it was.
#[derive(McpTool, Clone, Default)]
#[tool(name = "linger", description = "Waits until cancelled", output = String)]
struct Linger {
    #[param(description = "Names the call")]
    key: String,
}

impl Linger {
    async fn execute(&self, _session: Option<SessionContext>) -> McpResult<String> {
        let _dropped = Dropped(self.key.clone());
        LINGERED
            .lock()
            .unwrap()
            .insert(format!("started:{}", self.key));
        pause(60_000).await;
        Ok("never".into())
    }
}

fn builder() -> McpServerBuilder {
    McpServer::builder()
        .name("classes")
        .version("0.5.0")
        .tool(Here::default())
        .tool(Crunch::default())
        .tool(Spin::default())
        .tool(Linger::default())
        .shutdown_grace(Duration::from_secs(5))
}

const CONTROL: [&str; 8] = [
    "server/discover",
    "tools/list",
    "resources/list",
    "resources/templates/list",
    "prompts/list",
    "tasks/get",
    "tasks/update",
    "tasks/cancel",
];

const USER: [&str; 11] = [
    "tools/call",
    "resources/read",
    "prompts/get",
    "completion/complete",
    "notifications/cancelled",
    "notifications/resources/list_changed",
    "notifications/resources/updated",
    "notifications/tools/list_changed",
    "notifications/prompts/list_changed",
    "notifications/resources/listChanged",
    "notifications/tools/listChanged",
];

/// A method registered later has to be given a class here before this passes again.
#[test]
fn every_registered_method_has_its_class() {
    let server = builder()
        .with_ext_tasks(Arc::new(InMemoryTaskStore::new()))
        .with_completion()
        .with_resources()
        .build()
        .unwrap();
    let registered = server.registered_methods();
    for method in &registered {
        let expected = if CONTROL.contains(&method.as_str()) {
            TaskClass::Control
        } else if USER.contains(&method.as_str()) || method == "notifications/prompts/listChanged" {
            TaskClass::User
        } else {
            panic!("{method} has no class")
        };
        assert_eq!(server.class_of(method, None), expected, "{method}");
    }
    for method in CONTROL {
        assert!(
            registered.iter().any(|m| m == method),
            "{method} is not registered"
        );
    }
}

struct Own;

#[async_trait]
impl McpHandler for Own {
    async fn handle(&self, _params: Option<Value>) -> McpResult<Value> {
        Ok(json!({}))
    }

    fn supported_methods(&self) -> Vec<String> {
        vec!["tools/list".to_string(), "prompts/list".to_string()]
    }
}

#[test]
fn an_application_s_handler_over_a_protocol_method_is_user() {
    let server = builder().handler(Own).build().unwrap();
    assert_eq!(server.class_of("tools/list", None), TaskClass::User);
    assert_eq!(server.class_of("prompts/list", None), TaskClass::User);
    assert_eq!(server.class_of("resources/list", None), TaskClass::Control);
}

#[test]
fn a_tool_call_has_the_class_of_its_tool() {
    let of = |server: &McpServer, tool| server.class_of("tools/call", Some(tool));

    let server = builder()
        .tool_class("crunch", TaskClass::Cpu)
        .build()
        .unwrap();
    assert_eq!(of(&server, "crunch"), TaskClass::Cpu);
    assert_eq!(of(&server, "here"), TaskClass::User);

    let server = builder()
        .default_tool_class(TaskClass::Cpu)
        .tool_class("here", TaskClass::User)
        .build()
        .unwrap();
    assert_eq!(of(&server, "crunch"), TaskClass::Cpu);
    assert_eq!(of(&server, "here"), TaskClass::User);
}

#[test]
fn build_refuses_a_class_a_tool_cannot_have() {
    for class in [TaskClass::Control, TaskClass::Blocking] {
        assert!(builder().tool_class("here", class).build().is_err());
        assert!(builder().default_tool_class(class).build().is_err());
    }
    let unknown = builder().tool_class("nothing", TaskClass::Cpu).build();
    assert!(unknown.err().unwrap().to_string().contains("nothing"));
}

/// Runs `test` on the native backend with one worker for everything and one that computes.
fn with_a_compute_worker(test: impl Future<Output = ()>) {
    let options = turul_rt_native::Options::new().compute_workers(1);
    turul_rt_native::Runtime::multi_thread_with(options, 1)
        .unwrap()
        .block_on(test);
}

async fn serve(builder: McpServerBuilder) -> (RunningMcpServer, String) {
    let listener = TcpListener::bind(([127, 0, 0, 1], 0).into()).await.unwrap();
    let server = builder.build().unwrap().serve(listener).await.unwrap();
    let url = format!("http://{}/mcp", server.local_addr().unwrap());
    (server, url)
}

fn meta() -> Value {
    json!({
        "io.modelcontextprotocol/protocolVersion": "2026-07-28",
        "io.modelcontextprotocol/clientInfo": { "name": "test", "version": "1" },
        "io.modelcontextprotocol/clientCapabilities": {
            "extensions": { "io.modelcontextprotocol/tasks": {} }
        }
    })
}

/// Sends a request at once, from a Tokio runtime of its own; the future is its result.
fn rpc(url: &str, method: &'static str, mut params: Value) -> impl Future<Output = Value> + use<> {
    static TOKIO: LazyLock<tokio::runtime::Runtime> =
        LazyLock::new(|| tokio::runtime::Runtime::new().unwrap());
    let url = url.to_owned();
    params["_meta"] = meta();
    let (reply, answered) = tokio::sync::oneshot::channel();
    TOKIO.spawn(async move {
        let mut request = reqwest::Client::new()
            .post(url)
            .header("Accept", "application/json")
            .header("MCP-Protocol-Version", "2026-07-28")
            .header("Mcp-Method", method);
        if method == "tools/call" {
            request = request.header("Mcp-Name", params["name"].as_str().unwrap());
        }
        let body: Value = request
            .json(&json!({ "jsonrpc": "2.0", "id": 1, "method": method, "params": params }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        reply.send(body).ok();
    });
    async {
        let body = answered.await.expect("the client task panicked");
        assert!(body.get("error").is_none(), "{body}");
        body["result"].clone()
    }
}

fn call(url: &str, tool: &str) -> impl Future<Output = Value> + use<> {
    rpc(url, "tools/call", json!({ "name": tool, "arguments": {} }))
}

#[test]
fn a_cpu_tool_runs_on_a_compute_worker() {
    with_a_compute_worker(async {
        let store = Arc::new(InMemoryTaskStore::new());
        let (server, url) = serve(
            builder()
                .with_ext_tasks(store.clone())
                .ext_task_tool_required(CrunchTask::default())
                .tool_class("crunch", TaskClass::Cpu)
                .tool_class("crunch_task", TaskClass::Cpu),
        )
        .await;

        let ran_on = call(&url, "crunch").await;
        assert!(ran_on.to_string().contains("native-compute"), "{ran_on}");
        let ran_on = call(&url, "here").await;
        assert!(!ran_on.to_string().contains("compute"), "{ran_on}");

        let task = call(&url, "crunch_task").await;
        let id = task["taskId"].as_str().unwrap().to_owned();
        let finished = loop {
            let task = store.get(&id, None).await.unwrap().unwrap();
            if task.status.is_terminal() {
                break task;
            }
            pause(20).await;
        };
        let ran_on = finished.result.unwrap().to_string();
        assert!(ran_on.contains("native-compute"), "{ran_on}");
        server.shutdown().await;
    });
}

#[test]
fn the_protocol_is_answered_while_every_compute_worker_is_busy() {
    with_a_compute_worker(async {
        let (server, url) = serve(
            builder()
                .with_ext_tasks(Arc::new(InMemoryTaskStore::new()))
                .ext_task_tool_required(CrunchTask::default())
                .tool_class("spin", TaskClass::Cpu)
                .tool_class("crunch_task", TaskClass::Cpu),
        )
        .await;
        let spinning = call(&url, "spin");
        pause(200).await;

        let started = Instant::now();
        // Creating the task does not wait for the compute worker its tool needs.
        let task = call(&url, "crunch_task").await;
        let id = task["taskId"].clone();
        let read = rpc(&url, "tasks/get", json!({ "taskId": id })).await;
        assert_eq!(read["status"], "working", "{read}");
        rpc(&url, "tasks/cancel", json!({ "taskId": id })).await;
        rpc(&url, "tools/list", json!({})).await;
        assert!(
            started.elapsed() < Duration::from_secs(1),
            "answered after {:?}",
            started.elapsed()
        );

        assert!(spinning.await.to_string().contains("native-compute"));
        server.shutdown().await;
    });
}

/// Records the task a request is being handled in.
struct Before(Arc<Mutex<Option<tokio::task::Id>>>);

#[async_trait]
impl McpMiddleware for Before {
    async fn before_dispatch(
        &self,
        _ctx: &mut RequestContext<'_>,
        _session: Option<&dyn SessionView>,
        _injection: &mut SessionInjection,
    ) -> Result<(), MiddlewareError> {
        *self.0.lock().unwrap() = tokio::task::try_id();
        Ok(())
    }
}

#[derive(McpTool, Clone, Default)]
#[tool(name = "task_id", description = "Names its task", output = String)]
struct TaskId {}

impl TaskId {
    async fn execute(&self, _session: Option<SessionContext>) -> McpResult<String> {
        Ok(format!("{:?}", tokio::task::try_id()))
    }
}

// Tokio task ids show where each part ran, so this one stays on Tokio.
#[turul_rt::test(runtime = turul_rt_tokio::Runtime, worker_threads = 2)]
async fn a_backend_with_no_classes_moves_nothing() {
    let before = Arc::new(Mutex::new(None));
    let (server, url) = serve(
        builder()
            .tool(TaskId::default())
            .tool_class("task_id", TaskClass::Cpu)
            .middleware(Arc::new(Before(before.clone()))),
    )
    .await;
    let ran_in = call(&url, "task_id").await;
    let handled_in = format!("{:?}", before.lock().unwrap().expect("a task"));
    assert!(
        ran_in.to_string().contains(&handled_in),
        "{ran_in} {handled_in}"
    );
    server.shutdown().await;
}

async fn until(what: String) {
    let waited = Instant::now();
    while !LINGERED.lock().unwrap().contains(&what) {
        assert!(waited.elapsed() < Duration::from_secs(3), "not {what}");
        pause(10).await;
    }
}

/// Sends a `linger` call, closes the connection once the tool runs, and expects it to stop.
async fn closing_the_connection_cancels(key: &'static str, accept: &'static str) {
    use std::io::Write;
    let (server, url) = serve(builder().tool_class("linger", TaskClass::Cpu)).await;
    let addr = server.local_addr().unwrap();
    let mut meta = meta();
    meta["progressToken"] = json!("p");
    let body = json!({
        "jsonrpc": "2.0", "id": 1, "method": "tools/call",
        "params": { "name": "linger", "arguments": { "key": key }, "_meta": meta }
    })
    .to_string();
    let mut socket = std::net::TcpStream::connect(addr).unwrap();
    write!(
        socket,
        "POST /mcp HTTP/1.1\r\nHost: {addr}\r\nContent-Type: application/json\r\n\
         Accept: {accept}\r\nMCP-Protocol-Version: 2026-07-28\r\nMcp-Method: tools/call\r\n\
         Mcp-Name: linger\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    )
    .unwrap();

    until(format!("started:{key}")).await;
    assert!(!LINGERED.lock().unwrap().contains(&format!("dropped:{key}")));
    drop(socket);
    until(format!("dropped:{key}")).await;
    drop((server, url));
}

#[test]
fn closing_the_connection_cancels_a_moved_call_answered_as_json() {
    with_a_compute_worker(closing_the_connection_cancels("json", "application/json"));
}

#[test]
fn closing_the_connection_cancels_a_moved_call_answered_as_a_stream() {
    with_a_compute_worker(closing_the_connection_cancels(
        "stream",
        "application/json, text/event-stream",
    ));
}
