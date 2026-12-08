import { EventEmitter } from 'node:events'
import { type CommKind, call, convertError, sync } from './errors'
import native, { type CancelToken, type Changes as NativeChanges, type NativeDriver, type Tag, type TagValue } from './native'

export type { Tag, TagError, TagValue } from './native'

/**
 * A value to write: a {@link TagValue}, or a `Date`, which writes as its UTC time in the ISO form the S7 drivers take
 * for their date and time types (`toISOString()` without the `Z`).
 */
export type WriteValue = TagValue | Date

/**
 * Options every driver on a session takes. Durations are milliseconds; `null` turns a timeout off.
 */
export interface SessionOptions {
  /**
   * Reconnect in the background after an open link is lost. Requests made meanwhile fail at once with a `comm`
   * error (comm kind `reconnecting`). Default true.
   */
  reconnect?: boolean
  /** Wait before the first reconnect attempt, doubled after each failed one. Default 100. */
  reconnectMin?: number
  /** Longest wait between reconnect attempts. Default 10000. */
  reconnectMax?: number
  /** Send a small keep-alive request after this long without traffic; null never sends one. Default 30000. */
  keepAlive?: number | null
  /**
   * Most requests that may wait in the queue, 1 or more: one more fails at once (comm kind `queue_full`). Default no
   * limit.
   */
  maxQueue?: number | null
  /** Longest a request may wait in the queue: one taken later fails unsent (comm kind `deadline`). Default no limit. */
  requestDeadline?: number | null
  /**
   * Log every request and reply frame as hex at debug level (target `ciplink::traffic`), naming the endpoint; see
   * {@link setLogCallback}. Default false.
   */
  hexDump?: boolean
}

/** Options of the CIP drivers (Logix, SLC, plain CIP). */
export interface CipOptions {
  /** The time each reply has to arrive whole, ms; null blocks forever. Default 5000. */
  socketTimeout?: number | null
  /** Connection size in bytes; above 511 uses a Large Forward Open. Default 4000 (500 for SLC). */
  connectionSize?: number
}

/** Per-call options of reads and writes. */
export interface CallOptions {
  /**
   * Cancels the call: its promise rejects with `signal.reason` at once, and a request still waiting in the
   * driver's queue is never sent (one already sent finishes; its result is dropped).
   */
  signal?: AbortSignal
}

/** Options of {@link Driver.subscribe}. */
export interface SubscribeOptions {
  /** Poll period, ms (more than zero). Default 1000. */
  interval?: number
  /** Numeric tags: a change smaller than this since the last value delivered is not delivered. Default none. */
  deadband?: number | null
}

/** Where the link is: closed, connected, or reconnecting in the background. */
export type ConnectionState = 'closed' | 'connected' | 'reconnecting'

/**
 * A change of the link: `connected` (open, or a reconnect succeeded), `disconnected` (an open link was lost, with
 * the error) or `reconnecting` (before each attempt, with its number and the wait before it).
 */
export interface ConnectionEvent {
  event: 'connected' | 'disconnected' | 'reconnecting'
  /** Why the link is down (disconnected, reconnecting). */
  error?: string
  /** The kind of that failure, when it was a known communication failure. */
  commKind?: CommKind | null
  /** Reconnecting: the attempt number, from 1. */
  attempt?: number
  /** Reconnecting: the wait before the attempt, ms. */
  delay?: number
}

/** The connection diagnostics of {@link Driver.stats}. Durations in ms; null where there is none yet. */
export interface SessionStats {
  state: ConnectionState
  /** How long the link has been in `state`. */
  stateDuration: number
  requests: number
  replies: number
  /** Failed requests (a whole-request failure, not a failed tag). */
  errors: number
  timeouts: number
  /** Requests refused before they were sent (queue full, deadline passed, not connected). */
  rejected: number
  reconnects: number
  lastReconnectCause: string | null
  lastError: string | null
  lastErrorTime: Date | null
  rttLast: number | null
  rttAvg: number | null
  rttMax: number | null
  /** Requests waiting in the queue now. */
  queueDepth: number
  /** How long the oldest of them has waited. */
  oldestQueued: number | null
  bytesSent: number
  bytesReceived: number
  crcErrors: number
  badFrames: number
}

/** The changes a subscription delivers: the tags whose value or error changed, in subscription order. */
export interface Changes {
  /** When the poll that found them completed. */
  time: Date
  /** The changed tags; a failed one has its `error` (kind `comm` for a failed read or a lost link). */
  results: Tag[]
  /** Changes lost since the previous batch because a newer one replaced them before delivery. */
  dropped: number
}

