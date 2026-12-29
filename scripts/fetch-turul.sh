#!/usr/bin/env bash
# Puts turul-rt and turul-http in .turul/, at the revisions in ci/. The workspace depends
# on them by path until they are on crates.io, so run this before cargo, and again when a
# revision changes. It leaves a clone with local changes alone and fails.
set -euo pipefail
cd "$(dirname "$0")/.."
mkdir -p .turul
for name in turul-rt turul-http turul-jwt-validator; do
  rev=$(cat "ci/$name.rev")
  dir=.turul/$name
  [ -d "$dir/.git" ] || git clone --quiet --no-checkout "https://github.com/aussierobots/$name" "$dir"
  if [ "$(git -C "$dir" rev-parse HEAD)" = "$rev" ] && [ -f "$dir/Cargo.toml" ]; then continue; fi
  if [ -f "$dir/Cargo.toml" ] && [ -n "$(git -C "$dir" status --porcelain)" ]; then
    echo "$dir has local changes; not moving it to $rev" >&2
    exit 1
  fi
  git -C "$dir" cat-file -e "$rev^{commit}" 2>/dev/null || git -C "$dir" fetch --quiet origin
  git -C "$dir" checkout --quiet --detach "$rev"
  echo "$name $rev"
done
