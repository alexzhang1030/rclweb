/**
 * Public rclcpp-shaped API: init / Node / createPublisher / createSubscription.
 * Leases, connect, and type-name strings must not appear on this path.
 */

import { afterEach, expect, test } from "bun:test";
import path from "node:path";
import {
  createContext,
  init,
  Node,
  ok,
  rclweb_cdr_interfaces,
  sensor_msgs,
  shutdown,
  spin,
  std_msgs,
  type RclwebContext,
} from "../src/index.ts";
import { scriptedPeerFixtures, replaceFramePayload } from "./scripted-peer.ts";

const wasmPath = path.join(import.meta.dir, "..", "wasm", "rclweb.wasm");
const OPCODE_CONTROL = 1;
const OPCODE_ROS_SAMPLE = 2;
const OPCODE_SERVICE_REQUEST = 3;
const OPCODE_SERVICE_RESPONSE = 4;
const OPCODE_ACTION_GOAL = 5;
const OPCODE_ACTION_RESULT = 7;

function pathToFileUrl(p: string): string {
  return `file://${path.resolve(p)}`;
}

function isHello(bytes: Uint8Array): boolean {
  return bytes.length >= 4 && bytes[0] === 0x52 && bytes[1] === 0x32;
}

async function waitUntil(
  predicate: () => boolean,
  timeoutMs = 5000,
): Promise<void> {
  const start = Date.now();
  while (!predicate()) {
    if (Date.now() - start >= timeoutMs) {
      throw new Error("waitUntil timeout");
    }
    await Bun.sleep(10);
  }
}

afterEach(async () => {
  if (ok()) await shutdown();
});

function serveScripted(options: {
  inboundSample?: boolean;
  inboundFrame?: Uint8Array;
  onOutboundSample?: (bytes: Uint8Array) => void;
  onClose?: () => void;
  failOnOpen?: "transport-close" | "stall";
} = {}) {
  const fixtures = scriptedPeerFixtures();
  let step: "hello" | "ready" | "channel" | "sample" | "done" = "hello";
  return Bun.serve({
    port: 0,
    fetch(req, server) {
      if (server.upgrade(req)) return undefined;
      return new Response("expected websocket", { status: 400 });
    },
    websocket: {
      close() {
        options.onClose?.();
      },
      message(ws, message) {
        const bytes =
          message instanceof ArrayBuffer
            ? new Uint8Array(message)
            : typeof message === "string"
              ? new TextEncoder().encode(message)
              : new Uint8Array(message);
        if (step === "hello" && isHello(bytes)) {
          step = "ready";
          ws.send(fixtures.serverHello);
          return;
        }
        if (step === "ready" && bytes[1] === OPCODE_CONTROL) {
          step = "channel";
          ws.send(fixtures.sessionReady);
          return;
        }
        if (step === "channel" && bytes[1] === OPCODE_CONTROL) {
          if (options.failOnOpen === "transport-close") { ws.terminate(); return; }
          if (options.failOnOpen === "stall") return;
          step = "sample";
          ws.send(fixtures.channelReady);
          if (options.inboundSample !== false) {
            setTimeout(() => {
              if (step === "sample") {
                ws.send(options.inboundFrame ?? fixtures.sample);
                step = "done";
              }
            }, 10);
          }
          return;
        }
        if (bytes[1] === OPCODE_ROS_SAMPLE) {
          options.onOutboundSample?.(bytes);
          step = "done";
        }
      },
    },
  });
}

test("Node subscribe delivers std_msgs.msg.String without a lease", async () => {
  const server = serveScripted();
  await init(`ws://127.0.0.1:${server.port}`, {
    wasmUrl: pathToFileUrl(wasmPath),
  });
  const node = new Node("minimal_subscriber");
  const sample = await new Promise<string>((resolve, reject) => {
    const timer = setTimeout(() => reject(new Error("sample timeout")), 5000);
    node.createSubscription(std_msgs.msg.String, "chatter", 10, (msg) => {
      clearTimeout(timer);
      resolve(msg.data);
    });
  });
  expect(sample).toBe("hello-from-fixture");
  expect(node.getName()).toBe("minimal_subscriber");
  server.stop(true);
});

