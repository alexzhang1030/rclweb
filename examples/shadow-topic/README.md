# Native shadow-topic fixture

Run against local ROS 2 Jazzy / Fast DDS (with `rclpy` and `std_msgs` installed):

```sh
source /opt/ros/jazzy/setup.bash
bash examples/shadow-topic/run.sh
```

Uses two local DDS domains (83 and 84, override the base with
`RCLWEB_SHADOW_TEST_DOMAIN` if occupied). Both native peer processes stay up across
detach and host shutdown; sequence numbers and phase labels distinguish new samples
from transport work already in flight. No ROS node or package is built or patched.
