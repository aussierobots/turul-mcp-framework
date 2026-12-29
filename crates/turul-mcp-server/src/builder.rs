//! Builder for MCP servers.
//!
//! Defines [`McpServerBuilder`], which collects server metadata, capabilities and
//! registered tools, resources, prompts and handlers, then validates them in `build()`.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::Arc;

use crate::handlers::*;
use crate::resource::McpResource;
#[cfg(feature = "protocol-2025-11-25")]
use crate::tool::tool_to_descriptor;
use crate::{McpCompletion, McpNotification, McpPrompt};
#[cfg(feature = "protocol-2025-11-25")]
use crate::{McpElicitation, McpLogger, McpSampling};
use crate::{McpServer, McpTool, Result};
use turul_mcp_protocol::McpError;
use turul_mcp_protocol::initialize::*;
use turul_mcp_protocol::{Icon, Implementation, ServerCapabilities};

/// Builder for MCP servers.
pub struct McpServerBuilder {
    /// Server implementation info.
    name: String,
    version: String,
    title: Option<String>,
    description: Option<String>,
    website_url: Option<String>,
    icons: Option<Vec<Icon>>,

    /// Server capabilities.
    capabilities: ServerCapabilities,

    /// Tools registered with the server.
    tools: HashMap<String, Arc<dyn McpTool>>,

    /// Resources registered with the server.
    resources: HashMap<String, Arc<dyn McpResource>>,

    /// Template resources (URI template -> resource).
    template_resources: Vec<(crate::uri_template::UriTemplate, Arc<dyn McpResource>)>,

    /// Prompts registered with the server.
    prompts: HashMap<String, Arc<dyn McpPrompt>>,

    /// Elicitations registered with the server.
    #[cfg(feature = "protocol-2025-11-25")]
    elicitations: HashMap<String, Arc<dyn McpElicitation>>,

    /// Sampling providers registered with the server.
    #[cfg(feature = "protocol-2025-11-25")]
    sampling: Vec<Arc<dyn McpSampling>>,

    /// Completion providers registered with the server.
    completions: Vec<Arc<dyn McpCompletion>>,
    /// Tasks-extension store (SEP-2663); presence advertises the extension.
    #[cfg(feature = "ext-tasks")]
    ext_task_store: Option<Arc<dyn turul_mcp_ext_tasks::TaskStore>>,
    /// Tool names marked for task election, and how each participates —
    /// whether the extension is required, and whether election waits for an
    /// MRTR round to be answered first. See
    /// [`ExtTaskElection`](crate::ext_tasks::ExtTaskElection).
    #[cfg(feature = "ext-tasks")]
    ext_task_tools: std::collections::HashMap<String, crate::ext_tasks::ExtTaskElection>,
    /// Retention policy + interval for the background sweep. `None` means no
    /// sweep task is spawned at all, which is the default: retention is
    /// opt-in.
    #[cfg(feature = "ext-tasks")]
    ext_task_retention: Option<(turul_mcp_ext_tasks::RetentionPolicy, std::time::Duration)>,

    /// How long `shutdown` lets requests and tasks finish.
    #[cfg(feature = "protocol-2026-07-28")]
    shutdown_grace: std::time::Duration,

    /// The class each method and tool runs as.
    #[cfg(feature = "protocol-2026-07-28")]
    classes: crate::classes::Classes,

    /// Resource URIs served by the Skills extension. One URI serves one
    /// content: a later `.resource()` on one of these is refused.
    #[cfg(feature = "ext-skills")]
    ext_skill_uris: std::collections::HashSet<String>,

    /// Whether the transport serves `subscriptions/listen` resource
    /// subscriptions; decides `resources.subscribe`.
    #[cfg(feature = "protocol-2026-07-28")]
    resource_subscriptions: bool,

    /// Loggers registered with the server.
    #[cfg(feature = "protocol-2025-11-25")]
    loggers: HashMap<String, Arc<dyn McpLogger>>,

    /// Root providers registered with the server.

    /// Notification providers registered with the server.
    notifications: HashMap<String, Arc<dyn McpNotification>>,

    /// Handlers registered with the server.
    handlers: HashMap<String, Arc<dyn McpHandler>>,

    /// Roots configured for the server.
    // `Root` is deprecated-but-present in 2026-07-28 (SEP-2577); roots remain a valid feature.
    #[allow(deprecated)]
    /// 2025-11-25 only: the 2026 server never hosts an inbound `roots/list`.
    #[cfg(feature = "protocol-2025-11-25")]
    roots: Vec<turul_mcp_protocol::roots::Root>,

    /// Optional instructions for clients.
    instructions: Option<String>,

    /// Session configuration.
    session_timeout_minutes: Option<u64>,
    session_cleanup_interval_seconds: Option<u64>,

    /// Session storage backend (defaults to InMemory if None).
    session_storage: Option<Arc<turul_mcp_session_storage::BoxedSessionStorage>>,

    /// Task storage / runtime (None = tasks not supported).
    #[cfg(feature = "protocol-2025-11-25")]
    task_runtime: Option<Arc<crate::task::runtime::TaskRuntime>>,

    /// Recovery timeout for stuck tasks (milliseconds), default 5 minutes.
    #[cfg(feature = "protocol-2025-11-25")]
    task_recovery_timeout_ms: u64,

    /// MCP Lifecycle enforcement configuration.
    strict_lifecycle: bool,

    /// Test mode - disables security middleware for test servers.
    test_mode: bool,

    /// Middleware stack for request/response interception.
    middleware_stack: crate::middleware::MiddlewareStack,

    /// Custom HTTP route registry (e.g., .well-known paths).
    route_registry: Arc<turul_http_mcp_server::RouteRegistry>,

    /// Server Card to serve at `<mcp_path>/server-card`.
    #[cfg(feature = "ext-server-card")]
    server_card: Option<turul_mcp_ext_server_card::v1::ServerCard>,

    /// HTTP configuration (if enabled).
    #[cfg(feature = "http")]
    bind_address: SocketAddr,
    /// Caller-bound socket the server serves on instead of binding.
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

    /// Validation errors collected during builder configuration.
    validation_errors: Vec<String>,

    /// Tool change detection mode (default: Static).
    tool_change_mode: crate::ToolChangeMode,

    /// Server state storage for cross-instance coordination (optional).
    #[cfg(feature = "dynamic-tools")]
    server_state_storage: Option<Arc<dyn turul_mcp_server_state_storage::ServerStateStorage>>,
}

impl McpServerBuilder {
    /// Creates a new builder.
    pub fn new() -> Self {
        let tools = HashMap::new();
        let mut handlers: HashMap<String, Arc<dyn McpHandler>> = HashMap::new();

        // Add all standard MCP handlers by default. `ping` (no PingRequest in the
        // schema) was removed from the 2026-07-28 core, so it is 2025-only.
        #[cfg(feature = "protocol-2025-11-25")]
        handlers.insert("ping".to_string(), Arc::new(PingHandler));
        // completion/complete is NOT a default handler: "Servers SHOULD
        // return -32601 when completion is unsupported" — it is registered
        // by with_completion() or at build() when providers exist, so an
        // unconfigured server answers 404 + -32601 like any unknown method.
        handlers.insert(
            "resources/list".to_string(),
            Arc::new(ResourcesListHandler::new()),
        );
        handlers.insert(
            "resources/read".to_string(),
            Arc::new(ResourcesReadHandler::new()),
        );
        // Registered unconditionally, like the other two resource methods: a
        // server that declares the resources capability but happens to have no
        // templates must answer with an empty list, not -32601. build() swaps in
        // a populated handler when templates were configured.
        handlers.insert(
            "resources/templates/list".to_string(),
            Arc::new(ResourceTemplatesHandler::new()),
        );
        handlers.insert(
            "prompts/list".to_string(),
            Arc::new(PromptsListHandler::new()),
        );
        handlers.insert(
            "prompts/get".to_string(),
            Arc::new(PromptsGetHandler::new()),
        );
        #[cfg(feature = "protocol-2025-11-25")]
        handlers.insert("logging/setLevel".to_string(), Arc::new(LoggingHandler));
        // roots/list is a server→client request on 2026 (carried inside MRTR
        // input requests) — only the 2025 stateful lane hosts it inbound.
        #[cfg(feature = "protocol-2025-11-25")]
        handlers.insert("roots/list".to_string(), Arc::new(RootsHandler::new()));
        #[cfg(feature = "protocol-2025-11-25")]
        handlers.insert(
            "sampling/createMessage".to_string(),
            Arc::new(SamplingHandler),
        );
        #[cfg(feature = "protocol-2025-11-25")]
        handlers.insert(
            "elicitation/create".to_string(),
            Arc::new(ElicitationHandler::with_mock_provider()),
        );

        // Add all notification handlers (except notifications/initialized which is handled specially)
        let notifications_handler = Arc::new(NotificationsHandler);
        // `ClientNotification` (2026-07-28 schema) dropped `ProgressNotification`
        // from the client→server union, and `notifications/message` was never a
        // member of that union on any pin — both are inbound-accepted only on the
        // 2025-11-25 lane. The 2026 dispatch table simply has no entry for either
        // method; an unmatched inbound notification is a silent no-op (the
        // Streamable HTTP POST path still returns 202 regardless of a dispatch
        // match — see StreamableHttpHandler's notification branch).
        #[cfg(feature = "protocol-2025-11-25")]
        handlers.insert(
            "notifications/message".to_string(),
            notifications_handler.clone(),
        );
        #[cfg(feature = "protocol-2025-11-25")]
        handlers.insert(
            "notifications/progress".to_string(),
            notifications_handler.clone(),
        );
        // CancelledNotification has a schema binding on both lanes. On
        // Streamable HTTP the cancellation MECHANISM is closing the request's
        // response stream (the transport cancels in-flight dispatch); an
        // inbound notifications/cancelled is accepted and ignored — request
        // ids are per-client on the stateless lane and cannot be correlated
        // across connections ("Invalid cancellation notifications SHOULD be
        // ignored"). The dedicated handler logs requestId + reason.
        handlers.insert(
            "notifications/cancelled".to_string(),
            Arc::new(CancelledNotificationHandler),
        );
        // MCP 2025-11-25 spec-correct underscore form
        handlers.insert(
            "notifications/resources/list_changed".to_string(),
            notifications_handler.clone(),
        );
        handlers.insert(
            "notifications/resources/updated".to_string(),
            notifications_handler.clone(),
        );
        handlers.insert(
            "notifications/tools/list_changed".to_string(),
            notifications_handler.clone(),
        );
        handlers.insert(
            "notifications/prompts/list_changed".to_string(),
            notifications_handler.clone(),
        );
        #[cfg(feature = "protocol-2025-11-25")]
        handlers.insert(
            "notifications/roots/list_changed".to_string(),
            notifications_handler.clone(),
        );
        // Also accept camelCase method names from clients that send them
        handlers.insert(
            "notifications/resources/listChanged".to_string(),
            notifications_handler.clone(),
        );
        handlers.insert(
            "notifications/tools/listChanged".to_string(),
            notifications_handler.clone(),
        );
        handlers.insert(
            "notifications/prompts/listChanged".to_string(),
            notifications_handler.clone(),
        );
        #[cfg(feature = "protocol-2025-11-25")]
        handlers.insert(
            "notifications/roots/listChanged".to_string(),
            notifications_handler.clone(),
        );
        let _ = notifications_handler;

        // Note: notifications/initialized is handled by InitializedNotificationHandler in server.rs

        Self {
            name: "turul-mcp-server".to_string(),
            version: "1.0.0".to_string(),
            title: None,
            description: None,
            website_url: None,
            icons: None,
            capabilities: ServerCapabilities::default(),
            tools,
            resources: HashMap::new(),
            template_resources: Vec::new(),
            prompts: HashMap::new(),
            #[cfg(feature = "protocol-2025-11-25")]
            elicitations: HashMap::new(),
            #[cfg(feature = "protocol-2025-11-25")]
            sampling: Vec::new(),
            completions: Vec::new(),
            #[cfg(feature = "ext-tasks")]
            ext_task_store: None,
            #[cfg(feature = "ext-tasks")]
            ext_task_tools: std::collections::HashMap::new(),
            #[cfg(feature = "ext-tasks")]
            ext_task_retention: None,
            #[cfg(feature = "protocol-2026-07-28")]
            shutdown_grace: std::time::Duration::from_secs(30),
            #[cfg(feature = "protocol-2026-07-28")]
            classes: crate::classes::Classes::default(),
            #[cfg(feature = "ext-skills")]
            ext_skill_uris: std::collections::HashSet::new(),
            #[cfg(feature = "protocol-2026-07-28")]
            resource_subscriptions: true,
            #[cfg(feature = "protocol-2025-11-25")]
            loggers: HashMap::new(),
            notifications: HashMap::new(),
            handlers,
            #[cfg(feature = "protocol-2025-11-25")]
            roots: Vec::new(),
            instructions: None,
            session_timeout_minutes: None,
            session_cleanup_interval_seconds: None,
            session_storage: None, // Default: InMemory storage
            #[cfg(feature = "protocol-2025-11-25")]
            task_runtime: None, // Default: tasks not supported
            #[cfg(feature = "protocol-2025-11-25")]
            task_recovery_timeout_ms: 300_000, // Default: 5 minutes
            strict_lifecycle: true, // MCP 2025-11-25: require notifications/initialized
            test_mode: false,      // Default: production mode with security
            middleware_stack: crate::middleware::MiddlewareStack::new(),
            route_registry: Arc::new(turul_http_mcp_server::RouteRegistry::new()),
            #[cfg(feature = "ext-server-card")]
            server_card: None,
            #[cfg(feature = "http")]
            bind_address: "127.0.0.1:8000".parse().unwrap(),
            #[cfg(feature = "http")]
            #[cfg(feature = "protocol-2025-11-25")]
            listener: None,
            #[cfg(feature = "http")]
            mcp_path: "/mcp".to_string(),
            #[cfg(feature = "http")]
            enable_cors: true,
            #[cfg(feature = "http")]
            enable_sse: cfg!(feature = "sse"),
            #[cfg(feature = "http")]
            allow_unauthenticated_ping: None, // Default: use ServerConfig default (true)
            #[cfg(feature = "http")]
            origin_policy: None, // Default: ServerConfig default (SameOriginOrLoopback)
            validation_errors: Vec::new(),
            tool_change_mode: crate::ToolChangeMode::Static,
            #[cfg(feature = "dynamic-tools")]
            server_state_storage: None,
        }
    }

