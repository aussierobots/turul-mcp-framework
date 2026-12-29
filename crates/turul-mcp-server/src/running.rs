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
    #[cfg(feature = "ext-tasks")]
    tasks: Option<std::sync::Arc<crate::ext_tasks::ExtTasksRuntime>>,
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
        let grace = self.shutdown_grace;
        #[cfg(feature = "ext-tasks")]
        let tasks = self.tasks();
        let http = self.prepare(&scope).await;
        Ok(RunningMcpServer {
            handler: http.handler(),
            http: None,
            scope,
            grace,
            #[cfg(feature = "ext-tasks")]
            tasks,
        })
    }
}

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

    /// Stops the server:
    ///
    /// - no task is created from here on;
    /// - every `subscriptions/listen` stream ends with its result;
    /// - no connection is accepted, and requests and tasks have the grace set with
    ///   [`shutdown_grace`](crate::McpServerBuilder::shutdown_grace) to finish;
    /// - a task that waits for input, or is still running after the grace, is cancelled and
    ///   becomes `failed`.
    ///
    /// An application that hosts the handler stops its own HTTP server beside this call.
    pub async fn shutdown(mut self) {
        #[cfg(feature = "ext-tasks")]
        if let Some(tasks) = &self.tasks {
            tasks.close_admission();
        }
        self.handler.stream_manager().close_listen_streams();
        let http = self.http.take();
        let grace = self.grace;
        // Not on the scope: an application's own server may still be answering when this
        // returns.
        let runtime = RuntimeHandle::current();
        let streams = self.handler.stream_manager();
        let timer = runtime.clone();
        drop(runtime.spawn(async move {
            timer.sleep_until(timer.now() + grace).await;
            streams.cut_requests();
        }));
        let requests = async {
            if let Some(http) = http {
                // The answers to cut requests still have to be written.
                http.shutdown(grace + Duration::from_secs(10)).await;
            }
        };
        #[cfg(feature = "ext-tasks")]
        match &self.tasks {
            Some(tasks) => {
                futures::future::join(requests, tasks.finish_workers(grace)).await;
            }
            None => requests.await,
        }
        #[cfg(not(feature = "ext-tasks"))]
        requests.await;
        self.scope.cancel();
    }
}
