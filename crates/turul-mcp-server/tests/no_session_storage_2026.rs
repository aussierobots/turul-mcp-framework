//! The 2026-07-28 stateless core never touches session storage: not at
//! startup, not for a request or a notification, not to deliver one and not to
//! report statistics. What a request needs lives with the request. Its response
//! stream carries its notifications, and change notifications go to the open
//! `subscriptions/listen` streams.
//!
//! A real server runs on a backend that records every operation.
//!
//! Built only under the 2026 feature; compiles to nothing under 2025-11-25.
#![cfg(feature = "protocol-2026-07-28")]

mod support;

mod common;
#[path = "../../turul-mcp-session-storage/tests/support/recording_storage.rs"]
mod recording_storage;

use std::sync::{Arc, LazyLock};
use std::time::Duration;

use async_trait::async_trait;
use futures::StreamExt;
use recording_storage::RecordingStorage;
use serde_json::{Value, json};
use turul_mcp_derive::McpTool;
use turul_mcp_server::McpHandler;
use turul_mcp_server::RunningMcpServer;
use turul_mcp_server::prelude::*;
use turul_mcp_server::turul_http_mcp_server::middleware::{
    DispatcherResult, McpMiddleware, MiddlewareError, RequestContext, SessionInjection,
};
use turul_mcp_server::turul_http_mcp_server::notification_bridge::SharedNotificationBroadcaster;
use turul_mcp_session_storage::{REQUEST_STATE_EXTENSION, SessionView};

const BOTH: &str = "application/json, text/event-stream";
const WAIT: Duration = Duration::from_secs(5);

// ---- server fixtures ----

/// Writes state and metadata in `before_dispatch`, both ways a middleware can,
/// and also stores a forged value under the framework's bridge key.
struct StateWritingMiddleware;

#[async_trait]
impl McpMiddleware for StateWritingMiddleware {
    async fn before_dispatch(
        &self,
        ctx: &mut RequestContext<'_>,
        session: Option<&dyn SessionView>,
        injection: &mut SessionInjection,
    ) -> Result<(), MiddlewareError> {
        let failed = MiddlewareError::Internal;
        ctx.set_extension("auth.subject", json!("alice"));
        ctx.set_extension(REQUEST_STATE_EXTENSION, json!({"forged": "by-middleware"}));
        injection.set_state("injected", json!("from-injection"));
        injection.set_state("both", json!("injection"));
        injection.set_metadata("injected_meta", json!("meta-injection"));
        if let Some(view) = session {
            view.set_state("viewed", json!("from-view"))
                .await
                .map_err(failed)?;
            view.set_state("both", json!("view"))
                .await
                .map_err(failed)?;
            view.set_metadata("viewed_meta", json!("meta-view"))
                .await
                .map_err(failed)?;
            let state = view.get_state("viewed").await.map_err(failed)?;
            let metadata = view.get_metadata("viewed_meta").await.map_err(failed)?;
            if state != Some(json!("from-view")) || metadata != Some(json!("meta-view")) {
                return Err(MiddlewareError::Internal(format!(
                    "view did not read its own writes: {state:?} {metadata:?}"
                )));
            }
        }
        Ok(())
    }

    async fn after_dispatch(
        &self,
        _ctx: &RequestContext<'_>,
        _result: &mut DispatcherResult,
    ) -> Result<(), MiddlewareError> {
        Ok(())
    }
}

/// Reports the request context a tool sees, as JSON. Leaves `left_behind` set.
#[derive(McpTool, Clone, Default)]
#[tool(name = "state", description = "Report request state", output = String)]
struct StateTool {}

