#!/usr/bin/env bash
# Local release gates for the 2026-07-28 cutover branch — run by hand, no hosted CI.
#
#   default lane  = MCP 2026-07-28 (stateless core)
#   opt-in lane   = 2025-11-25 (legacy)
#
# Gates mirror docs/plans/2026-07-28-final-readiness-audit.md §7.
# Usage:  scripts/ci-gates.sh [fmt|default|opt-in-2025|lambda|mutex|docs|examples|conformance|wasm|all]  (default: all)
set -uo pipefail
cd "$(dirname "$0")/.."

fail=0
run() { echo "=== $1 ==="; shift; if "$@"; then echo "  PASS"; else echo "  FAIL ($*)"; fail=1; fi; }

# Lane-neutral: rustfmt ignores cargo features, so this is not part of either
# spec lane's gate. Runs first in `all` because it costs ~1s and a formatting
# failure is the cheapest possible thing to find out about.
gate_fmt() {
  run "rustfmt (--check, whole workspace)" cargo fmt --all -- --check
}

gate_default() {
  run "schema pin integrity" ./scripts/check-schema-pin.sh
  run "protocol crate purity" ./scripts/check-protocol-purity.sh
  run "internal pins name current versions" ./scripts/check-internal-pins.sh
  run "build (default = protocol-2026-07-28)" cargo build
  run "clippy (deny warnings)" cargo clippy --all-targets -- -D warnings
  run "test" cargo test
  run "warning sweep on the test builds (default lane)" ./scripts/warning-sweep.sh default
  run "2026 stateless acceptance (real HTTP)" \
    cargo test -p turul-mcp-server --no-default-features --features http,sse,protocol-2026-07-28 --test discover_stateless_2026
  run "2026 HTTP surface (GET/DELETE 405, session-id ignored)" \
    cargo test -p turul-mcp-server --no-default-features --features http,sse,protocol-2026-07-28 --test stateless_2026_http_surface
  run "2026 subscriptions/listen (ack-first, filtered delivery)" \
    cargo test -p turul-mcp-server --no-default-features --features http,sse,protocol-2026-07-28 --test subscriptions_listen_2026
  run "2026 no session storage (request, broadcast and cleanup paths)" \
    cargo test -p turul-mcp-server --no-default-features --features http,sse,protocol-2026-07-28,dynamic-tools --test no_session_storage_2026
  run "2026 request-metadata headers (Mcp-Method/Mcp-Name, -32020/-32022)" \
    cargo test -p turul-mcp-server --no-default-features --features http,sse,protocol-2026-07-28 --test mcp_headers_2026
  run "2026 unknown-method mapping (404 + -32601)" \
    cargo test -p turul-mcp-server --no-default-features --features http,sse,protocol-2026-07-28 --test error_mapping_2026
  run "2026 MRTR (input_required round trip, -32021 capability gate)" \
    cargo test -p turul-mcp-server --no-default-features --features http,sse,protocol-2026-07-28 --test mrtr_2026
  run "2026 Mcp-Param-* mirroring (x-mcp-header validation)" \
    cargo test -p turul-mcp-server --no-default-features --features http,sse,protocol-2026-07-28 --test mcp_param_2026
  run "2026 per-request log gating (logLevel opt-in)" \
    cargo test -p turul-mcp-server --no-default-features --features http,sse,protocol-2026-07-28 --test log_gating_2026
  run "2026 streaming wire grammar (SSE framing, ordering, JSON counterpart)" \
    cargo test -p turul-mcp-server --no-default-features --features http,sse,protocol-2026-07-28 --test streaming_e2e_2026
  run "2026 schema fidelity (derive/builders pipeline to the wire)" \
    cargo test -p turul-mcp-server --no-default-features --features http,sse,protocol-2026-07-28 --test schema_fidelity_2026
  run "2026 list pagination (cursor walks, invalid-cursor rejection)" \
    cargo test -p turul-mcp-server --no-default-features --features http,sse,protocol-2026-07-28 --test list_pagination_2026
  run "2026 macro-authored tool icons reach tools/list" \
    cargo test -p turul-mcp-server --no-default-features --features http,sse,protocol-2026-07-28 --test tool_icons_2026
  run "2026 resource mimeType agreement (list vs read)" \
    cargo test -p turul-mcp-server --no-default-features --features http,sse,protocol-2026-07-28 --test resource_mime_type_2026
  run "2026 MCP Apps served through generic hooks (no server feature)" \
    cargo test -p turul-mcp-server --no-default-features --features http,sse,protocol-2026-07-28 --test ext_apps_2026
  run "2026 ResourceBuilder / PromptBuilder output is served" \
    cargo test -p turul-mcp-server --no-default-features --features http,sse,protocol-2026-07-28 --test builder_outputs_served_2026
  run "protocol-2026 compliance + upstream wire fixtures" \
    cargo test -p turul-mcp-protocol-2026-07-28 --features compliance
  run "shipped crate docs agree with the artifacts they describe" \
    cargo test -p turul-mcp-protocol-2026-07-28 --features compliance --test docs_consistency
  run "bilingual client (not in default-members)" cargo test -p turul-mcp-client
  run "bilingual client clippy, test targets included" cargo clippy -p turul-mcp-client --all-targets -- -D warnings
  run "2026 client 404 is method-not-found, not session recovery" \
    cargo test -p turul-mcp-client --test unknown_method_404_is_not_session_recovery
  run "MCP Apps client (opt-in ext-apps feature)" cargo test -p turul-mcp-client --features ext-apps --test ext_apps_client_2026
  run "2026 client example (pairs with minimal-server)" cargo build -p streamable-http-client
  run "benchmark harness clippy" cargo clippy -p turul-mcp-bench --bins -- -D warnings
  run "client-using examples (not in default-members)" cargo build -p mrtr-elicitation-server -p bilingual-fleet-client -p ext-tasks-server --bins
  run "server wire suites on the turul-rt native backend" env TURUL_TEST_BACKEND=native \
    cargo test -p turul-mcp-server --features ext-tasks,dynamic-tools,ext-skills,ext-server-card --tests
  for store in session task server-state; do
    run "$store stores refuse a backend other than Tokio" \
      cargo test -p "turul-mcp-$store-storage" --features sqlite,postgres,dynamodb --test needs_tokio
  done
  run "client credentials refuse a backend other than Tokio" \
    cargo test -p turul-mcp-client --features oauth-client-credentials --test needs_tokio
  run "Tasks extension (SEP-2663, opt-in feature)" cargo test -p turul-mcp-server --no-default-features --features http,sse,ext-tasks --test ext_tasks_2026
  run "Skills extension (SEP-2640, opt-in feature)" cargo test -p turul-mcp-server --no-default-features --features http,sse,ext-skills --test ext_skills_2026
  run "Skills extension client (SEP-2640, opt-in feature)" cargo test -p turul-mcp-client --features ext-skills --test ext_skills_client_2026
  run "OAuth Client Credentials client (opt-in feature)" cargo test -p turul-mcp-client --features oauth-client-credentials --lib --test oauth_client_credentials
  run "OAuth Client Credentials clippy" cargo clippy -p turul-mcp-client --features oauth-client-credentials --all-targets -- -D warnings
  run "JWT crypto backends, each alone (AWS-LC default, RustCrypto)" ./scripts/check-jwt-backends.sh
  run "Server Cards (experimental, opt-in feature)" cargo test -p turul-mcp-server --no-default-features --features http,sse,ext-server-card --test server_card_2026
  run "lambda routes with dynamic-tools (route before tool-change check)" env AWS_ENDPOINT_URL_DYNAMODB=http://127.0.0.1:9 cargo test -p turul-mcp-aws-lambda --features dynamic-tools,dynamodb --lib
  run "ext crates standalone" cargo test -p turul-mcp-ext-tasks -p turul-mcp-ext-apps -p turul-mcp-ext-skills -p turul-mcp-ext-server-card
  # The Tasks client e2e is NOT run here: it needs Postgres and DynamoDB Local,
  # which only the backends script provisions. Running it bare passed for as
  # long as the in-memory cases happened to be enough, then failed the moment
  # the durable backends were added.
  run "Tasks extension: ALL storage backends" ./scripts/ext-tasks-backends.sh
}

