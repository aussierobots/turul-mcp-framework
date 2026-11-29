//! A session storage backend that records every operation, for tests that
//! assert which operations a server performs. Included by `#[path]` from the
//! test targets that need it.

use std::sync::Mutex;
use std::time::SystemTime;

use async_trait::async_trait;
use serde_json::Value;
use turul_mcp_session_storage::{
    InMemorySessionStorage, SessionInfo, SessionStorage, SessionStorageError, SseEvent,
};

/// Delegates to an in-memory backend and records the name of each operation.
/// `backend_name` is a static label and is not recorded.
#[derive(Default)]
pub struct RecordingStorage {
    inner: InMemorySessionStorage,
    calls: Mutex<Vec<&'static str>>,
}

impl RecordingStorage {
    fn record(&self, call: &'static str) {
        self.calls.lock().unwrap().push(call);
    }

    /// The operations performed so far, in order.
    pub fn calls(&self) -> Vec<&'static str> {
        self.calls.lock().unwrap().clone()
    }
}

type Stored<T> = Result<T, SessionStorageError>;
type Capabilities = turul_mcp_protocol::ServerCapabilities;

#[async_trait]
impl SessionStorage for RecordingStorage {
    type Error = SessionStorageError;

    fn backend_name(&self) -> &'static str {
        "recording"
    }
    async fn create_session(&self, c: Capabilities) -> Stored<SessionInfo> {
        self.record("create_session");
        self.inner.create_session(c).await
    }
    async fn create_session_with_id(&self, id: String, c: Capabilities) -> Stored<SessionInfo> {
        self.record("create_session_with_id");
        self.inner.create_session_with_id(id, c).await
    }
    async fn get_session(&self, id: &str) -> Stored<Option<SessionInfo>> {
        self.record("get_session");
        self.inner.get_session(id).await
    }
    async fn update_session(&self, info: SessionInfo) -> Stored<()> {
        self.record("update_session");
        self.inner.update_session(info).await
    }
    async fn set_session_state(&self, id: &str, key: &str, value: Value) -> Stored<()> {
        self.record("set_session_state");
        self.inner.set_session_state(id, key, value).await
    }
    async fn get_session_state(&self, id: &str, key: &str) -> Stored<Option<Value>> {
        self.record("get_session_state");
        self.inner.get_session_state(id, key).await
    }
    async fn remove_session_state(&self, id: &str, key: &str) -> Stored<Option<Value>> {
        self.record("remove_session_state");
        self.inner.remove_session_state(id, key).await
    }
    async fn delete_session(&self, id: &str) -> Stored<bool> {
        self.record("delete_session");
        self.inner.delete_session(id).await
    }
    async fn list_sessions(&self) -> Stored<Vec<String>> {
        self.record("list_sessions");
        self.inner.list_sessions().await
    }
    async fn store_event(&self, id: &str, event: SseEvent) -> Stored<SseEvent> {
        self.record("store_event");
        self.inner.store_event(id, event).await
    }
    async fn get_events_after(&self, id: &str, after: u64) -> Stored<Vec<SseEvent>> {
        self.record("get_events_after");
        self.inner.get_events_after(id, after).await
    }
    async fn get_recent_events(&self, id: &str, limit: usize) -> Stored<Vec<SseEvent>> {
        self.record("get_recent_events");
        self.inner.get_recent_events(id, limit).await
    }
    async fn delete_events_before(&self, id: &str, before: u64) -> Stored<u64> {
        self.record("delete_events_before");
        self.inner.delete_events_before(id, before).await
    }
    async fn expire_sessions(&self, older_than: SystemTime) -> Stored<Vec<String>> {
        self.record("expire_sessions");
        self.inner.expire_sessions(older_than).await
    }
    async fn session_count(&self) -> Stored<usize> {
        self.record("session_count");
        self.inner.session_count().await
    }
    async fn event_count(&self) -> Stored<usize> {
        self.record("event_count");
        self.inner.event_count().await
    }
    async fn maintenance(&self) -> Stored<()> {
        self.record("maintenance");
        self.inner.maintenance().await
    }
}
