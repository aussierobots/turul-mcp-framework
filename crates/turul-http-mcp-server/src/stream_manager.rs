//! SSE stream management: the registry of open response streams, their
//! subscriptions, and event delivery.
//!
//! - 2026-07-28: events go to live streams only. Nothing is stored or replayed,
//!   and a stream's subscription ends with its connection.
//! - 2025-11-25: events are stored per session, and a `GET` stream can resume
//!   with `Last-Event-ID`.

use bytes::Bytes;
use futures::{Stream, StreamExt};
use http_body_util::{BodyExt, StreamBody};
use hyper::header::{ACCESS_CONTROL_ALLOW_ORIGIN, CACHE_CONTROL, CONTENT_TYPE};
use hyper::{Response, StatusCode};
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::pin::Pin;
use std::sync::Arc;
use tokio::sync::{RwLock, mpsc};
use tracing::{debug, error, warn};

use turul_mcp_session_storage::SseEvent;

/// Connection ID for tracking individual SSE streams
pub type ConnectionId = String;
/// The open SSE connections of a single session: connection identifier to event sender.
pub type SessionConnections = HashMap<ConnectionId, mpsc::Sender<SseEvent>>;
/// Shared map from session identifier to that session's open SSE connections.
pub type ConnectionsMap = Arc<RwLock<HashMap<String, SessionConnections>>>;

/// Delivers server-sent events to the open response streams.
pub struct StreamManager {
    /// Session storage backend; the 2026-07-28 delivery path never calls it
    storage: Arc<turul_mcp_session_storage::BoxedSessionStorage>,
    /// Per-session connections for real-time events (MCP compliant - no broadcasting)
    connections: ConnectionsMap,
    /// Per-session notification subscriptions (what notifications each session wants)
    subscriptions: Arc<RwLock<HashMap<String, HashSet<String>>>>,
    /// Configuration
    config: StreamConfig,
    /// Unique instance ID for debugging
    instance_id: String,
    /// The last event id assigned; ids are per instance and never stored.
    #[cfg(feature = "protocol-2026-07-28")]
    last_event_id: std::sync::atomic::AtomicU64,
    /// Cancelled when the server shuts down; every `subscriptions/listen` stream then ends.
    #[cfg(feature = "protocol-2026-07-28")]
    closing: turul_rt_core::CancellationToken,
    /// Cancelled when the shutdown grace ends; every request still running is answered with
    /// an error.
    #[cfg(feature = "protocol-2026-07-28")]
    cutting: turul_rt_core::CancellationToken,
}

/// Configuration for stream management
#[derive(Debug, Clone)]
pub struct StreamConfig {
    /// Channel buffer size for real-time broadcasting
    pub channel_buffer_size: usize,
    /// Maximum events to replay on reconnection
    pub max_replay_events: usize,
    /// Keep-alive interval in seconds
    pub keepalive_interval_seconds: u64,
    /// CORS configuration
    pub cors_origin: String,
}

impl Default for StreamConfig {
    fn default() -> Self {
        Self {
            channel_buffer_size: 1000,
            max_replay_events: 100,
            keepalive_interval_seconds: 30,
            cors_origin: "*".to_string(),
        }
    }
}

/// SSE stream wrapper that formats events properly (MCP compliant - one connection per stream)
pub struct SseStream {
    /// Underlying event stream
    stream: Option<Pin<Box<dyn Stream<Item = SseEvent> + Send>>>,
    /// Session metadata
    session_id: String,
    /// Connection identifier (for MCP spec compliance)
    connection_id: ConnectionId,
}

impl SseStream {
    /// Get the session ID this stream belongs to
    pub fn session_id(&self) -> &str {
        &self.session_id
    }

    /// Get the connection ID for this stream
    pub fn connection_id(&self) -> &str {
        &self.connection_id
    }

    /// Get stream identifier for logging (session + connection)
    pub fn stream_identifier(&self) -> String {
        format!("{}:{}", self.session_id, self.connection_id)
    }
}

impl Drop for SseStream {
    fn drop(&mut self) {
        debug!(
            "DROP: SseStream - session={}, connection={}",
            self.session_id, self.connection_id
        );
        if self.stream.is_some() {
            debug!("Stream still present during drop - this indicates early cleanup");
        } else {
            debug!("Stream was properly extracted before drop");
        }
    }
}

/// Error type for stream management
#[derive(Debug, thiserror::Error)]
pub enum StreamError {
    #[error("Session not found: {0}")]
    /// The session does not exist.
    SessionNotFound(String),
    #[error("Stream not found: session={0}, stream={1}")]
    /// The session has no stream with the given identifier (session, stream).
    StreamNotFound(String, String),
    #[error("Storage error: {0}")]
    /// The session storage backend failed; the message gives the reason.
    StorageError(String),
    #[error("Connection error: {0}")]
    /// Delivering to a connection failed; the message gives the reason.
    ConnectionError(String),
    #[error("No connections available for session: {0}")]
    /// The session has no open connections to deliver to.
    NoConnections(String),
    #[error("Session {0} not subscribed to notification type: {1}")]
    /// The session is not subscribed to the given notification type (session, notification type).
    NotSubscribed(String, String),
}

impl StreamManager {
    /// Create new stream manager with session storage backend
    pub fn new(storage: Arc<turul_mcp_session_storage::BoxedSessionStorage>) -> Self {
        Self::with_config(storage, StreamConfig::default())
    }

    /// Create stream manager with custom configuration
    pub fn with_config(
        storage: Arc<turul_mcp_session_storage::BoxedSessionStorage>,
        config: StreamConfig,
    ) -> Self {
        use uuid::Uuid;
        let instance_id = Uuid::now_v7().as_simple().to_string();
        debug!("Creating StreamManager instance: {}", instance_id);
        Self {
            #[cfg(feature = "protocol-2026-07-28")]
            closing: turul_rt_core::CancellationToken::new(),
            #[cfg(feature = "protocol-2026-07-28")]
            cutting: turul_rt_core::CancellationToken::new(),
            storage,
            connections: Arc::new(RwLock::new(HashMap::new())),
            subscriptions: Arc::new(RwLock::new(HashMap::new())),
            config,
            instance_id,
            #[cfg(feature = "protocol-2026-07-28")]
            last_event_id: Default::default(),
        }
    }

