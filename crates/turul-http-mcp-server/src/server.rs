//! HTTP MCP server with `SessionStorage` integration.
//!
//! Provides the MCP HTTP transport with pluggable session storage backends
//! and SSE resumability.

#[cfg(feature = "protocol-2025-11-25")]
use bytes::Bytes;
#[cfg(feature = "protocol-2025-11-25")]
use http_body_util::BodyExt;
#[cfg(feature = "protocol-2025-11-25")]
use http_body_util::Full;
#[cfg(feature = "protocol-2025-11-25")]
use hyper::server::conn::http1;
#[cfg(feature = "protocol-2025-11-25")]
use hyper::service::service_fn;
#[cfg(feature = "protocol-2025-11-25")]
use hyper::{Request, Response};
#[cfg(feature = "protocol-2025-11-25")]
use hyper_util::rt::TokioIo;
use std::net::SocketAddr;
use std::sync::Arc;
#[cfg(feature = "protocol-2025-11-25")]
use tokio::net::TcpListener;
#[cfg(feature = "protocol-2025-11-25")]
use tracing::{debug, error, info};

use turul_mcp_protocol::McpError;
use turul_mcp_session_storage::InMemorySessionStorage;
use turul_rpc::{JsonRpcDispatcher, JsonRpcHandler};

#[cfg(feature = "protocol-2025-11-25")]
use crate::Result;
#[cfg(feature = "protocol-2025-11-25")]
use crate::protocol::McpProtocolVersion;
use crate::streamable_http::StreamableHttpHandler;
#[cfg(feature = "protocol-2025-11-25")]
use crate::{CorsLayer, SessionMcpHandler};
use crate::{StreamConfig, StreamManager};

/// Configuration for the HTTP MCP server.
#[derive(Debug, Clone)]
pub struct ServerConfig {
    /// Address to bind to.
    pub bind_address: SocketAddr,
    /// Path for the MCP endpoint.
    pub mcp_path: String,
    /// Enables CORS.
    pub enable_cors: bool,
    /// Maximum request body size.
    pub max_body_size: usize,
    /// Enable GET SSE support (persistent event streams).
    ///
    /// 2025-11-25 stateful lane only. On the 2026-07-28 stateless lane this
    /// flag has no effect: the MCP endpoint is POST-only (GET returns 405
    /// Method Not Allowed) and the long-lived notification stream is the
    /// `subscriptions/listen` POST stream instead.
    #[cfg_attr(
        feature = "protocol-2026-07-28",
        deprecated(
            since = "0.4.0",
            note = "no effect on the 2026-07-28 stateless lane (POST-only endpoint; GET = 405) — use subscriptions/listen for the long-lived stream; stateful GET SSE remains on the protocol-2025-11-25 opt-in"
        )
    )]
    pub enable_get_sse: bool,
    /// Enables POST SSE support (streaming tool call responses); disabled by default for compatibility.
    pub enable_post_sse: bool,
    /// Session expiry time in minutes (default: 30).
    pub session_expiry_minutes: u64,
    /// Allows ping requests without an `Mcp-Session-Id` header (default: true).
    ///
    /// When true, the server accepts pre-initialization `ping` requests without
    /// requiring a session. The full middleware stack still runs with `session=None`,
    /// so rate-limiting middleware can still block unauthenticated pings.
    ///
    /// Set to false for hardened deployments that require session for all methods.
    pub allow_unauthenticated_ping: bool,
    /// Origin-header validation policy (DNS-rebinding protection).
    ///
    /// Streamable HTTP §Security: "If the `Origin` header is present and
    /// invalid, servers MUST respond with HTTP 403 Forbidden."
    pub origin_policy: crate::origin::OriginPolicy,
}

impl Default for ServerConfig {
    #[allow(deprecated)] // enable_get_sse is 2026-lane-deprecated but must default
    fn default() -> Self {
        Self {
            bind_address: "127.0.0.1:8000".parse().unwrap(),
            mcp_path: "/mcp".to_string(),
            enable_cors: true,
            max_body_size: 1024 * 1024,            // 1MB
            enable_get_sse: cfg!(feature = "sse"), // GET SSE enabled if "sse" feature is compiled
            enable_post_sse: false, // Disabled by default for better client compatibility (e.g., MCP Inspector)
            session_expiry_minutes: 30, // 30 minutes default
            allow_unauthenticated_ping: true, // Allow pre-init pings per MCP spec
            origin_policy: crate::origin::OriginPolicy::default(),
        }
    }
}

