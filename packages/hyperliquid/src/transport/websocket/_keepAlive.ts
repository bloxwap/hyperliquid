/**
 * Activity-gated keep-alive watchdog for the WebSocket connection: pings the
 * server only after an idle interval with no inbound frames, and reconnects
 * when a ping stays unanswered.
 *
 * @module
 */

import type { ReconnectingWebSocket } from "./_reconnectingSocket.ts";
import type { HyperliquidEventTarget } from "./_events.ts";
import type { WebSocketQuota } from "./_quota.ts";
import { resolveRuntime, type Runtime, type TimerHandle } from "../runtime.ts";

/** Configuration options for the keep-alive watchdog. */
export interface WebSocketKeepAliveOptions {
  /**
   * Idle interval before sending a keep-alive ping, in ms.
   *
   * Any inbound frame resets the idle window so active sockets send zero redundant pings.
   * The server closes a connection that has been silent for ~60 s, so pings must come more often than that.
   *
   * Default: `25_000`
   */
  interval?: number;
  /**
   * Time to wait for a pong (or any inbound frame) before forcing a reconnect, in ms.
   *
   * Default: `5_000`
   */
  timeout?: number;
}

/** Pings the server when an open connection stays idle and reconnects when a ping stays unanswered. */
export class WebSocketKeepAlive {
  private readonly _socket: ReconnectingWebSocket;
  private readonly _interval: number;
  private readonly _timeout: number;
  /**
   * The per-IP outbound message budget pings are billed to, or `undefined` when unbudgeted.
   *
   * Pings are charged rather than paced — delaying the watchdog is how a half-open socket goes
   * unnoticed — while activity-gating ensures sockets receiving live frames spend zero ping quota.
   */
  private readonly _quota: WebSocketQuota | undefined;
  private _active = false;
  private _lastActivityAt = 0;
  private _idleTimer: TimerHandle | undefined;
  private _pongTimeout: TimerHandle | undefined;
  /** Scheduler and monotonic clock for the idle check and pong deadline, resolved once at construction. */
  private readonly _runtime: Runtime;

  constructor(
    socket: ReconnectingWebSocket,
    hlEvents: HyperliquidEventTarget,
    options?: WebSocketKeepAliveOptions,
    quota?: WebSocketQuota,
    runtime?: Partial<Runtime>,
  ) {
    this._runtime = resolveRuntime(runtime);
    this._socket = socket;
    this._interval = options?.interval ?? 25_000;
    this._timeout = options?.timeout ?? 5_000;
    if (
      !Number.isFinite(this._interval) ||
      this._interval <= 0 ||
      this._interval > 2_147_483_647 ||
      !Number.isFinite(this._timeout) ||
      this._timeout <= 0 ||
      this._timeout > 2_147_483_647
    ) {
      throw new RangeError(
        `WebSocketKeepAlive: interval and timeout must be positive finite numbers <= 2147483647 (got interval=${this._interval}, timeout=${this._timeout})`,
      );
    }
    this._quota = quota;

    hlEvents._onActivity = (): void => this.noteActivity();
    socket.addEventListener("open", () => this._start());
    socket.addEventListener("close", () => this._stop());
    socket.addEventListener("error", () => this._stop());
  }

  /**
   * Records inbound frame activity on the hot path with zero timer churn: updates the monotonic
   * timestamp checked by the idle timer and disarms any pending pong deadline.
   */
  noteActivity(): void {
    this._lastActivityAt = this._runtime.monotonicNow();
    if (this._pongTimeout !== undefined) this._disarm();
  }

  private _start(): void {
    if (this._active) return;
    this._active = true;
    this._lastActivityAt = this._runtime.monotonicNow();
    this._armIdle(this._interval);
  }

  private _armIdle(delay: number): void {
    this._idleTimer = this._runtime.setTimeout(() => this._onIdleCheck(), delay);
  }

  private _onIdleCheck(): void {
    this._idleTimer = undefined;
    const elapsed = this._runtime.monotonicNow() - this._lastActivityAt;
    if (elapsed < this._interval) {
      this._armIdle(this._interval - elapsed);
      return;
    }
    this._socket.send('{"method":"ping"}');
    this._quota?.chargeSend();
    // A half-open connection never answers: reconnect once a ping stays unanswered.
    this._pongTimeout ??= this._runtime.setTimeout(() => this._socket.reconnect(), this._timeout);
    this._armIdle(this._interval);
  }

  private _stop(): void {
    this._active = false;
    this._runtime.clearTimeout(this._idleTimer);
    this._idleTimer = undefined;
    this._disarm();
  }

  private _disarm(): void {
    this._runtime.clearTimeout(this._pongTimeout);
    this._pongTimeout = undefined;
  }
}