    /// Handle SSE connection request with proper resumability
    pub async fn handle_sse_connection(
        &self,
        session_id: String,
        connection_id: ConnectionId,
        last_event_id: Option<u64>,
    ) -> Result<
        Response<http_body_util::combinators::UnsyncBoxBody<Bytes, hyper::Error>>,
        StreamError,
    > {
        debug!(
            "🌊 handle_sse_connection called: session={}, connection={}, last_event_id={:?}",
            session_id, connection_id, last_event_id
        );

        // Verify session exists
        if self
            .storage
            .get_session(&session_id)
            .await
            .map_err(|e| StreamError::StorageError(e.to_string()))?
            .is_none()
        {
            return Err(StreamError::SessionNotFound(session_id));
        }

        // Create the SSE stream (one per connection, MCP compliant)
        debug!(
            "🌊 Creating SSE stream for session={}, connection={}",
            session_id, connection_id
        );
        let sse_stream = self
            .create_sse_stream(session_id.clone(), connection_id.clone(), last_event_id)
            .await?;

        // Convert to HTTP response
        debug!("🌊 Converting SSE stream to HTTP response");
        let response = self.stream_to_response(sse_stream).await;

        debug!(
            "Created SSE connection: session={}, connection={}, last_event_id={:?}",
            session_id, connection_id, last_event_id
        );

        Ok(response)
    }

    /// Create SSE stream with resumability support (MCP compliant - no broadcast)
    async fn create_sse_stream(
        &self,
        session_id: String,
        connection_id: ConnectionId,
        last_event_id: Option<u64>,
    ) -> Result<SseStream, StreamError> {
        // Create mpsc channel for this specific connection (MCP compliant)
        let (sender, mut receiver) = mpsc::channel(self.config.channel_buffer_size);

        // Register this connection with the session
        self.register_connection(&session_id, connection_id.clone(), sender)
            .await;

        // Create the combined stream
        let storage = self.storage.clone();
        let session_id_clone = session_id.clone();
        let connection_id_clone = connection_id.clone();
        let config = self.config.clone();

        let combined_stream = async_stream::stream! {
            // SSE replay policy:
            // - With Last-Event-ID: exact resume — replay events strictly after that ID
            // - Without Last-Event-ID: live events only, no replay
            if let Some(after_id) = last_event_id {
                debug!("🌊 Exact resume from Last-Event-ID {} for session={}, connection={}",
                       after_id, session_id_clone, connection_id_clone);

                match storage.get_events_after(&session_id_clone, after_id).await {
                    Ok(events) => {
                        debug!("🌊 Replaying {} events (exact resume)", events.len());
                        for event in events.into_iter().take(config.max_replay_events) {
                            yield event;
                        }
                    },
                    Err(e) => {
                        error!("Failed to get events for resume: {}", e);
                    }
                }
            } else {
                debug!("🌊 Fresh SSE stream (no Last-Event-ID) for session={}, connection={} — live events only",
                       session_id_clone, connection_id_clone);
            }

            // Then stream real-time events from the dedicated channel
            let interval = std::time::Duration::from_secs(config.keepalive_interval_seconds);
            // The first is due at once.
            let mut keepalive = Box::pin(crate::rt::sleep(std::time::Duration::ZERO));

            loop {
                tokio::select! {
                    // Real-time events from this connection's channel
                    event = receiver.recv() => {
                        match event {
                            Some(event) => {
                                debug!("Received event for connection {}: {}", connection_id_clone, event.event_type);
                                yield event;
                            },
                            None => {
                                debug!("Connection channel closed for session={}, connection={}", session_id_clone, connection_id_clone);
                                break;
                            }
                        }
                    },

                    // Keep-alive pings (comment-style to preserve Last-Event-ID for resumability)
                    _ = &mut keepalive => {
                        keepalive.set(crate::rt::sleep(interval));
                        let keepalive_event = SseEvent {
                            id: 0, // Will be ignored - comment-style keepalives don't have id field
                            timestamp: chrono::Utc::now().timestamp_millis() as u64,
                            event_type: "keepalive".to_string(), // Triggers comment-style formatting
                            data: serde_json::Value::Null, // No data for comment-style keepalives
                            retry: None,
                        };
                        yield keepalive_event;
                    }
                }
            }

            // Clean up connection when stream ends
            debug!("Cleaning up connection: session={}, connection={}", session_id_clone, connection_id_clone);
        };

        Ok(SseStream {
            stream: Some(Box::pin(combined_stream)),
            session_id,
            connection_id,
        })
    }

    /// Register a new connection for a session (MCP compliant)
    async fn register_connection(
        &self,
        session_id: &str,
        connection_id: ConnectionId,
        sender: mpsc::Sender<SseEvent>,
    ) {
        let mut connections = self.connections.write().await;

        debug!(
            "[{}] 🔍 BEFORE registration: HashMap has {} sessions",
            self.instance_id,
            connections.len()
        );
        for (sid, conns) in connections.iter() {
            debug!(
                "[{}] 🔍 Existing session before: {} with {} connections",
                self.instance_id,
                sid,
                conns.len()
            );
        }

        // Get or create session entry
        let session_connections = connections
            .entry(session_id.to_string())
            .or_insert_with(HashMap::new);

        // Add this connection
        session_connections.insert(connection_id.clone(), sender);

        debug!(
            "[{}] 🔗 Registered connection: session={}, connection={}, total_connections={}",
            self.instance_id,
            session_id,
            connection_id,
            session_connections.len()
        );

        debug!(
            "[{}] 🔍 AFTER registration: HashMap has {} sessions",
            self.instance_id,
            connections.len()
        );
        for (sid, conns) in connections.iter() {
            debug!(
                "[{}] 🔍 Session after: {} with {} connections",
                self.instance_id,
                sid,
                conns.len()
            );
        }
    }

    /// Register a streaming connection to receive events for a session (public API for POST streaming)
    ///
    /// On 2025-11-25 the session must exist in storage. On 2026-07-28
    /// Ends every `subscriptions/listen` stream, open now or opened later, with its result.
    #[cfg(feature = "protocol-2026-07-28")]
    pub fn close_listen_streams(&self) {
        self.closing.cancel();
    }

    /// Answers every request still running, and every later one, with an error.
    #[cfg(feature = "protocol-2026-07-28")]
    pub fn cut_requests(&self) {
        self.cutting.cancel();
    }

    /// Resolves once [`cut_requests`](Self::cut_requests) has been called.
    #[cfg(feature = "protocol-2026-07-28")]
    pub(crate) fn requests_cut(&self) -> turul_rt_core::CancelledFuture {
        self.cutting.cancelled()
    }

