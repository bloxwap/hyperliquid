/**
 * Zero-dependency RFC 6455 WebSocket + HTTP/1.1 keep-alive loopback server for Tier 2 benchmarks.
 *
 * Runs identically on Bun and Node (>= 22) using only `node:http`, `node:net`, and `node:crypto`.
 * Owning the raw TCP socket enables:
 * - pre-encoded RFC 6455 frames (`encodeWsTextFrame`) so the server can push 50k+ frames/s
 *   without becoming the CPU bottleneck;
 * - real TCP/WebSocket fault injection: clean `1000 "Expired"` rotations, abrupt TCP RST (`1006`),
 *   silent half-open TCP blackholes (no FIN/ACK, no pong), and read pauses (TCP backpressure);
 * - HTTP keep-alive TCP connection counting and configurable `429` + `Retry-After` error storms.
 *
 * @module
 */

import { createHash } from "node:crypto";
import { createServer, type IncomingMessage, type Server, type ServerResponse } from "node:http";
import type { AddressInfo, Socket } from "node:net";

const WS_GUID = "258EAFA5-E914-47DA-95CA-C5AB0DC85B11";

/** Encodes one unmasked server-to-client RFC 6455 frame. */
export function encodeWsFrame(opcode: number, payload: Buffer): Buffer {
  const len = payload.length;
  let headerLen = 2;
  if (len >= 126 && len <= 65_535) headerLen = 4;
  else if (len > 65_535) headerLen = 10;

  const frame = Buffer.allocUnsafe(headerLen + len);
  frame[0] = 0x80 | (opcode & 0x0f);
  if (len < 126) {
    frame[1] = len;
  } else if (len <= 65_535) {
    frame[1] = 126;
    frame.writeUInt16BE(len, 2);
  } else {
    frame[1] = 127;
    frame.writeBigUInt64BE(BigInt(len), 2);
  }
  payload.copy(frame, headerLen);
  return frame;
}

/** Pre-encodes a UTF-8 WebSocket text frame for zero-copy, zero-stringify fan-out. */
export function encodeWsTextFrame(text: string): Buffer {
  return encodeWsFrame(0x1, Buffer.from(text, "utf8"));
}

/** Encodes an RFC 6455 Close frame with a 2-byte status code and optional UTF-8 reason. */
export function encodeWsCloseFrame(code: number, reason = ""): Buffer {
  const reasonBuf = Buffer.from(reason, "utf8");
  const payload = Buffer.allocUnsafe(2 + reasonBuf.length);
  payload.writeUInt16BE(code, 0);
  reasonBuf.copy(payload, 2);
  return encodeWsFrame(0x8, payload);
}

const PONG_TEXT_FRAME = encodeWsTextFrame('{"channel":"pong"}');
const ORDER_SUCCESS_PAYLOAD = {
  status: "ok",
  response: { type: "order", data: { statuses: [{ resting: { oid: 1 } }] } },
};
const DEFAULT_INFO_DATA = { BTC: "97000.0", ETH: "3400.5", SOL: "180.25" };

/** Configuration for HTTP 429 retry-storm simulation. */
export interface Http429Config {
  /** Number of 429 responses returned per logical request (keyed by JSON `reqId`, or global cycle) before 200 OK. */
  failAttempts: number;
  /** Value for `Retry-After` header (seconds). */
  retryAfterSeconds: number;
  /** Approximate size of the 429 text body (tests `response.clone()` memory/pool behavior). */
  errorBodyBytes: number;
}

/** Options for {@linkcode LoopbackServer}. */
export interface LoopbackServerOptions {
  /** Automatically answer `ping`, `subscribe`, `unsubscribe`, and `post` frames. Default `true`. */
  autoAnswer?: boolean;
  /** Echo subscriptions in Hyperliquid server key order (`type` first + `l2Book` defaults). Default `false`. */
  rewriteEchoes?: boolean;
  /** Custom WS message hook; return `true` to suppress default auto-answer. */
  onWsMessage?: (conn: LoopbackWsConnection, text: string) => boolean | undefined;
  /** Called whenever a new WS connection finishes its 101 handshake. */
  onWsConnect?: (conn: LoopbackWsConnection) => void;
  /** Optional HTTP 429 fault rule. */
  http429?: Http429Config | null;
}

