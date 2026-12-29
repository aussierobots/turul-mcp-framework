//! Shared support for the server suites.

/// Binds an ephemeral loopback port and returns the listener with its port.
#[cfg(feature = "protocol-2026-07-28")]
#[allow(dead_code)]
pub async fn bind() -> (turul_rt::net::TcpListener, u16) {
    let listener = turul_rt::net::TcpListener::bind(([127, 0, 0, 1], 0).into())
        .await
        .expect("bind an ephemeral port");
    let port = listener.local_addr().expect("local_addr").port();
    (listener, port)
}

/// Serves until the test's runtime ends.
#[cfg(feature = "protocol-2026-07-28")]
#[allow(dead_code)]
pub async fn serve(server: turul_mcp_server::McpServer, listener: turul_rt::net::TcpListener) {
    let mut running = server.serve(listener).await.expect("serve");
    turul_rt::RuntimeHandle::current().spawn(async move { running.failed().await });
}

/// Bind an ephemeral loopback port and return the listener with its port.
/// Hand the listener to the server builder (`.listener(listener)`) so the port
/// is never released between choosing it and the server accepting on it.
#[cfg(feature = "protocol-2025-11-25")]
pub fn bind_ephemeral() -> (std::net::TcpListener, u16) {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind an ephemeral port");
    let port = listener.local_addr().expect("local_addr").port();
    (listener, port)
}
