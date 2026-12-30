# Architecture Decision Records (ADRs)

This directory contains Architecture Decision Records (ADRs) that document important architectural decisions made during the development of the turul-mcp-framework.

## ADR Format

Each ADR follows the standard format:
- **Status**: current state. The vocabulary actually in use in the table below,
  with counts as of 2026-11-29:
  - **Accepted** (39) — decided and implemented.
  - **Mandatory** (5) — ADRs 001–005, the always-on architectural rules. Stronger
    than Accepted: these are not per-slice decisions but standing constraints.
  - **Proposed** (1 in use: ADR-035) — decided in principle, but an alternative path
    still ships. An ADR that ratifies an intent before the duplicate is deleted
    is a claim, not a decision; it stays Proposed until the duplicate is gone.
    ADR-032 was authored this way and moved to Accepted once its gate was met.
  - **Superseded by [NNN]** (1) — replaced; the row names its replacement.
  - **Closed** (1) — investigated and settled with no ongoing obligation.
  - **Deprecated** — available, currently unused.
- **Context**: Problem description and constraints
- **Decision**: What was decided and why
- **Consequences**: Positive and negative outcomes

## Current ADRs

| Number | Title | Status | Date | Description |
|--------|-------|--------|------|-------------|
| [001](./001-session-storage-architecture.md) | Session Storage Architecture | Accepted | 2025-08-29 | Pluggable session storage backend design |
| [001](./001-lambda-mcp-integration-architecture.md) | Lambda MCP Integration Architecture | Accepted | 2025-08-31 | AWS Lambda integration architecture for MCP servers |
| [001](./001-protocol-alias-usage.md) | Protocol Alias Usage | Mandatory | 2024-01-01 | Always use `turul-mcp-protocol` re-export, never versioned crates directly |
| [002](./002-compile-time-schema-generation.md) | Compile-time Schema Generation | Accepted | 2025-08-28 | Automatic JSON schema generation from Rust types |
| [002](./002-resources-integration-pattern.md) | Resources Integration Pattern | Mandatory | 2024-01-01 | Standard pattern for integrating MCP resources |
| [003](./003-jsonschema-standardization.md) | JsonSchema Standardization | Accepted | 2025-08-28 | Framework-wide JsonSchema type usage |
| [003](./003-zero-configuration-principle.md) | Zero-Configuration Design Principle | Mandatory | 2024-01-01 | Users never specify method strings; framework auto-determines |
| [004](./004-sessioncontext-macro-support.md) | SessionContext Macro Support | Accepted | 2025-08-28 | Automatic SessionContext injection in macros |
| [004](./004-component-extension-principle.md) | Component Extension Principle | Mandatory | 2024-01-01 | Extend existing components, never create "enhanced" versions |
| [005](./005-mcp-message-notifications-architecture.md) | MCP Message Notifications Architecture | Superseded by [023](./023-tool-change-detection-and-notification.md)/[006](./006-streamable-http-compatibility.md) | 2025-09-02 | Dual-stream SSE notification delivery and event type formatting |
| [005](./005-trait-based-architecture.md) | Trait-Based Architecture Pattern | Mandatory | 2024-01-01 | Trait-based design for extensibility and testability |
| [006](./006-streamable-http-compatibility.md) | Streamable HTTP Compatibility | Accepted | 2025-09-15 | SSE streaming and chunked transfer encoding for progress notifications |
| [007](./007-auto-detection-resource-security.md) | Auto-detection Resource Security | Accepted | 2025-09-18 | Framework auto-detects resource implementations to prevent security issues |
| [008](./008-documentation-accuracy-verification.md) | Documentation Accuracy Verification Process | Accepted | 2025-09-20 | Critical verification methodology for documentation accuracy |
| [009](./009-protocol-based-handler-routing.md) | Protocol-based Handler Routing | Accepted | 2025-09-22 | Route requests based on protocol version negotiation |
| [010](./010-architectural-guidelines.md) | Architectural Guidelines | Accepted | 2025-09-25 | Core principles for framework design and maintenance |
| [011](./011-lambda-streaming-incompatibility.md) | Lambda Streaming Incompatibility | Accepted | 2025-09-28 | AWS Lambda limitations with SSE streaming |
| [012](./012-middleware-architecture.md) | Middleware Architecture | Accepted | 2025-10-05 | Before/after hooks for auth, logging, and custom logic |
| [013](./013-lambda-authorizer-integration.md) | Lambda Authorizer Integration | Accepted | 2025-10-06 | Lambda authorizer pattern for API Gateway authentication |
| [014](./014-schemars-schema-generation.md) | Schemars Schema Generation | Accepted | 2025-10-09 | Optional schemars integration for automatic tool output schemas |
| [015](./015-mcp-2025-11-25-protocol-crate.md) | MCP 2025-11-25 Protocol Crate | Accepted | 2026-02-07 | Separate crate strategy for 2025-11-25 spec support |
| [016](./016-task-storage-architecture.md) | Task Storage Architecture | Accepted | 2026-02-11 | Pluggable task storage with 4 backends and parity test suite |
| [017](./017-task-runtime-executor-boundary.md) | Task Runtime-Executor Boundary | Accepted | 2026-02-11 | Three-layer split: storage / executor / runtime |
| [018](./018-task-pagination-cursor-contract.md) | Task Pagination Cursor Contract | Accepted | 2026-02-11 | Deterministic cursor-based pagination across backends |
| [019](./019-lambda-task-integration.md) | Lambda Task Integration | Accepted | 2026-02-12 | Task runtime/storage support on the Lambda deployment target |
| [020](./020-client-response-forwarding-architecture.md) | Client Response Forwarding Architecture | Accepted | 2026-03-05 | Channel-based forwarding for server-initiated request responses |
| [021](./021-oauth-resource-server-architecture.md) | OAuth 2.1 Resource Server Architecture | Accepted | 2026-03-06 | OAuth 2.1 RS with JWKS validation, pre-session middleware, RFC 9728 metadata |
| [022](./022-oauth-compliance-v0.3.10.md) | OAuth 2.1 Resource Server Compliance Fix | Accepted | 2026-03-07 | OAuth 2.1 RS compliance corrections (v0.3.10) |
| [023](./023-tool-change-detection-and-notification.md) | Tool Change Detection and Notification | Accepted | 2026-03-29 | Fingerprint + dynamic registry for `tools/list_changed` |
| [024](./024-lambda-eager-handler-init.md) | Lambda Eager Handler Initialisation | Accepted | 2026-05-04 | Eager handler init on cold start for the Lambda target |
| [025](./025-extract-turul-rpc.md) | Extract turul-rpc; treat turul-mcp-json-rpc-server as terminal 0.3 shim | Accepted | 2026-05-10 | Move JSON-RPC core to sibling `turul-rpc`; shim retires at 0.4 |
| [026](./026-lambda-streaming-empty-body-contract.md) | Lambda Streaming Response Empty-Body Envelope Contract | Closed | 2026-05-11 | Empty-body streaming envelope; APIGW MOCK on OPTIONS is the permanent pattern |
| [027](./027-targeting-mcp-draft-2026-v1.md) | Targeting MCP 2026-07-28 | Accepted | 2026-05-24 | Adopt MCP 2026-07-28, now the released current spec; wire string `"2026-07-28"`. Regeneration trigger has fired — see the revision log |
| [028](./028-extensions-strategy.md) | Extensions strategy — separate `turul-mcp-ext-*` crates | Accepted | 2026-05-24 | Mirror upstream `ext-*` repos; Tasks become a 2026 extension |
| [029](./029-spec-coexistence-via-cargo-features.md) | Spec-version coexistence via mutually-exclusive cargo features | Accepted | 2026-05-31 | One protocol-`<date>` feature selects the alias; default 2026-07-28 |
| [030](./030-turul-mcp-client-bilingual-spec-coexistence.md) | `turul-mcp-client` spec coexistence — bilingual default | Accepted | 2026-05-31 | Client links both versioned protocol crates and negotiates per connection |
| [031](./031-origin-validation-dns-rebinding.md) | Origin validation (DNS-rebinding protection) on the HTTP transport | Accepted | 2026-06-11 | `Origin` enforcement in `turul-http-mcp-server`, builder passthrough in `turul-mcp-server` |
| [032](./032-adopt-turul-jwt-validator.md) | Adopt `turul-jwt-validator`; `turul-mcp-oauth` stops owning JWT validation | Accepted | 2026-08-02 | Delegate JWT/JWKS to the extracted sibling crate; forces `jsonwebtoken` 10→11. Must land before 0.4.0 publishes |
| [033](./033-skills-over-mcp.md) | Skills over MCP — `turul-mcp-ext-skills` on `turul-agent-skills` | Accepted | 2026-11-14 | Skills extension (SEP-2640): owners of `skill://` URIs, `sha256:` manifests and the capability value; opt-in `ext-skills` server feature |
| [034](./034-prebound-listener.md) | Pre-bound listener for the HTTP transport | Accepted | 2026-11-14 | Servers serve on a caller-bound `TcpListener`; removes the release-then-rebind port race in tests |
| [035](./035-lambda-consumes-server-builder.md) | Lambda consumes `McpServerBuilder` — one owner of handlers, capabilities and extensions | Proposed | 2026-11-14 | `LambdaMcpServerBuilder` becomes a thin wrapper; extensions (Skills, Apps) reach Lambda; one resource-security policy; Tasks on Lambda deferred |
| [036](./036-deterministic-wire-maps.md) | Wire maps serialize in sorted key order | Accepted | 2026-11-14 | Every `HashMap` field of a 2026-07-28 wire type serializes through `serde_maps::sorted`, so output bytes are stable |
| [037](./037-macro-declared-spec-fields.md) | Macros declare every per-object spec field they can know at compile time | Accepted | 2026-11-15 | `meta =` on every tool, resource and prompt macro form, plus resource `icons`/`annotations` and prompt `title`; `resources/templates/list` serves every declared field |
| [038](./038-server-cards-experimental.md) | Server Cards (experimental): `turul-mcp-ext-server-card` and `with_server_card` | Accepted | 2026-11-17 | Serves `GET <mcp_path>/server-card` with the spec's CORS, caching and `ETag`; card fields shared with `server/discover` are copied from it, and a contradiction fails `build()`; a route's own CORS headers survive the transport's |
| [039](./039-oauth-client-credentials.md) | OAuth Client Credentials on the client (`oauth-client-credentials`) | Accepted | 2026-11-18 | The HTTP transport gets machine-to-machine tokens itself: 401 → PRM → AS metadata → `client_credentials` with a secret or `private_key_jwt`; credentials are bound to one issuer; cached, refreshed, one retry on 401 |
| [040](./040-client-wasm32.md) | `turul-mcp-client` on wasm32 — 2026-07-28 HTTP under wasm-bindgen | Accepted | 2026-11-20 | Target-selected, no feature: one runtime module (`rt`), `async_trait(?Send)` on wasm32, per-request fetch timeout; native dependency features unchanged; tested under Node and headless Firefox |
| [041](./041-stateless-lane-never-touches-session-storage.md) | The 2026-07-28 build never touches session storage | Accepted | 2026-11-29 | No session storage operation from any entry point; SSE response streams stay; request state lives with the context; listen streams are registered atomically and removed with their last connection |
| [042](./042-turul-rt-and-turul-http-foundation.md) | The 2026-07-28 server and client run on turul-rt and turul-http | Proposed | 2026-12-29 | Libraries name no backend; classes from the method; orderly shutdown; the application passes in sockets and HTTP clients; HTTP/2 kept; Tokio-only parts isolated; unpublished 0.5.0 branch |