test("Node publish sends std_msgs.msg.String", async () => {
  let sampleFrame: Uint8Array | null = null;
  const server = serveScripted({
    inboundSample: false,
    onOutboundSample: (bytes) => {
      sampleFrame = bytes;
    },
  });
  await init(`ws://127.0.0.1:${server.port}`, {
    wasmUrl: pathToFileUrl(wasmPath),
  });
  const node = new Node("minimal_publisher");
  const publisher = node.createPublisher(std_msgs.msg.String, "chatter", 10);
  expect(publisher.topic).toBe("/chatter");
  const message = new std_msgs.msg.String();
  message.data = "hello from node";
  publisher.publish(message);
  const deadline = Date.now() + 5000;
  while (sampleFrame == null && Date.now() < deadline) {
    await Bun.sleep(10);
  }
  expect(sampleFrame).not.toBeNull();
  expect(sampleFrame!.length).toBeGreaterThan(4);
  server.stop(true);
});

test("PointCloud2 callback uses ROS field names and owns data", async () => {
  const fixtures = scriptedPeerFixtures();
  let step: "hello" | "ready" | "channel" | "sample" | "done" = "hello";
  const server = Bun.serve({
    port: 0,
    fetch(req, server) {
      if (server.upgrade(req)) return undefined;
      return new Response("expected websocket", { status: 400 });
    },
    websocket: {
      message(ws, message) {
        const bytes =
          message instanceof ArrayBuffer
            ? new Uint8Array(message)
            : typeof message === "string"
              ? new TextEncoder().encode(message)
              : new Uint8Array(message);
        if (step === "hello" && isHello(bytes)) {
          step = "ready";
          ws.send(fixtures.serverHello);
          return;
        }
        if (step === "ready" && bytes[1] === OPCODE_CONTROL) {
          step = "channel";
          ws.send(fixtures.sessionReady);
          return;
        }
        if (step === "channel" && bytes[1] === OPCODE_CONTROL) {
          step = "sample";
          ws.send(fixtures.channelReady);
          setTimeout(() => {
            if (step === "sample") {
              ws.send(fixtures.pointCloud2Sample);
              step = "done";
            }
          }, 10);
        }
      },
    },
  });

  await init(`ws://127.0.0.1:${server.port}`, {
    wasmUrl: pathToFileUrl(wasmPath),
  });
  const node = new Node("cloud_listener");
  const cloud = await new Promise<InstanceType<typeof sensor_msgs.msg.PointCloud2>>(
    (resolve, reject) => {
      const timer = setTimeout(() => reject(new Error("cloud timeout")), 5000);
      node.createSubscription(
        sensor_msgs.msg.PointCloud2,
        "/points",
        10,
        (msg) => {
          clearTimeout(timer);
          resolve(msg);
        },
      );
    },
  );
  expect(cloud.width).toBe(4);
  expect(cloud.point_step).toBe(12);
  expect(cloud.fields.length).toBe(3);
  expect(cloud.fields[0]!.name).toBe("x");
  expect(cloud.fields[0]!.offset).toBe(0);
  expect(cloud.fields[0]!.datatype).toBe(sensor_msgs.msg.PointField.FLOAT32);
  expect(cloud.data.byteLength).toBe(48);
  expect(cloud.header.frame_id).toBe("map");
  expect(cloud.header.stamp.sec).toBe(1);
  expect(cloud.header.stamp.nanosec).toBe(2);
  server.stop(true);
});