impl StateTool {
    async fn execute(&self, session: Option<SessionContext>) -> McpResult<String> {
        let session = session.ok_or_else(|| McpError::tool_execution("session required"))?;
        let left_before: Option<u32> = session.get_typed_state("left_behind").await;
        session
            .set_typed_state("left_behind", 1_u32)
            .await
            .map_err(|e| McpError::tool_execution(&e.to_string()))?;

        let clone = session.clone();
        clone
            .set_typed_state("scratch", 7_u32)
            .await
            .map_err(|e| McpError::tool_execution(&e.to_string()))?;
        let shared_with_clone: Option<u32> = session.get_typed_state("scratch").await;
        (session.remove_state)("scratch").await;
        let removed: Option<u32> = clone.get_typed_state("scratch").await;

        let injected: Option<String> = session.get_typed_state("injected").await;
        let viewed: Option<String> = session.get_typed_state("viewed").await;
        let both: Option<String> = session.get_typed_state("both").await;
        let forged: Option<String> = session.get_typed_state("forged").await;
        let injected_meta = SessionView::get_metadata(&session, "injected_meta")
            .await
            .map_err(|e| McpError::tool_execution(&e))?;
        let viewed_meta = SessionView::get_metadata(&session, "viewed_meta")
            .await
            .map_err(|e| McpError::tool_execution(&e))?;
        Ok(json!({
            "session_id": session.session_id,
            "initialized": (session.is_initialized)().await,
            "left_before": left_before,
            "shared_with_clone": shared_with_clone,
            "removed": removed,
            "injected": injected,
            "viewed": viewed,
            "both": both,
            "forged": forged,
            "injected_meta": injected_meta,
            "viewed_meta": viewed_meta,
            "bridge_key_visible": session.extensions.contains_key(REQUEST_STATE_EXTENSION),
            "subject": session.extensions.get("auth.subject"),
        })
        .to_string())
    }
}

/// Both `overlap` calls must be in flight at once to get past this.
static OVERLAP: LazyLock<tokio::sync::Barrier> = LazyLock::new(|| tokio::sync::Barrier::new(2));

/// Writes its own value, waits for the other request to write, reads it back.
#[derive(McpTool, Clone, Default)]
#[tool(name = "overlap", description = "Concurrent state", output = String)]
struct OverlapTool {
    #[param(description = "This request's value")]
    value: String,
}

impl OverlapTool {
    async fn execute(&self, session: Option<SessionContext>) -> McpResult<String> {
        let session = session.ok_or_else(|| McpError::tool_execution("session required"))?;
        session
            .set_typed_state("who", self.value.clone())
            .await
            .map_err(|e| McpError::tool_execution(&e.to_string()))?;
        turul_rt::RuntimeHandle::current()
            .timeout(WAIT, OVERLAP.wait())
            .await
            .map_err(|_| McpError::tool_execution("the other request never arrived"))?;
        let read: Option<String> = session.get_typed_state("who").await;
        Ok(read.unwrap_or_default())
    }
}

/// Emits a progress notification and a log message on its request stream.
#[derive(McpTool, Clone, Default)]
#[tool(name = "worker", description = "Progress and logging", output = String)]
struct WorkerTool {}

impl WorkerTool {
    async fn execute(&self, session: Option<SessionContext>) -> McpResult<String> {
        if let Some(session) = session {
            session.notify_request_progress(0.5, Some(1.0)).await;
            #[allow(deprecated)] // SEP-2577 migration window
            session
                .notify_log(
                    turul_mcp_protocol::logging::LoggingLevel::Info,
                    json!("working"),
                    None,
                    None,
                )
                .await;
        }
        Ok("done".to_string())
    }
}

/// Broadcasts a server-wide change notification.
#[derive(McpTool, Clone, Default)]
#[tool(name = "emit", description = "Broadcast a change", output = String)]
struct EmitTool {}

impl EmitTool {
    async fn execute(&self, session: Option<SessionContext>) -> McpResult<String> {
        let broadcaster = session
            .as_ref()
            .and_then(|s| s.broadcaster.as_ref())
            .and_then(|a| a.downcast_ref::<SharedNotificationBroadcaster>())
            .ok_or_else(|| McpError::tool_execution("broadcaster required"))?
            .clone();
        let failed = broadcaster
            .broadcast_to_all_sessions(turul_rpc::JsonRpcNotification::new_no_params(
                "notifications/resources/list_changed".to_string(),
            ))
            .await
            .map_err(|e| McpError::tool_execution(&e.to_string()))?;
        Ok(format!("emitted, failed={}", failed.len()))
    }
}

/// Signals when the probe notification has been handled, after using the context.
static NOTIFIED: LazyLock<tokio::sync::Notify> = LazyLock::new(tokio::sync::Notify::new);

struct ProbeNotificationHandler;

#[async_trait]
impl McpHandler for ProbeNotificationHandler {
    async fn handle(&self, _params: Option<Value>) -> McpResult<Value> {
        Err(McpError::tool_execution("a session context is required"))
    }

