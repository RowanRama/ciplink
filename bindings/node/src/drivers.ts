import { call, convertError, sync } from './errors'
import { type CallOptions, type CipOptions, Driver, type SessionOptions, toNative } from './driver'
import native, { type GenericMessage, type Tag } from './native'
import { Trend, type TrendOptions } from './extras'

export type { GenericMessage } from './native'

/** Options of {@link CipDriver.browsePort} and {@link CipDriver.scanPort}. */
export interface BrowseOptions {
  /** The addresses to probe; by default the port's own (its slots, or every host of an EtherNet/IP port's subnet, at most a /24). */
  nodes?: string[]
  /** Connections probing at once. Default 16. */
  workers?: number
}

/**
 * The calls of the CIP drivers ({@link LogixDriver}, {@link SlcDriver}, {@link CipDriver}): connection settings,
 * generic and raw messages, module identity and device browsing (like RSWho). A route is relative to the device at
 * the driver's IP address: "" is that device, "bp/3" the module in slot 3 of its backplane, "bp/2/enet/192.168.1.10"
 * a device behind the module in slot 2.
 */
export abstract class CipCommon extends Driver {
  /** The connection size of the next Forward Open. Never waits. */
  get connectionSize(): number {
    return sync(() => this.native.connectionSize())
  }

  /**
   * Sets the connection size of the next Forward Open (1 to 65535; above 511 uses a Large Forward Open). Only while
   * the CIP connection is closed: while open it rejects (kind `request`).
   */
  setConnectionSize(size: number): Promise<void> {
    return call(() => this.native.setConnectionSize(size))
  }

  /**
   * Sends a CIP generic message. The result's value is the reply data as a Buffer (null if none); a failed reply
   * status is the result's error.
   */
  genericMessage(message: GenericMessage): Promise<Tag> {
    return call(() => this.native.genericMessage(message))
  }

  /**
   * Sends a raw connected CIP message (service, request path and data, without the sequence count) over the current
   * CIP connection and returns the raw reply frame, encapsulation header included. It does not make the Forward
   * Open: a Logix `open` does, or send a connected generic message first.
   */
  sendConnected(message: Uint8Array): Promise<Buffer> {
    return call(() => this.native.sendConnected(Buffer.from(message)))
  }

  /** Sends a raw unconnected CIP message (SendRRData) and returns the raw reply frame. */
  sendUnconnected(message: Uint8Array): Promise<Buffer> {
    return call(() => this.native.sendUnconnected(Buffer.from(message)))
  }

  /** The identity of the module in backplane `slot` (product_name, serial, ...). */
  getModuleInfo(slot: number): Promise<Record<string, any>> {
    return call(() => this.native.getModuleInfo(slot))
  }

  /** The identity of the device at `route` (product_name, serial, ...). */
  getIdentity(route = ''): Promise<Record<string, any>> {
    return call(() => this.native.getIdentity(route))
  }

  /**
   * What the ciplink device at `route` runs (name, version, detail, summary, ciplink_version, assemblies,
   * connections), or null for any other device.
   */
  getApp(route = ''): Promise<Record<string, any> | null> {
    return call(() => this.native.getApp(route))
  }

  /** The ports of the device at `route`: number, type, type_name, name, address, ip, netmask and nodes. */
  getPorts(route = ''): Promise<Array<Record<string, any>>> {
    return call(() => this.native.getPorts(route))
  }

  /**
   * Probes every address on `port` of the device at `route`: objects with route, address, identity (null if
   * nothing answered), error and app, in address order. Each missing device may cost the bridge's ~4 s timeout.
   */
  browsePort(route: string, port: number, options?: BrowseOptions): Promise<Array<Record<string, any>>> {
    return call(() => this.native.browsePort(route, port, options?.nodes ?? null, options?.workers ?? 16))
  }

  /**
   * {@link browsePort}, calling `found` with each node as it answers (in any order). Resolves once the scan is
   * over; aborting `options.signal` stops it early (the promise then resolves). If `found` throws, the scan stops
   * and the promise rejects with that error.
   */
  scanPort(
    route: string,
    port: number,
    found: (node: Record<string, any>) => void,
    options?: BrowseOptions & CallOptions,
  ): Promise<void> {
    const token = new native.CancelToken()
    const signal = options?.signal
    const onAbort = () => token.cancel()
    signal?.addEventListener('abort', onAbort, { once: true })
    if (signal?.aborted) token.cancel()
    let thrown: { error: unknown } | null = null // what `found` threw: the scan stops and the promise rejects with it
    return new Promise<void>((resolve, reject) => {
      try {
        sync(() =>
          this.native.scanPort(route, port, options?.nodes ?? null, options?.workers ?? 16, token, (item) => {
            if (!item.end) {
              if (signal?.aborted || thrown) return
              try {
                found(item.node)
              } catch (error) {
                thrown = { error }
                token.cancel()
              }
              return
            }
            signal?.removeEventListener('abort', onAbort)
            if (thrown) {
              reject(thrown.error)
            } else if (item.error) {
              reject(convertError(new Error(item.error)))
            } else {
              resolve()
            }
          }),
        )
      } catch (e) {
        signal?.removeEventListener('abort', onAbort)
        throw e
      }
    })
  }
}