gate_opt_in_2025() {
  run "warning sweep on the test builds (2025-11-25 lane)" ./scripts/warning-sweep.sh opt-in-2025
  run "server 2025-11-25 test"   cargo test   -p turul-mcp-server      --no-default-features --features http,sse,protocol-2025-11-25
  run "server 2025-11-25 clippy" cargo clippy -p turul-mcp-server      --no-default-features --features http,sse,protocol-2025-11-25 -- -D warnings
  run "builders 2025-11-25"      cargo test   -p turul-mcp-builders    --no-default-features --features protocol-2025-11-25
  run "task-storage 2025-11-25 (in-memory + sqlite parity)" cargo test -p turul-mcp-task-storage --features sqlite
  run "http-server 2025-11-25"   cargo test   -p turul-http-mcp-server --no-default-features --features sse,protocol-2025-11-25
  # build-only on purpose: turul-mcp-derive dev-depends on turul-mcp-server,
  # whose 2026 default unifies both protocol features and trips the alias mutex.
  run "derive 2025-11-25"        cargo build  -p turul-mcp-derive      --no-default-features --features protocol-2025-11-25
  run "lambda 2025-11-25"        cargo test   -p turul-mcp-aws-lambda  --no-default-features --features cors,sse,protocol-2025-11-25
  # Without `cors` too — the cors-enabled run masks a non-cfg-gated `cors_config` use.
  run "lambda 2025-11-25 no-cors" cargo clippy -p turul-mcp-aws-lambda  --no-default-features --features protocol-2025-11-25 --all-targets -- -D warnings
  # Tests, not builds. These two feature sets select different #[cfg] dispatch
  # arms from the bilingual default, so compiling them proved nothing about the
  # code a single-spec consumer actually runs.
  run "client 2025-11-25-only"   cargo test   -p turul-mcp-client      --no-default-features --features http,sse,client-2025-11-25-only,reqwest
  run "client 2026-07-28-only"   cargo test   -p turul-mcp-client      --no-default-features --features http,sse,client-2026-07-28-only,reqwest
  run "client without reqwest 2025-11-25" cargo clippy -p turul-mcp-client --no-default-features --features http,client-2025-11-25-only -- -D warnings
  run "client without reqwest 2026-07-28" cargo clippy -p turul-mcp-client --no-default-features --features http,client-2026-07-28-only -- -D warnings
  run "client-initialise-server" cargo build  -p client-initialise-server --no-default-features
  # Building that server proved nothing about the client talking to it. This
  # drives turul-mcp-client at an in-process REAL 2025-11-25 server: discover
  # 404 -> initialize fallback -> session mint -> session reuse -> tools round
  # trip. Every 2025 case elsewhere answers from a wiremock stub, which cannot
  # disagree with the client that shares its author.
  run "client against a real 2025-11-25 server" \
    cargo test -p turul-mcp-framework-integration-tests --test client_real_2025_server_e2e
  # A live client across a real 2025 <-> 2026 server flip (the 2026 side is a
  # child process built into target-upgrade-e2e).
  run "client survives a real server era flip" \
    cargo test -p turul-mcp-framework-integration-tests --test client_server_upgrade_e2e
  # Every example whose manifest pins protocol-2025-11-25. They cannot join
  # [default-members] — unifying their features with the 2026 default trips the
  # spec mutex — so this is the only thing that compiles them. tests/examples_guard.rs
  # fails if an example is in neither place.
  run "2025-11-25 lane examples" cargo build --bins \
    -p dynamic-tools-server -p elicitation-server -p lambda-turul-mcp-server \
    -p logging-test-client -p logging-test-server -p prompts-test-server \
    -p resource-test-server -p roots-server -p sampling-server \
    -p session-aware-resource-server \
    -p simple-dynamodb-session -p simple-postgres-session -p simple-sqlite-session \
    -p stateful-server -p tasks-e2e-inmemory-client -p tasks-e2e-inmemory-server \
    -p tools-test-server
  run "tools E2E"       cargo test -p mcp-tools-tests
  run "resources E2E"   cargo test -p mcp-resources-tests
  run "prompts E2E"     cargo test -p mcp-prompts-tests
  run "roots E2E"       cargo test -p mcp-roots-tests
  run "sampling E2E"    cargo test -p mcp-sampling-tests
  run "elicitation E2E" cargo test -p mcp-elicitation-tests
  run "tasks E2E"       cargo test -p turul-mcp-framework-integration-tests --test tasks_e2e_inmemory
  run "ping auth E2E"   cargo test -p turul-mcp-framework-integration-tests --test ping_auth_2025
  # The integration suite spawns example server binaries out of target/debug
  # (client_integration_test launches minimal-server, and others launch their
  # own). `cargo build` over the default members produces them. This gate must
  # NOT rely on gate_default having run first: `ci-gates.sh opt-in-2025` alone,
  # on a clean checkout, has to work. Without this the suite fails with
  # "Failed to start minimal-server: No such file or directory (os error 2)".
  run "example binaries the integration suite spawns" cargo build
  # Every [[test]] target in tests/Cargo.toml must appear here; a target with no
  # line below is invisible to CI.
  for t in compliance schema_tests example_validation e2e_tests feature_tests \
           session_context_macro_tests derive_comprehensive_tool_tests \
           undeclared_tool_arguments_test \
           derive_schemars_integration_test derive_zero_config_output_schema_test \
           dynamic_tools_e2e event_dispatcher_persistence client_integration_test examples_guard \
           mcp_runtime_capabilities_validation streamable_http_behavior_regression \
           reachability_guard; do
    run "integration:$t" cargo test -p turul-mcp-framework-integration-tests --test "$t"
  done
}

