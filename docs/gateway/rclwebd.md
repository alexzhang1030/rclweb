# `rclwebd` edge gateway

`rclwebd` is rclweb's controlled edge boundary between browser sessions and ROS 2 domains. It links the shared [`rclweb` core](../runtime/core.md) for R2WP parsing and encoding, and owns transport, scheduling, sessions, schemas, policy, audit, telemetry, and recovery. ROS attachment goes through a versioned serialized adapter ABI ([ADR 0006](../adr/0006-edge-ros-c-abi-boundary.md)) with dynamic (dlopen) typesupport. Prebuilt images publish per release ([ADR 0018](../adr/0018-prebuilt-gateway-distribution.md), [deploy](../deploy.md)); the crate also publishes to crates.io ([release](../release.md)) — `cargo install rclwebd --features ros` needs a ROS prefix.

The binary WebSocket endpoint is tokio/axum (`GET /ws` plus `GET /healthz`). Serialized subscribe and publish use the rcl FFI. ChannelReady and SessionReady carry effective budgets. Best-effort channels use latest-wins write-queue admission with disposition counters on `/telemetryz`. Reconnect is a fresh session. Large-message / PointCloud2 traffic uses borrowed views. Authenticate is `off` by default (SessionReady subject `anonymous`) or opt-in `oidc` (JWT); set `RCLWEBD_AUTH_MODE=oidc` to enable. Operations endpoints and runtime images are in [deploy](../deploy.md).

## Environment contract