/** Options of {@link LogixDriver}. */
export interface LogixOptions extends CipOptions, SessionOptions {
  /** Upload the tag list and data types on open. Default true. */
  initTags?: boolean
  /** Also upload program-scoped tags. Default true. */
  initProgramTags?: boolean
  /** Only upload tags in this namespace (empty means all). */
  tagNamespaceFilter?: string
  /** Look tags up on first use instead of uploading the whole list. Default false. */
  lazyTags?: boolean
  /** A file to cache the uploaded tag list in. */
  tagCacheFile?: string | null
}

/** Options of {@link LogixDriver.tagList}. */
export interface TagListOptions {
  /** Controller tags (null, the default), all programs ("*") or one program. */
  program?: string | null
  /** The result replaces {@link LogixDriver.tags}. Default true. */
  cache?: boolean
  /** Keep only the tags whose name (without "Program:X.") starts with this. */
  tagNamespaceFilter?: string
}

/**
 * A ControlLogix / CompactLogix / Micro800 driver (pycomm3's LogixDriver). Tags are names such as "dint1",
 * "udt1.member", "ary[2]" or "ary[2]{3}" (three elements).
 *
 * ```ts
 * const plc = new LogixDriver('192.168.1.10/0')
 * await plc.open()
 * const speed = await plc.read('Line1.Speed')
 * await plc.write('Line1.Run', true)
 * await plc.close()
 * ```
 */
export class LogixDriver extends CipCommon {
  /** Makes the driver for `path` ("ip", "ip/slot", "ip:port" or a CIP route); it connects on {@link open}. */
  constructor(path: string, options?: LogixOptions) {
    super('logix', path, options)
  }

  /** The uploaded tag definitions, by tag name. Never waits. */
  tags(): Record<string, any> {
    return sync(() => this.native.tags())
  }

  /** The uploaded data type (UDT and AOI) definitions, by name. Never waits. */
  dataTypes(): Record<string, any> {
    return sync(() => this.native.dataTypes())
  }

  /** Controller information read on open (product name, revision, serial, programs, tasks, ...). Never waits. */
  info(): Record<string, any> {
    return sync(() => this.native.info())
  }

  /** Uploads the tag list (see {@link TagListOptions}). */
  tagList(options?: TagListOptions): Promise<Array<Record<string, any>>> {
    return call(() =>
      this.native.tagList(options?.program ?? null, options?.cache ?? true, options?.tagNamespaceFilter ?? ''),
    )
  }

  /** The definition of a tag or member, such as "udt1.dint". */
  tagInfo(tagName: string): Promise<Record<string, any>> {
    return call(() => this.native.tagInfo(tagName))
  }

  /** Reads the PLC clock: the result's value is a Date (millisecond precision); `microseconds` is the exact clock. */
  async getPlcTime(): Promise<Tag & { microseconds?: bigint }> {
    return withTime(await call(() => this.native.getPlcTime()))
  }

  /** Sets the PLC clock to `time`, or to this computer's clock. */
  async setPlcTime(time?: Date): Promise<Tag & { microseconds?: bigint }> {
    const us = time === undefined ? null : time.getTime() * 1000
    return withTime(await call(() => this.native.setPlcTime(us)))
  }

  /** Reads the controller program name. */
  async getPlcName(): Promise<string> {
    return (await call(() => this.native.getPlcName())) ?? ''
  }

  /** Reads the controller identity plus "keyswitch". */
  getPlcInfo(): Promise<Record<string, any>> {
    return call(() => this.native.getPlcInfo())
  }

  /** Reloads the tag list if the controller's tag table changed; true if it did. */
  checkTagTable(): Promise<boolean> {
    return call(() => this.native.checkTagTable())
  }

  /** The tag table version the tags were loaded at (5 numbers), or null if unknown. Never waits. */
  tagTableVersion(): number[] | null {
    return sync(() => this.native.tagTableVersion())
  }

