#!/usr/bin/env bash
# Both JWT crypto backends, each on its own. jsonwebtoken panics at the first
# token when a build enables two, so every selection must resolve to exactly one.
#
# scripts/ci-gates.sh and .github/workflows/ci.yml both call this.
set -euo pipefail
cd "$(dirname "$0")/.."

# only_backend <aws_lc_rs|rust_crypto> <cargo selection...>
only_backend() {
  local want=$1 got; shift
  got=$(cargo tree "$@" -e features -i jsonwebtoken@12 --prefix none \
    | grep -oE '^jsonwebtoken feature "(aws_lc_rs|rust_crypto)"' | cut -d'"' -f2 | sort -u | tr '\n' ' ')
  [ "$got" = "$want " ] || { echo "FAIL: [$*] enables '${got}', expected '$want'"; exit 1; }
  echo "  $want only: $*"
}

CLIENT_RC="-p turul-mcp-client --no-default-features --features http,sse,client-bilingual,oauth-client-credentials,rust_crypto"
OAUTH_RC="-p turul-mcp-oauth --no-default-features --features protocol-2026-07-28,jwks,rust_crypto"
E2E_RC="-p turul-oauth-client-e2e --no-default-features --features rust_crypto"

only_backend aws_lc_rs -p turul-mcp-oauth
only_backend aws_lc_rs -p turul-mcp-client --features oauth-client-credentials
only_backend aws_lc_rs -p turul-oauth-client-e2e
only_backend rust_crypto $CLIENT_RC
only_backend rust_crypto $OAUTH_RC
only_backend rust_crypto $E2E_RC

# Choosing a backend must not turn client OAuth on.
if cargo tree -p turul-mcp-client --no-default-features --features http,rust_crypto -e normal | grep -q jsonwebtoken; then
  echo "FAIL: selecting a backend enabled jsonwebtoken without oauth-client-credentials"; exit 1
fi

cargo test -p turul-oauth-client-e2e
cargo test $E2E_RC
cargo test $OAUTH_RC
cargo test $CLIENT_RC
# With no backend the crate still compiles for its types, and refuses to validate.
cargo test -p turul-mcp-oauth --no-default-features --features protocol-2026-07-28,jwks --lib -- --exact jwt::tests::no_backend_is_refused_at_setup