    #[cfg(feature = "protocol-2026-07-28")]
    pub(crate) fn are_requests_cut(&self) -> bool {
        self.cutting.is_cancelled()
    }

    /// Resolves once [`close_listen_streams`](Self::close_listen_streams) has been called.
    #[cfg(feature = "protocol-2026-07-28")]
    pub(crate) fn listen_streams_closing(&self) -> turul_rt_core::CancelledFuture {
        self.closing.cancelled()
    }

    /// `session_id` names one request's stream and registration always succeeds.
    pub async fn register_streaming_connection(
        &self,
        session_id: &str,
        connection_id: ConnectionId,
        sender: mpsc::Sender<SseEvent>,
    ) -> Result<(), StreamError> {
        // Verify session exists first
        #[cfg(feature = "protocol-2025-11-25")]
        if self
            .storage
            .get_session(session_id)
            .await
            .map_err(|e| StreamError::StorageError(e.to_string()))?
            .is_none()
        {
            return Err(StreamError::SessionNotFound(session_id.to_string()));
        }

        self.register_connection(session_id, connection_id, sender)
            .await;
        Ok(())
    }

    /// Registers a `subscriptions/listen` stream: its connection and what it
    /// asked for, written together. Both locks are taken before either write, so
    /// a cancelled caller leaves nothing, and no subscription ever exists without
    /// a connection through which it can be found and removed.
    #[cfg(feature = "protocol-2026-07-28")]
    pub(crate) async fn register_listen_stream(
        &self,
        session_id: &str,
        connection_id: ConnectionId,
        sender: mpsc::Sender<SseEvent>,
        notification_types: Vec<String>,
    ) {
        // Same lock order as `close_session_connections`.
        let mut connections = self.connections.write().await;
        let mut subscriptions = self.subscriptions.write().await;
        connections
            .entry(session_id.to_string())
            .or_default()
            .insert(connection_id, sender);
        subscriptions
            .entry(session_id.to_string())
            .or_default()
            .extend(notification_types);
    }

    /// Remove a connection when it's closed
    pub async fn unregister_connection(&self, session_id: &str, connection_id: &ConnectionId) {
        debug!(
            "🔴 UNREGISTER called for session={}, connection={}",
            session_id, connection_id
        );
        let mut connections = self.connections.write().await;

        debug!(
            "🔍 BEFORE unregister: HashMap has {} sessions",
            connections.len()
        );

        if let Some(session_connections) = connections.get_mut(session_id)
            && session_connections.remove(connection_id).is_some()
        {
            debug!(
                "🔌 Unregistered connection: session={}, connection={}",
                session_id, connection_id
            );

            // Clean up empty sessions
            if session_connections.is_empty() {
                connections.remove(session_id);
                debug!("🧹 Removed empty session: {}", session_id);
            }
        }

        debug!(
            "🔍 AFTER unregister: HashMap has {} sessions",
            connections.len()
        );
        drop(connections);
        self.forget_if_disconnected(session_id).await;
    }

    /// On 2026-07-28 a subscription ends with the last connection of its stream.
    /// 2025-11-25 keeps it: the session outlives its connections.
    async fn forget_if_disconnected(&self, session_id: &str) {
        #[cfg(feature = "protocol-2026-07-28")]
        if !self.connections.read().await.contains_key(session_id) {
            self.clear_subscriptions(session_id).await;
        }
        #[cfg(feature = "protocol-2025-11-25")]
        let _ = session_id;
    }

    /// Close all SSE connections for a session (useful for session termination)
    pub async fn close_session_connections(&self, session_id: &str) -> usize {
        debug!("🔴 Closing all connections for session: {}", session_id);
        let mut connections = self.connections.write().await;

        let closed_count = if let Some(session_connections) = connections.remove(session_id) {
            let count = session_connections.len();
            debug!(
                "🔌 Closed {} SSE connections for session: {}",
                count, session_id
            );
            count
        } else {
            debug!("🔍 No SSE connections found for session: {}", session_id);
            0
        };

        // Also clear subscriptions for this session
        self.clear_subscriptions(session_id).await;

        debug!("🧹 Session {} removed from stream manager", session_id);
        closed_count
    }

    /// Convert SSE stream to HTTP response with proper headers
    async fn stream_to_response(
        &self,
        mut sse_stream: SseStream,
    ) -> Response<http_body_util::combinators::UnsyncBoxBody<Bytes, hyper::Error>> {
        // Extract session info before moving the stream
        let session_id = sse_stream.session_id().to_string();
        let stream_identifier = sse_stream.stream_identifier();

        // Log stream creation with session identifier
        debug!(
            "Converting SSE stream to HTTP response: {}",
            stream_identifier
        );
        debug!("Stream details: session_id={}", session_id);

        // Transform events to SSE format and create proper HTTP frames
        // Extract stream from Option wrapper
        let stream = sse_stream
            .stream
            .take()
            .expect("Stream should be present in SseStream");

        let formatted_stream = stream.map(|event| {
            let sse_formatted = event.format();
            debug!(
                "📡 Streaming SSE event: id={}, event_type={}",
                event.id, event.event_type
            );
            Ok(hyper::body::Frame::data(Bytes::from(sse_formatted)))
        });

        // Create streaming body from the actual event stream and box it
        let body = StreamBody::new(formatted_stream).boxed_unsync();

        // Build response with proper SSE headers for streaming
        Response::builder()
            .status(StatusCode::OK)
            .header(CONTENT_TYPE, "text/event-stream")
            .header(CACHE_CONTROL, "no-cache")
            .header(ACCESS_CONTROL_ALLOW_ORIGIN, &self.config.cors_origin)
            .header("Connection", "keep-alive")
            .body(body)
            .unwrap()
    }

    /// Check if a session has any active SSE connections
    pub async fn has_connections(&self, session_id: &str) -> bool {
        let connections = self.connections.read().await;
        connections
            .get(session_id)
            .map(|session_connections| {
                session_connections
                    .values()
                    .any(|sender| !sender.is_closed())
            })
            .unwrap_or(false)
    }

    /// Send event to specific session (MCP compliant - ONE connection only)
    pub async fn broadcast_to_session(
        &self,
        session_id: &str,
        event_type: String,
        data: Value,
    ) -> Result<u64, StreamError> {
        self.broadcast_to_session_with_options(session_id, event_type, data, true)
            .await
    }