    /// Sets the tool change detection mode.
    ///
    /// - `Static` (default): No change detection, no fingerprint, no notifications. `listChanged=false`.
    /// - `Dynamic` (requires `dynamic-tools` feature): Runtime tool activation/deactivation
    ///   with live `notifications/tools/list_changed`. `listChanged=true`.
    ///   Optionally pair with `.server_state_storage()` for cross-instance coordination.
    pub fn tool_change_mode(mut self, mode: crate::ToolChangeMode) -> Self {
        self.tool_change_mode = mode;
        self
    }

    /// Sets the server state storage backend for cross-instance coordination.
    ///
    /// When provided with `ToolChangeMode::Dynamic`, tool activation state is
    /// persisted to this backend so multiple server instances share the same
    /// view of which tools are active. Without this, an in-memory backend is
    /// used automatically (suitable for single-process deployments).
    #[cfg(feature = "dynamic-tools")]
    pub fn server_state_storage(
        mut self,
        storage: Arc<dyn turul_mcp_server_state_storage::ServerStateStorage>,
    ) -> Self {
        self.server_state_storage = Some(storage);
        self
    }

    /// Sets the server name for identification.
    pub fn name(mut self, name: impl Into<String>) -> Self {
        self.name = name.into();
        self
    }

    /// Sets the server version string.
    pub fn version(mut self, version: impl Into<String>) -> Self {
        self.version = version.into();
        self
    }

    /// Sets the human-readable server title.
    pub fn title(mut self, title: impl Into<String>) -> Self {
        self.title = Some(title.into());
        self
    }

    /// Sets the human-readable server description, surfaced as
    /// `serverInfo.description`.
    pub fn description(mut self, description: impl Into<String>) -> Self {
        self.description = Some(description.into());
        self
    }

    /// Sets the server's website, surfaced as `serverInfo.websiteUrl`.
    pub fn website_url(mut self, url: impl Into<String>) -> Self {
        self.website_url = Some(url.into());
        self
    }

    /// Sets icons for the server (displayed by MCP clients like Claude Desktop).
    ///
    /// ```rust,no_run
    /// use turul_mcp_server::prelude::*;
    ///
    /// McpServer::builder()
    ///     .name("my-server")
    ///     .icons(vec![Icon::new("https://example.com/logo.png")])
    ///     // or embed as data URI:
    ///     // .icons(vec![Icon::data_uri("image/svg+xml", "<base64>")])
    ///     .build()
    ///     .unwrap();
    /// ```
    pub fn icons(mut self, icons: Vec<Icon>) -> Self {
        self.icons = Some(icons);
        self
    }

    /// Sets usage instructions for MCP clients.
    pub fn instructions(mut self, instructions: impl Into<String>) -> Self {
        self.instructions = Some(instructions.into());
        self
    }

    /// Returns a description of the first tool-name format violation in `name`, or `None`.
    ///
    /// Tools §Tool Names (all SHOULD-level): 1–128 chars; only `A-Z a-z 0-9 _ - .`; no spaces or commas.
    pub(crate) fn tool_name_violation(name: &str) -> Option<String> {
        if name.is_empty() || name.len() > 128 {
            return Some(format!(
                "tool name {name:?} length {} is outside 1..=128",
                name.len()
            ));
        }
        name.chars()
            .find(|c| !(c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.')))
            .map(|c| format!("tool name {name:?} contains disallowed character {c:?}"))
    }

    /// Registers a tool, keyed by `tool.name()`; a later tool with the same name replaces it.
    ///
    /// A name outside the spec's recommended form (1..=128 chars of `A-Z a-z 0-9 _ - .`)
    /// logs a warning; the tool is still registered.
    pub fn tool<T: McpTool + 'static>(mut self, tool: T) -> Self {
        if let Some(violation) = Self::tool_name_violation(tool.name()) {
            tracing::warn!(
                "{violation} — Tools §Tool Names says names SHOULD use only \
                 A-Z a-z 0-9 _ - . and be 1..=128 chars"
            );
        }
        let name = tool.name().to_string();
        self.tools.insert(name, Arc::new(tool));
        self
    }

    /// Configures the Tasks extension (`io.modelcontextprotocol/tasks`,
    /// SEP-2663): advertises the extension in `capabilities.extensions` and
    /// registers the `tasks/get`/`tasks/update`/`tasks/cancel` handlers.
    /// Tools opt into task election via [`Self::ext_task_tool`] /
    /// [`Self::ext_task_tool_required`].
    #[cfg(feature = "ext-tasks")]
    pub fn with_ext_tasks(mut self, store: Arc<dyn turul_mcp_ext_tasks::TaskStore>) -> Self {
        self.ext_task_store = Some(store);
        self
    }

    /// Serves a Server Card at `GET <mcp_path>/server-card` (**experimental**
    /// upstream). `build()` copies `version`, `title`, `description`,
    /// `websiteUrl`, `icons` and each remote's `supportedProtocolVersions` from
    /// the server's own `server/discover` data when the card leaves them unset,
    /// and fails if a value the card sets contradicts it or the card breaks the
    /// schema. Remote URLs are the caller's: a server cannot know the public
    /// URL it is reached at.
    #[cfg(feature = "ext-server-card")]
    pub fn with_server_card(mut self, card: turul_mcp_ext_server_card::v1::ServerCard) -> Self {
        self.server_card = Some(card);
        self
    }

    /// Serves the Skills extension (`io.modelcontextprotocol/skills`):
    /// advertises the extension with `directoryRead: true`, forces the
    /// `resources` capability, registers `skills/list`, `skills/get` and
    /// `resources/directory/read`, registers every manifest file as a static
    /// resource serving exactly the hashed bytes, and registers one
    /// `<root>/{+file}` template resource per dynamic skill. Call once.
    ///
    /// A manifest URI the `resources/read` policy would reject (it contains
    /// `..`, `/etc/` or `/proc/`) makes `build()` fail, naming the file, so no
    /// unreadable URI is ever advertised.
    #[cfg(feature = "ext-skills")]
    pub fn with_ext_skills(mut self, catalog: crate::ext_skills::SkillCatalog) -> Self {
        use crate::ext_skills::{
            DirectoryReadHandler, DynamicSkillResource, SkillFileResource, SkillsGetHandler,
            SkillsListHandler, SkillsRuntime, directory_index,
        };
        use turul_mcp_ext_skills::v2026_07_28::{
            EXTENSION_IDENTIFIER, SkillsCapability, capability,
        };
        self.validation_errors.extend(catalog.overlap_errors());
        // One URI, one content: nested skills list files their enclosing skill
        // also lists. The entry's own SKILL.md wins the resource metadata.
        let mut files: std::collections::BTreeMap<String, SkillFileResource> =
            std::collections::BTreeMap::new();
        for entry in catalog.entries() {
            for file in SkillFileResource::for_entry(entry) {
                match files.get(file.uri()) {
                    Some(prev) if prev.digest() != file.digest() => {
                        self.validation_errors.push(format!(
                            "skill file {} is listed with different content by two skills; \
                             one URI serves one content",
                            file.uri()
                        ));
                    }
                    Some(prev) if prev.own_skill_md() || !file.own_skill_md() => {}
                    _ => {
                        files.insert(file.uri().to_string(), file);
                    }
                }
            }
        }
        // Directory index from the registered files, so a directory listing
        // shows exactly the metadata resources/list does.
        let directories = directory_index(
            catalog.entries().map(|e| e.path().root_uri()),
            files.values(),
        );
        let mut uris = Vec::new();
        for (uri, file) in files {
            if self.resources.contains_key(&uri) {
                self.validation_errors.push(format!(
                    "skill file {uri} is already registered as another resource; \
                     one URI serves one content"
                ));
                continue;
            }
            self = self.resource(file);
            self.ext_skill_uris.insert(uri.clone());
            uris.push(uri);
        }
        // Dynamic skills: one `{+file}` template each.
        let slot: crate::ext_skills::RuntimeSlot = Default::default();
        for (path, skill) in catalog.dynamic_skills() {
            self = self.resource(DynamicSkillResource::new(
                path.clone(),
                Arc::clone(skill),
                Arc::clone(&slot),
            ));
        }
        // Checked through the read path's own policy: the blocklist keeps one
        // definition (build_resource_security).
        let policy = Arc::new(self.build_resource_security());
        for uri in uris {
            let probe = serde_json::json!({ "uri": uri });
            if let Err(e) = policy.validate_request("resources/read", Some(&probe), None) {
                self.validation_errors.push(format!(
                    "skill file {uri} would be unreadable through resources/read ({e}); \
                     a served skill must not advertise it"
                ));
            }
        }
        let runtime = Arc::new(SkillsRuntime {
            catalog,
            directories,
            policy,
        });
        let _ = slot.set(Arc::clone(&runtime));
        self.with_resources()
            .extension_capability(
                EXTENSION_IDENTIFIER,
                capability(SkillsCapability {
                    directory_read: true,
                }),
            )
            .handler(SkillsListHandler(Arc::clone(&runtime)))
            .handler(SkillsGetHandler(Arc::clone(&runtime)))
            .handler(DirectoryReadHandler(runtime))
    }

    /// Gives the named tool a class. `Cpu` is for a tool that computes for long between
    /// awaits: a backend with compute workers runs it there, away from the workers that
    /// serve requests. `User`, the default, is for every other tool. [`build`](Self::build)
    /// refuses any other class, and a name no registered tool has.
    ///
    /// A tool that blocks its thread calls `spawn_blocking` itself: a class does not move
    /// blocking work anywhere.
    #[cfg(feature = "protocol-2026-07-28")]
    pub fn tool_class(mut self, name: impl Into<String>, class: crate::TaskClass) -> Self {
        self.classes.tools.insert(name.into(), class);
        self
    }

    /// Gives every tool without a class of its own this one, `User` or `Cpu`.
    #[cfg(feature = "protocol-2026-07-28")]
    pub fn default_tool_class(mut self, class: crate::TaskClass) -> Self {
        self.classes.default_tool = class;
        self
    }

    /// How long [`shutdown`](crate::RunningMcpServer::shutdown) lets requests, notification
    /// handlers and tasks finish before it cancels them. 30 s unless set.
    ///
    /// `shutdown` may take up to 10 s longer than this, which connections have to take the
    /// answers to what was cancelled.
    #[cfg(feature = "protocol-2026-07-28")]
    pub fn shutdown_grace(mut self, grace: std::time::Duration) -> Self {
        self.shutdown_grace = grace;
        self
    }

    /// Runs the task retention sweep on a timer.
    ///
    /// **Without this call no sweep runs at all**, so orphaned tasks stay
    /// `working` forever and terminal tasks accumulate. That is the correct
    /// default for the in-memory store (a restart clears everything) but is
    /// usually wrong for a durable backend, where the table only grows.
    ///
    /// The sweep is a maintenance operation: pick an interval in minutes, not
    /// seconds. `orphan_after_ms` must exceed the longest legitimate gap
    /// between a worker's writes, or a slow-but-healthy task is killed — the
    /// store cannot tell "stuck" from "slow", only how long it has been quiet.
    ///
    /// ```rust
    /// use std::sync::Arc;
    /// use std::time::Duration;
    /// use turul_mcp_ext_tasks::{InMemoryTaskStore, RetentionPolicy};
    /// use turul_mcp_server::prelude::*;
    ///
    /// let builder = McpServer::builder()
    ///     .name("tasks")
    ///     .version("1.0.0")
    ///     .with_ext_tasks(Arc::new(InMemoryTaskStore::new()))
    ///     .with_ext_tasks_retention(
    ///         RetentionPolicy {
    ///             orphan_after_ms: Some(15 * 60_000),
    ///             delete_terminal_after_ms: Some(24 * 60 * 60_000),
    ///             honour_task_ttl: true,
    ///         },
    ///         Duration::from_secs(60),
    ///     );
    /// ```
    #[cfg(feature = "ext-tasks")]
    pub fn with_ext_tasks_retention(
        mut self,
        policy: turul_mcp_ext_tasks::RetentionPolicy,
        interval: std::time::Duration,
    ) -> Self {
        self.ext_task_retention = Some((policy, interval));
        self
    }

    /// Registers a tool that runs as a task when the request's declared
    /// `clientCapabilities.extensions` activates the Tasks extension, and
    /// synchronously otherwise (progressive enhancement).
    #[cfg(feature = "ext-tasks")]
    pub fn ext_task_tool<T: McpTool + 'static>(self, tool: T) -> Self {
        self.ext_task_tool_with(tool, crate::ext_tasks::ExtTaskElection::optional())
    }

