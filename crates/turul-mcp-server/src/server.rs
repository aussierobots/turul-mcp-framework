//! Core MCP server (`McpServer`) and the session-aware handlers that bridge MCP
//! protocol requests to business logic.
//!
//! Includes handlers for `initialize` (2025-11-25 lane), `server/discover`
//! (2026-07-28 lane), `tools/list` and `tools/call`, with session management
//! and lifecycle enforcement.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::Arc;

use async_trait::async_trait;
#[cfg(any(feature = "protocol-2025-11-25", feature = "dynamic-tools"))]
use tracing::info;
#[cfg(any(
    feature = "protocol-2025-11-25",
    feature = "dynamic-tools",
    feature = "ext-tasks"
))]
use tracing::warn;
use tracing::{debug, error};

use crate::handlers::McpHandler;
use crate::handlers::extract_request_meta_extra;
use crate::session::SessionEventDispatcher;

/// Event dispatcher backed by StreamManager for guaranteed persistence + live delivery.
/// Used by `SessionManager::broadcast_event()` to persist Custom events on the request path.
#[cfg(feature = "http")]
struct StreamManagerEventDispatcher {
    stream_manager: Arc<turul_http_mcp_server::StreamManager>,
}

#[cfg(feature = "http")]
#[async_trait]
impl SessionEventDispatcher for StreamManagerEventDispatcher {
    async fn dispatch_to_session(
        &self,
        session_id: &str,
        event_type: String,
        data: serde_json::Value,
    ) -> std::result::Result<(), String> {
        self.stream_manager
            .broadcast_to_session(session_id, event_type, data)
            .await
            .map(|_| ())
            .map_err(|e| e.to_string())
    }

    #[cfg(feature = "protocol-2026-07-28")]
    async fn dispatch_to_subscribers(
        &self,
        event_type: String,
        data: serde_json::Value,
    ) -> std::result::Result<(), String> {
        let failed = self
            .stream_manager
            .broadcast_to_all_sessions(event_type, data)
            .await
            .map_err(|e| e.to_string())?;
        if failed.is_empty() {
            Ok(())
        } else {
            Err(format!(
                "delivery failed for streams: {}",
                failed.join(", ")
            ))
        }
    }
}

/// Tool change notifier backed by SessionManager for restart/redeploy fingerprint mismatch.
/// Constructs the JSON-RPC notification payload centrally (same as ToolRegistry::broadcast_notification).
#[cfg(feature = "http")]
struct SessionManagerToolNotifier {
    session_manager: Arc<crate::session::SessionManager>,
}

#[cfg(feature = "http")]
#[async_trait]
impl turul_http_mcp_server::ToolChangeNotifier for SessionManagerToolNotifier {
    async fn notify_tools_changed(&self, session_id: &str) -> std::result::Result<(), String> {
        let notification = turul_rpc::JsonRpcNotification::new_no_params(
            "notifications/tools/list_changed".to_string(),
        );
        let data = serde_json::to_value(&notification).map_err(|e| e.to_string())?;
        self.session_manager
            .dispatch_custom_event(
                session_id,
                "notifications/tools/list_changed".to_string(),
                data,
            )
            .await
    }
}

#[cfg(feature = "protocol-2025-11-25")]
use crate::Result;
use crate::session::{SessionContext, SessionManager};
use crate::{McpServerBuilder, McpTool, tool::tool_to_descriptor};
use turul_rpc::JsonRpcHandler;

use turul_mcp_protocol::McpError;
use turul_mcp_protocol::*;

/// Main MCP server
pub struct McpServer {
    /// How long `shutdown` lets requests and tasks finish.
    #[cfg(feature = "protocol-2026-07-28")]
    pub(crate) shutdown_grace: std::time::Duration,
    /// The class each method and tool runs as.
    #[cfg(feature = "protocol-2026-07-28")]
    classes: crate::classes::Classes,
    /// Server implementation information
    pub implementation: Implementation,
    /// Server capabilities
    pub capabilities: ServerCapabilities,
    /// Registered tools
    tools: HashMap<String, Arc<dyn McpTool>>,
    /// Registered handlers
    handlers: HashMap<String, Arc<dyn McpHandler>>,
    /// Session manager for state persistence
    session_manager: Arc<SessionManager>,
    /// Session storage backend (shared between SessionManager and HTTP layer)
    session_storage: Option<Arc<turul_mcp_session_storage::BoxedSessionStorage>>,
    /// Optional client instructions
    instructions: Option<String>,
    /// Strict MCP lifecycle enforcement
    strict_lifecycle: bool,
    /// Middleware stack for request/response processing
    middleware_stack: crate::middleware::MiddlewareStack,
    /// Task runtime for long-running operations (None = tasks not supported)
    #[cfg(feature = "protocol-2025-11-25")]
    task_runtime: Option<Arc<crate::task::runtime::TaskRuntime>>,
    #[cfg(feature = "ext-tasks")]
    ext_tasks_runtime: Option<Arc<crate::ext_tasks::ExtTasksRuntime>>,
    #[cfg(feature = "ext-tasks")]
    ext_task_retention: Option<(turul_mcp_ext_tasks::RetentionPolicy, std::time::Duration)>,
    #[cfg(feature = "ext-tasks")]
    ext_task_tools: Arc<HashMap<String, crate::ext_tasks::ExtTaskElection>>,
    /// Custom HTTP route registry
    route_registry: Arc<turul_http_mcp_server::RouteRegistry>,
    /// Stable fingerprint of the registered tool set for session versioning
    tool_fingerprint: String,
    /// Dynamic tool registry (only in Dynamic mode)
    #[cfg(feature = "dynamic-tools")]
    tool_registry: Option<Arc<crate::tool_registry::ToolRegistry>>,
    /// Whether cross-instance coordination is enabled (explicit storage was provided)
    #[cfg(feature = "dynamic-tools")]
    coordination_enabled: bool,

    // HTTP configuration (if enabled)
    #[cfg(feature = "http")]
    bind_address: SocketAddr,
    #[cfg(feature = "http")]
    #[cfg(feature = "protocol-2025-11-25")]
    listener: Option<turul_http_mcp_server::PreboundListener>,
    #[cfg(feature = "http")]
    mcp_path: String,
    #[cfg(feature = "http")]
    enable_cors: bool,
    #[cfg(feature = "http")]
    enable_sse: bool,
    #[cfg(feature = "http")]
    allow_unauthenticated_ping: Option<bool>,
    #[cfg(feature = "http")]
    origin_policy: Option<turul_http_mcp_server::OriginPolicy>,
}

/// What a transport adapter needs to serve an [`McpServer`]; see
/// [`McpServer::transport_parts`]. Transports add only their own
/// I/O (an HTTP listener, the AWS Lambda runtime adapter, CORS, streaming).
#[cfg(feature = "http")]
pub struct TransportParts {
    /// Server identity.
    pub implementation: Implementation,
    /// Capabilities, as `server/discover` reports them.
    pub capabilities: ServerCapabilities,
    /// Client instructions.
    pub instructions: Option<String>,
    /// Every MCP method handler for the active lane.
    pub dispatcher: turul_rpc::JsonRpcDispatcher<McpError>,
    /// Session manager behind the handlers.
    pub session_manager: Arc<SessionManager>,
    /// Session storage the manager uses.
    pub session_storage: Arc<turul_mcp_session_storage::BoxedSessionStorage>,
    /// Middleware stack.
    pub middleware_stack: crate::middleware::MiddlewareStack,
    /// Custom HTTP routes.
    pub route_registry: Arc<turul_http_mcp_server::RouteRegistry>,
    /// Fingerprint of the registered tool set.
    pub tool_fingerprint: String,
    /// Delivers `notifications/tools/list_changed` through the session manager.
    pub tool_notifier: Arc<dyn turul_http_mcp_server::ToolChangeNotifier>,
    /// Origin policy set on the builder, if any.
    pub origin_policy: Option<turul_http_mcp_server::OriginPolicy>,
    /// 2025-11-25 task runtime, if configured.
    #[cfg(feature = "protocol-2025-11-25")]
    pub task_runtime: Option<Arc<crate::task::runtime::TaskRuntime>>,
    /// Dynamic tool registry, if in dynamic mode.
    #[cfg(feature = "dynamic-tools")]
    pub tool_registry: Option<Arc<crate::tool_registry::ToolRegistry>>,
    /// Whether cross-instance tool coordination is enabled.
    #[cfg(feature = "dynamic-tools")]
    pub coordination_enabled: bool,
}

