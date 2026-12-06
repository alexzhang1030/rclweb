/**
 * rclcpp-shaped context: `init` / `ok` / `spin` / `shutdown`.
 *
 * `init()` talks to the local default. Pass a host only when the ROS
 * graph is on another machine. Wasm, Worker, and leases stay inside
 * this module.
 */

import { connect, connectMessagePort, type RclwebClient } from "./client.ts";
import { DEFAULT_HTTP_PORT } from "./local-dev-tls.ts";
import { Node } from "./node.ts";
import type { ConnectOptions } from "./types.ts";

export type InitOptions = ConnectOptions;

/** A dedicated MessagePort connected to an application-owned R2WP peer. */
export interface MessagePortContextOptions {
  port: MessagePort;
  wasmBytes: ArrayBuffer;
  /** Cancel bootstrap only; once ready, close the context with shutdown(). */
  signal?: AbortSignal;
}

/** Local WebSocket default. Same bind as host `rclwebd`. */
export const DEFAULT_INIT_URL = `ws://127.0.0.1:${DEFAULT_HTTP_PORT}/ws`;

/** A single independently managed connection to a gateway. */
export interface RclwebContext {
  createNode(name: string, namespace?: string): Node;
  ok(): boolean;
  spin(): Promise<void>;
  shutdown(): Promise<void>;
}

const clients = new WeakMap<RclwebContext, RclwebClient>();
let defaultContext: RclwebContext | null = null;
let initializing = false;

function isInitOptions(
  value: string | InitOptions | undefined,
): value is InitOptions {
  return typeof value === "object" && value !== null;
}

/** Split `init()` / `init(url)` / `init(options)` into a URL and options. */
export function resolveInitArgs(
  urlOrOptions?: string | InitOptions,
  options: InitOptions = {},
): { url: string; options: InitOptions } {
  if (urlOrOptions === undefined) {
    return { url: DEFAULT_INIT_URL, options };
  }
  if (isInitOptions(urlOrOptions)) {
    return { url: DEFAULT_INIT_URL, options: urlOrOptions };
  }
  return { url: urlOrOptions, options };
}

export async function createContext(): Promise<RclwebContext>;
export async function createContext(options: InitOptions): Promise<RclwebContext>;
export async function createContext(options: MessagePortContextOptions): Promise<RclwebContext>;
export async function createContext(url: string, options?: InitOptions): Promise<RclwebContext>;
export async function createContext(
  urlOrOptions?: string | InitOptions | MessagePortContextOptions,
  options: InitOptions = {},
): Promise<RclwebContext> {
  if (typeof urlOrOptions === "object" && urlOrOptions !== null && "port" in urlOrOptions) {
    const { port, wasmBytes, signal } = urlOrOptions;
    return ownClient(await connectMessagePort(port, wasmBytes, signal));
  }
  const resolved = resolveInitArgs(urlOrOptions, options);
  return openContext(resolved.url, resolved.options);
}

async function openContext(url: string, options: InitOptions): Promise<RclwebContext> {
  return ownClient(await connect(url, options));
}

function ownClient(client: RclwebClient): RclwebContext {
  let resolveShutdown = (): void => {};
  const shutdownPromise = new Promise<void>((resolve) => {
    resolveShutdown = resolve;
  });
  let closing: Promise<void> | undefined;
  const context: RclwebContext = {
    createNode(name, namespace) {
      return new Node(name, namespace, context);
    },
    ok() {
      return clients.has(context);
    },
    spin() {
      return shutdownPromise;
    },
    shutdown() {
      if (!closing) {
        clients.delete(context);
        closing = Promise.resolve().then(() => client.close()).finally(resolveShutdown);
      }
      return closing;
    },
  };
  clients.set(context, client);
  return context;
}

export async function init(): Promise<void>;
export async function init(options: InitOptions): Promise<void>;
export async function init(url: string, options?: InitOptions): Promise<void>;
export async function init(
  urlOrOptions?: string | InitOptions,
  options: InitOptions = {},
): Promise<void> {
  if (defaultContext || initializing) {
    throw new Error("rclweb.init() already called; call shutdown() first");
  }
  initializing = true;
  try {
    const resolved = resolveInitArgs(urlOrOptions, options);
    defaultContext = await openContext(resolved.url, resolved.options);
  } finally {
    initializing = false;
  }
}

export function ok(): boolean {
  return defaultContext?.ok() ?? false;
}

export async function shutdown(): Promise<void> {
  const current = defaultContext;
  if (!current) return;
  defaultContext = null;
  await current.shutdown();
}

/**
 * Wait until `shutdown()`. The browser event loop already delivers callbacks;
 * this matches `rclcpp::spin` as the "run until we stop" call.
 */
export async function spin(_node?: unknown): Promise<void> {
  if (!defaultContext) {
    throw new Error("rclweb.spin() requires init()");
  }
  await defaultContext.spin();
}

/** @internal Resolve the connection for Node; never expose it publicly. */
export function requireClient(context?: RclwebContext): RclwebClient {
  const resolved = context ?? defaultContext;
  if (!resolved) {
    throw new Error("Node requires rclweb.init() first");
  }
  const client = clients.get(resolved);
  if (!client) {
    throw new Error("Node requires an active rclweb context");
  }
  return client;
}