/** One active server-side WebSocket connection backed by a raw TCP socket. */
export class LoopbackWsConnection {
  readonly id: number;
  readonly socket: Socket;
  receivedFrames = 0;
  sentFrames = 0;
  subscribesReceived = 0;
  postsReceived = 0;
  pingsReceived = 0;

  private _closed = false;
  private _blackholed = false;
  private _pending: Buffer = Buffer.alloc(0);
  private _fragChunks: Buffer[] = [];
  private _fragBytes = 0;
  private _fragOpcode = 0;
  private readonly _maxFrameBytes: number;
  private readonly _maxMessageBytes: number;
  private readonly _onMessage: (text: string) => void;

  constructor(
    id: number,
    socket: Socket,
    head: Buffer,
    onMessage: (text: string) => void,
    onClose: () => void,
    limits?: { maxFrameBytes?: number; maxMessageBytes?: number },
  ) {
    this.id = id;
    this.socket = socket;
    this._onMessage = onMessage;
    this._maxFrameBytes = limits?.maxFrameBytes ?? 1024 * 1024;
    this._maxMessageBytes = limits?.maxMessageBytes ?? 4 * 1024 * 1024;

    socket.setNoDelay(true);
    socket.on("data", (chunk: Buffer) => this._onData(chunk));
    socket.on("error", () => {
      // Abrupt client resets during stress tests are expected; close cleans up.
    });
    socket.on("close", () => {
      this._closed = true;
      onClose();
    });

    if (head.length > 0) this._onData(head);
  }

  get closed(): boolean {
    return this._closed;
  }

  get blackholed(): boolean {
    return this._blackholed;
  }

  /** Writes a pre-encoded RFC 6455 frame directly onto the TCP socket. */
  sendRawFrame(frame: Buffer): boolean {
    if (this._closed || this._blackholed || this.socket.destroyed) return false;
    this.sentFrames++;
    return this.socket.write(frame);
  }

  /** Encodes and writes a UTF-8 text frame. */
  sendText(text: string): boolean {
    return this.sendRawFrame(encodeWsTextFrame(text));
  }

  /** Writes a pre-encoded frame, awaiting TCP `drain` when kernel send buffers fill. */
  async sendRawFrameWithBackpressure(frame: Buffer): Promise<boolean> {
    if (this._closed || this._blackholed || this.socket.destroyed) return false;
    this.sentFrames++;
    if (this.socket.write(frame)) return true;
    await new Promise<void>((resolve) => {
      const done = (): void => {
        this.socket.off("drain", done);
        this.socket.off("close", done);
        this.socket.off("error", done);
        resolve();
      };
      this.socket.once("drain", done);
      this.socket.once("close", done);
      this.socket.once("error", done);
    });
    return !this._closed && !this.socket.destroyed;
  }

  /** Sends Hyperliquid's routine clean `1000 "Expired"` close frame and ends the TCP stream cleanly. */
  cleanRotate(reason = "Expired"): void {
    if (this._closed || this.socket.destroyed) return;
    this._closed = true;
    try {
      this.socket.end(encodeWsCloseFrame(1000, reason));
    } catch {
      this.socket.destroy();
    }
  }

  /** Immediately destroys the TCP socket without a WebSocket close frame (triggers `1006` client-side). */
  abruptDrop(): void {
    if (this.socket.destroyed) return;
    this._closed = true;
    this.socket.destroy();
  }

  /**
   * Simulates a silent half-open TCP blackhole: stops reading and answering everything
   * (including pings and client close frames) without sending FIN/RST.
   */
  blackhole(): void {
    this._blackholed = true;
    this.socket.pause();
  }

  /** Pauses TCP reads to apply outbound backpressure to the client. */
  pauseReads(): void {
    this.socket.pause();
  }

  /** Resumes TCP reads after a backpressure test. */
  resumeReads(): void {
    if (!this._blackholed && !this.socket.destroyed) this.socket.resume();
  }

  /** Forces teardown during server shutdown, even if blackholed. */
  forceDestroy(): void {
    this._closed = true;
    this._blackholed = false;
    if (!this.socket.destroyed) this.socket.destroy();
  }

  private _failProtocol(code: number, reason: string): void {
    if (this._closed || this.socket.destroyed) return;
    this._closed = true;
    this._pending = Buffer.alloc(0);
    this._fragChunks = [];
    this._fragBytes = 0;
    this._fragOpcode = 0;
    try {
      this.socket.end(encodeWsCloseFrame(code, reason));
    } catch {
      this.socket.destroy();
    }
    this.socket.destroy();
  }