#[cfg(feature = "protocol-2025-11-25")]
/// A socket the caller bound before the server starts.
///
/// `HttpMcpServer::run` serves on it instead of binding `bind_address`, so a
/// port chosen with `127.0.0.1:0` is never released before the server owns it.
/// The server takes the listener on its first `run`.
#[derive(Clone, Debug)]
pub struct PreboundListener(Arc<std::sync::Mutex<Option<std::net::TcpListener>>>);

#[cfg(feature = "protocol-2025-11-25")]
impl PreboundListener {
    /// Wrap a bound listener.
    pub fn new(listener: std::net::TcpListener) -> Self {
        Self(Arc::new(std::sync::Mutex::new(Some(listener))))
    }

    /// The listener's address, if it has not been taken yet.
    pub fn local_addr(&self) -> Option<SocketAddr> {
        self.0
            .lock()
            .ok()?
            .as_ref()
            .and_then(|l| l.local_addr().ok())
    }

    /// Take the listener; `None` once a `run` has taken it.
    pub fn take(&self) -> Option<std::net::TcpListener> {
        self.0.lock().ok()?.take()
    }
}

/// Builder for the HTTP MCP server with pluggable storage.
pub struct HttpMcpServerBuilder {
    config: ServerConfig,
    dispatcher: JsonRpcDispatcher<McpError>,
    session_storage: Option<Arc<turul_mcp_session_storage::BoxedSessionStorage>>,
    stream_config: StreamConfig,
    server_capabilities: Option<turul_mcp_protocol::ServerCapabilities>,
    middleware_stack: Arc<crate::middleware::MiddlewareStack>,
    route_registry: Arc<crate::routes::RouteRegistry>,
    tool_fingerprint: Option<String>,
    tool_notifier: Option<Arc<dyn crate::ToolChangeNotifier>>,
    server_info: Option<turul_mcp_protocol::Implementation>,
    #[cfg(feature = "protocol-2025-11-25")]
    listener: Option<PreboundListener>,
}

impl HttpMcpServerBuilder {
    /// Creates a builder with in-memory storage (zero-configuration).
    pub fn new() -> Self {
        Self {
            config: ServerConfig::default(),
            dispatcher: JsonRpcDispatcher::<McpError>::new(),
            session_storage: Some(Arc::new(InMemorySessionStorage::new())),
            stream_config: StreamConfig::default(),
            server_capabilities: None,
            middleware_stack: Arc::new(crate::middleware::MiddlewareStack::new()),
            route_registry: Arc::new(crate::routes::RouteRegistry::new()),
            tool_fingerprint: None,
            server_info: None,
            tool_notifier: None,
            #[cfg(feature = "protocol-2025-11-25")]
            listener: None,
        }
    }
}

impl HttpMcpServerBuilder {
    /// Creates a builder with the given session storage.
    pub fn with_storage(
        session_storage: Arc<turul_mcp_session_storage::BoxedSessionStorage>,
    ) -> Self {
        Self {
            config: ServerConfig::default(),
            dispatcher: JsonRpcDispatcher::<McpError>::new(),
            session_storage: Some(session_storage),
            stream_config: StreamConfig::default(),
            server_capabilities: None,
            middleware_stack: Arc::new(crate::middleware::MiddlewareStack::new()),
            route_registry: Arc::new(crate::routes::RouteRegistry::new()),
            tool_fingerprint: None,
            server_info: None,
            tool_notifier: None,
            #[cfg(feature = "protocol-2025-11-25")]
            listener: None,
        }
    }

    /// Sets the middleware stack for HTTP transport middleware.
    pub fn with_middleware_stack(
        mut self,
        middleware_stack: Arc<crate::middleware::MiddlewareStack>,
    ) -> Self {
        self.middleware_stack = middleware_stack;
        self
    }

    /// Sets the route registry for custom HTTP paths (e.g., `.well-known`).
    pub fn route_registry(mut self, registry: Arc<crate::routes::RouteRegistry>) -> Self {
        self.route_registry = registry;
        self
    }

    /// Sets the server identity reported in each 2026-07-28 result's
    /// `_meta.serverInfo`.
    pub fn server_info(mut self, info: turul_mcp_protocol::Implementation) -> Self {
        self.server_info = Some(info);
        self
    }