# Lambda, end to end through the real Runtime API rather than an in-process
# handler call. Separate from the default gate because it needs cargo-lambda and
# builds the function before it can answer.
gate_lambda() {
  run "2026 Lambda E2E (cargo lambda watch, real Runtime API)" ./scripts/e2e-lambda-local.sh
  # The 2025-11-25 lane is a separate script, not a flag: its contract is the
  # session handshake 2026 removed, so the assertions share no shape with the
  # 2026 ones beyond the boot loop. It builds the same binary with a different
  # feature set.
  run "2025-11-25 Lambda E2E (cargo lambda watch, real Runtime API)" ./scripts/e2e-lambda-local-2025-11-25.sh
  # Skills through the single owner: same live gate as the HTTP
  # example, against the Lambda function.
  run "Skills on Lambda (cargo lambda watch: readback + sep-2640)" ./scripts/e2e-lambda-skills.sh
  # The other direction: our own client driven against a Lambda-hosted server
  # on both specs. The Lambda transport reassembles responses differently from
  # the plain HTTP path, so a client-side parser assumption shows up here.
  run "client-over-Lambda E2E (turul-mcp-client via cargo lambda watch, both specs)" ./scripts/e2e-lambda-client-local.sh
}

gate_mutex() {
  echo "=== spec mutex (both features must NOT compile) ==="
  if cargo build -p turul-mcp-protocol --features protocol-2025-11-25,protocol-2026-07-28 2>/dev/null; then
    echo "  FAIL: both protocol features compiled together"; fail=1
  else
    echo "  PASS: spec mutex fired as expected"
  fi
}