test("Node publish sends PointCloud2 header and fields", async () => {
  let sampleFrame: Uint8Array | null = null;
  const fixtures = scriptedPeerFixtures();
  let step: "hello" | "ready" | "channel" | "sample" | "done" = "hello";
  const server = Bun.serve({
    port: 0,
    fetch(req, server) {
      if (server.upgrade(req)) return undefined;
      return new Response("expected websocket", { status: 400 });
    },
    websocket: {
      message(ws, message) {
        const bytes =
          message instanceof ArrayBuffer
            ? new Uint8Array(message)
            : typeof message === "string"
              ? new TextEncoder().encode(message)
              : new Uint8Array(message);
        if (step === "hello" && isHello(bytes)) {
          step = "ready";
          ws.send(fixtures.serverHello);
          return;
        }
        if (step === "ready" && bytes[1] === OPCODE_CONTROL) {
          step = "channel";
          ws.send(fixtures.sessionReady);
          return;
        }
        if (step === "channel" && bytes[1] === OPCODE_CONTROL) {
          step = "sample";
          ws.send(fixtures.channelReady);
          return;
        }
        if (bytes[1] === OPCODE_ROS_SAMPLE) {
          sampleFrame = bytes;
          step = "done";
        }
      },
    },
  });

  await init(`ws://127.0.0.1:${server.port}`, {
    wasmUrl: pathToFileUrl(wasmPath),
  });
  const node = new Node("cloud_talker");
  const publisher = node.createPublisher(sensor_msgs.msg.PointCloud2, "points", 10);
  const cloud = new sensor_msgs.msg.PointCloud2();
  cloud.header.frame_id = "camera";
  cloud.header.stamp.sec = 9;
  cloud.header.stamp.nanosec = 8;
  cloud.height = 1;
  cloud.width = 1;
  cloud.point_step = 16;
  cloud.row_step = 16;
  cloud.is_dense = false;
  cloud.fields = [
    Object.assign(new sensor_msgs.msg.PointField(), {
      name: "rgb",
      offset: 0,
      datatype: sensor_msgs.msg.PointField.UINT32,
      count: 1,
    }),
  ];
  cloud.data = new Uint8Array(16);
  publisher.publish(cloud);
  const deadline = Date.now() + 5000;
  while (sampleFrame == null && Date.now() < deadline) {
    await Bun.sleep(10);
  }
  expect(sampleFrame).not.toBeNull();
  expect(sampleFrame!.length).toBeGreaterThan(4);
  server.stop(true);
});

test("init is required and is not callable twice", async () => {
  expect(ok()).toBe(false);
  expect(() => new Node("n")).toThrow("init");
  const server = serveScripted();
  await init(`ws://127.0.0.1:${server.port}`, {
    wasmUrl: pathToFileUrl(wasmPath),
  });
  expect(ok()).toBe(true);
  await expect(
    init(`ws://127.0.0.1:${server.port}`, { wasmUrl: pathToFileUrl(wasmPath) }),
  ).rejects.toThrow("already called");
  server.stop(true);
});

test("Node subscribe delivers PrimitiveScalars without a lease", async () => {
  const fixtures = scriptedPeerFixtures();
  const server = serveScripted({ inboundFrame: fixtures.primitiveScalarsSample });
  await init(`ws://127.0.0.1:${server.port}`, {
    wasmUrl: pathToFileUrl(wasmPath),
  });
  const node = new Node("scalar_listener");
  const sample = await new Promise<InstanceType<typeof rclweb_cdr_interfaces.msg.PrimitiveScalars>>(
    (resolve, reject) => {
      const timer = setTimeout(() => reject(new Error("sample timeout")), 5000);
      node.createSubscription(
        rclweb_cdr_interfaces.msg.PrimitiveScalars,
        "scalars",
        10,
        (msg) => {
          clearTimeout(timer);
          resolve(msg);
        },
      );
    },
  );
  expect(sample.string_value).toBe("hello-scalars");
  expect(sample.int64_value).toBe(-70_000n);
  expect(sample.wstring_value).toBe("wide");
  server.stop(true);
});

test("Node publish sends PrimitiveScalars", async () => {
  let sampleFrame: Uint8Array | null = null;
  const server = serveScripted({
    inboundSample: false,
    onOutboundSample: (bytes) => {
      sampleFrame = bytes;
    },
  });
  await init(`ws://127.0.0.1:${server.port}`, {
    wasmUrl: pathToFileUrl(wasmPath),
  });
  const node = new Node("scalar_talker");
  const publisher = node.createPublisher(
    rclweb_cdr_interfaces.msg.PrimitiveScalars,
    "scalars",
    10,
  );
  const message = new rclweb_cdr_interfaces.msg.PrimitiveScalars();
  message.string_value = "hello-scalars";
  message.int64_value = -70_000n;
  message.uint64_value = 80_000n;
  message.bool_value = true;
  publisher.publish(message);
  const deadline = Date.now() + 5000;
  while (sampleFrame == null && Date.now() < deadline) {
    await Bun.sleep(10);
  }
  expect(sampleFrame).not.toBeNull();
  expect(sampleFrame!.length).toBeGreaterThan(4);
  server.stop(true);
});