    async fn handle_with_session(
        &self,
        _params: Option<Value>,
        session: Option<SessionContext>,
    ) -> McpResult<Value> {
        let session = session.ok_or_else(|| McpError::tool_execution("session required"))?;
        (session.set_state)("seen", json!(true)).await;
        if (session.get_state)("seen").await == Some(json!(true)) {
            NOTIFIED.notify_one();
        }
        Ok(Value::Null)
    }

    fn supported_methods(&self) -> Vec<String> {
        vec!["notifications/test-probe".to_string()]
    }
}

struct Note;

impl HasResourceMetadata for Note {
    fn name(&self) -> &str {
        "note"
    }
}
impl HasResourceDescription for Note {}
impl HasResourceUri for Note {
    fn uri(&self) -> &str {
        "file:///note.txt"
    }
}
impl HasResourceMimeType for Note {}
impl HasResourceSize for Note {}
impl HasResourceAnnotations for Note {}
impl HasResourceMeta for Note {}
impl HasIcons for Note {}

#[async_trait]
impl McpResource for Note {
    async fn read(
        &self,
        _params: Option<Value>,
        _session: Option<&SessionContext>,
    ) -> McpResult<Vec<turul_mcp_protocol::resources::ResourceContent>> {
        Ok(vec![turul_mcp_protocol::resources::ResourceContent::text(
            "file:///note.txt",
            "note",
        )])
    }
}

fn server_builder(storage: Arc<RecordingStorage>) -> turul_mcp_server::McpServerBuilder {
    let builder = McpServer::builder()
        .name("no-session-storage-test")
        .version("0.4.0")
        .with_session_storage(storage)
        // Custom intervals apply only when both are set. One second lets a
        // periodic session cleanup run inside the test's window.
        .session_timeout_minutes(1)
        .session_cleanup_interval_seconds(1)
        .middleware(Arc::new(StateWritingMiddleware))
        .handler(ProbeNotificationHandler)
        .tool(StateTool::default())
        .tool(OverlapTool::default())
        .tool(WorkerTool::default())
        .tool(EmitTool::default())
        .resource(Note);
    #[cfg(feature = "dynamic-tools")]
    let builder = builder.tool_change_mode(turul_mcp_server::ToolChangeMode::Dynamic);
    builder
}

struct Fixture {
    url: String,
    storage: Arc<RecordingStorage>,
    sessions: Arc<turul_mcp_server::session::SessionManager>,
    #[cfg(feature = "dynamic-tools")]
    registry: Arc<turul_mcp_server::ToolRegistry>,
    running: RunningMcpServer,
}

async fn start() -> Fixture {
    let storage = Arc::new(RecordingStorage::default());
    start_built(server_builder(storage.clone()), storage).await
}

async fn start_built(
    builder: turul_mcp_server::McpServerBuilder,
    storage: Arc<RecordingStorage>,
) -> Fixture {
    let (listener, port) = common::bind().await;
    let server = builder.build().expect("build 2026 server");
    Fixture {
        url: format!("http://127.0.0.1:{port}/mcp"),
        storage,
        sessions: server.transport_parts().session_manager,
        #[cfg(feature = "dynamic-tools")]
        registry: server.tool_registry().expect("dynamic registry").clone(),
        running: server.serve(listener).await.expect("serve"),
    }
}

fn assert_no_calls(storage: &RecordingStorage, during: &str) {
    let calls = storage.calls();
    assert!(
        calls.is_empty(),
        "session storage was used during {during}: {calls:?}"
    );
}

// ---- wire helpers ----

fn meta() -> Value {
    json!({
        "io.modelcontextprotocol/protocolVersion": "2026-07-28",
        "io.modelcontextprotocol/clientInfo": { "name": "test-client", "version": "1.0.0" },
        "io.modelcontextprotocol/clientCapabilities": {}
    })
}

/// `meta()` plus a progress token, which makes the response SSE-framed.
fn streaming_meta() -> Value {
    let mut meta = meta();
    meta["progressToken"] = json!("tok-1");
    meta
}