PUBLISHED_DOC_CRATES="-p turul-http-mcp-server@0.4 -p turul-mcp-aws-lambda@0.4 -p turul-mcp-builders@0.4 -p turul-mcp-client@0.4 -p turul-mcp-derive@0.4 -p turul-mcp-ext-apps@0.1 -p turul-mcp-ext-server-card@0.1 -p turul-mcp-ext-skills@0.1 -p turul-mcp-ext-tasks@0.1 -p turul-mcp-oauth@0.4 -p turul-mcp-protocol@0.4 -p turul-mcp-protocol-2026-07-28@0.4 -p turul-mcp-schema-validation@0.4 -p turul-mcp-server@0.4 -p turul-mcp-server-state-storage@0.4 -p turul-mcp-session-storage@0.4"

gate_docs() {
  echo "=== rustdoc (deny warnings) ==="
  if RUSTDOCFLAGS="-D warnings" cargo doc --no-deps; then echo "  PASS"; else echo "  FAIL"; fail=1; fi
  run "no public item names a tokio, hyper or reqwest type" ./scripts/check-public-api-types.py
  # The derive doctests gated to the opt-in lane are `rust,ignore` under the
  # default build, so the run above never type-checks them.
  # Every public item of every published default-lane crate is documented.
  echo "=== rustdoc: published crates document every public item ==="
  if RUSTDOCFLAGS="-D warnings -D missing_docs" cargo doc --no-deps $PUBLISHED_DOC_CRATES; then
    echo "  PASS"
  else
    echo "  FAIL"; fail=1
  fi
  # docs.rs builds each crate on nightly with --cfg docsrs and the features in its
  # [package.metadata.docs.rs]; build the same thing so a docs.rs failure shows here.
  echo "=== rustdoc: docs.rs builds (nightly, --cfg docsrs) ==="
  if ./scripts/docsrs-check.sh; then echo "  PASS"; else echo "  FAIL"; fail=1; fi
  echo "=== rustdoc: 2025-11-25 lane derive examples ==="
  if RUSTDOCFLAGS="-D warnings" cargo doc -p turul-mcp-derive --no-deps \
       --no-default-features --features protocol-2025-11-25; then
    echo "  PASS"
  else
    echo "  FAIL"; fail=1
  fi
  # Builds the README's own Quick Start in a crate OUTSIDE this workspace, with
  # only the dependencies the README documents. Every other check in this suite
  # runs inside the workspace, where members inherit [workspace.dependencies] and
  # are written by people who already know the required dependency set — so none
  # of them can see a consumer-facing dependency or doc error. On 2026-08-15 the
  # published Quick Start did not compile for a new user while 3617 tests passed.
  run "consumer smoke (README Quick Start, outside the workspace)" \
    ./scripts/consumer-smoke.sh
}

