#!/usr/bin/env python3
"""Fails when a public item of a default-lane crate names a type of tokio, hyper or
reqwest. The parts that need Tokio are excepted: the Lambda crate is not checked, and
the items in ALLOWED are part of the client's `reqwest` feature.

Reads rustdoc's JSON, so it needs a nightly toolchain.
"""

import json
import os
import subprocess
import sys

CRATES = [
    "turul-mcp-server",
    "turul-http-mcp-server",
    "turul-mcp-client",
    "turul-mcp-builders",
    "turul-mcp-session-storage",
    "turul-mcp-task-storage",
    "turul-mcp-server-state-storage",
    "turul-mcp-ext-tasks",
    "turul-mcp-oauth",
]
RUNTIME_LIBRARIES = {"tokio", "tokio_util", "tokio_stream", "hyper", "hyper_util", "reqwest"}
ALLOWED = {("turul-mcp-client", "with_client")}


def named(node, paths, externals, found):
    if isinstance(node, dict):
        if "path" in node and isinstance(node.get("id"), int):
            target = paths.get(str(node["id"]))
            if target and target["crate_id"] != 0:
                if externals[str(target["crate_id"])]["name"] in RUNTIME_LIBRARIES:
                    found.add("::".join(target["path"]))
        for key, value in node.items():
            if key not in ("docs", "links", "attrs"):
                named(value, paths, externals, found)
    elif isinstance(node, list):
        for value in node:
            named(value, paths, externals, found)


def metadata():
    out = subprocess.run(
        ["cargo", "metadata", "--format-version", "1", "--no-deps"],
        check=True,
        capture_output=True,
    ).stdout
    return json.loads(out)


def main():
    meta = metadata()
    versions = {p["name"]: p["version"] for p in meta["packages"]}
    failures = []
    for crate in CRATES:
        subprocess.run(
            ["cargo", "+nightly", "rustdoc", "--quiet", "--lib", "-p", f"{crate}@{versions[crate]}"],
            check=True,
            env={**os.environ, "RUSTDOCFLAGS": "-Z unstable-options --output-format json"},
        )
        path = os.path.join(meta["target_directory"], "doc", crate.replace("-", "_") + ".json")
        with open(path) as handle:
            doc = json.load(handle)
        for item in doc["index"].values():
            if item.get("crate_id") != 0 or item.get("visibility") not in ("public", "default"):
                continue
            inner = item.get("inner", {})
            kind = next(iter(inner), None)
            if kind == "module" or (crate, item.get("name")) in ALLOWED:
                continue
            found = set()
            if kind == "impl":
                impl = inner["impl"]
                if impl.get("is_synthetic") or impl.get("blanket_impl"):
                    continue
                named(impl.get("trait"), doc["paths"], doc["external_crates"], found)
                named(impl.get("for"), doc["paths"], doc["external_crates"], found)
            else:
                named(inner, doc["paths"], doc["external_crates"], found)
            span = item.get("span") or {}
            where = f"{span.get('filename', crate)}:{(span.get('begin') or [0])[0]}"
            failures += [f"{where}: {item.get('name')} names {name}" for name in found]
    for line in sorted(set(failures)):
        print(line)
    return 1 if failures else 0


if __name__ == "__main__":
    sys.exit(main())
