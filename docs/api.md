# API reference

Public exports of `rcl-web`. How to put them together:
[node, topics, services, actions](./typescript.md).

```ts
import {
  createContext,
  init,
  ok,
  shutdown,
  spin,
  DEFAULT_INIT_URL,
  Node,
  Publisher,
  Subscription,
  Client,
  Service,
  ActionClient,
  ActionServer,
  WallTimer,
  QoS,
  KeepLast,
  builtin_interfaces,
  std_msgs,
  geometry_msgs,
  sensor_msgs,
  rclweb_cdr_interfaces,
} from "rcl-web";
```

## Context

```ts
await init(): Promise<void>
await init(options: InitOptions): Promise<void>
await init(url: string, options?: InitOptions): Promise<void>
ok(): boolean
await shutdown(): Promise<void>
await spin(node?: unknown): Promise<void>
```

`init()` talks to `DEFAULT_INIT_URL` (`ws://127.0.0.1:8794/ws`), the
same bind as host `rclwebd`. Pass a host only when ROS is on another
machine. `init` throws if a context already exists. `Node` throws if
`init` has not run. `spin` waits until `shutdown()`; the browser event
loop already runs subscription and service callbacks.

### Independent contexts

```ts
await createContext(): Promise<RclwebContext>
await createContext(options: InitOptions): Promise<RclwebContext>
await createContext(options: MessagePortContextOptions): Promise<RclwebContext>
await createContext(url: string, options?: InitOptions): Promise<RclwebContext>
```

Each call opens its own gateway connection without changing the default
used by `init()` and `new Node(name)`. An `RclwebContext` exposes
`createNode(name, namespace?)`, `ok()`, `spin()`, and `shutdown()`.
`ok()` reports the local lifecycle, not gateway health. `spin()` resolves
when that context finishes shutting down. Repeated `shutdown()` calls
share one close operation and only affect that context. Destroy nodes
before shutting down to clear any node-owned timers.

