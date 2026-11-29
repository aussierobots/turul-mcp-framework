//! The bytes the Lambda Runtime API receives for a streamed tool call.
//!
//! `run_streaming_with` runs against a local stand-in for the Runtime API, so
//! the prelude, delimiter, body chunks and trailers are produced by
//! `lambda_runtime`'s own serializer.
//!
//! One test only: the runtime takes its configuration from process environment
//! variables.
#![cfg(feature = "protocol-2026-07-28")]

use std::convert::Infallible;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use bytes::Bytes;
use http_body_util::{BodyExt, Full};
use hyper::body::Incoming;
use hyper::service::service_fn;
use hyper::{Method, Request, Response};
use hyper_util::rt::TokioIo;
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tokio::sync::mpsc;
use turul_mcp_aws_lambda::{LambdaMcpServerBuilder, run_streaming_with};
use turul_mcp_derive::McpTool;
use turul_mcp_server::{McpResult, SessionContext};

/// Reports progress, so the streamed response has a notification before it.
#[derive(McpTool, Clone, Default)]
#[tool(name = "worker", description = "Reports progress", output = String)]
struct WorkerTool {}

impl WorkerTool {
    async fn execute(&self, session: Option<SessionContext>) -> McpResult<String> {
        if let Some(session) = session {
            session.notify_request_progress(0.5, Some(1.0)).await;
        }
        Ok("done".to_string())
    }
}

/// What the runtime posted back for the invocation.
struct Posted {
    headers: hyper::HeaderMap,
    body: Bytes,
    trailers: Option<hyper::HeaderMap>,
}

/// An API Gateway v2 event carrying a `tools/call`.
fn invocation() -> Value {
    let call = json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {
        "name": "worker", "arguments": {}, "_meta": {
            "io.modelcontextprotocol/protocolVersion": "2026-07-28",
            "io.modelcontextprotocol/clientCapabilities": {},
            "progressToken": "tok-1"
        }
    }});
    json!({
        "version": "2.0",
        "routeKey": "POST /mcp",
        "rawPath": "/mcp",
        "rawQueryString": "",
        "headers": {
            "content-type": "application/json",
            "accept": "application/json, text/event-stream",
            "mcp-protocol-version": "2026-07-28",
            "mcp-method": "tools/call",
            "mcp-name": "worker"
        },
        "requestContext": {
            "accountId": "123456789012",
            "apiId": "api-id",
            "domainName": "api.example.com",
            "http": {
                "method": "POST",
                "path": "/mcp",
                "protocol": "HTTP/1.1",
                "sourceIp": "127.0.0.1",
                "userAgent": "test"
            },
            "requestId": "gateway-request",
            "stage": "$default",
            "time": "01/Jan/2026:00:00:00 +0000",
            "timeEpoch": 1767225600000_u64
        },
        "body": call.to_string(),
        "isBase64Encoded": false
    })
}

/// Serves one invocation, then leaves the runtime waiting; reports what it
/// posted.
async fn runtime_api(listener: TcpListener, posted: mpsc::UnboundedSender<Posted>) {
    let served = Arc::new(AtomicBool::new(false));
    loop {
        let (socket, _) = listener.accept().await.expect("accept");
        let (served, posted) = (served.clone(), posted.clone());
        tokio::spawn(async move {
            let service = service_fn(move |request: Request<Incoming>| {
                let (served, posted) = (served.clone(), posted.clone());
                async move {
                    let path = request.uri().path().to_string();
                    let response = if request.method() == Method::GET
                        && path == "/2018-06-01/runtime/invocation/next"
                    {
                        if served.swap(true, Ordering::SeqCst) {
                            std::future::pending::<()>().await;
                        }
                        let deadline = SystemTime::now() + Duration::from_secs(60);
                        let deadline = deadline.duration_since(UNIX_EPOCH).unwrap().as_millis();
                        Response::builder()
                            .header("lambda-runtime-aws-request-id", "req-1")
                            .header("lambda-runtime-deadline-ms", deadline.to_string())
                            .header(
                                "lambda-runtime-invoked-function-arn",
                                "arn:aws:lambda:local:123456789012:function:wire",
                            )
                            .body(Full::new(Bytes::from(invocation().to_string())))
                    } else {
                        assert_eq!(path, "/2018-06-01/runtime/invocation/req-1/response");
                        let headers = request.headers().clone();
                        let collected = request.into_body().collect().await.expect("body");
                        let trailers = collected.trailers().cloned();
                        let _ = posted.send(Posted {
                            headers,
                            body: collected.to_bytes(),
                            trailers,
                        });
                        Response::builder()
                            .status(202)
                            .body(Full::new(Bytes::new()))
                    };
                    Ok::<_, Infallible>(response.expect("response"))
                }
            });
            let _ = hyper::server::conn::http1::Builder::new()
                .serve_connection(TokioIo::new(socket), service)
                .await;
        });
    }
}