impl McpServer {
    /// Creates a new MCP server; use [`McpServer::builder`] instead.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new(
        implementation: Implementation,
        capabilities: ServerCapabilities,
        tools: HashMap<String, Arc<dyn McpTool>>,
        handlers: HashMap<String, Arc<dyn McpHandler>>,
        instructions: Option<String>,
        session_timeout_minutes: Option<u64>,
        session_cleanup_interval_seconds: Option<u64>,
        session_storage: Option<Arc<turul_mcp_session_storage::BoxedSessionStorage>>,
        #[cfg(feature = "protocol-2025-11-25")] task_runtime: Option<
            Arc<crate::task::runtime::TaskRuntime>,
        >,
        #[cfg(feature = "ext-tasks")] ext_tasks_runtime: Option<
            Arc<crate::ext_tasks::ExtTasksRuntime>,
        >,
        #[cfg(feature = "ext-tasks")] ext_task_retention: Option<(
            turul_mcp_ext_tasks::RetentionPolicy,
            std::time::Duration,
        )>,
        #[cfg(feature = "ext-tasks")] ext_task_tools: Arc<
            HashMap<String, crate::ext_tasks::ExtTaskElection>,
        >,
        strict_lifecycle: bool,
        middleware_stack: crate::middleware::MiddlewareStack,
        route_registry: Arc<turul_http_mcp_server::RouteRegistry>,
        tool_fingerprint: String,
        #[cfg(feature = "dynamic-tools")] dynamic_tools: bool,
        #[cfg(feature = "dynamic-tools")] server_state_storage: Option<
            Arc<dyn turul_mcp_server_state_storage::ServerStateStorage>,
        >,
        #[cfg(feature = "http")] bind_address: SocketAddr,
        #[cfg(all(feature = "http", feature = "protocol-2025-11-25"))] listener: Option<
            turul_http_mcp_server::PreboundListener,
        >,
        #[cfg(feature = "http")] mcp_path: String,
        #[cfg(feature = "http")] enable_cors: bool,
        #[cfg(feature = "http")] enable_sse: bool,
        #[cfg(feature = "http")] allow_unauthenticated_ping: Option<bool>,
        #[cfg(feature = "http")] origin_policy: Option<turul_http_mcp_server::OriginPolicy>,
    ) -> Self {
        // Create session manager with server capabilities, custom timeouts, and storage
        let session_manager = match &session_storage {
            Some(storage) => {
                if let (Some(timeout_mins), Some(cleanup_secs)) =
                    (session_timeout_minutes, session_cleanup_interval_seconds)
                {
                    Arc::new(SessionManager::with_storage_and_timeouts(
                        Arc::clone(storage),
                        capabilities.clone(),
                        std::time::Duration::from_secs(timeout_mins * 60),
                        std::time::Duration::from_secs(cleanup_secs),
                    ))
                } else {
                    Arc::new(SessionManager::with_storage_and_timeouts(
                        Arc::clone(storage),
                        capabilities.clone(),
                        std::time::Duration::from_secs(30 * 60), // Default 30 minutes
                        std::time::Duration::from_secs(60),      // Default 1 minute
                    ))
                }
            }
            None => {
                // Default to InMemory storage
                if let (Some(timeout_mins), Some(cleanup_secs)) =
                    (session_timeout_minutes, session_cleanup_interval_seconds)
                {
                    Arc::new(SessionManager::with_timeouts(
                        capabilities.clone(),
                        std::time::Duration::from_secs(timeout_mins * 60),
                        std::time::Duration::from_secs(cleanup_secs),
                    ))
                } else {
                    Arc::new(SessionManager::new(capabilities.clone()))
                }
            }
        };

        // Debug: Log session storage configuration
        if let Some(storage) = &session_storage {
            debug!(
                "McpServer configured with session storage backend: {:p}",
                storage
            );
        } else {
            debug!("McpServer configured without session storage");
        }

        // Coordination (sync/polling/check_for_changes) is enabled only for shared backends
        // that can be accessed by multiple instances. InMemory and SQLite are local-only.
        // Only PostgreSQL and DynamoDB are shared/coordination-capable.
        #[cfg(feature = "dynamic-tools")]
        let coordination_enabled = server_state_storage
            .as_ref()
            .map(|s| matches!(s.backend_name(), "PostgreSQL" | "DynamoDB"))
            .unwrap_or(false);

        #[cfg(feature = "dynamic-tools")]
        let tool_registry = if dynamic_tools {
            Some(Arc::new(Self::create_tool_registry(
                tools.clone(),
                session_manager.clone(),
                server_state_storage,
            )))
        } else {
            None
        };

        Self {
            #[cfg(feature = "protocol-2026-07-28")]
            shutdown_grace: std::time::Duration::from_secs(30),
            #[cfg(feature = "protocol-2026-07-28")]
            classes: crate::classes::Classes::default(),
            implementation,
            capabilities,
            tools,
            handlers,
            session_manager,
            session_storage,
            #[cfg(feature = "protocol-2025-11-25")]
            task_runtime,
            #[cfg(feature = "ext-tasks")]
            ext_tasks_runtime,
            #[cfg(feature = "ext-tasks")]
            ext_task_retention,
            #[cfg(feature = "ext-tasks")]
            ext_task_tools,
            instructions,
            strict_lifecycle,
            middleware_stack,
            route_registry,
            tool_fingerprint,
            #[cfg(feature = "dynamic-tools")]
            tool_registry,
            #[cfg(feature = "dynamic-tools")]
            coordination_enabled,
            #[cfg(feature = "http")]
            bind_address,
            #[cfg(feature = "http")]
            #[cfg(feature = "protocol-2025-11-25")]
            listener,
            #[cfg(feature = "http")]
            mcp_path,
            #[cfg(feature = "http")]
            enable_cors,
            #[cfg(feature = "http")]
            enable_sse,
            #[cfg(feature = "http")]
            allow_unauthenticated_ping,
            #[cfg(feature = "http")]
            origin_policy,
        }
    }

    /// Creates a new builder.
    ///
    /// # Examples
    /// ```rust,no_run
    /// use turul_mcp_server::McpServer;
    ///
    /// let builder = McpServer::builder()
    ///     .name("my-server")
    ///     .version("1.0.0");
    /// ```
    pub fn builder() -> McpServerBuilder {
        McpServerBuilder::new()
    }

    /// Creates a `ToolRegistry` with optional shared storage for coordination.
    ///
    /// If explicit storage is provided, it is used for cross-instance coordination.
    /// Otherwise, an in-memory backend is created automatically.
    #[cfg(feature = "dynamic-tools")]
    fn create_tool_registry(
        compiled_tools: HashMap<String, Arc<dyn McpTool>>,
        session_manager: Arc<SessionManager>,
        server_state_storage: Option<Arc<dyn turul_mcp_server_state_storage::ServerStateStorage>>,
    ) -> crate::tool_registry::ToolRegistry {
        let storage = server_state_storage.unwrap_or_else(|| {
            Arc::new(turul_mcp_server_state_storage::InMemoryServerStateStorage::new())
        });
        crate::tool_registry::ToolRegistry::new(compiled_tools, session_manager, storage)
    }

    /// Activates a precompiled tool at runtime. Only available in `Dynamic` mode.
    ///
    /// Connected clients receive `notifications/tools/list_changed` via SSE.
    /// Existing sessions continue — fingerprint is updated on next request.
    /// `tools/list` reflects the change immediately via the live registry.
    #[cfg(feature = "dynamic-tools")]
    pub async fn activate_tool(
        &self,
        name: &str,
    ) -> std::result::Result<bool, crate::tool_registry::ToolRegistryError> {
        match &self.tool_registry {
            Some(registry) => registry.activate_tool(name).await,
            None => Err(crate::tool_registry::ToolRegistryError::NotCompiled(
                format!(
                    "Cannot activate tool '{}': server is not in Dynamic mode",
                    name
                ),
            )),
        }
    }

    /// Deactivates a precompiled tool at runtime. Only available in `Dynamic` mode.
    #[cfg(feature = "dynamic-tools")]
    pub async fn deactivate_tool(
        &self,
        name: &str,
    ) -> std::result::Result<bool, crate::tool_registry::ToolRegistryError> {
        match &self.tool_registry {
            Some(registry) => registry.deactivate_tool(name).await,
            None => Err(crate::tool_registry::ToolRegistryError::NotCompiled(
                format!(
                    "Cannot deactivate tool '{}': server is not in Dynamic mode",
                    name
                ),
            )),
        }
    }

    /// Returns the dynamic tool registry, if in Dynamic mode.
    #[cfg(feature = "dynamic-tools")]
    pub fn tool_registry(&self) -> Option<&Arc<crate::tool_registry::ToolRegistry>> {
        self.tool_registry.as_ref()
    }

    /// Returns the server's configured capabilities.
    pub fn capabilities(&self) -> &turul_mcp_protocol::ServerCapabilities {
        &self.capabilities
    }

    /// Returns the task runtime, if task support is configured.
    #[cfg(feature = "protocol-2025-11-25")]
    pub fn task_runtime(&self) -> Option<&Arc<crate::task::runtime::TaskRuntime>> {
        self.task_runtime.as_ref()
    }

    /// Whether a task runtime is configured (always false when tasks are not part of the spec).
    fn has_task_runtime(&self) -> bool {
        #[cfg(feature = "protocol-2025-11-25")]
        {
            self.task_runtime.is_some()
        }
        #[cfg(not(feature = "protocol-2025-11-25"))]
        {
            false
        }
    }

    /// Runs the server with the default transport (HTTP if available).
    #[cfg(feature = "protocol-2025-11-25")]
    pub async fn run(&self) -> Result<()> {
        #[cfg(feature = "http")]
        {
            self.run_http().await
        }
        #[cfg(not(feature = "http"))]
        {
            // If no HTTP feature, we can't run without transport
            Err(McpError::configuration(
                "No transport available. Enable the 'http' feature to use HTTP transport.",
            ))
        }
    }

    /// Registers `handler` for `method`, to run as that method's class.
    fn register_classed<H>(
        &self,
        dispatcher: &mut turul_rpc::JsonRpcDispatcher<McpError>,
        method: &str,
        handler: H,
    ) where
        H: JsonRpcHandler<Error = McpError> + 'static,
    {
        #[cfg(feature = "protocol-2026-07-28")]
        let handler = crate::classes::Classed {
            class: self.classes.of(method, None),
            inner: Arc::new(handler),
        };
        dispatcher.register_method(method.to_string(), handler);
    }

    /// Every MCP method handler for the active protocol lane, in one
    /// dispatcher. The single owner of method registration: the HTTP
    /// transport ([`Self::run_http`]) and other transports
    /// ([`Self::transport_parts`], e.g. AWS Lambda) serve exactly this table.
    /// Handlers registered through the builder come last, so they win a
    /// method name.
    fn mcp_dispatcher(&self) -> turul_rpc::JsonRpcDispatcher<McpError> {
        let mut dispatcher = turul_rpc::JsonRpcDispatcher::<McpError>::new();

        // Session-aware tool handler (with optional task runtime for async execution)
        #[cfg_attr(
            not(any(feature = "protocol-2025-11-25", feature = "dynamic-tools")),
            allow(unused_mut)
        )]
        let mut tool_handler = SessionAwareToolHandler::new(
            self.tools.clone(),
            self.session_manager.clone(),
            self.strict_lifecycle,
        );
        #[cfg(feature = "protocol-2025-11-25")]
        if let Some(ref runtime) = self.task_runtime {
            tool_handler = tool_handler.with_task_runtime(Arc::clone(runtime));
        }
        #[cfg(feature = "ext-tasks")]
        if let Some(ref runtime) = self.ext_tasks_runtime {
            tool_handler =
                tool_handler.with_ext_tasks(Arc::clone(runtime), Arc::clone(&self.ext_task_tools));
        }
        #[cfg(feature = "protocol-2026-07-28")]
        {
            tool_handler.classes = self.classes.clone();
        }
        #[cfg(feature = "dynamic-tools")]
        if let Some(ref registry) = self.tool_registry {
            tool_handler = tool_handler.with_tool_registry(Arc::clone(registry));
        }

        #[cfg_attr(not(feature = "dynamic-tools"), allow(unused_mut))]
        let mut list_handler = ListToolsHandler::new_with_session_manager(
            self.tools.clone(),
            self.session_manager.clone(),
            self.strict_lifecycle,
            self.has_task_runtime(),
        );
        #[cfg(feature = "dynamic-tools")]
        if let Some(ref registry) = self.tool_registry {
            list_handler = list_handler.with_tool_registry(Arc::clone(registry));
        }
        self.register_classed(&mut dispatcher, "tools/list", list_handler);
        dispatcher.register_method("tools/call".to_string(), tool_handler);

        // Session-aware initialize handler (2025-11-25 stateful handshake; the
        // 2026-07-28 stateless core has no `initialize` method).
        #[cfg(feature = "protocol-2025-11-25")]
        {
            #[cfg_attr(not(feature = "dynamic-tools"), allow(unused_mut))]
            let mut init_handler = SessionAwareInitializeHandler::new(
                self.implementation.clone(),
                self.capabilities.clone(),
                self.instructions.clone(),
                self.session_manager.clone(),
                self.strict_lifecycle,
                self.tool_fingerprint.clone(),
            );
            #[cfg(feature = "dynamic-tools")]
            if let Some(ref registry) = self.tool_registry {
                init_handler = init_handler.with_tool_registry(Arc::clone(registry));
            }
            dispatcher.register_method("initialize".to_string(), init_handler);
        }

        #[cfg(feature = "protocol-2026-07-28")]
        self.register_classed(
            &mut dispatcher,
            SERVER_DISCOVER_METHOD,
            DiscoverHandler::new(self.capabilities.clone(), self.instructions.clone()),
        );

        // Every MCP handler registered through the builder, session-aware.
        for (method, handler) in &self.handlers {
            self.register_classed(
                &mut dispatcher,
                method,
                SessionAwareMcpHandlerBridge::new(
                    handler.clone(),
                    self.session_manager.clone(),
                    self.strict_lifecycle,
                ),
            );
        }

        // notifications/initialized exists only in the 2025-11-25 lifecycle.
        #[cfg(feature = "protocol-2025-11-25")]
        {
            use crate::handlers::InitializedNotificationHandler;
            dispatcher.register_method(
                "notifications/initialized".to_string(),
                SessionAwareMcpHandlerBridge::new(
                    Arc::new(InitializedNotificationHandler::new(
                        self.session_manager.clone(),
                    )),
                    self.session_manager.clone(),
                    self.strict_lifecycle,
                ),
            );
        }

        dispatcher
    }

    /// Returns everything a transport adapter needs to serve this server without
    /// re-assembling any of it: the method dispatcher, capabilities,
    /// identity, session machinery, middleware and custom routes. The HTTP
    /// transport is built from the same pieces.
    #[cfg(feature = "http")]
    pub fn transport_parts(&self) -> TransportParts {
        TransportParts {
            implementation: self.implementation.clone(),
            capabilities: self.capabilities.clone(),
            instructions: self.instructions.clone(),
            dispatcher: self.mcp_dispatcher(),
            session_manager: Arc::clone(&self.session_manager),
            session_storage: self.session_manager.get_storage(),
            middleware_stack: self.middleware_stack.clone(),
            route_registry: Arc::clone(&self.route_registry),
            tool_fingerprint: self.tool_fingerprint.clone(),
            tool_notifier: Arc::new(SessionManagerToolNotifier {
                session_manager: Arc::clone(&self.session_manager),
            }),
            origin_policy: self.origin_policy.clone(),
            #[cfg(feature = "protocol-2025-11-25")]
            task_runtime: self.task_runtime.clone(),
            #[cfg(feature = "dynamic-tools")]
            tool_registry: self.tool_registry.clone(),
            #[cfg(feature = "dynamic-tools")]
            coordination_enabled: self.coordination_enabled,
        }
    }

    /// Builds the HTTP server builder with every MCP method handler
    /// registered for the active protocol lane, WITHOUT binding or running.
    /// Single source of method registration shared by `run_http` and
    /// `run_with_sse_access` so the two entry points cannot register divergent
    /// method sets, and reused by [`registered_methods`](Self::registered_methods).
    #[cfg(feature = "http")]
    fn build_configured_http_builder(&self) -> turul_http_mcp_server::HttpMcpServerBuilder {
        let session_storage = self.session_manager.get_storage();
        debug!("Configuring HTTP MCP server with session storage backend");
        #[allow(deprecated)] // get_sse: 2026-lane-deprecated; pass-through stays for the 2025 lane
        let mut builder =
            turul_http_mcp_server::HttpMcpServer::builder_with_storage(session_storage)
                .bind_address(self.bind_address)
                .mcp_path(&self.mcp_path)
                .cors(self.enable_cors)
                .get_sse(self.enable_sse) // GET SSE controlled by main server enable_sse flag
                .server_capabilities(self.capabilities.clone())
                .server_info(self.implementation.clone())
                .with_middleware_stack(Arc::new(self.middleware_stack.clone()))
                .route_registry(Arc::clone(&self.route_registry))
                .tool_fingerprint(self.tool_fingerprint.clone())
                .tool_notifier(Arc::new(SessionManagerToolNotifier {
                    session_manager: Arc::clone(&self.session_manager),
                }))
                .register_dispatcher(self.mcp_dispatcher());

        if let Some(allow) = self.allow_unauthenticated_ping {
            builder = builder.allow_unauthenticated_ping(allow);
        }
        if let Some(policy) = self.origin_policy.clone() {
            builder = builder.origin_policy(policy);
        }
        #[cfg(feature = "protocol-2025-11-25")]
        if let Some(ref listener) = self.listener {
            builder = builder.prebound_listener(listener.clone());
        }
        builder
    }

    /// Returns the JSON-RPC method names this server registers for the active protocol
    /// lane. Mirrors `LambdaMcpServerBuilder`'s handler accessor of the same
    /// name so a cross-builder parity test can assert both register an identical
    /// set — catching the class of bug where one transport silently omits a
    /// method (e.g. `server/discover`).
    #[cfg(feature = "http")]
    pub fn registered_methods(&self) -> Vec<String> {
        self.build_configured_http_builder()
            .build()
            .registered_methods()
    }

    /// Starts what runs beside the requests and returns the HTTP server, not yet serving.
    #[cfg(feature = "protocol-2026-07-28")]
    pub(crate) fn with_shutdown_grace(mut self, grace: std::time::Duration) -> Self {
        self.shutdown_grace = grace;
        self
    }

    #[cfg(feature = "protocol-2026-07-28")]
    pub(crate) fn with_classes(mut self, classes: crate::classes::Classes) -> Self {
        self.classes = classes;
        self
    }

    /// Returns the class `method` runs as, `tool` being the tool a `tools/call` names.
    #[cfg(feature = "protocol-2026-07-28")]
    #[doc(hidden)]
    pub fn class_of(&self, method: &str, tool: Option<&str>) -> crate::TaskClass {
        self.classes.of(method, tool)
    }

    /// The Tasks runtime, which `shutdown` settles.
    #[cfg(feature = "ext-tasks")]
    pub(crate) fn tasks(&self) -> Option<Arc<crate::ext_tasks::ExtTasksRuntime>> {
        self.ext_tasks_runtime.clone()
    }

    /// Starts, on `scope`, the work an extension runs beside requests. For a transport that
    /// hosts the handlers itself, such as the Lambda one.
    #[cfg(feature = "protocol-2026-07-28")]
    #[doc(hidden)]
    pub fn start_workers(&self, scope: &turul_rt_core::TaskScope) {
        #[cfg(feature = "ext-tasks")]
        if let Some(runtime) = &self.ext_tasks_runtime {
            runtime.run_on(scope.handle(), self.classes.clone());
            if let Some((policy, interval)) = self.ext_task_retention.clone() {
                scope.spawn(Arc::clone(runtime).sweep(policy, interval));
            }
        }
        #[cfg(not(feature = "ext-tasks"))]
        let _ = scope;
    }

    #[cfg(feature = "http")]
    pub(crate) async fn prepare(
        &self,
        #[cfg(feature = "protocol-2026-07-28")] scope: &turul_rt_core::TaskScope,
    ) -> turul_http_mcp_server::HttpMcpServer {
        #[cfg(feature = "protocol-2026-07-28")]
        self.start_workers(scope);

        // Start session cleanup task
        #[cfg(feature = "protocol-2025-11-25")]
        let _cleanup_task = self.session_manager.clone().start_cleanup_task();

        // Recover stuck tasks on startup (tasks stuck in Working/InputRequired after unclean shutdown)
        #[cfg(feature = "protocol-2025-11-25")]
        if let Some(ref runtime) = self.task_runtime {
            match runtime.recover_stuck_tasks().await {
                Ok(recovered) if !recovered.is_empty() => {
                    info!(
                        count = recovered.len(),
                        "Recovered stuck tasks from previous session"
                    );
                }
                Err(e) => {
                    warn!(error = %e, "Failed to recover stuck tasks on startup");
                }
                _ => {}
            }
        }

        // Sync tool registry with shared storage on startup (coordination mode only)
        #[cfg(feature = "dynamic-tools")]
        if self.coordination_enabled
            && let Some(ref registry) = self.tool_registry
        {
            match registry.sync_from_storage().await {
                Ok(crate::tool_registry::SyncResult::InitializedStorage) => {
                    info!("Dynamic: initialized shared storage with local tool state");
                }
                Ok(crate::tool_registry::SyncResult::InSync) => {
                    info!("Dynamic: local tools match shared storage");
                }
                Ok(crate::tool_registry::SyncResult::UpdatedStorage { old_fingerprint }) => {
                    warn!(
                        "Dynamic: updated shared storage (old fingerprint: {}). Other running instances may be serving stale tools.",
                        old_fingerprint
                    );
                }
                Err(e) => {
                    error!(
                        "Dynamic: failed to sync with shared storage: {}. Continuing with local state.",
                        e
                    );
                }
            }

            // Start background polling for cross-instance changes
            let poll_interval = registry.check_ttl();
            let poll = Arc::clone(registry).poll(poll_interval);
            #[cfg(feature = "protocol-2025-11-25")]
            tokio::spawn(poll);
            #[cfg(feature = "protocol-2026-07-28")]
            scope.spawn(poll);
            debug!(
                "Dynamic: started background polling (interval: {:?})",
                poll_interval
            );
        }

        let http_server = self.build_configured_http_builder().build();

        // SSE is integrated directly into the session management. On 2026-07-28
        // change notifications go to `subscriptions/listen` streams whatever the
        // GET SSE flag says, so the dispatcher is always installed.
        if cfg!(feature = "protocol-2026-07-28") || self.enable_sse {
            debug!("SSE support enabled with integrated session management");

            // Install awaited event dispatcher for guaranteed persistence
            self.install_event_dispatcher(&http_server).await;
        }

        http_server
    }

    /// Runs the server with HTTP transport (requires the `http` feature).
    #[cfg(feature = "http")]
    #[cfg(feature = "protocol-2025-11-25")]
    pub async fn run_http(&self) -> Result<()> {
        info!(
            "Starting MCP server: {} v{}",
            self.implementation.name, self.implementation.version
        );
        #[cfg(feature = "protocol-2025-11-25")]
        info!("Session management: enabled with automatic cleanup");

        if self.enable_sse {
            info!("SSE notifications: enabled at GET {}", self.mcp_path);
        }

        let http_server = self.prepare().await;
        http_server.run().await.map_err(|http_err| match http_err {
            turul_http_mcp_server::HttpMcpError::Mcp(mcp_err) => mcp_err,
            turul_http_mcp_server::HttpMcpError::Http(http_err) => {
                McpError::transport(&http_err.to_string())
            }
            turul_http_mcp_server::HttpMcpError::JsonRpc(rpc_err) => {
                McpError::json_rpc_protocol(&rpc_err.to_string())
            }
            turul_http_mcp_server::HttpMcpError::Serialization(ser_err) => {
                McpError::SerializationError(ser_err)
            }
            turul_http_mcp_server::HttpMcpError::Io(io_err) => McpError::IoError(io_err),
            turul_http_mcp_server::HttpMcpError::InvalidRequest(msg) => {
                McpError::InvalidParameters(msg)
            }
        })?;
        Ok(())
    }

    /// Installs the awaited event dispatcher backed by `StreamManager`.
    /// This makes `broadcast_event()` persist Custom events synchronously
    /// on the request path, rather than relying on the detached bridge task.
    #[cfg(feature = "http")]
    async fn install_event_dispatcher(&self, http_server: &turul_http_mcp_server::HttpMcpServer) {
        let stream_manager = http_server.get_stream_manager();
        let dispatcher = Arc::new(StreamManagerEventDispatcher { stream_manager });
        self.session_manager.set_event_dispatcher(dispatcher).await;
        debug!("Event dispatcher installed (guaranteed persistence for Custom events)");
    }

    /// Runs the server and returns the HTTP server handle for SSE access (requires the `http` feature).
    #[cfg(feature = "http")]
    #[cfg(feature = "protocol-2025-11-25")]
    pub async fn run_with_sse_access(
        &self,
    ) -> Result<(
        turul_http_mcp_server::HttpMcpServer,
        tokio::task::JoinHandle<turul_http_mcp_server::Result<()>>,
    )> {
        info!(
            "Starting MCP server: {} v{}",
            self.implementation.name, self.implementation.version
        );
        #[cfg(feature = "protocol-2025-11-25")]
        info!("Session management: enabled with automatic cleanup");

        if self.enable_sse {
            info!("SSE notifications: enabled - SSE manager available for notifications");
        }

        let http_server = self.prepare().await;

        // Run server in background task
        let server_task = {
            let server = http_server.clone();
            tokio::spawn(async move { server.run().await })
        };

        Ok((http_server, server_task))
    }

    /// Returns session storage configuration info.
    pub fn session_storage_info(&self) -> &str {
        if let Some(storage) = &self.session_storage {
            debug!(
                "Accessing session storage for info - backend is configured: {:p}",
                storage
            );
            "Backend configured"
        } else {
            "No backend configured"
        }
    }
}