## Tasks Architecture ADRs

ADRs 015–018 form a cohesive cluster documenting the Tasks subsystem (an experimental MCP 2025-11-25 capability with full framework implementation support):

| ADR | Focus |
|-----|-------|
| [015](./015-mcp-2025-11-25-protocol-crate.md) | Protocol crate strategy — separate crate for 2025-11-25 spec types including Tasks |
| [016](./016-task-storage-architecture.md) | Storage — `TaskStorage` trait, 4 backends, state machine, parity test suite |
| [017](./017-task-runtime-executor-boundary.md) | Runtime — three-layer split: storage / executor / runtime coordination |
| [018](./018-task-pagination-cursor-contract.md) | Pagination — deterministic cursor contract across backends, DynamoDB exception |

## Adding New ADRs

When adding a new ADR:

1. Use the next sequential number (019, 020, etc.). Note: some legacy ADRs share a number prefix (e.g., multiple 001-* files covering different topics) — each is a separate accepted decision distinguished by its full title and filename.
2. Use kebab-case for the filename: `NNN-short-descriptive-title.md`
3. Follow the standard ADR template
4. Update this README with the new entry
5. Reference the ADR in relevant documentation

## ADR Template

```markdown
# ADR-NNN: Title

**Status**: Proposed | Accepted | Mandatory | Superseded by NNN | Closed | Deprecated

**Date**: YYYY-MM-DD

## Context

Description of the problem, constraints, and requirements that led to this decision.

## Decision

What was decided, including alternatives considered and rationale.

## Consequences

### Positive
- List positive outcomes

### Negative  
- List negative outcomes or trade-offs

### Risks
- List potential risks or mitigation strategies

## Implementation

Key implementation details and patterns to follow.
```

## See Also

- [Framework Architecture](../../CLAUDE.md) - Main architectural documentation
- Current 2026-07-28 driver: [spec compliance](../plans/2026-07-28-spec-compliance.md)
- [Examples](../../examples/) - Code examples implementing these decisions