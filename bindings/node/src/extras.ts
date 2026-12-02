import { EventEmitter } from 'node:events'
import { call, sync } from './errors'
import native, { type AdapterConfig, type NativeAdapter, type NativeServer, type NativeTrend, type TagValue } from './native'

export type { AdapterConfig } from './native'

// ------------------------------------------------------------------------------------------------ trend

/** Options of {@link LogixDriver.trend}. Durations in ms. */
export interface TrendOptions {
  /** Sample period, ms (whole microseconds); controllers accept 1 ms or more. Default 10. */
  period?: number
  /** Samples kept until {@link Trend.read}; when full the oldest are dropped. Default 4096. */
  capacity?: number
  /** Stop sampling after this long; default runs until the trend is closed. */
  duration?: number | null
}

/** A pen of a trend: the tag and the type sampled ("BOOL" for a bit or a BOOL array element). */
export interface TrendPen {
  tag: string
  type: string
}

/** One sample of every pen of a trend. */
export interface TrendSample {
  /** Controller time of the sample (millisecond precision). */
  time: Date
  /** Controller time of the sample, microseconds since 1970 UTC. */
  timestampUs: number
  /** Time since the trend started, microseconds. */
  elapsedUs: number
  /** One value per pen, in pen order. */
  values: TagValue[]
}

/**
 * A running controller-side trend, from {@link LogixDriver.trend}: the controller samples the pens every period
 * into its trend buffer and a worker thread uploads them on a connection of its own.
 */
export class Trend {
  /** The pens, in the order of the sample values. */
  readonly pens: readonly TrendPen[]
  /** Controller time the trend started, microseconds since 1970 UTC. */
  readonly startTimeUs: number

  /** @internal */
  constructor(private readonly native: NativeTrend) {
    const info = native.info()
    this.pens = info.pens
    this.startTimeUs = info.startTimeUs
  }

  /** True until the trend is closed, its duration is over, or it failed. */
  get running(): boolean {
    return this.native.info().running
  }

  /** Samples uploaded so far, including dropped ones. */
  get received(): number {
    return this.native.info().received
  }

  /** Samples dropped because `capacity` samples were waiting to be read. */
  get dropped(): number {
    return this.native.info().dropped
  }

  /** Why the trend failed, null if it has not. */
  get error(): string | null {
    return this.native.info().error
  }

  /**
   * Takes the samples uploaded since the last read, oldest first. Once the trend failed and every sample was taken,
   * throws its error. Never waits.
   */
  read(): TrendSample[] {
    return sync(() => this.native.read()).map((s) => ({
      time: new Date(s.timestampUs / 1000),
      timestampUs: s.timestampUs,
      elapsedUs: s.elapsedUs,
      values: s.values,
    }))
  }

  /** Stops the trend and waits for its cleanup; the samples uploaded until then can still be read. */
  close(): Promise<void> {
    return call(() => this.native.close())
  }
}

// ------------------------------------------------------------------------------------------------ tag server

/** Options of {@link TagServer.start}. */
export interface TagServerOptions {
  /** Serve simulated values from each PLC's `mock_tags` file. Default false. */
  mock?: boolean
  /** Override the config's host. */
  host?: string
  /** Override the config's port (0 picks a free port). */
  port?: number
}

/**
 * A tag server (see ciplink-server) running in this process on threads of its own: it owns the PLC connections of
 * a config file and serves tag values to web apps over a WebSocket. A running server keeps the process alive: stop
 * it when done.
 */
export class TagServer {
  /** Keeps the event loop (and so the process) alive until {@link stop}. */
  private keepAlive: ReturnType<typeof setInterval> | null = setInterval(() => {}, 2 ** 30)

  /** @internal */
  private constructor(private readonly native: NativeServer) {}

  /** Starts the server of a config file (the TOML of `ciplink-server run --config`) once it listens. */
  static async start(configPath: string, options?: TagServerOptions): Promise<TagServer> {
    const server = await call(() =>
      native.startServer(configPath, options?.mock ?? false, options?.host, options?.port),
    )
    return new TagServer(server)
  }

  /** The address the server listens on, e.g. "127.0.0.1:8765". */
  get address(): string {
    return this.native.address
  }

  /**
   * Stops the server and waits for it: pressed momentary buttons are released, the PLC connections closed and the
   * audit log flushed.
   */
  stop(): Promise<void> {
    if (this.keepAlive) clearInterval(this.keepAlive)
    this.keepAlive = null
    return call(() => this.native.stop())
  }
}

// ------------------------------------------------------------------------------------------------ adapter

/** A class 1 connection of an {@link Adapter}; RPIs in ms. */
export interface AdapterConnection {
  kind: string
  originator: string
  oTRpi: number
  tORpi: number
  input: number
  inputSize: number
  output: number | null
  outputSize: number
  multicast: boolean
  oTId: number
  tOId: number
}