test("Node subscribe delivers NestedSample collections", async () => {
  const fixtures = scriptedPeerFixtures();
  const server = serveScripted({ inboundFrame: fixtures.nestedSample });
  await init(`ws://127.0.0.1:${server.port}`, {
    wasmUrl: pathToFileUrl(wasmPath),
  });
  const node = new Node("nested_listener");
  const sample = await new Promise<InstanceType<typeof rclweb_cdr_interfaces.msg.NestedSample>>(
    (resolve, reject) => {
      const timer = setTimeout(() => reject(new Error("nested timeout")), 5000);
      node.createSubscription(
        rclweb_cdr_interfaces.msg.NestedSample,
        "nested",
        10,
        (msg) => {
          clearTimeout(timer);
          resolve(msg);
        },
      );
    },
  );
  expect(sample.stamp.sec).toBe(11);
  expect(sample.stamp.nanosec).toBe(22);
  expect(sample.scalars.string_value).toBe("hello-scalars");
  expect(sample.collections.bounded_string).toBe("abc");
  expect([...sample.collections.bytes_value]).toEqual([10, 20, 30]);
  server.stop(true);
});

test("Node createClient EchoNested round-trips typed request and response", async () => {
  const fixtures = scriptedPeerFixtures();
  let step: "hello" | "ready" | "open" | "call" = "hello";
  const server = Bun.serve({
    port: 0,
    fetch(req, server) {
      if (server.upgrade(req)) return undefined;
      return new Response("expected websocket", { status: 400 });
    },
    websocket: {
      message(ws, message) {
        const bytes =
          message instanceof ArrayBuffer
            ? new Uint8Array(message)
            : typeof message === "string"
              ? new TextEncoder().encode(message)
              : new Uint8Array(message);
        if (step === "hello" && isHello(bytes)) {
          step = "ready";
          ws.send(fixtures.serverHello);
          return;
        }
        if (step === "ready" && bytes[1] === OPCODE_CONTROL) {
          step = "open";
          ws.send(fixtures.sessionReady);
          return;
        }
        if (step === "open" && bytes[1] === OPCODE_CONTROL) {
          step = "call";
          ws.send(fixtures.serviceChannelReady);
          return;
        }
        if (step === "call" && bytes[1] === OPCODE_SERVICE_REQUEST) {
          const response = replaceFramePayload(bytes, fixtures.echoNestedResponseCdr);
          response[1] = OPCODE_SERVICE_RESPONSE;
          ws.send(response);
        }
      },
    },
  });

  await init(`ws://127.0.0.1:${server.port}`, {
    wasmUrl: pathToFileUrl(wasmPath),
  });
  const node = new Node("echo_client");
  const client = node.createClient(rclweb_cdr_interfaces.srv.EchoNested, "echo");
  expect(await client.waitForService()).toBe(true);
  const req = new rclweb_cdr_interfaces.srv.EchoNested.Request();
  req.input.stamp.sec = 11;
  req.input.stamp.nanosec = 22;
  req.input.scalars.string_value = "hello-scalars";
  req.input.scalars.int64_value = -70_000n;
  req.input.collections.fixed_i32 = [1, 2, 3];
  req.input.collections.bounded_string = "abc";
  req.input.collections.bytes_value = new Uint8Array([10, 20, 30]);
  const res = await client.sendRequest(req);
  expect(res.accepted).toBe(true);
  expect(res.output.stamp.sec).toBe(11);
  expect(res.output.scalars.string_value).toBe("hello-scalars");
  expect(res.output.scalars.int64_value).toBe(-70_000n);
  expect(res.output.collections.bounded_string).toBe("abc");
  server.stop(true);
});

test("Node createClient still sends untyped CDR for AddTwoInts", async () => {
  const fixtures = scriptedPeerFixtures();
  const request = new TextEncoder().encode("req-bytes");
  let step: "hello" | "ready" | "open" | "call" = "hello";
  const server = Bun.serve({
    port: 0,
    fetch(req, server) {
      if (server.upgrade(req)) return undefined;
      return new Response("expected websocket", { status: 400 });
    },
    websocket: {
      message(ws, message) {
        const bytes =
          message instanceof ArrayBuffer
            ? new Uint8Array(message)
            : typeof message === "string"
              ? new TextEncoder().encode(message)
              : new Uint8Array(message);
        if (step === "hello" && isHello(bytes)) {
          step = "ready";
          ws.send(fixtures.serverHello);
          return;
        }
        if (step === "ready" && bytes[1] === OPCODE_CONTROL) {
          step = "open";
          ws.send(fixtures.sessionReady);
          return;
        }
        if (step === "open" && bytes[1] === OPCODE_CONTROL) {
          step = "call";
          ws.send(fixtures.serviceChannelReady);
          return;
        }
        if (step === "call" && bytes[1] === OPCODE_SERVICE_REQUEST) {
          const response = bytes.slice();
          response[1] = OPCODE_SERVICE_RESPONSE;
          ws.send(response);
        }
      },
    },
  });

  await init(`ws://127.0.0.1:${server.port}`, {
    wasmUrl: pathToFileUrl(wasmPath),
  });
  const node = new Node("add_client");
  const client = node.createClient(
    { typeName: "example_interfaces/srv/AddTwoInts" },
    "add_two_ints",
  );
  const response = await client.sendRequest(request);
  expect([...response]).toEqual([...request]);
  server.stop(true);
});