  private _onData(chunk: Buffer): void {
    if (this._blackholed || this._closed) return;
    try {
      const maxPending = Math.max(this._maxMessageBytes * 2, this._maxFrameBytes + 14);
      if (this._pending.length + chunk.length > maxPending) {
        this._failProtocol(1009, "Frame buffer limit exceeded");
        return;
      }
      const buf = this._pending.length === 0 ? chunk : Buffer.concat([this._pending, chunk]);
      let pos = 0;

      while (buf.length - pos >= 2) {
        const b0 = buf[pos]!;
        const b1 = buf[pos + 1]!;
        const fin = (b0 & 0x80) !== 0;
        const opcode = b0 & 0x0f;
        const masked = (b1 & 0x80) !== 0;
        let payloadLen = b1 & 0x7f;
        let headerLen = 2;

        if (payloadLen === 126) {
          if (buf.length - pos < 4) break;
          payloadLen = buf.readUInt16BE(pos + 2);
          headerLen = 4;
        } else if (payloadLen === 127) {
          if (buf.length - pos < 10) break;
          const bigLen = buf.readBigUInt64BE(pos + 2);
          if (bigLen > BigInt(this._maxFrameBytes)) {
            this._failProtocol(1009, "Frame too large");
            return;
          }
          payloadLen = Number(bigLen);
          headerLen = 10;
        }

        if (payloadLen > this._maxFrameBytes) {
          this._failProtocol(1009, "Frame too large");
          return;
        }

        const maskOffset = pos + headerLen;
        if (masked) headerLen += 4;
        const frameLen = headerLen + payloadLen;
        if (buf.length - pos < frameLen) break;

        const payloadStart = pos + headerLen;
        let payload: Buffer;
        if (masked) {
          const m0 = buf[maskOffset]!;
          const m1 = buf[maskOffset + 1]!;
          const m2 = buf[maskOffset + 2]!;
          const m3 = buf[maskOffset + 3]!;
          payload = Buffer.allocUnsafe(payloadLen);
          for (let i = 0; i < payloadLen; i++) {
            const m = (i & 3) === 0 ? m0 : (i & 3) === 1 ? m1 : (i & 3) === 2 ? m2 : m3;
            payload[i] = buf[payloadStart + i]! ^ m;
          }
        } else {
          payload = buf.subarray(payloadStart, payloadStart + payloadLen);
        }

        pos += frameLen;

        if (opcode === 0x8) {
          // Close frame: echo close cleanly unless blackholed.
          if (!this._blackholed && !this._closed) {
            this._closed = true;
            const code = payload.length >= 2 ? payload.readUInt16BE(0) : 1000;
            try {
              this.socket.end(encodeWsCloseFrame(code));
            } catch {
              this.socket.destroy();
            }
          }
          return;
        }
        if (opcode === 0x9) {
          // Protocol-level Ping -> Pong.
          this.sendRawFrame(encodeWsFrame(0xa, payload));
          continue;
        }
        if (opcode === 0xa) {
          continue;
        }

        if (opcode === 0x1 || opcode === 0x2) {
          if (fin && this._fragChunks.length === 0) {
            this.receivedFrames++;
            this._onMessage(payload.toString("utf8"));
          } else {
            if (payload.length > this._maxMessageBytes) {
              this._failProtocol(1009, "Message too large");
              return;
            }
            this._fragOpcode = opcode;
            this._fragChunks = [payload];
            this._fragBytes = payload.length;
            if (fin) {
              const merged = Buffer.concat(this._fragChunks);
              this._fragChunks = [];
              this._fragBytes = 0;
              this._fragOpcode = 0;
              this.receivedFrames++;
              this._onMessage(merged.toString("utf8"));
            }
          }
        } else if (opcode === 0x0 && this._fragOpcode !== 0) {
          if (this._fragBytes + payload.length > this._maxMessageBytes) {
            this._failProtocol(1009, "Fragmented message too large");
            return;
          }
          this._fragChunks.push(payload);
          this._fragBytes += payload.length;
          if (fin) {
            const merged = Buffer.concat(this._fragChunks);
            this._fragChunks = [];
            this._fragBytes = 0;
            this._fragOpcode = 0;
            this.receivedFrames++;
            this._onMessage(merged.toString("utf8"));
          }
        }
      }

      const remaining = buf.length - pos;
      if (remaining > this._maxFrameBytes + 14) {
        this._failProtocol(1009, "Pending frame exceeds limit");
        return;
      }
      this._pending = remaining === 0 ? Buffer.alloc(0) : Buffer.from(buf.subarray(pos));
    } catch {
      this.forceDestroy();
    }
  }
}

