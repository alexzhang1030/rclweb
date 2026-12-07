#!/usr/bin/env bash
# Docker supplies only the distro's native setup, not Cargo loader paths.
set -eo pipefail
binary="${1:?pass the smoke binary path}"
: "${EXPECTED_ROW:?set the expected support row}"
source "/opt/ros/${ROS_DISTRO}/setup.bash"
set -u
unset RCLWEBD_SUPPORT_ROW ROS_LOCALHOST_ONLY ROS_AUTOMATIC_DISCOVERY_RANGE
case "$EXPECTED_ROW" in
  J-FT) export ROS_AUTOMATIC_DISCOVERY_RANGE=LOCALHOST; wrong_distro=humble; wrong_row=H-FT ;;
  H-FT) export ROS_LOCALHOST_ONLY=1; wrong_distro=jazzy; wrong_row=J-FT ;;
  *) echo "unexpected support row: $EXPECTED_ROW" >&2; exit 2 ;;
esac

# Keep the real loader paths but mislabel the runtime. A candidate must stop
# before making unsafe rcl calls rather than using bindings for the wrong ABI.
if mismatch="$(ROS_DISTRO="$wrong_distro" timeout 45 "$binary" "$wrong_row" 2>&1)"; then
  echo "the packaged host unexpectedly accepted a mismatched ROS ABI" >&2
  exit 1
fi
printf '%s\n' "$mismatch"
grep -q 'ROS ABI mismatch: built for' <<<"$mismatch"
exec timeout 45 "$binary" "$EXPECTED_ROW"