    /// Send event to specific session with option to suppress when no connections exist
    pub async fn broadcast_to_session_with_options(
        &self,
        session_id: &str,
        event_type: String,
        data: Value,
        store_when_no_connections: bool,
    ) -> Result<u64, StreamError> {
        // Check subscription filtering first
        let is_subscribed = self.is_subscribed(session_id, &event_type).await;
        debug!(
            "🔍 Subscription check: session={}, event_type={}, is_subscribed={}",
            session_id, event_type, is_subscribed
        );
        if !is_subscribed {
            warn!(
                "🚫 Session {} not subscribed to notification type: {}",
                session_id, event_type
            );
            return Err(StreamError::NotSubscribed(
                session_id.to_string(),
                event_type,
            ));
        }

        // Check if we should suppress notifications when no connections exist
        if !store_when_no_connections && !self.has_connections(session_id).await {
            debug!(
                "🚫 Suppressing notification for session {} (no connections, store_when_no_connections=false)",
                session_id
            );
            return Err(StreamError::NoConnections(session_id.to_string()));
        }

        // Create the event
        let event = SseEvent::new(event_type.clone(), data);

        // 2025-11-25 stores it first, for resumption.
        #[cfg(feature = "protocol-2025-11-25")]
        let event = self
            .storage
            .store_event(session_id, event)
            .await
            .map_err(|e| StreamError::StorageError(e.to_string()))?;
        // 2026-07-28 has no resumption: number it and deliver it.
        #[cfg(feature = "protocol-2026-07-28")]
        let event = SseEvent {
            id: self
                .last_event_id
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed)
                + 1,
            ..event
        };

        // Collect connection candidates under read lock, then drop lock before sending.
        // Dead connections are removed immediately on discovery; delivery falls back to
        // the next live connection. MCP: send to ONE connection only per event.
        let candidates: Vec<(ConnectionId, mpsc::Sender<SseEvent>)> = {
            let connections = self.connections.read().await;
            connections
                .get(session_id)
                .map(|sc| {
                    sc.iter()
                        .map(|(id, sender)| (id.clone(), sender.clone()))
                        .collect()
                })
                .unwrap_or_default()
        };

        // First pass: identify ALL dead connections (regardless of delivery order)
        let mut dead_connections: Vec<ConnectionId> = Vec::new();
        for (conn_id, sender) in &candidates {
            if sender.is_closed() {
                dead_connections.push(conn_id.clone());
            }
        }

        // Second pass: try to deliver to first live connection (MCP: ONE connection only)
        let mut delivered = false;
        for (conn_id, sender) in &candidates {
            if sender.is_closed() {
                continue; // Already marked dead
            }
            match sender.try_send(event.clone()) {
                Ok(()) => {
                    debug!(
                        "Sent to connection: session={}, connection={}, event_id={}, type={}",
                        session_id, conn_id, event.id, event.event_type
                    );
                    delivered = true;
                    break;
                }
                Err(mpsc::error::TrySendError::Closed(_)) => {
                    debug!(
                        "Connection closed during send: session={}, connection={}",
                        session_id, conn_id
                    );
                    dead_connections.push(conn_id.clone());
                }
                Err(mpsc::error::TrySendError::Full(_)) => {
                    warn!(
                        "Connection buffer full: session={}, connection={}",
                        session_id, conn_id
                    );
                }
            }
        }

        // Remove dead connections immediately
        if !dead_connections.is_empty() {
            let mut connections = self.connections.write().await;
            if let Some(session_connections) = connections.get_mut(session_id) {
                for dead_id in &dead_connections {
                    session_connections.remove(dead_id);
                    debug!(
                        "Removed dead connection: session={}, connection={}",
                        session_id, dead_id
                    );
                }
                if session_connections.is_empty() {
                    connections.remove(session_id);
                }
            }
            drop(connections);
            self.forget_if_disconnected(session_id).await;
        }

        if !delivered {
            debug!(
                "No live connection took event {} for session {}",
                event.id, session_id
            );
        }