/** Hermetic local loopback server supporting Hyperliquid WS + HTTP/1.1 keep-alive endpoints. */
export class LoopbackServer {
  autoAnswer: boolean;
  rewriteEchoes: boolean;
  onWsMessage: ((conn: LoopbackWsConnection, text: string) => boolean | undefined) | undefined;
  onWsConnect: ((conn: LoopbackWsConnection) => void) | undefined;
  http429: Http429Config | null;
  /** Optional delay (ms) before completing 200 OK HTTP responses (for deterministic coalescing tests). */
  httpDelayMs = 0;

  /** Active and blackholed WS connections. */
  readonly connections: Set<LoopbackWsConnection> = new Set();
  /** Most recently connected WS client. */
  lastConnection: LoopbackWsConnection | undefined;
  /** Total WS upgrades accepted since start. */
  wsUpgradeCount = 0;
  /** Total raw TCP connections opened against the server (used to verify HTTP keep-alive reuse). */
  tcpConnectionCount = 0;
  /** Total HTTP POST requests handled. */
  httpRequestCount = 0;
  /** Total HTTP 429 responses emitted. */
  http429Count = 0;

  private readonly _server: Server;
  private readonly _httpSockets: Set<Socket> = new Set();
  private _nextConnId = 0;
  private _port = 0;
  private _http429Counter = 0;
  private readonly _http429AttemptsByKey: Map<string, number> = new Map();
  private _cached429Body = "";
  private _cached429BodySize = -1;

  constructor(options?: LoopbackServerOptions) {
    this.autoAnswer = options?.autoAnswer ?? true;
    this.rewriteEchoes = options?.rewriteEchoes ?? false;
    this.onWsMessage = options?.onWsMessage;
    this.onWsConnect = options?.onWsConnect;
    this.http429 = options?.http429 ?? null;

    this._server = createServer((req, res) => this._handleHttp(req, res));
    this._server.keepAliveTimeout = 60_000;
    this._server.headersTimeout = 65_000;

    this._server.on("connection", (socket: Socket) => {
      this.tcpConnectionCount++;
      socket.setNoDelay(true);
      this._httpSockets.add(socket);
      socket.on("close", () => this._httpSockets.delete(socket));
    });

    this._server.on("upgrade", (req: IncomingMessage, socket: Socket, head: Buffer) => {
      this._handleUpgrade(req, socket, head);
    });
  }

  get port(): number {
    return this._port;
  }

  get wsUrl(): string {
    return `ws://127.0.0.1:${this._port}/ws`;
  }

  get httpUrl(): string {
    return `http://127.0.0.1:${this._port}`;
  }

  /** Binds to an ephemeral port on `127.0.0.1`. */
  async start(): Promise<void> {
    await new Promise<void>((resolve, reject) => {
      this._server.once("error", reject);
      this._server.listen(0, "127.0.0.1", () => {
        this._server.off("error", reject);
        const addr = this._server.address() as AddressInfo;
        this._port = addr.port;
        resolve();
      });
    });
  }

  /** Resets HTTP/TCP counters between benchmark phases. */
  resetCounters(): void {
    this.wsUpgradeCount = 0;
    this.tcpConnectionCount = 0;
    this.httpRequestCount = 0;
    this.http429Count = 0;
    this._http429Counter = 0;
    this._http429AttemptsByKey.clear();
  }

  /** Destroys all active/blackholed sockets and shuts down the HTTP server cleanly. */
  async close(): Promise<void> {
    for (const conn of this.connections) conn.forceDestroy();
    this.connections.clear();
    for (const socket of this._httpSockets) {
      if (!socket.destroyed) socket.destroy();
    }
    this._httpSockets.clear();
    await new Promise<void>((resolve) => {
      this._server.close(() => resolve());
    });
  }