For an application-owned connection, `MessagePortContextOptions` supplies
`{ port: MessagePort, wasmBytes: ArrayBuffer }`. The context uses the
given port and Wasm on the calling thread, never fetches a URL, and does
not start a Worker. The peer must implement R2WP. This mode does not
provide automatic reconnect; use a fresh port for another context.
An optional `signal: AbortSignal` cancels bootstrap, not a ready session.
If it is already aborted, the call rejects without taking the port;
an abort after the port is claimed rejects with `signal.reason` and
closes that endpoint. Once ready, use `shutdown()`. See
[the MessagePort example](./typescript.md#connect-over-an-application-owned-messageport).

## InitOptions

All fields optional. Leave the object off unless you need one of these.

| Field | Default | Meaning |
|---|---|---|
| `reconnect` | `false` | On transport close, start a new session and re-open channels. In-flight calls reject with `"session reconnected"`. |
| `reconnectAttempts` | `3` | Cap for `reconnect`. |
| `subscriptionResume` | omitted | Opt into one authenticated read-only reliable subscription over WebSocket. See [resume profile](./typescript.md#resume-one-read-only-subscription-development). |
| `transport` | auto | Unset: WebSocket for loopback / `init()`. WebTransport (QUIC) for a remote host on the default ports. A LAN-IP page throws. Set `websocket` to skip QUIC. |
| `serverCertificateHashes` | — | Local-dev WebTransport hashes (`algorithm: "sha-256"`). |
| `fetchLocalDevTls` | — | Fetch `{origin}/local-dev/tls` when hashes are omitted. |
| `localDevTlsOrigin` | WT `:4433` → HTTP `:8794` | HTTP origin for that fetch. Custom WT ports need this. |
| `inline` | `false` | Run wasm on the calling thread. Tests only; browsers leave this off. |
| `wasmUrl` | next to the bundle | Override `rclweb.wasm`. |
| `workerUrl` | next to the bundle | Override the I/O Worker module. |

Helpers: `fetchLocalDevTlsHashes`, `decodeCertificateHashValue`,
`httpOriginFromWebTransportUrl`, `resolveGatewayConnect`. Intranet
`init` on a LAN-IP page throws `IntranetQuicRequiresSecureContextError`.
See [local-dev TLS](./adr/0011-local-dev-webtransport-tls.md) and
[intranet certificates](./deploy.md#intranet-certificates).

## Node

```ts
new Node(name: string, namespace?: string, context?: RclwebContext)
```

`namespace` defaults to `""`. Omit `context` to use the default connection, or
use `context.createNode(name, namespace?)`. Relative names resolve as in rclcpp
(`"chatter"` → `/chatter`, or `/ns/chatter` when the namespace is `/ns`).

| Method | Returns |
|---|---|
| `getName()` | Node name. |
| `getNamespace()` | Namespace string. |
| `createPublisher(type, topic, qos?)` | [`Publisher`](#publisher) |
| `createSubscription(type, topic, qos, callback)` | [`Subscription`](#subscription) |
| `createClient(type, service)` | [`Client`](#client) |
| `createService(type, service, handler)` | [`Service`](#service) |
| `createActionClient(type, action)` | [`ActionClient`](#actionclient) |
| `createActionServer(type, action, handlers?)` | [`ActionServer`](#actionserver) |
| `createWallTimer(periodMs, callback)` | [`WallTimer`](#walltimer) |
| `getNodeNames()` | Fully qualified names from the last graph. |
| `getTopicNamesAndTypes()` | `{ name, types }[]` |
| `getServiceNamesAndTypes()` | `{ name, types }[]` |
| `getActionNamesAndTypes()` | `{ name, types }[]` |
| `countPublishers(topic)` | Count; relative `topic` uses this namespace. |
| `countSubscribers(topic)` | Same. |
| `onGraphChange(callback)` | Fires when the gateway pushes a new graph. Call the getters from the callback. |
| `destroy()` | Cancel timers and close every entity created on this node. |

`qos` is a `number` or [`QoS`](#qos). A number is KeepLast(n) + reliable.
`createPublisher` defaults to `10` when `qos` is omitted.
`createSubscription` requires `qos`.

## Publisher

```ts
publisher.topic: string
publisher.typeName: string
publisher.publish(message): void
publisher.destroy(): void
```

`publish` encodes and sends. It does not throw if the channel is still
opening; the send runs when the channel is ready.

## Subscription

```ts
subscription.topic: string
subscription.typeName: string
subscription.destroy(): void
```

`callback(msg)` receives an owned message. PointCloud2 `data` is a copy.

```ts
type SubscriptionCallback<T> = (msg: T) => void
```

## Client

```ts
client.name: string
client.typeName: string
await client.waitForService(): Promise<boolean>
await client.sendRequest(request): Promise<response>
client.destroy(): void
```

Generated service (`rclweb_cdr_interfaces.srv.EchoNested`): `request` /
`response` are ROS classes. Any other `{ typeName }` is `Uint8Array` CDR
both ways. `waitForService` is `false` if the channel failed to open.

## Service

```ts
service.name: string
service.typeName: string
service.destroy(): void
```

`handler(request)` may return the response or a `Promise` of it. Same
typed-vs-CDR rule as `createClient`.

## ActionClient

```ts
client.name: string
client.typeName: string
await client.waitForAction(): Promise<boolean>
client.onFeedback((feedback, operationId) => void): void
client.sendGoal(goal): { operationId: Promise<Uint8Array>; result: Promise<result> }
client.cancel(operationId: Uint8Array): void
client.destroy(): void
```

Generated action (`rclweb_cdr_interfaces.action.MeasureSequence`):
`Goal` / `Result` / `Feedback` classes. Other `{ typeName }` values are
CDR `Uint8Array`. Register `onFeedback` before `sendGoal` if you need
the first feedback frame.

## ActionServer

```ts
server.name: string
server.typeName: string
server.sendFeedback(operationId, feedback): void
server.sendResult(operationId, result): void
server.sendStatus(operationId, statusCdr: Uint8Array): void
server.destroy(): void
```

`createActionServer(type, name, { onGoal?, onCancel? })`.
`onGoal(goal, operationId)` and `onCancel(operationId)` may be async.
`sendStatus` is always CDR.

## WallTimer

```ts
timer.cancel(): void
```

`createWallTimer` uses `setInterval`. `cancel` / `node.destroy()` clear
it.

## QoS

```ts
new QoS(historyDepth: number)
KeepLast(depth: number): QoS   // same as new QoS(depth)
qos.keepLast(depth): this
qos.reliable(): this           // default
qos.bestEffort(): this
```

`QoSInput` is `number | QoS`. Reliability numbers on the wire: `1`
reliable, `2` best effort.

## Message types

Construct with `new`, set ROS IDL field names (snake_case).

| Value | `typeName` | Fields |
|---|---|---|
| `std_msgs.msg.String` | `std_msgs/msg/String` | `data: string` |
| `std_msgs.msg.Int32` | `std_msgs/msg/Int32` | `data: number` |
| `std_msgs.msg.Header` | `std_msgs/msg/Header` | `stamp: Time`, `frame_id: string` |
| `builtin_interfaces.msg.Time` | `builtin_interfaces/msg/Time` | `sec`, `nanosec` |
| `builtin_interfaces.msg.Duration` | `builtin_interfaces/msg/Duration` | `sec`, `nanosec` |
| `geometry_msgs.msg.Twist` | `geometry_msgs/msg/Twist` | `linear`, `angular` (`Vector3`) |
| `sensor_msgs.msg.PointCloud2` | `sensor_msgs/msg/PointCloud2` | `header`, `height`, `width`, `fields`, `is_bigendian`, `point_step`, `row_step`, `data: Uint8Array`, `is_dense` |
| `sensor_msgs.msg.PointField` | `sensor_msgs/msg/PointField` | `name`, `offset`, `datatype`, `count`. Constants: `INT8`…`FLOAT64`. |
| `rclweb_cdr_interfaces.msg.PrimitiveScalars` | `rclweb_cdr_interfaces/msg/PrimitiveScalars` | Primitive IDL fields; `int64_value` / `uint64_value` are `bigint`. |
| `rclweb_cdr_interfaces.msg.Collections` | `rclweb_cdr_interfaces/msg/Collections` | `fixed_i32`, `bounded_f64`, `bytes_value`, `bounded_string`, `bounded_wstring` |
| `rclweb_cdr_interfaces.msg.NestedSample` | `rclweb_cdr_interfaces/msg/NestedSample` | `stamp`, `scalars`, `collections` |

Also exported as `String`, `Header`, `Time`, `PointCloud2`, `PointField`,
`PrimitiveScalars`, `Collections`, `NestedSample`. The other ROS 2 core
interface packages (`std_srvs`, `nav_msgs`, `tf2_msgs`,
`rcl_interfaces`, …) export the same `pkg.msg` / `.srv` / `.action`
shape. Construct with `new std_msgs.msg.Int32()`.

### EchoNested

`rclweb_cdr_interfaces.srv.EchoNested`

| Class | Fields |
|---|---|
| `.Request` | `input: NestedSample` |
| `.Response` | `output: NestedSample`, `accepted: boolean` |

### MeasureSequence

`rclweb_cdr_interfaces.action.MeasureSequence`

| Class | Fields |
|---|---|
| `.Goal` | `target: Collections` |
| `.Result` | `result: NestedSample` |
| `.Feedback` | `progress: number`, `sample: NestedSample` |

Workspace types outside the shipped core set: pass
`{ typeName: "pkg/srv/Foo" }` or `{ typeName: "pkg/action/Bar" }` and
use `Uint8Array` CDR. Unknown **topic** types are not delivered.

To generate the same class shape from your own ROS 2 `.msg` / `.srv` /
`.action` files: `npx rcl-web gen --package ./my_interfaces --out src/generated/my_interfaces.ts`.
See [Your own message types](./typescript.md#your-own-message-types).

## NamesAndTypes

```ts
type NamesAndTypes = { name: string; types: string[] }
```
