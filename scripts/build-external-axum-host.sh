#!/usr/bin/env bash
# Create candidate .crate files without publishing; build an independent host
# against those two extracted artifacts, never against the source workspace.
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

CARGO_TARGET_DIR="$scratch/packaging" cargo "+$channel" package --locked --no-verify \
  --allow-dirty --manifest-path "$root/Cargo.toml" -p rclweb -p rclwebd
cp "$root/examples/embedded-axum-host/main.rs" "$scratch/"
cp "$root/Cargo.lock" "$scratch/Cargo.lock"
(
  cd "$scratch"
  core=(packaging/package/rclweb-*.crate)
  gateway=(packaging/package/rclwebd-*.crate)
  [[ ${#core[@]} == 1 && ${#gateway[@]} == 1 ]]
  tar -xzf "${core[0]}"
  tar -xzf "${gateway[0]}"
  core_dir="$(basename "${core[0]}" .crate)"
  gateway_dir="$(basename "${gateway[0]}" .crate)"
  manifest="$(cat "$root/examples/embedded-axum-host/Cargo.toml.in")"
  manifest="${manifest//__RCLWEB_PACKAGE__/$core_dir}"
  printf '%s\n' "${manifest//__RCLWEBD_PACKAGE__/$gateway_dir}" > Cargo.toml

  # Populate the cache from the exact workspace lock. The fixture adds its own
  # root entry, but its build never resolves any dependency over the network.
  cargo "+$channel" fetch --locked --manifest-path "$root/Cargo.toml"
  cargo "+$channel" build --offline --manifest-path Cargo.toml --target-dir "$scratch/target"
)
install -m 755 "$scratch/target/debug/rclweb-external-axum-host" "$output"