/// Session-aware bridge handler that adapts `McpHandler` to `JsonRpcHandler`.
///
/// Provides session management and lifecycle enforcement for custom MCP handlers,
/// automatically injecting session context and enforcing initialization requirements.
pub struct SessionAwareMcpHandlerBridge {
    handler: Arc<dyn McpHandler>,
    session_manager: Arc<SessionManager>,
    strict_lifecycle: bool,
}

impl SessionAwareMcpHandlerBridge {
    /// Creates a new session-aware handler bridge.
    pub fn new(
        handler: Arc<dyn McpHandler>,
        session_manager: Arc<SessionManager>,
        strict_lifecycle: bool,
    ) -> Self {
        Self {
            handler,
            session_manager,
            strict_lifecycle,
        }
    }
}

#[async_trait]
impl JsonRpcHandler for SessionAwareMcpHandlerBridge {
    type Error = McpError;

    async fn handle(
        &self,
        method: &str,
        params: Option<turul_rpc::RequestParams>,
        session_context: Option<turul_rpc::r#async::SessionContext>,
    ) -> std::result::Result<serde_json::Value, McpError> {
        debug!("Handling {} request via session-aware bridge", method);

        // Convert JSON-RPC SessionContext to MCP SessionContext
        let mcp_session_context = if let Some(json_rpc_ctx) = session_context {
            debug!(
                "Converting JSON-RPC session context: session_id={}",
                json_rpc_ctx.session_id
            );
            Some(SessionContext::from_json_rpc_with_broadcaster(
                json_rpc_ctx,
                self.session_manager.get_storage(),
            ))
        } else {
            // Fallback: extract session ID from params
            let session_id = extract_session_id_from_params(&params);
            if let Some(sid) = session_id {
                debug!("Fallback: extracted session_id from params: {}", sid);
                self.session_manager.create_session_context(&sid)
            } else {
                None
            }
        };

        // MCP Lifecycle Guard: Ensure session is initialized before allowing operations (if strict mode enabled).
        // The 2026-07-28 stateless core has no initialize/initialized handshake, so there is no
        // "uninitialized" state to guard against — the check applies only to the 2025-11-25 lifecycle.
        if cfg!(feature = "protocol-2025-11-25")
            && self.strict_lifecycle
            && method != "initialize"
            && method != "notifications/initialized"
            && let Some(ref session_ctx) = mcp_session_context
        {
            let session_initialized = self
                .session_manager
                .is_session_initialized(&session_ctx.session_id)
                .await;
            if !session_initialized {
                debug!(
                    "🚫 STRICT MODE: Rejecting {} request for session {} - session not yet initialized (waiting for notifications/initialized)",
                    method, session_ctx.session_id
                );
                return Err(McpError::SessionError(
                        "Session not initialized - client must send notifications/initialized first (strict lifecycle mode)".to_string()
                    ));
            }
        }

        // Convert JSON-RPC params to Value
        let mcp_params = params.map(|p| p.to_value());

        // Call the MCP handler with session context - propagate errors directly
        match self
            .handler
            .handle_with_session(mcp_params, mcp_session_context)
            .await
        {
            Ok(result) => Ok(result),
            Err(error) => {
                error!("MCP handler error: {}", error);
                Err(error) // Propagate McpError directly, no double-wrapping!
            }
        }
    }

