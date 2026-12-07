import { compileDynamicTopic, type DynamicTopicDecoder } from "./dynamic-topic-layout.ts";
import type { GraphView } from "./types.ts";

export type DiscoveredTopic = {
  readonly topic: string;
  readonly typeName: string;
  readonly schemaRihs: string;
  destroy(): Promise<void>;
};
export type DynamicTopicHandler = (message: Record<string, unknown>) => void;

type Identity = { typeName: string; rihs: string };
const MAX_PENDING = 8;
const MAX_CACHED = 16;
const TIMEOUT_MS = 5000;

function key(bytes: ArrayLike<number>): string {
  return Array.from(bytes).join(",");
}

export function dynamicIdentity(graph: GraphView, topic: string): Identity {
  const candidates = graph.endpoints.filter((ep) => ep.name === topic && ep.kind === 0);
  const first = candidates[0];
  if (!first?.type_name || !first.schemaRihs || !/^RIHS01_[a-f0-9]{64}$/.test(first.schemaRihs)
      || first.schemaRihs === `RIHS01_${"a".repeat(64)}`
      || candidates.some((ep) => ep.type_name !== first.type_name || ep.schemaRihs !== first.schemaRihs)) {
    throw new Error(`no verified discoverable topic ${topic}`);
  }
  return { typeName: first.type_name, rihs: first.schemaRihs };
}

export async function discoverIdentity(graph: () => GraphView, topic: string): Promise<Identity> {
  const end = Date.now() + 2500;
  for (;;) {
    try { return dynamicIdentity(graph(), topic); }
    catch (error) { if (Date.now() >= end) throw error; }
    await new Promise<void>((resolve) => setTimeout(resolve, 50));
  }
}

export async function awaitDiscoveredOpen<T extends { unsubscribe(): Promise<void> }>(open: Promise<T>): Promise<T> {
  let expired = false;
  let timer: ReturnType<typeof setTimeout> | undefined;
  try {
    return await Promise.race([
      open.then((handle) => {
        if (expired) void handle.unsubscribe().catch(() => {});
        return handle;
      }),
      new Promise<never>((_, reject) => {
        timer = setTimeout(() => {
          expired = true;
          reject(new Error("checked discovered topic open timed out"));
        }, TIMEOUT_MS);
      }),
    ]);
  } finally {
    clearTimeout(timer);
  }
}

export class DynamicTopicSession {
  #pending = new Map<string, { resolve(value: Uint8Array): void; reject(error: Error): void; timer: ReturnType<typeof setTimeout> }>();
  #cache = new Map<string, Promise<DynamicTopicDecoder>>();

  load(identity: Identity, send: (correlation: Uint8Array) => void): Promise<DynamicTopicDecoder> {
    if (!globalThis.crypto?.subtle) return Promise.reject(new Error("topic discovery requires HTTPS or localhost"));
    const cacheKey = `jazzy\0${identity.typeName}\0${identity.rihs}`;
    const cached = this.#cache.get(cacheKey);
    if (cached) return cached;
    if (this.#pending.size >= MAX_PENDING) return Promise.reject(new Error("too many pending topic schemas"));
    const correlation = crypto.getRandomValues(new Uint8Array(16));
    const id = key(correlation);
    const payload = new Promise<Uint8Array>((resolve, reject) => {
      const timer = setTimeout(() => {
        this.#pending.delete(id);
        reject(new Error("topic schema request timed out"));
      }, TIMEOUT_MS);
      this.#pending.set(id, { resolve, reject, timer });
      try { send(correlation); } catch (error) {
        clearTimeout(timer);
        this.#pending.delete(id);
        reject(error instanceof Error ? error : new Error(String(error)));
      }
    });
    const result = payload.then((data) => compileDynamicTopic(identity.typeName, identity.rihs, data));
    if (this.#cache.size >= MAX_CACHED) this.#cache.delete(this.#cache.keys().next().value!);
    this.#cache.set(cacheKey, result);
    void result.catch(() => {
      if (this.#cache.get(cacheKey) === result) this.#cache.delete(cacheKey);
    });
    return result;
  }

  receive(correlation: ArrayLike<number>, data: Uint8Array, message: string): void {
    const id = key(correlation);
    const pending = this.#pending.get(id);
    if (!pending) return;
    this.#pending.delete(id);
    clearTimeout(pending.timer);
    if (message) pending.reject(new Error(message));
    else pending.resolve(data);
  }

  reset(): void {
    for (const pending of this.#pending.values()) {
      clearTimeout(pending.timer);
      pending.reject(new Error("topic schema session closed"));
    }
    this.#pending.clear();
    this.#cache.clear();
  }
}