    /// Registers a tool that REQUIRES task execution: calls from clients that
    /// did not declare the Tasks extension are rejected with `-32021` and
    /// `data.requiredCapabilities.extensions`.
    #[cfg(feature = "ext-tasks")]
    pub fn ext_task_tool_required<T: McpTool + 'static>(self, tool: T) -> Self {
        self.ext_task_tool_with(tool, crate::ext_tasks::ExtTaskElection::required())
    }

    /// Registers a task-electing tool with an explicit
    /// [`ExtTaskElection`](crate::ext_tasks::ExtTaskElection).
    ///
    /// Needed for the SEP-2663 MRTR composition, which the two shorthands
    /// above cannot express:
    ///
    /// ```rust
    /// use turul_mcp_server::ext_tasks::ExtTaskElection;
    /// use turul_mcp_server::prelude::*;
    ///
    /// #[mcp_tool(name = "confirm_then_run", description = "Confirms, then runs")]
    /// async fn confirm_then_run() -> McpResult<String> { Ok("done".into()) }
    ///
    /// // Gathers input synchronously, THEN mints the task.
    /// let builder = McpServer::builder()
    ///     .name("tasks")
    ///     .version("1.0.0")
    ///     .ext_task_tool_with(confirm_then_run(), ExtTaskElection::required().with_mrtr_first());
    /// ```
    ///
    /// The tool must return [`McpError::InputRequired`] when the call carries
    /// no `inputResponses`; otherwise it runs synchronously and no task is
    /// created (logged at `warn`).
    #[cfg(feature = "ext-tasks")]
    pub fn ext_task_tool_with<T: McpTool + 'static>(
        mut self,
        tool: T,
        election: crate::ext_tasks::ExtTaskElection,
    ) -> Self {
        self.ext_task_tools
            .insert(tool.name().to_string(), election);
        self.tool(tool)
    }

    /// Registers a function tool created with `#[mcp_tool]` macro.
    ///
    /// This method provides a more intuitive way to register function tools.
    /// The `#[mcp_tool]` macro generates a constructor function with the same name
    /// as your async function, so you can use the function name directly.
    ///
    /// # Example
    /// ```rust,no_run
    /// use turul_mcp_server::prelude::*;
    /// use std::collections::HashMap;
    ///
    /// // Manual tool implementation without derive macros
    /// #[derive(Clone, Default)]
    /// struct AddTool;
    ///
    /// // Implement all required traits for ToolDefinition
    /// impl turul_mcp_builders::traits::HasBaseMetadata for AddTool {
    ///     fn name(&self) -> &str { "add" }
    ///     fn title(&self) -> Option<&str> { Some("Add Numbers") }
    /// }
    ///
    /// impl turul_mcp_builders::traits::HasDescription for AddTool {
    ///     fn description(&self) -> Option<&str> {
    ///         Some("Add two numbers together")
    ///     }
    /// }
    ///
    /// impl turul_mcp_builders::traits::HasInputSchema for AddTool {
    ///     fn input_schema(&self) -> &turul_mcp_protocol::ToolSchema {
    ///         use turul_mcp_protocol::schema::JsonSchema;
    ///         static SCHEMA: std::sync::OnceLock<turul_mcp_protocol::ToolSchema> = std::sync::OnceLock::new();
    ///         SCHEMA.get_or_init(|| {
    ///             let mut props = HashMap::new();
    ///             props.insert("a".to_string(), JsonSchema::number().with_description("First number"));
    ///             props.insert("b".to_string(), JsonSchema::number().with_description("Second number"));
    ///             turul_mcp_protocol::ToolSchema::object()
    ///                 .with_properties(turul_mcp_builders::tool_props(props))
    ///                 .with_required(vec!["a".to_string(), "b".to_string()])
    ///         })
    ///     }
    /// }
    ///
    /// impl turul_mcp_builders::traits::HasOutputSchema for AddTool {
    ///     fn output_schema(&self) -> Option<&turul_mcp_protocol::ToolSchema> { None }
    /// }
    ///
    /// impl turul_mcp_builders::traits::HasAnnotations for AddTool {
    ///     fn annotations(&self) -> Option<&turul_mcp_protocol::tools::ToolAnnotations> { None }
    /// }
    ///
    /// impl turul_mcp_builders::traits::HasToolMeta for AddTool {
    ///     fn tool_meta(&self) -> Option<&HashMap<String, serde_json::Value>> { None }
    /// }
    ///
    /// impl turul_mcp_builders::traits::HasIcons for AddTool {}
    /// impl turul_mcp_builders::traits::HasExecution for AddTool {}
    ///
    /// #[async_trait]
    /// impl McpTool for AddTool {
    ///     async fn call(&self, args: serde_json::Value, _session: Option<SessionContext>)
    ///         -> McpResult<turul_mcp_protocol::tools::CallToolResult> {
    ///         let a = args.get("a").and_then(|v| v.as_f64()).unwrap_or(0.0);
    ///         let b = args.get("b").and_then(|v| v.as_f64()).unwrap_or(0.0);
    ///         let result = a + b;
    ///
    ///         Ok(turul_mcp_protocol::tools::CallToolResult::success(vec![
    ///             turul_mcp_protocol::ToolResult::text(format!("{} + {} = {}", a, b, result))
    ///         ]))
    ///     }
    /// }
    ///
    /// # fn example() -> Result<(), Box<dyn std::error::Error>> {
    /// let server = McpServer::builder()
    ///     .name("math-server")
    ///     .tool_fn(|| AddTool::default()) // Function returns working tool instance
    ///     .build()?;
    /// # Ok(())
    /// # }
    /// ```
    pub fn tool_fn<F, T>(self, func: F) -> Self
    where
        F: Fn() -> T,
        T: McpTool + 'static,
    {
        // Call the helper function to get the tool instance
        self.tool(func())
    }

    /// Registers multiple tools in a batch.
    pub fn tools<T: McpTool + 'static, I: IntoIterator<Item = T>>(mut self, tools: I) -> Self {
        for tool in tools {
            self = self.tool(tool);
        }
        self
    }

    /// Adds middleware to the request/response processing chain.
    ///
    /// **This method is additive** - each call adds a new middleware to the stack.
    /// Middleware execute in the order they are registered (FIFO):
    /// - **Before dispatch**: First registered executes first (FIFO order)
    /// - **After dispatch**: First registered executes last (LIFO/reverse order)
    ///
    /// Multiple middleware can be composed by calling this method multiple times.
    /// Middleware works identically across all transports (HTTP, Lambda, etc.).
    ///
    /// # Behavior with Other Builder Methods
    ///
    /// - **`.test_mode()`**: Does NOT affect middleware - middleware always executes
    /// - **Non-HTTP builds**: Middleware is available but requires manual wiring
    ///
    /// # Examples
    ///
    /// ## Single Middleware
    ///
    /// ```rust,no_run
    /// use turul_mcp_server::prelude::*;
    /// use async_trait::async_trait;
    /// use std::sync::Arc;
    ///
    /// struct LoggingMiddleware;
    ///
    /// #[async_trait]
    /// impl McpMiddleware for LoggingMiddleware {
    ///     async fn before_dispatch(
    ///         &self,
    ///         ctx: &mut RequestContext<'_>,
    ///         _session: Option<&dyn turul_mcp_session_storage::SessionView>,
    ///         _injection: &mut SessionInjection,
    ///     ) -> Result<(), MiddlewareError> {
    ///         println!("Request: {}", ctx.method());
    ///         Ok(())
    ///     }
    /// }
    ///
    /// # async fn example() -> McpResult<()> {
    /// let server = McpServer::builder()
    ///     .name("my-server")
    ///     .middleware(Arc::new(LoggingMiddleware))
    ///     .build()?;
    /// # Ok(())
    /// # }
    /// ```
    ///
    /// ## Multiple Middleware Composition
    ///
    /// ```rust,no_run
    /// use turul_mcp_server::prelude::*;
    /// use async_trait::async_trait;
    /// use std::sync::Arc;
    /// use serde_json::json;
    /// # struct AuthMiddleware;
    /// # struct LoggingMiddleware;
    /// # struct RateLimitMiddleware;
    /// # #[async_trait]
    /// # impl McpMiddleware for AuthMiddleware {
    /// #     async fn before_dispatch(&self, _ctx: &mut RequestContext<'_>, _session: Option<&dyn turul_mcp_session_storage::SessionView>, _injection: &mut SessionInjection) -> Result<(), MiddlewareError> { Ok(()) }
    /// # }
    /// # #[async_trait]
    /// # impl McpMiddleware for LoggingMiddleware {
    /// #     async fn before_dispatch(&self, _ctx: &mut RequestContext<'_>, _session: Option<&dyn turul_mcp_session_storage::SessionView>, _injection: &mut SessionInjection) -> Result<(), MiddlewareError> { Ok(()) }
    /// # }
    /// # #[async_trait]
    /// # impl McpMiddleware for RateLimitMiddleware {
    /// #     async fn before_dispatch(&self, _ctx: &mut RequestContext<'_>, _session: Option<&dyn turul_mcp_session_storage::SessionView>, _injection: &mut SessionInjection) -> Result<(), MiddlewareError> { Ok(()) }
    /// # }
    ///
    /// # async fn example() -> McpResult<()> {
    /// // Execution order:
    /// // Before dispatch: Auth → Logging → RateLimit
    /// // After dispatch: RateLimit → Logging → Auth (reverse)
    /// let server = McpServer::builder()
    ///     .name("my-server")
    ///     .middleware(Arc::new(AuthMiddleware))      // 1st before, 3rd after
    ///     .middleware(Arc::new(LoggingMiddleware))   // 2nd before, 2nd after
    ///     .middleware(Arc::new(RateLimitMiddleware)) // 3rd before, 1st after
    ///     .build()?;
    /// # Ok(())
    /// # }
    /// ```
    pub fn middleware(mut self, middleware: Arc<dyn crate::middleware::McpMiddleware>) -> Self {
        self.middleware_stack.push(middleware);
        self
    }

    /// Registers a custom HTTP route (e.g., `.well-known/oauth-protected-resource`).
    ///
    /// Routes are matched by exact path before returning 404.
    pub fn route(
        mut self,
        path: &str,
        handler: Arc<dyn turul_http_mcp_server::RouteHandler>,
    ) -> Self {
        Arc::get_mut(&mut self.route_registry)
            .expect("route() must be called before build()")
            .add_route(path, handler);
        self
    }

    /// Registers a resource with the server.
    ///
    /// Automatically detects if the resource URI contains template variables (e.g., `{ticker}`, `{id}`)
    /// and registers it as either a static resource or template resource accordingly.
    /// This eliminates the need to manually call `.template_resource()` for templated URIs.
    ///
    /// # Examples
    ///
    /// ```rust,no_run
    /// use turul_mcp_server::prelude::*;
    /// use std::collections::HashMap;
    ///
    /// // Manual resource implementation without derive macros
    /// #[derive(Clone)]
    /// struct ConfigResource {
    ///     data: String,
    /// }
    ///
    /// // Implement all required traits for ResourceDefinition
    /// impl turul_mcp_builders::traits::HasResourceMetadata for ConfigResource {
    ///     fn name(&self) -> &str { "config" }
    ///     fn title(&self) -> Option<&str> { Some("Configuration") }
    /// }
    ///
    /// impl turul_mcp_builders::traits::HasResourceDescription for ConfigResource {
    ///     fn description(&self) -> Option<&str> {
    ///         Some("Application configuration file")
    ///     }
    /// }
    ///
    /// impl turul_mcp_builders::traits::HasResourceUri for ConfigResource {
    ///     fn uri(&self) -> &str { "file:///config.json" }
    /// }
    ///
    /// impl turul_mcp_builders::traits::HasResourceMimeType for ConfigResource {
    ///     fn mime_type(&self) -> Option<&str> { Some("application/json") }
    /// }
    ///
    /// impl turul_mcp_builders::traits::HasResourceSize for ConfigResource {
    ///     fn size(&self) -> Option<u64> { Some(self.data.len() as u64) }
    /// }
    ///
    /// impl turul_mcp_builders::traits::HasResourceAnnotations for ConfigResource {
    ///     fn annotations(&self) -> Option<&turul_mcp_protocol::meta::Annotations> { None }
    /// }
    ///
    /// impl turul_mcp_builders::traits::HasResourceMeta for ConfigResource {
    ///     fn resource_meta(&self) -> Option<&HashMap<String, serde_json::Value>> { None }
    /// }
    ///
    /// impl turul_mcp_builders::traits::HasIcons for ConfigResource {}
    ///
    /// #[async_trait]
    /// impl McpResource for ConfigResource {
    ///     async fn read(&self, _params: Option<serde_json::Value>, _session: Option<&SessionContext>)
    ///         -> McpResult<Vec<turul_mcp_protocol::ResourceContent>> {
    ///         Ok(vec![turul_mcp_protocol::ResourceContent::text(
    ///             self.uri(),
    ///             &self.data
    ///         )])
    ///     }
    /// }
    ///
    /// # fn example() -> Result<(), Box<dyn std::error::Error>> {
    /// let config = ConfigResource {
    ///     data: r#"{"debug": true, "port": 8080}"#.to_string(),
    /// };
    ///
    /// let server = McpServer::builder()
    ///     .name("resource-server")
    ///     .resource(config) // Working resource with actual data
    ///     .build()?;
    /// # Ok(())
    /// # }
    /// ```
    pub fn resource<R: McpResource + 'static>(mut self, resource: R) -> Self {
        let uri = resource.uri().to_string();

        // Auto-detect if URI contains template variables
        if self.is_template_uri(&uri) {
            // It's a template resource - parse as UriTemplate
            tracing::debug!("Detected template resource: {}", uri);
            match crate::uri_template::UriTemplate::new(&uri) {
                Ok(template) => {
                    // Validate template pattern
                    if let Err(e) = self.validate_uri_template(template.pattern()) {
                        self.validation_errors
                            .push(format!("Invalid template resource URI '{}': {}", uri, e));
                    }
                    self.template_resources.push((template, Arc::new(resource)));
                }
                Err(e) => {
                    self.validation_errors.push(format!(
                        "Failed to parse template resource URI '{}': {}",
                        uri, e
                    ));
                }
            }
        } else {
            // It's a static resource
            tracing::debug!("Detected static resource: {}", uri);
            if let Err(e) = self.validate_uri(&uri) {
                tracing::warn!("Static resource validation failed for '{}': {}", uri, e);
                self.validation_errors
                    .push(format!("Invalid resource URI '{}': {}", uri, e));
            } else {
                #[cfg(feature = "ext-skills")]
                if self.ext_skill_uris.contains(&uri) {
                    self.validation_errors.push(format!(
                        "resource {uri} is already served as a skill file; one URI serves one content"
                    ));
                    return self;
                }
                tracing::debug!("Successfully added static resource: {}", uri);
                self.resources.insert(uri, Arc::new(resource));
            }
        }

        self
    }

    /// Registers a function resource created with `#[mcp_resource]` macro.
    ///
    /// This method provides a more intuitive way to register function resources.
    /// The `#[mcp_resource]` macro generates a constructor function with the same name
    /// as your async function, so you can use the function name directly.
    ///
    /// # Example
    /// ```rust,no_run
    /// use turul_mcp_server::prelude::*;
    /// use std::collections::HashMap;
    ///
    /// // Manual resource implementation without derive macros
    /// #[derive(Clone)]
    /// struct DataResource {
    ///     content: String,
    /// }
    ///
    /// // Implement all required traits for ResourceDefinition (same as resource() example)
    /// impl turul_mcp_builders::traits::HasResourceMetadata for DataResource {
    ///     fn name(&self) -> &str { "data" }
    ///     fn title(&self) -> Option<&str> { Some("Data File") }
    /// }
    ///
    /// impl turul_mcp_builders::traits::HasResourceDescription for DataResource {
    ///     fn description(&self) -> Option<&str> { Some("Sample data file") }
    /// }
    ///
    /// impl turul_mcp_builders::traits::HasResourceUri for DataResource {
    ///     fn uri(&self) -> &str { "file:///data/sample.json" }
    /// }
    ///
    /// impl turul_mcp_builders::traits::HasResourceMimeType for DataResource {
    ///     fn mime_type(&self) -> Option<&str> { Some("application/json") }
    /// }
    ///
    /// impl turul_mcp_builders::traits::HasResourceSize for DataResource {
    ///     fn size(&self) -> Option<u64> { Some(self.content.len() as u64) }
    /// }
    ///
    /// impl turul_mcp_builders::traits::HasResourceAnnotations for DataResource {
    ///     fn annotations(&self) -> Option<&turul_mcp_protocol::meta::Annotations> { None }
    /// }
    ///
    /// impl turul_mcp_builders::traits::HasResourceMeta for DataResource {
    ///     fn resource_meta(&self) -> Option<&HashMap<String, serde_json::Value>> { None }
    /// }
    ///
    /// impl turul_mcp_builders::traits::HasIcons for DataResource {}
    ///
    /// #[async_trait]
    /// impl McpResource for DataResource {
    ///     async fn read(&self, _params: Option<serde_json::Value>, _session: Option<&SessionContext>)
    ///         -> McpResult<Vec<turul_mcp_protocol::ResourceContent>> {
    ///         Ok(vec![turul_mcp_protocol::ResourceContent::text(
    ///             self.uri(),
    ///             &self.content
    ///         )])
    ///     }
    /// }
    ///
    /// # fn example() -> Result<(), Box<dyn std::error::Error>> {
    /// let server = McpServer::builder()
    ///     .name("data-server")
    ///     .resource_fn(|| DataResource {
    ///         content: r#"{"items": [1, 2, 3]}"#.to_string()
    ///     }) // Function returns working resource instance
    ///     .build()?;
    /// # Ok(())
    /// # }
    /// ```
    pub fn resource_fn<F, R>(self, func: F) -> Self
    where
        F: Fn() -> R,
        R: McpResource + 'static,
    {
        // Call the helper function to get the resource instance
        self.resource(func())
    }

    /// Registers multiple resources.
    pub fn resources<R: McpResource + 'static, I: IntoIterator<Item = R>>(
        mut self,
        resources: I,
    ) -> Self {
        for resource in resources {
            self = self.resource(resource);
        }
        self
    }

    /// Registers a resource with explicit URI template support.
    ///
    /// **Note**: This method is optional. The `.resource()` method automatically detects
    /// template URIs and handles them appropriately. Use this method only when you need
    /// explicit control over template parsing or want to add custom validators.
    ///
    /// # Example
    /// ```rust,no_run
    /// use turul_mcp_server::prelude::*;
    /// use turul_mcp_server::uri_template::{UriTemplate, VariableValidator};
    /// use std::collections::HashMap;
    ///
    /// // Manual template resource implementation
    /// #[derive(Clone)]
    /// struct TemplateResource {
    ///     base_path: String,
    /// }
    ///
    /// // Implement all required traits for ResourceDefinition
    /// impl turul_mcp_builders::traits::HasResourceMetadata for TemplateResource {
    ///     fn name(&self) -> &str { "template-data" }
    ///     fn title(&self) -> Option<&str> { Some("Template Data") }
    /// }
    ///
    /// impl turul_mcp_builders::traits::HasResourceDescription for TemplateResource {
    ///     fn description(&self) -> Option<&str> { Some("Template-based data resource") }
    /// }
    ///
    /// impl turul_mcp_builders::traits::HasResourceUri for TemplateResource {
    ///     fn uri(&self) -> &str { "file:///data/{id}.json" }
    /// }
    ///
    /// impl turul_mcp_builders::traits::HasResourceMimeType for TemplateResource {
    ///     fn mime_type(&self) -> Option<&str> { Some("application/json") }
    /// }
    ///
    /// impl turul_mcp_builders::traits::HasResourceSize for TemplateResource {
    ///     fn size(&self) -> Option<u64> { None } // Size varies by template
    /// }
    ///
    /// impl turul_mcp_builders::traits::HasResourceAnnotations for TemplateResource {
    ///     fn annotations(&self) -> Option<&turul_mcp_protocol::meta::Annotations> { None }
    /// }
    ///
    /// impl turul_mcp_builders::traits::HasResourceMeta for TemplateResource {
    ///     fn resource_meta(&self) -> Option<&HashMap<String, serde_json::Value>> { None }
    /// }
    ///
    /// impl turul_mcp_builders::traits::HasIcons for TemplateResource {}
    ///
    /// #[async_trait]
    /// impl McpResource for TemplateResource {
    ///     async fn read(&self, params: Option<serde_json::Value>, _session: Option<&SessionContext>)
    ///         -> McpResult<Vec<turul_mcp_protocol::ResourceContent>> {
    ///         let id = params
    ///             .as_ref()
    ///             .and_then(|p| p.get("id"))
    ///             .and_then(|v| v.as_str())
    ///             .unwrap_or("default");
    ///
    ///         let content = format!(r#"{{"id": "{}", "data": "sample content for {}"}}"#, id, id);
    ///         Ok(vec![turul_mcp_protocol::ResourceContent::text(
    ///             &format!("file:///data/{}.json", id),
    ///             &content
    ///         )])
    ///     }
    /// }
    ///
    /// # fn example() -> Result<(), Box<dyn std::error::Error>> {
    /// let template = UriTemplate::new("file:///data/{id}.json")?
    ///     .with_validator("id", VariableValidator::user_id());
    ///
    /// let resource = TemplateResource {
    ///     base_path: "/data".to_string(),
    /// };
    ///
    /// let server = McpServer::builder()
    ///     .name("template-server")
    ///     .template_resource(template, resource) // Working template resource
    ///     .build()?;
    /// # Ok(())
    /// # }
    /// ```
    pub fn template_resource<R: McpResource + 'static>(
        mut self,
        template: crate::uri_template::UriTemplate,
        resource: R,
    ) -> Self {
        // Validate template pattern is well-formed (MCP 2025-11-25 compliance)
        if let Err(e) = self.validate_uri_template(template.pattern()) {
            self.validation_errors.push(format!(
                "Invalid resource template URI '{}': {}",
                template.pattern(),
                e
            ));
        }

        self.template_resources.push((template, Arc::new(resource)));
        self
    }

    /// Registers a prompt template for conversation generation.
    pub fn prompt<P: McpPrompt + 'static>(mut self, prompt: P) -> Self {
        let name = prompt.name().to_string();
        self.prompts.insert(name, Arc::new(prompt));
        self
    }

    /// Registers multiple prompts.
    pub fn prompts<P: McpPrompt + 'static, I: IntoIterator<Item = P>>(
        mut self,
        prompts: I,
    ) -> Self {
        for prompt in prompts {
            self = self.prompt(prompt);
        }
        self
    }

    /// Registers an elicitation provider with the server.
    #[cfg(feature = "protocol-2025-11-25")]
    pub fn elicitation<E: McpElicitation + 'static>(mut self, elicitation: E) -> Self {
        let key = format!("elicitation_{}", self.elicitations.len());
        self.elicitations.insert(key, Arc::new(elicitation));
        self
    }

    /// Registers multiple elicitation providers.
    #[cfg(feature = "protocol-2025-11-25")]
    pub fn elicitations<E: McpElicitation + 'static, I: IntoIterator<Item = E>>(
        mut self,
        elicitations: I,
    ) -> Self {
        for elicitation in elicitations {
            self = self.elicitation(elicitation);
        }
        self
    }

    /// Registers a sampling provider with the server.
    #[cfg(feature = "protocol-2025-11-25")]
    pub fn sampling_provider<S: McpSampling + 'static>(mut self, sampling: S) -> Self {
        self.sampling.push(Arc::new(sampling));
        self
    }

    /// Registers multiple sampling providers.
    #[cfg(feature = "protocol-2025-11-25")]
    pub fn sampling_providers<S: McpSampling + 'static, I: IntoIterator<Item = S>>(
        mut self,
        sampling: I,
    ) -> Self {
        for s in sampling {
            self = self.sampling_provider(s);
        }
        self
    }

    /// Registers a completion provider with the server.
    pub fn completion_provider<C: McpCompletion + 'static>(mut self, completion: C) -> Self {
        self.completions.push(Arc::new(completion));
        self
    }

    /// Registers multiple completion providers.
    pub fn completion_providers<C: McpCompletion + 'static, I: IntoIterator<Item = C>>(
        mut self,
        completions: I,
    ) -> Self {
        for completion in completions {
            self = self.completion_provider(completion);
        }
        self
    }

    /// Registers a logger with the server.
    #[cfg(feature = "protocol-2025-11-25")]
    pub fn logger<L: McpLogger + 'static>(mut self, logger: L) -> Self {
        let key = format!("logger_{}", self.loggers.len());
        self.loggers.insert(key, Arc::new(logger));
        self
    }

    /// Registers multiple loggers.
    #[cfg(feature = "protocol-2025-11-25")]
    pub fn loggers<L: McpLogger + 'static, I: IntoIterator<Item = L>>(
        mut self,
        loggers: I,
    ) -> Self {
        for logger in loggers {
            self = self.logger(logger);
        }
        self
    }

    /// Registers a notification provider with the server.
    pub fn notification_provider<N: McpNotification + 'static>(mut self, notification: N) -> Self {
        let key = format!("notification_{}", self.notifications.len());
        self.notifications.insert(key, Arc::new(notification));
        self
    }

    /// Registers multiple notification providers.
    pub fn notification_providers<N: McpNotification + 'static, I: IntoIterator<Item = N>>(
        mut self,
        notifications: I,
    ) -> Self {
        for notification in notifications {
            self = self.notification_provider(notification);
        }
        self
    }

    /// Checks if URI contains template variables (e.g., {ticker}, {id}).
    fn is_template_uri(&self, uri: &str) -> bool {
        uri.contains('{') && uri.contains('}')
    }

    /// Validates URI is absolute and well-formed (reusing SecurityMiddleware logic).
    fn validate_uri(&self, uri: &str) -> std::result::Result<(), String> {
        // Check basic URI format - must have scheme
        if !uri.contains("://") {
            return Err(
                "URI must be absolute with scheme (e.g., file://, http://, memory://)".to_string(),
            );
        }

        // Check for whitespace and control characters
        if uri.chars().any(|c| c.is_whitespace() || c.is_control()) {
            return Err("URI must not contain whitespace or control characters".to_string());
        }

        // For file URIs, require absolute paths
        if let Some(path_part) = uri.strip_prefix("file://") {
            // Skip "file://"
            if !path_part.starts_with('/') {
                return Err("file:// URIs must use absolute paths".to_string());
            }
        }

        Ok(())
    }

    /// Validates URI template pattern (basic validation for template syntax).
    fn validate_uri_template(&self, template: &str) -> std::result::Result<(), String> {
        // First validate the base URI structure (ignoring template variables)
        let base_uri = template.replace(['{', '}'], "");
        self.validate_uri(&base_uri)?;

        // Check template variable syntax is balanced
        let open_braces = template.matches('{').count();
        let close_braces = template.matches('}').count();
        if open_braces != close_braces {
            return Err("URI template has unbalanced braces".to_string());
        }

        Ok(())
    }

    // =============================================================================
    // ZERO-CONFIGURATION CONVENIENCE METHODS
    // These aliases make the API more intuitive and match the zero-config vision
    // =============================================================================

    /// Registers a sampler, an alias for `sampling_provider`.
    ///
    /// Serves the `sampling/createMessage` method.
    #[cfg(feature = "protocol-2025-11-25")]
    pub fn sampler<S: McpSampling + 'static>(self, sampling: S) -> Self {
        self.sampling_provider(sampling)
    }

    /// Registers a completer, an alias for `completion_provider`.
    ///
    /// Serves the `completion/complete` method.
    pub fn completer<C: McpCompletion + 'static>(self, completion: C) -> Self {
        self.completion_provider(completion)
    }

    /// Registers a notification by type; the type determines the method.
    ///
    /// Call it as `.notification_type::<T>()`; `T::default()` is registered.
    pub fn notification_type<N: McpNotification + 'static + Default>(self) -> Self {
        let notification = N::default();
        self.notification_provider(notification)
    }

    /// Registers a handler with the server.
    #[cfg_attr(not(feature = "protocol-2026-07-28"), allow(unused_mut))]
    pub fn handler<H: McpHandler + 'static>(mut self, handler: H) -> Self {
        #[cfg(feature = "protocol-2026-07-28")]
        self.classes.application.extend(handler.supported_methods());
        self.framework_handler(handler)
    }

    /// Registers a handler the framework provides.
    fn framework_handler<H: McpHandler + 'static>(mut self, handler: H) -> Self {
        let handler_arc = Arc::new(handler);
        for method in handler_arc.supported_methods() {
            self.handlers.insert(method, handler_arc.clone());
        }
        self
    }

    /// Registers multiple handlers.
    pub fn handlers<H: McpHandler + 'static, I: IntoIterator<Item = H>>(
        mut self,
        handlers: I,
    ) -> Self {
        for handler in handlers {
            self = self.handler(handler);
        }
        self
    }

    /// Adds completion support.
    pub fn with_completion(mut self) -> Self {
        self.capabilities.completions = Some(CompletionsCapabilities::default());
        self.handler(CompletionHandler::new())
    }

    /// Adds prompts support.
    pub fn with_prompts(mut self) -> Self {
        self.capabilities.prompts = Some(PromptsCapabilities {
            list_changed: Some(false),
        });

        // Prompts handlers are registered when prompts are added via .prompt();
        // this method only enables the capability
        self
    }

    /// Adds resources support.
    ///
    /// **Note**: This method is optional. The framework automatically calls this
    /// when resources are registered via `.resource()` or `.template_resource()`.
    /// You only need to call this explicitly if you want to enable resource capabilities
    /// without registering any resources.
    pub fn with_resources(mut self) -> Self {
        let has_resources = !self.resources.is_empty() || !self.template_resources.is_empty();

        // 2026: per-URI `resources/updated` subscriptions are served by the
        // transport's `subscriptions/listen` stream — the capability is real.
        // 2025: the `resources/subscribe` RPC has no handler here.
        #[cfg(feature = "protocol-2026-07-28")]
        let supports_subscribe = self.resource_subscriptions;
        #[cfg(feature = "protocol-2025-11-25")]
        let supports_subscribe = false;
        self.capabilities.resources = Some(ResourcesCapabilities {
            subscribe: Some(supports_subscribe),
            // build() owns the final listChanged value (true only when the
            // live registry is wired) — any value set here is overwritten.
            list_changed: None,
        });

        // Create ResourcesListHandler and add all registered resources
        let mut list_handler = ResourcesListHandler::new();
        tracing::debug!(
            "with_resources() - adding {} static resources to list handler",
            self.resources.len()
        );
        for (uri, resource) in &self.resources {
            tracing::debug!("Adding static resource to list handler: {}", uri);
            list_handler = list_handler.add_resource_arc(resource.clone());
        }

        // Template resources should NOT be added to ResourcesListHandler
        // They only appear in ResourceTemplatesHandler (resources/templates/list)
        // NOT in resources/list

        // Create ResourcesReadHandler and add all registered resources
        // Auto-configure security based on registered resources
        let mut read_handler = if self.test_mode {
            ResourcesReadHandler::new().without_security()
        } else if has_resources {
            // Auto-generate security configuration from registered resources
            let security_middleware = self.build_resource_security();
            ResourcesReadHandler::new().with_security(Arc::new(security_middleware))
        } else {
            ResourcesReadHandler::new()
        };
        for resource in self.resources.values() {
            read_handler = read_handler.add_resource_arc(resource.clone());
        }

        // Add template resources to read handler with template support
        for (template, resource) in &self.template_resources {
            read_handler =
                read_handler.add_template_resource_arc(template.clone(), resource.clone());
        }

        // Register both handlers
        self.framework_handler(list_handler)
            .framework_handler(read_handler)
    }

    /// Advertises an entry under `capabilities.experimental`.
    ///
    /// The schema models `experimental` as a free-form map, and nothing else
    /// in this builder could reach it — so a server could not advertise a
    /// non-standard capability at all, even though the wire format has a slot
    /// for exactly that.
    ///
    /// This is deliberately unopinionated: the framework attaches no meaning
    /// to the key or value and does not register a handler. Advertising a
    /// capability you do not implement is a truthfulness violation the
    /// framework cannot check for you.
    ///
    /// A released, reverse-DNS-identified feature belongs in
    /// `Self::extension_capability` (2026-07-28 lane), not here.
    pub fn experimental_capability(
        mut self,
        key: impl Into<String>,
        value: serde_json::Value,
    ) -> Self {
        self.capabilities
            .experimental
            .get_or_insert_with(std::collections::HashMap::new)
            .insert(key.into(), value);
        self
    }

    /// Advertises an entry under `capabilities.extensions`.
    ///
    /// Keys are reverse-DNS extension identifiers (e.g.
    /// `"io.modelcontextprotocol/tasks"`); `{}` means support with no
    /// settings.
    ///
    /// The built-in extensions wire themselves up — `with_ext_tasks` also
    /// registers the `tasks/*` handlers — so reach for this only for an
    /// extension this framework does not ship. It advertises and nothing
    /// more: no handlers, no validation. If you advertise an extension you do
    /// not serve, a client will call it and get `-32601`.
    ///
    /// 2026-07-28 only: `capabilities.extensions` does not exist in
    /// 2025-11-25, whose `ServerCapabilities` carries a concrete `tasks`
    /// field instead of the open extensions map. `experimental_capability`
    /// above is available on both lanes.
    #[cfg(feature = "protocol-2026-07-28")]
    pub fn extension_capability(
        mut self,
        identifier: impl Into<String>,
        settings: serde_json::Value,
    ) -> Self {
        self.capabilities
            .extensions
            .get_or_insert_with(std::collections::HashMap::new)
            .insert(identifier.into(), settings);
        self
    }

    /// Whether this server's transport serves per-URI resource subscriptions
    /// over `subscriptions/listen`. Defaults to `true`: the HTTP transport
    /// serves them. A transport that cannot (buffered AWS Lambda has no
    /// long-lived stream) passes `false` so `resources.subscribe` stays
    /// truthful.
    #[cfg(feature = "protocol-2026-07-28")]
    pub fn resource_subscriptions(mut self, served: bool) -> Self {
        self.resource_subscriptions = served;
        self
    }

    /// Adds logging support.
    #[cfg(feature = "protocol-2025-11-25")]
    pub fn with_logging(mut self) -> Self {
        #[allow(deprecated)] // SEP-2577 migration window
        {
            self.capabilities.logging = Some(LoggingCapabilities::default());
        }
        self.handler(LoggingHandler)
    }

    /// Adds roots support.
    ///
    /// 2025-11-25 only: `roots/list` is not a member of the 2026-07-28
    /// client-to-server request union, where roots are requested from the client
    /// through an MRTR input request instead. Hosting it inbound on a 2026 build
    /// would answer a method the spec requires to be a 404 with `-32601`.
    #[cfg(feature = "protocol-2025-11-25")]
    pub fn with_roots(self) -> Self {
        self.handler(RootsHandler::new())
    }

    /// Adds a single root directory.
    #[allow(deprecated)]
    #[cfg(feature = "protocol-2025-11-25")]
    pub fn root(mut self, root: turul_mcp_protocol::roots::Root) -> Self {
        self.roots.push(root);
        self
    }

    /// Adds sampling support.
    #[cfg(feature = "protocol-2025-11-25")]
    pub fn with_sampling(self) -> Self {
        self.handler(SamplingHandler)
    }

    /// Adds elicitation support with default mock provider.
    ///
    /// Note: Elicitation is a client-side capability per MCP 2025-11-25.
    /// The server requests elicitation from the client; it doesn't advertise it.
    #[cfg(feature = "protocol-2025-11-25")]
    pub fn with_elicitation(self) -> Self {
        self.handler(ElicitationHandler::with_mock_provider())
    }

    /// Adds elicitation support with custom provider.
    ///
    /// Note: Elicitation is a client-side capability per MCP 2025-11-25.
    /// The server requests elicitation from the client; it doesn't advertise it.
    #[cfg(feature = "protocol-2025-11-25")]
    pub fn with_elicitation_provider<P: ElicitationProvider + 'static>(self, provider: P) -> Self {
        self.handler(ElicitationHandler::new(Arc::new(provider)))
    }

    /// Adds notifications support.
    pub fn with_notifications(self) -> Self {
        self.handler(NotificationsHandler)
    }

    /// Configures session timeout (in minutes, default: 30).
    pub fn session_timeout_minutes(mut self, minutes: u64) -> Self {
        self.session_timeout_minutes = Some(minutes);
        self
    }

    /// Configures session cleanup interval (in seconds, default: 60).
    pub fn session_cleanup_interval_seconds(mut self, seconds: u64) -> Self {
        self.session_cleanup_interval_seconds = Some(seconds);
        self
    }

    /// Enables strict MCP lifecycle enforcement.
    ///
    /// When enabled, the server will reject all operations (tools, resources, etc.)
    /// until the client sends `notifications/initialized` after receiving the
    /// initialize response.
    ///
    /// **Default: true** - MCP 2025-11-25 spec requires the full handshake.
    /// Set to `false` only for clients that don't send `notifications/initialized`.
    ///
    /// # Example
    /// ```rust,no_run
    /// use turul_mcp_server::McpServer;
    ///
    /// let server = McpServer::builder()
    ///     .name("strict-server")
    ///     .version("1.0.0")
    ///     .strict_lifecycle(true)  // Enable strict enforcement
    ///     .build()?;
    /// # Ok::<(), Box<dyn std::error::Error>>(())
    /// ```
    pub fn strict_lifecycle(mut self, strict: bool) -> Self {
        self.strict_lifecycle = strict;
        self
    }

    /// Enables strict MCP lifecycle enforcement (convenience method).
    ///
    /// Equivalent to `.strict_lifecycle(true)`. Enables strict enforcement where
    /// all operations are rejected until `notifications/initialized` is received.
    pub fn with_strict_lifecycle(self) -> Self {
        self.strict_lifecycle(true)
    }

    /// Enables test mode - disables security middleware for test servers.
    ///
    /// In test mode, ResourcesReadHandler is created without security middleware,
    /// allowing custom URI schemes for testing (binary://, memory://, error://, etc.).
    /// Production servers should NOT use test mode as it bypasses security controls.
    ///
    /// # Example
    /// ```rust,no_run
    /// use turul_mcp_server::McpServer;
    ///
    /// # fn example() -> Result<(), Box<dyn std::error::Error>> {
    /// let server = McpServer::builder()
    ///     .name("test-server")
    ///     .version("1.0.0")
    ///     .test_mode()  // Disable security for testing
    ///     .with_resources()
    ///     .build()?;
    /// # Ok(())
    /// # }
    /// ```
    pub fn test_mode(mut self) -> Self {
        self.test_mode = true;
        self
    }

    /// Configures sessions with recommended defaults for long-running sessions.
    pub fn with_long_sessions(mut self) -> Self {
        self.session_timeout_minutes = Some(120); // 2 hours
        self.session_cleanup_interval_seconds = Some(300); // 5 minutes
        self
    }

    /// Configures sessions with recommended defaults for short-lived sessions.
    pub fn with_short_sessions(mut self) -> Self {
        self.session_timeout_minutes = Some(15); // 15 minutes
        self.session_cleanup_interval_seconds = Some(30); // 30 seconds
        self
    }

    /// Configures session storage backend (defaults to InMemory if not specified).
    ///
    /// Sessions exist on 2025-11-25 only. The 2026-07-28 server is stateless and
    /// does not use the backend; `build()` logs a warning when one is given.
    pub fn with_session_storage(
        mut self,
        storage: Arc<turul_mcp_session_storage::BoxedSessionStorage>,
    ) -> Self {
        self.session_storage = Some(storage);
        self
    }

    /// Configures task storage to enable MCP task support for long-running operations.
    ///
    /// When task storage is configured, the server will:
    /// - Advertise `tasks` capabilities in the initialize response
    /// - Register handlers for `tasks/get`, `tasks/list`, `tasks/cancel`, `tasks/result`
    /// - Recover stuck tasks (in `Working`/`InputRequired` state) on startup
    ///
    /// # Example
    /// ```rust,no_run
    /// # use turul_mcp_server::prelude::*;
    /// # use turul_mcp_task_storage::InMemoryTaskStorage;
    /// # use std::sync::Arc;
    /// #
    /// # fn example() -> McpResult<()> {
    /// let server = McpServer::builder()
    ///     .name("task-server")
    ///     .with_task_storage(Arc::new(InMemoryTaskStorage::new()))
    ///     .build()?;
    /// # Ok(())
    /// # }
    /// ```
    #[cfg(feature = "protocol-2025-11-25")]
    pub fn with_task_storage(
        mut self,
        storage: Arc<dyn turul_mcp_task_storage::TaskStorage>,
    ) -> Self {
        let runtime = crate::task::runtime::TaskRuntime::with_default_executor(storage)
            .with_recovery_timeout(self.task_recovery_timeout_ms);
        self.task_runtime = Some(Arc::new(runtime));
        self
    }

    /// Configures task support with a pre-built `TaskRuntime`.
    ///
    /// Use this when you need fine-grained control over the task runtime configuration.
    #[cfg(feature = "protocol-2025-11-25")]
    pub fn with_task_runtime(mut self, runtime: Arc<crate::task::runtime::TaskRuntime>) -> Self {
        self.task_runtime = Some(runtime);
        self
    }

    /// Sets the recovery timeout for stuck tasks (in milliseconds).
    ///
    /// On server startup, tasks in non-terminal states older than this timeout
    /// will be marked as `Failed`. Default: 300,000 ms (5 minutes).
    #[cfg(feature = "protocol-2025-11-25")]
    pub fn task_recovery_timeout_ms(mut self, timeout_ms: u64) -> Self {
        self.task_recovery_timeout_ms = timeout_ms;
        self
    }

    /// Sets HTTP bind address (requires "http" feature).
    #[cfg(feature = "http")]
    pub fn bind_address(mut self, addr: SocketAddr) -> Self {
        self.bind_address = addr;
        self
    }

    #[cfg(feature = "protocol-2025-11-25")]
    /// Serves on a socket the caller has already bound, instead of
    /// binding `bind_address`. Sets `bind_address` to its local address. To
    /// start on a free port, bind `127.0.0.1:0` and pass that listener here;
    /// the port is never released, so nothing else can take it.
    #[cfg(feature = "http")]
    pub fn listener(mut self, listener: std::net::TcpListener) -> Self {
        let listener = turul_http_mcp_server::PreboundListener::new(listener);
        if let Some(addr) = listener.local_addr() {
            self.bind_address = addr;
        }
        self.listener = Some(listener);
        self
    }

    /// Sets MCP endpoint path (requires "http" feature).
    #[cfg(feature = "http")]
    pub fn mcp_path(mut self, path: impl Into<String>) -> Self {
        self.mcp_path = path.into();
        self
    }

    /// Enables or disables CORS (requires "http" feature).
    #[cfg(feature = "http")]
    pub fn cors(mut self, enable: bool) -> Self {
        self.enable_cors = enable;
        self
    }

    /// Enables or disables SSE (requires "sse" feature).
    #[cfg(feature = "http")]
    pub fn sse(mut self, enable: bool) -> Self {
        self.enable_sse = enable;
        self
    }

    /// Allows or disallows ping requests without Mcp-Session-Id header (requires "http" feature).
    ///
    /// Default: `true` (sessionless pings allowed per MCP spec).
    /// Set to `false` for hardened deployments requiring session for all methods.
    #[cfg(feature = "http")]
    pub fn allow_unauthenticated_ping(mut self, allow: bool) -> Self {
        self.allow_unauthenticated_ping = Some(allow);
        self
    }

    /// Sets the Origin-header validation policy (DNS-rebinding protection;
    /// requires "http" feature).
    ///
    /// Default: `OriginPolicy::SameOriginOrLoopback` — requests with a
    /// present-and-invalid `Origin` header are rejected with HTTP 403.
    #[cfg(feature = "http")]
    pub fn origin_policy(mut self, policy: turul_http_mcp_server::OriginPolicy) -> Self {
        self.origin_policy = Some(policy);
        self
    }

    /// Auto-generates security configuration based on registered resources.
    fn build_resource_security(&self) -> crate::security::SecurityMiddleware {
        use crate::security::{AccessLevel, ResourceAccessControl, SecurityMiddleware};
        use regex::Regex;

        let mut allowed_patterns = Vec::new();

        // Extract patterns from static resources
        for uri in self.resources.keys() {
            // Generate regex pattern for this URI's base path
            if let Some(base_pattern) = Self::uri_to_base_pattern(uri) {
                allowed_patterns.push(base_pattern);
            }
        }

        // Extract patterns from template resources
        for (template, _) in &self.template_resources {
            if let Some(pattern) = Self::template_to_regex_pattern(template.pattern()) {
                allowed_patterns.push(pattern);
            }
        }

        // The allowed-MIME-type list is deliberately not derived from URI file
        // extensions: `resources/read` validates the mimeType the SERVER
        // declared at registration, so a derived list would refuse (-32602) a
        // resource registered as `test://static-binary` + `image/png` unless
        // some *other* resource's URI happened to end in `.png`, making
        // readability depend on unrelated URIs.
        //
        // There is no security value in validating a MIME type we authored:
        // anyone who can control the declaration also controls the content. The
        // checks that DO carry value — URI allow/block patterns, traversal
        // blocking, size limits — are applied below.
        let allowed_mime_types: Option<Vec<String>> = None;

        // Convert pattern strings to Regex objects
        let regex_patterns: Vec<Regex> = allowed_patterns
            .into_iter()
            .filter_map(|pattern| Regex::new(&pattern).ok())
            .collect();

        tracing::debug!(
            "Auto-generated resource security: {} patterns, no MIME restriction",
            regex_patterns.len()
        );

        SecurityMiddleware::new().with_resource_access_control(ResourceAccessControl {
            access_level: AccessLevel::Public, // Allow access without session for auto-detected resources
            allowed_patterns: regex_patterns,
            blocked_patterns: vec![
                Regex::new(r"\.\.").unwrap(),  // Still prevent directory traversal
                Regex::new(r"/etc/").unwrap(), // Block system directories
                Regex::new(r"/proc/").unwrap(),
            ],
            max_size: Some(50 * 1024 * 1024), // 50MB limit for auto-detected resources
            allowed_mime_types,
        })
    }

    /// Converts URI to base regex pattern that allows files in the same directory.
    fn uri_to_base_pattern(uri: &str) -> Option<String> {
        if let Some(last_slash) = uri.rfind('/') {
            let base_path = &uri[..last_slash];
            Some(format!("^{}/[^/]+$", regex::escape(base_path)))
        } else {
            None
        }
    }

    /// Converts URI template to regex pattern.
    fn template_to_regex_pattern(template: &str) -> Option<String> {
        use regex::Regex;

        // Create a regex to find template variables in the original template
        let template_var_regex = Regex::new(r"\{[^}]+\}").ok()?;

        let mut result = String::new();
        let mut last_end = 0;

        // Process each template variable
        for mat in template_var_regex.find_iter(template) {
            // Add the escaped literal part before this match
            result.push_str(&regex::escape(&template[last_end..mat.start()]));

            // Add the regex pattern for the template variable. A reserved
            // expansion `{+var}` (RFC 6570) may span path segments and carry
            // percent-encoding; the blocklist still applies to the whole URI.
            if mat.as_str().starts_with("{+") {
                result.push_str("[a-zA-Z0-9_.~%/-]+");
            } else {
                // One raw segment of unreserved characters or percent-encoded
                // octets (RFC 6570: `id%23x`, `a%2Fb`). Decoded dot segments
                // are refused at extraction.
                result.push_str("(?:[a-zA-Z0-9_.~-]|%[0-9A-Fa-f]{2})+");
            }

            last_end = mat.end();
        }

        // Add any remaining literal part
        result.push_str(&regex::escape(&template[last_end..]));

        Some(format!("^{}$", result))
    }

    /// Refuses a tool class that no tool can have, and a class for a tool that does not exist.
    #[cfg(feature = "protocol-2026-07-28")]
    fn check_classes(&self) -> Result<()> {
        use crate::TaskClass;
        let classes = self
            .classes
            .tools
            .values()
            .chain(std::iter::once(&self.classes.default_tool));
        for class in classes {
            if !matches!(class, TaskClass::User | TaskClass::Cpu) {
                return Err(McpError::configuration(&format!(
                    "a tool is User or Cpu, not {class:?}"
                )));
            }
        }
        if let Some(name) = self
            .classes
            .tools
            .keys()
            .find(|name| !self.tools.contains_key(*name))
        {
            return Err(McpError::configuration(&format!(
                "tool_class names {name:?}, which no registered tool is called"
            )));
        }
        Ok(())
    }

    /// Builds the MCP server.
    ///
    /// # Errors
    ///
    /// Returns `McpError::ConfigurationError` when the server name or version is
    /// empty, when registration collected validation errors (for example a
    /// malformed resource URI), when a tool declares `taskSupport=required`
    /// and no task runtime is configured (2025-11-25 lane), when a tool's
    /// `inputSchema` is invalid (2026-07-28 lane), or when the Server Card
    /// contradicts the server's own `server/discover` data.
    pub fn build(mut self) -> Result<McpServer> {
        #[cfg(feature = "protocol-2026-07-28")]
        self.check_classes()?;
        // Validate configuration
        if self.name.is_empty() {
            return Err(McpError::configuration("Server name cannot be empty"));
        }
        if self.version.is_empty() {
            return Err(McpError::configuration("Server version cannot be empty"));
        }

        // Check for validation errors collected during registration
        if !self.validation_errors.is_empty() {
            return Err(McpError::configuration(&format!(
                "Resource validation errors:\n{}",
                self.validation_errors.join("\n")
            )));
        }

        // No coherence guard needed: Dynamic mode uses InMemory storage by default
        // when no explicit server_state_storage is provided.

        // Coherence guard: reject taskSupport=required without task runtime
        #[cfg(feature = "protocol-2025-11-25")]
        if self.task_runtime.is_none() {
            for (name, tool) in &self.tools {
                let descriptor = tool_to_descriptor(tool.as_ref());
                if let Some(ref exec) = descriptor.execution
                    && exec.task_support == Some(turul_mcp_protocol::tools::TaskSupport::Required)
                {
                    return Err(McpError::configuration(&format!(
                        "Tool '{}' has taskSupport=required but no task runtime is configured. \
                         Use .with_task_storage() or .with_task_runtime() on the builder.",
                        name
                    )));
                }
            }
        }

        // A server MUST NOT advertise an invalid tool inputSchema: validate
        // every registered tool's inputSchema against the JSON Schema 2020-12
        // dialect/bounds before it can reach `tools/list`.
        #[cfg(feature = "protocol-2026-07-28")]
        for (name, tool) in &self.tools {
            let descriptor = crate::tool::tool_to_descriptor(tool.as_ref());
            let schema_value = serde_json::to_value(&descriptor.input_schema)
                .map_err(|e| McpError::configuration(&e.to_string()))?;
            if let Err(e) = turul_mcp_schema_validation::validate_tool_input_schema(&schema_value) {
                return Err(McpError::configuration(&format!(
                    "Tool '{name}' advertises an invalid inputSchema: {e}"
                )));
            }
        }

        // Auto-register resource handlers if resources were registered
        // This eliminates the need for manual .with_resources() calls
        let has_resources = !self.resources.is_empty() || !self.template_resources.is_empty();
        if has_resources {
            // Automatically configure resource handlers - this will replace the empty defaults
            self = self.with_resources();
        }

        // Auto-detect and configure server capabilities based on registered components
        let has_tools = !self.tools.is_empty();
        let has_prompts = !self.prompts.is_empty();
        #[cfg(feature = "protocol-2025-11-25")]
        let has_roots = !self.roots.is_empty();
        #[cfg(feature = "protocol-2025-11-25")]
        let has_elicitations = !self.elicitations.is_empty();
        let has_completions = !self.completions.is_empty();
        #[cfg(feature = "protocol-2025-11-25")]
        {
            let has_samplings = !self.sampling.is_empty();
            tracing::debug!("🔧 Has sampling configured: {}", has_samplings);
        }

        // Tools capabilities — listChanged depends on ToolChangeMode
        if has_tools {
            let list_changed = match self.tool_change_mode {
                crate::ToolChangeMode::Static => false,
                #[cfg(feature = "dynamic-tools")]
                crate::ToolChangeMode::Dynamic => true,
            };
            self.capabilities.tools = Some(ToolsCapabilities {
                list_changed: Some(list_changed),
            });
        }

        // Prompts capabilities - support notifications only when dynamic change sources are wired
        // Note: In current static framework, prompt set is fixed at build time and doesn't change
        // list_changed should only be true when dynamic change sources are wired, such as:
        // - Hot-reload configuration systems
        // - Admin APIs for runtime prompt registration
        // - Plugin systems with dynamic prompt loading
        if has_prompts {
            self.capabilities.prompts = Some(PromptsCapabilities {
                // Static framework: no dynamic change sources = no list changes
                list_changed: Some(false),
            });
        }

        // Resources capabilities - support notifications only when dynamic change sources are wired
        // Note: In current static framework, resource set is fixed at build time and doesn't change
        // list_changed should only be true when dynamic change sources are wired, such as:
        // - Hot-reload configuration systems
        // - Admin APIs for runtime resource registration
        // - File system watchers that update resource availability
        if has_resources {
            // 2026: per-URI `resources/updated` subscriptions are served by the
            // transport's `subscriptions/listen` stream — the capability is real.
            // 2025: the `resources/subscribe` RPC has no handler here.
            #[cfg(feature = "protocol-2026-07-28")]
            let supports_subscribe = self.resource_subscriptions;
            #[cfg(feature = "protocol-2025-11-25")]
            let supports_subscribe = false;
            self.capabilities.resources = Some(ResourcesCapabilities {
                subscribe: Some(supports_subscribe),
                // Static framework: no dynamic change sources = no list changes
                list_changed: Some(false),
            });
        }

        // Elicitation is a client-side capability per MCP 2025-11-25.
        // The server doesn't advertise elicitation support; it requests it from the client.
        #[cfg(feature = "protocol-2025-11-25")]
        let _ = has_elicitations; // suppress unused warning

        // Completion capabilities - enable if completion handlers are registered
        if has_completions {
            self.capabilities.completions = Some(CompletionsCapabilities::default());
        }

        // Logging is advertised unconditionally because it is unconditionally
        // served on both lanes, and neither route depends on the `loggers` map:
        // on 2025-11-25 `logging/setLevel` stores the threshold on the session
        // (`LoggingHandler` never reads `loggers`), and on 2026-07-28, which
        // removed that method, the threshold arrives per request in `_meta`.
        // `SessionContext::notify_log` is available to any tool on either lane.
        // A server that registers no `McpLogger` still honours both, so
        // advertising it is truthful — `logging_capability_is_truthful.rs` and
        // `log_gating_2026.rs` drive the whole path against exactly such a
        // server on each lane.
        #[allow(deprecated)] // SEP-2577 migration window
        {
            self.capabilities.logging = Some(LoggingCapabilities::default());
        }

        // Tasks capabilities — auto-configure when task runtime is set
        #[cfg(feature = "protocol-2025-11-25")]
        let has_tasks = self.task_runtime.is_some();
        #[cfg(feature = "protocol-2025-11-25")]
        if has_tasks {
            use turul_mcp_protocol::initialize::*;

            // Advertise full task support: list, cancel, and task-augmented tools/call
            self.capabilities.tasks = Some(TasksCapabilities {
                list: Some(TasksListCapabilities::default()),
                cancel: Some(TasksCancelCapabilities::default()),
                requests: Some(TasksRequestCapabilities {
                    tools: Some(TasksToolCapabilities {
                        call: Some(TasksToolCallCapabilities::default()),
                        extra: Default::default(),
                    }),
                    extra: Default::default(),
                }),
                extra: Default::default(),
            });
        }

        tracing::debug!("🔧 Auto-configured server capabilities:");
        tracing::debug!("   - Tools: {}", has_tools);
        tracing::debug!("   - Resources: {}", has_resources);
        tracing::debug!("   - Prompts: {}", has_prompts);
        #[cfg(feature = "protocol-2025-11-25")]
        tracing::debug!("   - Roots: {}", has_roots);
        #[cfg(feature = "protocol-2025-11-25")]
        tracing::debug!("   - Elicitation: {}", has_elicitations);
        tracing::debug!("   - Completions: {}", has_completions);
        #[cfg(feature = "protocol-2025-11-25")]
        tracing::debug!("   - Tasks: {}", has_tasks);
        tracing::debug!("   - Logging: enabled");

        // Create implementation info
        let mut implementation = Implementation::new(&self.name, &self.version);
        if let Some(title) = self.title {
            implementation = implementation.with_title(title);
        }
        if let Some(description) = self.description {
            implementation = implementation.with_description(description);
        }
        if let Some(website_url) = self.website_url {
            implementation = implementation.with_website_url(website_url);
        }
        if let Some(icons) = self.icons {
            implementation = implementation.with_icons(icons);
        }

        #[cfg(feature = "ext-server-card")]
        if let Some(card) = self.server_card.take() {
            let document = crate::ext_server_card::reconcile(
                card,
                &implementation,
                &crate::server::discover_supported_versions(),
            )
            .map_err(|e| McpError::configuration(&e))?;
            let path = format!(
                "{}{}",
                self.mcp_path,
                turul_mcp_ext_server_card::v1::PATH_SUFFIX
            );
            Arc::get_mut(&mut self.route_registry)
                .expect("route registry is unshared until build")
                .add_route(
                    &path,
                    Arc::new(crate::ext_server_card::ServerCardRoute { document }),
                );
        }

        // Add RootsHandler if roots were configured. 2025 lane only: on 2026
        // the server REQUESTS roots from the client via MRTR; it never hosts
        // an inbound roots/list.
        #[allow(unused_mut)]
        let mut handlers = self.handlers;
        #[cfg(feature = "protocol-2025-11-25")]
        if !self.roots.is_empty() {
            let mut roots_handler = RootsHandler::new();
            for root in self.roots {
                roots_handler = roots_handler.add_root(root);
            }
            handlers.insert("roots/list".to_string(), Arc::new(roots_handler));
        }

        // Route completion/complete through the registered providers.
        if !self.completions.is_empty() {
            handlers.insert(
                "completion/complete".to_string(),
                Arc::new(CompletionHandler::new().with_providers(self.completions.clone())),
            );
        }

        // Add PromptsHandlers if prompts were configured
        if !self.prompts.is_empty() {
            let mut prompts_list_handler = PromptsListHandler::new();
            let mut prompts_get_handler = PromptsGetHandler::new();

            for prompt in self.prompts.values() {
                prompts_list_handler = prompts_list_handler.add_prompt_arc(prompt.clone());
                prompts_get_handler = prompts_get_handler.add_prompt_arc(prompt.clone());
            }

            handlers.insert("prompts/list".to_string(), Arc::new(prompts_list_handler));
            handlers.insert("prompts/get".to_string(), Arc::new(prompts_get_handler));
        }

        // Replace the empty default with the configured templates.
        if !self.template_resources.is_empty() {
            let resource_templates_handler =
                ResourceTemplatesHandler::new().with_templates(self.template_resources.clone());
            handlers.insert(
                "resources/templates/list".to_string(),
                Arc::new(resource_templates_handler),
            );
        }

        // Add ProvidedSamplingHandler if sampling providers were configured
        // This replaces the default SamplingHandler with one that actually calls
        // the registered providers' validate_request() and sample() methods
        #[cfg(feature = "protocol-2025-11-25")]
        if !self.sampling.is_empty() {
            handlers.insert(
                "sampling/createMessage".to_string(),
                Arc::new(ProvidedSamplingHandler::new(self.sampling)),
            );
        }

        // Add task handlers if task runtime is configured
        #[cfg(feature = "protocol-2025-11-25")]
        if let Some(ref runtime) = self.task_runtime {
            handlers.insert(
                "tasks/get".to_string(),
                Arc::new(crate::task::handlers::TasksGetHandler::new(Arc::clone(
                    runtime,
                ))),
            );
            handlers.insert(
                "tasks/list".to_string(),
                Arc::new(crate::task::handlers::TasksListHandler::new(Arc::clone(
                    runtime,
                ))),
            );
            handlers.insert(
                "tasks/cancel".to_string(),
                Arc::new(crate::task::handlers::TasksCancelHandler::new(Arc::clone(
                    runtime,
                ))),
            );
            handlers.insert(
                "tasks/result".to_string(),
                Arc::new(crate::task::handlers::TasksResultHandler::new(Arc::clone(
                    runtime,
                ))),
            );
        }

        // Compute tool fingerprint only for dynamic modes (listChanged=true)
        // Static mode: no fingerprint check, no change detection
        let tool_fingerprint = match self.tool_change_mode {
            crate::ToolChangeMode::Static => String::new(),
            #[cfg(feature = "dynamic-tools")]
            _ => crate::tool::compute_tool_fingerprint(&self.tools),
        };

        // Tasks extension (SEP-2663): advertise + register handlers only when
        // a store is configured (capability truthfulness, same rule as 2025).
        #[cfg(feature = "ext-tasks")]
        let ext_tasks_runtime = match self.ext_task_store {
            Some(store) => {
                let runtime = Arc::new(crate::ext_tasks::ExtTasksRuntime::new(store));
                handlers.insert(
                    "tasks/get".to_string(),
                    Arc::new(crate::ext_tasks::ExtTasksGetHandler::new(Arc::clone(
                        &runtime,
                    ))),
                );
                handlers.insert(
                    "tasks/update".to_string(),
                    Arc::new(crate::ext_tasks::ExtTasksUpdateHandler::new(Arc::clone(
                        &runtime,
                    ))),
                );
                handlers.insert(
                    "tasks/cancel".to_string(),
                    Arc::new(crate::ext_tasks::ExtTasksCancelHandler::new(Arc::clone(
                        &runtime,
                    ))),
                );

                // ONE configuration point: this also tells a backend that can expire items
                // itself (DynamoDB's `ttlEpoch`) what the policy is, so native expiry and the
                // sweep agree instead of needing to be configured separately.
                if let Some((policy, _)) = &self.ext_task_retention {
                    runtime.store().configure_retention(policy);
                }
                self.capabilities
                    .extensions
                    .get_or_insert_with(std::collections::HashMap::new)
                    .insert(
                        turul_mcp_ext_tasks::EXTENSION_IDENTIFIER.to_string(),
                        turul_mcp_ext_tasks::capability(),
                    );
                Some(runtime)
            }
            None => None,
        };

        #[cfg(feature = "protocol-2026-07-28")]
        if self.session_storage.is_some() {
            tracing::warn!(
                "session storage is configured, but the 2026-07-28 server is stateless \
                 and does not use it"
            );
        }

        // Create server
        let server = McpServer::new(
            implementation,
            self.capabilities,
            self.tools,
            handlers,
            self.instructions,
            self.session_timeout_minutes,
            self.session_cleanup_interval_seconds,
            self.session_storage,
            #[cfg(feature = "protocol-2025-11-25")]
            self.task_runtime,
            #[cfg(feature = "ext-tasks")]
            ext_tasks_runtime,
            #[cfg(feature = "ext-tasks")]
            self.ext_task_retention,
            #[cfg(feature = "ext-tasks")]
            Arc::new(self.ext_task_tools),
            self.strict_lifecycle,
            self.middleware_stack,
            self.route_registry,
            tool_fingerprint,
            #[cfg(feature = "dynamic-tools")]
            !matches!(self.tool_change_mode, crate::ToolChangeMode::Static),
            #[cfg(feature = "dynamic-tools")]
            self.server_state_storage,
            #[cfg(feature = "http")]
            self.bind_address,
            #[cfg(feature = "http")]
            #[cfg(feature = "protocol-2025-11-25")]
            self.listener,
            #[cfg(feature = "http")]
            self.mcp_path,
            #[cfg(feature = "http")]
            self.enable_cors,
            #[cfg(feature = "http")]
            self.enable_sse,
            #[cfg(feature = "http")]
            self.allow_unauthenticated_ping,
            #[cfg(feature = "http")]
            self.origin_policy,
        );
        #[cfg(feature = "protocol-2026-07-28")]
        let server = server
            .with_shutdown_grace(self.shutdown_grace)
            .with_classes(self.classes);
        Ok(server)
    }
}

