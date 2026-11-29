# ADR-041: The 2026-07-28 build never touches session storage

**Status:** Accepted
**Date:** 2026-11-29
**Crates:** `turul-mcp-session-storage` (`REQUEST_STATE_EXTENSION`, `METADATA_KEY_PREFIX`), `turul-http-mcp-server` (`StreamableHttpHandler`, `StreamManager`, the request-scoped `SessionView`, `HttpMcpServer`), `turul-mcp-server` (`SessionContext`, `SessionEventDispatcher`, `SessionManager::broadcast_event`), `turul-mcp-aws-lambda` (its event dispatcher and cold start)
**Related:** ADR-023 (tool change notifications), ADR-027 (targeting 2026-07-28)

## Context

MCP 2026-07-28 Streamable HTTP removes protocol sessions (`Mcp-Session-Id`,
`initialize`, GET streams, resumption). It separates notifications about one
request, which travel on that request's response stream, from change
notifications, which travel on a `subscriptions/listen` stream
(<https://modelcontextprotocol.io/specification/2026-07-28/basic/transports/streamable-http>).

This framework requires more than the specification: on this build it keeps no
session anywhere. It did not:

- every dispatched request created a record in session storage, and nothing
  deleted it;
- middleware state, tool state and request notifications were written to it;
- server-wide notifications enumerated every stored session, storing an event
  for every request the server had ever handled;
- three cleanup tasks scanned storage from startup.

With persistent storage each request cost writes that were never read.

## Decision

Applies to the `protocol-2026-07-28` build. The 2025-11-25 build is unchanged.

Session storage and replay go. **SSE stays**: an open response stream needs no
stored session. The specification page above defines what is kept:

| Mechanism | 2026-07-28 |
|---|---|
| SSE response to a `POST`: progress, logs, then the result | kept |
| SSE response to `subscriptions/listen`: the subscribed changes | kept |
| Closing a response stream cancels that request | kept |
| Standalone `GET` stream, `DELETE` | removed, answered 405 |
| Protocol sessions, `Mcp-Session-Id` | removed; an inbound header is ignored |
| Resumption with `Last-Event-ID` | not supported; the header is ignored |

### 1. Boundary

The framework performs **no `SessionStorage` operation** from any of these:

| Entry point | |
|---|---|
| HTTP `POST` | requests, notifications, `subscriptions/listen` |
| HTTP `GET`, `DELETE` | answered 405 |
| Lambda | `handle()`, `handle_streaming()` |
| Startup | `McpServer::run`, `run_with_sse_access`, Lambda `handler()` |
| Background | no session cleanup task is started (`SessionManager::start_cleanup_task` from both servers, `HttpMcpServer::start_session_cleanup`) |
| Broadcast | `SessionManager::broadcast_event`, `NotificationBroadcaster::broadcast_to_all_sessions` |
| Statistics | `HttpMcpServer::get_stats` and `StreamManager::get_stats` report 0 stored sessions and 0 events |

`SessionStorage::backend_name`, a static label, may still be read.

**Outside the guarantee**: public operations that act on storage only when the
application itself calls them. The framework calls none of them on this build.

- `SessionManager`'s session, state, count, context and cleanup operations
  (reached through `McpServer::transport_parts().session_manager`).
- `StreamManager::handle_sse_connection` and `create_post_sse_stream`, the
  legacy `SessionMcpHandler`, and `StorageBackedSessionView`. No entry point
  above reaches them.
- Whatever a backend does on its own when constructed (the SQLite and
  PostgreSQL backends start a cleanup task; DynamoDB may create tables).

`McpServerBuilder::with_session_storage` and `LambdaMcpServerBuilder::storage`
remain. A backend given to them is not used by the framework, and `build()`
logs one warning saying so. The Lambda presets `development_config` and
`production_config` set up no storage on this build.

### 2. Request identity

`StreamableHttpHandler` mints a UUID v7 per dispatched message. It is the
`SessionContext::session_id` and the key in the in-memory stream registry. It
is never stored, never sent to the client, and never read from the request.

### 3. Request state

- A request's state is owned by its `SessionContext` **and that context's
  clones**. It lasts as long as one of them is held, so a task worker that
  keeps the context sees the same state in every round. No other request ever
  sees it. `is_initialized` is `false`, as before.
- **Metadata** is state under `METADATA_KEY_PREFIX` (`__meta__:`), as
  `SessionContext`'s `SessionView` already reads it.
- **Middleware** gets a request-scoped `SessionView`. It reads its own writes.
  `SessionInjection` state and metadata are applied after `before_dispatch`,
  so injection wins over a view write to the same key, as before.
- **Bridge.** `turul_rpc::SessionContext` carries only JSON, so the transport
  puts the state map into the request extensions under
  `REQUEST_STATE_EXTENSION`. It inserts it after middleware has run,
  replacing anything stored under that key. `turul-mcp-server` removes that
  key, and only that key, when it builds the `SessionContext`; a value that is
  not an object is discarded. Clients cannot reach extensions: headers and
  body go to metadata and params. Other extensions (OAuth claims,
  input-required retry values) pass through unchanged.

### 4. Delivery and subscriptions

- `StreamManager` delivers to live connections only and stores nothing. It
  numbers events from an in-process counter, so SSE frames keep their `id:`.
  Ids are unique per instance. Concurrent producers may put them on the wire out
  of numeric order: with no resumption, order is not a contract.
- An event for a request with no live stream is dropped.
- A **subscriber** is a `subscriptions/listen` stream: a registry entry with a
  subscription and a connection.
- A stream's connection and subscription are written together
  (`StreamManager::register_listen_stream`), so no subscription exists without a
  connection. `StreamManager::subscribe_to_notifications`, which writes a
  subscription alone, and `unsubscribe_from_notifications` are not part of this
  build; 2025-11-25 keeps both. The handler owns the entry until the response body is dropped.
  Cancelling the handler at any await, even where no cleanup task can run, or a
  client disconnecting even if nothing is ever broadcast again, leaves nothing
  behind.
- A subscription is also removed with its last connection on
  `unregister_connection`, when a closed sender is pruned, and in
  `cleanup_connections`. Registration cannot fail on this build.
- **Shutdown boundary.** Removal on drop runs as a task on the serving runtime.
  If that task never runs (the runtime is shutting down, or the body is dropped
  outside it), the entry holds a closed sender, so nothing is delivered to it,
  and the next broadcast it asked for removes it. `cleanup_connections` also
  does, if the application calls it; the framework does not.
- Lambda does not serve `subscriptions/listen`, so it has no subscribers: its
  broadcasts succeed and deliver to nobody.

### 5. Server-wide notifications

One awaited flow:

```
SessionManager::broadcast_event(Custom)
  -> SessionEventDispatcher::dispatch_to_subscribers   (HTTP and Lambda adapters)
  -> StreamManager::broadcast_to_all_sessions
NotificationBroadcaster::broadcast_to_all_sessions
  -> StreamManager::broadcast_to_all_sessions
```

- `dispatch_to_subscribers` is a new required method of
  `SessionEventDispatcher` on this build. `dispatch_to_session` stays, for an
  application that addresses one live stream.
- The dispatcher is installed by `McpServer::run`, `run_with_sse_access` and
  the Lambda handler, whatever the GET SSE flag (`.sse()`) says: that flag
  governs a stream this revision does not have.
- Only subscribers that asked for the type receive it. The per-URI filter on
  `resources/updated` and the `taskIds` filter on `notifications/tasks` stay at
  the listen stream. A request's own response stream receives nothing from a
  broadcast.
- No subscriber: success. A disconnected subscriber: pruned, success. A
  subscriber whose buffer is full: it loses that event, a warning is logged,
  success.
- The observer channels of `SessionManager` are unchanged and deliver nothing
  to clients.

## Not changed

- Cross-instance delivery: a stream only ever received events from the instance
  holding it. Instances coordinate tool changes through `ServerStateStorage`
  (ADR-023).
- Custom routes and task stores.
- **Known gap, to be fixed separately:** `SessionContext::notify_tools_changed`,
  `notify_resources_changed` and `notify_resource_updated` still send on the
  caller's own response stream. The specification puts change notifications on
  subscription streams only, so this ADR does not claim full notification
  compliance.

## Tests

Storage assertions use one recording backend,
`turul-mcp-session-storage/tests/support/recording_storage.rs`, included by the
server and Lambda test targets. "server" is
`turul-mcp-server/tests/no_session_storage_2026.rs`; "lambda" is
`turul-mcp-aws-lambda/tests/stateless_session_2026_07_28.rs`.

| Decision | Test |
|---|---|
| 1 startup and cleanup | server `startup_calls_no_storage`; lambda `buffered_and_streaming_requests_call_no_storage` |
| 1 requests, notifications, GET, DELETE | server `requests_call_no_storage`, `a_notification_calls_no_storage`, `get_and_delete_call_no_storage` |
| 1 statistics | server `statistics_report_nothing_stored` |
| 2 identity, no header | server `each_request_has_its_own_unsent_identity` |
| response streams and cancellation kept | server `progress_and_logs_reach_the_request_stream`; `streaming_e2e_2026.rs`; `cancellation_2026.rs` |
| 3 state, metadata, precedence, bridge | server `request_state_does_not_carry_to_the_next_request`, `concurrent_requests_have_separate_state`, `middleware_state_cannot_be_forged` |
| 3 deferred reads, malformed bridge value, retained clone | `session.rs::request_state_tests` |
| 4 delivery, ids | server `progress_and_logs_reach_the_request_stream`; `stream_manager.rs::concurrent_producers_get_unique_event_ids` |
| 4 cleanup | server `a_disconnected_listener_is_removed_without_a_broadcast` (the connection); `streamable_http.rs::listen_registration_tests` (cancellation, unread response, shutdown boundary); `stream_manager.rs` unit tests |
| Lambda wire bytes, through `run_streaming_with` and the runtime serializer | `turul-mcp-aws-lambda/tests/streaming_wire_bytes_2026.rs` |
| Lambda serves no `subscriptions/listen` | `subscriptions_listen_refused.rs` |
| 5 broadcaster path, fan-out, filtering | server `broadcasts_reach_subscribers_only` |
| 5 `broadcast_event` path | server `broadcast_event_reaches_subscribers`, `broadcast_event_reaches_subscribers_under_run_with_sse_access`, `broadcast_event_reaches_subscribers_with_get_sse_off`, `broadcast_event_with_no_subscriber_succeeds` |
| 5 tool changes | server `tool_changes_reach_subscribers` (`dynamic-tools`); `tool_registry.rs` unit tests |
| 5 URI and task filters | `subscriptions_listen_2026.rs`; `ext_tasks_2026.rs::task_notifications_ride_listen_filtered_by_task_id` |
| input-required retries, log gating | `mrtr_2026.rs`, `log_gating_2026.rs` |
| 2025-11-25 unchanged | `ci-gates.sh opt-in-2025`, including `event_dispatcher_persistence.rs` |

## Consequences

- Breaking for an out-of-tree `SessionEventDispatcher` on this build, which
  must add `dispatch_to_subscribers`. It ships as a patch.
- A tool can no longer expect state from an earlier request. It never received
  it: each request already had a new session.

## Revision log

- **2026-11-29**: Initial.
- **2026-11-29**: Revised after two design reviews: the boundary is listed by
  entry point; the broadcast flow, trait change and outcomes are specified;
  metadata, clones and the bridge key are defined; subscription removal is
  required on every path; each decision names its test.
- **2026-11-29**: Revised after the implementation review: the entry is owned
  from before its first write; the shutdown boundary, event-id ordering and
  Lambda's lack of subscribers are stated; the dispatcher is installed on every
  entry point; the notification helpers are recorded as a known gap.
  Revert-and-fail: a state map shared between requests, a bridge key left in
  the extensions, subscriptions kept after their last connection, a broadcast
  ignoring the filter, an inert drop guard and a started cleanup task each fail
  their tests.
- **2026-11-29**: Connection and subscription are written together, so a
  cancelled registration leaves nothing where no cleanup task can run;
  `subscribe_to_notifications` is removed. The Lambda wire test runs
  `run_streaming_with` against a stand-in Runtime API. Revert-and-fail: a
  two-step registration and an added session header each fail their tests.
- **2026-11-29**: After the final review: `unsubscribe_from_notifications` is
  removed; the Lambda presets set up no storage; the examples that demonstrate
  session storage build on 2025-11-25; the cleanup backstop is stated as
  application-called.
- **2026-11-29**: The two subscription methods are removed from this build only;
  2025-11-25 keeps them.
