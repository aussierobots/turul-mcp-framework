//! `resources/read` keeps nothing from one request to the next. Every 2026-07-28 request has a
//! session id of its own, so anything filed under it stays for the life of the process.
#![cfg(feature = "protocol-2026-07-28")]

use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicIsize, Ordering};

use async_trait::async_trait;
use serde_json::{Value, json};
use turul_mcp_server::prelude::*;

/// The system allocator, counting the bytes in use.
struct Counting;

static IN_USE: AtomicIsize = AtomicIsize::new(0);

// SAFETY: every call goes to `System` unchanged.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        IN_USE.fetch_add(layout.size() as isize, Ordering::Relaxed);
        unsafe { System.alloc(layout) }
    }
    unsafe fn dealloc(&self, pointer: *mut u8, layout: Layout) {
        IN_USE.fetch_sub(layout.size() as isize, Ordering::Relaxed);
        unsafe { System.dealloc(pointer, layout) }
    }
}

#[global_allocator]
static ALLOCATOR: Counting = Counting;

struct Note;

impl HasResourceMetadata for Note {
    fn name(&self) -> &str {
        "note"
    }
}
impl HasResourceDescription for Note {}
impl HasResourceUri for Note {
    fn uri(&self) -> &str {
        "file:///note.txt"
    }
}
impl HasResourceMimeType for Note {}
impl HasResourceSize for Note {}
impl HasResourceAnnotations for Note {}
impl HasResourceMeta for Note {}
impl HasIcons for Note {}

#[async_trait]
impl McpResource for Note {
    async fn read(
        &self,
        _params: Option<Value>,
        _session: Option<&SessionContext>,
    ) -> McpResult<Vec<turul_mcp_protocol::resources::ResourceContent>> {
        Ok(vec![turul_mcp_protocol::resources::ResourceContent::text(
            "file:///note.txt",
            "note",
        )])
    }
}

#[tokio::test]
async fn reading_a_resource_keeps_nothing_about_the_request() {
    let server = McpServer::builder()
        .name("resource-read-memory")
        .version("0.4.0")
        .resource(Note)
        .build()
        .expect("build server");
    let dispatcher = server.transport_parts().dispatcher;
    let request: turul_rpc::JsonRpcRequest = serde_json::from_value(json!({
        "jsonrpc": "2.0", "id": 1, "method": "resources/read",
        "params": { "uri": "file:///note.txt", "_meta": {
            "io.modelcontextprotocol/protocolVersion": "2026-07-28",
            "io.modelcontextprotocol/clientInfo": { "name": "test", "version": "1" },
            "io.modelcontextprotocol/clientCapabilities": {}
        } }
    }))
    .expect("a request");

    let read = async |number: u32| {
        let session = turul_rpc::SessionContext {
            session_id: format!("{number:032}"),
            metadata: Default::default(),
            broadcaster: None,
            timestamp: 0,
            extensions: Default::default(),
        };
        let response = dispatcher
            .handle_request_with_context(request.clone(), session)
            .await;
        assert!(
            matches!(response, turul_rpc::JsonRpcResponse::Success(_)),
            "{response:?}"
        );
    };

    // Whatever the first calls set up once is in place before the count starts.
    for number in 0..1_000 {
        read(number).await;
    }
    let before = IN_USE.load(Ordering::Relaxed);
    for number in 1_000..21_000 {
        read(number).await;
    }
    let kept = IN_USE.load(Ordering::Relaxed) - before;
    assert!(kept < 1 << 20, "{kept} bytes kept after 20,000 reads");
}
