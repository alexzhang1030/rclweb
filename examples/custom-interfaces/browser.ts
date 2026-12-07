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
  const sub = node.createSubscription(types.msg.Envelope, "/rclweb_external/echo", 10, (sample) => {
    try { assertMessage(sample, "native-topic"); topic.resolve(); } catch (e) { topic.reject(e); }
  });
  const pub = node.createPublisher(types.msg.Envelope, "/rclweb_external/input", 10);
  await expectAsync(Promise.all([sub.ready(), pub.ready()]), "native topic opens");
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

  const action = node.createActionClient(types.action.Watch, "/rclweb_external/watch");
  if (!await action.waitForAction()) throw new Error("custom action did not open");
  const cancelFeedback = signal<Uint8Array>();
  const keepFeedback = signal<Uint8Array>();
  action.onFeedback((feedback, opid) => {
    const target = feedback.tick === 1 ? cancelFeedback : keepFeedback;
    try {
      if (!(feedback instanceof types.action.Watch.Feedback)) throw new Error("untyped native feedback");
      assertMessage(feedback.current, "native-feedback");
      target.resolve(opid);
    } catch (error) { target.reject(error); }
  });
  const cancellable = new types.action.Watch.Goal();
  cancellable.input = message("browser-cancel");
  const keep = new types.action.Watch.Goal();
  keep.input = message("browser-keep");
  const selected = action.sendGoal(cancellable);
  const sibling = action.sendGoal(keep);
  const canceled = selected.result.then(
    () => { throw new Error("the selected goal should not succeed"); },
    (error) => {
      if (!(error instanceof Error) || error.message !== "ROS action goal canceled") throw error;
    },
  );
  let siblingFinished = false;
  const finished = sibling.result.then((result) => {
    siblingFinished = true;
    if (!(result instanceof types.action.Watch.Result) || result.ticks !== 2) throw new Error("untyped native result");
    assertMessage(result.output, "native-result");
  });
  void canceled.catch(() => {}); // awaited below after in-flight feedback
  void finished.catch(() => {});
  await expectAsync(Promise.all([cancelFeedback.promise, keepFeedback.promise]), "feedback from both active goals");
  const [selectedId, siblingId] = await Promise.all([selected.operationId, sibling.operationId]);
  if (String(await cancelFeedback.promise) !== String(selectedId)
      || String(await keepFeedback.promise) !== String(siblingId)
      || String(selectedId) === String(siblingId) || siblingFinished) {
    throw new Error("feedback is not correlated with each in-flight goal");
  }
  action.cancel(selectedId);
  await expectAsync(Promise.all([canceled, finished]), "selected cancel and independent sibling result");

  resultText.textContent = "topic-service-action-cancel";
  count.textContent = "4";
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