    /// Sets the tool fingerprint used to detect a changed tool set across restarts or redeploys; an empty string disables the check (static mode).
    pub fn tool_fingerprint(mut self, fingerprint: String) -> Self {
        if fingerprint.is_empty() {
            self.tool_fingerprint = None; // Static mode: no fingerprint check
        } else {
            self.tool_fingerprint = Some(fingerprint);
        }
        self
    }

    /// Sets the notifier called when a session's stored tool fingerprint differs from the server's, so the session receives `notifications/tools/list_changed`.
    pub fn tool_notifier(mut self, notifier: Arc<dyn crate::ToolChangeNotifier>) -> Self {
        self.tool_notifier = Some(notifier);
        self
    }

    /// Sets the bind address.
    pub fn bind_address(mut self, addr: SocketAddr) -> Self {
        self.config.bind_address = addr;
        self
    }

    #[cfg(feature = "protocol-2025-11-25")]
    /// Serves on a socket the caller has already bound. Sets
    /// `bind_address` to its local address. Use this, not a dropped
    /// `127.0.0.1:0` listener, to start a server on a free port.
    pub fn listener(self, listener: std::net::TcpListener) -> Self {
        self.prebound_listener(PreboundListener::new(listener))
    }

    #[cfg(feature = "protocol-2025-11-25")]
    /// Serves on a [`PreboundListener`]; the form `turul-mcp-server`
    /// passes through. Sets `bind_address` to its local address.
    pub fn prebound_listener(mut self, listener: PreboundListener) -> Self {
        if let Some(addr) = listener.local_addr() {
            self.config.bind_address = addr;
        }
        self.listener = Some(listener);
        self
    }

    /// Sets the MCP endpoint path.
    pub fn mcp_path(mut self, path: impl Into<String>) -> Self {
        self.config.mcp_path = path.into();
        self
    }

    /// Enables or disables CORS.
    pub fn cors(mut self, enable: bool) -> Self {
        self.config.enable_cors = enable;
        self
    }

    /// Sets the maximum request body size in bytes for the MCP endpoint. A longer
    /// body is answered with 413 and not read further. Custom routes set their own.
    pub fn max_body_size(mut self, size: usize) -> Self {
        self.config.max_body_size = size;
        self
    }

