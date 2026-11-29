//! `SessionView` adapter for `BoxedSessionStorage`.
//!
//! Provides a SessionView implementation that bridges between middleware
//! and the session storage backend. This allows middleware to read/write
//! session state without needing to know about storage implementation details.

use async_trait::async_trait;
use serde_json::Value;
use std::sync::Arc;
use turul_mcp_session_storage::{BoxedSessionStorage, METADATA_KEY_PREFIX, SessionView};

/// Implements `SessionView` on top of `BoxedSessionStorage`.
///
/// This adapter implements the SessionView trait by delegating to the underlying
/// session storage backend. It handles:
/// - Reading/writing session state
/// - Reading/writing session metadata (with `__meta__:` prefix)
/// - Error conversion from storage errors to String
///
/// # Architecture
///
/// ```text
/// Middleware → SessionView → StorageBackedSessionView → BoxedSessionStorage
/// ```
///
/// # Examples
///
/// ```rust,no_run
/// use std::sync::Arc;
/// use turul_mcp_session_storage::InMemorySessionStorage;
/// use turul_http_mcp_server::middleware::StorageBackedSessionView;
///
/// # async fn example() {
/// let storage = Arc::new(InMemorySessionStorage::new());
/// let session_id = "test-session-123".to_string();
///
/// // Create adapter
/// let session_view = StorageBackedSessionView::new(session_id, storage);
///
/// // Middleware can now use SessionView trait methods
/// // session_view.get_state("key").await
/// # }
/// ```
pub struct StorageBackedSessionView {
    session_id: String,
    storage: Arc<BoxedSessionStorage>,
}

impl StorageBackedSessionView {
    /// Creates a session view adapter for `session_id` over `storage`.
    ///
    /// # Parameters
    ///
    /// - `session_id`: The session ID to operate on
    /// - `storage`: The storage backend to delegate to
    pub fn new(session_id: String, storage: Arc<BoxedSessionStorage>) -> Self {
        Self {
            session_id,
            storage,
        }
    }
}

#[async_trait]
impl SessionView for StorageBackedSessionView {
    fn session_id(&self) -> &str {
        &self.session_id
    }

    async fn get_state(&self, key: &str) -> Result<Option<Value>, String> {
        let session = self
            .storage
            .get_session(&self.session_id)
            .await
            .map_err(|e| format!("Failed to get session: {}", e))?;

        Ok(session.and_then(|s| s.state.get(key).cloned()))
    }

    async fn set_state(&self, key: &str, value: Value) -> Result<(), String> {
        let mut session = self
            .storage
            .get_session(&self.session_id)
            .await
            .map_err(|e| format!("Failed to get session: {}", e))?
            .ok_or_else(|| format!("Session '{}' not found", self.session_id))?;

        session.state.insert(key.to_string(), value);

        session.last_activity = chrono::Utc::now().timestamp_millis() as u64;

        self.storage
            .update_session(session)
            .await
            .map_err(|e| format!("Failed to update session: {}", e))
    }

    async fn get_metadata(&self, key: &str) -> Result<Option<Value>, String> {
        // Metadata is stored in session.metadata with __meta__: prefix for consistency
        // with turul-mcp-server's SessionContext pattern
        let prefixed_key = format!("{METADATA_KEY_PREFIX}{key}");

        let session = self
            .storage
            .get_session(&self.session_id)
            .await
            .map_err(|e| format!("Failed to get session: {}", e))?;

        Ok(session.and_then(|s| s.metadata.get(&prefixed_key).cloned()))
    }

    async fn set_metadata(&self, key: &str, value: Value) -> Result<(), String> {
        // Metadata is stored in session.metadata with __meta__: prefix
        let prefixed_key = format!("{METADATA_KEY_PREFIX}{key}");

        let mut session = self
            .storage
            .get_session(&self.session_id)
            .await
            .map_err(|e| format!("Failed to get session: {}", e))?
            .ok_or_else(|| format!("Session '{}' not found", self.session_id))?;

        session.metadata.insert(prefixed_key, value);

        session.last_activity = chrono::Utc::now().timestamp_millis() as u64;

        self.storage
            .update_session(session)
            .await
            .map_err(|e| format!("Failed to update session: {}", e))
    }
}

/// The `SessionView` of one request on 2026-07-28. State and metadata are held
/// in memory, in the form the handler's context reads them.
#[cfg(feature = "protocol-2026-07-28")]
pub(crate) struct RequestScopedSessionView {
    session_id: String,
    state: std::sync::Mutex<serde_json::Map<String, Value>>,
}

