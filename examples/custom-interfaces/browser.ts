import { init, Node, shutdown } from "rcl-web";
import { enableGeneratedCodecs, rclweb_external_fixture as types } from "./generated.ts";

const state = document.querySelector<HTMLElement>("#state")!;
const resultText = document.querySelector<HTMLElement>("#value")!;
const count = document.querySelector<HTMLElement>("#count")!;

function message(label: string): InstanceType<typeof types.msg.Envelope> {
  const value = new types.msg.Envelope();
  value.reading.label = label;
  value.reading.count = 7;
  value.reading.flags = new Uint8Array([3, 1, 4]);
  value.vector = [1.5, -2.25];
  return value;
}
function assertMessage(value: InstanceType<typeof types.msg.Envelope>, label: string, n = 7) {
  if (!(value instanceof types.msg.Envelope) || !(value.reading instanceof types.msg.Reading)
      || value.reading.label !== label || value.reading.count !== n
      || String(value.reading.flags) !== "3,1,4" || String(value.vector) !== "1.5,-2.25") {
    throw new Error(`invalid generated value for ${label}`);
  }
}
function signal<T>() {
  let resolve!: (v: T) => void;
  let reject!: (reason: unknown) => void;
  const promise = new Promise<T>((yes, no) => { resolve = yes; reject = no; });
  return { promise, resolve, reject };
}
function expectAsync(promise: Promise<unknown>, label: string): Promise<void> {
  return new Promise((resolve, reject) => {
    const timer = setTimeout(() => reject(new Error(`timeout: ${label}`)), 8000);
    promise.then(() => { clearTimeout(timer); resolve(); }, (e) => { clearTimeout(timer); reject(e); });
  });
}

async function main() {
  enableGeneratedCodecs();
  await init(`ws://${location.hostname}:8794/ws`);
  const node = new Node("browser_external_interfaces");
  const topic = signal<void>();
  node.createSubscription(types.msg.Envelope, "/rclweb_external/echo", 10, (sample) => {
    try { assertMessage(sample, "native-topic"); topic.resolve(); } catch (e) { topic.reject(e); }
  });
  const pub = node.createPublisher(types.msg.Envelope, "/rclweb_external/input", 10);
  const interval = setInterval(() => pub.publish(message("browser-topic")), 100);
  try { await expectAsync(topic.promise, "browser publication and ROS echo"); } finally { clearInterval(interval); }

  const service = node.createClient(types.srv.Scale, "/rclweb_external/scale");
  if (!await service.waitForService()) throw new Error("custom service did not open");
  const request = new types.srv.Scale.Request();
  request.input = message("browser-service");
  request.factor = 3;
  const response = await service.sendRequest(request);
  if (!(response instanceof types.srv.Scale.Response) || !response.accepted) throw new Error("custom service rejected");
  assertMessage(response.output, "native-service", 21);

  resultText.textContent = "topic-service";
  count.textContent = "2";
  state.dataset.state = "receiving";
  await shutdown();
}
globalThis.addEventListener("unhandledrejection", (e) => {
  state.dataset.state = "error";
  state.textContent = String(e.reason);
});
main().catch((error) => {
  state.dataset.state = "error";
  state.textContent = error instanceof Error ? error.stack ?? error.message : String(error);
});