impl Default for McpServerBuilder {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{McpTool, SessionContext};
    use async_trait::async_trait;
    use serde_json::Value;
    use std::collections::HashMap;
    use turul_mcp_builders::prelude::*; // HasBaseMetadata, HasDescription, etc.
    use turul_mcp_protocol::tools::ToolAnnotations;
    use turul_mcp_protocol::{CallToolResult, ToolSchema};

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

    // Implement fine-grained traits
    impl HasBaseMetadata for TestTool {
        fn name(&self) -> &str {
            "test"
        }
        fn title(&self) -> Option<&str> {
            None
        }
    }

    impl HasDescription for TestTool {
        fn description(&self) -> Option<&str> {
            Some("Test tool")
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
        fn annotations(&self) -> Option<&ToolAnnotations> {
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
            _session: Option<SessionContext>,
        ) -> crate::McpResult<CallToolResult> {
            Ok(CallToolResult::success(vec![
                turul_mcp_protocol::ToolResult::text("test"),
            ]))
        }
    }

    /// Tools §Tool Names SHOULDs: 1–128 chars, A-Z a-z 0-9 _ - . only.
    #[test]
    fn tool_name_violations_are_detected() {
        assert!(McpServerBuilder::tool_name_violation("calc_v2.add-1").is_none());
        assert!(McpServerBuilder::tool_name_violation("my tool").is_some());
        assert!(McpServerBuilder::tool_name_violation("a,b").is_some());
        assert!(McpServerBuilder::tool_name_violation("").is_some());
        assert!(McpServerBuilder::tool_name_violation(&"x".repeat(129)).is_some());
    }

