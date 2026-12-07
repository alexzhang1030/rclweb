"""A ROS node built against the external package, not the gateway SDK."""

import rclpy
from rclpy.executors import MultiThreadedExecutor
from rclweb_external_fixture.msg import Envelope
from rclweb_external_fixture.srv import Scale


def valid(value, label):
    return (
        value.reading.label == label
        and value.reading.count == 7
        and list(value.reading.flags) == [3, 1, 4]
        and list(value.vector) == [1.5, -2.25]
    )


def main():
    rclpy.init()
    node = rclpy.create_node("external_interfaces_native")
    echoed = node.create_publisher(Envelope, "/rclweb_external/echo", 10)

    def echo(message):
        if valid(message, "browser-topic"):
            message.reading.label = "native-topic"
            echoed.publish(message)

    def scale(request, response):
        response.accepted = valid(request.input, "browser-service") and request.factor == 3
        response.output = request.input
        response.output.reading.count *= request.factor
        response.output.reading.label = "native-service"
        return response

    node.create_subscription(Envelope, "/rclweb_external/input", echo, 10)
    node.create_service(Scale, "/rclweb_external/scale", scale)
    executor = MultiThreadedExecutor(num_threads=4)
    executor.add_node(node)
    print("external ROS peer ready", flush=True)
    try:
        executor.spin()
    finally:
        node.destroy_node()
        rclpy.try_shutdown()


if __name__ == "__main__":
    main()
