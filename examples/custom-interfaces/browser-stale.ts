import { init, Node, shutdown } from "rcl-web";
import { enableGeneratedCodecs, rclweb_external_fixture as types } from "./generated.ts";

const state = document.querySelector<HTMLElement>("#state")!;
const result = document.querySelector<HTMLElement>("#value")!;

async function rejectMismatch(handle: { ready(): Promise<void> }): Promise<void> {
  const timeout = setTimeout(() => { state.textContent = "Timed out waiting for channel rejection"; state.dataset.state = "error"; }, 5000);
  try {
    await handle.ready();
    throw new Error("stale schema channel was accepted");
  } catch (error) {
    if (!(error instanceof Error) || !error.message.includes("schema_mismatch")) throw error;
  } finally {
    clearTimeout(timeout);
  }
}

async function main() {
  enableGeneratedCodecs();
  await init(`ws://${location.hostname}:8794/ws`);
  const node = new Node("browser_stale_schema");
  let received = false;
  const sub = node.createSubscription(types.msg.Reading, "/rclweb_external/schema_probe", 10, () => { received = true; });
  const pub = node.createPublisher(types.msg.Reading, "/rclweb_external/schema_probe_write", 10);
  const stale = new types.msg.Reading();
  stale.label = "bench-sensor";
  stale.count = 1; // same four bytes as the native int32 fixture
  pub.publish(stale); // queued work must never get a publisher handle
  await Promise.all([rejectMismatch(sub), rejectMismatch(pub)]);
  await new Promise((resolve) => setTimeout(resolve, 400));
  if (received) throw new Error("stale browser received a typed sample");
  result.textContent = "schema-check-rejected";
  state.dataset.state = "receiving";
  await shutdown();
}
main().catch((error: unknown) => {
  state.textContent = error instanceof Error ? error.message : String(error);
  state.dataset.state = "error";
});
