cmake_minimum_required(VERSION 3.8)
project(rclweb_external_fixture)
find_package(ament_cmake REQUIRED)
find_package(action_msgs REQUIRED)
find_package(rosidl_default_generators REQUIRED)
rosidl_generate_interfaces(${PROJECT_NAME}
  "msg/Reading.msg"
  "msg/Envelope.msg"
  "srv/Scale.srv"
  "action/Watch.action"
  DEPENDENCIES action_msgs
)
ament_export_dependencies(rosidl_default_runtime)
ament_package()