    #[test]
    fn test_builder_defaults() {
        let builder = McpServerBuilder::new();
        assert_eq!(builder.name, "turul-mcp-server");
        assert_eq!(builder.version, "1.0.0");
        assert!(builder.title.is_none());
        assert!(builder.instructions.is_none());
        assert!(builder.tools.is_empty());
        #[cfg(feature = "protocol-2025-11-25")]
        {
            assert_eq!(builder.handlers.len(), 22); // spec names + camelCase aliases
            assert!(builder.handlers.contains_key("ping"));
            assert!(builder.handlers.contains_key("notifications/message"));
            assert!(builder.handlers.contains_key("notifications/progress"));
        }
        #[cfg(feature = "protocol-2026-07-28")]
        {
            // The stateless core has no ping, logging/setLevel, sampling or
            // elicitation handler, and no inbound roots surface (roots/list +
            // its notifications — roots is requested via MRTR on 2026, never
            // hosted). It also omits `notifications/message` and
            // `notifications/progress`: the 2026-07-28 `ClientNotification`
            // union has no `ProgressNotification` member, and
            // `notifications/message` was never a member on any pin — 13
            // handlers, not 22.
            assert_eq!(builder.handlers.len(), 13);
            assert!(!builder.handlers.contains_key("ping"));
            assert!(!builder.handlers.contains_key("roots/list"));
            assert!(!builder.handlers.contains_key("notifications/message"));
            assert!(!builder.handlers.contains_key("notifications/progress"));
            assert!(
                !builder
                    .handlers
                    .contains_key("notifications/roots/list_changed")
            );
        }
    }

