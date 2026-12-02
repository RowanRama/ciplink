/**
 * The class of a failed call: `comm` (connection or socket), `data` (a value that cannot be encoded, a reply that
 * cannot be decoded), `response` (the device returned an error reply), `request` (the request could not be built),
 * `invalid_argument`, `unsupported` (the driver kind has no such call), `cancelled` (cancelled while queued, never
 * sent) or `internal` (a bug in the native library).
 */
export type ErrorKind =
  | 'comm'
  | 'data'
  | 'response'
  | 'request'
  | 'invalid_argument'
  | 'unsupported'
  | 'cancelled'
  | 'internal'

/**
 * The kind of a communication failure, when it is known: connect, refused, dns, timeout, lost, not_connected,
 * reconnecting, closed, tls, protocol, queue_full, deadline, cancelled, internal or other.
 */
export type CommKind =
  | 'connect'
  | 'refused'
  | 'dns'
  | 'timeout'
  | 'lost'
  | 'not_connected'
  | 'reconnecting'
  | 'closed'
  | 'tls'
  | 'protocol'
  | 'queue_full'
  | 'deadline'
  | 'cancelled'
  | 'internal'
  | 'other'

/**
 * A whole call failed. A failure of one tag of a read or write is not thrown: it is that tag's `error`.
 *
 * ```ts
 * try { await plc.open() } catch (e) { if (e instanceof CiplinkError && e.kind === 'comm') ... }
 * ```
 */
export class CiplinkError extends Error {
  /** The class of the failure. */
  readonly kind: ErrorKind
  /** For `comm` and `cancelled` errors, the kind of the communication failure when it is known; else null. */
  readonly commKind: CommKind | null

  constructor(kind: ErrorKind, message: string, commKind: CommKind | null = null) {
    super(message)
    this.name = 'CiplinkError'
    this.kind = kind
    this.commKind = commKind
  }
}

const TAGGED = /^ciplink:([a-z_]+):([a-z_]*): ([\s\S]*)$/

/** The addon's tagged error (`ciplink:<kind>:<comm>: message`) as a CiplinkError; anything else unchanged. */
export function convertError(e: unknown): unknown {
  if (e instanceof Error && !(e instanceof CiplinkError)) {
    const m = TAGGED.exec(e.message)
    if (m) return new CiplinkError(m[1] as ErrorKind, m[3], (m[2] || null) as CommKind | null)
    // napi's own argument checks: a wrong type passed to the addon
    if ((e as { code?: string }).code === 'InvalidArg') return new CiplinkError('invalid_argument', e.message)
  }
  return e
}

/** Runs a native call, converting its error. */
export function sync<T>(f: () => T): T {
  try {
    return f()
  } catch (e) {
    throw convertError(e)
  }
}

/** Runs a native call that returns a promise (or throws at once), converting its error. */
export async function call<T>(f: () => Promise<T>): Promise<T> {
  try {
    return await f()
  } catch (e) {
    throw convertError(e)
  }
}
