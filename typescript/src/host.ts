/**
 * Shared I/O + wasm poll host used by the Worker and the inline (test) path.
 * Owns the transport (WebSocket or WebTransport) and transferable ingest.
 * Idle-queue ROS_SAMPLE does not enter a poll batch (ADR 0017).
 */

import {
  type AppEvent,
  type EngineTelemetrySnapshot,
  type HostEventInput,
  type SampleAppEvent,
  type PointCloud2Meta,
  type WasmExports,
  decodeGeneratedBytes,
  decodePointCloud2Meta,
  decodeStdMsgsStringAt,
  loadWasm,
  pointCloud2DataView,
  pollEngine,
  readTelemetryAt,
  tryPinHostSample,
  tryReleaseHostLease,
} from "./wasm/abi.ts";
import {
  decodeGeneratedCdr,
  decodePointCloud2Cdr,
  decodeStdMsgsStringCdr,
  isGeneratedCdrMsg,
} from "./cdr-le.ts";
import {
  decodeGeneratedHostValue,
  type GeneratedMsg,
} from "./generated-value.ts";
import {
  PointCloud2 as PointCloud2Msg,
  isGeneratedMsgType,
} from "./interfaces.ts";
import type { PointCloud2, ServerCertificateHash } from "./types.ts";
import {
  decodeCertificateHashValue,
  fetchLocalDevTlsHashes,
  httpOriginFromWebTransportUrl,
} from "./local-dev-tls.ts";

export type HostCallbacks = {
  onEvent(event: AppEvent): void;
  /**
   * Idle-queue ROS_SAMPLE only. When set, skips the generic `onEvent` switch.
   * The event is reused; do not retain it.
   */
  onSample?(event: SampleAppEvent): void;
  onTransportError(message: string): void;
  onClosed(): void;
  /** Called after each poll with the latest engine counters (Worker telemetry). */
  onPollEnd?(snapshot: EngineTelemetrySnapshot | null): void;
};

export type HostConnectOptions = {
  transport?: "websocket" | "webtransport";
  serverCertificateHashes?: ServerCertificateHash[];
  fetchLocalDevTls?: boolean;
  localDevTlsOrigin?: string;
  resumeCredential?: () => string | Promise<string>;
};

type OutboundSink = {
  send(bytes: Uint8Array): void | Promise<void>;
  close(): void;
};

/** Minimal WebTransport surface used by the host (browser). */
type WebTransportLike = {
  ready: Promise<void>;
  closed: Promise<unknown>;
  close(): void;
  createBidirectionalStream(): Promise<{
    readable: ReadableStream<Uint8Array>;
    writable: WritableStream<Uint8Array>;
  }>;
};

type WebTransportConstructor = new (
  url: string,
  options?: { serverCertificateHashes?: Array<{ algorithm: string; value: BufferSource }> },
) => WebTransportLike;

export class IoHost {
  #wasm: WasmExports;
  #handle: number;
  #ws: WebSocket | null = null;
  #wt: WebTransportLike | null = null;
  #sink: OutboundSink | null = null;
  #useWebTransport = false;
  #callbacks: HostCallbacks;
  #started = false;
  #closed = false;
  #disposed = false;
  #pending: HostEventInput[] = [];
  #flushScheduled = false;
  #lastTelemetry: EngineTelemetrySnapshot | null = null;
  #suppressCloseHandler = false;
  #connectOptions: HostConnectOptions = {};
  #telemetryPtr = 0;
  #resumeTransport = false;

  private constructor(wasm: WasmExports, handle: number, callbacks: HostCallbacks) {
    this.#wasm = wasm;
    this.#handle = handle;
    this.#callbacks = callbacks;
  }

  static async create(
    wasmBytes: ArrayBuffer,
    callbacks: HostCallbacks,
  ): Promise<IoHost> {
    const wasm = await loadWasm(wasmBytes);
    const handle = wasm.rclweb_engine_new();
    if (handle === 0) {
      throw new Error("rclweb_engine_new failed");
    }
    return new IoHost(wasm, handle, callbacks);
  }

