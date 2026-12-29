//! Starting and stopping the 2026-07-28 server on `turul-http`.

use std::net::SocketAddr;
use std::time::Duration;

use turul_http::Acceptor;
use turul_http::hyper::{Config, Server};
use turul_http_mcp_server::McpHandler;
use turul_mcp_protocol::McpError;
use turul_rt_core::{RuntimeHandle, TaskScope};

use crate::{McpServer, Result};

/// A started server. Dropping it stops the server at once; [`shutdown`](Self::shutdown) lets
/// requests finish.
pub struct RunningMcpServer {
    handler: McpHandler,
    http: Option<Server>,
    /// Owns everything the server runs beside its requests.
    scope: TaskScope,
    grace: Duration,
}

impl McpServer {
    /// Serves on `listener` until the returned server is shut down or dropped.
    ///
    /// # Errors
    ///
    /// Returns an error outside a `turul-rt` runtime, or when the listener has no address or
    /// belongs to another runtime.
    pub async fn serve(self, listener: impl Acceptor) -> Result<RunningMcpServer> {
        let mut running = self.start().await?;
        let http = Server::builder()
            .listener(listener)
            .handler(running.handler.clone())
            .config(http_config())
            .build()?;
        running.http = Some(http);
        Ok(running)
    }

    /// Starts the server without a socket, for an application that hosts
    /// [`RunningMcpServer::handler`] itself.
    ///
    /// # Errors
    ///
    /// Returns an error outside a `turul-rt` runtime.
    pub async fn start(self) -> Result<RunningMcpServer> {
        let runtime = RuntimeHandle::try_current().ok_or_else(|| {
            McpError::configuration(
                "the server starts inside a turul-rt runtime, such as #[turul_rt::main] makes",
            )
        })?;
        let scope = runtime.scope();
        let http = self.prepare(&scope).await;
        Ok(RunningMcpServer {
            handler: http.handler(),
            http: None,
            scope,
            grace: DEFAULT_GRACE,
        })
    }
}

const DEFAULT_GRACE: Duration = Duration::from_secs(30);

/// A tool may take longer than turul-http's 30 s to its first byte, and a listen stream holds a
/// connection, so neither has a limit here. An idle connection is kept longer than the 90 s for
/// which our client keeps one.
fn http_config() -> Config {
    Config {
        request_timeout: None,
        max_connections: None,
        header_read_timeout: Some(Duration::from_secs(120)),
        ..Config::default()
    }
}

impl RunningMcpServer {
    /// Returns the handler that answers this server's requests.
    pub fn handler(&self) -> McpHandler {
        self.handler.clone()
    }

    /// Returns the address served on, or `None` when the application hosts the handler.
    pub fn local_addr(&self) -> Option<SocketAddr> {
        self.http.as_ref().map(Server::local_addr)
    }

    /// Resolves with the error that stopped the server from accepting connections. Never
    /// resolves otherwise.
    pub async fn failed(&mut self) -> std::io::Error {
        match self.http.as_mut() {
            Some(http) => http.failed().await,
            None => std::future::pending().await,
        }
    }

    /// Ends every `subscriptions/listen` stream with its result, stops accepting connections
    /// and gives requests in flight 30 s to finish.
    pub async fn shutdown(mut self) {
        self.handler.stream_manager().close_listen_streams();
        if let Some(http) = self.http.take() {
            http.shutdown(self.grace).await;
        }
        self.scope.cancel();
    }
}