    #[test]
    fn test_builder_configuration() {
        let builder = McpServerBuilder::new()
            .name("test-server")
            .version("2.0.0")
            .title("Test Server")
            .instructions("This is a test server");

        assert_eq!(builder.name, "test-server");
        assert_eq!(builder.version, "2.0.0");
        assert_eq!(builder.title, Some("Test Server".to_string()));
        assert_eq!(
            builder.instructions,
            Some("This is a test server".to_string())
        );
    }

    #[test]
    fn test_builder_build() {
        let server = McpServerBuilder::new()
            .name("test-server")
            .version("1.0.0")
            .tool(TestTool::new())
            .build()
            .unwrap();

        assert_eq!(server.implementation.name, "test-server");
        assert_eq!(server.implementation.version, "1.0.0");
    }

    #[test]
    fn test_builder_validation() {
        let result = McpServerBuilder::new().name("").build();

        assert!(result.is_err());
        assert!(matches!(
            result.unwrap_err(),
            McpError::ConfigurationError(_)
        ));
    }

    // Test resources for auto-detection testing
    use turul_mcp_protocol::resources::ResourceContent;
    // Resource traits now in builders crate (already imported via prelude above)

    struct StaticTestResource;

    impl HasResourceMetadata for StaticTestResource {
        fn name(&self) -> &str {
            "static_test"
        }
    }