test("Node createActionClient MeasureSequence round-trips typed goal and result", async () => {
  const fixtures = scriptedPeerFixtures();
  let step: "hello" | "ready" | "open" | "goal" = "hello";
  const server = Bun.serve({
    port: 0,
    fetch(req, server) {
      if (server.upgrade(req)) return undefined;
      return new Response("expected websocket", { status: 400 });
    },
    websocket: {
      message(ws, message) {
        const bytes =
          message instanceof ArrayBuffer
            ? new Uint8Array(message)
            : typeof message === "string"
              ? new TextEncoder().encode(message)
              : new Uint8Array(message);
        if (step === "hello" && isHello(bytes)) {
          step = "ready";
          ws.send(fixtures.serverHello);
          return;
        }
        if (step === "ready" && bytes[1] === OPCODE_CONTROL) {
          step = "open";
          ws.send(fixtures.sessionReady);
          return;
        }
        if (step === "open" && bytes[1] === OPCODE_CONTROL) {
          step = "goal";
          ws.send(fixtures.actionChannelReady);
          return;
        }
        if (step === "goal" && bytes[1] === OPCODE_ACTION_GOAL) {
          const response = replaceFramePayload(bytes, fixtures.measureSequenceResultCdr);
          response[1] = OPCODE_ACTION_RESULT;
          ws.send(response);
        }
      },
    },
  });

  await init(`ws://127.0.0.1:${server.port}`, {
    wasmUrl: pathToFileUrl(wasmPath),
  });
  const node = new Node("seq_client");
  const client = node.createActionClient(
    rclweb_cdr_interfaces.action.MeasureSequence,
    "seq",
  );
  expect(await client.waitForAction()).toBe(true);
  const goal = new rclweb_cdr_interfaces.action.MeasureSequence.Goal();
  goal.target.fixed_i32 = [1, 2, 3];
  goal.target.bounded_f64 = [1.0, 2.0];
  goal.target.bounded_string = "abc";
  goal.target.bytes_value = new Uint8Array([10, 20, 30]);
  const { result } = client.sendGoal(goal);
  const res = await result;
  expect(res.result.stamp.sec).toBe(11);
  expect(res.result.scalars.string_value).toBe("hello-scalars");
  expect(res.result.collections.bounded_string).toBe("abc");
  server.stop(true);
});

test("Node graph getters match rclcpp names without GraphSnapshot types", async () => {
  const fixtures = scriptedPeerFixtures();
  let step: "hello" | "ready" | "done" = "hello";
  const server = Bun.serve({
    port: 0,
    fetch(req, server) {
      if (server.upgrade(req)) return undefined;
      return new Response("expected websocket", { status: 400 });
    },
    websocket: {
      message(ws, message) {
        const bytes =
          message instanceof ArrayBuffer
            ? new Uint8Array(message)
            : typeof message === "string"
              ? new TextEncoder().encode(message)
              : new Uint8Array(message);
        if (step === "hello" && isHello(bytes)) {
          step = "ready";
          ws.send(fixtures.serverHello);
          return;
        }
        if (step === "ready" && bytes[1] === OPCODE_CONTROL) {
          step = "done";
          ws.send(fixtures.sessionReady);
          ws.send(fixtures.graphSnapshot);
        }
      },
    },
  });

  await init(`ws://127.0.0.1:${server.port}`, {
    wasmUrl: pathToFileUrl(wasmPath),
  });
  const node = new Node("graph_listener");
  await waitUntil(() => node.getNodeNames().includes("/talker"));
  expect(node.getNodeNames()).toEqual(["/talker"]);
  expect(node.getTopicNamesAndTypes()).toEqual([
    { name: "/chatter", types: ["std_msgs/msg/String"] },
  ]);
  expect(node.countPublishers("chatter")).toBe(1);
  expect(node.countPublishers("/chatter")).toBe(1);
  expect(node.countSubscribers("chatter")).toBe(0);
  expect(node.getServiceNamesAndTypes()).toEqual([
    { name: "/add_two_ints", types: ["example_interfaces/srv/AddTwoInts"] },
  ]);
  expect(node.getActionNamesAndTypes()).toEqual([]);
  server.stop(true);
});

