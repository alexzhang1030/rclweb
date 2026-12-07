"""A ROS node built against the external package, not the gateway SDK."""

import time

import rclpy
from rclpy.action import ActionServer, CancelResponse
from rclpy.callback_groups import ReentrantCallbackGroup
from rclpy.executors import MultiThreadedExecutor
from rclweb_external_fixture.action import Watch
from rclweb_external_fixture.msg import Envelope, Reading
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

    sensor = node.create_publisher(Reading, "/rclweb_external/schema_probe", 10)
    reading = Reading()
    reading.label = "bench-sensor"
    reading.count = 1065353216
    node.create_timer(0.120, lambda: sensor.publish(reading))

    discoverable = node.create_publisher(Envelope, "/rclweb_external/discovered_reading", 10)
    sample = Envelope()
    sample.reading.label = "discovered-sensor"
    sample.reading.count = 37
    sample.reading.flags = [3, 1, 4]
    sample.vector = [1.5, -2.25]
    node.create_timer(0.12, lambda: discoverable.publish(sample))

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

    def watch(goal):
        incoming = goal.request.input
        mode = incoming.reading.label
        result = Watch.Result()
        if mode not in ("browser-cancel", "browser-keep") or not valid(incoming, mode):
            goal.abort()
            return result
        feedback = Watch.Feedback()
        feedback.current = incoming
        feedback.current.reading.label = "native-feedback"
        feedback.tick = 1 if mode == "browser-cancel" else 2

        # Both goals stay active while Chromium observes distinct feedback.
        for _ in range(100 if mode == "browser-cancel" else 16):
            goal.publish_feedback(feedback)
            if goal.is_cancel_requested:
                goal.canceled()
                result.output = incoming
                result.output.reading.label = "native-cancelled"
                result.ticks = feedback.tick
                return result
            time.sleep(0.08)

        if mode == "browser-cancel":
            goal.abort()
        else:
            goal.succeed()
        result.output = incoming
        result.output.reading.label = "native-result"
        result.ticks = feedback.tick
        return result

    node.create_subscription(Envelope, "/rclweb_external/input", echo, 10)
    node.create_service(Scale, "/rclweb_external/scale", scale)
    action = ActionServer(
        node, Watch, "/rclweb_external/watch", execute_callback=watch,
        cancel_callback=lambda _: CancelResponse.ACCEPT, callback_group=ReentrantCallbackGroup(),
    )
    executor = MultiThreadedExecutor(num_threads=4)
    executor.add_node(node)
    print("external ROS peer ready", flush=True)
    try:
        executor.spin()
    finally:
        action.destroy()
        node.destroy_node()
        rclpy.try_shutdown()


if __name__ == "__main__":
    main()