    impl HasResourceDescription for StaticTestResource {
        fn description(&self) -> Option<&str> {
            Some("Static test resource")
        }
    }

    impl HasResourceUri for StaticTestResource {
        fn uri(&self) -> &str {
            "file:///test.txt"
        }
    }

    impl HasResourceMimeType for StaticTestResource {
        fn mime_type(&self) -> Option<&str> {
            Some("text/plain")
        }
    }

    impl HasResourceSize for StaticTestResource {
        fn size(&self) -> Option<u64> {
            None
        }
    }

    impl HasResourceAnnotations for StaticTestResource {
        fn annotations(&self) -> Option<&turul_mcp_protocol::meta::Annotations> {
            None
        }
    }

    impl HasResourceMeta for StaticTestResource {
        fn resource_meta(&self) -> Option<&HashMap<String, Value>> {
            None
        }
    }

    impl HasIcons for StaticTestResource {}

    #[async_trait]
    impl crate::McpResource for StaticTestResource {
        async fn read(
            &self,
            _params: Option<Value>,
            _session: Option<&crate::SessionContext>,
        ) -> crate::McpResult<Vec<ResourceContent>> {
            Ok(vec![ResourceContent::text(
                "file:///test.txt",
                "test content",
            )])
        }
    }

    struct TemplateTestResource;

    impl HasResourceMetadata for TemplateTestResource {
        fn name(&self) -> &str {
            "template_test"
        }
    }

    impl HasResourceDescription for TemplateTestResource {
        fn description(&self) -> Option<&str> {
            Some("Template test resource")
        }
    }

    impl HasResourceUri for TemplateTestResource {
        fn uri(&self) -> &str {
            "template://data/{id}.json"
        }
    }

    impl HasResourceMimeType for TemplateTestResource {
        fn mime_type(&self) -> Option<&str> {
            Some("application/json")
        }
    }

    impl HasResourceSize for TemplateTestResource {
        fn size(&self) -> Option<u64> {
            None
        }
    }

    impl HasResourceAnnotations for TemplateTestResource {
        fn annotations(&self) -> Option<&turul_mcp_protocol::meta::Annotations> {
            None
        }
    }

    impl HasResourceMeta for TemplateTestResource {
        fn resource_meta(&self) -> Option<&HashMap<String, Value>> {
            None
        }
    }

    impl HasIcons for TemplateTestResource {}

    #[async_trait]
    impl crate::McpResource for TemplateTestResource {
        async fn read(
            &self,
            _params: Option<Value>,
            _session: Option<&crate::SessionContext>,
        ) -> crate::McpResult<Vec<ResourceContent>> {
            Ok(vec![ResourceContent::text(
                "template://data/123.json",
                "test content",
            )])
        }
    }

    #[test]
    fn test_is_template_uri() {
        let builder = McpServerBuilder::new();

        // Test static URIs
        assert!(!builder.is_template_uri("file:///test.txt"));
        assert!(!builder.is_template_uri("http://example.com/api"));
        assert!(!builder.is_template_uri("memory://cache"));

        // Test template URIs
        assert!(builder.is_template_uri("file:///data/{id}.json"));
        assert!(builder.is_template_uri("template://users/{user_id}"));
        assert!(builder.is_template_uri("api://v1/{resource}/{id}"));

        // Test edge cases
        assert!(!builder.is_template_uri("file:///no-braces.txt"));
        assert!(!builder.is_template_uri("file:///missing-close.txt{"));
        assert!(!builder.is_template_uri("file:///missing-open.txt}"));
        assert!(builder.is_template_uri("file:///multiple/{id}/{type}.json"));
    }