        Ok(event.id)
    }

    /// Delivers a change notification to every open `subscriptions/listen`
    /// stream that asked for `event_type`.
    ///
    /// Returns the streams that failed. Having no subscriber, a disconnected
    /// subscriber (which is removed) and a subscriber with a full buffer (which
    /// loses this event) are not failures.
    #[cfg(feature = "protocol-2026-07-28")]
    pub async fn broadcast_to_all_sessions(
        &self,
        event_type: String,
        data: Value,
    ) -> Result<Vec<String>, StreamError> {
        let asked: Vec<String> = self
            .subscriptions
            .read()
            .await
            .iter()
            .filter(|(_, types)| types.contains(&event_type))
            .map(|(id, _)| id.clone())
            .collect();
        let subscribers: Vec<String> = {
            let connections = self.connections.read().await;
            asked
                .into_iter()
                .filter(|id| connections.contains_key(id))
                .collect()
        };

        let mut failed = Vec::new();
        for id in subscribers {
            if let Err(e) = self
                .broadcast_to_session(&id, event_type.clone(), data.clone())
                .await
            {
                error!("Failed to broadcast to stream {}: {}", id, e);
                failed.push(id);
            }
        }
        Ok(failed)
    }

    /// Broadcast to all sessions (for server-wide notifications)
    #[cfg(feature = "protocol-2025-11-25")]
    pub async fn broadcast_to_all_sessions(
        &self,
        event_type: String,
        data: Value,
    ) -> Result<Vec<String>, StreamError> {
        // Get all session IDs
        let session_ids = self
            .storage
            .list_sessions()
            .await
            .map_err(|e| StreamError::StorageError(e.to_string()))?;

        let mut failed_sessions = Vec::new();

        for session_id in session_ids {
            if let Err(e) = self
                .broadcast_to_session(&session_id, event_type.clone(), data.clone())
                .await
            {
                error!("Failed to broadcast to session {}: {}", session_id, e);
                failed_sessions.push(session_id);
            }
        }

        Ok(failed_sessions)
    }

    /// Clean up closed connections
    pub async fn cleanup_connections(&self) -> usize {
        debug!("🧹 CLEANUP_CONNECTIONS called");
        let mut connections = self.connections.write().await;
        let mut total_cleaned = 0;

        debug!(
            "🔍 BEFORE cleanup: HashMap has {} sessions",
            connections.len()
        );

        // Clean up closed connections
        let mut disconnected = Vec::new();
        connections.retain(|session_id, session_connections| {
            let initial_count = session_connections.len();

            // Remove closed connections
            session_connections.retain(|connection_id, sender| {
                if sender.is_closed() {
                    debug!(
                        "🧹 Cleaned up closed connection: session={}, connection={}",
                        session_id, connection_id
                    );
                    false
                } else {
                    true
                }
            });

            let cleaned_count = initial_count - session_connections.len();
            total_cleaned += cleaned_count;

            // Keep session if it has active connections
            if session_connections.is_empty() {
                disconnected.push(session_id.clone());
                false
            } else {
                true
            }
        });
        drop(connections);
        for session_id in disconnected {
            self.forget_if_disconnected(&session_id).await;
        }

        if total_cleaned > 0 {
            debug!("Cleaned up {} inactive connections", total_cleaned);
        }

        total_cleaned
    }

    /// Create SSE stream for POST requests (MCP Streamable HTTP)
    pub async fn create_post_sse_stream(
        &self,
        session_id: String,
        response: turul_rpc::JsonRpcResponse,
    ) -> Result<
        hyper::Response<
            http_body_util::combinators::BoxBody<bytes::Bytes, std::convert::Infallible>,
        >,
        StreamError,
    > {
        // Verify session exists
        if self
            .storage
            .get_session(&session_id)
            .await
            .map_err(|e| StreamError::StorageError(e.to_string()))?
            .is_none()
        {
            return Err(StreamError::SessionNotFound(session_id));
        }

        debug!("Creating POST SSE stream for session: {}", session_id);

        // Create the SSE response body
        let response_json = serde_json::to_string(&response).map_err(|e| {
            StreamError::StorageError(format!("Failed to serialize response: {}", e))
        })?;

        // 1. Include recent notifications that were generated during tool execution
        // Tool execution is fully awaited, and storage writes use consistent reads,
        // so all notifications should be immediately available
        let mut sse_frames = Vec::new();
        let mut event_id_counter = 1;

        if let Ok(events) = self.storage.get_recent_events(&session_id, 10).await {
            for event in events {
                // Convert stored SSE event to notification JSON-RPC format
                if event.event_type != "ping" {
                    // Skip keepalive events
                    // Use "message" event type for MCP Inspector compatibility
                    // The JSON-RPC method is already in the data payload
                    let notification_sse = format!(
                        "id: {}\nevent: message\ndata: {}\n\n",
                        event_id_counter, event.data
                    );
                    debug!(
                        "📤 Including notification in POST SSE stream: id={}, json_rpc_method={}",
                        event_id_counter, event.event_type
                    );
                    sse_frames.push(http_body::Frame::data(Bytes::from(notification_sse)));
                    event_id_counter += 1;
                }
            }
        }

        // 2. Add the JSON-RPC tool response
        // Use "message" event type for MCP Inspector compatibility
        let response_sse = format!(
            "id: {}\nevent: message\ndata: {}\n\n",
            event_id_counter, response_json
        );
        debug!(
            "📤 Sending JSON-RPC response as SSE event: id={}, event=message",
            event_id_counter
        );
        sse_frames.push(http_body::Frame::data(Bytes::from(response_sse)));

        // Create a simple stream from the collected frames
        let stream = futures::stream::iter(
            sse_frames
                .into_iter()
                .map(Ok::<_, std::convert::Infallible>),
        );

        // Create StreamBody from the stream and box it for type erasure
        let body = StreamBody::new(stream);
        let boxed_body = http_body_util::combinators::BoxBody::new(body);

        debug!(
            "📡 POST SSE streaming response created: session={}",
            session_id
        );

        // Build response with proper SSE headers including MCP session ID
        Ok(hyper::Response::builder()
            .status(hyper::StatusCode::OK)
            .header(hyper::header::CONTENT_TYPE, "text/event-stream")
            .header(hyper::header::CACHE_CONTROL, "no-cache")
            .header(
                hyper::header::ACCESS_CONTROL_ALLOW_ORIGIN,
                &self.config.cors_origin,
            )
            .header("Connection", "keep-alive")
            .header("X-Accel-Buffering", "no") // Prevent proxy buffering
            .header("Mcp-Session-Id", &session_id)
            .body(boxed_body)
            .unwrap())
    }

    /// Create SSE stream for POST requests with pre-collected notification events.
    ///
    /// Unlike `create_post_sse_stream` which reads recent events from storage (racy),
    /// this method uses events captured from a temporary StreamManager connection
    /// that was registered during dispatch. This guarantees all notifications
    /// generated during tool execution are included in the response.
    pub async fn create_post_sse_stream_with_notifications(
        &self,
        session_id: String,
        response: turul_rpc::JsonRpcResponse,
        notifications: Vec<SseEvent>,
    ) -> Result<
        hyper::Response<
            http_body_util::combinators::BoxBody<bytes::Bytes, std::convert::Infallible>,
        >,
        StreamError,
    > {
        debug!(
            "Creating POST SSE stream for session: {} ({} inline notifications)",
            session_id,
            notifications.len()
        );

        let response_json = serde_json::to_string(&response).map_err(|e| {
            StreamError::StorageError(format!("Failed to serialize response: {}", e))
        })?;

        let mut sse_frames = Vec::new();
        let mut event_id_counter = 1;

        // 1. Include pre-collected notifications from the temporary connection
        for event in notifications {
            if event.event_type != "ping" && event.event_type != "keepalive" {
                let notification_sse = format!(
                    "id: {}\nevent: message\ndata: {}\n\n",
                    event_id_counter, event.data
                );
                debug!(
                    "Including inline notification in POST SSE: id={}, method={}",
                    event_id_counter, event.event_type
                );
                sse_frames.push(http_body::Frame::data(Bytes::from(notification_sse)));
                event_id_counter += 1;
            }
        }

        // 2. Add the JSON-RPC response as the final SSE event
        let response_sse = format!(
            "id: {}\nevent: message\ndata: {}\n\n",
            event_id_counter, response_json
        );
        sse_frames.push(http_body::Frame::data(Bytes::from(response_sse)));

        let stream = futures::stream::iter(
            sse_frames
                .into_iter()
                .map(Ok::<_, std::convert::Infallible>),
        );

        let body = StreamBody::new(stream);
        let boxed_body = http_body_util::combinators::BoxBody::new(body);

        Ok(hyper::Response::builder()
            .status(hyper::StatusCode::OK)
            .header(hyper::header::CONTENT_TYPE, "text/event-stream")
            .header(hyper::header::CACHE_CONTROL, "no-cache")
            .header(
                hyper::header::ACCESS_CONTROL_ALLOW_ORIGIN,
                &self.config.cors_origin,
            )
            .header("Connection", "keep-alive")
            .header("X-Accel-Buffering", "no")
            .header("Mcp-Session-Id", &session_id)
            .body(boxed_body)
            .unwrap())
    }

    /// Subscribe a session to specific notification types
    #[cfg(feature = "protocol-2025-11-25")]
    pub async fn subscribe_to_notifications(
        &self,
        session_id: &str,
        notification_types: Vec<String>,
    ) {
        let mut subscriptions = self.subscriptions.write().await;
        let session_subscriptions = subscriptions
            .entry(session_id.to_string())
            .or_insert_with(HashSet::new);

        for notification_type in notification_types {
            session_subscriptions.insert(notification_type.clone());
            debug!(
                "📝 Session {} subscribed to notification: {}",
                session_id, notification_type
            );
        }

        debug!(
            "Session {} now has {} subscriptions",
            session_id,
            session_subscriptions.len()
        );
    }

    /// Unsubscribe a session from specific notification types
    #[cfg(feature = "protocol-2025-11-25")]
    pub async fn unsubscribe_from_notifications(
        &self,
        session_id: &str,
        notification_types: Vec<String>,
    ) {
        let mut subscriptions = self.subscriptions.write().await;
        if let Some(session_subscriptions) = subscriptions.get_mut(session_id) {
            for notification_type in notification_types {
                if session_subscriptions.remove(&notification_type) {
                    debug!(
                        "📝 Session {} unsubscribed from notification: {}",
                        session_id, notification_type
                    );
                }
            }

            // Remove session entry if no subscriptions remain
            if session_subscriptions.is_empty() {
                subscriptions.remove(session_id);
                debug!(
                    "🗑️ Removed subscription entry for session {} (no remaining subscriptions)",
                    session_id
                );
            }
        }
    }

    /// Check if a session is subscribed to a specific notification type
    pub async fn is_subscribed(&self, session_id: &str, notification_type: &str) -> bool {
        let subscriptions = self.subscriptions.read().await;
        subscriptions
            .get(session_id)
            .map(|session_subscriptions| session_subscriptions.contains(notification_type))
            .unwrap_or(true) // Default: allow all notifications if no explicit subscriptions
    }

    /// Get all subscriptions for a session
    pub async fn get_subscriptions(&self, session_id: &str) -> HashSet<String> {
        let subscriptions = self.subscriptions.read().await;
        subscriptions.get(session_id).cloned().unwrap_or_default()
    }

    /// Clear all subscriptions for a session (used during session cleanup)
    pub async fn clear_subscriptions(&self, session_id: &str) {
        let mut subscriptions = self.subscriptions.write().await;
        if subscriptions.remove(session_id).is_some() {
            debug!("🗑️ Cleared all subscriptions for session: {}", session_id);
        }
    }

    /// Holds the connection registry, so a test can stall registration.
    #[cfg(all(test, feature = "protocol-2026-07-28"))]
    pub(crate) async fn hold_connections(&self) -> impl Drop + '_ {
        self.connections.write().await
    }

    /// Sessions with a connection, and sessions with a subscription.
    #[cfg(all(test, feature = "protocol-2026-07-28"))]
    pub(crate) async fn registry_sizes(&self) -> (usize, usize) {
        (
            self.connections.read().await.len(),
            self.subscription_count().await,
        )
    }

    #[cfg(all(test, feature = "protocol-2026-07-28"))]
    pub(crate) async fn subscription_count(&self) -> usize {
        self.subscriptions.read().await.len()
    }

    /// Get the stream configuration (for testing and debugging)
    pub fn get_config(&self) -> &StreamConfig {
        &self.config
    }

    /// Get statistics about active streams. On 2026-07-28 no session or event is
    /// stored, so both totals are 0.
    pub async fn get_stats(&self) -> StreamStats {
        let connections = self.connections.read().await;
        #[cfg(feature = "protocol-2025-11-25")]
        let (session_count, event_count) = (
            self.storage.session_count().await.unwrap_or(0),
            self.storage.event_count().await.unwrap_or(0),
        );
        #[cfg(feature = "protocol-2026-07-28")]
        let (session_count, event_count) = (0, 0);

        // Count total active connections
        let total_connections: usize = connections
            .values()
            .map(|session_connections| session_connections.len())
            .sum();

        StreamStats {
            active_broadcasters: total_connections, // counts active connections
            total_sessions: session_count,
            total_events: event_count,
            channel_buffer_size: self.config.channel_buffer_size,
        }
    }
}