    /// Enables or disables GET SSE for persistent event streams.
    ///
    /// 2025-11-25 stateful lane only — see [`ServerConfig::enable_get_sse`].
    #[cfg_attr(
        feature = "protocol-2026-07-28",
        deprecated(
            since = "0.4.0",
            note = "no effect on the 2026-07-28 stateless lane (POST-only endpoint; GET = 405)"
        )
    )]
    #[allow(deprecated)]
    pub fn get_sse(mut self, enable: bool) -> Self {
        self.config.enable_get_sse = enable;
        self
    }

    /// Enables or disables POST SSE for streaming tool call responses (disabled by default for compatibility).
    pub fn post_sse(mut self, enable: bool) -> Self {
        self.config.enable_post_sse = enable;
        self
    }

    /// Enables or disables both GET and POST SSE (convenience method).
    ///
    /// The GET half is 2025-11-25-lane-only — see [`ServerConfig::enable_get_sse`].
    #[allow(deprecated)]
    pub fn sse(mut self, enable: bool) -> Self {
        self.config.enable_get_sse = enable;
        self.config.enable_post_sse = enable;
        self
    }

    /// Sets the session expiry time in minutes.
    pub fn session_expiry_minutes(mut self, minutes: u64) -> Self {
        self.config.session_expiry_minutes = minutes;
        self
    }

    /// Sets the Origin-header validation policy (DNS-rebinding protection).
    pub fn origin_policy(mut self, policy: crate::origin::OriginPolicy) -> Self {
        self.config.origin_policy = policy;
        self
    }

    /// Sets whether `ping` requests are accepted without an established session; defaults to `true`, and `false` is for hardened deployments.
    pub fn allow_unauthenticated_ping(mut self, allow: bool) -> Self {
        self.config.allow_unauthenticated_ping = allow;
        self
    }

    /// Configures SSE streaming settings.
    pub fn stream_config(mut self, config: StreamConfig) -> Self {
        self.stream_config = config;
        self
    }

    /// Registers a JSON-RPC handler for specific methods.
    pub fn register_handler<H>(mut self, methods: Vec<String>, handler: H) -> Self
    where
        H: JsonRpcHandler<Error = McpError> + 'static,
    {
        self.dispatcher.register_methods(methods, handler);
        self
    }

    /// Registers every method of a dispatcher built by its owner
    /// (`turul_mcp_server::McpServer`). Methods already registered
    /// with the same name are replaced.
    pub fn register_dispatcher(mut self, dispatcher: JsonRpcDispatcher<McpError>) -> Self {
        self.dispatcher.handlers.extend(dispatcher.handlers);
        self
    }

    /// Registers a default handler for unhandled methods.
    pub fn default_handler<H>(mut self, handler: H) -> Self
    where
        H: JsonRpcHandler<Error = McpError> + 'static,
    {
        self.dispatcher.set_default_handler(handler);
        self
    }

    /// Sets the server capabilities.
    pub fn server_capabilities(
        mut self,
        capabilities: turul_mcp_protocol::ServerCapabilities,
    ) -> Self {
        self.server_capabilities = Some(capabilities);
        self
    }

    /// Builds the HTTP MCP server, creating the single `StreamManager` shared by all request handlers.
    pub fn build(self) -> HttpMcpServer {
        let session_storage = self
            .session_storage
            .expect("Session storage must be provided");

        let stream_manager = Arc::new(StreamManager::with_config(
            Arc::clone(&session_storage),
            self.stream_config.clone(),
        ));

        let dispatcher = Arc::new(self.dispatcher);

        let middleware_stack = self.middleware_stack;

        let mut streamable_handler = StreamableHttpHandler::new(
            Arc::new(self.config.clone()),
            Arc::clone(&dispatcher),
            Arc::clone(&session_storage),
            Arc::clone(&stream_manager),
            self.server_capabilities.unwrap_or_default(),
            Arc::clone(&middleware_stack),
            self.tool_fingerprint.clone(),
        );
        if let Some(ref notifier) = self.tool_notifier {
            streamable_handler = streamable_handler.with_tool_notifier(Arc::clone(notifier));
        }
        if let Some(ref info) = self.server_info {
            streamable_handler = streamable_handler.with_server_info(info.clone());
        }

        HttpMcpServer {
            config: self.config,
            dispatcher,
            session_storage,
            #[cfg(feature = "protocol-2025-11-25")]
            stream_config: self.stream_config,
            stream_manager,
            streamable_handler,
            route_registry: self.route_registry,
            #[cfg(feature = "protocol-2025-11-25")]
            tool_fingerprint: self.tool_fingerprint,
            #[cfg(feature = "protocol-2025-11-25")]
            tool_notifier: self.tool_notifier,
            #[cfg(feature = "protocol-2025-11-25")]
            listener: self.listener,
        }
    }
}

impl Default for HttpMcpServerBuilder {
    fn default() -> Self {
        Self::new()
    }
}

/// HTTP MCP server with `SessionStorage` integration.
#[derive(Clone)]
pub struct HttpMcpServer {
    config: ServerConfig,
    dispatcher: Arc<JsonRpcDispatcher<McpError>>,
    session_storage: Arc<turul_mcp_session_storage::BoxedSessionStorage>,
    #[cfg(feature = "protocol-2025-11-25")]
    stream_config: StreamConfig,
    // Single shared StreamManager instance
    stream_manager: Arc<StreamManager>,
    // Handles Streamable HTTP requests
    streamable_handler: StreamableHttpHandler,
    // Custom route registry for paths like .well-known
    route_registry: Arc<crate::routes::RouteRegistry>,
    // Tool fingerprint for session versioning (shared with both handlers)
    #[cfg(feature = "protocol-2025-11-25")]
    tool_fingerprint: Option<String>,
    // Tool change notifier for restart/redeploy fingerprint mismatch
    #[cfg(feature = "protocol-2025-11-25")]
    tool_notifier: Option<Arc<dyn crate::ToolChangeNotifier>>,
    // Caller-bound socket, taken on the first run
    #[cfg(feature = "protocol-2025-11-25")]
    listener: Option<PreboundListener>,
}

impl HttpMcpServer {
    /// Creates a builder with default in-memory storage.
    pub fn builder() -> HttpMcpServerBuilder {
        HttpMcpServerBuilder::new()
    }
}