    #[test]
    fn test_auto_detection_static_resource() {
        let builder = McpServerBuilder::new()
            .name("test-server")
            .resource(StaticTestResource);

        // Verify static resource was added to resources collection
        assert_eq!(builder.resources.len(), 1);
        assert!(builder.resources.contains_key("file:///test.txt"));
        assert_eq!(builder.template_resources.len(), 0);
        assert_eq!(builder.validation_errors.len(), 0);
    }

    #[test]
    fn test_auto_detection_template_resource() {
        let builder = McpServerBuilder::new()
            .name("test-server")
            .resource(TemplateTestResource);

        // Verify template resource was added to template_resources collection
        assert_eq!(builder.resources.len(), 0);
        assert_eq!(builder.template_resources.len(), 1);
        assert_eq!(builder.validation_errors.len(), 0);

        // Verify the template pattern is correct
        let (template, _) = &builder.template_resources[0];
        assert_eq!(template.pattern(), "template://data/{id}.json");
    }

    #[test]
    fn test_auto_detection_mixed_resources() {
        let builder = McpServerBuilder::new()
            .name("test-server")
            .resource(StaticTestResource)
            .resource(TemplateTestResource);

        // Verify both resources were categorized correctly
        assert_eq!(builder.resources.len(), 1);
        assert!(builder.resources.contains_key("file:///test.txt"));
        assert_eq!(builder.template_resources.len(), 1);

        let (template, _) = &builder.template_resources[0];
        assert_eq!(template.pattern(), "template://data/{id}.json");
    }

    #[test]
    fn test_template_resource_explicit_still_works() {
        let template = crate::uri_template::UriTemplate::new("template://explicit/{id}")
            .expect("Failed to create template");

        let builder = McpServerBuilder::new()
            .name("test-server")
            .template_resource(template, TemplateTestResource);

        // Verify explicit template_resource still works
        assert_eq!(builder.resources.len(), 0);
        assert_eq!(builder.template_resources.len(), 1);

        let (template, _) = &builder.template_resources[0];
        assert_eq!(template.pattern(), "template://explicit/{id}");
    }

    #[test]
    fn test_invalid_template_uri_error_handling() {
        struct InvalidTemplateResource;

        impl HasResourceMetadata for InvalidTemplateResource {
            fn name(&self) -> &str {
                "invalid_template"
            }
        }

        impl HasResourceDescription for InvalidTemplateResource {
            fn description(&self) -> Option<&str> {
                Some("Invalid template resource")
            }
        }

        impl HasResourceUri for InvalidTemplateResource {
            fn uri(&self) -> &str {
                "not-a-valid-uri-{id}"
            } // Invalid base URI without scheme
        }

        impl HasResourceMimeType for InvalidTemplateResource {
            fn mime_type(&self) -> Option<&str> {
                None
            }
        }

        impl HasResourceSize for InvalidTemplateResource {
            fn size(&self) -> Option<u64> {
                None
            }
        }

        impl HasResourceAnnotations for InvalidTemplateResource {
            fn annotations(&self) -> Option<&turul_mcp_protocol::meta::Annotations> {
                None
            }
        }

        impl HasResourceMeta for InvalidTemplateResource {
            fn resource_meta(&self) -> Option<&HashMap<String, Value>> {
                None
            }
        }

        impl HasIcons for InvalidTemplateResource {}

        #[async_trait]
        impl crate::McpResource for InvalidTemplateResource {
            async fn read(
                &self,
                _params: Option<Value>,
                _session: Option<&crate::SessionContext>,
            ) -> crate::McpResult<Vec<ResourceContent>> {
                Ok(vec![])
            }
        }

        let builder = McpServerBuilder::new()
            .name("test-server")
            .resource(InvalidTemplateResource);

        // The URI "not-a-valid-uri-{id}" has braces but lacks a scheme
        // So it will be detected as a template but fail validation during template creation
        assert!(!builder.validation_errors.is_empty());
        assert!(builder.validation_errors[0].contains("URI must be absolute with scheme"));

        // Resource is still added to template collection but validation error is captured
        // The error will be reported during build() to prevent invalid servers
        assert_eq!(builder.resources.len(), 0);
        assert_eq!(builder.template_resources.len(), 1);
    }

    #[test]
    fn test_automatic_resource_handler_registration() {
        // Test that resources automatically register handlers without needing .with_resources()
        let server_result = McpServerBuilder::new()
            .name("auto-resources-server")
            .resource(StaticTestResource)
            .resource(TemplateTestResource)
            .build();

        // Server should build successfully with automatic resource handler registration
        assert!(server_result.is_ok());
    }

    #[test]
    fn test_no_resources_builds_successfully() {
        // Test that servers without resources build successfully
        let server_result = McpServerBuilder::new().name("no-resources-server").build();

        assert!(server_result.is_ok());
    }

    #[test]
    fn test_explicit_with_resources_still_works() {
        // Test that explicit .with_resources() still works (no double registration)
        let server_result = McpServerBuilder::new()
            .name("explicit-resources-server")
            .resource(StaticTestResource)
            .with_resources() // Explicit call should not cause issues
            .build();

        // Should build successfully even with explicit .with_resources() call
        assert!(server_result.is_ok());
    }

    // Function resource constructor for testing resource_fn method
    fn create_static_test_resource() -> StaticTestResource {
        StaticTestResource
    }

    fn create_template_test_resource() -> TemplateTestResource {
        TemplateTestResource
    }

    #[test]
    fn test_resource_fn_static_resource() {
        // Test resource_fn with static resource (no template variables)
        let builder = McpServerBuilder::new()
            .name("resource-fn-static-server")
            .resource_fn(create_static_test_resource);

        // Verify static resource was registered correctly via resource_fn
        assert_eq!(builder.resources.len(), 1);
        assert!(builder.resources.contains_key("file:///test.txt"));
        assert_eq!(builder.template_resources.len(), 0);
        assert_eq!(builder.validation_errors.len(), 0);
    }

    #[test]
    fn test_resource_fn_template_resource() {
        // Test resource_fn with template resource (has template variables)
        let builder = McpServerBuilder::new()
            .name("resource-fn-template-server")
            .resource_fn(create_template_test_resource);

        // Verify template resource was auto-detected and registered correctly via resource_fn
        assert_eq!(builder.resources.len(), 0);
        assert_eq!(builder.template_resources.len(), 1);
        assert_eq!(builder.validation_errors.len(), 0);

        // Verify the template pattern is correct
        let (template, _) = &builder.template_resources[0];
        assert_eq!(template.pattern(), "template://data/{id}.json");
    }

    #[test]
    fn test_resource_fn_mixed_with_direct_registration() {
        // Test that resource_fn works alongside direct .resource() calls
        let builder = McpServerBuilder::new()
            .name("mixed-registration-server")
            .resource(StaticTestResource) // Direct registration
            .resource_fn(create_template_test_resource); // Function registration

        // Verify both registration methods work together
        assert_eq!(builder.resources.len(), 1);
        assert!(builder.resources.contains_key("file:///test.txt"));
        assert_eq!(builder.template_resources.len(), 1);

        let (template, _) = &builder.template_resources[0];
        assert_eq!(template.pattern(), "template://data/{id}.json");
    }

    #[test]
    fn test_resource_fn_multiple_resources() {
        // Test registering multiple resources via resource_fn
        let builder = McpServerBuilder::new()
            .name("multi-resource-fn-server")
            .resource_fn(create_static_test_resource)
            .resource_fn(create_template_test_resource);

        // Verify both resources were registered correctly
        assert_eq!(builder.resources.len(), 1);
        assert!(builder.resources.contains_key("file:///test.txt"));
        assert_eq!(builder.template_resources.len(), 1);

        let (template, _) = &builder.template_resources[0];
        assert_eq!(template.pattern(), "template://data/{id}.json");
    }

    #[test]
    fn test_resource_fn_builds_successfully() {
        // Test that server builds successfully with resource_fn registrations
        let server_result = McpServerBuilder::new()
            .name("resource-fn-build-server")
            .resource_fn(create_static_test_resource)
            .resource_fn(create_template_test_resource)
            .build();

        // Server should build successfully with automatic resource handler registration
        assert!(server_result.is_ok());

        let server = server_result.unwrap();
        assert_eq!(server.implementation.name, "resource-fn-build-server");

        // Verify capabilities were auto-configured for resources
        assert!(server.capabilities.resources.is_some());
        let resources_caps = server.capabilities.resources.as_ref().unwrap();
        assert_eq!(resources_caps.list_changed, Some(false)); // Static framework
    }

    /// Coherence guard: taskSupport=required without task runtime must fail at build().
    #[cfg(feature = "protocol-2025-11-25")]
    #[test]
    fn test_coherence_guard_rejects_required_without_runtime() {
        use turul_mcp_protocol::tools::{TaskSupport, ToolExecution};

        struct RequiredTaskTool {
            input_schema: ToolSchema,
        }
        impl HasBaseMetadata for RequiredTaskTool {
            fn name(&self) -> &str {
                "required_task"
            }
        }
        impl HasDescription for RequiredTaskTool {
            fn description(&self) -> Option<&str> {
                Some("Requires tasks")
            }
        }
        impl HasInputSchema for RequiredTaskTool {
            fn input_schema(&self) -> &ToolSchema {
                &self.input_schema
            }
        }
        impl HasOutputSchema for RequiredTaskTool {
            fn output_schema(&self) -> Option<&ToolSchema> {
                None
            }
        }
        impl HasAnnotations for RequiredTaskTool {
            fn annotations(&self) -> Option<&ToolAnnotations> {
                None
            }
        }
        impl HasToolMeta for RequiredTaskTool {
            fn tool_meta(&self) -> Option<&HashMap<String, Value>> {
                None
            }
        }
        impl HasIcons for RequiredTaskTool {}
        impl HasExecution for RequiredTaskTool {
            fn execution(&self) -> Option<ToolExecution> {
                Some(ToolExecution {
                    task_support: Some(TaskSupport::Required),
                })
            }
        }
        #[async_trait]
        impl McpTool for RequiredTaskTool {
            async fn call(
                &self,
                _args: Value,
                _session: Option<SessionContext>,
            ) -> crate::McpResult<CallToolResult> {
                Ok(CallToolResult::success(vec![
                    turul_mcp_protocol::ToolResult::text("ok"),
                ]))
            }
        }

        // Build without task runtime — should fail
        let result = McpServerBuilder::new()
            .name("coherence-test")
            .tool(RequiredTaskTool {
                input_schema: ToolSchema::object(),
            })
            .build();

        assert!(
            result.is_err(),
            "build() should reject taskSupport=required without runtime"
        );
        let err = format!("{}", result.unwrap_err());
        assert!(
            err.contains("taskSupport=required"),
            "Error should mention taskSupport=required: {}",
            err
        );
        assert!(
            err.contains("required_task"),
            "Error should mention tool name: {}",
            err
        );
    }

    /// Coherence guard: taskSupport=optional without runtime should succeed (optional is fine).
    #[cfg(feature = "protocol-2025-11-25")]
    #[test]
    fn test_coherence_guard_allows_optional_without_runtime() {
        use turul_mcp_protocol::tools::{TaskSupport, ToolExecution};

        struct OptionalTaskTool {
            input_schema: ToolSchema,
        }
        impl HasBaseMetadata for OptionalTaskTool {
            fn name(&self) -> &str {
                "optional_task"
            }
        }
        impl HasDescription for OptionalTaskTool {
            fn description(&self) -> Option<&str> {
                Some("Optional tasks")
            }
        }
        impl HasInputSchema for OptionalTaskTool {
            fn input_schema(&self) -> &ToolSchema {
                &self.input_schema
            }
        }
        impl HasOutputSchema for OptionalTaskTool {
            fn output_schema(&self) -> Option<&ToolSchema> {
                None
            }
        }
        impl HasAnnotations for OptionalTaskTool {
            fn annotations(&self) -> Option<&ToolAnnotations> {
                None
            }
        }
        impl HasToolMeta for OptionalTaskTool {
            fn tool_meta(&self) -> Option<&HashMap<String, Value>> {
                None
            }
        }
        impl HasIcons for OptionalTaskTool {}
        impl HasExecution for OptionalTaskTool {
            fn execution(&self) -> Option<ToolExecution> {
                Some(ToolExecution {
                    task_support: Some(TaskSupport::Optional),
                })
            }
        }
        #[async_trait]
        impl McpTool for OptionalTaskTool {
            async fn call(
                &self,
                _args: Value,
                _session: Option<SessionContext>,
            ) -> crate::McpResult<CallToolResult> {
                Ok(CallToolResult::success(vec![
                    turul_mcp_protocol::ToolResult::text("ok"),
                ]))
            }
        }

        // Build without task runtime — should succeed (optional is fine)
        let result = McpServerBuilder::new()
            .name("coherence-optional-test")
            .tool(OptionalTaskTool {
                input_schema: ToolSchema::object(),
            })
            .build();

        assert!(
            result.is_ok(),
            "build() should allow taskSupport=optional without runtime"
        );
    }

    /// Capability truthfulness: Static mode advertises listChanged=false
    /// because the server cannot push notifications — clients must re-initialize.
    #[test]
    fn test_fingerprint_only_capability_list_changed_false() {
        let server = McpServerBuilder::new()
            .name("test")
            .tool(TestTool::new())
            .build()
            .unwrap();
        let tools_cap = server.capabilities.tools.as_ref().unwrap();
        assert_eq!(tools_cap.list_changed, Some(false));
    }

    /// Capability truthfulness: Dynamic mode advertises listChanged=true
    /// because the ToolRegistry can push notifications/tools/list_changed via SSE.
    #[cfg(feature = "dynamic-tools")]
    #[test]
    fn test_dynamic_capability_list_changed_true() {
        let server = McpServerBuilder::new()
            .name("test")
            .tool_change_mode(crate::ToolChangeMode::Dynamic)
            .tool(TestTool::new())
            .build()
            .unwrap();
        let tools_cap = server.capabilities.tools.as_ref().unwrap();
        assert_eq!(tools_cap.list_changed, Some(true));
    }
}
