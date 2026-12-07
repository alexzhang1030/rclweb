#!/usr/bin/env bash
# Regenerate only the committed Jazzy bindings. Cargo generates Humble FFI
# from its local headers without modifying any crate source.
set -euo pipefail
root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
prefix="${ROS_PREFIX:-/opt/ros/jazzy}"
marker="$prefix/share/ros_environment/environment/1.ros_distro.dsv"
if ! grep -qx 'set;ROS_DISTRO;jazzy' "$marker"; then
  echo "error: vendored bindings require a Jazzy ROS prefix: $prefix" >&2
  exit 1
fi
ffi="$root/rclwebd/src/ros/ffi"
exec bash "$ffi/generate-bindings.sh" "$prefix" "$ffi/bindings.rs" vendored
