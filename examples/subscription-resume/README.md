# Subscription resume browser acceptance

This fixture uses the SDK and its build-pinned Wasm in Chromium with
a native Jazzy/Fast DDS publisher on the same host. The loopback-only
HTTP routes mint a fixture credential and trigger three test samples;
they are not gateway API.

From the repository root with Jazzy sourced and Chromium installed:

```sh
bun run scripts/build-wasm.ts
export RCLWEB_RESUME_BROWSER_BUNDLE="$(mktemp)"
bun build examples/subscription-resume/browser.ts --target browser   --outfile "$RCLWEB_RESUME_BROWSER_BUNDLE"
cargo test --locked -p rclwebd --features ros --test subscription_resume   chromium_sdk_resumes_the_matching_native_subscription -- --ignored --exact
rm "$RCLWEB_RESUME_BROWSER_BUNDLE"
```

Set `CHROMIUM_BIN` if Chrome/Chromium is not on PATH. The browser requires
the first sample on the initial socket; one native sample is sent after
that socket closes, and a third follows successful reattachment. It
asserts exact order, no duplicates and a second credential invocation.

The gateway integration tests additionally cover refusing a different
subject or a second attachment, retention overflow and default-off
negotiation. Those tests run without ROS in the ordinary test suite.