# Runnable example servers, verified end to end over the real HTTP wire
# (not just compiled) — the shell-level counterpart to gate_default's
# in-process Rust suites. Split from gate_default because it shells out to
# `cargo build -p <example>` + a live server per script rather than running
# under `cargo test`.
gate_examples() {
  # Strict-superset orchestrator: calculator progression, resource servers,
  # prompts/special-features, session storage backends, advanced/composite
  # servers, and client/test utilities (6 phases, each mixing the 2026-07-28
  # default lane with protocol-2025-11-25-pinned examples where those still
  # exist). Lambda examples are gated separately below and in gate_lambda;
  # they were dropped from this orchestrator's phase list as superseded.
  run "example servers (calculator/resource/prompts/storage/advanced/client)" \
    ./scripts/verify_all_examples_unattended.sh
  # middleware-rate-limit-server: pre-session stateless rate limiting,
  # asserts the 6th request gets -32003 (RateLimitExceeded).
  run "example: rate-limit middleware (-32003 on the 6th request)" \
    ./scripts/test_rate_limit.sh
  # middleware-logging-server / middleware-rate-limit-server /
  # middleware-auth-server, each on its own port: init, rate limit,
  # X-API-Key auth gate (-32001 unauthenticated, whoami with a valid key).
  run "example: logging/rate-limit/auth middleware (live)" \
    ./scripts/test_middleware_live.sh
  # middleware-auth-lambda: cargo-lambda cross-target build (debug + release).
  run "example: Lambda auth middleware (cargo-lambda build)" \
    ./scripts/test_lambda_middleware.sh
  # middleware-auth-lambda: cargo-lambda watch, real Lambda Runtime API
  # emulator: discover, the -32001 auth gate, and tools/list with a key.
  run "example: Lambda auth middleware (cargo-lambda watch, live)" \
    ./scripts/test_lambda_middleware_live.sh
}

# The only gate whose assertions were authored by the spec maintainers rather
# than by us. Every suite in tests/ has turul code on both ends of the wire and
# so cannot catch a shared misreading of the spec; this one has caught three,
# including a live DNS-rebinding vulnerability. Needs npx; exits 77 (SKIP)
# without it, so an unrunnable probe cannot read as a pass.
gate_conformance() {
  echo "=== upstream conformance suite (scored 2026-07-28 scenarios) ==="
  ./scripts/conformance-suite.sh
  rc=$?
  if [ "$rc" = "0" ]; then echo "  PASS"
  elif [ "$rc" = "77" ]; then echo "  SKIPPED (npx unavailable)"
  elif [ "$rc" = "78" ]; then echo "  STALE PIN (suite passed at the pinned version; upstream has a newer alpha)"; fail=1
  else echo "  FAIL"; fail=1
  fi
  echo "=== Skills extension live gate (readback re-hash + sep-2640 scenarios) ==="
  ./scripts/ext-skills-conformance.sh
  rc=$?
  if [ "$rc" = "0" ]; then echo "  PASS"
  elif [ "$rc" = "77" ]; then echo "  SKIPPED (npx unavailable)"
  else echo "  FAIL"; fail=1
  fi
}