impl HttpMcpServer {
    /// Creates a builder with the given session storage.
    pub fn builder_with_storage(
        session_storage: Arc<turul_mcp_session_storage::BoxedSessionStorage>,
    ) -> HttpMcpServerBuilder {
        HttpMcpServerBuilder::with_storage(session_storage)
    }

    /// Returns the `StreamManager` shared with the HTTP server, for the event forwarding bridge.
    pub fn get_stream_manager(&self) -> Arc<crate::StreamManager> {
        Arc::clone(&self.stream_manager)
    }

    /// The JSON-RPC method names registered on this server's dispatcher.
    /// Enables cross-builder parity assertions (e.g. the local server vs the
    /// AWS Lambda builder) so the two transports cannot silently register
    /// divergent method sets for a given protocol lane.
    pub fn registered_methods(&self) -> Vec<String> {
        self.dispatcher.registered_methods()
    }

    /// Returns the handler that answers this server's requests, for any `turul-http` server.
    #[cfg(feature = "protocol-2026-07-28")]
    pub fn handler(&self) -> crate::McpHandler {
        crate::McpHandler::new(
            self.config.clone(),
            self.streamable_handler.clone(),
            Arc::clone(&self.route_registry),
        )
    }

    #[cfg(feature = "protocol-2025-11-25")]
    fn request_handler(&self) -> McpRequestHandler {
        // One SessionMcpHandler outside the accept loop, sharing the middleware stack with streamable_handler
        let mut session_handler = SessionMcpHandler::with_shared_stream_manager(
            self.config.clone(),
            Arc::clone(&self.dispatcher),
            Arc::clone(&self.session_storage),
            self.stream_config.clone(),
            Arc::clone(&self.stream_manager),
            Arc::clone(&self.streamable_handler.middleware_stack),
        )
        .with_tool_fingerprint(self.tool_fingerprint.clone());
        if let Some(ref notifier) = self.tool_notifier {
            session_handler = session_handler.with_tool_notifier(Arc::clone(notifier));
        }

        // Create combined handler that routes based on protocol version
        McpRequestHandler {
            session_handler,
            streamable_handler: self.streamable_handler.clone(),
            route_registry: Arc::clone(&self.route_registry),
        }
    }

    /// Runs the server: binds the address (or takes the pre-bound listener) and
    /// serves connections until binding or accepting fails. On 2025-11-25 it
    /// also starts session cleanup.
    #[cfg(feature = "protocol-2025-11-25")]
    pub async fn run(&self) -> Result<()> {
        // Start session cleanup task
        #[cfg(feature = "protocol-2025-11-25")]
        self.start_session_cleanup().await;

        let listener = match self.listener.as_ref().and_then(PreboundListener::take) {
            Some(bound) => {
                bound.set_nonblocking(true)?;
                TcpListener::from_std(bound)?
            }
            None => TcpListener::bind(&self.config.bind_address).await?,
        };
        info!("HTTP MCP server listening on {}", self.config.bind_address);
        info!("MCP endpoint available at: {}", self.config.mcp_path);
        #[cfg(feature = "protocol-2025-11-25")]
        info!("Session storage: {}", self.session_storage.backend_name());

        #[cfg(feature = "protocol-2026-07-28")]
        let handler = self.handler();
        #[cfg(feature = "protocol-2025-11-25")]
        let handler = self.request_handler();

        loop {
            let (stream, peer_addr) = listener.accept().await?;
            debug!("New connection from {}", peer_addr);
            // Without this, a streamed reply's later events wait for the client's delayed
            // acknowledgement, about 40 ms.
            if let Err(e) = stream.set_nodelay(true) {
                debug!("Could not set TCP_NODELAY for {}: {}", peer_addr, e);
            }

            let handler_clone = handler.clone();
            tokio::spawn(async move {
                let io = TokioIo::new(stream);
                let service = service_fn(move |req| handle_request(req, handler_clone.clone()));

                if let Err(err) = http1::Builder::new().serve_connection(io, service).await {
                    // Filter out common client disconnection errors that aren't actual problems
                    let err_str = err.to_string();
                    if err_str.contains("connection closed before message completed") {
                        debug!("Client disconnected (normal): {}", err);
                    } else {
                        error!("Error serving connection: {}", err);
                    }
                }
            });
        }
    }