    async fn handle_notification(
        &self,
        method: &str,
        params: Option<turul_rpc::RequestParams>,
        session_context: Option<turul_rpc::r#async::SessionContext>,
    ) -> std::result::Result<(), McpError> {
        debug!("Handling {} notification via session-aware bridge", method);

        // Convert JSON-RPC SessionContext to MCP SessionContext
        let mcp_session_context = session_context.map(|json_rpc_ctx| {
            SessionContext::from_json_rpc_with_broadcaster(
                json_rpc_ctx,
                self.session_manager.get_storage(),
            )
        });

        // MCP Lifecycle Guard for notifications: Allow notifications/initialized to pass through
        // but enforce lifecycle for other notifications if strict mode is enabled
        if cfg!(feature = "protocol-2025-11-25")
            && self.strict_lifecycle
            && method != "notifications/initialized"
            && let Some(ref session_ctx) = mcp_session_context
        {
            let session_initialized = self
                .session_manager
                .is_session_initialized(&session_ctx.session_id)
                .await;
            if !session_initialized {
                tracing::debug!(
                    "🚫 STRICT MODE: Rejecting notification {} for session {} - session not yet initialized",
                    method,
                    session_ctx.session_id
                );
                return Err(McpError::SessionError(
                    "Session not initialized - client must send notifications/initialized first (strict lifecycle mode)".to_string()
                ));
            }
        }

        // Convert JSON-RPC params to Value
        let mcp_params = params.map(|p| p.to_value());

        // Call the MCP handler's handle_with_session method for notifications
        match self
            .handler
            .handle_with_session(mcp_params, mcp_session_context)
            .await
        {
            Ok(_result) => Ok(()), // Notifications don't return values
            Err(error) => {
                tracing::error!("MCP notification handler error: {}", error);
                Err(error)
            }
        }
    }

    fn supported_methods(&self) -> Vec<String> {
        self.handler.supported_methods()
    }
}

/// Extracts a session ID from request parameters; always returns `None`.
fn extract_session_id_from_params(_params: &Option<turul_rpc::RequestParams>) -> Option<String> {
    None
}

/// Session-aware handler for `initialize` requests.
#[cfg(feature = "protocol-2025-11-25")]
pub struct SessionAwareInitializeHandler {
    implementation: Implementation,
    capabilities: ServerCapabilities,
    instructions: Option<String>,
    session_manager: Arc<SessionManager>,
    strict_lifecycle: bool,
    tool_fingerprint: String,
    /// Live tool registry for Dynamic mode — if set, the current registry fingerprint
    /// is used instead of the build-time `tool_fingerprint`. This ensures new sessions
    /// created after runtime tool mutations get the correct baseline.
    #[cfg(feature = "dynamic-tools")]
    tool_registry: Option<Arc<crate::tool_registry::ToolRegistry>>,
}

#[cfg(feature = "protocol-2025-11-25")]
impl SessionAwareInitializeHandler {
    pub fn new(
        implementation: Implementation,
        capabilities: ServerCapabilities,
        instructions: Option<String>,
        session_manager: Arc<SessionManager>,
        strict_lifecycle: bool,
        tool_fingerprint: String,
    ) -> Self {
        Self {
            implementation,
            capabilities,
            instructions,
            session_manager,
            strict_lifecycle,
            tool_fingerprint,
            #[cfg(feature = "dynamic-tools")]
            tool_registry: None,
        }
    }

    /// Set the live tool registry for Dynamic mode fingerprint resolution.
    #[cfg(feature = "dynamic-tools")]
    pub fn with_tool_registry(mut self, registry: Arc<crate::tool_registry::ToolRegistry>) -> Self {
        self.tool_registry = Some(registry);
        self
    }

    /// Negotiates the protocol version with the client.
    ///
    /// The negotiation follows this priority:
    /// 1. Use the client's requested version if the server supports it
    /// 2. Use the highest supported version not newer than the requested one
    /// 3. Return an error if no supported version is at or below the requested one
    ///
    /// An unrecognised date-like version newer than `McpVersion::LATEST` falls back to `LATEST`;
    /// any other unrecognised or malformed version string is an error.
    fn negotiate_version(&self, client_version: &str) -> std::result::Result<McpVersion, String> {
        use turul_mcp_protocol::version::McpVersion;

        // Try to parse client's requested version
        let requested_version = match client_version.parse::<McpVersion>() {
            Ok(version) => version,
            Err(_) => {
                // Unknown version - check if it's newer than what we support
                // If it looks like a valid date format but we don't know it,
                // we need to check if it's likely newer or older than our range
                if client_version.matches('-').count() == 2 {
                    // Check if it's likely newer than our latest supported version
                    if client_version > McpVersion::LATEST.as_str() {
                        // Assume it's newer, use latest as fallback
                        McpVersion::LATEST
                    } else if client_version < "2024-11-05" {
                        // Too old, we don't support versions before our minimum
                        return Err(format!(
                            "Cannot negotiate compatible version with client version {} (server requires at least {})",
                            client_version, "2024-11-05"
                        ));
                    } else {
                        // Unknown version between our supported range - shouldn't happen
                        return Err(format!("Unknown protocol version: {}", client_version));
                    }
                } else {
                    return Err(format!(
                        "Invalid protocol version format: {}",
                        client_version
                    ));
                }
            }
        };

        // Define server's supported versions (all versions from 2024-11-05 to current)
        let supported_versions = [
            McpVersion::V2024_11_05,
            McpVersion::V2025_03_26,
            McpVersion::V2025_06_18,
            McpVersion::V2025_11_25,
        ];

        // Strategy 1: If server supports client's requested version, use it
        if supported_versions.contains(&requested_version) {
            return Ok(requested_version);
        }

        // Strategy 2: Find highest supported version ≤ client requested version
        // This allows clients to request newer versions while falling back gracefully
        let compatible_versions: Vec<_> = supported_versions
            .iter()
            .filter(|&&v| v <= requested_version)
            .collect();

        if let Some(&&best_version) = compatible_versions.iter().max() {
            Ok(best_version)
        } else {
            // Strategy 3: No compatible version found - client too old
            Err(format!(
                "Cannot negotiate compatible version with client version {} (server requires at least {})",
                client_version,
                supported_versions.iter().min().unwrap()
            ))
        }
    }

    /// Returns the server capabilities for the negotiated protocol version.
    ///
    /// No capability currently differs by version, so the configured
    /// capabilities are returned unchanged.
    fn adjust_capabilities_for_version(&self, version: McpVersion) -> ServerCapabilities {
        let adjusted = self.capabilities.clone();

        // Before version 2025-06-18, _meta field support wasn't available
        // So we don't need to adjust capabilities for that specifically since it's
        // handled at the protocol level.

        // Before version 2025-03-26, streamable HTTP wasn't available
        // But HTTP transport capability isn't explicitly declared in ServerCapabilities,
        // so no adjustment needed here.

        // All other capabilities (tools, resources, prompts, etc.) are version-independent
        // in terms of their basic functionality.

        debug!(
            "Server capabilities adjusted for protocol version {}",
            version
        );
        debug!(
            "Capabilities: logging={}, tools={}, resources={}, prompts={}",
            adjusted.logging.is_some(),
            adjusted.tools.is_some(),
            adjusted.resources.is_some(),
            adjusted.prompts.is_some()
        );

        adjusted
    }
}

