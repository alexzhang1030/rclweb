# How to use rcl-web

`rcl-web` is the browser package. You connect once, construct a `Node`,
then create publishers, subscriptions, service clients/servers, and
action clients/servers. Names and QoS follow rclcpp. The type argument
is a value (`std_msgs.msg.String`) because TypeScript has no
`create_publisher<T>(topic)`.

Method list: [API reference](./api.md).

## Install

```bash
npm install rcl-web
```

On the machine that can see the ROS 2 graph, start the edge process
(`docker run … rclwebd:jazzy`). `init()` talks to
`ws://127.0.0.1:8794/ws`. How to run that process:
[deploy](./deploy.md).

```ts
import {
  init,
  Node,
  std_msgs,
  sensor_msgs,
  rclweb_cdr_interfaces,
  QoS,
} from "rcl-web";
```

## Connect

```ts
await init();
```

That is the local default. Another host after
`RCLWEBD_OFFER_WEBTRANSPORT=1` on the robot, page on
`http://127.0.0.1`, Chromium. No CA:

```ts
await init("192.168.1.10");
```

That is WebTransport (QUIC). A tab opened via a LAN IP is not a secure
context. `init` throws instead of silently using WebSocket. Pass
`{ transport: "websocket" }` only to skip QUIC. Recipe:
[Intranet WebTransport](./deploy.md#intranet-webtransport).

Call `init` once. A second call throws until `shutdown()`.

| Function | What it does |
|---|---|
| `init()` | Connect. Local default is `ws://127.0.0.1:8794/ws`. Required before `new Node`. |
| `ok()` | `true` after `init`, `false` after `shutdown`. |
| `shutdown()` | Close the session. Existing nodes stop. |
| `spin()` | Wait until `shutdown()`. The browser already delivers callbacks; you do not need this for messages to arrive. |

Optional second argument (`InitOptions`): `reconnect`, `transport`,
local-dev WebTransport hashes. Applications leave it unset. See
[InitOptions](./api.md#initoptions).

`reconnect: true` opens a **new** session on disconnect and re-creates
your topics, services, and actions. In-flight `sendRequest` / `sendGoal`
promises reject with `"session reconnected"`.

### Resume one read-only subscription (development)

An opted-in authenticated WebSocket can keep **one** reliable,
transient-local topic subscription across a short network interruption.
The publisher must offer compatible QoS. All ordinary SDK connections,
including fresh reconnect, keep their existing behavior.

```ts
import { createContext, std_msgs } from "rcl-web";

const ctx = await createContext("wss://gateway.example/ws", {
  transport: "websocket",
  reconnect: true,
  subscriptionResume: {
    credential: getCurrentGatewayOidcToken,
    onGap: (error) => console.error("Cannot resume; start a new view", error),
  },
});
const monitor = ctx.createNode("status_monitor");
monitor.createSubscription(std_msgs.msg.String, "/status", 10, (message) => {
  console.log(message.data);
});
```

Your app supplies `getCurrentGatewayOidcToken` using its existing credential
source. The SDK calls it on each connection and does not put credentials
in URLs or persist them. Only loopback permits cleartext WebSocket.
The gateway must enable the profile with `RCLWEBD_SUBSCRIPTION_RESUME=1`
and configure OIDC. Embedded hosts can set `offer_subscription_resume`
on their `GatewayConfig`. Only J-FT (Jazzy / Fast DDS) supports this profile.
Other rows keep ordinary sessions and do not negotiate resume, even with the
flag enabled. Leave `subscriptionResume` unset on those rows to use ordinary
reconnect. The experimental browser path uses the inline host.

The same gateway owner retains at most 32 frames/256 KiB for 15 seconds
after disconnect. Missing or expired history, an incompatible gateway,
or authentication failure are explicit failures; there is no silent fresh
fallback. Close the failed context and connect again deliberately if a
new baseline is wanted. A context restart, process restart, or new page
does not recover past data. This covers continuity after the gateway
receives a DDS sample, not completeness of the upstream DDS stream.
No publishers, service, action or other effectful channels can use this
profile; none of those operations can be replayed by reconnect.

## Connect to two gateways

Use `createContext` when one application needs independent connections.
This API is on the development branch; the v0.0.6 npm release uses `init`.

```ts
import { createContext, std_msgs } from "rcl-web";

const local = await createContext("ws://127.0.0.1:8794/ws");
const lab = await createContext("wss://lab.example/ws");

const monitor = lab.createNode("monitor");
monitor.createSubscription(std_msgs.msg.String, "/status", 10, (msg) => {
  console.log(msg.data);
});

// On teardown:
monitor.destroy();
await lab.shutdown(); // local is still available
await local.shutdown();
```

The default `init()` / `new Node()` workflow stays independent of these
contexts. Each has the same URL and reconnect options, but owns a
separate connection to a gateway.

## Connect over an application-owned MessagePort

On the development branch, the same `Node` API can also use a dedicated
`MessagePort` instead of a WebSocket or WebTransport connection. Supply
the SDK Wasm bytes yourself; the SDK does not fetch or open a socket in
this mode. Use this when your application already hosts an R2WP peer,
not as a browser-to-DDS connection.

```ts
import { createContext, std_msgs } from "rcl-web";

// peerPort is already connected to the application's R2WP peer;
// wasmBytes contains the SDK's rclweb.wasm.
const bootstrap = new AbortController();
const context = await createContext({
  port: peerPort,
  wasmBytes,
  signal: bootstrap.signal,
});
const monitor = context.createNode("monitor");
monitor.createSubscription(std_msgs.msg.String, "/status", 10, (msg) => {
  console.log(msg.data);
});

// On teardown:
monitor.destroy();
await context.shutdown();
```

Use one full R2WP record per `ArrayBuffer` message in each direction.
The SDK transfers its own outbound copy, not caller-owned buffers.
Hand over a fresh, dedicated port: shutdown or failed bootstrap closes
that endpoint. Bootstrap must reach `SessionReady` within 10 seconds
after the port starts. Call `bootstrap.abort()` to cancel a pending
bootstrap. A signal that is already aborted leaves the port untouched;
after the SDK takes it, cancellation closes that endpoint. Aborting
after the context is ready does nothing; call `context.shutdown()`
instead. There is no automatic reconnect or portable
notification that the other endpoint closed. Existing URL contexts
continue to use the WebSocket or WebTransport path.

## Node

```ts
const node = new Node("talker");
const namespaced = new Node("talker", "/demo");
```

Relative names (`"chatter"`) resolve under the node namespace, same as
rclcpp: `/chatter` vs `/demo/chatter`. Absolute names (`"/chatter"`)
stay absolute.

`node.destroy()` cancels timers and closes every publisher, subscription,
client, and server created on that node.

## Topics

`10` means KeepLast(10) + reliable.

```ts
const pub = node.createPublisher(std_msgs.msg.String, "chatter", 10);
const out = new std_msgs.msg.String();
out.data = "hello from the browser";
pub.publish(out);

node.createSubscription(std_msgs.msg.String, "chatter", 10, (msg) => {
  console.log(msg.data);
});
```

Point cloud (field names are ROS IDL, snake_case):

```ts
const cloudPub = node.createPublisher(sensor_msgs.msg.PointCloud2, "points", 10);
const cloud = new sensor_msgs.msg.PointCloud2();
cloud.header.frame_id = "map";
cloud.height = 1;
cloud.width = 4;
cloud.point_step = 12;
cloud.row_step = 48;
cloud.is_dense = true;
cloud.fields = [
  Object.assign(new sensor_msgs.msg.PointField(), {
    name: "x",
    offset: 0,
    datatype: sensor_msgs.msg.PointField.FLOAT32,
    count: 1,
  }),
  Object.assign(new sensor_msgs.msg.PointField(), {
    name: "y",
    offset: 4,
    datatype: sensor_msgs.msg.PointField.FLOAT32,
    count: 1,
  }),
  Object.assign(new sensor_msgs.msg.PointField(), {
    name: "z",
    offset: 8,
    datatype: sensor_msgs.msg.PointField.FLOAT32,
    count: 1,
  }),
];
cloud.data = new Uint8Array(48);
cloudPub.publish(cloud);

node.createSubscription(sensor_msgs.msg.PointCloud2, "points", 10, (msg) => {
  console.log(msg.width, msg.data.byteLength);
});
```

Best-effort:

```ts
node.createPublisher(std_msgs.msg.String, "chatter", new QoS(10).bestEffort());
```

The callback gets an owned message. You do not release a lease.

Typed topic types: the ROS 2 core interface packages shipped in
`rcl-web` (`std_msgs.msg.Int32`, `geometry_msgs.msg.Twist`,
`builtin_interfaces.msg.Duration`, …), plus `std_msgs.msg.String`,
`sensor_msgs.msg.PointCloud2`, and the conformance corpus
`rclweb_cdr_interfaces.msg.{PrimitiveScalars,Collections,NestedSample}`.
`int64` / `uint64` are `bigint`.

`createWallTimer(periodMs, callback)` is `setInterval` scoped to the node.

## Services

Generated type (`EchoNested` is a class pair, not CDR):

```ts
const echo = node.createClient(rclweb_cdr_interfaces.srv.EchoNested, "echo");
await echo.waitForService();
const req = new rclweb_cdr_interfaces.srv.EchoNested.Request();
req.input.scalars.string_value = "ping";
const res = await echo.sendRequest(req);
console.log(res.accepted, res.output.scalars.string_value);

node.createService(rclweb_cdr_interfaces.srv.EchoNested, "echo", (request) => {
  const response = new rclweb_cdr_interfaces.srv.EchoNested.Response();
  response.output = request.input;
  response.accepted = true;
  return response;
});
```

Any other service type is raw CDR:

```ts
const add = node.createClient(
  { typeName: "example_interfaces/srv/AddTwoInts" },
  "add_two_ints",
);
await add.waitForService();
const responseCdr = await add.sendRequest(requestCdr);
```

`waitForService()` is `true` when the channel opened, `false` if it
failed.

## Actions

```ts
const seq = node.createActionClient(
  rclweb_cdr_interfaces.action.MeasureSequence,
  "seq",
);
await seq.waitForAction();
seq.onFeedback((fb) => {
  console.log(fb.progress);
});
const goal = new rclweb_cdr_interfaces.action.MeasureSequence.Goal();
const { operationId, result } = seq.sendGoal(goal);
const done = await result;
console.log(done.result.stamp.sec);
// seq.cancel(await operationId);
```

Server:

```ts
const server = node.createActionServer(
  rclweb_cdr_interfaces.action.MeasureSequence,
  "seq",
  {
    onGoal(goal, operationId) {
      const fb = new rclweb_cdr_interfaces.action.MeasureSequence.Feedback();
      fb.progress = 1;
      server.sendFeedback(operationId, fb);
      const result = new rclweb_cdr_interfaces.action.MeasureSequence.Result();
      server.sendResult(operationId, result);
    },
    onCancel(_operationId) {},
  },
);
```

Other action types take and return `Uint8Array` CDR.
`sendStatus(operationId, statusCdr)` is always CDR.

## Graph

```ts
node.onGraphChange(() => {
  console.log(node.getNodeNames());
  console.log(node.getTopicNamesAndTypes());
  console.log(node.getServiceNamesAndTypes());
  console.log(node.getActionNamesAndTypes());
});
console.log(node.countPublishers("chatter"));
console.log(node.countSubscribers("chatter"));
```

These are the last graph the gateway pushed. Relative topic names in
`countPublishers` / `countSubscribers` resolve under this node.

## Your own message types

After `npm install rcl-web`, generate TypeScript from a ROS 2 interface
package (the directory that contains `msg/`, `srv/`, and/or `action/`):

```bash
npx rcl-web gen --package ./my_interfaces --out src/generated/my_interfaces.ts
```

Several packages in one folder:

```bash
npx rcl-web gen --root /opt/ros/jazzy/share --out src/generated
```

`--out file.ts` writes runtime classes. `--out file.d.ts` writes types
only. A directory writes one file per package.

Compile and install the same ROS interface package into the native gateway’s
sourced environment. Then explicitly enable the generated codec catalog
before opening any of its channels:

```ts
import { init, Node } from "rcl-web";
import { enableGeneratedCodecs, my_interfaces } from "./generated/my_interfaces.ts";

enableGeneratedCodecs();
await init();
const node = new Node("ui");

const status = new my_interfaces.msg.Status();
status.battery = 0.8;
node.createPublisher(my_interfaces.msg.Status, "status", 10).publish(status);
node.createSubscription(my_interfaces.msg.Status, "status", 10, (sample) => {
  console.log(sample.battery);
});

const modeService = node.createClient(my_interfaces.srv.SetMode, "set_mode");
const request = new my_interfaces.srv.SetMode.Request();
const response = await modeService.sendRequest(request);

const watch = node.createActionClient(my_interfaces.action.Watch, "watch");
watch.onFeedback((feedback) => console.log(feedback));
const goal = watch.sendGoal(new my_interfaces.action.Watch.Goal());
const result = await goal.result;
// To cancel a live goal instead: watch.cancel(await goal.operationId);

```

The generated classes use ROS field names, `bigint` for 64-bit integers,
and `Uint8Array` for byte arrays. The same CDR codec handles nested message
classes, typed service request/response and action client goal/feedback/result.
The existing cancellation API targets a single operation ID. The corresponding
typed result promise rejects on native canceled/aborted terminal status.
Built-in and raw CDR paths remain available; this opt-in does not add typed
custom browser-side action servers.
Use a runtime `.ts` module, not `.d.ts`, for codecs. Supply all non-built-in
nested layouts together in the same generated module. Missing codecs,
conflicting names, invalid fields, invalid CDR, recursive layouts and payloads
over the custom budgets are rejected. OMG `.idl` input is not supported.

**Checked Jazzy topics:** pass `--checked-jazzy` and generate from the
interface package **installed by Jazzy's ROS build** (the share directory
including the generated type-description JSON), not from an unbuilt source
tree. The checked generator currently requires all nested topic layouts in
that installed package:

```bash
npx rcl-web gen --checked-jazzy --package /path/to/install/share/my_interfaces --out src/generated/my_interfaces.ts
```

The generated topic catalog carries the ROS-produced REP-2011 RIHS.
Readiness rejects if the gateway lacks native checking, the installed
identity is unavailable, or the native topic identity differs. Call
`await subscription.ready()` or `await publisher.ready()` to handle that
error before delivery or publication. Queued publications do not survive a
refused open. This mode does not verify custom services or actions.

**Checked Humble/Fast DDS topics (H-FT):** Humble doesn't provide native RIHS
for this check. For self-contained custom topic packages, provision a
recursive bundle and native receipt directly from a fresh ROS installation:

```bash
npx rcl-web gen --provision-humble --package /robot/install/share/my_interfaces --out /etc/rclweb/bundles
export RCLWEBD_HUMBLE_SCHEMA_DIR=/etc/rclweb/bundles

npx rcl-web gen --checked-humble --package /app/install/share/my_interfaces --out src/generated/my_interfaces.ts
```

Build both installations from the intended ROS package. The gateway directory
is trusted operator data: protect the receipt and installed ROS files from
writes, provision them from the same build, and restart the gateway after
replacing that deployment. Don't recreate receipts from mixed or edited
installations. The gateway checks the canonical recursive bundle, installed
sources, and artifact hashes against the libraries actually loaded for the
local native attachment. Missing, stale or inconsistent proof fails before
attach, surfaced through the same `ready()` promises. A gateway without the
negotiated checked capability is not a fallback.

Checked H-FT runs on Linux and supports nested dependencies within the same installed package
only. It verifies the gateway's local native attachment, not the identity of
every remote DDS peer. Custom service and action identity checking are not
included.

**Legacy same-package contract:** without a checked flag, custom catalogs
use the previous unchecked path. Deploy the exact interface definitions used
by the browser on the native ROS host. Existing row-specific placeholders
are not proof of identity, and the browser does not install native interfaces.
The external-browser acceptance matrix covers Jazzy/Fast DDS (J-FT) and
Humble/Fast DDS (H-FT) with a host-local peer, not other rows or cross-host DDS.

The packed npm artifact is exercised by the
[custom interface browser smoke](../examples/custom-interfaces/README.md).

## Read an unknown Jazzy topic

An operator can set `RCLWEBD_DYNAMIC_TOPICS=/sensors/reading` to expose native
schemas for exact topic names on a Jazzy gateway. Existing domain and subscribe
ACL checks still apply. On HTTPS or localhost, the stock SDK can decode a
listed topic without a generated module:

```ts
await init();
const node = new Node("sensor_ui");
const reading = await node.subscribeDiscovered("/sensors/reading", (fields) => {
  console.log(fields);
});
await reading.destroy();
```

The browser verifies the native REP-2011 identity, then opens a checked
subscription. Descriptions are bounded data, not downloaded code. Unsupported
layouts, ambiguous or unlisted topics, and older gateways fail without
falling back to an unchecked subscription. Discovered channels do not reopen
automatically after reconnect; rediscover to get the new gateway's identity.
This checks the native schema at the gateway, not each remote DDS publisher.

Discovery is read-only and Jazzy-only. Generated definitions remain available
for application-specific types, publishing, services and actions.

## Public vs internal

| Import | Use |
|---|---|
| `rcl-web` | Application code. `init`, `Node`, message types, QoS. |
| `rcl-web/internal` | Do not import. Host, wasm ABI, sample leases. |

## Example

[`examples/subscribe-chatter`](../examples/subscribe-chatter/) is a page
that subscribes and publishes `/chatter`.