    /// Spawns a task that expires sessions older than `session_expiry_minutes`, checking every 60 seconds.
    #[cfg(feature = "protocol-2025-11-25")]
    async fn start_session_cleanup(&self) {
        let storage = Arc::clone(&self.session_storage);
        let session_expiry_minutes = self.config.session_expiry_minutes;
        tokio::spawn(async move {
            let mut interval = tokio::time::interval(tokio::time::Duration::from_secs(60));
            loop {
                interval.tick().await;

                let expire_time = std::time::SystemTime::now()
                    - std::time::Duration::from_secs(session_expiry_minutes * 60);
                match storage.expire_sessions(expire_time).await {
                    Ok(expired) => {
                        if !expired.is_empty() {
                            info!("Expired {} sessions", expired.len());
                            for session_id in expired {
                                debug!("Expired session: {}", session_id);
                            }
                        }
                    }
                    Err(err) => {
                        error!("Session cleanup error: {}", err);
                    }
                }
            }
        });
    }

    /// Returns server statistics. On 2026-07-28 no session or event is stored,
    /// so both counts are 0.
    pub async fn get_stats(&self) -> ServerStats {
        #[cfg(feature = "protocol-2025-11-25")]
        let (session_count, event_count) = (
            self.session_storage.session_count().await.unwrap_or(0),
            self.session_storage.event_count().await.unwrap_or(0),
        );
        #[cfg(feature = "protocol-2026-07-28")]
        let (session_count, event_count) = (0, 0);

        ServerStats {
            sessions: session_count,
            events: event_count,
            storage_type: self.session_storage.backend_name().to_string(),
        }
    }
}

/// Combined handler that routes requests by MCP protocol version.
#[cfg(feature = "protocol-2025-11-25")]
#[derive(Clone)]
struct McpRequestHandler {
    session_handler: SessionMcpHandler,
    streamable_handler: StreamableHttpHandler,
    route_registry: Arc<crate::routes::RouteRegistry>,
}

#[cfg(feature = "protocol-2025-11-25")]
async fn handle_request(
    req: Request<hyper::body::Incoming>,
    handler: McpRequestHandler,
) -> std::result::Result<
    Response<http_body_util::combinators::UnsyncBoxBody<Bytes, hyper::Error>>,
    hyper::Error,
> {
    let method = req.method().clone();
    let uri = req.uri().clone();
    let path = uri.path();

    debug!("Handling {} {}", method, path);

    debug!(
        "HTTP server dispatch: path={}, expected_mcp_path={}",
        path, handler.session_handler.config.mcp_path
    );
    let response = if path == handler.session_handler.config.mcp_path {
        debug!("Path match: Request routed to MCP handler");
        // Absent and unrecognised are distinct: absent falls back to this build's
        // lane, unrecognised must NOT be silently downgraded to a superseded spec
        // — it is routed to the streamable handler, which answers with the
        // spec's UnsupportedProtocolVersion error rather than serving the request.
        let raw_version = req
            .headers()
            .get("MCP-Protocol-Version")
            .and_then(|h| h.to_str().ok());
        let parsed_version = raw_version.and_then(McpProtocolVersion::parse_version);
        let unrecognised_version = raw_version.is_some() && parsed_version.is_none();
        let protocol_version = parsed_version.unwrap_or(McpProtocolVersion::LATEST);

        debug!(
            "MCP request: protocol_version={} (header={:?}, unrecognised={}), method={}",
            protocol_version.as_str(),
            raw_version,
            unrecognised_version,
            method
        );

        debug!(
            "Routing decision: protocol_version={}, method={}, supports_streamable={}, handler={}",
            protocol_version.as_str(),
            method,
            protocol_version.supports_streamable_http(),
            if protocol_version.supports_streamable_http() {
                "StreamableHttpHandler"
            } else {
                "SessionMcpHandler"
            }
        );

        // An unrecognised version string is never treated as legacy: the session
        // handler would serve it, hiding the version error the spec requires.
        let route_streamable = unrecognised_version || protocol_version.supports_streamable_http();

        if route_streamable {
            debug!(
                "Calling streamable handler for protocol {}",
                protocol_version.as_str()
            );
            let streamable_response = handler.streamable_handler.handle_request(req).await;
            debug!("Streamable handler completed");
            Ok(streamable_response)
        } else {
            // Use SessionMcpHandler for legacy clients (MCP 2024-11-05 and earlier)
            match handler.session_handler.handle_mcp_request(req).await {
                Ok(mcp_response) => Ok(mcp_response),
                Err(err) => {
                    error!("Request handling error: {}", err);
                    Ok(Response::builder()
                        .status(hyper::StatusCode::INTERNAL_SERVER_ERROR)
                        .body(
                            Full::new(Bytes::from(format!("Internal Server Error: {}", err)))
                                .map_err(|never| match never {})
                                .boxed_unsync(),
                        )
                        .unwrap())
                }
            }
        }
    } else {
        // Custom routes (e.g., .well-known)
        match handler.route_registry.match_route(path) {
            Ok(Some(route_handler)) => {
                debug!("Custom route matched: {}", path);
                // Convert Incoming body to type-erased RouteBody for handler portability
                let (parts, body) = req.into_parts();
                let boxed_req = Request::from_parts(parts, body.boxed_unsync());
                Ok(route_handler.handle(boxed_req).await)
            }
            Ok(None) => {
                // 404 for other paths
                Ok(Response::builder()
                    .status(hyper::StatusCode::NOT_FOUND)
                    .body(
                        Full::new(Bytes::from("Not Found"))
                            .map_err(|never| match never {})
                            .boxed_unsync(),
                    )
                    .unwrap())
            }
            Err(validation_err) => {
                // Path failed security validation — 400 Bad Request
                tracing::warn!(
                    "Route validation failed for path '{}': {}",
                    path,
                    validation_err
                );
                Ok(validation_err.into_response())
            }
        }
    };

    match response {
        Ok(mut final_response) => {
            // A custom route that sets its own CORS keeps it (a Server Card's
            // headers are spec-mandated); everything else gets the
            // server's.
            if handler.session_handler.config.enable_cors
                && !final_response
                    .headers()
                    .contains_key("Access-Control-Allow-Origin")
            {
                CorsLayer::apply_cors_headers(final_response.headers_mut());
            }
            Ok(final_response)
        }
        Err(e) => Err(e),
    }
}