#[cfg(feature = "protocol-2026-07-28")]
impl RequestScopedSessionView {
    pub(crate) fn new(session_id: String) -> Self {
        Self {
            session_id,
            state: Default::default(),
        }
    }

    /// The state written through this view, metadata under its prefix.
    pub(crate) fn into_state(self) -> serde_json::Map<String, Value> {
        self.state
            .into_inner()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn state(&self) -> std::sync::MutexGuard<'_, serde_json::Map<String, Value>> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

#[cfg(feature = "protocol-2026-07-28")]
#[async_trait]
impl SessionView for RequestScopedSessionView {
    fn session_id(&self) -> &str {
        &self.session_id
    }

    async fn get_state(&self, key: &str) -> Result<Option<Value>, String> {
        Ok(self.state().get(key).cloned())
    }

    async fn set_state(&self, key: &str, value: Value) -> Result<(), String> {
        self.state().insert(key.to_string(), value);
        Ok(())
    }

    async fn get_metadata(&self, key: &str) -> Result<Option<Value>, String> {
        self.get_state(&format!("{METADATA_KEY_PREFIX}{key}")).await
    }

    async fn set_metadata(&self, key: &str, value: Value) -> Result<(), String> {
        self.set_state(&format!("{METADATA_KEY_PREFIX}{key}"), value)
            .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use turul_mcp_protocol::ServerCapabilities;
    use turul_mcp_session_storage::{BoxedSessionStorage, InMemorySessionStorage};

    #[tokio::test]
    async fn test_session_view_state() {
        let storage: Arc<BoxedSessionStorage> = Arc::new(InMemorySessionStorage::new());

        let session_info = storage
            .create_session(ServerCapabilities::default())
            .await
            .unwrap();

        let session_id = session_info.session_id.clone();

        let view = StorageBackedSessionView::new(session_id.clone(), Arc::clone(&storage));

        assert_eq!(view.get_state("key1").await.unwrap(), None);

        view.set_state("key1", json!("value1")).await.unwrap();
        assert_eq!(view.get_state("key1").await.unwrap(), Some(json!("value1")));

        view.set_state("key2", json!({"nested": "object"}))
            .await
            .unwrap();
        assert_eq!(
            view.get_state("key2").await.unwrap(),
            Some(json!({"nested": "object"}))
        );
    }

    #[tokio::test]
    async fn test_session_view_metadata() {
        let storage: Arc<BoxedSessionStorage> = Arc::new(InMemorySessionStorage::new());

        let session_info = storage
            .create_session(ServerCapabilities::default())
            .await
            .unwrap();

        let session_id = session_info.session_id.clone();
        let view = StorageBackedSessionView::new(session_id.clone(), Arc::clone(&storage));

        assert_eq!(view.get_metadata("meta1").await.unwrap(), None);

        view.set_metadata("meta1", json!("metadata_value"))
            .await
            .unwrap();
        assert_eq!(
            view.get_metadata("meta1").await.unwrap(),
            Some(json!("metadata_value"))
        );

        // Verify metadata is stored with __meta__: prefix in underlying storage
        let session = storage.get_session(&session_id).await.unwrap().unwrap();
        assert_eq!(
            session.metadata.get("__meta__:meta1"),
            Some(&json!("metadata_value"))
        );
    }

    #[tokio::test]
    async fn test_session_view_session_id() {
        let storage: Arc<BoxedSessionStorage> = Arc::new(InMemorySessionStorage::new());
        let session_info = storage
            .create_session(ServerCapabilities::default())
            .await
            .unwrap();

        let view =
            StorageBackedSessionView::new(session_info.session_id.clone(), Arc::clone(&storage));

        assert_eq!(view.session_id(), &session_info.session_id);
    }

    #[tokio::test]
    async fn test_session_view_nonexistent_session() {
        let storage: Arc<BoxedSessionStorage> = Arc::new(InMemorySessionStorage::new());
        let view = StorageBackedSessionView::new("nonexistent".to_string(), Arc::clone(&storage));

        // Getting state from nonexistent session returns None
        assert_eq!(view.get_state("key").await.unwrap(), None);

        // Setting state on nonexistent session fails
        let result = view.set_state("key", json!("value")).await;
        assert!(result.is_err());
        assert!(result.unwrap_err().contains("not found"));
    }
}
