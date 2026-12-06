import { expect, spyOn, test } from "bun:test";
import { readFileSync } from "node:fs";
import { createContext, ok, std_msgs, type RclwebContext } from "../src/index.ts";
import { scriptedPeerFixtures } from "./scripted-peer.ts";

function loadWasmBytes(): ArrayBuffer {
  const file = readFileSync(new URL("../wasm/rclweb.wasm", import.meta.url));
  return Uint8Array.from(file).buffer;
}

function startPeer(port: MessagePort) {
  const fixtures = scriptedPeerFixtures();
  let step = 0;
  let openedStatus = false;
  port.onmessage = ({ data }) => {
    expect(data).toBeInstanceOf(ArrayBuffer);
    const frame = new Uint8Array(data);
    switch (step++) {
      case 0:
        expect(Array.from(frame.subarray(0, 2))).toEqual([0x52, 0x32]);
        port.postMessage(fixtures.serverHello.slice().buffer);
        break;
      case 1:
        port.postMessage(fixtures.sessionReady.slice().buffer);
        break;
      case 2:
        expect(frame[1]).toBe(1); // OpenChannel
        openedStatus = new TextDecoder().decode(frame).includes("/status");
        port.postMessage(fixtures.channelReady.slice().buffer);
        setTimeout(() => port.postMessage(fixtures.sample.slice().buffer), 10);
        break;
    }
  };
  return () => openedStatus;
}

test("the public context delivers a typed status using only an application-owned port", async () => {
  const { port1, port2 } = new MessageChannel();
  const statusOpen = startPeer(port2);
  const fetch = spyOn(globalThis, "fetch").mockImplementation(() => {
    throw new Error("MessagePort context must not fetch");
  });
  let context: RclwebContext | undefined;
  try {
    context = await createContext({ port: port1, wasmBytes: loadWasmBytes() });
    expect(fetch).not.toHaveBeenCalled();
    expect(ok()).toBe(false);
    expect(context.ok()).toBe(true);
    await expect(createContext({ port: port1, wasmBytes: loadWasmBytes() })).rejects.toThrow(
      "already belongs to a context",
    );

    const monitor = context.createNode("monitor");
    const received = new Promise<string>((resolve, reject) => {
      const timer = setTimeout(() => reject(new Error("sample timeout")), 2000);
      const sub = monitor.createSubscription(std_msgs.msg.String, "/status", 10, (message) => {
        clearTimeout(timer);
        resolve(message.data);
      });
      expect(sub.topic).toBe("/status");
    });
    expect(await received).toBe("hello-from-fixture");
    expect(statusOpen()).toBe(true);
    monitor.destroy();
    const stopped = context.spin();
    await context.shutdown();
    await stopped;
    expect(context.ok()).toBe(false);
    expect(fetch).not.toHaveBeenCalled();
  } finally {
    fetch.mockRestore();
    await context?.shutdown();
    port2.close();
  }
});

test("a non-binary bootstrap response rejects and the context cannot reuse the port", async () => {
  const { port1, port2 } = new MessageChannel();
  port2.onmessage = () => port2.postMessage("not a binary record");
  try {
    await expect(createContext({ port: port1, wasmBytes: loadWasmBytes() })).rejects.toThrow(
      "expected an ArrayBuffer",
    );
    await expect(createContext({ port: port1, wasmBytes: loadWasmBytes() })).rejects.toThrow(
      "already belongs to a context",
    );
  } finally {
    port1.close();
    port2.close();
  }
});