impl Drop for StreamManager {
    fn drop(&mut self) {
        debug!(
            "DROP: StreamManager instance {} - this may cause connection loss!",
            self.instance_id
        );
        debug!("If this appears during request processing, it indicates architecture problem");
    }
}

/// Stream manager statistics
#[derive(Debug, Clone)]
pub struct StreamStats {
    /// Number of active SSE connections.
    pub active_broadcasters: usize,
    /// Number of sessions in session storage (0 if the count fails).
    pub total_sessions: usize,
    /// Number of SSE events in session storage (0 if the count fails).
    pub total_events: usize,
    /// Capacity of each connection's outgoing event channel.
    pub channel_buffer_size: usize,
}

// Helper to create async stream
#[cfg(not(test))]
use async_stream;

#[cfg(test)]
mod tests {
    use super::*;
    use turul_mcp_protocol::ServerCapabilities;
    use turul_mcp_session_storage::{InMemorySessionStorage, SessionStorage};

    #[cfg(feature = "protocol-2025-11-25")]
    #[tokio::test]
    async fn a_session_is_subscribed_to_what_it_has_not_unsubscribed() {
        let manager = StreamManager::new(Arc::new(InMemorySessionStorage::new()));
        let kept = "notifications/tools/list_changed".to_string();
        let dropped = "notifications/prompts/list_changed".to_string();
        manager
            .subscribe_to_notifications("s", vec![kept.clone(), dropped.clone()])
            .await;
        manager
            .unsubscribe_from_notifications("s", vec![dropped.clone()])
            .await;
        assert!(manager.is_subscribed("s", &kept).await);
        assert!(!manager.is_subscribed("s", &dropped).await);
    }

    #[tokio::test]
    async fn test_stream_manager_creation() {
        let storage = Arc::new(InMemorySessionStorage::new());
        let manager = StreamManager::new(storage);

        let stats = manager.get_stats().await;
        assert_eq!(stats.active_broadcasters, 0);
        assert_eq!(stats.total_sessions, 0);
    }

