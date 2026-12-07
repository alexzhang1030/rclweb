#!/usr/bin/env bash
# Build the native consumer outside the rclweb workspace, with no private dev dependencies.
set -euo pipefail

if [[ $# != 1 ]]; then
  echo "usage: bash scripts/build-external-axum-host.sh OUTPUT_BINARY" >&2
  exit 2
fi
root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
output="$1"
channel="$(awk -F'"' '/^[[:space:]]*channel[[:space:]]*=/{print $2; exit}' "$root/rust-toolchain.toml")"
[[ -n "$channel" ]]
scratch="$(mktemp -d)"
trap 'rm -rf -- "$scratch"' EXIT

cp "$root/examples/embedded-axum-host/main.rs" "$scratch/"
# Cargo requires the real dependency path for workspace inheritance; it does
# not resolve rclwebd's parent manifest through a workspace-root symlink.
escaped_root="${root//\\/\\\\}"
escaped_root="${escaped_root//\"/\\\"}"
manifest="$(cat "$root/examples/embedded-axum-host/Cargo.toml.in")"
printf '%s\n' "${manifest//__RCLWEB_ROOT__/$escaped_root}" > "$scratch/Cargo.toml"
cp "$root/Cargo.lock" "$scratch/Cargo.lock"
# Populate the cache from the exact library workspace lock. The external root
# package needs its own lock entry, but its build must not resolve from the network.
(
  cd "$scratch"
  cargo "+$channel" fetch --locked --manifest-path "$root/Cargo.toml"
  cargo "+$channel" build --offline --manifest-path Cargo.toml --target-dir "$scratch/target"
)
install -m 755 "$scratch/target/debug/rclweb-external-axum-host" "$output"
