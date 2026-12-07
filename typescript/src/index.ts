/**
 * rclweb — TypeScript host around the `rclweb` wasm core.
 *
 * Public surface follows rclcpp: `init()` → `new Node(name)` →
 * `createPublisher` / `createSubscription` with ROS message types
 * (`std_msgs.msg.String`). Wasm, the I/O Worker, and sample leases stay
 * on `rcl-web/internal`.
 */

export {
  createContext,
  DEFAULT_INIT_URL,
  init,
  ok,
  shutdown,
  spin,
  type InitOptions,
  type MessagePortContextOptions,
  type RclwebContext,
} from "./context.ts";
export {
  Node,
  Publisher,
  Subscription,
  Client,
  Service,
  ActionClient,
  ActionServer,
  WallTimer,
  type SubscriptionCallback,
  type NamesAndTypes,
} from "./node.ts";
export { QoS, KeepLast, type QoSInput } from "./qos.ts";
export { registerGeneratedInterfaces } from "./generated-codecs.ts";
export {
  action_msgs,
  builtin_interfaces,
  composition_interfaces,
  diagnostic_msgs,
  geometry_msgs,
  lifecycle_msgs,
  nav_msgs,
  rcl_interfaces,
  rosgraph_msgs,
  sensor_msgs,
  shape_msgs,
  statistics_msgs,
  std_msgs,
  std_srvs,
  stereo_msgs,
  tf2_msgs,
  trajectory_msgs,
  type_description_interfaces,
  unique_identifier_msgs,
  visualization_msgs,
  rclweb_cdr_interfaces,
  Time,
  Header,
  String,
  PointCloud2,
  PointField,
  PrimitiveScalars,
  NestedSample,
  Collections,
  type MessageType,
} from "./interfaces.ts";

export {
  fetchLocalDevTlsHashes,
  decodeCertificateHashValue,
  httpOriginFromWebTransportUrl,
} from "./local-dev-tls.ts";
export {
  IntranetQuicRequiresSecureContextError,
  WebTransportUnavailableError,
  resolveGatewayConnect,
} from "./gateway-url.ts";

export type { ServerCertificateHash } from "./types.ts";