// option keys whose JavaScript value is milliseconds and whose native value is seconds
const DURATIONS = new Set([
  'socketTimeout',
  'reconnectMin',
  'reconnectMax',
  'keepAlive',
  'requestDeadline',
  'timeout',
  'interval',
  'duration',
  'period',
])

/** Options as the core's JSON shape: snake_case keys, durations in seconds (null, or Infinity, for none). */
export function toNative(options: object | undefined): Record<string, unknown> {
  const out: Record<string, unknown> = {}
  for (const [key, value] of Object.entries(options ?? {})) {
    if (value === undefined) continue
    const snake = key.replace(/[A-Z]/g, (c) => '_' + c.toLowerCase())
    if (DURATIONS.has(key) && typeof value === 'number') {
      out[snake] = Number.isFinite(value) ? value / 1000 : null
    } else {
      out[snake] = value
    }
  }
  return out
}

/** Runs a native call that takes a cancel token, honouring `signal`. */
export function withSignal<T>(signal: AbortSignal | undefined, start: (token?: CancelToken) => Promise<T>): Promise<T> {
  if (!signal) return call(() => start())
  if (signal.aborted) return Promise.reject(signal.reason)
  const token = new native.CancelToken()
  return new Promise<T>((resolve, reject) => {
    const onAbort = () => {
      token.cancel()
      reject(signal.reason)
    }
    signal.addEventListener('abort', onAbort, { once: true })
    call(() => start(token))
      .then(resolve, reject)
      .finally(() => signal.removeEventListener('abort', onAbort))
  })
}

function ms(seconds: number | null | undefined): number | null {
  return seconds == null ? null : seconds * 1000
}

function connectionEvent(e: { event: ConnectionEvent['event']; error?: string; comm?: CommKind | null; attempt?: number; delay?: number }): ConnectionEvent {
  const out: ConnectionEvent = { event: e.event }
  if (e.error !== undefined) out.error = e.error
  if (e.comm !== undefined) out.commKind = e.comm
  if (e.attempt !== undefined) out.attempt = e.attempt
  if (e.delay !== undefined) out.delay = e.delay * 1000
  return out
}

/**
 * What every driver does: open and close, read and write, subscribe, and the connection's state, events and
 * diagnostics.
 *
 * Every call that can wait for the device returns a promise and never blocks the event loop. A driver queues its
 * requests for its own session thread, which does all of its I/O: reads queued together (by any caller or
 * subscription) go out as one read where the protocol allows it, and writes run in the order queued. After an open
 * link is lost it reconnects in the background (option `reconnect`), raising `connection` events.
 *
 * Events: `connection` ({@link ConnectionEvent}). Connection events never keep the process alive.
 */
export abstract class Driver extends EventEmitter {
  /** @internal */
  protected readonly native: NativeDriver
  /** The path the driver was made with, such as "192.168.1.10/0". */
  readonly path: string

  /** @internal */
  protected constructor(kind: string, path: string, options: object | undefined) {
    super()
    this.path = path
    this.native = sync(() => new native.NativeDriver(kind, path, toNative(options)))
    if (kind !== 'cip') {
      // weak: the native callback holds its function strongly, and a strong `this` in it would keep the driver
      // (and its native session, which holds the callback) alive forever
      const self = new WeakRef(this)
      this.native.onConnection((e) => self.deref()?.emit('connection', connectionEvent(e)))
    }
  }

  /** Opens the link and runs the protocol's setup. Rejects with a `comm` error if the device cannot be reached. */
  open(): Promise<void> {
    return call(() => this.native.open())
  }

  /**
   * Closes the link and stops reconnecting. The request in flight finishes; requests still queued fail with a
   * `comm` error "driver closed", and every subscription ends. The driver can be opened again.
   */
  close(): Promise<void> {
    return call(() => this.native.close())
  }

  /** True while the link is up. Never waits. */
  get connected(): boolean {
    return this.native.connected
  }

  /** Where the link is. Never waits. */
  get connectionState(): ConnectionState {
    return sync(() => this.native.connectionState) as ConnectionState
  }

  /** The connection diagnostics: counts, round trips, the queue and the last error. Never waits. */
  stats(): SessionStats {
    const s = sync(() => this.native.stats())
    return {
      state: s.state,
      stateDuration: s.state_seconds * 1000,
      requests: s.requests,
      replies: s.replies,
      errors: s.errors,
      timeouts: s.timeouts,
      rejected: s.rejected,
      reconnects: s.reconnects,
      lastReconnectCause: s.last_reconnect_cause,
      lastError: s.last_error,
      lastErrorTime: s.last_error_time == null ? null : new Date(s.last_error_time * 1000),
      rttLast: ms(s.rtt_last),
      rttAvg: ms(s.rtt_avg),
      rttMax: ms(s.rtt_max),
      queueDepth: s.queue_depth,
      oldestQueued: ms(s.oldest_queued),
      bytesSent: s.bytes_sent,
      bytesReceived: s.bytes_received,
      crcErrors: s.crc_errors,
      badFrames: s.bad_frames,
    }
  }