/**
 * An event of an {@link Adapter}: `opened`, `closed` or `timed_out` with the connection; `output` with the instance
 * (sent once until {@link Adapter.output} reads it); `config` with the instance and its data.
 */
export type AdapterEvent =
  | { event: 'opened' | 'closed' | 'timed_out'; connection: AdapterConnection }
  | { event: 'output'; instance: number }
  | { event: 'config'; instance: number; data: Buffer }

/**
 * ciplink as an EtherNet/IP I/O device that a Logix controller finds in RSWho and owns in its I/O tree. The I/O
 * runs on the library's threads, so a slow application never makes a packet late. It needs TCP/UDP 44818 and UDP
 * 2222 of its address to itself (or ports 0 to pick free ones).
 *
 * Events: `event` ({@link AdapterEvent}) and `end` (once stopped). A running adapter keeps the process alive, like a
 * server: stop it when done.
 */
export class Adapter extends EventEmitter {
  private readonly native: NativeAdapter

  /** Starts the adapter: binds its ports and starts its I/O threads. Throws (`request`) for a config it refuses, (`comm`) for a port that is taken. */
  constructor(config: AdapterConfig) {
    super()
    this.native = sync(() =>
      native.startAdapter(config, (e) => {
        if (e.end) {
          this.emit('end')
        } else {
          if (e.event === 'config') e.data = Buffer.from(e.data)
          this.emit('event', e as AdapterEvent)
        }
      }),
    )
  }

  /** "ip:port" of explicit messages and ListIdentity. */
  get address(): string {
    return this.native.address
  }

  /** "ip:port" of class 1 I/O. */
  get ioAddress(): string {
    return this.native.ioAddress
  }

  /** Sets an input assembly's data, sent in the next T->O packets; shorter data leaves the rest zero. */
  setInput(instance: number, data: Uint8Array): void {
    sync(() => this.native.setInput(instance, Buffer.from(data)))
  }

  /** An input assembly's current data. */
  input(instance: number): Buffer {
    return sync(() => this.native.input(instance))
  }

  /** An output assembly's latest data and the controller's run bit (false before the first packet and after the owner left). */
  output(instance: number): { data: Buffer; run: boolean } {
    return sync(() => this.native.output(instance))
  }

  /** A configuration assembly's data, as the last Forward Open with data sent it. */
  config(instance: number): Buffer {
    return sync(() => this.native.config(instance))
  }

  /** The open class 1 connections. */
  connections(): AdapterConnection[] {
    return sync(() => this.native.connections())
  }

  /** Sets the application's status text that device browsers show, e.g. "station 2". */
  setDetail(detail: string): void {
    sync(() => this.native.setDetail(detail))
  }

  /** I/O timing counters: produced packets, late ones (1 ms or more) and maxLate (ms). */
  stats(): { produced: number; late: number; maxLate: number } {
    return sync(() => this.native.stats())
  }

  /** Stops the adapter; `end` follows. Later calls throw. */
  stop(): Promise<void> {
    return call(() => this.native.stop())
  }

  /** Adds a listener: `event` with each adapter event, `end` once stopped. */
  on(event: 'event', listener: (event: AdapterEvent) => void): this
  on(event: 'end', listener: () => void): this
  on(event: string | symbol, listener: (...args: any[]) => void): this {
    return super.on(event, listener)
  }
}

// ------------------------------------------------------------------------------------------------ log

/** A log level, from least to most verbose. */
export enum LogLevel {
  Off = 0,
  /** Failures. */
  Error = 1,
  /** Something went wrong and was handled: a lost link, a failed reconnect attempt, a full queue. */
  Warn = 2,
  /** Connections opened and closed, connection state changes. */
  Info = 3,
  /** Details of each request; with the option `hexDump`, every frame as hex (target "ciplink::traffic"). */
  Debug = 4,
  /** The most verbose: every packet. */
  Trace = 5,
}

/**
 * Passes the native library's log records at `level` or more severe to `callback` (level, target, message), for
 * the whole process and every driver; null turns logging off. The target is the Rust module, such as
 * "ciplink::session", or "ciplink::traffic" for the hex dump of the option `hexDump`. The callback runs on the
 * JavaScript thread, after the record was logged, and never keeps the process alive.
 */
export function setLogCallback(
  callback: ((level: LogLevel, target: string, message: string) => void) | null,
  level: LogLevel = LogLevel.Info,
): void {
  sync(() =>
    native.setLogCallback(callback && ((r) => callback(r.level as LogLevel, r.target, r.message)), callback ? level : 0),
  )
}

/** The version of the native library. */
export function version(): string {
  return native.version()
}