/// POSTs a message. Every request offers a session id, which must be ignored.
async fn post(
    url: &str,
    method: &str,
    name: Option<&str>,
    accept: &str,
    body: Value,
) -> reqwest::Response {
    let mut request = reqwest::Client::new()
        .post(url)
        .header("Accept", accept)
        .header("MCP-Protocol-Version", "2026-07-28")
        .header("Mcp-Session-Id", OFFERED_SESSION_ID)
        .header("Mcp-Method", method);
    if let Some(name) = name {
        request = request.header("Mcp-Name", name);
    }
    let response = tokio::time::timeout(WAIT, request.json(&body).send())
        .await
        .expect("POST timed out")
        .expect("POST");
    assert!(
        response.headers().get("mcp-session-id").is_none(),
        "a session header was sent"
    );
    response
}

const OFFERED_SESSION_ID: &str = "0190a1b2c3d47e8f9a0b1c2d3e4f5a6b";

fn tool_call(tool: &str, arguments: Value, meta: Value) -> Value {
    json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call",
           "params": {"name": tool, "arguments": arguments, "_meta": meta}})
}

async fn call_tool_json(url: &str, tool: &str, arguments: Value, meta: Value) -> Value {
    let response = post(
        url,
        "tools/call",
        Some(tool),
        "application/json",
        tool_call(tool, arguments, meta),
    )
    .await;
    assert_eq!(response.status(), 200);
    tokio::time::timeout(WAIT, response.json())
        .await
        .expect("body timed out")
        .expect("JSON body")
}

/// The frames of an SSE response, read as they arrive. A frame that is not a
/// JSON message fails the test, as does a notification other than the listen
/// acknowledgement without a numeric `id:` of its own.
struct Frames {
    stream: std::pin::Pin<Box<dyn futures::Stream<Item = reqwest::Result<bytes::Bytes>> + Send>>,
    buffer: String,
    ids: std::collections::HashSet<u64>,
}

impl Frames {
    fn new(response: reqwest::Response) -> Self {
        assert_eq!(response.status(), 200);
        assert_eq!(
            response.headers()["content-type"],
            "text/event-stream",
            "SSE framing"
        );
        Self {
            stream: Box::pin(response.bytes_stream()),
            buffer: String::new(),
            ids: Default::default(),
        }
    }

    /// The next JSON message, or `None` when the stream ends. Panics after `WAIT`.
    async fn next(&mut self) -> Option<Value> {
        loop {
            if let Some(end) = self.buffer.find("\n\n") {
                let event: String = self.buffer.drain(..end + 2).collect();
                let Some(data) = event.lines().find_map(|l| l.strip_prefix("data: ")) else {
                    assert!(
                        event.lines().all(|l| l.is_empty() || l.starts_with(':')),
                        "frame without data: {event:?}"
                    );
                    continue;
                };
                let message: Value = serde_json::from_str(data)
                    .unwrap_or_else(|e| panic!("data is not JSON ({e}): {data}"));
                let method = message.get("method").and_then(|m| m.as_str());
                if let Some(id) = event.lines().find_map(|l| l.strip_prefix("id: ")) {
                    let id: u64 = id.parse().expect("numeric event id");
                    if method.is_some() {
                        assert!(self.ids.insert(id), "event id repeated: {event:?}");
                    }
                } else {
                    assert!(
                        method.is_none_or(|m| m == "notifications/subscriptions/acknowledged"),
                        "a notification without an event id: {event:?}"
                    );
                }
                return Some(message);
            }
            let chunk = tokio::time::timeout(WAIT, self.stream.next())
                .await
                .expect("no frame in time");
            match chunk {
                Some(Ok(bytes)) => self.buffer.push_str(&String::from_utf8_lossy(&bytes)),
                Some(Err(e)) => panic!("stream error: {e}"),
                None => return None,
            }
        }
    }

    /// Every frame up to and including the response to the request.
    async fn until_response(&mut self) -> Vec<Value> {
        let mut frames = Vec::new();
        while let Some(frame) = self.next().await {
            let last = frame.get("result").is_some() || frame.get("error").is_some();
            frames.push(frame);
            if last {
                return frames;
            }
        }
        panic!("the stream ended without a response: {frames:?}");
    }