  /**
   * The time each reply has to arrive whole, ms; null if the socket blocks forever. OPC UA has none (its `timeout`
   * option): it throws (kind `unsupported`). Never waits.
   */
  get socketTimeout(): number | null {
    return ms(sync(() => this.native.socketTimeout()))
  }

  /** Sets the socket timeout, ms, of the open connection too; null blocks forever (CIP and S7comm-plus only). */
  setSocketTimeout(timeout: number | null): Promise<void> {
    const seconds = timeout == null || !Number.isFinite(timeout) ? null : timeout / 1000
    return call(() => this.native.setSocketTimeout(seconds))
  }

  /** Zeroes the counters of {@link stats} and forgets the last error and reconnect cause. */
  resetStats(): void {
    sync(() => this.native.resetStats())
  }

  /** Reads one tag. A tag that fails has its `error` set; the promise rejects only when the whole call fails. */
  read(tag: string, options?: CallOptions): Promise<Tag>
  /** Reads several tags in as few requests as possible: one result per tag, in order. */
  read(tags: string[], options?: CallOptions): Promise<Tag[]>
  read(tags: string | string[], options?: CallOptions): Promise<Tag | Tag[]> {
    const names = typeof tags === 'string' ? [tags] : tags
    const results = withSignal(options?.signal, (token) => this.native.read(names, token))
    return typeof tags === 'string' ? results.then((r) => r[0]) : results
  }

  /** Writes one tag; the result's value is the value written. Writes are never sent twice. */
  write(tag: string, value: WriteValue, options?: CallOptions): Promise<Tag>
  /** Writes several tags, in order: `[[tag, value], ...]` or `{tag: value, ...}`; one result per tag. */
  write(items: Array<[string, WriteValue]> | Record<string, WriteValue>, options?: CallOptions): Promise<Tag[]>
  write(
    tagOrItems: string | Array<[string, WriteValue]> | Record<string, WriteValue>,
    valueOrOptions?: WriteValue | CallOptions,
    maybeOptions?: CallOptions,
  ): Promise<Tag | Tag[]> {
    if (typeof tagOrItems === 'string') {
      const tag = tagOrItems
      return withSignal(maybeOptions?.signal, (token) =>
        this.native.write([tag], [valueOrOptions as TagValue], token),
      ).then((r) => r[0])
    }
    const items = Array.isArray(tagOrItems) ? tagOrItems : Object.entries(tagOrItems)
    const options = valueOrOptions as CallOptions | undefined
    return withSignal(options?.signal, (token) =>
      this.native.write(
        items.map((i) => i[0]),
        items.map((i) => i[1] as TagValue),
        token,
      ),
    )
  }

  /**
   * Subscribes to `tags`: they are read every `interval` (packed with the driver's other reads) and the ones whose
   * value or error changed are delivered by the returned {@link Subscription}, as `changes` events and as an async
   * iterator. Close it to unsubscribe; closing the driver ends it too.
   */
  subscribe(tags: string | string[], options?: SubscribeOptions): Subscription {
    return new Subscription(this.native, typeof tags === 'string' ? [tags] : tags, options ?? {})
  }

  /** Adds a listener of connection changes. */
  on(event: 'connection', listener: (event: ConnectionEvent) => void): this
  on(event: string | symbol, listener: (...args: any[]) => void): this {
    return super.on(event, listener)
  }

  /** Adds a one-time listener of connection changes. */
  once(event: 'connection', listener: (event: ConnectionEvent) => void): this
  once(event: string | symbol, listener: (...args: any[]) => void): this {
    return super.once(event, listener)
  }
}

/**
 * A running subscription, from {@link Driver.subscribe}. Events: `changes` ({@link Changes}), `error` (the subscribe
 * itself failed, such as an OPC UA server refusing the subscription; `end` follows) and `end` (once, when it was
 * closed or its driver closed). The subscribe runs off the JavaScript thread, so its failure arrives as that event,
 * not as an exception. Also an async iterator of the same batches, whose next step rejects with such an error:
 *
 * ```ts
 * for await (const changes of plc.subscribe(['Speed', 'Count'], { interval: 100 })) { ... }
 * ```
 *
 * Leaving such a loop early (break, return, throw) closes the subscription. An open subscription keeps the process
 * alive, like a timer: close it when done.
 */
