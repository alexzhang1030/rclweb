#!/usr/bin/env bash
# A native external ROS peer and a real browser app consuming the npm tarball.
set -eo pipefail
root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
cd "$root"
overlay="${RCLWEB_CUSTOM_OVERLAY:?point at the built external ROS interface prefix}"
source "$overlay/share/rclweb_external_fixture/local_setup.bash"
export AMENT_PREFIX_PATH="$overlay:${AMENT_PREFIX_PATH:-}" LD_LIBRARY_PATH="$overlay/lib:${LD_LIBRARY_PATH:-}"
set -u
unset ROS_LOCALHOST_ONLY
export ROS_AUTOMATIC_DISCOVERY_RANGE=LOCALHOST ROS_DOMAIN_ID=0
export RMW_IMPLEMENTATION=rmw_fastrtps_cpp
app="$(mktemp -d)"
pids=()
cleanup() {
  for pid in "${pids[@]}"; do kill "$pid" 2>/dev/null || true; done
  for pid in "${pids[@]}"; do wait "$pid" 2>/dev/null || true; done
  rm -rf -- "$app"
}
trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM

bun run scripts/npm-pack.ts --stage
(cd typescript; bun pm pack --destination "$app")
archives=("$app"/rcl-web-*.tgz)
[[ ${#archives[@]} == 1 ]]
tar -xzf "${archives[0]}" -C "$app"
bun "$app/package/dist/cli.js" gen --package examples/custom-interfaces/rclweb_external_fixture --out "$app/generated.ts"
cp examples/custom-interfaces/browser.ts "$app/browser.ts"

"${RCLWEB_CUSTOM_PYTHON:-python3}" examples/custom-interfaces/native_peer.py & pids+=("$!")
RCLWEBD_BIND="${RCLWEB_CUSTOM_BIND:-127.0.0.1}:8794" \
  "${RCLWEB_CUSTOM_GATEWAY:-target/release/rclwebd}" & pids+=("$!")
bun examples/custom-interfaces/serve.ts "$app" & pids+=("$!")
wait -n "${pids[@]}"
