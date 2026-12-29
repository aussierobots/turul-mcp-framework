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
and hyper, unchanged. The wire behaviour of 2026-07-28 changes only where
section 3 says so.

### 1. Dependencies and branches

- Library crates depend on `turul-rt-core`, `turul-http` and `turul-sse`. They
  name no backend. The application depends on the `turul-rt` facade and chooses
  one. Examples and tests are applications.
- `build()` takes the current `RuntimeHandle`, or the one given to
  `McpServerBuilder::runtime(handle)`, and fails without either.
- Neither project is on crates.io, and Cargo cannot fetch their SHA-256
  repositories. `ci/turul-rt.rev` and `ci/turul-http.rev` hold exact revisions,
  `scripts/fetch-turul.sh` clones both into `.turul/`, which git ignores, and the
  workspace depends on them by path.
- A crate with such a dependency cannot be published. The work therefore lives on
  the `feat/0.5.0` branch, with one pull request into it for each step. `main`
  stays on 0.4.x and can be released at any time; its fixes are merged forward.

### 2. Workload classes

The framework gives each request a `turul_rt_core::TaskClass` at dispatch, from
its method. Nothing has to be configured.

| Work | Class |
|---|---|
| `server/discover`, `tools/list`, `resources/list`, `resources/templates/list`, `prompts/list`, `tasks/get`, `tasks/update`, `tasks/cancel`, and `subscriptions/listen` up to its acknowledgement | `Control` |
| `tools/call`, `resources/read`, `prompts/get`, `completion/complete`, any other method, notifications, custom routes | `User` |
| A Tasks worker | the class of its tool |

- A tool's class is the first of `McpServerBuilder::tool_class(name, class)`,
  `McpServerBuilder::default_tool_class(class)`, and `User`. Only `User` and
  `Cpu` are accepted, and `build()` refuses another class or an unknown tool
  name. A method cannot be moved out of `Control`.
- A tool that blocks calls `spawn_blocking` itself. The framework cannot see that
  a tool blocks.
- One function maps a method to its class. The HTTP and Lambda paths use it.
- A request moves to another executor only when `RuntimeHandle::schedules(class)`
  says that the backend treats the class apart. Otherwise it runs where it was
  read, at no extra cost. A moved request belongs to a scope owned by the
  request, so closing the response stream still cancels it.
- The class applies from dispatch. Reading the body, middleware and token
  validation come before it and run as `User`, because the method is not known
  until the body is parsed and a request is not trusted until it is authenticated.

### 3. Shutdown

```rust
McpServerBuilder::shutdown_grace(Duration)           // default 30 s
McpServer::run_until(&self, stop: impl Future<Output = ()>) -> Result<()>
```

`run()` is `run_until` with a future that never completes. The application
decides what stops the server; the framework installs no signal handler. When
`stop` completes, in this order:

1. The server stops accepting connections and closes idle ones. A request that
   is still being read, or arrives on an open connection, is answered 503. No
   task is created from here on.
2. Every `subscriptions/listen` stream gets its `SubscriptionsListenResult`, with
   the subscription id in `_meta`, and ends.
3. A Tasks worker waiting for client input is cancelled at once. No other
   instance resumes it, so waiting would only use up the grace.
4. Requests in flight and running workers have until the grace ends.
5. What is left is cancelled, and each handle is awaited for up to 1 s, because
   cancelling takes effect only when the work next yields.
6. Each task whose worker was cancelled in step 3 or 5 and is not terminal becomes
   `failed`, with JSON-RPC error -32603 and the message "server shut down". This
   comes after its handle was awaited, so the worker cannot overwrite it; a worker
   that never yielded meets the store's rule that a terminal task does not change.
7. The retention sweep and other background loops stop, and `run_until` returns.

The server owns one scope. Request work belongs to the request, and Tasks workers
to the server, so a client that disconnects does not end a task. Dropping
`run_until` cancels everything and commits nothing.

### 4. Public API

| Today | 0.5.0 |
|---|---|
| `turul_mcp_server::prelude::tokio` | removed; an application names its own runtime |
| `RouteHandler::handle(Request<RouteBody>) -> Response<RouteBody>` | the same method, with `turul_http::Body` as the body |
| `StreamManager`, `SessionConnections`, `ConnectionsMap`, `StreamableHttpHandler`, `StreamableResponse` | private on 2026-07-28 |
| `run_with_sse_access()`, which returns a tokio `JoinHandle` | removed; `broadcast_event()` reaches listeners under `run()` |
| `Transport::send_request_streaming`, `EventReceiver` (tokio receivers) | a boxed `Stream` of messages |
| `McpClient::stream_handler()`, `StreamHandler::set_receiver`, `set_response_sender` | private |
| `SessionContext::should_log_sync`, which blocks a worker thread | removed; `should_log().await` |

