# Examples

Runnable consumers of `rcl-web`.
[How to](../docs/typescript.md) · [API](../docs/api.md).

| Path | Role |
|---|---|
| [`subscribe-chatter`](./subscribe-chatter/) | Browser demo: leave the host empty for this machine, or type a robot IP for QUIC. |
| [`e2e-harness`](./e2e-harness/) | Headless inline-host subscribe. Gate for `just e2e`; not a human demo |

Both packages depend on `"rcl-web": "workspace:*"`. That specifier
resolves to the tsdown `dist/` bundle. Run `just setup` and `just build`
from the repository root before either example.

- [Jazzy status monitor](./status-monitor/README.md): real ROS 2
  `/status` in a read-only browser page, served by an embedded gateway.