  /**
   * Authenticates this connection for Description reads, with the bundled credentials or with a signed certificate
   * and its unencrypted PKCS #1 or PKCS #8 DER RSA private key. The result's value is true on success.
   */
  authenticateMetadata(certificate?: Uint8Array, privateKeyDer?: Uint8Array): Promise<Tag> {
    return call(() =>
      this.native.authenticateMetadata(
        certificate && Buffer.from(certificate),
        privateKeyDer && Buffer.from(privateKeyDer),
      ),
    )
  }

  /**
   * Reads tags like `read`, but reads a structure (or a range of an array) once instead of several of its members when
   * that is cheaper at the connection's size. `together` names structures whose requested members must come from one
   * reply, whatever it costs; if they cannot, those tags get an error.
   */
  readPlanned(tags: string[], together: string[] = []): Promise<Tag[]> {
    return call(() => this.native.readPlanned(tags, together))
  }

  /** Reads the Description of one tag; the value is the text. */
  async getTagDescription(tag: string, language = 0x7f, encoding = 'utf-8'): Promise<Tag> {
    return (await this.getTagDescriptions([tag], language, encoding))[0]
  }

  /** Reads the Descriptions of several tags (0x7F is the project's default language). */
  getTagDescriptions(tags: string[], language = 0x7f, encoding = 'utf-8'): Promise<Tag[]> {
    return call(() => this.native.getTagDescriptions(tags, language, encoding))
  }

  /**
   * Starts a controller-side trend: the controller samples `tags` (atomic tags, members or elements of up to 32
   * bits, or bits such as "Tag.3") every period, and the trend uploads them on a connection of its own. Close it to
   * stop it.
   */
  async trend(tags: string[], options?: TrendOptions): Promise<Trend> {
    return new Trend(await call(() => this.native.trend(tags, toNative(options))))
  }
}

function withTime(tag: Tag): Tag & { microseconds?: bigint } {
  const v = tag.value as { microseconds?: bigint | number } | null
  if (v && typeof v === 'object' && v.microseconds !== undefined) {
    const us = BigInt(v.microseconds)
    return { ...tag, value: new Date(Number(us / 1000n)) as unknown as Tag['value'], microseconds: us }
  }
  return tag
}

/** An SLC 500 / MicroLogix driver (PCCC), with addresses like "N7:0", "F8:1{4}" or "B3:0/2". */
export class SlcDriver extends CipCommon {
  /** Makes the driver for `path` ("ip", "ip:port" or a CIP route); it connects on {@link open}. */
  constructor(path: string, options?: CipOptions & SessionOptions) {
    super('slc', path, options)
  }

  /** Reads the processor type, e.g. "1747-L552"; null if unknown. */
  getProcessorType(): Promise<string | null> {
    return call(() => this.native.processorType())
  }

  /** Reads the data file directory: `{"N7": {elements, length}, ...}`. */
  getFileDirectory(): Promise<Record<string, { elements: number; length: number }>> {
    return call(() => this.native.fileDirectory())
  }

  /** Reads `count` records of data log queue `queue` (null where none was read). */
  getDatalogQueue(count: number, queue: number): Promise<Array<any>> {
    return call(() => this.native.datalogQueue(count, queue))
  }
}

/**
 * A plain CIP driver: generic messages, raw messages and browsing only; read, write and subscribe reject (kind
 * `unsupported`), and it has no session (no connection events, stats or reconnect).
 */
export class CipDriver extends CipCommon {
  /** Makes the driver for `path`; it connects on {@link open}. */
  constructor(path: string, options?: CipOptions) {
    super('cip', path, options)
  }

  /** Asks one device for its identity, without a session; null when it does not answer. */
  static listIdentity(path: string): Promise<Record<string, any> | null> {
    return call(() => native.listIdentity(path))
  }

  /** Broadcasts List Identity (UDP) and returns every device that answers. */
  static discover(broadcast?: string): Promise<Array<Record<string, any>>> {
    return call(() => native.discover(broadcast))
  }
}

/** Options of {@link ModbusDriver}. */
export interface ModbusOptions extends SessionOptions {
  /** The time each reply has to arrive, ms. Default 1000. */
  socketTimeout?: number
  /**
   * The map file (CSV, one row per tag: name, area, address, type, count, order, unit, scale, offset, units,
   * description, writable) that gives tag names, types and descriptions.
   */
  mapFile?: string
  /** The map as CSV text, instead of {@link mapFile}. */
  mapCsv?: string
  /** Most registers in one read, 1 to 125. Default 125. */
  maxRegisters?: number
  /** Most coils or discrete inputs in one read, 1 to 2000. Default 2000. */
  maxBits?: number
  /** Most unrequested registers or bits between two tags merged into one read. Default 8. */
  maxGap?: number
  /** Word order of tags without one. Default "ABCD". */
  wordOrder?: 'ABCD' | 'CDAB' | 'BADC' | 'DCBA'
  /** Always write with FC15/FC16, never FC05/FC06. Default false. */
  writeMultiple?: boolean
  /** A plain address the keep-alive reads instead of sending FC08. */
  keepAliveAddress?: string | null
}