#[cfg(feature = "protocol-2025-11-25")]
#[async_trait]
impl JsonRpcHandler for SessionAwareInitializeHandler {
    type Error = McpError;

    async fn handle(
        &self,
        method: &str,
        params: Option<turul_rpc::RequestParams>,
        session_context: Option<turul_rpc::r#async::SessionContext>,
    ) -> std::result::Result<serde_json::Value, McpError> {
        debug!("Handling {} request with session support", method);

        if method != "initialize" {
            return Err(McpError::InvalidParameters(format!(
                "Method not supported: {}",
                method
            )));
        }

        // Parse initialize request
        let request = if let Some(params) = params {
            let params_value = params.to_value();
            serde_json::from_value::<InitializeRequest>(params_value).map_err(|e| {
                McpError::InvalidParameters(format!("Invalid initialize request: {}", e))
            })?
        } else {
            return Err(McpError::MissingParameter(
                "Missing parameters for initialize".to_string(),
            ));
        };

        // Perform protocol version negotiation
        let negotiated_version = match self.negotiate_version(&request.protocol_version) {
            Ok(version) => {
                info!(
                    "Protocol version negotiated: {} (client requested: {})",
                    version, request.protocol_version
                );
                version
            }
            Err(e) => {
                error!("Protocol version negotiation failed: {}", e);
                return Err(McpError::ConfigurationError(format!(
                    "Version negotiation failed: {}",
                    e
                )));
            }
        };

        // Use session ID provided by HTTP layer, or create new one if not provided
        let session_id = if let Some(ctx) = &session_context {
            debug!("Using session from context: {}", ctx.session_id);

            // Add session to cache if it doesn't exist there
            // This handles sessions created directly in storage by session_handler
            let cache_exists = self
                .session_manager
                .session_exists_in_cache(&ctx.session_id)
                .await;
            debug!(
                "Session {} exists in cache: {}",
                ctx.session_id, cache_exists
            );

            if !cache_exists {
                debug!("Session {} not in cache, checking storage", ctx.session_id);

                // Try to load session from storage with its actual capabilities
                match self
                    .session_manager
                    .load_session_from_storage(&ctx.session_id)
                    .await
                {
                    Ok(true) => {
                        debug!(
                            "Session {} loaded from storage with preserved capabilities",
                            ctx.session_id
                        );
                    }
                    Ok(false) => {
                        // Session doesn't exist in storage either - this shouldn't happen
                        // in normal flow but handle gracefully
                        warn!(
                            "Session {} not found in storage, creating with defaults",
                            ctx.session_id
                        );
                        self.session_manager
                            .add_session_to_cache(
                                ctx.session_id.clone(),
                                self.session_manager.get_default_capabilities(),
                            )
                            .await;
                    }
                    Err(e) => {
                        error!(
                            "Failed to load session {} from storage: {}",
                            ctx.session_id, e
                        );
                        // Fallback to defaults only on error
                        self.session_manager
                            .add_session_to_cache(
                                ctx.session_id.clone(),
                                self.session_manager.get_default_capabilities(),
                            )
                            .await;
                    }
                }
            } else {
                debug!("Session {} already exists in cache", ctx.session_id);
            }

            ctx.session_id.clone()
        } else {
            debug!("No session context provided, creating new session");
            self.session_manager.create_session().await
        };

        // Store client info and capabilities in session state for later initialization
        // Per MCP spec, session is NOT initialized until client sends notifications/initialized
        self.session_manager
            .set_session_state(
                &session_id,
                "client_info",
                serde_json::to_value(&request.client_info).map_err(McpError::SerializationError)?,
            )
            .await;

        self.session_manager
            .set_session_state(
                &session_id,
                "client_capabilities",
                serde_json::to_value(&request.capabilities)
                    .map_err(McpError::SerializationError)?,
            )
            .await;

        self.session_manager
            .set_session_state(
                &session_id,
                "negotiated_version",
                serde_json::to_value(negotiated_version).map_err(McpError::SerializationError)?,
            )
            .await;

        // Store tool fingerprint only for dynamic modes (listChanged=true)
        // Static mode: no fingerprint, no change detection
        if !self.tool_fingerprint.is_empty() {
            // In Dynamic mode with a live registry, use the current registry fingerprint
            // instead of the build-time fingerprint. This ensures new sessions created
            // after runtime tool mutations get the correct baseline — no spurious
            // mismatch notification on the first request.
            #[cfg(feature = "dynamic-tools")]
            let fingerprint = if let Some(ref registry) = self.tool_registry {
                registry.fingerprint().await
            } else {
                self.tool_fingerprint.clone()
            };
            #[cfg(not(feature = "dynamic-tools"))]
            let fingerprint = self.tool_fingerprint.clone();

            self.session_manager
                .set_session_state(
                    &session_id,
                    "mcp:tool_fingerprint",
                    serde_json::json!(fingerprint),
                )
                .await;
        }

        // Store the negotiated version in session state for tools to access
        self.session_manager
            .set_session_state(
                &session_id,
                "mcp_version",
                serde_json::json!(negotiated_version.as_str()),
            )
            .await;

        // In lenient mode, immediately mark session as initialized
        // In strict mode, wait for notifications/initialized from client
        if !self.strict_lifecycle {
            debug!(
                "📝 LENIENT MODE: Immediately initializing session {} (strict_lifecycle=false)",
                session_id
            );
            if let Err(e) = self
                .session_manager
                .initialize_session_with_version(
                    &session_id,
                    request.client_info,
                    request.capabilities,
                    negotiated_version,
                )
                .await
            {
                error!("❌ Failed to initialize session {}: {}", session_id, e);
                return Err(McpError::SessionError(format!(
                    "Failed to initialize session: {}",
                    e
                )));
            }
            info!(
                "✅ Session {} created and immediately initialized with protocol version {} (lenient mode)",
                session_id, negotiated_version
            );
        } else {
            debug!(
                "⏳ Session {} created and ready for client with protocol version {} (strict mode - waiting for notifications/initialized)",
                session_id, negotiated_version
            );
        }

        // Create response with negotiated version and adjusted capabilities
        let adjusted_capabilities = self.adjust_capabilities_for_version(negotiated_version);
        let mut response = InitializeResult::new(
            negotiated_version,
            adjusted_capabilities,
            self.implementation.clone(),
        );

        if let Some(instructions) = &self.instructions {
            response = response.with_instructions(instructions.clone());
        }

        // Session ID is communicated to HTTP layer via session manager

        serde_json::to_value(response).map_err(McpError::SerializationError)
    }

    fn supported_methods(&self) -> Vec<String> {
        vec!["initialize".to_string()]
    }
}

/// Stateless handler for the `server/discover` method.
///
/// The 2026-07-28 core has no `initialize`/`initialized` handshake: a client
/// discovers server capabilities on demand via `server/discover` and negotiates
/// the protocol version per request through `_meta`. This handler creates no
/// session and reads no session state — it answers from the server's static
/// implementation info and capabilities.
#[cfg(feature = "protocol-2026-07-28")]
pub struct DiscoverHandler {
    capabilities: ServerCapabilities,
    instructions: Option<String>,
    supported_versions: Vec<String>,
}

#[cfg(feature = "protocol-2026-07-28")]
impl DiscoverHandler {
    /// Creates a handler answering `server/discover` with `capabilities`, optional
    /// `instructions`, and the spec version this build speaks.
    pub fn new(capabilities: ServerCapabilities, instructions: Option<String>) -> Self {
        Self {
            capabilities,
            instructions,
            supported_versions: discover_supported_versions(),
        }
    }
}

/// The `supportedVersions` `server/discover` answers with: the one spec this
/// build speaks. Server Cards read the same list.
#[cfg(feature = "protocol-2026-07-28")]
pub(crate) fn discover_supported_versions() -> Vec<String> {
    vec![McpVersion::V2026_07_28.as_str().to_string()]
}

#[cfg(feature = "protocol-2026-07-28")]
#[async_trait]
impl JsonRpcHandler for DiscoverHandler {
    type Error = McpError;

    async fn handle(
        &self,
        method: &str,
        _params: Option<turul_rpc::RequestParams>,
        _session_context: Option<turul_rpc::r#async::SessionContext>,
    ) -> std::result::Result<serde_json::Value, McpError> {
        if method != SERVER_DISCOVER_METHOD {
            return Err(McpError::InvalidParameters(format!(
                "Method not supported: {}",
                method
            )));
        }

        // `serverInfo` is not set here: the transport stamps it into every
        // successful result's `_meta`, so setting it per-handler would give the
        // key two producers.
        let mut result =
            DiscoverResult::new(self.supported_versions.clone(), self.capabilities.clone());
        if let Some(instructions) = &self.instructions {
            result = result.with_instructions(instructions.clone());
        }

        serde_json::to_value(result).map_err(McpError::SerializationError)
    }

    fn supported_methods(&self) -> Vec<String> {
        vec![SERVER_DISCOVER_METHOD.to_string()]
    }
}

/// Handler for `tools/list` requests.
pub struct ListToolsHandler {
    tools: HashMap<String, Arc<dyn McpTool>>,
    session_manager: Option<Arc<SessionManager>>,
    strict_lifecycle: bool,
    #[cfg_attr(not(feature = "protocol-2025-11-25"), allow(dead_code))]
    has_tasks: bool,
    #[cfg(feature = "dynamic-tools")]
    tool_registry: Option<Arc<crate::tool_registry::ToolRegistry>>,
}

impl ListToolsHandler {
    /// Creates a handler without a session manager, so no lifecycle check applies.
    ///
    /// On the 2025-11-25 lane, `has_tasks = false` strips `execution` from every listed tool.
    pub fn new(tools: HashMap<String, Arc<dyn McpTool>>, has_tasks: bool) -> Self {
        Self {
            tools,
            session_manager: None,
            strict_lifecycle: false,
            has_tasks,
            #[cfg(feature = "dynamic-tools")]
            tool_registry: None,
        }
    }

    /// Creates a handler bound to `session_manager`.
    ///
    /// On the 2025-11-25 lane, `strict_lifecycle` rejects requests from sessions that have not
    /// sent `notifications/initialized`, and `has_tasks = false` strips `execution` from every
    /// listed tool.
    pub fn new_with_session_manager(
        tools: HashMap<String, Arc<dyn McpTool>>,
        session_manager: Arc<SessionManager>,
        strict_lifecycle: bool,
        has_tasks: bool,
    ) -> Self {
        Self {
            tools,
            session_manager: Some(session_manager),
            strict_lifecycle,
            has_tasks,
            #[cfg(feature = "dynamic-tools")]
            tool_registry: None,
        }
    }

