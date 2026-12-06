# Jazzy status monitor

Follow one read-only topic all the way from ROS 2 Jazzy / Fast DDS to a
browser. The example starts a sample talker on /status and mounts the SDK's
WebSocket endpoint and the browser page in one native Axum process. No
separate rclwebd daemon is installed or started. The gateway's default-deny
ACL grants only subscriptions to /status; it doesn't mount operations
routes. This is a loopback demo, not a public deployment.

## Run with Docker

From the repository root:

    docker compose -f docker/compose.r1-e2e.yml up --build status-monitor

Open http://127.0.0.1:4173. The page should display jazzy-monitor-ready,
a rising sample count, and the time of the last received sample. If the
talker stops, the last value stays visible and the connection row says
"No recent samples". Stop the command with Ctrl-C.

Run the real browser smoke against the running example (requires the
pinned Bun and installed Chromium/Chrome):

    bun examples/status-monitor/smoke.ts

The smoke waits for two values rendered by the browser SDK, confirms that
the operations endpoints are not mounted, then exits. Set CHROMIUM_BIN to
choose an installed browser.

## Run natively

Use the repository's pinned Bun and Rust, and source a ROS 2 Jazzy
environment with Fast DDS, std_msgs, and ros2 topic:

    bun install --frozen-lockfile
    bash examples/status-monitor/run.sh

The launcher restricts ROS discovery to localhost and uses ROS domain 0
for both processes, matching the browser SDK's channel requests. Stop
any other local publisher of /status before running the smoke. The
browser sees the same /ws origin as the page.
