import { createContext, std_msgs } from "../../typescript/src/index.ts";

const status = document.querySelector<HTMLElement>("#state")!;
const output = document.querySelector<HTMLElement>("#value")!;
const count = document.querySelector<HTMLElement>("#count")!;

async function run() {
  const NativeWebSocket = globalThis.WebSocket;
  let socket: WebSocket | undefined;
  globalThis.WebSocket = class extends NativeWebSocket {
    constructor(url: string | URL, protocols?: string | string[]) {
      super(url, protocols);
      socket = this;
    }
  };
  const ws = new URL("/ws", location.href);
  ws.protocol = "ws:";
  let credentialReads = 0;
  let allowReconnect!: () => void;
  const reconnectGate = new Promise<void>((resolve) => { allowReconnect = resolve; });
  let gap: Error | undefined;
  const context = await createContext(ws.href, {
    reconnect: true,
    transport: "websocket",
    wasmUrl: new URL("/rclweb.wasm", location.href),
    subscriptionResume: {
      async credential() {
        credentialReads += 1;
        if (credentialReads === 2) await reconnectGate;
        const response = await fetch("/fixture-token", { cache: "no-store" });
        if (!response.ok) throw new Error("fixture credential fetch failed");
        return response.text();
      },
      onGap(error) { gap = error; },
    },
  });
  const samples: string[] = [];
  const sub = context.createNode("browser_monitor").createSubscription(
    std_msgs.msg.String, "/status", 5, (msg) => { samples.push(msg.data); },
  );
  await sub.ready();
  const emit = async (value: string) => {
    const response = await fetch("/fixture-publish/" + encodeURIComponent(value), { method: "POST" });
    if (!response.ok) throw new Error("native publish failed");
  };
  const until = async (length: number) => {
    const deadline = Date.now() + 5_000;
    while (!gap && samples.length < length && Date.now() < deadline) {
      await new Promise((resolve) => setTimeout(resolve, 10));
    }
    if (gap) throw gap;
    if (samples.length !== length) throw new Error("unexpected sample count " + JSON.stringify(samples));
  };
  await emit("before");
  await until(1);
  const original = socket!;
  await new Promise<void>((resolve) => {
    original.addEventListener("close", () => resolve(), { once: true });
    original.close();
  });
  await new Promise((resolve) => setTimeout(resolve, 150));
  await emit("during");
  await new Promise((resolve) => setTimeout(resolve, 150));
  if (samples.length !== 1) throw new Error("disconnected socket delivered a sample");
  allowReconnect();
  await until(2);
  if (socket === original || credentialReads !== 2) throw new Error("did not reauthenticate replacement socket");
  await emit("after");
  await until(3);
  if (samples.join(",") !== "before,during,after") throw new Error("wrong resumed order " + JSON.stringify(samples));
  await sub.destroy();
  await context.shutdown();
  count.textContent = String(samples.length);
  output.textContent = "subscription-resume";
  status.dataset.state = "receiving";
}

run().catch((error: unknown) => {
  status.textContent = error instanceof Error ? error.message : "resume fixture failed";
  status.dataset.state = "error";
});