/**
 * A Modbus TCP, RTU (serial) or RTU-over-TCP driver. Tag names come from the map file; anything else is a plain
 * address such as "hr100:float32", "co5" or "ir10{4}" (0-based protocol addresses: holding register 40001 is
 * "hr0"). Reads queued together are merged into the fewest Modbus requests.
 */
export class ModbusDriver extends Driver {
  /**
   * Makes the driver for `path`: "tcp://host[:port][?unit=N]", "rtu://PORT[?baud=..&parity=..&data=..&stop=..&unit=N]"
   * or "rtu+tcp://host[:port][?unit=N]" (port 502 and unit 1 by default). Keep-alive defaults to 30 s over TCP and
   * off for rtu://.
   */
  constructor(path: string, options?: ModbusOptions) {
    super('modbus', path, options)
  }

  /**
   * Reads Device Identification (FC43 / MEI 14) of `unit` (default: the path's unit): vendor_name, product_code,
   * revision, vendor_url, product_name, model_name, user_application_name. A device without it rejects (kind
   * `response`).
   */
  deviceInfo(unit?: number): Promise<Record<string, string | null>> {
    return call(() => this.native.deviceInfo(unit))
  }

  /** The map file's rows in file order (empty without a map). Never waits. */
  tags(): Array<Record<string, any>> {
    return sync(() => this.native.tags())
  }

  /** Sends one raw PDU (function code and data) and returns the reply PDU; an exception reply rejects (`response`). */
  sendPdu(pdu: Uint8Array, unit?: number): Promise<Buffer> {
    return call(() => this.native.sendPdu(Buffer.from(pdu), unit))
  }
}

/** Options of {@link S7Driver}. */
export interface S7Options extends SessionOptions {
  /** The time each reply has to arrive, ms. Default 5000. */
  socketTimeout?: number
  /** Rack of the CPU, 0 to 7. Default 0. */
  rack?: number
  /** Slot of the CPU, 0 to 31: 2 on an S7-300, 1 on an S7-1200 / S7-1500. Default 1. */
  slot?: number
  /** Connection type, the high byte of the remote TSAP: 1 PG (default), 2 OP, 3 S7 basic. */
  connectionType?: number
  /** The local TSAP. Default 0x0100. */
  localTsap?: number
  /** The remote TSAP instead of the one made of connection type, rack and slot. */
  remoteTsap?: number | null
  /** The PDU size asked for, 64 to 65535; the CPU answers with what it supports. Default 960. */
  pduSize?: number
  /** Most items in one request. Default 20. */
  maxItems?: number
}

/**
 * A classic S7comm driver (ISO-on-TCP) for S7-300 / S7-400, and S7-1200 / S7-1500 with PUT/GET access enabled
 * (optimized block access off). Tags are absolute addresses: "DB1.DBX0.0", "DB1.DBW2:INT", "DB1.DBD4:REAL{10}",
 * "MW10", "I0.1", "Q1.0", "DB2.DBB0:STRING[20]", "T5", "C3".
 */
export class S7Driver extends Driver {
  /** Makes the driver for `path` ("host" or "host:port", port 102 by default); it connects on {@link open}. */
  constructor(path: string, options?: S7Options) {
    super('s7', path, options)
  }

  /**
   * The CPU identity from its system status lists: order_number, firmware, module_type, module_name,
   * station_name, serial_number (null where the CPU gives none) and pdu_size.
   */
  getPlcInfo(): Promise<Record<string, any>> {
    return call(() => this.native.getPlcInfo())
  }

  /** The PDU size negotiated, 0 before the first open. Never waits. */
  get pduSize(): number {
    return sync(() => this.native.pduSize())
  }
}

/** Options of {@link S7PlusDriver}. */
export interface S7PlusOptions extends SessionOptions {
  /** The time each reply has to arrive, ms; null blocks forever. Default 10000. */
  socketTimeout?: number | null
  /** Browse the PLC's symbol table on open. Default true. */
  initTags?: boolean
  /**
   * The SHA-256 fingerprint of the PLC certificate to require, hex with or without ':'; default any certificate. A
   * mismatch makes open reject (kind `comm`); see {@link S7PlusDriver.certificateFingerprint}.
   */
  tlsFingerprint?: string | null
}

