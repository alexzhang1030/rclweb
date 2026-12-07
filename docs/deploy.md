# Deploying `rclwebd`

Operator profile for the host install, runtime images, and process
operations. The gateway remains the trust boundary
([security](./security.md)); this page covers how to run it.

`init()` talks to `ws://127.0.0.1:8794/ws`.

## apt

Ubuntu 24.04 (Jazzy / `noble`) and 22.04 (Humble / `jammy`). This is
this project's repo, not bloom and not `packages.ros.org`
([ADR 0019](./adr/0019-own-apt-repository.md)). The package name is
`rclwebd`. Never `ros-jazzy-rclwebd` / `ros-humble-rclwebd`. The
index is
[https://alexzhang1030.github.io/rclweb/apt](https://alexzhang1030.github.io/rclweb/apt).
`enable-rclweb-apt.sh` writes a `Signed-By` deb822 source. Do not
`apt-key add`.

```bash
curl -fsSL https://raw.githubusercontent.com/alexzhang1030/rclweb/main/scripts/enable-rclweb-apt.sh | sudo bash
sudo apt update
sudo apt install rclwebd
```

The systemd unit is installed and **not** enabled. After you edit
`/etc/rclwebd/rclwebd.env`, `systemctl enable --now rclwebd`. Offline:
`dpkg -i rclweb-apt-source_*_all.deb` from the Release, or
`dpkg -i rclwebd_*~noble_amd64.deb` / `~jammy` without a source.

## Prebuilt image

The release workflow also publishes the Jazzy (J-FT) and Humble (H-FT)
images to GHCR
([ADR 0018](./adr/0018-prebuilt-gateway-distribution.md),
[release](./release.md)):

```bash
docker run --rm --network host ghcr.io/alexzhang1030/rclwebd:jazzy
```

Use `:humble` on Humble. Other tags: `<version>-j-ft`, `j-ft`,
`latest` (J-FT); `<version>-h-ft`, `h-ft` (H-FT). Every tag is a
multi-arch manifest (`linux/amd64` + `linux/arm64`).

Local rebuild:

```bash
just image-rclwebd
just gateway
```

`just gateway` is host-network compose so the process can join the
machine's ROS domain.

## From source

Needs Rust plus the ROS 2 development libraries for that distro.
On development builds, the native build checks the selected base installation's
distro marker against `ROS_DISTRO` before linking. Jazzy uses vendored bindings.
Humble also needs Bash, libclang, and `bindgen-cli`; Cargo generates its FFI from
the installed Humble headers without modifying the checkout or registry cache.

```bash
cargo install rclwebd --features ros
rclwebd
```

Add `webtransport` for the HTTP/3 accept loop (intranet:
`RCLWEBD_OFFER_WEBTRANSPORT=1`). Default crate builds stay ROS-free
(library + tests). `RCLWEBD_SUPPORT_ROW` is auto-detected from the
sourced environment when unset.

## Embed in an existing Axum host

On the development branch, mount `session_router` to serve only `/ws`.
The host owns the HTTP listener and its shutdown; no separate `rclwebd`
process is necessary. The `backend` below is an `Arc<B>` for a configured
`B: RosBackend`. Connecting to a real ROS graph still needs the native ROS
adapter and a matching ROS environment.

```rust
use std::sync::Arc;
use rclwebd::{OpsState, session_router};

let ops = Arc::new(OpsState::new());
let app = app.merge(session_router(Arc::clone(&config), backend, Arc::clone(&ops)));
// Serve `app` with your existing Axum listener and shutdown signal.
```

To expose diagnostics and drain, mount
`rclwebd::operations_router(config, None, ops)` on a separate private
listener, sharing the same config and state. The session router does not
mount ops, add authentication beyond the supplied gateway config, or start
WebTransport. The standalone CLI still exposes both sets of routes.

### Own ROS lifetimes in the host

With the `ros` feature and a sourced matching ROS environment, use
`rclwebd::ros::EmbeddedRosRuntime` to own a native context and named
node. Starting a second owner starts a second native attachment thread
and context, not just another WebSocket session. The host chooses
where to mount both routers and when to close each owner:

```rust
use rclwebd::{GatewayConfig, ros::EmbeddedRosRuntime, support_row_from_env};

let support_row = support_row_from_env()?;
let config = || GatewayConfig { support_row, ..GatewayConfig::default() };
let first = EmbeddedRosRuntime::start("first_monitor", config())?;
let second = EmbeddedRosRuntime::start("second_monitor", config())?;
let app = axum::Router::new()
    .nest("/first", first.session_router())
    .nest("/second", second.session_router());
// Serve app on a host-owned listener. When the first panel closes:
first.shutdown().await?;
// The existing /second/ws sessions and host listener stay up.
```

`start` waits for ROS initialization; call it on a blocking thread when
startup must not block an async executor. `shutdown` consumes the owner,
closes its WebSockets, waits for their cleanup, and joins ROS off the
async executor. Its mounted endpoint now rejects new upgrades. Use
explicit shutdown to wait for completion; dropping the owner is an
emergency fallback that signals closure without awaiting live sessions.
No operations endpoints or WebTransport listener are started by this API.

The example keeps both contexts in domain 0, the default domain the
browser SDK also uses. They have separate lifetimes but share the same
DDS domain. The native isolation test checks separate domains using the
protocol client with explicit domain IDs, two
real Jazzy publishers and one host listener. It checks a newly published
sample after one runtime closes. To reproduce:

```bash
docker compose -f docker/compose.r1-e2e.yml build e2e
docker compose -f docker/compose.r1-e2e.yml run --rm e2e embedded-ros-test
```

### Shadow one observation topic

On native Jazzy/Fast DDS (`J-FT`), a host that already owns two
`EmbeddedRosRuntime` contexts in distinct DDS domains can attach one
explicit observation topic without restarting its publisher or mounting a
web route. Use a host-selected fully qualified message name and the RIHS
reported by the installed Jazzy interface. For example, from an async host:

```rust
use rclwebd::ros::ShadowTopicSpec;

let route = source.attach_shadow_topic(&simulation, ShadowTopicSpec {
    source_topic: "/lab/temperature",
    type_name: "std_msgs/msg/String",
    expected_rihs: operator_pinned_rihs,
}).await?;
assert_eq!(route.target_topic(), "/rclweb_shadow/lab/temperature");
// Later, before tearing down the simulation or opening another route:
route.detach().await?;
```

The host call is the allowlist: there is no remote API, wildcard, name
remapping or automatic graph discovery that creates routes. Only message
topics are supported; no service, action or reverse path is created.
`/rclweb_shadow` and its descendants cannot be sources. A runtime may
participate in at most one active route. Provision only trusted observations
on dedicated DDS domains; the installed Jazzy hash is verified on both
contexts, but it is not authentication of remote DDS peers. External ROS
applications and their permission to republish are not controlled here.

Start a native source publisher and a native shadow subscriber before
attaching. Initial discovery is bounded, existing target publishers or
conflicting visible types cause refusal, and the route requires DDS-matched
peers on both sides. The source uses best effort; the destination uses
reliable; both are volatile with depth four. A newly discovered conflict or
lost match stops forwarding without silently falling back. DDS discovery is
eventually consistent, not an exclusive namespace lock. Samples are plain
CDR1 and bounded to 64 KiB at the gateway; bursts can be dropped. Detach
waits for entity cleanup, but cannot retract samples already queued by DDS.
Shutting down either owner also stops the route and does not stop external
publishers. See [the native acceptance fixture](../examples/shadow-topic/).

### Compare two shadow consumers

To compare software on the same observation, use three distinct DDS domains:
the live source and two independent shadow owners. Start a native downstream
consumer in each shadow domain, then attach exactly two branches:

```rust
let (a, b) = source.attach_shadow_comparison(&baseline, &candidate, ShadowTopicSpec {
    source_topic: "/lab/temperature",
    type_name: "std_msgs/msg/String",
    expected_rihs: operator_pinned_rihs,
}).await?;
// In each domain, the downstream consumer reads /rclweb_shadow/lab/temperature.
// Compare its application output against the other domain by input sequence.
a.detach().await?; // b keeps receiving; the native source is untouched.
b.detach().await?;
```

Both destinations must pass the schema, discovery and QoS checks before
forwarding begins. There is one native source subscription. Each branch owns
its destination entity and four-sample queue. Publishing to a slow or
detached target does not wait on the source fanout or affect the healthy
target. The host cannot add additional branches implicitly.

`comparison_stats()` reports a branch's current forwarding status, successful
native publishes and local full-queue drops. These are coverage signals,
not acknowledgment by downstream readers. Compare only matching application
sequences; flag missing pairs rather than treating them as equal. No output is
fed back into the source. [The native fixture](../examples/shadow-comparison/)
runs two independent consumers with deliberately different results and checks
that one continues to produce fresh results after the other detaches.

### Report paired results without hiding gaps

Use `rclwebd::shadow_report::ShadowReportWindow` to report results from the
two downstream readers. Start a bounded window from actual observed input
sequence IDs, then record each consumer's structured JSON output by that
same sequence. Finish when both captures close or the operator's deadline
expires:

```rust
use rclwebd::shadow_report::{CaptureEnd, ShadowCapture, ShadowReportWindow, ShadowSide};

let mut window = ShadowReportWindow::new(observed_input_sequences)?;
window.record(ShadowSide::A, sequence, &baseline_output)?;
window.record(ShadowSide::B, sequence, &candidate_output)?;
let report = window.finish(
    ShadowCapture { end: CaptureEnd::Complete, queue_drops: baseline_drops },
    ShadowCapture { end: CaptureEnd::Timeout, queue_drops: candidate_drops },
);
let json = serde_json::to_string_pretty(&report)?;
```

The versioned JSON sorts rows numerically by input sequence and encodes IDs as
decimal strings so JavaScript does not round large IDs. It keeps the actual
outputs and labels each pair `different`, `unchanged`, or `not_compared`.
Missing, timed-out, truncated, and conflicting outputs stay separate; a
captured JSON `null` is still an actual result. An equal pair is not an
automatic pass, and a gateway drop count cannot identify which sequence was
lost. Reports are limited to 128 observed input sequences and 4 KiB compact
JSON per output; conflicting duplicates or oversized/deep outputs cannot be
counted as matches. The report is local, read-only, and independent of the
transport or ROS feature. It does not query or control either processor.

### Run the external native host smoke

From a matching sourced ROS environment, build and run the same public
consumer used by CI. The command creates both candidate `.crate` files locally
without publishing, then builds an independent Cargo app using just the two
extracted artifacts. It does not use the checkout as a library dependency.
Run the output directly so the sourced setup must supply the native loader
paths. On Humble install libclang and `cargo install --locked --version 0.72.1
bindgen-cli` before running the build command.

```bash
# Source /opt/ros/jazzy/setup.bash or /opt/ros/humble/setup.bash first.
export ROS_PREFIX="/opt/ros/$ROS_DISTRO" # adjust for non-apt installs
export RMW_IMPLEMENTATION=rmw_fastrtps_cpp
unset RCLWEBD_SUPPORT_ROW ROS_LOCALHOST_ONLY ROS_AUTOMATIC_DISCOVERY_RANGE
case "$ROS_DISTRO" in
  jazzy) export ROS_AUTOMATIC_DISCOVERY_RANGE=LOCALHOST; row=J-FT ;;
  humble) export ROS_LOCALHOST_ONLY=1; row=H-FT ;;
  *) echo "Use ROS 2 Jazzy or Humble" >&2; exit 1 ;;
esac
bash scripts/build-external-axum-host.sh /tmp/rclweb-host-smoke
/tmp/rclweb-host-smoke "$row"
```

The consumer checks that the environment selects the expected row and starts
two native owners on one host listener. Closing one ends its socket and new
upgrades get HTTP 503. A separate real ROS publisher sends a new sample only
after that shutdown, and the already-open sibling receives it over the normal
browser protocol. The host's own HTTP route survives both owners closing.
CI runs this on the digest-pinned Jazzy and Humble Fast DDS images. It tests
the candidate artifacts and one live data path, not release publication or
full support-row qualification.

## Artifact

One support row per process
([ADR 0008](./adr/0008-one-adapter-row-per-gateway-process.md)). The
Jazzy image is J-FT (`rmw_fastrtps_cpp`). The Humble image is H-FT.
Pair the image with the matching ROS prefix. Unset
`RCLWEBD_SUPPORT_ROW` derives the row from `ROS_DISTRO` +
`RMW_IMPLEMENTATION`.

## Operations

| Endpoint | Role |
|---|---|
| `GET /healthz` | Liveness. Body `ok` even while draining. |
| `GET /livez` | JSON liveness |
| `GET /readyz` | Readiness. 503 after `POST /drain` or SIGTERM. |
| `GET /configz` | Effective config. ACL rule count only. Audit health, not event bodies. |
| `GET /metrics` | Scrape-only counters |
| `POST /drain` | Stop admitting new sessions |

`GET /ws` is the R2WP WebSocket. `init()` talks to
`ws://127.0.0.1:8794/ws`.

Authenticate stays **off**. Do not set `RCLWEBD_AUTH_MODE=oidc` until
a tenant is named ([security](./security.md)).

## Intranet WebTransport

Local `init()` stays on WebSocket. Another host from a localhost page:

```ts
await init("192.168.1.10");
```

That is WebTransport (QUIC). Runtime images compile
`--features ros,webtransport`. Set `RCLWEBD_OFFER_WEBTRANSPORT=1` on
the robot. The flag implies local-dev TLS
([ADR 0011](./adr/0011-local-dev-webtransport-tls.md)), CORS `*` when
unset, and a WT UDP bind on the HTTP host at port 4433. A tab opened
via a LAN IP is not a secure context. `init` throws unless
`{ transport: "websocket" }`. Do not ask operators to install a CA.
Production PKI stays a follow-up.

### Intranet certificates

The gateway mints a short-lived ECDSA cert and serves hashes at
`GET /local-dev/tls`. Chromium only. Rotate before the browser's
14-day ceiling. The hash fetch is HTTP on 8794, not UDP 4433.

## Bind

Default HTTP/WS bind is `127.0.0.1:8794`. Host-network images use
`0.0.0.0:8794` so a laptop page can reach the robot. Unset
`RCLWEBD_WT_BIND` copies the HTTP bind host to UDP 4433.