Custom routes keep every rule of ADR-021: an exact, case-sensitive path, the MCP
path first, the first registration wins, invalid paths are refused, the handler
receives the body as a stream, and Lambda uses the same registry.

### 5. Server transport

`McpServer` implements `turul_http::Handler`. `run_until` serves it with
turul-http's server; an application may host it itself. The handler keeps these
guarantees, whichever server hosts it:

- `Origin` is checked before the body is read.
- A body is refused with 413 as soon as it passes `max_body_size`.
- Middleware, and with it token validation, runs before dispatch.
- Nothing from a request reaches another one.

turul-http's request timeout is turned off for the MCP endpoint, which had none:
a tool may run longer than 30 s before its first byte. Its connection limit and
its write timeout are new, and are settings of the builder.

The bounded channel between a tool and its response stream replaces the unbounded
one, so a client that reads slowly slows its own tool and does not fill memory.
Delivery to listeners uses `try_send`: a listener that does not keep up loses the
notification and does not delay the others, as today.

### 6. Client transport

The protocol code of `HttpTransport` is separated from the HTTP exchange beneath
it by a private trait. Two implementations are selected by feature:

| Feature | Exchange | Capabilities |
|---|---|---|
| `http` | turul-http | HTTP/1.1, native and Tokio backends, wasm32 |
| `http2` | reqwest | HTTP/2, proxies and redirects as today; needs a Tokio runtime |

A client built with both uses reqwest. Without `http2`, a redirect is returned as
an error, and `HTTP_PROXY` and `HTTPS_PROXY`, when they are set, produce a warning
that they are not used. Which of the two is the default feature is decided at
qualification; until then it is `http2`, so that a default build loses nothing.

### 7. What still needs Tokio

| Part | Why |
|---|---|
| SQLite, PostgreSQL and DynamoDB stores | sqlx and the AWS SDK |
| `turul-mcp-aws-lambda` | `lambda_runtime` |
| `turul-mcp-oauth`, and the client's OAuth credentials | their key and token requests use reqwest |
| Client feature `http2` | reqwest |

Each is isolated in its crate or feature. Used on another backend, `build()` or
the constructor returns an error that names the part and the backend to choose.
None may panic on the first request.

`turul-mcp-oauth` leaves this table when `turul-jwt-validator` publishes its
turul-http transport. It then gains a constructor that takes the transport and
applies the same hardened settings as `hardened_validator`.

## Order

Each step is one pull request into `feat/0.5.0` and leaves every suite passing.

1. Tokio types leave the public API (section 4) and `block_on` goes. Still on tokio.
2. Pins, and the runtime handle in the server on the Tokio backend. Shutdown.
3. Classes.
4. Server transport.
5. Client transport.
6. Native backend for the in-memory server and the client; the errors of section 7.
7. Native OAuth, when its transport is available.
8. Comparison with the recorded baselines.

Tokio baselines are recorded before step 1. Rollback is reverting the pull request.

## Alternatives considered

- **Merge into `main` step by step.** `main` could not be released, not even for a
  security fix, until turul-rt and turul-http are published.
- **Leave a parked task `input_required` at shutdown.** Its answer would be
  accepted and never acted on, because only the worker that asked resumes it.
- **Commit the failure at shutdown before cancelling.** A worker that finishes in
  between would lose its result.
- **Drop reqwest.** Users who need HTTP/2 or a proxy would lose a working client.
- **A class attribute on the tool macros.** The class depends on the deployment
  more than on the tool. It can be added without breaking anything.

## Consequences

- An application's `main`, custom routes and any code that names the types in
  section 4 change. CHANGELOG carries the migration notes.
- A task no longer stays `working` after an orderly restart. After a crash it
  still does, until the retention sweep.
- The minimum Rust version becomes 1.94.

## Required tests

1. The 2026-07-28 wire suites pass unchanged on the Tokio backend and, for the
   in-memory server, on native.
2. Each step of section 3: a request that finishes in the grace gets its answer;
   one that does not is cancelled; a listener reads its `SubscriptionsListenResult`
   as the last message; a running task that finishes keeps its result; one that
   does not, and one waiting for input, are `failed` in the store; no task is
   created after `stop`; `run_until` returns when a tool never yields.
3. Every method has its class, checked against the list of registered methods, so
   that a new method cannot be left out unnoticed.
4. With compute workers configured, `tasks/cancel` and `tasks/get` are answered
   while every serving worker's worth of `Cpu` tools is computing. On a backend
   that schedules no class apart, no request is moved.
5. Closing the stream of a request that was moved to another executor cancels it.
6. The guarantees of section 5, tested through an application's own server as well
   as through `run_until`.
7. A custom route works as before, on the server and on Lambda.
8. Each part in section 7 returns its error on the native backend.
9. No public item of the 2026-07-28 build names a tokio, hyper or reqwest type,
   except in the parts in section 7.

## Revision log

- **2026-12-29**: Proposed.
