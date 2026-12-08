"""Fixture-only native ROS nodes: one source, two processors, two observers."""

import argparse
from pathlib import Path

import rclpy
from rclpy.context import Context
from rclpy.executors import SingleThreadedExecutor
from std_msgs.msg import String

SENSOR = "/rclweb_comparison/sensor"
UNLISTED = "/rclweb_comparison/unlisted"
OUTPUT = "/rclweb_comparison/result"
REVERSE = "/rclweb_shadow/rclweb_comparison/reverse"
PREFIX = "/rclweb_shadow"


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("role", choices=["source", "processor-a", "processor-b", "observer-a", "observer-b"])
    parser.add_argument("domain", type=int)
    parser.add_argument("phase", type=Path)
    args = parser.parse_args()
    context = Context()
    rclpy.init(context=context, domain_id=args.domain)
    node = rclpy.create_node("rclweb_ab_" + args.role.replace("-", "_"), context=context)
    executor = SingleThreadedExecutor(context=context)
    executor.add_node(node)

    def listen(topic, label):
        node.create_subscription(String, topic, lambda msg: print(f"{label} {msg.data}", flush=True), 10)

    if args.role == "source":
        sensor = node.create_publisher(String, SENSOR, 10)
        unlisted = node.create_publisher(String, UNLISTED, 10)
        listen(SENSOR, "source")
        listen(REVERSE, "unexpected-reverse")
        listen(OUTPUT, "unexpected-processor-output")
        sequence = 0

        def publish():
            nonlocal sequence
            sequence += 1
            phase = args.phase.read_text().strip()
            sensor.publish(String(data=f"{phase}:{sequence}:{sequence}"))
            unlisted.publish(String(data=f"unlisted:{sequence}"))

        node.create_timer(0.065, publish)

    if args.role.startswith("processor"):
        output = node.create_publisher(String, OUTPUT, 10)
        reverse = node.create_publisher(String, REVERSE, 10)
        node.create_timer(0.100, lambda: reverse.publish(String(data=args.role)))

        def process(message):
            phase, sequence, raw = message.data.split(":")
            if args.role == "processor-b" and phase == "b-omitted":
                # Fixture-only omitted output, not a transport failure.
                print(f"omitted {sequence}", flush=True)
                return
            value = int(raw)
            result = value + 1 if args.role == "processor-a" else value * 2
            output.publish(String(data=f"{phase}:{sequence}:{result}"))

        node.create_subscription(String, PREFIX + SENSOR, process, 10)

    if args.role.startswith("observer"):
        listen(OUTPUT, "result")
        listen(PREFIX + UNLISTED, "unexpected-unlisted")
        listen(SENSOR, "unexpected-unprefixed")

    print("ready", flush=True)
    try:
        executor.spin()
    finally:
        executor.shutdown()
        node.destroy_node()
        rclpy.try_shutdown(context=context)


if __name__ == "__main__":
    main()