test("explicit contexts bind their own nodes and close independently of the default", async () => {
  let closedFirst = 0;
  let closedSecond = 0;
  const firstPeer = serveScripted({ onClose: () => closedFirst++ });
  const secondPeer = serveScripted({ onClose: () => closedSecond++ });
  const defaultPeer = serveScripted();
  const options = { wasmUrl: pathToFileUrl(wasmPath) };
  let first: RclwebContext | undefined;
  let second: RclwebContext | undefined;
  try {
    first = await createContext(`ws://127.0.0.1:${firstPeer.port}`, options);
    second = await createContext(`ws://127.0.0.1:${secondPeer.port}`, options);
    expect(first.ok()).toBe(true);
    expect(second.ok()).toBe(true);
    expect(ok()).toBe(false);
    expect(() => new Node("no_default")).toThrow("Node requires rclweb.init()");
    const initialNode = first.createNode("first", "/a");
    expect(initialNode.getNamespace()).toBe("/a");
    const receive = (node: Node) =>
      new Promise<string>((resolve, reject) => {
        const timer = setTimeout(() => reject(new Error("sample timeout")), 5000);
        node.createSubscription(std_msgs.msg.String, "chatter", 10, (msg) => {
          clearTimeout(timer);
          resolve(msg.data);
        });
      });
    expect(await receive(initialNode)).toBe("hello-from-fixture");

    const pendingInit = init(`ws://127.0.0.1:${defaultPeer.port}`, options);
    await expect(init(`ws://127.0.0.1:${defaultPeer.port}`, options)).rejects.toThrow("already called");
    await pendingInit;
    const legacyNode = new Node("legacy");
    expect(legacyNode.getName()).toBe("legacy");
    const defaultSpin = spin();
    let secondStopped = false;
    const secondSpin = second.spin().then(() => { secondStopped = true; });
    const firstSpin = first.spin();
    const firstClose = first.shutdown();
    expect(first.shutdown()).toBe(firstClose);
    await Promise.all([firstClose, firstSpin]);
    await waitUntil(() => closedFirst === 1);
    expect(first.ok()).toBe(false);
    expect(() => first!.createNode("closed")).toThrow("active rclweb context");
    expect(ok()).toBe(true);
    expect(second.ok()).toBe(true);
    expect(closedSecond).toBe(0);
    expect(secondStopped).toBe(false);

    await shutdown();
    await defaultSpin;
    expect(ok()).toBe(false);
    expect(second.ok()).toBe(true);
    expect(await receive(new Node("second", "/b", second))).toBe("hello-from-fixture");
    expect(secondStopped).toBe(false);
    await second.shutdown();
    await secondSpin;
    await waitUntil(() => closedSecond === 1);
    expect(second.ok()).toBe(false);
  } finally {
    await Promise.allSettled([first?.shutdown(), second?.shutdown(), shutdown()]);
    firstPeer.stop(true);
    secondPeer.stop(true);
    defaultPeer.stop(true);
  }
});

for (const inline of [true, false]) {
  const fault = inline ? "transport-close" : "stall";
  test(`Topic ready rejects on ${inline ? "remote transport loss" : "shutdown"} (${inline ? "inline" : "worker"})`, async () => {
    const server = serveScripted({ failOnOpen: fault });
    try {
      await init(`ws://127.0.0.1:${server.port}`, { wasmUrl: pathToFileUrl(wasmPath), inline });
      const node = new Node("pending_topics");
      const publisher = node.createPublisher(std_msgs.msg.String, "pending");
      const subscription = node.createSubscription(std_msgs.msg.String, "pending", 10, () => {
        throw new Error("failed topic delivered a sample");
      });
      const ready = Promise.allSettled([publisher.ready(), subscription.ready()]);
      if (!inline) await shutdown();
      for (const outcome of await ready) {
        expect(outcome.status).toBe("rejected");
        if (outcome.status === "rejected") {
          expect(String(outcome.reason)).toMatch(/session closed|websocket error/);
        }
      }
    } finally {
      server.stop(true);
    }
  });
}