Default builds (`just check` / `just test` / `just build`) compile the gateway without ROS (`just check` also clippy's `--features webtransport` so the accept loop cannot rot): these builds neither link ROS nor require libclang or bindgen, and the protocol engine is tested against an in-memory backend. Builds with `--features ros` link core `rcl` / `rcl_action` / `rmw` / `rcutils` / `rosidl_runtime_c` from `ROS_PREFIX` / `AMENT_PREFIX_PATH` (default `/opt/ros/jazzy`); message/service/action typesupport libraries load at runtime via dlopen. The `rclwebd` binary requires the `ros` feature. The native build reads the selected installation’s distro marker and rejects a mismatch with `ROS_DISTRO`. Jazzy uses committed bindings; Humble generates FFI from the selected prefix’s headers in Cargo’s output directory (requires Bash, bindgen-cli and libclang). The runtime rejects a support row for the other ABI (`J-*` ↔ Jazzy, `H-*` ↔ Humble). SessionReady carries `adapter_abi_version` `serialized-adapter-v1`. `just ros-check` / `just ros-check-docker` compile `rclwebd --features ros --tests` without running them (CI `ros-feature-check`). `just ros-test` needs a sourced ROS environment matching those bindings (and packages such as `example_interfaces` for the live service and action loopbacks). Digest-pinned Docker e2e is `just e2e`. The J-FT runtime image (`just image-rclwebd`) is a separate deploy artifact from that e2e lane.

## Responsibilities

- terminate TLS-protected WebTransport and WebSocket sessions;
- authenticate clients and materialize effective policy;
- discover graph, endpoints, schemas, QoS, and liveliness;
- bridge serialized topics, Service, Action, Parameter, and Clock operations;
- schedule channels under explicit resource budgets;
- emit stable failure and disposition reasons;
- expose health, readiness, metrics, logs, audit, and compatibility state (`/livez`, `/readyz`, `/configz`, `/metrics`, `POST /drain`; `/healthz` remains liveness).

## Components

| Component | Role |
|---|---|
| Gateway | Process lifecycle, configuration, health, and readiness |
| R2WP | Protocol state and transport adapters |
| Session | Identity, resume, and channel lifecycle |
| Scheduler | Queues, fairness, priorities, deadlines, and budgets |
| Schema | Graph generations, type descriptions, and caches |
| Policy | ACLs, resource limits, command policy, and audit |
| Telemetry | Metrics, traces, and structured logs |
| ROS adapter | Versioned serialized C ABI |

## Support-row binding

One `rclwebd` process binds one adapter support row. `RCLWEBD_SUPPORT_ROW` accepts all six rows (J-FT / J-CY / J-ZN / H-FT / H-CY / H-ZN); pair it with the matching ROS prefix and set `RMW_IMPLEMENTATION` to the row's RMW — the adapter probe fails start-up on a mismatch. Unset (or empty) `RCLWEBD_SUPPORT_ROW` derives the row from the sourced environment (`ROS_DISTRO` + `RMW_IMPLEMENTATION`, Fast DDS default), falling back to J-FT without a sourced environment ([ADR 0018](../adr/0018-prebuilt-gateway-distribution.md); `support_row_from_env` in `rclwebd/src/config.rs`). SessionReady fields 8/18/19 and Humble `rclweb-schema-v1` OpenChannel are proven on the mock gateway and the corpus; live talker e2e covers J-FT ([support matrix](../support-matrix.md)). The process may open multiple ROS domain IDs within that row. Applications use independent sessions across rows.

`support_row_id` is fixed for the running artifact. `gateway_instance_id` identifies the logical deployment and supports resume across ordinary restart or in-place upgrade when state is preserved. Startup validates the configured row, ROS distribution, RMW, adapter ABI, and artifact profile. A mismatch keeps readiness closed with `adapter_profile_mismatch`.

Local-dev WebTransport TLS (opt-in auto-minted short-lived certs + `serverCertificateHashes`, rotate before the browser 14-day ceiling) is specified in [ADR 0011](../adr/0011-local-dev-webtransport-tls.md). The gateway wires `RCLWEBD_LOCAL_DEV_TLS` / `RCLWEBD_OFFER_WEBTRANSPORT` / `GET /local-dev/tls`, hello AND-negotiation, and a `--features webtransport` accept loop. Runtime images compile that feature; `RCLWEBD_OFFER_WEBTRANSPORT=1` is the intranet one-flag path (implies local-dev TLS, CORS `*` when unset, WT bind from the HTTP host). E2e images stay `--features ros` only. Recipe: [Intranet WebTransport](../deploy.md#intranet-webtransport).

Graph, schema, channel, policy, telemetry, audit, and evidence records retain gateway, support-row, and domain provenance.

## ROS adapter surface

Per the owner constraint recorded in [ADR 0010](../adr/0010-restructure-single-rust-core.md), the gateway neither embeds a client library nor depends on a third-party rcl binding: it binds the serialized-only rcl surface directly (init, node, serialized publish/take, wait set, graph, service, action client/server — under `rclwebd/src/ros/`, unsafe code confined there, one dedicated ROS thread owning every rcl entity). The versioned C ABI packaging of that surface is [ADR 0006](../adr/0006-edge-ros-c-abi-boundary.md). The surface covers:

- lifecycle and domain attachment;
- graph snapshots, deltas, endpoint QoS, and liveliness;
- serialized publish and subscribe;
- Service, Action, Parameter, and Clock operations;
- recursive type descriptions and schema identity;
- readiness polling and buffer release.

Jazzy obtains native type descriptions and uses `rep2011-rihs`. Humble combines generic serialized operations with recursive deployment bundles identified by `rclweb-schema-v1`.

## Data path

1. The adapter polls ROS (`rcl_wait` ready indices) and takes serialized events into a header-prefixed buffer.
2. Rust resolves graph and schema state, attaches provenance, applies policy, and admits work to channel queues. Framing fills the reserved R2WP header in place.
3. The scheduler chooses control, stream, or datagram work according to reliability, priority, and deadline.
4. Transport completion releases or recycles each buffer through its recorded owner.
5. Browser operations follow the reverse path after policy and schema validation. Inbound CDR stays a `Bytes` subslice of the received frame.

The inherent rmw copy is the framed payload. Further sharing (vectored writes, buffer recycling into the take pool) needs allocator, lifetime, and safety evidence.

## Scheduler and schema state

Channels declare reliability, history, queued samples and bytes, message size, rate, bandwidth, concurrency, priority, deadlines, lifespan, and cache budgets as applicable. The scheduler gives control and cancellation bounded latency and records admission, send, eviction, expiry, and cancellation outcomes.

Graph state uses monotonic generations and ordered deltas. Schema identity is `(scheme, value)`, while cache identity also includes type name, encoding, and schema generation. Session policy filters graph and schema visibility before transmission. Channel setup pins its graph, schema, domain, and support-row context.

## Session lifecycle

```text
TLS connection
  -> version and capability negotiation
  -> identity validation
  -> effective policy and resource envelope
  -> SessionReady
  -> graph and schema synchronization
  -> channel operations
  -> close or eligible resume
```

Resume validates identity, wire version, capabilities, gateway instance, support row, channel acknowledgements, graph and schema generations, policy revision, and expiry. Replacement deployments and row changes create a fresh session.

## Security and operations

The gateway is the trust boundary for OIDC identity, SROS2, operation ACLs, resource policy, and audit. Compatibility endpoints such as Foxglove and rosbridge have independent sessions, policy, and telemetry.

Operations expose liveness (`/livez`, `/healthz`), readiness (`/readyz`), configuration validation (`/configz`), metrics (`/telemetryz` JSON and `/metrics` Prometheus text), logs, audit output, drain (`POST /drain` then SIGTERM), and bounded recovery. Audit default is stderr JSON lines; `RCLWEBD_AUDIT_SINK=file` adds a hash-chained JSONL with size rotation and copy/verify export ([security](../security.md#audit), [deploy](../deploy.md)). Deployment artifacts are the Jazzy and Humble runtime images and host-network compose ([deploy](../deploy.md)). Proxy and TLS configuration, identity, and SROS2 remain follow-ups.

## Validation

Gateway qualification covers protocol conformance against the frozen fixtures, serialized ROS interoperability, schema identity, adapter profile validation, bounded memory, scheduling fairness, deadlines, reconnect and resume, policy and audit, operations, and dependency faults.

```bash
cargo test --locked -p rclwebd     # protocol engine against the in-memory backend
cargo test --locked -p rclweb
just ros-check                     # compile rclwebd --features ros --tests (sourced Jazzy)
just ros-check-docker              # same compile in the digest-pinned Jazzy image (CI)
just ros-test                      # rcl loopback, graph, live-talker e2e (sourced Jazzy env)
just image-rclwebd                 # J-FT runtime image (Docker; not foundation CI)
```

[Compatibility](../compatibility.md), [security](../security.md), and [validation](../validation.md) own the release evidence.