/**
 * A Siemens S7-1500 / S7-1200 driver over S7comm-plus with TLS (secure PG/HMI communication, S7-1500 firmware 2.9 and
 * later, S7-1200 4.5 and later). Tags are TIA style: "Line1.Conveyor.Speed", "Line1.Items[3]", I/Q/M PLC tags by their
 * bare name. Keep-alive defaults to 15 s.
 */
export class S7PlusDriver extends Driver {
  /** Makes the driver for `path` ("host" or "host:port", port 102 by default); it connects on {@link open}. */
  constructor(path: string, options?: S7PlusOptions) {
    super('s7plus', path, options)
  }

  /** Top-level tags (data blocks and I/Q/M PLC tags) by name. Empty before the first browse; never waits. */
  tags(): Record<string, any> {
    return sync(() => this.native.tags())
  }

  /** The structure types the tags use, by name. Never waits. */
  dataTypes(): Record<string, any> {
    return sync(() => this.native.dataTypes())
  }

  /** Every symbol as a flat list (members of structures expanded); browses first if needed. */
  tagList(): Promise<Array<Record<string, any>>> {
    return call(() => this.native.tagList(null, false, ''))
  }

  /** One name resolved, as a {@link tagList} entry; an unknown name rejects (kind `request`). */
  tagInfo(name: string): Promise<Record<string, any>> {
    return call(() => this.native.tagInfo(name))
  }

  /** CPU information: name, order_number, serial_number, firmware, project, protection_level, max_read, ... */
  getPlcInfo(): Promise<Record<string, any>> {
    return call(() => this.native.getPlcInfo())
  }

  /** The CPU name, null if it has none. */
  getPlcName(): Promise<string | null> {
    return call(() => this.native.getPlcName())
  }

  /** "AB:CD:..." (SHA-256) of the certificate the PLC presented at the latest TLS handshake, null before one. */
  get certificateFingerprint(): string | null {
    return sync(() => this.native.certificateFingerprint())
  }

  /** Browses the symbol table again; true if the tags or types changed. */
  refreshTags(): Promise<boolean> {
    return call(() => this.native.refreshTags())
  }

  /** The number of browses whose result differed; it changes when the tags or types change. Never waits. */
  get tagsVersion(): number {
    return sync(() => this.native.tagsVersion())
  }
}

/** Options of {@link OpcUaDriver}. */
export interface OpcUaOptions extends SessionOptions {
  /** The timeout of each request, and of connecting, ms. Default 10000. */
  timeout?: number
  /** Default "None". */
  securityPolicy?: 'None' | 'Basic256Sha256' | 'Aes128_Sha256_RsaOaep' | 'Aes256_Sha256_RsaPss'
  /** Default "None". */
  securityMode?: 'None' | 'Sign' | 'SignAndEncrypt'
  /** User name of a username/password identity; anonymous without. */
  username?: string | null
  /** Password of {@link username}. */
  password?: string | null
  /** The client certificate (DER or PEM), absolute or relative to {@link pkiDir}; default a self-signed one. */
  certificatePath?: string | null
  /** The private key (PEM) of {@link certificatePath}; set both or neither. */
  privateKeyPath?: string | null
  /** The PKI directory; default per user ("ciplink/opcua-pki" in %LOCALAPPDATA%, or $XDG_DATA_HOME / ~/.local/share). */
  pkiDir?: string | null
  /**
   * Development only: accept any server certificate unchecked. False (the default) requires it in pkiDir/trusted and
   * valid; an unknown one is refused and kept in pkiDir/rejected, from where moving it to trusted trusts it.
   */
  trustServerCerts?: boolean
}

/**
 * An OPC UA client. Tags are NodeId strings: "ns=2;s=Line1.Speed", "i=2258", "nsu=urn:example;s=Line1.Speed"; a
 * result's type is the OPC UA built-in type name ("Double", "Int32[3]"). Subscriptions are OPC UA monitored items:
 * the server reports changes.
 */
export class OpcUaDriver extends Driver {
  /** Makes the client for `url` ("opc.tcp://host:port/path", port 4840 by default); it connects on {@link open}. */
  constructor(url: string, options?: OpcUaOptions) {
    super('opcua', url, options)
  }

  /** The children of `node` ("i=85", the Objects folder, to start): node_id, browse_name, display_name, node_class, data_type. */
  browse(node = 'i=85'): Promise<Array<Record<string, any>>> {
    return call(() => this.native.browse(node))
  }
}
