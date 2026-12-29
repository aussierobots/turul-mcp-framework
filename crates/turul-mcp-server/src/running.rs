//! Starting and stopping the 2026-07-28 server on `turul-http`.

use std::net::SocketAddr;
use std::time::Duration;

use turul_http::Acceptor;
use turul_http::hyper::{Config, Server};
use turul_http_mcp_server::McpHandler;
use turul_mcp_protocol::McpError;
use turul_rt_core::{RuntimeHandle, TaskScope};

use crate::{McpServer, Result};

/// How long, after the grace, connections have to take the answers to what was cut off.
const DRAIN: Duration = Duration::from_secs(10);
/// How often `shutdown` looks at what is still running.
const POLL: Duration = Duration::from_millis(20);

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
    /// - a request still being received is answered 503;
    /// - no connection is accepted, and requests, notification handlers and tasks have the
    ///   grace set with [`shutdown_grace`](crate::McpServerBuilder::shutdown_grace) to finish;
    /// - what is left after it is cancelled: a request is answered -32603, "server shutting
    ///   down", and a task becomes `failed`, as does one that waits for input, without using
    ///   up the grace;
    /// - the handler answers 503 from then on.
    ///
    /// This returns within the grace plus 10 s: the last answers are still being written
    /// after the grace ends. It waits for the requests an application's own HTTP server
    /// passed to the handler, and that server is the application's to stop, beside this call.
    pub async fn shutdown(mut self) {
        #[cfg(feature = "ext-tasks")]
        if let Some(tasks) = &self.tasks {
            tasks.close_admission();
        }
        let streams = self.handler.stream_manager();
        let lifecycle = streams.lifecycle();
        lifecycle.begin_shutdown();
        let http = self.http.take();
        let grace = self.grace;
        let runtime = RuntimeHandle::current();
        let requests = async {
            let answered = async {
                while lifecycle.answering() > 0 {
                    runtime.sleep_until(runtime.now() + POLL).await;
                }
            };
            let _ = runtime.timeout(grace, answered).await;
            lifecycle.stop();
        };
        let connections = async {
            if let Some(http) = http {
                http.shutdown(grace + DRAIN).await;
            }
        };
        let served = futures::future::join(requests, connections);
        #[cfg(feature = "ext-tasks")]
        match &self.tasks {
            Some(tasks) => {
                futures::future::join(served, tasks.finish_workers(grace)).await;
            }
            None => {
                served.await;
            }
        }
        #[cfg(not(feature = "ext-tasks"))]
        served.await;
        self.scope.cancel();
    }
}

impl Drop for RunningMcpServer {
    /// Answers what is still running, and every later request to the handler, with an error.
    fn drop(&mut self) {
        self.handler.stream_manager().lifecycle().stop();
    }
}