  connect(url: string, options: HostConnectOptions = {}): void {
    if (this.#ws || this.#wt) {
      throw new Error("already connected");
    }
    this.#connectOptions = options;
    const transport = options.transport ?? "websocket";
    if (transport === "webtransport") {
      void this.#connectWebTransport(url, options);
      return;
    }
    this.#connectWebSocket(url);
  }

  #connectWebSocket(url: string): void {
    const ws = new WebSocket(url);
    ws.binaryType = "arraybuffer";
    this.#ws = ws;
    this.#useWebTransport = false;
    this.#sink = {
      send: (bytes) => {
        if (ws.readyState === WebSocket.OPEN) {
          ws.send(bytes);
        }
      },
      close: () => ws.close(),
    };
    const resume = this.#connectOptions.resumeCredential;
    ws.addEventListener("open", () => {
      if (!resume) {
        this.#enqueue({
          type: "command",
          command: { type: "start", transferableArrayBuffer: true, webtransport: false },
        });
        return;
      }
      void Promise.resolve().then(resume).then((value) => {
        if (this.#ws !== ws || this.#disposed || ws.readyState !== WebSocket.OPEN) return;
        const token = new TextEncoder().encode(value);
        if (!token.byteLength || token.byteLength > 16_384) {
          this.#callbacks.onTransportError("subscription resume credential is unavailable");
          ws.close();
          return;
        }
        this.#enqueue({
          type: "command",
          command: {
            type: "startSubscriptionResume",
            reconnect: this.#resumeTransport,
            correlation: crypto.getRandomValues(new Uint8Array(16)),
            token,
          },
        });
      }).catch(() => {
        if (this.#ws !== ws || this.#disposed) return;
        // Never put the provider error, URL parameters, or the token in logs.
        this.#callbacks.onTransportError("subscription resume credential provider failed");
        ws.close();
      });
    });
    ws.addEventListener("message", (ev) => {
      if (this.#ws !== ws || this.#disposed) return;
      const data = ev.data;
      if (!(data instanceof ArrayBuffer)) {
        this.#callbacks.onTransportError("non-binary websocket message");
        return;
      }
      this.#ingestWsBytes(new Uint8Array(data));
    });
    ws.addEventListener("error", () => {
      if (this.#ws !== ws || this.#disposed) return;
      this.#callbacks.onTransportError("websocket error");
    });
    ws.addEventListener("close", () => {
      if (this.#ws !== ws) return;
      this.#closed = true;
      if (!this.#suppressCloseHandler) {
        this.#callbacks.onClosed();
      }
    });
  }

  async #connectWebTransport(
    url: string,
    options: HostConnectOptions,
  ): Promise<void> {
    const WT = (globalThis as { WebTransport?: WebTransportConstructor }).WebTransport;
    if (!WT) {
      this.#callbacks.onTransportError(
        "WebTransport is not available in this runtime (use transport: \"websocket\")",
      );
      return;
    }

    let hashes = options.serverCertificateHashes ?? [];
    if (hashes.length === 0 && options.fetchLocalDevTls !== false) {
      const origin =
        options.localDevTlsOrigin ?? httpOriginFromWebTransportUrl(url);
      try {
        hashes = await fetchLocalDevTlsHashes(origin);
      } catch (err) {
        this.#callbacks.onTransportError(
          `failed to fetch /local-dev/tls: ${err instanceof Error ? err.message : String(err)}`,
        );
        return;
      }
    }

    const serverCertificateHashes = hashes.map((h) => ({
      algorithm: h.algorithm,
      value: decodeCertificateHashValue(h.value),
    }));

    try {
      const wt = new WT(url, { serverCertificateHashes });
      this.#wt = wt;
      this.#useWebTransport = true;
      await wt.ready;
      const stream = await wt.createBidirectionalStream();
      const writer = stream.writable.getWriter();
      const reader = stream.readable.getReader();
      this.#sink = {
        send: async (bytes) => {
          const len = new Uint8Array(4);
          new DataView(len.buffer).setUint32(0, bytes.byteLength, false);
          await writer.write(len);
          await writer.write(bytes);
        },
        close: () => {
          try {
            wt.close();
          } catch {
            // ignore
          }
        },
      };
      this.#enqueue({
        type: "command",
        command: {
          type: "start",
          transferableArrayBuffer: true,
          webtransport: true,
        },
      });
      void this.#readWtLoop(reader);
      void wt.closed.then(() => {
        if (this.#wt !== wt) return;
        this.#closed = true;
        if (!this.#suppressCloseHandler) {
          this.#callbacks.onClosed();
        }
      });
    } catch (err) {
      this.#callbacks.onTransportError(
        `webtransport connect failed: ${err instanceof Error ? err.message : String(err)}`,
      );
    }
  }

  async #readWtLoop(
    reader: ReadableStreamDefaultReader<Uint8Array>,
  ): Promise<void> {
    const inbox = createLengthPrefixedInbox();
    try {
      while (true) {
        const { value, done } = await reader.read();
        if (done) break;
        if (!value || value.byteLength === 0) continue;
        pushLengthPrefixedChunk(inbox, value, (frame) => {
          this.#ingestWsBytes(frame);
        });
      }
    } catch (err) {
      this.#callbacks.onTransportError(
        `webtransport read failed: ${err instanceof Error ? err.message : String(err)}`,
      );
    }
  }

  /** Use one complete R2WP record per binary MessagePort message. */
  connectMessagePort(port: MessagePort): void {
    if (this.#sink || this.#ws || this.#wt) {
      throw new Error("already connected");
    }
    const onMessage = ({ data }: MessageEvent<unknown>) => {
      if (!(data instanceof ArrayBuffer)) {
        this.#callbacks.onTransportError("expected an ArrayBuffer on the R2WP MessagePort");
        return;
      }
      this.#ingestWsBytes(new Uint8Array(data));
    };
    const onMessageError = () => {
      this.#callbacks.onTransportError("could not receive an R2WP MessagePort message");
    };
    this.#sink = {
      send: (bytes) => {
        // The engine owns its outbound storage; transfer a fresh copy only.
        const packet = bytes.slice().buffer;
        port.postMessage(packet, [packet]);
      },
      close: () => {
        port.removeEventListener("message", onMessage);
        port.removeEventListener("messageerror", onMessageError);
        port.close();
      },
    };
    port.addEventListener("message", onMessage);
    port.addEventListener("messageerror", onMessageError);
    port.start();
    this.startOffline();
  }

  /** Feed scripted bytes (tests) as if they arrived on the WebSocket. */
  ingestBytes(bytes: Uint8Array): void {
    this.#ingestWsBytes(bytes);
  }

  /** Start bootstrap without a live socket (scripted-peer tests). */
  startOffline(): void {
    this.#enqueue({
      type: "command",
      command: {
        type: "start",
        transferableArrayBuffer: true,
        webtransport: false,
      },
    });
  }

  authenticate(correlation: Uint8Array): void {
    this.#enqueue({
      type: "command",
      command: {
        type: "authenticate",
        correlation,
        scheme: "token",
        token: new TextEncoder().encode("anonymous"),
      },
    });
  }

  requestDynamicTopicSchema(correlation: Uint8Array, typeName: string, rihs: string): void {
    this.#enqueue({ type: "command", command: { type: "requestDynamicTopicSchema", correlation, typeName, rihs } });
  }

  subscribe(args: {
    correlation: Uint8Array;
    channelId: number;
    topic: string;
    typeName: string;
    qosReliability?: number;
    qosDepth?: number;
    domainId?: number;
    rihs?: string;
    bundleSha?: string;
  }): void {
    this.#enqueue({
      type: "command",
      command: {
        type: "subscribe",
        correlation: args.correlation,
        channelId: args.channelId,
        topic: args.topic,
        typeName: args.typeName,
        rihs: args.rihs,
        bundleSha: args.bundleSha,
        qosReliability: args.qosReliability ?? 1,
        qosDepth: args.qosDepth ?? 5,
        domainId: args.domainId ?? 0,
      },
    });
  }

  publish(args: {
    correlation: Uint8Array;
    channelId: number;
    topic: string;
    typeName: string;
    qosReliability?: number;
    qosDepth?: number;
    domainId?: number;
    rihs?: string;
    bundleSha?: string;
  }): void {
    this.#enqueue({
      type: "command",
      command: {
        type: "publish",
        correlation: args.correlation,
        channelId: args.channelId,
        topic: args.topic,
        typeName: args.typeName,
        rihs: args.rihs,
        bundleSha: args.bundleSha,
        qosReliability: args.qosReliability ?? 1,
        qosDepth: args.qosDepth ?? 5,
        domainId: args.domainId ?? 0,
      },
    });
  }

  sendSample(channelId: number, data: string): void {
    this.#enqueue({
      type: "command",
      command: { type: "sendSample", channelId, stringData: data },
    });
  }

  sendPointCloud2(channelId: number, cloud: PointCloud2): void {
    this.#enqueue({
      type: "command",
      command: {
        type: "sendPointCloud2",
        channelId,
        stampSec: cloud.stampSec,
        stampNanosec: cloud.stampNanosec,
        frameId: cloud.frameId,
        height: cloud.height,
        width: cloud.width,
        pointStep: cloud.pointStep,
        rowStep: cloud.rowStep,
        isBigendian: cloud.isBigendian,
        isDense: cloud.isDense,
        fields: cloud.fields,
        data: cloud.data,
      },
    });
  }

  sendGenerated(channelId: number, typeName: string, value: Uint8Array): void {
    this.#enqueue({
      type: "command",
      command: { type: "sendGenerated", channelId, typeName, value },
    });
  }

  openService(args: {
    correlation: Uint8Array;
    channelId: number;
    name: string;
    typeName: string;
    domainId?: number;
    client: boolean;
  }): void {
    this.#enqueue({
      type: "command",
      command: {
        type: "openService",
        correlation: args.correlation,
        channelId: args.channelId,
        name: args.name,
        typeName: args.typeName,
        domainId: args.domainId ?? 0,
        client: args.client,
      },
    });
  }

  callService(
    channelId: number,
    operationId: Uint8Array,
    request: Uint8Array,
  ): void {
    this.#enqueue({
      type: "command",
      command: { type: "callService", channelId, operationId, request },
    });
  }

  sendServiceResponse(
    channelId: number,
    operationId: Uint8Array,
    response: Uint8Array,
  ): void {
    this.#enqueue({
      type: "command",
      command: {
        type: "sendServiceResponse",
        channelId,
        operationId,
        response,
      },
    });
  }

  openAction(args: {
    correlation: Uint8Array;
    channelId: number;
    name: string;
    typeName: string;
    domainId?: number;
    client: boolean;
  }): void {
    this.#enqueue({
      type: "command",
      command: {
        type: "openAction",
        correlation: args.correlation,
        channelId: args.channelId,
        name: args.name,
        typeName: args.typeName,
        domainId: args.domainId ?? 0,
        client: args.client,
      },
    });
  }

  sendActionGoal(
    channelId: number,
    operationId: Uint8Array,
    goal: Uint8Array,
  ): void {
    this.#enqueue({
      type: "command",
      command: { type: "sendActionGoal", channelId, operationId, goal },
    });
  }

  cancelAction(channelId: number, operationId: Uint8Array): void {
    this.#enqueue({
      type: "command",
      command: { type: "cancelAction", channelId, operationId },
    });
  }

  sendActionFeedback(
    channelId: number,
    operationId: Uint8Array,
    feedback: Uint8Array,
  ): void {
    this.#enqueue({
      type: "command",
      command: {
        type: "sendActionFeedback",
        channelId,
        operationId,
        feedback,
      },
    });
  }

  sendActionResult(
    channelId: number,
    operationId: Uint8Array,
    result: Uint8Array,
  ): void {
    this.#enqueue({
      type: "command",
      command: { type: "sendActionResult", channelId, operationId, result },
    });
  }

  sendActionStatus(
    channelId: number,
    operationId: Uint8Array,
    status: Uint8Array,
  ): void {
    this.#enqueue({
      type: "command",
      command: { type: "sendActionStatus", channelId, operationId, status },
    });
  }

  /**
   * Fill `stringData` from the leased CDR when wasm omitted it (wasm ingest
   * no longer copies the String body through the poll result).
   */
  fillStringSample(
    event: Extract<AppEvent, { type: "sample" }>,
    typeName: string | undefined,
  ): void {
    if (event.stringData != null) return;
    if (
      typeName &&
      (isGeneratedMsgType(typeName) ||
        typeName === PointCloud2Msg.typeName ||
        typeName === "sensor_msgs/PointCloud2")
    ) {
      return;
    }
    if (event.hostPayload) {
      event.stringData = decodeStdMsgsStringCdr(event.hostPayload);
      return;
    }
    event.stringData = decodeStdMsgsStringAt(
      this.#wasm,
      event.payloadPtr,
      event.payloadLen,
    );
  }

  copyPayload(
    payloadPtr: number,
    payloadLen: number,
    hostPayload?: Uint8Array,
  ): Uint8Array {
    if (hostPayload) {
      return hostPayload.slice();
    }
    return new Uint8Array(
      this.#wasm.memory.buffer,
      payloadPtr,
      payloadLen,
    ).slice();
  }

  /**
   * Borrowed PointCloud2 view. Host-retained samples view the WebSocket
   * buffer; wasm-backed samples view linear memory. Valid while the lease
   * is outstanding. Returns null when the payload is not PointCloud2 CDR.
   */
  decodePointCloud2(
    payloadPtr: number,
    payloadLen: number,
    hostPayload?: Uint8Array,
  ): PointCloud2 | null {
    if (hostPayload) {
      return decodePointCloud2Cdr(hostPayload);
    }
    try {
      const meta = decodePointCloud2Meta(this.#wasm, payloadPtr, payloadLen);
      return assemblePointCloud2(
        meta,
        pointCloud2DataView(this.#wasm, payloadPtr, meta),
      );
    } catch {
      return null;
    }
  }

  /**
   * Owned copy of PointCloud2 metadata plus the `data` field only.
   * Used on the I/O Worker path so main never holds a wasm pointer or a
   * Worker-local WebSocket buffer.
   */
  copyPointCloud2(
    payloadPtr: number,
    payloadLen: number,
    hostPayload?: Uint8Array,
  ): PointCloud2 | null {
    const borrowed = this.decodePointCloud2(payloadPtr, payloadLen, hostPayload);
    if (!borrowed) return null;
    return { ...borrowed, data: borrowed.data.slice() };
  }

  /**
   * Generated corpus msg. Host-retained CDR decodes in JS (no wasm memcpy).
   * Wasm-backed samples still go through `rclweb_decode_generated`.
   */
  decodeGenerated(
    typeName: string,
    payloadPtr: number,
    payloadLen: number,
    hostPayload?: Uint8Array,
  ): GeneratedMsg | null {
    if (hostPayload) {
      const decoded = decodeGeneratedCdr(typeName, hostPayload);
      return isGeneratedCdrMsg(decoded) ? decoded : null;
    }
    try {
      const bytes = decodeGeneratedBytes(
        this.#wasm,
        typeName,
        payloadPtr,
        payloadLen,
      );
      if (!bytes) return null;
      return decodeGeneratedHostValue(typeName, bytes) as GeneratedMsg;
    } catch {
      return null;
    }
  }

  unsubscribe(correlation: Uint8Array, channelId: number): void {
    this.#enqueue({
      type: "command",
      command: { type: "unsubscribe", correlation, channelId },
    });
  }

  /**
   * Replace the engine and reopen the transport (fresh session reconnect).
   * Caller must re-issue subscribe/publish/service/action after sessionReady.
   */
  async reconnect(url: string): Promise<void> {
    this.#suppressCloseHandler = true;
    try {
      this.#sink?.close();
      this.#ws = null;
      this.#wt = null;
      this.#sink = null;
      this.#closed = false;
      this.#pending = [];
      if (this.#connectOptions.resumeCredential) {
        this.#resumeTransport = true;
      } else {
        if (this.#handle !== 0) {
          this.#wasm.rclweb_engine_free(this.#handle);
        }
        this.#handle = this.#wasm.rclweb_engine_new();
        if (this.#handle === 0) {
          throw new Error("rclweb_engine_new failed on reconnect");
        }
        this.#started = false;
      }
      this.connect(url, this.#connectOptions);
    } finally {
      this.#suppressCloseHandler = false;
    }
  }

  releaseLease(leaseId: number): void {
    if (tryReleaseHostLease(leaseId)) {
      this.#emitTelemetry();
      return;
    }
    this.#enqueue({ type: "releaseLease", leaseId });
  }

  close(): void {
    if (this.#closed) return;
    this.#enqueue({ type: "command", command: { type: "close" } });
    this.#sink?.close();
    this.#closed = true;
    this.#flush();
  }

  dispose(discardPending = false): void {
    if (discardPending) {
      this.#sink?.close();
      this.#closed = true;
    } else {
      this.close();
    }
    this.#pending = [];
    this.#flushScheduled = false;
    this.#disposed = true;
    if (this.#telemetryPtr !== 0) {
      this.#wasm.rclweb_free(this.#telemetryPtr, 56);
      this.#telemetryPtr = 0;
    }
    if (this.#handle !== 0) {
      this.#wasm.rclweb_engine_free(this.#handle);
      this.#handle = 0;
    }
  }

  #enqueue(event: HostEventInput): void {
    if (this.#disposed) return;
    this.#pending.push(event);
    this.#scheduleFlush();
  }

  /**
   * No-extension ROS_SAMPLE on an idle queue skips the poll batch: pin the
   * WS buffer and emit the sample. A sample that arrives while control is
   * already queued stays ordered behind that flush (ADR 0017).
   */
  #ingestWsBytes(bytes: Uint8Array): void {
    if (this.#disposed || this.#handle === 0) return;
    if (this.#pending.length === 0 && !this.#connectOptions.resumeCredential) {
      const event = tryPinHostSample(this.#handle, bytes);
      if (event) {
        const deliver = this.#callbacks.onSample ?? this.#callbacks.onEvent;
        deliver(event);
        this.#emitTelemetry();
        return;
      }
    }
    this.#enqueue({ type: "wsBytes", bufferId: 0, bytes });
  }

  #scheduleFlush(): void {
    if (this.#flushScheduled || this.#disposed) return;
    this.#flushScheduled = true;
    queueMicrotask(() => {
      this.#flushScheduled = false;
      if (!this.#disposed) {
        this.#flush();
      }
    });
  }

  /** Synchronously drain the pending batch (tests). */
  flushSync(): void {
    if (!this.#disposed) {
      this.#flush();
    }
  }

  #flush(): void {
    if (this.#disposed || this.#handle === 0 || this.#pending.length === 0) {
      return;
    }
    const batch = this.#pending;
    this.#pending = [];
    const result = pollEngine(this.#wasm, this.#handle, batch, !this.#connectOptions.resumeCredential);
    this.#emitTelemetry();
    for (const msg of result.outbound) {
      const sink = this.#sink;
      if (sink) {
        void sink.send(msg.bytes);
      }
    }
    for (const event of result.events) {
      if (event.type === "bootstrapComplete" && !this.#started && !this.#connectOptions.resumeCredential) {
        this.#started = true;
        this.#pending.push({
          type: "command",
          command: {
            type: "authenticate",
            correlation: crypto.getRandomValues(new Uint8Array(16)),
            scheme: "token",
            token: new TextEncoder().encode("anonymous"),
          },
        });
        this.#scheduleFlush();
      }
      this.#callbacks.onEvent(event);
    }
  }

  /** Engine telemetry snapshot (copy counters + poll timing). */
  engineTelemetry(): EngineTelemetrySnapshot | null {
    if (this.#disposed || this.#handle === 0) {
      return this.#lastTelemetry;
    }
    try {
      this.#lastTelemetry = this.#readTelemetry();
    } catch {
      // keep last known
    }
    return this.#lastTelemetry;
  }

  #emitTelemetry(): void {
    const onPollEnd = this.#callbacks.onPollEnd;
    if (!onPollEnd) return;
    this.#lastTelemetry = this.#readTelemetry();
    onPollEnd(this.#lastTelemetry);
  }

  #readTelemetry(): EngineTelemetrySnapshot {
    if (this.#telemetryPtr === 0) {
      this.#telemetryPtr = this.#wasm.rclweb_alloc(56);
      if (this.#telemetryPtr === 0) {
        throw new Error("rclweb_alloc failed for telemetry");
      }
    }
    return readTelemetryAt(this.#wasm, this.#handle, this.#telemetryPtr);
  }
}