    /// Sets a dynamic tool registry for Dynamic mode.
    #[cfg(feature = "dynamic-tools")]
    pub fn with_tool_registry(mut self, registry: Arc<crate::tool_registry::ToolRegistry>) -> Self {
        self.tool_registry = Some(registry);
        self
    }
}

#[async_trait]
impl JsonRpcHandler for ListToolsHandler {
    type Error = McpError;

    async fn handle(
        &self,
        method: &str,
        params: Option<turul_rpc::RequestParams>,
        session_context: Option<turul_rpc::r#async::SessionContext>,
    ) -> std::result::Result<serde_json::Value, McpError> {
        use turul_mcp_protocol::meta::Cursor;

        debug!("Handling {} request", method);

        // MCP Lifecycle Guard: Ensure session is initialized before allowing operations (if strict mode enabled)
        if cfg!(feature = "protocol-2025-11-25")
            && self.strict_lifecycle
            && let (Some(session_manager), Some(session_ctx)) =
                (&self.session_manager, &session_context)
        {
            let session_initialized = session_manager
                .is_session_initialized(&session_ctx.session_id)
                .await;
            if !session_initialized {
                debug!(
                    "🚫 STRICT MODE: Rejecting {} request for session {} - session not yet initialized (waiting for notifications/initialized)",
                    method, session_ctx.session_id
                );
                return Err(McpError::SessionError(
                    "Session not initialized - client must send notifications/initialized first (strict lifecycle mode)".to_string()
                ));
            }
        }

        if method != "tools/list" {
            return Err(McpError::InvalidParameters(format!(
                "Method '{}' not supported by tools/list handler",
                method
            )));
        }

        // Read cursor, limit, and caller `_meta` extras loosely from raw params:
        // `limit` is a framework DoS-protection extension, not a typed param field.
        use turul_mcp_protocol::tools::ListToolsResult;
        let params_value: Option<serde_json::Value> = params.map(|p| p.to_value());

        let cursor = params_value
            .as_ref()
            .and_then(|p| p.get("cursor"))
            .and_then(|c| c.as_str())
            .map(Cursor::from);
        let requested_limit = params_value
            .as_ref()
            .and_then(|p| p.get("limit"))
            .and_then(|v| v.as_u64())
            .map(|n| n as u32);
        debug!("Listing tools with cursor: {:?}", cursor);

        // Convert tools to descriptors and sort by name for stable pagination.
        // In Dynamic mode, read from live registry instead of static snapshot.
        #[cfg(feature = "dynamic-tools")]
        #[cfg_attr(not(feature = "protocol-2025-11-25"), allow(unused_mut))]
        let mut tools: Vec<Tool> = if let Some(ref registry) = self.tool_registry {
            registry.list_active_tools().await
        } else {
            let mut t: Vec<Tool> = self
                .tools
                .values()
                .map(|tool| tool_to_descriptor(tool.as_ref()))
                .collect();
            t.sort_by(|a, b| a.name.cmp(&b.name));
            t
        };
        #[cfg(not(feature = "dynamic-tools"))]
        #[cfg_attr(not(feature = "protocol-2025-11-25"), allow(unused_mut))]
        let mut tools: Vec<Tool> = {
            let mut t: Vec<Tool> = self
                .tools
                .values()
                .map(|tool| tool_to_descriptor(tool.as_ref()))
                .collect();
            t.sort_by(|a, b| a.name.cmp(&b.name));
            t
        };

        // Strip execution field when server has no task capability (truthful advertisement)
        #[cfg(feature = "protocol-2025-11-25")]
        if !self.has_tasks {
            for tool in &mut tools {
                tool.execution = None;
            }
        }

        // Implement cursor-based pagination
        const DEFAULT_PAGE_SIZE: usize = 50; // MCP suggested default
        const MAX_LIMIT: u32 = 100; // Framework-specific DoS protection

        // Validate limit parameter - MCP spec requires positive integer
        if let Some(limit) = requested_limit
            && limit == 0
        {
            return Err(McpError::InvalidParameters(
                "limit must be a positive integer (> 0)".to_string(),
            ));
        }

        // Apply limit clamping for DoS protection (framework extension)
        let page_size = requested_limit
            .map(|l| std::cmp::min(l, MAX_LIMIT) as usize)
            .unwrap_or(DEFAULT_PAGE_SIZE);

        // Find starting index based on cursor
        let start_index = if let Some(cursor) = &cursor {
            // Cursor contains the last tool name from previous page
            let cursor_name = cursor.as_str();
            // Pagination §Error Handling: "Invalid cursors SHOULD result in an
            // error with code -32602" — a cursor must be one this server
            // issued (the last tool name of a previously served page).
            if !tools.iter().any(|t| t.name.as_str() == cursor_name) {
                return Err(McpError::InvalidParameters(format!(
                    "invalid pagination cursor {:?}",
                    cursor_name
                )));
            }
            // Find the position after the cursor name (first tool > cursor)
            tools
                .iter()
                .position(|t| t.name.as_str() > cursor_name)
                .unwrap_or(tools.len())
        } else {
            0 // No cursor = start from beginning
        };

        // Calculate end index for this page
        let end_index = std::cmp::min(start_index + page_size, tools.len());

        // Extract page of tools
        let page_tools: Vec<Tool> = tools[start_index..end_index].to_vec();

        // Determine if there are more tools after this page
        let has_more = end_index < tools.len();

        // Generate next cursor if there are more tools
        let next_cursor = if has_more {
            // Cursor should be the name of the last item in current page
            page_tools.last().map(|t| Cursor::new(&t.name))
        } else {
            None
        };

        debug!(
            "Tool pagination: start={}, end={}, page_size={}, has_more={}, next_cursor={:?}",
            start_index,
            end_index,
            page_tools.len(),
            has_more,
            next_cursor
        );

        let mut base_response = ListToolsResult::new(page_tools);
        let total = Some(tools.len() as u64);

        if let Some(ref cursor) = next_cursor {
            base_response = base_response.with_next_cursor(cursor.clone());
        }

        let request_meta_extra = extract_request_meta_extra(&params_value);

        #[cfg(feature = "protocol-2025-11-25")]
        {
            let _ = &total;
            let mut paginated_response =
                turul_mcp_protocol::meta::PaginatedResponse::with_pagination(
                    base_response,
                    next_cursor,
                    total,
                    has_more,
                );
            if !request_meta_extra.is_empty() {
                use turul_mcp_protocol::meta::WithMeta;
                let mut response_meta = paginated_response.meta().cloned().unwrap_or_else(|| {
                    turul_mcp_protocol::meta::Meta::with_pagination(None, total, has_more)
                });
                for (key, value) in request_meta_extra {
                    response_meta.extra.insert(key, value);
                }
                paginated_response = paginated_response.with_meta(response_meta);
            }
            serde_json::to_value(paginated_response).map_err(McpError::SerializationError)
        }
        #[cfg(not(feature = "protocol-2025-11-25"))]
        {
            let _ = (&next_cursor, &total, &has_more);
            let mut value =
                serde_json::to_value(base_response).map_err(McpError::SerializationError)?;
            if !request_meta_extra.is_empty()
                && let Some(obj) = value.as_object_mut()
            {
                let meta = obj
                    .entry("_meta")
                    .or_insert_with(|| serde_json::Value::Object(serde_json::Map::new()));
                if let Some(meta_obj) = meta.as_object_mut() {
                    for (key, val) in request_meta_extra {
                        meta_obj.insert(key, val);
                    }
                }
            }
            Ok(value)
        }
    }

    fn supported_methods(&self) -> Vec<String> {
        vec!["tools/list".to_string()]
    }
}

/// Runtime and task-election tool map (`name → election`) for the Tasks extension.
#[cfg(feature = "ext-tasks")]
type ExtTasksWiring = (
    Arc<crate::ext_tasks::ExtTasksRuntime>,
    Arc<HashMap<String, crate::ext_tasks::ExtTaskElection>>,
);

/// Session-aware handler for `tools/call` requests.
pub struct SessionAwareToolHandler {
    tools: HashMap<String, Arc<dyn McpTool>>,
    session_manager: Arc<SessionManager>,
    strict_lifecycle: bool,
    /// Optional task runtime — when present AND request has `params.task`,
    /// the handler creates a task and executes asynchronously.
    #[cfg(feature = "protocol-2025-11-25")]
    task_runtime: Option<Arc<crate::task::runtime::TaskRuntime>>,
    #[cfg(feature = "ext-tasks")]
    ext_tasks: Option<ExtTasksWiring>,
    #[cfg(feature = "dynamic-tools")]
    tool_registry: Option<Arc<crate::tool_registry::ToolRegistry>>,
    /// The class each tool executes as.
    #[cfg(feature = "protocol-2026-07-28")]
    classes: crate::classes::Classes,
}

impl SessionAwareToolHandler {
    /// Creates a handler over `tools`, using `session_manager` to resolve sessions.
    ///
    /// On the 2025-11-25 lane, `strict_lifecycle` rejects calls from sessions that have not
    /// sent `notifications/initialized`.
    pub fn new(
        tools: HashMap<String, Arc<dyn McpTool>>,
        session_manager: Arc<SessionManager>,
        strict_lifecycle: bool,
    ) -> Self {
        Self {
            #[cfg(feature = "protocol-2026-07-28")]
            classes: crate::classes::Classes::default(),
            tools,
            session_manager,
            strict_lifecycle,
            #[cfg(feature = "protocol-2025-11-25")]
            task_runtime: None,
            #[cfg(feature = "ext-tasks")]
            ext_tasks: None,
            #[cfg(feature = "dynamic-tools")]
            tool_registry: None,
        }
    }

    #[cfg(feature = "protocol-2025-11-25")]
    pub fn with_task_runtime(mut self, runtime: Arc<crate::task::runtime::TaskRuntime>) -> Self {
        self.task_runtime = Some(runtime);
        self
    }

    #[cfg(feature = "ext-tasks")]
    /// Wires the `io.modelcontextprotocol/tasks` extension runtime into the server, with the map of tool names to their task election.
    pub fn with_ext_tasks(
        mut self,
        runtime: Arc<crate::ext_tasks::ExtTasksRuntime>,
        task_tools: Arc<HashMap<String, crate::ext_tasks::ExtTaskElection>>,
    ) -> Self {
        self.ext_tasks = Some((runtime, task_tools));
        self
    }

    /// Sets a dynamic tool registry for Dynamic mode.
    #[cfg(feature = "dynamic-tools")]
    pub fn with_tool_registry(mut self, registry: Arc<crate::tool_registry::ToolRegistry>) -> Self {
        self.tool_registry = Some(registry);
        self
    }
}

#[async_trait]
impl JsonRpcHandler for SessionAwareToolHandler {
    type Error = McpError;

