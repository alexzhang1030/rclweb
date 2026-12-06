#!/usr/bin/env bash
# Run the sample Jazzy talker and embeddable browser monitor together.
set -euo pipefail
cd "$(dirname "$0")/../.."
if [[ "${ROS_DISTRO:-}" != jazzy ]]; then
  echo "Source a ROS 2 Jazzy environment first (or use the Docker instructions)." >&2
  exit 1
fi

# The browser SDK opens channels in domain 0.
export ROS_DOMAIN_ID=0
export ROS_AUTOMATIC_DISCOVERY_RANGE=LOCALHOST
export RMW_IMPLEMENTATION=rmw_fastrtps_cpp

if [[ "${1:-}" != --prebuilt ]]; then
  bun run --filter rcl-web build
  cargo build --locked -p rclwebd --features ros --release --example status_monitor
fi

talker=""
monitor=""
cleanup() {
  for pid in "$monitor" "$talker"; do
    if [[ -n "$pid" ]]; then
      kill "$pid" 2>/dev/null || true
      wait "$pid" 2>/dev/null || true
    fi
  done
}
trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM

ros2 topic pub --rate 2 /status std_msgs/msg/String "{data: 'jazzy-monitor-ready'}" &
talker=$!
"${CARGO_TARGET_DIR:-target}/release/examples/status_monitor" &
monitor=$!
wait "$monitor"
