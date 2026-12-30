# ADR-042: The 2026-07-28 server and client run on turul-rt and turul-http

**Status:** Proposed. It becomes Accepted when the last path it replaces is deleted.
**Date:** 2026-12-29
**Release:** 0.5.0, an internal milestone. Nothing is published from it until performance qualification.
**Crates:** `turul-http-mcp-server`, `turul-mcp-server`, `turul-mcp-client`, `turul-mcp-oauth`, `turul-mcp-ext-tasks`, `turul-mcp-aws-lambda`
**Related:** ADR-021 (custom routes), ADR-028 (Tasks extension), ADR-031 (origin validation), ADR-032 (JWT validator), ADR-035 (Lambda), ADR-040 (wasm32 client), ADR-041 (stateless server)

## Context

The framework is written against tokio, hyper and reqwest, and their types are
in its public API: the server prelude re-exports `tokio`, `RouteHandler` takes
hyper types, `StreamManager` exposes tokio channels, and the client returns a
tokio receiver and a tokio mutex guard.

There is no shutdown. `McpServer::run` accepts connections until accepting
fails. When the process ends, running tools are cut off, a Tasks worker leaves
its task `working` for ever, and a `subscriptions/listen` stream ends without
the `SubscriptionsListenResult` that the schema defines for an orderly close.

Every request competes for the same workers, so a tool that computes for a long
time delays `tasks/cancel`.