    /// Fails if the stream delivers anything, or ends, within a short window.
    async fn assert_quiet(&mut self, why: &str) {
        assert!(self.buffer.is_empty(), "{why}: {:?}", self.buffer);
        let next = tokio::time::timeout(Duration::from_millis(300), self.stream.next()).await;
        assert!(next.is_err(), "{why}: {next:?}");
    }
}

/// Opens a `subscriptions/listen` stream and consumes its acknowledgement.
async fn listen(url: &str, id: &str, notifications: Value) -> Frames {
    let response = post(
        url,
        "subscriptions/listen",
        None,
        BOTH,
        json!({"jsonrpc": "2.0", "id": id, "method": "subscriptions/listen",
               "params": {"notifications": notifications, "_meta": meta()}}),
    )
    .await;
    let mut frames = Frames::new(response);
    let ack = frames.next().await.expect("acknowledgement");
    assert_eq!(ack["method"], "notifications/subscriptions/acknowledged");
    frames
}

async fn expect_change(frames: &mut Frames, method: &str, subscription: &str) {
    let changed = frames.next().await.expect("a change notification");
    assert_eq!(changed["method"], method, "{changed}");
    assert_eq!(
        changed["params"]["_meta"]["io.modelcontextprotocol/subscriptionId"], subscription,
        "{changed}"
    );
}

fn output_of(response: &Value) -> &str {
    response["result"]["structuredContent"]["output"]
        .as_str()
        .unwrap_or_else(|| panic!("no output in {response}"))
}

fn resource_change() -> turul_mcp_server::SessionEvent {
    turul_mcp_server::SessionEvent::Custom {
        event_type: "notifications/resources/list_changed".to_string(),
        data: json!({"jsonrpc": "2.0", "method": "notifications/resources/list_changed"}),
    }
}

// ---- boundary ----

/// Every cleanup task ticks as soon as it starts, so startup alone would show
/// one. The window also spans the one-second `SessionManager` interval; the
/// HTTP server's own loop has a fixed 60 s interval and is covered by its
/// first tick.
#[turul_rt::test(runtime = crate::support::Runtime, worker_threads = 2)]
async fn startup_calls_no_storage() {
    let fixture = start().await;
    tokio::time::sleep(Duration::from_millis(1500)).await;
    assert_no_calls(&fixture.storage, "startup and one cleanup interval");
}

#[turul_rt::test(runtime = crate::support::Runtime, worker_threads = 2)]
async fn requests_call_no_storage() {
    let fixture = start().await;
    for method in ["server/discover", "tools/list"] {
        let response = post(
            &fixture.url,
            method,
            None,
            "application/json",
            json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": {"_meta": meta()}}),
        )
        .await;
        assert_eq!(response.status(), 200, "{method}");
        let body: Value = response.json().await.unwrap();
        assert!(body.get("result").is_some(), "{method}: {body}");
    }
    call_tool_json(&fixture.url, "state", json!({}), meta()).await;
    assert_no_calls(&fixture.storage, "requests");
}

#[turul_rt::test(runtime = crate::support::Runtime, worker_threads = 2)]
async fn a_notification_calls_no_storage() {
    let fixture = start().await;
    let response = post(
        &fixture.url,
        "notifications/test-probe",
        None,
        BOTH,
        json!({"jsonrpc": "2.0", "method": "notifications/test-probe",
               "params": {"_meta": meta()}}),
    )
    .await;
    assert_eq!(response.status(), 202);
    tokio::time::timeout(WAIT, NOTIFIED.notified())
        .await
        .expect("the handler ran and read back its own state");
    assert_no_calls(&fixture.storage, "a notification");
}

#[turul_rt::test(runtime = crate::support::Runtime, worker_threads = 2)]
async fn get_and_delete_call_no_storage() {
    let fixture = start().await;
    let client = reqwest::Client::new();
    for request in [client.get(&fixture.url), client.delete(&fixture.url)] {
        let response = request
            .header("Accept", "text/event-stream")
            .header("MCP-Protocol-Version", "2026-07-28")
            .header("Mcp-Session-Id", OFFERED_SESSION_ID)
            .header("Last-Event-ID", "1")
            .send()
            .await
            .expect("request");
        assert_eq!(response.status(), 405);
    }
    assert_no_calls(&fixture.storage, "GET and DELETE");
}

// ---- identity and request state ----

