#!/usr/bin/env bash
# Builds a module with the host CLI and loads the bundle in the WASI runner under Node (node:wasi).
# Needs: rustup target add wasm32-wasip1, and Node 20 or newer.
set -euo pipefail
here="$(cd "$(dirname "$0")" && pwd)"
root="$(cd "$here/../../../.." && pwd)"
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT

mkdir -p "$work/greeter/bifs" "$work/greeter/resources/templates" "$work/wasi/mods"
echo 'class { function configure() {} }' > "$work/greeter/ModuleConfig.bx"
echo 'class { function invoke() { return "hi:" & resourceRead( "templates/hello.txt@greeter" ); } }' > "$work/greeter/bifs/GreeterHi.bx"
printf 'greeter file' > "$work/greeter/resources/templates/hello.txt"
echo 'println( greeterHi() );' > "$work/wasi/app.bxs"

cargo run -q --manifest-path "$root/Cargo.toml" -- --build-module "$work/greeter" --output "$work/wasi/mods/greeter.bxb"
cargo run -q --manifest-path "$root/Cargo.toml" -- --build --output "$work/wasi/app.bxb" "$work/wasi/app.bxs"
cargo build -q --release --manifest-path "$root/crates/matchbox-runner/Cargo.toml" --target wasm32-wasip1

out="$(node --no-warnings "$here/run-wasi-module-bundle.mjs" "$root/crates/matchbox-runner/target/wasm32-wasip1/release/matchbox_runner.wasm" "$work/wasi")"
[ "$out" = "hi:greeter file" ] || { echo "unexpected output: $out" >&2; exit 1; }
echo "ok: the WASI runner loaded the module bundle"
