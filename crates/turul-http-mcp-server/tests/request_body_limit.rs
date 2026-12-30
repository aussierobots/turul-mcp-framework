//! `max_body_size` bounds what the server reads, not only what it accepts.
//! Each oversized request sends one byte more than the limit and then stalls,
//! so a server that waits for the whole body never answers.

use std::net::SocketAddr;
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use turul_http_mcp_server::HttpMcpServer;

const LIMIT: usize = 4096;

#[cfg(feature = "protocol-2025-11-25")]
async fn start_server() -> SocketAddr {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind ephemeral");
    let addr = listener.local_addr().expect("local_addr");
    let server = HttpMcpServer::builder()
        .listener(listener)
        .max_body_size(LIMIT)
        .build();
    tokio::spawn(async move {
        server.run().await.ok();
    });
    addr
}

#[cfg(feature = "protocol-2026-07-28")]
async fn start_server() -> SocketAddr {
    let listener = turul_rt::net::TcpListener::bind(([127, 0, 0, 1], 0).into())
        .await
        .expect("bind ephemeral");
    let addr = listener.local_addr().expect("local_addr");
    let handler = HttpMcpServer::builder()
        .max_body_size(LIMIT)
        .build()
        .handler();
    let mut server = turul_http::hyper::Server::builder()
        .listener(listener)
        .handler(handler)
        .build()
        .expect("serve");
    turul_rt::RuntimeHandle::current().spawn(async move { server.failed().await });
    addr
}

/// Sends a POST and returns the response status, leaving the request open.
async fn post_status(protocol_version: &str, framing: &str, body: &[u8]) -> u16 {
    let addr = start_server().await;
    let mut stream = TcpStream::connect(addr).await.expect("connect");
    let head = format!(
        "POST /mcp HTTP/1.1\r\nHost: {addr}\r\nContent-Type: application/json\r\n\
         Accept: application/json, text/event-stream\r\n\
         MCP-Protocol-Version: {protocol_version}\r\n{framing}\r\n\r\n"
    );
    stream.write_all(head.as_bytes()).await.expect("send head");
    stream.write_all(body).await.expect("send body");

    let mut response = Vec::new();
    tokio::time::timeout(Duration::from_secs(5), async {
        while !response.windows(2).any(|w| w == b"\r\n") {
            let mut chunk = [0u8; 1024];
            let n = stream.read(&mut chunk).await.expect("read response");
            assert_ne!(n, 0, "connection closed without a response");
            response.extend_from_slice(&chunk[..n]);
        }
    })
    .await
    .expect("the server answers without waiting for the rest of the body");

    let text = String::from_utf8_lossy(&response);
    text.split_whitespace()
        .nth(1)
        .and_then(|status| status.parse().ok())
        .unwrap_or_else(|| panic!("no status line in {text:?}"))
}

fn latest() -> &'static str {
    turul_http_mcp_server::McpProtocolVersion::LATEST.as_str()
}

#[cfg_attr(feature = "protocol-2025-11-25", tokio::test)]
#[cfg_attr(
    feature = "protocol-2026-07-28",
    turul_rt::test(runtime = turul_rt_tokio::Runtime)
)]
async fn a_declared_length_over_the_limit_is_refused_before_the_body_ends() {
    let framing = format!("Content-Length: {}", 1024 * 1024 * 1024);
    let status = post_status(latest(), &framing, &vec![b' '; LIMIT + 1]).await;
    assert_eq!(status, 413);
}

#[cfg_attr(feature = "protocol-2025-11-25", tokio::test)]
#[cfg_attr(
    feature = "protocol-2026-07-28",
    turul_rt::test(runtime = turul_rt_tokio::Runtime)
)]
async fn a_chunked_body_over_the_limit_is_refused_before_the_body_ends() {
    let mut body = format!("{:x}\r\n", LIMIT + 1).into_bytes();
    body.extend(vec![b' '; LIMIT + 1]);
    body.extend(b"\r\n");
    let status = post_status(latest(), "Transfer-Encoding: chunked", &body).await;
    assert_eq!(status, 413);
}

/// A body of exactly the limit is read and parsed: it is not JSON, so it is
/// refused as malformed and not as too large.
#[cfg_attr(feature = "protocol-2025-11-25", tokio::test)]
#[cfg_attr(
    feature = "protocol-2026-07-28",
    turul_rt::test(runtime = turul_rt_tokio::Runtime)
)]
async fn a_body_of_exactly_the_limit_is_read() {
    let framing = format!("Content-Length: {LIMIT}");
    let status = post_status(latest(), &framing, &vec![b' '; LIMIT]).await;
    assert_eq!(status, 400);
}

/// Versions before Streamable HTTP are served by the session handler.
#[cfg(feature = "protocol-2025-11-25")]
#[tokio::test]
async fn the_session_handler_refuses_an_oversized_body_before_it_ends() {
    let framing = format!("Content-Length: {}", 1024 * 1024 * 1024);
    let status = post_status("2024-11-05", &framing, &vec![b' '; LIMIT + 1]).await;
    assert_eq!(status, 413);
}
