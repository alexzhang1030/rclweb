#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/../.."

: "${ROS_DISTRO:?Source the ROS 2 Jazzy environment first}"
[[ "$ROS_DISTRO" == jazzy && "${RMW_IMPLEMENTATION:-rmw_fastrtps_cpp}" == rmw_fastrtps_cpp ]] || {
  echo "This fixture requires ROS Jazzy with Fast DDS" >&2
  exit 1
}
export RMW_IMPLEMENTATION=rmw_fastrtps_cpp
export RCLWEBD_SUPPORT_ROW=J-FT
export LD_LIBRARY_PATH="${ROS_PREFIX:-/opt/ros/jazzy}/lib${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}"
export ROS_AUTOMATIC_DISCOVERY_RANGE=LOCALHOST
export RCLWEB_SHADOW_COMPARISON_PYTHON="${RCLWEB_SHADOW_COMPARISON_PYTHON:-python3}"

cargo test --locked -p rclwebd --features ros --test shadow_comparison_native "$@" -- --ignored --nocapture