export class Subscription extends EventEmitter implements AsyncIterable<Changes> {
  /** The subscribed tags, in order. */
  readonly tags: readonly string[]
  private readonly handle: ReturnType<NativeDriver['subscribe']>
  private ended = false
  private failure: Error | null = null

  /** @internal */
  constructor(driver: NativeDriver, tags: string[], options: SubscribeOptions) {
    super()
    this.tags = [...tags]
    const interval = (options.interval ?? 1000) / 1000
    this.handle = sync(() =>
      driver.subscribe(this.tags as string[], interval, options.deadband ?? null, (c) => this.deliver(c)),
    )
  }

  private deliver(c: NativeChanges | string | null): void {
    if (c === null) {
      this.ended = true
      this.emit('end', this.failure)
      return
    }
    if (typeof c === 'string') {
      // the subscribe failed (it runs off the JavaScript thread); `end` follows with the error. `error` is emitted
      // only to its listeners: EventEmitter throws an `error` nobody listens to, and a refusal is no reason to crash
      this.failure = convertError(new Error(c)) as Error
      if (this.listenerCount('error') > 0) this.emit('error', this.failure)
      return
    }
    this.emit('changes', { time: new Date(c.time), results: c.results, dropped: c.dropped })
  }

  /** True once the subscription ended (closed, or its driver closed) and its last batch was delivered. */
  get closed(): boolean {
    return this.ended
  }

  /** Why the subscription failed (the server refused it, say), null if it did not. */
  get error(): Error | null {
    return this.failure
  }

  /** Unsubscribes; `end` follows the changes already on their way. */
  close(): void {
    this.handle.close()
  }

  /**
   * Adds a listener: `changes` with each batch, `error` if the subscribe failed, `end` once it ended (with the
   * failure, else null). Without an `error` listener a failure only ends the subscription: see `end` or `error`.
   */
  on(event: 'changes', listener: (changes: Changes) => void): this
  on(event: 'error', listener: (error: Error) => void): this
  on(event: 'end', listener: (error: Error | null) => void): this
  on(event: string | symbol, listener: (...args: any[]) => void): this {
    return super.on(event, listener)
  }

  /** Adds a one-time listener. */
  once(event: 'changes', listener: (changes: Changes) => void): this
  once(event: 'error', listener: (error: Error) => void): this
  once(event: 'end', listener: (error: Error | null) => void): this
  once(event: string | symbol, listener: (...args: any[]) => void): this {
    return super.once(event, listener)
  }

  /**
   * The batches from now on, until the subscription ends; leaving the loop early closes it. While the loop body is
   * busy the batches are not queued up: each tag keeps its latest result and the next batch's `dropped` counts the
   * ones replaced, as for `changes` listeners. A failed subscribe makes the next step throw.
   */
  [Symbol.asyncIterator](): AsyncIterator<Changes> {
    // what arrived since the last step: the latest result per tag
    let pending = new Map<string, Tag>()
    let time: Date | null = null
    let dropped = 0
    const waiting: { resolve: (r: IteratorResult<Changes>) => void; reject: (e: unknown) => void }[] = []
    let failed: unknown = this.failure
    let done = this.ended
    const take = (): Changes => {
      const c = { time: time as Date, results: [...pending.values()], dropped }
      pending = new Map()
      time = null
      dropped = 0
      return c
    }
    const detach = () => {
      this.off('changes', onChanges)
      this.off('error', onError)
      this.off('end', finish)
    }
    const finish = () => {
      done = true
      detach()
      for (const w of waiting.splice(0)) w.resolve({ value: undefined, done: true })
    }
    const onChanges = (c: Changes) => {
      for (const r of c.results) {
        if (pending.has(r.tag)) {
          pending.delete(r.tag) // re-inserted last: the batch keeps the order the latest changes came in
          dropped++
        }
        pending.set(r.tag, r)
      }
      dropped += c.dropped
      time = c.time
      const w = waiting.shift()
      if (w) w.resolve({ value: take(), done: false })
    }
    const onError = (e: unknown) => {
      const w = waiting.shift()
      if (w) w.reject(e)
      else failed = e
    }
    if (!done) {
      this.on('changes', onChanges)
      this.on('error', onError)
      this.on('end', finish)
    }
    return {
      next: () => {
        if (time !== null) return Promise.resolve({ value: take(), done: false })
        if (failed !== null) {
          const e = failed
          failed = null
          return Promise.reject(e)
        }
        if (done) return Promise.resolve({ value: undefined, done: true })
        return new Promise((resolve, reject) => waiting.push({ resolve, reject }))
      },
      return: () => {
        pending = new Map()
        time = null
        finish()
        this.close()
        return Promise.resolve({ value: undefined, done: true })
      },
    }
  }
}