#[test]
fn streamed_tool_call_wire_bytes() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
    listener.set_nonblocking(true).expect("nonblocking");
    let address = listener.local_addr().expect("address").to_string();
    // SAFETY: the only test in this binary, and no runtime or other thread that
    // reads the environment has started.
    unsafe {
        std::env::set_var("AWS_LAMBDA_RUNTIME_API", address);
        std::env::set_var("AWS_LAMBDA_FUNCTION_NAME", "wire");
        std::env::set_var("AWS_LAMBDA_FUNCTION_MEMORY_SIZE", "128");
        std::env::set_var("AWS_LAMBDA_FUNCTION_VERSION", "1");
    }
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");

    let posted = runtime.block_on(async {
        let (tx, mut rx) = mpsc::unbounded_channel();
        let listener = TcpListener::from_std(listener).expect("listener");
        tokio::spawn(runtime_api(listener, tx));

        let server = LambdaMcpServerBuilder::new()
            .name("wire-bytes")
            .version("1.0.0")
            .tool(WorkerTool::default())
            .build()
            .await
            .expect("build");
        let handler = server.handler().await.expect("handler");
        let function = run_streaming_with(move |request| {
            let handler = handler.clone();
            async move { handler.handle_streaming(request).await }
        });

        tokio::select! {
            ended = function => panic!("the runtime stopped: {ended:?}"),
            posted = tokio::time::timeout(Duration::from_secs(10), rx.recv()) => {
                posted.expect("a response is posted").expect("channel open")
            }
        }
    });

    assert_eq!(
        posted.headers["lambda-runtime-function-response-mode"],
        "streaming"
    );
    assert_eq!(
        posted.headers["content-type"],
        "application/vnd.awslambda.http-integration-response"
    );
    assert!(
        posted.trailers.as_ref().is_none_or(|t| t.is_empty()),
        "no midstream error: {:?}",
        posted.trailers
    );

    let wire = &posted.body[..];
    let split = wire
        .windows(8)
        .position(|w| w == [0u8; 8])
        .expect("delimiter");
    let prelude: Value = serde_json::from_slice(&wire[..split]).expect("prelude");
    assert_eq!(prelude["statusCode"], 200, "{prelude}");
    assert_eq!(prelude["headers"]["content-type"], "text/event-stream");
    assert!(
        prelude["headers"].get("mcp-session-id").is_none(),
        "{prelude}"
    );

    let events = std::str::from_utf8(&wire[split + 8..]).expect("UTF-8 body");
    assert!(events.ends_with("\n\n"), "complete frames: {events:?}");
    let frames: Vec<&str> = events.split_terminator("\n\n").collect();
    assert_eq!(frames.len(), 2, "{frames:?}");
    let data: Vec<Value> = frames
        .iter()
        .map(|frame| {
            let line = frame
                .lines()
                .find_map(|l| l.strip_prefix("data: "))
                .unwrap_or_else(|| panic!("no data: {frame:?}"));
            serde_json::from_str(line).expect("JSON data")
        })
        .collect();
    assert!(frames[0].starts_with("id: "), "{:?}", frames[0]);
    assert_eq!(data[0]["method"], "notifications/progress");
    assert_eq!(data[0]["params"]["progressToken"], "tok-1");
    assert_eq!(data[1]["result"]["structuredContent"]["output"], "done");
}
