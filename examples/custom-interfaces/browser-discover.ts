// Stock SDK only: no generated message file, classes, or hand-coded CDR.
import { init, Node, shutdown } from "rcl-web";

const state = document.querySelector<HTMLElement>("#state")!;
const result = document.querySelector<HTMLElement>("#value")!;

async function main() {
  state.textContent = "connecting to native gateway";
  await init(`ws://${location.hostname}:8794/ws`);
  state.textContent = "discovering native topic";
  const node = new Node("browser_discovered_topics");
  let arrived!: () => void;
  let failed!: (error: unknown) => void;
  const sampleReceived = new Promise<void>((resolve, reject) => { arrived = resolve; failed = reject; });
  const discovered = await node.subscribeDiscovered("/rclweb_external/discovered_reading", (sample) => {
    try {
      const reading = sample.reading as Record<string, unknown>;
      if (Object.getPrototypeOf(sample) !== null || reading?.label !== "discovered-sensor"
        || reading?.count !== 37 || String(reading.flags) !== "3,1,4"
        || String(sample.vector) !== "1.5,-2.25") {
        throw new Error("wrong discovered sensor value");
      }
      arrived();
    } catch (error) { failed(error); }
  });
  state.textContent = "waiting for checked native samples";
  if (!discovered.schemaRihs.startsWith("RIHS01_") || discovered.typeName !== "rclweb_external_fixture/msg/Envelope") {
    throw new Error("missing authoritative discoverable identity");
  }
  const deadline = setTimeout(() => failed(new Error("no dynamic ROS sample")), 5000);
  try { await sampleReceived; } finally { clearTimeout(deadline); }
  state.textContent = "checked native sample verified";
  try {
    await node.subscribeDiscovered("/rclweb_external/schema_probe", () => {
      throw new Error("non-allowlisted sensor delivered");
    });
    throw new Error("non-allowlisted topic opened dynamically");
  } catch (error) {
    if (!(error instanceof Error) || !error.message.includes("no verified discoverable topic")) throw error;
  }
  state.textContent = "non-allowlisted topic refused; closing checked subscription";
  await discovered.destroy();
  result.textContent = "stock-sdk-discovered-topic";
  document.querySelector<HTMLElement>("#count")!.textContent = "1";
  state.dataset.state = "receiving";
  await shutdown();
}
main().catch((error: unknown) => {
  state.textContent = error instanceof Error ? error.message : String(error);
  state.dataset.state = "error";
});