    async fn handle(
        &self,
        method: &str,
        params: Option<turul_rpc::RequestParams>,
        session_context: Option<turul_rpc::r#async::SessionContext>,
    ) -> std::result::Result<serde_json::Value, McpError> {
        debug!("Handling {} request with session support", method);

        if method != "tools/call" {
            return Err(McpError::InvalidParameters(format!(
                "Method '{}' not supported by tools/call handler",
                method
            )));
        }

        // MCP Lifecycle Guard: Ensure session is initialized before allowing tool operations (if strict mode enabled)
        if cfg!(feature = "protocol-2025-11-25") && self.strict_lifecycle {
            if let Some(ref session_ctx) = session_context {
                let session_initialized = self
                    .session_manager
                    .is_session_initialized(&session_ctx.session_id)
                    .await;
                if !session_initialized {
                    debug!(
                        "🚫 STRICT MODE: Rejecting {} request for session {} - session not yet initialized (waiting for notifications/initialized)",
                        method, session_ctx.session_id
                    );
                    return Err(McpError::SessionError(
                        "Session not initialized - client must send notifications/initialized first (strict lifecycle mode)".to_string(),
                    ));
                }
                debug!(
                    "✅ STRICT MODE: Session {} is initialized - allowing {} request",
                    session_ctx.session_id, method
                );
            }
        } else {
            debug!(
                "📝 LENIENT MODE: Allowing {} request without lifecycle check (strict_lifecycle=false)",
                method
            );
        }

        // SEP-2243: the transport mirrors the request headers into the rpc
        // session metadata; capture the Mcp-Param-* subset before the context
        // is consumed below.
        #[cfg(feature = "protocol-2026-07-28")]
        let mcp_param_headers: std::collections::HashMap<String, String> = session_context
            .as_ref()
            .map(|ctx| {
                ctx.metadata
                    .iter()
                    .filter(|(k, _)| k.starts_with("mcp-param-"))
                    .filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.to_string())))
                    .collect()
            })
            .unwrap_or_default();

        let params =
            params.ok_or_else(|| McpError::MissingParameter("CallToolRequest".to_string()))?;

        use turul_mcp_protocol::param_extraction::extract_params;

        #[cfg(feature = "protocol-2025-11-25")]
        let call_params: turul_mcp_protocol::tools::CallToolParams = extract_params(params)?;
        #[cfg(not(feature = "protocol-2025-11-25"))]
        let call_params: turul_mcp_protocol::tools::CallToolRequestParams = extract_params(params)?;

        // Find the tool — from live registry in Dynamic mode, or static map otherwise.
        // In both cases, we clone the Arc and release any lock before the await boundary.
        #[cfg(feature = "dynamic-tools")]
        let tool: Arc<dyn McpTool> = if let Some(ref registry) = self.tool_registry {
            registry
                .get_tool(&call_params.name)
                .await
                .ok_or_else(|| McpError::ToolNotFound(call_params.name.clone()))?
        } else {
            Arc::clone(
                self.tools
                    .get(&call_params.name)
                    .ok_or_else(|| McpError::ToolNotFound(call_params.name.clone()))?,
            )
        };
        #[cfg(not(feature = "dynamic-tools"))]
        let tool: Arc<dyn McpTool> = Arc::clone(
            self.tools
                .get(&call_params.name)
                .ok_or_else(|| McpError::ToolNotFound(call_params.name.clone()))?,
        );

        // Convert JSON-RPC SessionContext to MCP SessionContext for tool execution
        let mcp_session_context = if let Some(json_rpc_ctx) = session_context {
            debug!(
                "Converting JSON-RPC session context for tool call: session_id={}",
                json_rpc_ctx.session_id
            );
            Some(SessionContext::from_json_rpc_with_broadcaster(
                json_rpc_ctx,
                self.session_manager.get_storage(),
            ))
        } else {
            debug!("No session context provided for tool call");
            None
        };

        // MRTR retry leg (SEP-2322): surface the client's inputResponses and
        // echoed requestState to the tool via the session extensions —
        // SessionContext::input_responses() / mrtr_request_state().
        #[cfg(feature = "protocol-2026-07-28")]
        let mcp_session_context = {
            let mut ctx = mcp_session_context;
            if let Some(ref mut session) = ctx {
                if let Some(ref responses) = call_params.input_responses
                    && let Ok(v) = serde_json::to_value(responses)
                {
                    session
                        .extensions
                        .insert("mcp:mrtr:inputResponses".to_string(), v);
                }
                if let Some(ref state) = call_params.request_state {
                    session.extensions.insert(
                        "mcp:mrtr:requestState".to_string(),
                        serde_json::Value::String(state.clone()),
                    );
                }
                // SEP-2322 requires a server to include inputRequests ONLY for
                // capabilities the client declared. The framework enforces the
                // negative half itself (-32021 when a tool asks for something
                // undeclared), but a tool cannot *adapt* what it asks for
                // without seeing the declaration, so surface it.
                if let Ok(v) = serde_json::to_value(&call_params.meta.client_capabilities) {
                    session
                        .extensions
                        .insert("mcp:clientCapabilities".to_string(), v);
                }
                // Per-request log opt-in: notifications/message is emitted only
                // for requests whose _meta declares a logLevel.
                #[allow(deprecated)]
                if let Some(ref level) = call_params.meta.log_level
                    && let Ok(v) = serde_json::to_value(level)
                {
                    session.extensions.insert("mcp:logLevel".to_string(), v);
                }
                // Progress opt-in: surface the request's progressToken so the
                // tool can emit notifications/progress referencing it
                // (SessionContext::notify_request_progress).
                if let Some(ref token) = call_params.meta.progress_token
                    && let Ok(v) = serde_json::to_value(token)
                {
                    session
                        .extensions
                        .insert("mcp:progressToken".to_string(), v);
                }
            }
            ctx
        };

        // Progress opt-in on 2025-11-25: same `_meta.progressToken` concept, but
        // that spec snapshot types `CallToolParams::meta` as an untyped map, so
        // the token is read by key rather than off a typed field.
        #[cfg(feature = "protocol-2025-11-25")]
        let mcp_session_context = {
            let mut ctx = mcp_session_context;
            if let Some(ref mut session) = ctx
                && let Some(token) = call_params
                    .meta
                    .as_ref()
                    .and_then(|meta| meta.get("progressToken"))
            {
                session
                    .extensions
                    .insert("mcp:progressToken".to_string(), token.clone());
            }
            ctx
        };

        // Build arguments Value
        let args = call_params
            .arguments
            .map(|hashmap| {
                serde_json::to_value(hashmap)
                    .unwrap_or(serde_json::Value::Object(serde_json::Map::new()))
            })
            .unwrap_or_else(|| serde_json::Value::Object(serde_json::Map::new()));

        // SEP-2243 Mcp-Param-* validation: with the tool schema in hand, verify
        // every annotated parameter's mirrored header against the body argument
        // (Base64 sentinel decoded; integers compared numerically). A value in
        // the body without its header, a header without its value, or a
        // decoded mismatch → -32020 HeaderMismatch at HTTP 400.
        #[cfg(feature = "protocol-2026-07-28")]
        {
            let header_mismatch = |detail: String| McpError::JsonRpcError {
                code: turul_mcp_protocol::headers::ERROR_CODE_HEADER_MISMATCH,
                message: format!("Header mismatch: {detail}"),
                data: None,
            };
            let input_schema_value = serde_json::to_value(tool.input_schema()).unwrap_or_default();
            match turul_mcp_protocol::headers::scan_x_mcp_headers(&input_schema_value) {
                Err(reason) => {
                    // The server's own tool definition is malformed; a conforming
                    // client will have excluded this tool from tools/list already.
                    tracing::warn!(
                        "tool '{}' has invalid x-mcp-header annotations ({reason}); skipping Mcp-Param validation",
                        call_params.name
                    );
                }
                Ok(bindings) => {
                    for binding in bindings {
                        let header_key =
                            format!("mcp-param-{}", binding.header_name.to_ascii_lowercase());
                        let header_value = mcp_param_headers.get(&header_key);
                        let body_value = args
                            .pointer(&binding.argument_pointer)
                            .filter(|v| !v.is_null());
                        match (header_value, body_value) {
                            (None, None) => {}
                            (None, Some(_)) => {
                                return Err(header_mismatch(format!(
                                    "Mcp-Param-{} header omitted but the parameter is present in the request body",
                                    binding.header_name
                                )));
                            }
                            (Some(_), None) => {
                                return Err(header_mismatch(format!(
                                    "Mcp-Param-{} header present but the parameter is absent from the request body",
                                    binding.header_name
                                )));
                            }
                            (Some(raw), Some(body)) => {
                                let decoded = turul_mcp_protocol::headers::decode_param_value(raw)
                                    .map_err(|e| {
                                        header_mismatch(format!(
                                            "Mcp-Param-{}: {e}",
                                            binding.header_name
                                        ))
                                    })?;
                                let matches = if binding.schema_type == "integer" {
                                    // Compare numerically (42.0 == 42 per spec note).
                                    decoded
                                        .trim()
                                        .parse::<f64>()
                                        .ok()
                                        .zip(body.as_f64())
                                        .map(|(h, b)| h == b)
                                        .unwrap_or(false)
                                } else {
                                    let body_str = match body {
                                        serde_json::Value::String(s) => s.clone(),
                                        serde_json::Value::Bool(b) => b.to_string(),
                                        other => other.to_string(),
                                    };
                                    decoded == body_str
                                };
                                if !matches {
                                    return Err(header_mismatch(format!(
                                        "Mcp-Param-{} header value '{decoded}' does not match the request body value",
                                        binding.header_name
                                    )));
                                }
                            }
                        }
                    }
                }
            }
        }

        // Set when election was withheld for an `mrtr_first` tool, so a tool
        // that does not actually demand input can be reported rather than
        // silently running synchronously and minting no task.
        #[cfg(feature = "ext-tasks")]
        let mut mrtr_withheld = false;

        // Task election (2026-07-28 Tasks extension, SEP-2663): the server is
        // the sole decider. A tool marked for election runs as a task when
        // this request's declared `clientCapabilities.extensions` activates
        // the extension; otherwise it runs synchronously (progressive
        // enhancement) — unless the tool REQUIRES tasks, which answers
        // -32021 with `data.requiredCapabilities.extensions`.
        #[cfg(feature = "ext-tasks")]
        if let Some((runtime, task_tools)) = self.ext_tasks.as_ref()
            && let Some(&election) = task_tools.get(&call_params.name)
        {
            if crate::ext_tasks::declared(&call_params.meta.client_capabilities) {
                // SEP-2663 §Composition with Multi Round-Trip Requests: a tool
                // that gathers input BEFORE the work begins resolves its MRTR
                // round synchronously, and the task is minted only once the
                // client has answered. Falling through runs the tool on the
                // synchronous path below, where its `InputRequired` becomes an
                // `InputRequiredResult` carrying no `taskId` — which is what
                // makes the two phases independently typed for the client.
                //
                // `inputResponses` is the discriminator because it is the only
                // thing on the wire that distinguishes the rounds:
                // `CallToolRequestParams extends InputResponseRequestParams`
                // in the 2026-07-28 schema. The client cannot ask for a flow — it does
                // not know a task is coming — so the server decides, and it
                // must decide before running the tool.
                let withhold = election.mrtr_first && call_params.input_responses.is_none();
                mrtr_withheld = withhold;
                if !withhold {
                    let result = runtime
                        .create_and_spawn(Arc::clone(&tool), args, mcp_session_context)
                        .await?;
                    return serde_json::to_value(result).map_err(McpError::SerializationError);
                }
            } else if election.required {
                return Err(turul_mcp_ext_tasks::missing_capability_error());
            }
        }

        // Task-augmented request detection (MCP 2025-11-25):
        // If params.task is present AND task_runtime is configured, create a task
        // and execute asynchronously. Otherwise execute synchronously.
        //
        // Per spec: respect tool-level execution.taskSupport:
        // - Forbidden + task present: reject (clients MUST NOT use task augmentation)
        // - Required + task absent: reject (clients MUST use task augmentation)
        // - Optional: either path is valid
        // - None (no declaration): reject task-augmented calls (experimental; no declaration = no support)
        #[cfg(feature = "protocol-2025-11-25")]
        {
            use turul_mcp_protocol::tools::TaskSupport;
            let tool_descriptor = tool.to_tool();
            if let Some(ref exec) = tool_descriptor.execution {
                if call_params.task.is_some() && exec.task_support == Some(TaskSupport::Forbidden) {
                    return Err(McpError::InvalidParameters(format!(
                        "Tool '{}' has taskSupport=forbidden; task-augmented requests are not allowed",
                        call_params.name
                    )));
                }
                if call_params.task.is_none() && exec.task_support == Some(TaskSupport::Required) {
                    return Err(McpError::InvalidParameters(format!(
                        "Tool '{}' has taskSupport=required; requests must include task augmentation",
                        call_params.name
                    )));
                }
            } else if call_params.task.is_some() {
                return Err(McpError::InvalidParameters(format!(
                    "Tool '{}' does not declare task support; task-augmented requests are not allowed",
                    call_params.name
                )));
            }
        }

        // Reject task-augmented calls when no task runtime is configured
        #[cfg(feature = "protocol-2025-11-25")]
        if call_params.task.is_some() && self.task_runtime.is_none() {
            return Err(McpError::InvalidParameters(
                "Task-augmented tool calls require the server to have task support configured"
                    .into(),
            ));
        }

        #[cfg(feature = "protocol-2025-11-25")]
        if let (Some(task_meta), Some(runtime)) = (call_params.task, self.task_runtime.as_ref()) {
            use turul_mcp_protocol::tasks::{CreateTaskResult, Task};
            use turul_mcp_task_storage::{TaskOutcome, TaskRecord};

            // Backend-agnostic task ID: UUID v7 for temporal ordering
            let task_id = uuid::Uuid::now_v7().as_simple().to_string();
            let now = chrono::Utc::now().to_rfc3339();
            let session_id = mcp_session_context
                .as_ref()
                .map(|ctx| ctx.session_id.to_string());

            let record = TaskRecord {
                task_id: task_id.clone(),
                session_id: session_id.clone(),
                status: turul_mcp_protocol::TaskStatus::Working,
                status_message: Some("Executing tool".to_string()),
                created_at: now.clone(),
                last_updated_at: now,
                ttl: task_meta.ttl.map(|t| t as i64),
                poll_interval: Some(1_000),
                original_method: "tools/call".to_string(),
                original_params: Some(serde_json::json!({
                    "name": call_params.name,
                    "arguments": &args,
                })),
                result: None,
                meta: None,
            };

            let created = runtime.register_task(record).await.map_err(|e| {
                McpError::ToolExecutionError(format!("Failed to create task: {}", e))
            })?;

            // Spawn async execution via the executor.
            // The work closure is responsible for executing the tool AND persisting
            // the result to storage, so that tasks/result can retrieve it immediately
            // when the executor signals terminal status.
            let tool = Arc::clone(&tool);
            let runtime_for_work = Arc::clone(runtime);
            let task_id_for_work = task_id.clone();

            let work: crate::task::executor::BoxedTaskWork = Box::new(move || {
                Box::pin(async move {
                    let outcome = match tool.call(args, mcp_session_context).await {
                        Ok(result) => match serde_json::to_value(&result) {
                            Ok(value) => TaskOutcome::Success(value),
                            Err(e) => TaskOutcome::Error {
                                code: -32603,
                                message: format!("Serialization error: {}", e),
                                data: None,
                            },
                        },
                        Err(mcp_err) => TaskOutcome::Error {
                            code: -32603, // Internal error
                            message: mcp_err.to_string(),
                            data: None,
                        },
                    };

                    // Persist to storage BEFORE returning (so tasks/result can find it)
                    let terminal_status = match &outcome {
                        TaskOutcome::Success(_) => turul_mcp_protocol::TaskStatus::Completed,
                        TaskOutcome::Error { .. } => turul_mcp_protocol::TaskStatus::Failed,
                    };
                    if let Err(e) = runtime_for_work
                        .complete_task(&task_id_for_work, outcome.clone(), terminal_status, None)
                        .await
                    {
                        error!(task_id = %task_id_for_work, error = %e, "Failed to persist task result");
                    }

                    outcome
                })
            });

            // Start execution in the executor
            let _handle = runtime
                .executor()
                .start_task(&task_id, work)
                .await
                .map_err(|e| {
                    McpError::ToolExecutionError(format!("Failed to start task execution: {}", e))
                })?;

            // Return CreateTaskResult immediately
            let task = Task {
                task_id: created.task_id.clone(),
                status: created.status,
                created_at: created.created_at.clone(),
                last_updated_at: created.last_updated_at.clone(),
                status_message: created.status_message.clone(),
                ttl: created.ttl,
                poll_interval: created.poll_interval,
                meta: None,
            };
            let result = CreateTaskResult { task, meta: None };
            return serde_json::to_value(result).map_err(McpError::SerializationError);
        }

        // Synchronous execution (no task augmentation or no runtime)
        #[cfg(feature = "protocol-2025-11-25")]
        let call_result = tool.call(args, mcp_session_context).await;
        #[cfg(feature = "protocol-2026-07-28")]
        let call_result = {
            let tool = Arc::clone(&tool);
            let class = self.classes.tool(tool.name());
            crate::classes::run_as(
                class,
                async move { tool.call(args, mcp_session_context).await },
            )
            .await
            .and_then(std::convert::identity)
        };

        // MRTR production (SEP-2322): a tool returning McpError::InputRequired
        // is NOT an error — convert via the shared helper (capability gate +
        // InputRequiredResult), the same path resources/read and prompts/get use.
        #[cfg(feature = "protocol-2026-07-28")]
        let call_result = match call_result {
            Err(McpError::InputRequired {
                input_requests,
                request_state,
            }) => {
                return crate::handlers::input_required_to_result(
                    input_requests,
                    request_state,
                    &call_params.meta.client_capabilities,
                );
            }
            other => other,
        };

        // Election was withheld to let this tool resolve an MRTR round, but it
        // completed instead — so no task was ever minted. A mis-registration,
        // not a wire violation: the call is answered normally and reported.
        #[cfg(feature = "ext-tasks")]
        if mrtr_withheld && call_result.is_ok() {
            warn!(
                tool = %call_params.name,
                "registered with ExtTaskElection::mrtr_first but returned a result instead of \
                 InputRequired on a call carrying no inputResponses; ran synchronously and no \
                 task was created"
            );
        }

        match call_result {
            Ok(response) => serde_json::to_value(response).map_err(McpError::SerializationError),
            Err(error_msg) => {
                error!("Tool execution error: {}", error_msg);
                Err(error_msg)
            }
        }
    }

    fn supported_methods(&self) -> Vec<String> {
        vec!["tools/call".to_string()]
    }
}