  private _handleUpgrade(req: IncomingMessage, socket: Socket, head: Buffer): void {
    const key = req.headers["sec-websocket-key"];
    if (typeof key !== "string" || key.length === 0) {
      socket.destroy();
      return;
    }
    const accept = createHash("sha1").update(`${key}${WS_GUID}`).digest("base64");
    socket.write(
      `HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: ${accept}\r\n\r\n`,
    );

    this.wsUpgradeCount++;
    const conn = new LoopbackWsConnection(
      ++this._nextConnId,
      socket,
      head,
      (text) => this._handleWsMessage(conn, text),
      () => {
        this.connections.delete(conn);
      },
    );
    this.connections.add(conn);
    this.lastConnection = conn;
    this.onWsConnect?.(conn);
  }

  private _handleWsMessage(conn: LoopbackWsConnection, text: string): void {
    if (this.onWsMessage?.(conn, text) === true) return;
    if (!this.autoAnswer) return;

    let frame: { method?: string; subscription?: Record<string, unknown>; id?: number; request?: unknown };
    try {
      frame = JSON.parse(text) as {
        method?: string;
        subscription?: Record<string, unknown>;
        id?: number;
        request?: unknown;
      };
    } catch {
      return;
    }

    if (frame.method === "ping") {
      conn.pingsReceived++;
      conn.sendRawFrame(PONG_TEXT_FRAME);
      return;
    }

    if (frame.method === "subscribe" || frame.method === "unsubscribe") {
      if (frame.method === "subscribe") conn.subscribesReceived++;
      let sub = frame.subscription;
      if (this.rewriteEchoes && sub !== undefined) {
        const { type, ...rest } = sub;
        sub = type === "l2Book" ? { type, ...rest, nSigFigs: null, mantissa: null } : { type, ...rest };
      }
      conn.sendText(
        JSON.stringify({
          channel: "subscriptionResponse",
          data: { method: frame.method, subscription: sub },
        }),
      );
      return;
    }

    if (frame.method === "post" && typeof frame.id === "number") {
      conn.postsReceived++;
      const wrapped = frame.request as { type?: string; payload?: { type?: string } } | undefined;
      const response =
        wrapped?.type === "action"
          ? { type: "action", payload: ORDER_SUCCESS_PAYLOAD }
          : { type: "info", payload: { type: wrapped?.payload?.type ?? "unknown", data: DEFAULT_INFO_DATA } };
      conn.sendText(JSON.stringify({ channel: "post", data: { id: frame.id, response } }));
    }
  }

  private _handleHttp(req: IncomingMessage, res: ServerResponse): void {
    this.httpRequestCount++;
    const chunks: Buffer[] = [];
    req.on("data", (chunk: Buffer) => chunks.push(chunk));
    req.on("end", () => {
      if (this.http429 !== null && this.http429.failAttempts > 0) {
        const cfg = this.http429;
        let shouldFail = false;
        const bodyText = Buffer.concat(chunks).toString("utf8");
        let reqKey: string | undefined;
        try {
          const parsed = JSON.parse(bodyText) as { reqId?: string | number };
          if (parsed.reqId !== undefined) reqKey = String(parsed.reqId);
        } catch {
          // Non-JSON or empty body falls back to global modulo counter.
        }
        if (reqKey !== undefined) {
          const seen = this._http429AttemptsByKey.get(reqKey) ?? 0;
          this._http429AttemptsByKey.set(reqKey, seen + 1);
          shouldFail = seen < cfg.failAttempts;
        } else {
          const cycle = cfg.failAttempts + 1;
          shouldFail = this._http429Counter++ % cycle < cfg.failAttempts;
        }
        if (shouldFail) {
          this.http429Count++;
          if (this._cached429BodySize !== cfg.errorBodyBytes) {
            this._cached429Body = `rate limit exceeded: ${"x".repeat(Math.max(0, cfg.errorBodyBytes))}`;
            this._cached429BodySize = cfg.errorBodyBytes;
          }
          res.writeHead(429, {
            "Content-Type": "text/plain",
            "Retry-After": String(cfg.retryAfterSeconds),
            Connection: "keep-alive",
          });
          res.end(this._cached429Body);
          return;
        }
      }

      const send = (): void => {
        const body =
          req.url === "/exchange" ? JSON.stringify(ORDER_SUCCESS_PAYLOAD) : JSON.stringify(DEFAULT_INFO_DATA);
        res.writeHead(200, {
          "Content-Type": "application/json",
          Connection: "keep-alive",
        });
        res.end(body);
      };
      if (this.httpDelayMs > 0) setTimeout(send, this.httpDelayMs);
      else send();
    });
  }
}