# wasm32-unknown-unknown: the client's 2026-07-28 HTTP lane under
# wasm-bindgen. Needs the wasm32 target, Node >= 20, Firefox with geckodriver, and
# wasm-bindgen-test-runner at the wasm-bindgen version in Cargo.lock
# (override the binary with WASM_BINDGEN_TEST_RUNNER, the driver with GECKODRIVER).
gate_wasm() {
  local wasm=(--target wasm32-unknown-unknown -p turul-mcp-client --no-default-features --features http,client-2026-07-28-only,reqwest)
  local runner="${WASM_BINDGEN_TEST_RUNNER:-$(command -v wasm-bindgen-test-runner)}"
  local locked
  locked=$(awk '/^name = "wasm-bindgen"$/{getline; gsub(/[^0-9.]/, ""); print; exit}' Cargo.lock)
  run "wasm-bindgen-test-runner matches Cargo.lock wasm-bindgen $locked" \
    bash -c "[ -x '$runner' ] && '$runner' --version | grep -qx 'wasm-bindgen-test-runner $locked'"
  run "wasm32 check (http, client-2026-07-28-only, reqwest)" cargo check "${wasm[@]}"
  run "wasm32 without reqwest, for an application's own client" cargo clippy --target wasm32-unknown-unknown \
    -p turul-mcp-client --no-default-features --features http,client-2026-07-28-only --lib -- -D warnings
  run "wasm32 refuses the default feature set with its own message" bash -c \
    "cargo check --target wasm32-unknown-unknown -p turul-mcp-client 2>&1 | grep -q 'only the 2026-07-28 lane is supported'"
  run "wasm32 refuses oauth-client-credentials with its own message" bash -c \
    "cargo check ${wasm[*]},oauth-client-credentials 2>&1 | grep -q 'oauth-client-credentials\` is not supported on wasm32'"
  run "wasm32 clippy (deny warnings)" env TURUL_WASM_E2E_URL=unset TURUL_WASM_E2E_DEAD_URL=unset \
    cargo clippy "${wasm[@]}" --lib --test wasm -- -D warnings

  # Fixture on a free port; a second free port, checked closed, is the dead URL.
  local ports port dead fixture_pid
  ports=$(python3 -c 'import socket
s=[socket.socket() for _ in range(2)]
[x.bind(("127.0.0.1",0)) for x in s]
print(" ".join(str(x.getsockname()[1]) for x in s))')
  read -r port dead <<<"$ports"
  run "build wasm_e2e_fixture" cargo build -p turul-mcp-client --example wasm_e2e_fixture
  cargo run -q -p turul-mcp-client --example wasm_e2e_fixture -- --port "$port" &
  fixture_pid=$!
  for _ in $(seq 1 100); do curl -s -o /dev/null "http://127.0.0.1:$port/mcp" && break; sleep 0.1; done
  run "dead port $dead is closed" bash -c "! curl -s -o /dev/null http://127.0.0.1:$dead/mcp"
  local env=(env TURUL_WASM_E2E_URL="http://127.0.0.1:$port/mcp" TURUL_WASM_E2E_DEAD_URL="http://127.0.0.1:$dead/mcp"
             CARGO_TARGET_WASM32_UNKNOWN_UNKNOWN_RUNNER="$runner")
  run "wasm32 tests under Node" "${env[@]}" cargo test "${wasm[@]}" --test wasm
  run "wasm32 tests in headless Firefox (cross-origin)" "${env[@]}" WASM_BINDGEN_USE_BROWSER=1 \
    GECKODRIVER="${GECKODRIVER:-$(command -v geckodriver)}" cargo test "${wasm[@]}" --test wasm
  kill "$fixture_pid" 2>/dev/null; wait "$fixture_pid" 2>/dev/null
}

case "${1:-all}" in
  fmt)          gate_fmt ;;
  default)      gate_default ;;
  opt-in-2025)  gate_opt_in_2025 ;;
  lambda)       gate_lambda ;;
  mutex)        gate_mutex ;;
  docs)         gate_docs ;;
  examples)     gate_examples ;;
  conformance)  gate_conformance ;;
  wasm)         gate_wasm ;;
  all)          gate_fmt; gate_default; gate_opt_in_2025; gate_lambda; gate_mutex; gate_docs; gate_examples; gate_conformance; gate_wasm ;;
  *) echo "usage: $0 [fmt|default|opt-in-2025|lambda|mutex|docs|examples|conformance|wasm|all]"; exit 2 ;;
esac

echo; [ "$fail" = "0" ] && echo "ALL GATES PASSED" || echo "ONE OR MORE GATES FAILED"
exit "$fail"