impl std::fmt::Debug for McpServer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("McpServer")
            .field("implementation", &self.implementation)
            .field("capabilities", &self.capabilities)
            .field("tools", &format!("HashMap with {} tools", self.tools.len()))
            .field("instructions", &self.instructions)
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::McpTool;
    use async_trait::async_trait;
    use serde_json::Value;
    use std::collections::HashMap;
    use turul_mcp_builders::prelude::*;
    use turul_mcp_protocol::ToolSchema;
    use turul_mcp_protocol::tools::{CallToolResult, ToolResult}; // HasBaseMetadata, HasDescription, etc.

    struct TestTool {
        input_schema: ToolSchema,
    }

    impl TestTool {
        fn new() -> Self {
            Self {
                input_schema: ToolSchema::object(),
            }
        }
    }

    impl HasBaseMetadata for TestTool {
        fn name(&self) -> &str {
            "test"
        }
        fn title(&self) -> Option<&str> {
            Some("Test Tool")
        }
    }

    impl HasDescription for TestTool {
        fn description(&self) -> Option<&str> {
            Some("Test tool for unit tests")
        }
    }

    impl HasInputSchema for TestTool {
        fn input_schema(&self) -> &ToolSchema {
            &self.input_schema
        }
    }

    impl HasOutputSchema for TestTool {
        fn output_schema(&self) -> Option<&ToolSchema> {
            None
        }
    }

    impl HasAnnotations for TestTool {
        fn annotations(&self) -> Option<&turul_mcp_protocol::tools::ToolAnnotations> {
            None
        }
    }

    impl HasToolMeta for TestTool {
        fn tool_meta(&self) -> Option<&HashMap<String, Value>> {
            None
        }
    }

    impl HasIcons for TestTool {}
    #[cfg(feature = "protocol-2025-11-25")]
    impl HasExecution for TestTool {}

    #[async_trait]
    impl McpTool for TestTool {
        async fn call(
            &self,
            _args: Value,
            _session: Option<crate::SessionContext>,
        ) -> crate::McpResult<CallToolResult> {
            Ok(CallToolResult::success(vec![ToolResult::text(
                "test result",
            )]))
        }
    }

    #[test]
    fn test_server_creation() {
        let server = McpServer::builder()
            .name("test-server")
            .version("1.0.0")
            .tool(TestTool::new())
            .build()
            .unwrap();

        assert_eq!(server.implementation.name, "test-server");
        assert_eq!(server.implementation.version, "1.0.0");
        assert_eq!(server.tools.len(), 1);
    }

    #[tokio::test]
    async fn test_list_tools_handler() {
        let mut tools: HashMap<String, Arc<dyn McpTool>> = HashMap::new();
        tools.insert("test".to_string(), Arc::new(TestTool::new()));

        let handler = ListToolsHandler::new(tools, false);
        let result = handler.handle("tools/list", None, None).await.unwrap();

        let response: ListToolsResult = serde_json::from_value(result).unwrap();
        assert_eq!(response.tools.len(), 1);
        assert_eq!(response.tools[0].name, "test");
    }

    #[tokio::test]
    async fn test_tool_handler() {
        let mut tools: HashMap<String, Arc<dyn McpTool>> = HashMap::new();
        tools.insert("test".to_string(), Arc::new(TestTool::new()));

        let session_manager = Arc::new(SessionManager::new(ServerCapabilities::default()));
        let handler = SessionAwareToolHandler::new(tools, session_manager, false);
        // Create params matching the CallToolParams structure
        let params = turul_rpc::RequestParams::Object(
            [
                ("name".to_string(), serde_json::json!("test")),
                ("arguments".to_string(), serde_json::json!({})),
                ("_meta".to_string(), crate::tests::request_meta()),
            ]
            .into_iter()
            .collect(),
        );

        let result = handler
            .handle("tools/call", Some(params), None)
            .await
            .unwrap();
        let response: CallToolResult = serde_json::from_value(result).unwrap();

        assert_eq!(response.content.len(), 1);
        if let ToolResult::Text { text, .. } = &response.content[0] {
            assert_eq!(text, "test result");
        }
    }
}