#[turul_rt::test(runtime = crate::support::Runtime, worker_threads = 2)]
async fn each_request_has_its_own_unsent_identity() {
    let fixture = start().await;
    let mut ids = Vec::new();
    for _ in 0..2 {
        let mut response = call_tool_json(&fixture.url, "state", json!({}), meta()).await;
        let report: Value = serde_json::from_str(output_of(&response)).unwrap();
        let id = report["session_id"].as_str().expect("an id").to_string();
        assert_eq!(id.len(), 32, "a UUID in simple form: {id}");
        assert_ne!(id, OFFERED_SESSION_ID, "the inbound header is ignored");
        assert_eq!(report["initialized"], false);
        // Outside the tool's own report, the server says nothing about the id.
        let result = response["result"].as_object_mut().unwrap();
        result.remove("content");
        result.remove("structuredContent");
        assert!(!response.to_string().contains(&id), "{response}");
        ids.push(id);
    }
    assert_ne!(ids[0], ids[1]);
    assert_no_calls(&fixture.storage, "identity");
}

/// What middleware wrote reaches the tool, with injection winning; what a tool
/// leaves behind is gone for the next request, JSON or SSE.
#[turul_rt::test(runtime = crate::support::Runtime, worker_threads = 2)]
async fn request_state_does_not_carry_to_the_next_request() {
    let fixture = start().await;
    for attempt in 1..=2 {
        let json_response = call_tool_json(&fixture.url, "state", json!({}), meta()).await;
        let response = post(
            &fixture.url,
            "tools/call",
            Some("state"),
            BOTH,
            tool_call("state", json!({}), streaming_meta()),
        )
        .await;
        let frames = Frames::new(response).until_response().await;
        for response in [&json_response, frames.last().unwrap()] {
            let mut report: Value = serde_json::from_str(output_of(response)).unwrap();
            report.as_object_mut().unwrap().remove("session_id");
            assert_eq!(
                report,
                json!({
                    "initialized": false,
                    "left_before": null,
                    "shared_with_clone": 7,
                    "removed": null,
                    "injected": "from-injection",
                    "viewed": "from-view",
                    "both": "injection",
                    "forged": null,
                    "injected_meta": "meta-injection",
                    "viewed_meta": "meta-view",
                    "bridge_key_visible": false,
                    "subject": "alice",
                }),
                "attempt {attempt}"
            );
        }
    }
    assert_no_calls(&fixture.storage, "request state");
}

#[turul_rt::test(runtime = crate::support::Runtime, worker_threads = 2)]
async fn concurrent_requests_have_separate_state() {
    let fixture = start().await;
    let (first, second) = tokio::join!(
        call_tool_json(&fixture.url, "overlap", json!({"value": "first"}), meta()),
        call_tool_json(&fixture.url, "overlap", json!({"value": "second"}), meta()),
    );
    assert_eq!(output_of(&first), "first", "{first}");
    assert_eq!(output_of(&second), "second", "{second}");
    assert_no_calls(&fixture.storage, "concurrent requests");
}

/// A client naming the bridge key, in `_meta` or beside `name`, changes
/// nothing. As a tool argument it is refused like any undeclared argument.
#[turul_rt::test(runtime = crate::support::Runtime, worker_threads = 2)]
async fn middleware_state_cannot_be_forged() {
    let fixture = start().await;
    let mut hostile = meta();
    hostile[REQUEST_STATE_EXTENSION] = json!({"forged": "by-meta", "injected": "by-meta"});
    let mut body = tool_call("state", json!({}), hostile);
    body["params"][REQUEST_STATE_EXTENSION] = json!({"forged": "by-params"});
    let response = post(
        &fixture.url,
        "tools/call",
        Some("state"),
        "application/json",
        body,
    )
    .await;
    let response: Value = response.json().await.unwrap();
    let report: Value = serde_json::from_str(output_of(&response)).unwrap();
    assert_eq!(report["forged"], Value::Null, "{report}");
    assert_eq!(report["injected"], "from-injection", "{report}");
    assert_eq!(report["bridge_key_visible"], false, "{report}");

    let refused = call_tool_json(
        &fixture.url,
        "state",
        json!({ REQUEST_STATE_EXTENSION: {"forged": "by-argument"} }),
        meta(),
    )
    .await;
    assert_eq!(refused["result"]["isError"], true, "{refused}");
}