const WT_INBOX_INITIAL = 4096;

export type LengthPrefixedInbox = {
  buf: Uint8Array;
  start: number;
  end: number;
};

export function createLengthPrefixedInbox(
  capacity = WT_INBOX_INITIAL,
): LengthPrefixedInbox {
  return { buf: new Uint8Array(capacity), start: 0, end: 0 };
}

function ensureInboxCapacity(inbox: LengthPrefixedInbox, extra: number): void {
  const live = inbox.end - inbox.start;
  const need = live + extra;
  if (need <= inbox.buf.length) {
    if (inbox.end + extra > inbox.buf.length) {
      inbox.buf.copyWithin(0, inbox.start, inbox.end);
      inbox.end = live;
      inbox.start = 0;
    }
    return;
  }
  let cap = Math.max(inbox.buf.length, 1);
  while (cap < need) cap *= 2;
  const next = new Uint8Array(cap);
  next.set(inbox.buf.subarray(inbox.start, inbox.end));
  inbox.buf = next;
  inbox.start = 0;
  inbox.end = live;
}

/**
 * Append a length-prefixed WT chunk (u32 BE length + frame).
 * Each complete frame is copied out — ingest pins that copy until lease.release(),
 * and the inbox buffer is reused.
 */
export function pushLengthPrefixedChunk(
  inbox: LengthPrefixedInbox,
  chunk: Uint8Array,
  emit: (frame: Uint8Array) => void,
): void {
  ensureInboxCapacity(inbox, chunk.length);
  inbox.buf.set(chunk, inbox.end);
  inbox.end += chunk.length;
  while (inbox.end - inbox.start >= 4) {
    const len = new DataView(
      inbox.buf.buffer,
      inbox.buf.byteOffset + inbox.start,
      4,
    ).getUint32(0, false);
    if (inbox.end - inbox.start < 4 + len) break;
    emit(inbox.buf.slice(inbox.start + 4, inbox.start + 4 + len));
    inbox.start += 4 + len;
  }
  if (inbox.start === inbox.end) {
    inbox.start = 0;
    inbox.end = 0;
  }
}

function assemblePointCloud2(meta: PointCloud2Meta, data: Uint8Array): PointCloud2 {
  return {
    stampSec: meta.stampSec,
    stampNanosec: meta.stampNanosec,
    frameId: meta.frameId,
    height: meta.height,
    width: meta.width,
    fields: meta.fields,
    isBigendian: meta.isBigendian,
    pointStep: meta.pointStep,
    rowStep: meta.rowStep,
    isDense: meta.isDense,
    data,
  };
}
