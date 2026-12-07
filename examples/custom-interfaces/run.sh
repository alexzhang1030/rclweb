#!/usr/bin/env bash
# A native external ROS peer and a real browser app consuming the npm tarball.
set -eo pipefail
root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
cd "$root"
overlay="${RCLWEB_CUSTOM_OVERLAY:?point at the built external ROS interface prefix}"
source "$overlay/share/rclweb_external_fixture/local_setup.bash"
export AMENT_PREFIX_PATH="$overlay:${AMENT_PREFIX_PATH:-}" LD_LIBRARY_PATH="$overlay/lib:${LD_LIBRARY_PATH:-}"
set -u
case "${ROS_DISTRO:?source a supported ROS installation}" in
  jazzy)
    unset ROS_LOCALHOST_ONLY
    export ROS_AUTOMATIC_DISCOVERY_RANGE=LOCALHOST
    expected_row=J-FT
    ;;
  humble)
    # Humble's ROS_LOCALHOST_ONLY rewrites Fast DDS transports to UDP
    # loopback. Use an explicit SHM-only profile instead: both native
    # processes are in the same container, and no DDS network is needed.
    unset ROS_AUTOMATIC_DISCOVERY_RANGE ROS_LOCALHOST_ONLY
    export FASTRTPS_DEFAULT_PROFILES_FILE="$root/examples/custom-interfaces/fastdds-shm.xml"
    export FASTDDS_DEFAULT_PROFILES_FILE="$FASTRTPS_DEFAULT_PROFILES_FILE"
    expected_row=H-FT
    ;;
  *) echo "custom interface smoke supports Jazzy or Humble, not $ROS_DISTRO" >&2; exit 2 ;;
esac
if [[ "${RCLWEBD_SUPPORT_ROW:-$expected_row}" != "$expected_row" ]]; then
  echo "custom interface smoke: expected $expected_row for $ROS_DISTRO" >&2
  exit 2
fi
export ROS_DOMAIN_ID=0 RMW_IMPLEMENTATION=rmw_fastrtps_cpp RCLWEBD_SUPPORT_ROW="$expected_row"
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
cli="$app/package/dist/cli.js"
installed="$overlay/share/rclweb_external_fixture"
case "$ROS_DISTRO:${RCLWEB_CUSTOM_HUMBLE_CHECKED:-0}" in
  jazzy:*) checked_flag=--checked-jazzy ;;
  humble:1)
    checked_flag=--checked-humble
    export RCLWEBD_HUMBLE_SCHEMA_DIR="$app/native-bundles"
    bun "$cli" gen --provision-humble --package "$installed" --out "$RCLWEBD_HUMBLE_SCHEMA_DIR"
    ;;
  *) checked_flag= ;;
esac
if [[ -n "$checked_flag" ]]; then
  bun "$cli" gen "$checked_flag" --package "$installed" --out "$app/generated.ts"
  if [[ -n "${RCLWEB_CUSTOM_STALE_OVERLAY:-}" ]]; then
    mkdir -p "$app/stale"
    bun "$cli" gen "$checked_flag" \
      --package "$RCLWEB_CUSTOM_STALE_OVERLAY/share/rclweb_external_fixture" --out "$app/stale/generated.ts"
    cp examples/custom-interfaces/browser-stale.ts "$app/stale/browser.ts"
  fi
else
  bun "$cli" gen --package examples/custom-interfaces/rclweb_external_fixture --out "$app/generated.ts"
fi
cp examples/custom-interfaces/browser.ts "$app/browser.ts"
if [[ "$ROS_DISTRO" == jazzy ]]; then
  export RCLWEBD_DYNAMIC_TOPICS=/rclweb_external/discovered_reading
  cp examples/custom-interfaces/browser-discover.ts "$app/browser-discover.ts"
fi

"${RCLWEB_CUSTOM_PYTHON:-python3}" examples/custom-interfaces/native_peer.py & pids+=("$!")
RCLWEBD_BIND="${RCLWEB_CUSTOM_BIND:-127.0.0.1}:8794" \
  "${RCLWEB_CUSTOM_GATEWAY:-target/release/rclwebd}" & pids+=("$!")
bun examples/custom-interfaces/serve.ts "$app" & pids+=("$!")
wait -n "${pids[@]}"
