# Native shadow A/B fixture

Run with a local ROS 2 Jazzy / Fast DDS installation (`rclpy` and `std_msgs`):

```sh
source /opt/ros/jazzy/setup.bash
bash examples/shadow-comparison/run.sh
```

One native source publishes synthetic scalar readings. Two independent ROS
processors consume the copied topic in separate domains and publish different
native results; separate observers verify the results for the same sequence.
Detaching A must leave B and the original source running. Uses local domains
85–88 by default (`RCLWEB_SHADOW_COMPARISON_TEST_DOMAIN` is the base override).
