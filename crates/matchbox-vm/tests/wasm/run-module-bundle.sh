#!/usr/bin/env bash
# Builds a module with the host CLI, then loads the bundle in the WebAssembly VM under Node.
# Needs: rustup target add wasm32-unknown-unknown, and wasm-bindgen-cli 0.2.114 (wasm-bindgen-test-runner) on PATH.
set -euo pipefail
root="$(cd "$(dirname "$0")/../../../.." && pwd)"
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT

mkdir -p "$work/greeter/bifs" "$work/greeter/resources/templates"
echo 'class { function configure() {} }' > "$work/greeter/ModuleConfig.bx"
cat > "$work/greeter/bifs/GreeterHi.bx" <<'BX'
class { function invoke() { return "hi:" & resourceRead( "templates/hello.txt@greeter" ); } }
BX
printf 'greeter file' > "$work/greeter/resources/templates/hello.txt"

cargo run -q --manifest-path "$root/Cargo.toml" -- --build-module "$work/greeter" --output "$work/greeter.bxb"

MB_BUNDLE="$work/greeter.bxb" \
RUSTFLAGS='--cfg getrandom_backend="wasm_js"' \
CARGO_TARGET_WASM32_UNKNOWN_UNKNOWN_RUNNER=wasm-bindgen-test-runner \
  cargo test --manifest-path "$root/Cargo.toml" -p matchbox_vm --target wasm32-unknown-unknown \
  --features js --test wasm_module_bundle