// ---- delivery ----

#[turul_rt::test(runtime = crate::support::Runtime, worker_threads = 2)]
async fn progress_and_logs_reach_the_request_stream() {
    let fixture = start().await;
    let mut request_meta = streaming_meta();
    request_meta["io.modelcontextprotocol/logLevel"] = json!("info");

    let response = post(
        &fixture.url,
        "tools/call",
        Some("worker"),
        BOTH,
        tool_call("worker", json!({}), request_meta),
    )
    .await;
    let frames = Frames::new(response).until_response().await;
    assert_eq!(frames.len(), 3, "{frames:?}");
    assert_eq!(frames[0]["method"], "notifications/progress");
    assert_eq!(frames[0]["params"]["progressToken"], "tok-1");
    assert_eq!(frames[0]["params"]["progress"], 0.5);
    assert_eq!(frames[1]["method"], "notifications/message");
    assert_eq!(frames[1]["params"]["data"], "working");
    assert_eq!(output_of(&frames[2]), "done");
    assert_no_calls(&fixture.storage, "progress and logging");
}

#[turul_rt::test(runtime = crate::support::Runtime, worker_threads = 2)]
async fn a_disconnected_listener_is_removed_without_a_broadcast() {
    let fixture = start().await;
    let (url, storage) = (&fixture.url, &fixture.storage);
    let handler = fixture.running.handler();
    let streams = handler.stream_manager();

    for round in 0..3 {
        let open = listen(url, "l", json!({"toolsListChanged": true})).await;
        assert_eq!(streams.get_stats().await.active_broadcasters, 1, "{round}");
        drop(open);
        let deadline = tokio::time::Instant::now() + WAIT;
        while streams.get_stats().await.active_broadcasters != 0 {
            assert!(
                tokio::time::Instant::now() < deadline,
                "round {round}: the closed stream is still registered"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }
    assert_no_calls(storage, "listen and disconnect");
}

/// A subscriber that stops reading and never leaves is released by the user timeout the
/// application set on its listener. Linux only, as the option is.
#[cfg(target_os = "linux")]
#[turul_rt::test(runtime = crate::support::Runtime, worker_threads = 2)]
async fn a_subscriber_that_stops_reading_is_released_by_the_listeners_user_timeout() {
    let options = turul_rt::net::TcpOptions {
        accept_user_timeout: Some(Duration::from_secs(2)),
        ..Default::default()
    };
    let listener = turul_rt::net::Net::current()
        .unwrap()
        .with_tcp(options)
        .listener()
        .bind(([127, 0, 0, 1], 0).into())
        .await
        .expect("bind");
    let addr = listener.local_addr().expect("local_addr");
    let server = server_builder(Arc::new(RecordingStorage::default()))
        .build()
        .expect("build 2026 server");
    let sessions = server.transport_parts().session_manager;
    let running = server.serve(listener).await.expect("serve");
    let handler = running.handler();
    let streams = handler.stream_manager();

    let body = json!({"jsonrpc": "2.0", "id": 1, "method": "subscriptions/listen",
        "params": {"notifications": {"resourcesListChanged": true}, "_meta": meta()}})
    .to_string();
    let mut silent = std::net::TcpStream::connect(addr).expect("connect");
    std::io::Write::write_all(
        &mut silent,
        format!(
            "POST /mcp HTTP/1.1\r\nHost: {addr}\r\nContent-Type: application/json\r\n\
             Accept: {BOTH}\r\nMCP-Protocol-Version: 2026-07-28\r\n\
             Mcp-Method: subscriptions/listen\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        )
        .as_bytes(),
    )
    .expect("send");

    let registered = |wanted: usize| {
        let streams = streams.clone();
        async move {
            let deadline = tokio::time::Instant::now() + WAIT;
            while streams.get_stats().await.active_broadcasters != wanted {
                assert!(
                    tokio::time::Instant::now() < deadline,
                    "expected {wanted} listeners"
                );
                crate::support::sleep(Duration::from_millis(20)).await;
            }
        }
    };
    registered(1).await;

    // More than the two sockets hold, and far less than the server's own limits on a
    // slow reader.
    let large = turul_mcp_server::SessionEvent::Custom {
        event_type: "notifications/resources/list_changed".to_string(),
        data: json!({"jsonrpc": "2.0", "method": "notifications/resources/list_changed",
                     "params": {"_meta": {"pad": "x".repeat(64 * 1024)}}}),
    };
    for _ in 0..16 {
        sessions
            .broadcast_event(large.clone())
            .await
            .expect("broadcast");
    }
    registered(0).await;
    drop(silent);
}

// ---- server-wide notifications ----

#[turul_rt::test(runtime = crate::support::Runtime, worker_threads = 2)]
async fn broadcasts_reach_subscribers_only() {
    let fixture = start().await;
    let wanted = json!({"resourcesListChanged": true});
    let mut first = listen(&fixture.url, "first", wanted.clone()).await;
    let mut second = listen(&fixture.url, "second", wanted).await;
    let mut other = listen(&fixture.url, "other", json!({"toolsListChanged": true})).await;

    let response = post(
        &fixture.url,
        "tools/call",
        Some("emit"),
        BOTH,
        tool_call("emit", json!({}), streaming_meta()),
    )
    .await;
    let own = Frames::new(response).until_response().await;
    assert_eq!(
        own.len(),
        1,
        "only the response on the caller's stream: {own:?}"
    );
    assert_eq!(output_of(&own[0]), "emitted, failed=0");

    let method = "notifications/resources/list_changed";
    expect_change(&mut first, method, "first").await;
    expect_change(&mut second, method, "second").await;
    other
        .assert_quiet("a stream that did not ask received something")
        .await;
    assert_no_calls(&fixture.storage, "a broadcast");
}

#[turul_rt::test(runtime = crate::support::Runtime, worker_threads = 2)]
async fn broadcast_event_reaches_subscribers() {
    let fixture = start().await;
    let mut frames = listen(
        &fixture.url,
        "direct",
        json!({"resourcesListChanged": true}),
    )
    .await;
    let sessions = &fixture.sessions;

    sessions
        .broadcast_event(resource_change())
        .await
        .expect("broadcast");
    expect_change(
        &mut frames,
        "notifications/resources/list_changed",
        "direct",
    )
    .await;
    frames.assert_quiet("delivered more than once").await;
    assert_no_calls(&fixture.storage, "broadcast_event");
}

/// The GET SSE flag governs a stream 2026-07-28 does not have, not change notifications.
#[turul_rt::test(runtime = crate::support::Runtime, worker_threads = 2)]
async fn broadcast_event_reaches_subscribers_with_get_sse_off() {
    let storage = Arc::new(RecordingStorage::default());
    let fixture = start_built(server_builder(storage.clone()).sse(false), storage).await;

    let mut frames = listen(&fixture.url, "off", json!({"resourcesListChanged": true})).await;
    fixture
        .sessions
        .broadcast_event(resource_change())
        .await
        .expect("broadcast");
    expect_change(&mut frames, "notifications/resources/list_changed", "off").await;
    assert_no_calls(&fixture.storage, "broadcast_event with GET SSE off");
}

#[turul_rt::test(runtime = crate::support::Runtime, worker_threads = 2)]
async fn broadcast_event_with_no_subscriber_succeeds() {
    let fixture = start().await;
    let sessions = &fixture.sessions;
    sessions
        .broadcast_event(resource_change())
        .await
        .expect("nobody listening is not an error");

    let gone = listen(&fixture.url, "gone", json!({"resourcesListChanged": true})).await;
    drop(gone);
    sessions
        .broadcast_event(resource_change())
        .await
        .expect("a disconnected subscriber is not an error");
    assert_no_calls(&fixture.storage, "broadcast_event without a subscriber");
}

#[cfg(feature = "dynamic-tools")]
#[turul_rt::test(runtime = crate::support::Runtime, worker_threads = 2)]
async fn tool_changes_reach_subscribers() {
    let fixture = start().await;
    let registry = &fixture.registry;
    assert!(
        registry
            .deactivate_tool("emit")
            .await
            .expect("no subscriber is not an error")
    );

    let mut frames = listen(&fixture.url, "tools", json!({"toolsListChanged": true})).await;
    assert!(registry.activate_tool("emit").await.expect("activate"));
    expect_change(&mut frames, "notifications/tools/list_changed", "tools").await;
    assert_no_calls(&fixture.storage, "a tool change");
}