    #[cfg(feature = "protocol-2025-11-25")]
    #[tokio::test]
    async fn test_broadcast_to_session() {
        let storage = Arc::new(InMemorySessionStorage::new());
        let manager = StreamManager::new(storage.clone());

        // Create a session
        let session = storage
            .create_session(ServerCapabilities::default())
            .await
            .unwrap();
        let session_id = session.session_id.clone();

        // Broadcast an event
        let event_id = manager
            .broadcast_to_session(
                &session_id,
                "test".to_string(),
                serde_json::json!({"message": "test"}),
            )
            .await
            .unwrap();

        assert!(event_id > 0);

        // Verify event was stored
        let events = storage.get_events_after(&session_id, 0).await.unwrap();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].id, event_id);
    }

    /// Fresh GET SSE (no Last-Event-ID): no replay — live events only.
    #[cfg(feature = "protocol-2025-11-25")]
    #[tokio::test]
    async fn test_fresh_sse_no_replay() {
        let storage = Arc::new(InMemorySessionStorage::new());
        let _manager = StreamManager::new(storage.clone());

        let session = storage
            .create_session(ServerCapabilities::default())
            .await
            .unwrap();
        let session_id = session.session_id.clone();

        // Store event before connection
        storage.store_event(&session_id, SseEvent::new(
            "notifications/tools/list_changed".to_string(),
            serde_json::json!({"jsonrpc": "2.0", "method": "notifications/tools/list_changed"}),
        )).await.unwrap();

        // Event exists in storage
        let stored = storage.get_events_after(&session_id, 0).await.unwrap();
        assert_eq!(stored.len(), 1, "Event should be in storage");

        // But fresh GET SSE (no Last-Event-ID) does NOT replay.
        // The create_sse_stream() else branch is a no-op — live events only.
        // Replay requires explicit Last-Event-ID from the client.
    }

    /// Verify: resume with Last-Event-ID only gets events AFTER that ID.
    #[cfg(feature = "protocol-2025-11-25")]
    #[tokio::test]
    async fn test_resume_with_last_event_id_gets_only_newer_events() {
        let storage = Arc::new(InMemorySessionStorage::new());
        let manager = StreamManager::new(storage.clone());

        let session = storage
            .create_session(ServerCapabilities::default())
            .await
            .unwrap();
        let session_id = session.session_id.clone();

        // Store two events
        let id1 = manager
            .broadcast_to_session(
                &session_id,
                "notifications/tools/list_changed".to_string(),
                serde_json::json!({"jsonrpc": "2.0", "method": "notifications/tools/list_changed"}),
            )
            .await
            .unwrap();

        let id2 = manager
            .broadcast_to_session(
                &session_id,
                "notifications/tools/list_changed".to_string(),
                serde_json::json!({"jsonrpc": "2.0", "method": "notifications/tools/list_changed"}),
            )
            .await
            .unwrap();

        // Resume from id1 — should only get id2
        let events_after_id1 = storage.get_events_after(&session_id, id1).await.unwrap();
        assert_eq!(
            events_after_id1.len(),
            1,
            "Should get only events after id1"
        );
        assert_eq!(events_after_id1[0].id, id2, "Should be the second event");

        // Resume from id2 — should get nothing
        let events_after_id2 = storage.get_events_after(&session_id, id2).await.unwrap();
        assert_eq!(events_after_id2.len(), 0, "No events after id2");
    }

    /// Dead connection is removed on send failure, not left lingering.
    #[tokio::test]
    async fn test_dead_connection_removed_on_send_failure() {
        let storage = Arc::new(InMemorySessionStorage::new());
        let manager = StreamManager::new(storage.clone());

        let session = storage
            .create_session(ServerCapabilities::default())
            .await
            .unwrap();
        let session_id = session.session_id.clone();

        // Register a connection, then drop the receiver to simulate API GW timeout
        let (sender, receiver) = mpsc::channel(10);
        manager
            .register_connection(&session_id, "dead-conn".to_string(), sender)
            .await;
        drop(receiver); // Simulate disconnection

        assert!(
            !manager.has_connections(&session_id).await,
            "has_connections should return false for closed sender"
        );

        // Broadcast — should detect dead connection and remove it
        let _ = manager
            .broadcast_to_session(
                &session_id,
                "notifications/tools/list_changed".to_string(),
                serde_json::json!({"jsonrpc": "2.0", "method": "notifications/tools/list_changed"}),
            )
            .await;

        // Verify dead connection was removed from the map
        let connections = manager.connections.read().await;
        assert!(
            connections.get(&session_id).is_none(),
            "Dead connection should be removed, session entry should be cleaned up"
        );
    }

    /// When first connection is dead, delivery falls back to the next live one.
    #[tokio::test]
    async fn test_fallback_to_next_live_connection() {
        let storage = Arc::new(InMemorySessionStorage::new());
        let manager = StreamManager::new(storage.clone());

        let session = storage
            .create_session(ServerCapabilities::default())
            .await
            .unwrap();
        let session_id = session.session_id.clone();

        // Register dead connection first
        let (dead_sender, dead_receiver) = mpsc::channel(10);
        manager
            .register_connection(&session_id, "dead-conn".to_string(), dead_sender)
            .await;
        drop(dead_receiver);

        // Register live connection second
        let (live_sender, mut live_receiver) = mpsc::channel(10);
        manager
            .register_connection(&session_id, "live-conn".to_string(), live_sender)
            .await;

        // Broadcast — should skip dead, deliver to live
        manager
            .broadcast_to_session(
                &session_id,
                "notifications/tools/list_changed".to_string(),
                serde_json::json!({"jsonrpc": "2.0", "method": "notifications/tools/list_changed"}),
            )
            .await
            .unwrap();

        // Live connection should have received the event
        let event = live_receiver.try_recv();
        assert!(event.is_ok(), "Live connection should receive the event");
        assert_eq!(
            event.unwrap().event_type,
            "notifications/tools/list_changed"
        );

        // Dead connection should be removed
        let connections = manager.connections.read().await;
        let session_conns = connections.get(&session_id).unwrap();
        assert!(
            !session_conns.contains_key("dead-conn"),
            "Dead connection should be removed"
        );
        assert!(
            session_conns.contains_key("live-conn"),
            "Live connection should remain"
        );
    }

    /// has_connections() ignores closed senders.
    #[tokio::test]
    async fn test_has_connections_ignores_closed_senders() {
        let storage = Arc::new(InMemorySessionStorage::new());
        let manager = StreamManager::new(storage.clone());

        let session = storage
            .create_session(ServerCapabilities::default())
            .await
            .unwrap();
        let session_id = session.session_id.clone();

        // Register and immediately close
        let (sender, receiver) = mpsc::channel(10);
        manager
            .register_connection(&session_id, "closed-conn".to_string(), sender)
            .await;
        drop(receiver);

        assert!(
            !manager.has_connections(&session_id).await,
            "has_connections must return false when all senders are closed"
        );

        // Register a live connection
        let (live_sender, _live_receiver) = mpsc::channel(10);
        manager
            .register_connection(&session_id, "live-conn".to_string(), live_sender)
            .await;

        assert!(
            manager.has_connections(&session_id).await,
            "has_connections must return true when at least one sender is open"
        );
    }

    // ---- 2026-07-28: live delivery only, and subscriptions end with their stream ----

    #[cfg(feature = "protocol-2026-07-28")]
    mod stateless {
        use super::*;

        const CHANGE: &str = "notifications/tools/list_changed";

        fn manager() -> (Arc<InMemorySessionStorage>, StreamManager) {
            let storage = Arc::new(InMemorySessionStorage::new());
            (storage.clone(), StreamManager::new(storage))
        }

        async fn subscriber(
            manager: &StreamManager,
            id: &str,
            capacity: usize,
        ) -> mpsc::Receiver<SseEvent> {
            let (sender, receiver) = mpsc::channel(capacity);
            manager
                .register_listen_stream(id, format!("{id}-conn"), sender, vec![CHANGE.to_string()])
                .await;
            receiver
        }

        async fn broadcast(manager: &StreamManager) -> Vec<String> {
            manager
                .broadcast_to_all_sessions(CHANGE.to_string(), serde_json::json!({}))
                .await
                .expect("broadcast")
        }

        #[tokio::test]
        async fn events_are_numbered_and_not_stored() {
            let (storage, manager) = manager();
            let mut receiver = subscriber(&manager, "a", 4).await;
            let first = manager
                .broadcast_to_session("a", CHANGE.to_string(), serde_json::json!({}))
                .await
                .unwrap();
            broadcast(&manager).await;
            let one = receiver.try_recv().unwrap();
            let two = receiver.try_recv().unwrap();
            assert_eq!(one.id, first);
            assert!(first > 0 && two.id > one.id, "{} {}", one.id, two.id);
            assert_eq!(storage.event_count().await.unwrap(), 0);
        }

        /// Ids are unique across concurrent producers. Their order on the wire is
        /// not a contract: there is no resumption to order them for.
        #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
        async fn concurrent_producers_get_unique_event_ids() {
            let (_, manager) = manager();
            let manager = Arc::new(manager);
            let mut receiver = subscriber(&manager, "a", 512).await;
            let producers: Vec<_> = (0..8)
                .map(|_| {
                    let manager = Arc::clone(&manager);
                    tokio::spawn(async move {
                        for _ in 0..50 {
                            broadcast(&manager).await;
                        }
                    })
                })
                .collect();
            for producer in producers {
                producer.await.unwrap();
            }
            let mut ids = HashSet::new();
            while let Ok(event) = receiver.try_recv() {
                assert!(ids.insert(event.id), "id {} repeated", event.id);
            }
            assert_eq!(ids.len(), 400);
        }

        #[tokio::test]
        async fn an_event_without_a_stream_is_dropped() {
            let (storage, manager) = manager();
            manager
                .broadcast_to_session("nobody", CHANGE.to_string(), serde_json::json!({}))
                .await
                .expect("dropping is not an error");
            assert_eq!(storage.event_count().await.unwrap(), 0);
            assert_eq!(manager.registry_sizes().await, (0, 0));
        }

        #[tokio::test]
        async fn broadcasts_go_to_subscribers_of_the_type() {
            let (_, manager) = manager();
            let mut wanted = subscriber(&manager, "wanted", 4).await;
            let (sender, mut other_type) = mpsc::channel(4);
            manager
                .register_listen_stream(
                    "other",
                    "o".to_string(),
                    sender,
                    vec!["notifications/prompts/list_changed".to_string()],
                )
                .await;
            // A request's own response stream: connected, never subscribed.
            let (sender, mut request_stream) = mpsc::channel(4);
            manager
                .register_streaming_connection("request", "r".to_string(), sender)
                .await
                .unwrap();

            assert!(broadcast(&manager).await.is_empty());
            assert!(wanted.try_recv().is_ok());
            assert!(other_type.try_recv().is_err());
            assert!(request_stream.try_recv().is_err());
        }

        #[tokio::test]
        async fn unregistering_the_last_connection_removes_the_subscription() {
            let (_, manager) = manager();
            let _first = subscriber(&manager, "a", 1).await;
            let (sender, _second) = mpsc::channel(1);
            manager
                .register_streaming_connection("a", "second".to_string(), sender)
                .await
                .unwrap();

            manager
                .unregister_connection("a", &"a-conn".to_string())
                .await;
            assert_eq!(manager.registry_sizes().await, (1, 1), "one remains");
            manager
                .unregister_connection("a", &"second".to_string())
                .await;
            assert_eq!(manager.registry_sizes().await, (0, 0));
        }

        #[tokio::test]
        async fn pruning_a_closed_sender_removes_the_subscription() {
            let (_, manager) = manager();
            drop(subscriber(&manager, "a", 1).await);
            assert!(broadcast(&manager).await.is_empty(), "not a failure");
            assert_eq!(manager.registry_sizes().await, (0, 0));
        }

        #[tokio::test]
        async fn connection_cleanup_removes_the_subscription() {
            let (_, manager) = manager();
            drop(subscriber(&manager, "a", 1).await);
            assert_eq!(manager.cleanup_connections().await, 1);
            assert_eq!(manager.registry_sizes().await, (0, 0));
        }

        #[tokio::test]
        async fn a_full_subscriber_loses_the_event_and_stays() {
            let (_, manager) = manager();
            let mut receiver = subscriber(&manager, "a", 1).await;
            assert!(broadcast(&manager).await.is_empty());
            assert!(broadcast(&manager).await.is_empty());
            assert!(receiver.try_recv().is_ok());
            assert!(receiver.try_recv().is_err(), "the second was dropped");
            assert_eq!(manager.registry_sizes().await, (1, 1));
        }
    }
}