/// Server statistics.
#[derive(Debug, Clone)]
pub struct ServerStats {
    /// Number of sessions currently held in session storage.
    pub sessions: usize,
    /// Number of stored SSE events across all sessions.
    pub events: usize,
    /// Name of the session storage backend in use.
    pub storage_type: String,
}

#[cfg(test)]
mod tests {

    /// The server serves on the caller's bound socket and reports
    /// its address as `bind_address`.
    #[cfg(feature = "protocol-2025-11-25")]
    #[tokio::test]
    async fn prebound_listener_serves_on_the_given_socket() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let server = HttpMcpServerBuilder::new().listener(listener).build();
        assert_eq!(server.config.bind_address, addr);
        tokio::spawn(async move {
            server.run().await.ok();
        });

        let mut stream = tokio::net::TcpStream::connect(addr).await.unwrap();
        stream
            .write_all(b"GET /mcp HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")
            .await
            .unwrap();
        let mut head = [0u8; 9];
        stream.read_exact(&mut head).await.unwrap();
        assert_eq!(&head, b"HTTP/1.1 ");
    }

    use super::*;
    use std::net::{IpAddr, Ipv4Addr};
    use std::sync::Arc;
    use turul_mcp_session_storage::InMemorySessionStorage;

    #[test]
    fn test_server_config_default() {
        let config = ServerConfig::default();
        assert_eq!(config.mcp_path, "/mcp");
        assert!(config.enable_cors);
        assert_eq!(config.max_body_size, 1024 * 1024);
    }

    #[test]
    fn test_builder() {
        let addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::new(0, 0, 0, 0)), 3000);
        let session_storage = Arc::new(InMemorySessionStorage::new());
        let server = HttpMcpServer::builder_with_storage(session_storage)
            .bind_address(addr)
            .mcp_path("/api/mcp")
            .cors(false)
            .max_body_size(2048)
            .build();

        assert_eq!(server.config.bind_address, addr);
        assert_eq!(server.config.mcp_path, "/api/mcp");
        assert!(!server.config.enable_cors);
        assert_eq!(server.config.max_body_size, 2048);
    }

    #[tokio::test]
    async fn test_server_stats() {
        let session_storage = Arc::new(InMemorySessionStorage::new());
        let server = HttpMcpServer::builder_with_storage(session_storage).build();

        let stats = server.get_stats().await;
        assert_eq!(stats.sessions, 0);
        assert_eq!(stats.events, 0);
        assert_eq!(stats.storage_type, "InMemory");
    }
}
