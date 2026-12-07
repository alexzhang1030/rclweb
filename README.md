# rclweb

Browser access to ROS 2. Install [`rcl-web`](https://www.npmjs.com/package/rcl-web),
run [`rclwebd`](https://crates.io/crates/rclwebd) on the machine that can see
the ROS graph, then use `Node` the way you use rclcpp.

```ts
import { init, Node, std_msgs } from "rcl-web";

await init("ws://127.0.0.1:8794/ws");
const node = new Node("talker");

const pub = node.createPublisher(std_msgs.msg.String, "chatter", 10);
const msg = new std_msgs.msg.String();
msg.data = "hello";
pub.publish(msg);

node.createSubscription(std_msgs.msg.String, "chatter", 10, (incoming) => {
  console.log(incoming.data);
});
```

- [Released SDK guide (v0.0.6)](https://github.com/alexzhang1030/rclweb/blob/v0.0.6/docs/typescript.md)
- In development on `main`: [SDK guide](./docs/typescript.md), [API reference](./docs/api.md), [docs site](https://rclweb-website.vercel.app)

## Install v0.0.6

The commands below use the published SDK and gateway, not the development versions on `main`.

```bash
npm install rcl-web@0.0.6
```

Your own `.msg` / `.srv` / `.action` files:

```bash
npx rcl-web gen --package ./my_interfaces --out src/generated/my_interfaces.ts
```

```ts
import { my_interfaces } from "./generated/my_interfaces.ts";
const msg = new my_interfaces.msg.Status();
```

[Generator guide](https://github.com/alexzhang1030/rclweb/blob/v0.0.6/docs/typescript.md#your-own-message-types). Topic encode/decode
still covers the types `rcl-web` ships.

The published SDK requires a gateway URL. Use `ws://127.0.0.1:8794/ws`
for a gateway on the same machine as the browser. Start `rclwebd` on a
machine that can join the ROS domain.

On Ubuntu 24.04 (Jazzy) or 22.04 (Humble) the host install is apt
([deploy](./docs/deploy.md#apt), [ADR 0019](./docs/adr/0019-own-apt-repository.md)).
The package name is `rclwebd`:

```bash
curl -fsSL https://raw.githubusercontent.com/alexzhang1030/rclweb/main/scripts/enable-rclweb-apt.sh | sudo bash
sudo apt update
sudo apt install rclwebd
```

Docker (`:0.0.6-h-ft` for Humble) and a from-source crate build are
secondary. Run the version-matched image (no clone or toolchain):

```bash
docker run --rm --network host ghcr.io/alexzhang1030/rclwebd:0.0.6-j-ft
```

For a native install, choose the matching ROS distro and architecture
from the [v0.0.6 release assets](https://github.com/alexzhang1030/rclweb/releases/tag/v0.0.6).
The installer linked in the original v0.0.6 docs moved off `main`; use the
[tagged installer](https://github.com/alexzhang1030/rclweb/blob/v0.0.6/scripts/install-rclwebd.sh)
with `--version v0.0.6` for that release.

Or build from crates.io (needs Rust plus the ROS 2 development libraries):

```bash
cargo install rclwebd --version 0.0.6 --features ros
rclwebd
```

For a WebSocket gateway on another host, use its full URL, for example
`init("ws://192.168.1.10:8794/ws")`. See the [v0.0.6 deployment guide](https://github.com/alexzhang1030/rclweb/blob/v0.0.6/docs/deploy.md)
for deployment options, or [main deployment docs](./docs/deploy.md) for
in-development behavior. Use `wss://` when connecting from an HTTPS page.

## License

Apache-2.0. [LICENSE](./LICENSE), [NOTICE](./NOTICE).

Contributing and the `just` command surface: [CONTRIBUTING.md](./CONTRIBUTING.md).
