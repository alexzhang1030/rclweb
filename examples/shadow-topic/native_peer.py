"""Separate native ROS peer used by the shadow fixture, without any rclweb SDK."""

import argparse
from pathlib import Path

import rclpy
from rclpy.context import Context
from rclpy.executors import SingleThreadedExecutor
from rclpy.qos import DurabilityPolicy, QoSProfile
from std_msgs.msg import String


SENSOR = "/rclweb_fixture/sensor"
OTHER = "/rclweb_fixture/unlisted"
SHADOW_SENSOR = "/rclweb_shadow" + SENSOR
SHADOW_OTHER = "/rclweb_shadow" + OTHER
REVERSE = "/rclweb_shadow/rclweb_fixture/reverse"


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("role", choices=["source", "shadow"])
    parser.add_argument("domain", type=int)
    parser.add_argument("phase", type=Path)
    args = parser.parse_args()
    context = Context()
    rclpy.init(context=context, domain_id=args.domain)
    node = rclpy.create_node("shadow_fixture_" + args.role, context=context)
    executor = SingleThreadedExecutor(context=context)
    executor.add_node(node)

    def listen(topic, label):
        def sample(message):
            value = "oversized" if len(message.data) > 65536 else message.data
            print(f"{label} {value}", flush=True)

        node.create_subscription(String, topic, sample, 10)

    if args.role == "source":
        publishers = [
            (node.create_publisher(String, SENSOR, 10), "sensor"),
            (node.create_publisher(String, OTHER, 10), "unlisted"),
        ]
        listen(SENSOR, "source")
        listen(REVERSE, "unexpected-reverse")
    else:
        publishers = [(node.create_publisher(String, REVERSE, 10), "reverse")]
        listen(SHADOW_SENSOR, "shadow")
        listen(SHADOW_OTHER, "unexpected-unlisted")
        listen(SENSOR, "unexpected-unprefixed")
        listen("/rclweb_shadow" + REVERSE, "unexpected-chain")

    sequence = 0
    conflict_publisher = None
    incompatible_subscriber = None
    previous_phase = None

    def publish():
        nonlocal sequence, conflict_publisher, incompatible_subscriber, previous_phase
        sequence += 1
        phase = args.phase.read_text().strip()
        if args.role == "shadow" and phase != previous_phase:
            if conflict_publisher is not None:
                node.destroy_publisher(conflict_publisher)
                conflict_publisher = None
            if incompatible_subscriber is not None:
                node.destroy_subscription(incompatible_subscriber)
                incompatible_subscriber = None
            if phase == "publisher-conflict":
                conflict_publisher = node.create_publisher(String, SHADOW_SENSOR, 10)
            if phase == "qos-conflict":
                durable = QoSProfile(depth=10, durability=DurabilityPolicy.TRANSIENT_LOCAL)
                incompatible_subscriber = node.create_subscription(String, SHADOW_SENSOR, lambda _: None, durable)
            print(f"phase {phase}", flush=True)
        if args.role == "source" and phase == "oversized" and phase != previous_phase:
            publishers[0][0].publish(String(data="x" * 70000))
        previous_phase = phase
        for publisher, label in publishers:
            publisher.publish(String(data=f"{label}:{phase}:{sequence}"))

    node.create_timer(0.065, publish)
    print("ready", flush=True)
    try:
        executor.spin()
    finally:
        executor.shutdown()
        node.destroy_node()
        rclpy.try_shutdown(context=context)


if __name__ == "__main__":
    main()