[turul-rt](https://github.com/aussierobots/turul-rt) is a runtime contract with
a native and a Tokio backend. [turul-http](https://github.com/aussierobots/turul-http)
is an HTTP/1.1 and SSE transport on it.

## Decision

Applies to the `protocol-2026-07-28` build. The 2025-11-25 build stays on tokio
and hyper, unchanged. The JSON-RPC messages of 2026-07-28 change only where
sections 3 and 4 say so; the HTTP limits change as section 6 lists.

### 1. Dependencies, sockets and branches

- Library crates depend on `turul-rt-core`, `turul-http` and `turul-sse`. They
  name no backend. The application depends on the `turul-rt` facade and chooses
  one. Examples and tests are applications: they use `#[turul_rt::main]` and
  `#[turul_rt::test]`, because a runtime handle comes only from a turul runtime.
- A library cannot open a socket, since only the facade can. The application
  passes in what needs one: a listener to the server, an HTTP client to the client.
- Neither project is on crates.io, and Cargo cannot fetch their SHA-256
  repositories. `ci/turul-rt.rev` and `ci/turul-http.rev` hold exact revisions,
  `scripts/fetch-turul.sh` clones both into `.turul/`, which git ignores, and the
  workspace depends on them by path. `ci/turul-jwt-validator.rev` joins them in
  step 6, because its turul-http transport is unreleased and has to share our copy
  of turul-http.
- A crate with such a dependency cannot be published. The work therefore lives on
  the `feat/0.5.0` branch, with one pull request into it for each step. `main`
  stays on 0.4.x and can be released at any time; its fixes are merged forward.

### 2. Starting and owning

```rust
async McpServer::serve(self, listener: impl Acceptor) -> Result<RunningMcpServer>
async McpServer::start(self) -> Result<RunningMcpServer>   // an application with its own HTTP server
RunningMcpServer::{handler, local_addr, failed, shutdown}
```

- `build()` checks the configuration and starts nothing. `start()` takes the
  current `RuntimeHandle`, fails without one, and starts everything that runs in
  the background: the event dispatcher, the retention sweep and tool polling. It
  synchronises the tool registry before it returns.
  `serve` is `start` plus turul-http's server, so both ways of hosting get the
  same server. `handler()` implements `turul_http::Handler`.
- `RunningMcpServer` is the only owner of the root scope. Dropping it cancels
  everything and commits nothing. A handler that outlives it answers 503.
- On Lambda, `LambdaMcpServer::handler()` takes the current `RuntimeHandle`, fails
  without one, and starts the extensions' background work on a scope that the handler
  keeps. It does not call `start()`, which consumes the server and builds a handler
  Lambda does not use. The application uses `#[turul_rt::main(backend = "tokio")]`, and
  `run_streaming` creates no runtime. Each invocation, and the body it answers with,
  is polled inside the stored handle's context, because a task that `lambda_runtime`
  spawns does not carry one.
- The body of a streamed Lambda response fails with `turul_http::BodyError`: a custom
  route's body is the server's own body type, and no `hyper::Error` can be made of it.
- `run`, `run_with_sse_access`, `bind_address` and `listener` go on this build. The
  application binds the socket, so it knows the address before it serves.

| Work | Belongs to |
|---|---|
| A request, moved to another executor or not | the request: a client that disconnects cancels it |
| A notification from a client | the server, because its 202 ends the request first |
| Creating a task, and its worker | the server |

**Creating a task** is one unit on the server's scope: take an admission guard,
write the task, spawn the worker, record its handle, release the guard. The
request only waits for it. A client that disconnects halfway leaves a task that
runs, never one that is `working` with nobody working on it.

### 3. Shutdown

`RunningMcpServer::shutdown()` uses `McpServerBuilder::shutdown_grace` (default
30 s). The application decides when to call it; the framework installs no signal
handler.

**What the protocol requires.** MCP 2026-07-28 has no rule about stopping a server.
These bear on it:

- A server that ends a `subscriptions/listen` stream on its own answers the request
  with `SubscriptionsListenResult`, whose `_meta` names the subscription (the schema
  type; the subscriptions page says SHOULD).
- A client that closes a response stream has cancelled that request (Streamable HTTP,
  Cancellation: MUST). That holds during a shutdown too.
- The `notifications/cancelled` a server sends to end a listen stream is a stdio
  message (schema `CancelledNotification`), so this HTTP server sends none. The
  Cancellation page's introduction states its MUST without naming a transport; the
  schema is followed.
- Tasks extension: `completed`, `failed` and `cancelled` are terminal, and a failed
  task carries a JSON-RPC error.
- JSON-RPC 2.0: -32603 is an internal error, and the id is null where the request's
  id was not read.

**What the framework chooses.** Everything else below: the grace and the 10 s after
it, the messages, HTTP 503 (RFC 9110), failing unfinished tasks, not waiting for
input, and the 5 s for settling.

1. Admission closes: no task is created from here on. A call that needs one writes
   nothing to the store and gets -32603, "server shutting down", with HTTP 503 for a
   JSON reply and as the last message of a stream already open. A request whose body
   is still arriving gets 503 at once. At the same moment turul-http's
   `Server::shutdown` starts and runs beside the steps below, with the grace plus
   10 s, so that the last answers are written. It stops accepting, closes idle
   connections and lets requests in flight finish.
2. Every `subscriptions/listen` stream gets its `SubscriptionsListenResult` and
   ends.
3. Requests, notification handlers and Tasks workers have until the grace ends.
   A worker that waits for client input is cancelled whenever, in that time, the
   store says `input_required`; one whose answer has arrived runs on. Waiting for a
   person would only use up the grace.
4. The handler counts the requests and notification handlers it is running. When
   none is left, or the grace ends, it stops: a request still running is dropped and
   answered with the error of step 1, and every later request gets 503. The handles
   of workers still running are cancelled and awaited for 1 s, because cancelling
   takes effect only when the work next yields. A worker that is writing its outcome
   is not cancelled. One recorded after the grace, by a creation that was still
   running, is cancelled at once.
5. Each task whose worker was cancelled, or ended without its outcome being stored,
   becomes `failed`, with -32603 and the message "server shut down". The store
   refuses a change to a terminal task, so a result or a `tasks/cancel` that came
   first stays; a task that is terminal or gone needs nothing. Any other store error
   means the write was not taken, and it is made again every 500 ms. Waiting for
   creations, for outcomes being written and for these writes has 5 s together.
   Every task of this server that is not settled by then is logged by id.
6. `Server::shutdown` is awaited, the background loops stop, the scope is cancelled,
   and `shutdown` returns, within the grace plus 10 s.

A task that waits for input is failed, not left waiting, because only the worker
that asked can use the answer: another instance would accept `tasks/update` and
nothing would happen. turul-a2a leaves such a task alone, because there a new
message starts a new execution.

An application that hosts the handler stops its own HTTP server beside this call.
`shutdown` waits for the requests that server passed to the handler, and a handler
that outlives its `RunningMcpServer` answers 503. A custom route is the
application's: the HTTP server drains its requests, and they are not counted.

**The subscription id** keeps the JSON type of the request's id in the
acknowledgement, in every notification and in the result, as the schema's
`RequestId` requires. Today a numeric id 7 comes back as the string "7".

### 4. Delivery on response streams

- A notification about one request goes to that request's response with an awaited
  send on a bounded channel. A client that reads slowly slows its own tool; nothing
  is lost and memory does not grow. Today such a notification is dropped when 100
  are queued.
- The final result follows every notification whose send finished before the tool
  returned, without the 100 ms limit after which it can overtake them today. After the
  result the stream is closed. A later notification, such as one from a Tasks worker
  that still holds its request's context, is discarded without waiting.
- A request answered as JSON and a notification handler have no stream. Their
  notifications are discarded at once.
- An awaited send ends with an error when the client leaves, and after 30 s without
  progress, which cancels the request. The limit is the framework's own, because
  neither Lambda nor an application's own server has to have a write timeout. No send
  is awaited while the registry of streams is locked.
- A server-wide notification goes to each listener with `try_send`. A listener that
  does not keep up loses it and does not delay the others, as today.

### 5. Workload classes

The framework gives each request a `turul_rt_core::TaskClass` at dispatch. Nothing
has to be configured.

| Work | Class |
|---|---|
| `server/discover`, `tools/list`, `resources/list`, `resources/templates/list`, `prompts/list`, `tasks/get`, `tasks/update`, `tasks/cancel`, each when the framework's own handler serves it | `Control` |
| A tool's execution, in a `tools/call` or a Tasks worker | the class of its tool |
| Everything else: `resources/read`, `prompts/get`, `completion/complete`, extension methods, a handler the application registered under any name, notifications, custom routes | `User` |

- A tool's class is the first of `McpServerBuilder::tool_class(name, class)`,
  `McpServerBuilder::default_tool_class(class)`, and `User`. Only `User` and
  `Cpu` are accepted, and `build()` refuses another class or an unknown tool
  name. A class cannot be taken away from the first row.
- A tool that blocks calls `spawn_blocking` itself. The framework cannot see that
  a tool blocks.
- One function maps a method and a tool name to the class. The HTTP and Lambda
  paths use it.
- A request moves to another executor only when `RuntimeHandle::schedules(class)`
  says that the backend treats the class apart. Otherwise it runs where it was
  read, at no extra cost. It moves with the request's own scope, so closing the
  connection still cancels it, for a JSON reply as for a stream.
- The class applies from dispatch. Reading the body, middleware and token
  validation come before it and run as `User`, because the method is not known
  until the body is parsed and a request is not trusted until it is authenticated.
- For `tools/call` the class covers the tool's own execution. Looking the tool up,
  creating its task and answering stay where the request was read, so that a task
  is created while every compute worker is busy.
- The transport answers `subscriptions/listen` where it read it. The
  acknowledgement follows one registration in memory: there is nothing to move.

### 6. Server transport

The handler keeps these guarantees, whichever server hosts it:

- `Origin` is checked before the handler reads the body.
- A body is refused with 413 as soon as it passes `max_body_size`.
- Middleware, and with it token validation, runs before dispatch.
- `OPTIONS` is answered, `GET` and `DELETE` get 405 with `Allow`, and CORS headers go
  on every response of the handler, except where a custom route set its own.
- Nothing from a request reaches another one.

Custom routes keep every rule of ADR-021: an exact, case-sensitive path, the MCP
path first, the first registration wins, invalid paths are refused, the handler
receives the body as a stream, and Lambda uses the same registry.

`serve` sets turul-http's `Config`. The builder's `http_config` replaces all of it:

| Setting | Value | Today |
|---|---|---|
| `request_timeout` | none, because a tool may run longer than 30 s before its first byte | none |
| `max_body_bytes` | the larger of 8 MiB and `max_body_size`; it is the only limit of a custom route | none for a custom route |
| `max_connections` | none | none |
| `header_read_timeout` | 120 s, longer than the 90 s our client keeps an idle connection | none |
| `write_timeout`, `unread_body_timeout` | 30 s | none |
| Request head | 64 KiB | hyper's limits |

Replies that turul-http makes itself, for a request it refuses before the handler
sees it, carry no CORS headers.

### 7. Client transport

```rust
McpClientBuilder::http_client(Arc<dyn turul_http::HttpClient>)
```

- With it, the client uses turul-http, on either backend or wasm32. The application
  builds it, and with it the TLS roots and crypto provider. Without it, the client
  uses reqwest as today, which is the feature `reqwest`, on by default. The choice is
  made where the client is built and never by which features are compiled in. With
  neither, `build()` returns an error.
- HTTP/2, proxies, redirects and the 2024-11-05 `SseTransport` stay with reqwest.
- One copy of the protocol code stands on a private trait for the exchange. Only
  the exchange has two implementations.
- Spawning and timers follow the exchange: with `http_client`, the turul-rt handle that
  is current when the client is built; with reqwest, tokio, or the browser's on wasm32.
- The configured timeout covers the whole reply on both, except the body of a
  `subscriptions/listen` stream, which has no limit. turul-http's own deadline ends at
  the response head, so the client adds the rest.
- With turul-http a redirect is returned as an error, and proxy variables that are
  set produce a warning that they are not used.
- `ConnectionConfig`'s headers and user agent go with every request on both,
  behind the headers the transport sets. A URL that carries credentials is refused
  with `http_client`, which would not send them.
- On wasm32 the given client is not `Send`; the transport holds it in a
  `SendWrapper`, so that `McpClient` stays `Send` for the targets' one thread.

### 8. Public API

| Today | 0.5.0, on 2026-07-28 |
|---|---|
| `turul_mcp_server::prelude::tokio` | removed; an application names its own runtime |
| `RouteHandler::handle(Request<RouteBody>)` | the same method; `RouteBody` is `turul_http::Body`. On 2025-11-25 it stays the hyper body |
| `StreamManager`, `SessionConnections`, `ConnectionsMap`, `StreamableHttpHandler`, `StreamableResponse`, `HttpMcpServer::get_stream_manager`, the `json_rpc_responses` helpers, header helpers in `cors` and `protocol` | not public API: the Lambda crate reaches what it needs through one `#[doc(hidden)]` entry point |
| `SessionManager::{subscribe_all_session_events, get_session_event_receiver, start_cleanup_task}`, `McpSession::{event_sender, subscribe_events}`, `sse` and `mcp_session` broadcast types | compiled on 2025-11-25 only |
| `HttpMcpServer`, `HttpMcpServerBuilder`, `PreboundListener` | compiled on 2025-11-25 only |
| `ToolRegistry::start_polling`, which returns a tokio handle | started by `start()` |
| `SessionContext::should_log_sync`, which blocks a worker thread | removed; `should_log().await` |
| `McpClientBuilder::build() -> McpClient`, which panics on a bad setup | `McpClientResult<McpClient>` |
| `Transport::send_request_streaming`, `EventReceiver` | a boxed `Stream` of messages |
| `McpClient::stream_handler`, which returns a tokio `MutexGuard` | returns a guard that derefs to `StreamHandler`; it is where callbacks are registered |
| `StreamHandler::{set_receiver, set_response_sender, start}` | private |
| `McpClientError::Connection(reqwest::Error)` | removed; nothing produced it |

### 9. What still needs Tokio

| Part | Why |
|---|---|
| SQLite, PostgreSQL and DynamoDB stores | sqlx and the AWS SDK |
| `turul-mcp-aws-lambda` | `lambda_runtime` |
| `turul-mcp-oauth` with its default feature `jwks`, and the client's OAuth credentials | their key and token requests use reqwest |
| Client feature `reqwest`, except on wasm32, where it uses the browser's fetch | reqwest |

Each is isolated in its crate or feature. Used on another backend, `start()` or the
constructor returns an error that names the part and the backend to choose. None
may panic on the first request.

`turul-mcp-oauth` works without Tokio through `turul-jwt-validator`'s turul-http
transport. It gains `hardened_validator_with_transport`, which applies the same
settings and URI rule as `hardened_validator`. Its `aws_lc_rs` and `rust_crypto`
features then choose only the token signature backend, and `jwks`, on by default,
brings the reqwest transport, so nothing changes for a user of the defaults. TLS
uses AWS-LC with either.

## Order

Each step is one pull request into `feat/0.5.0` and leaves every suite passing.
Tokio baselines are recorded before step 1. Rollback is reverting the pull request.

1. On tokio: section 4, the subscription id, creating a task as one unit, and the rows
   of section 8 that need no new dependency.
2. Pins. `start`, `serve`, `handler`, `RouteBody`, ownership and shutdown, on the Tokio
   backend. Tests, examples and Lambda move to `turul_rt`'s attributes.
3. Classes.
4. Client transport.
5. Native backend for the in-memory server and the client; the errors of section 9.
6. OAuth on turul-http's transport.
7. Comparison with the recorded baselines.

## Alternatives considered

- **Merge into `main` step by step.** `main` could not be released, not even for a
  security fix, until turul-rt and turul-http are published.
- **Let the libraries depend on the facade.** `bind_address` could stay, but a
  library would then choose a backend for its application.
- **Choose the client's HTTP stack by feature.** Cargo unifies features, so another
  dependency could move a native application onto reqwest unnoticed.
- **Commit the failure at shutdown before cancelling.** A worker that finishes in
  between would lose its result.
- **Drop reqwest.** Users who need HTTP/2 or a proxy would lose a working client.
- **A class attribute on the tool macros.** The class depends on the deployment
  more than on the tool. It can be added without breaking anything.

## Consequences

- An application's `main`, custom routes and any code that names the items in
  section 8 change. CHANGELOG carries the migration notes.
- A task no longer stays `working` after an orderly restart. After a crash it
  still does, until the retention sweep.
- A slow reader now holds back its own tool, which ends when the client leaves or
  the write times out.
- The minimum Rust version becomes 1.94.

## Required tests

1. The 2026-07-28 wire suites keep their assertions, except for the subscription id's
   type, on the Tokio backend and, for the in-memory server, on native. How a test
   starts its server may change.
2. Shutdown, for `serve` and for an application's own HTTP server:
   - a request that finishes in the grace gets its answer; one that does not is cancelled;
   - a listener reads its `SubscriptionsListenResult` as the last message;
   - a running task that finishes keeps its result; one that does not is `failed`;
   - a worker that waits, before the grace or during it, is `failed` without using it up,
     and one whose answer arrived finishes;
   - no task is created after admission closes;
   - a refused creation gives -32603 for a JSON reply and for a stream, and writes nothing;
   - `shutdown` returns in bounded time when a tool never yields and when the store hangs
     while a task is created, finished or failed, and logs the tasks it could not settle.
3. A client that disconnects while a task is being written leaves a task that completes.
4. A notification's handler finishes after its 202.
5. A client that reads slowly gets every progress notification, in order and before the
   result; memory stays bounded; a slow listener does not delay another. A client that
   never reads and never leaves is cut off after the limit. A `CreateTaskResult` does not
   wait for its task, and a tool answered as JSON is not held by its notifications.
6. The subscription id has the request id's type, number and string, in all three places.
7. Every registered method has its class, checked against the list of registered
   methods, so that a new one cannot be left out unnoticed. A handler the application
   registered over `tools/list` is `User`.
8. With compute workers configured, `tasks/cancel` and `tasks/get` are answered
   while every compute worker is busy. On a backend that schedules no class apart,
   no request is moved.
9. Closing the connection of a moved request cancels it, for JSON and for a stream.
10. The guarantees and every setting of section 6; a custom route on the server and
    on Lambda.
11. The client over https with turul-http, its timeout during a stalled body, and a
    listen stream that outlives the timeout.
    Both exchanges pass one suite.
12. Each part in section 9 returns its error on the native backend.
13. No public item of the 2026-07-28 build names a tokio, hyper or reqwest type,
    except in the parts in section 9.

## Revision log

- **2026-12-29**: Proposed, and revised after review: the application passes sockets
  and HTTP clients in; one owner for start and shutdown; admission for task creation;
  awaited delivery for request notifications; the subscription id's type. Revised again:
  bounds for every wait in shutdown, Lambda's start, and the client's timers.
- **2026-12-29**: Lambda as built: the handler starts the background work itself, and
  the streamed body's error type changes.
- **2026-12-29**: Shutdown as built. What the protocol requires is separated from what
  the framework chooses. A request still arriving is refused at once; the handler
  counts what it is running, which `shutdown` waits on for both ways of hosting; a
  task write the store does not take is made again within the 5 s.
- **2026-12-29**: Classes as built. A `tools/call` takes its tool's class for the
  execution only, and the `subscriptions/listen` acknowledgement is not moved.
- **2026-12-29**: Client transport as built: `http_client`, the `reqwest` feature
  and a fallible `build()`. Configured headers and URL credentials are decided for
  the turul-http exchange.
- **2026-12-29**: Client public API as built. `stream_handler` stays public, since it
  is the only way to register request and connection callbacks. `Connection` is
  removed. Streams are read as they are asked for, so dropping one closes its
  reply, and a reply is read to its end after its response so that the connection
  is used again.
- **2026-12-29**: Public API as built. The HTTP server crate's internals are
  `#[doc(hidden)]` modules rather than one entry point, since the Lambda crate
  builds on them as they are. `start_cleanup_task`, which Lambda calls, and
  `McpSession::event_sender` are hidden too. `scripts/check-public-api-types.py`
  holds required test 13.
  The errors of section 9 are built: each store on construction, the client's
  reqwest parts on `connect`, and `hardened_validator` when called inside a
  turul-rt runtime that is not Tokio's, since it may be built before any runtime.
- **2026-12-29**: OAuth on turul-http's transport, as section 9 describes;
  `ci/turul-jwt-validator.rev` pins the validator.
- **2026-12-29**: Keepalive and listener backlog are turul-rt's. An application
  that wants a silent subscriber released sets `accept_user_timeout` when it binds;
  the server takes its listener as given.
  Task creation runs where it is awaited and is spawned only if its request is
  dropped.
- **2026-12-30**: turul-http leaves `request_timeout` off by default. `serve` already set none;
  a builder's `http_config` that starts from turul-http's default now has none too.
- **2026-12-30**: native workers steal half a queue by default with the pinned turul-rt,
  which closes the streamed-call shortfall measured on 2026-12-29.
