// The Logix, SLC and plain CIP drivers against the Logix and SLC simulators: values, errors, the session (promises,
// packing, cancel, subscriptions, connection events, stats, queue limits), browsing, trends and the log.
import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'
import { createRequire } from 'node:module'
import { join } from 'node:path'
import { after, before, describe, test } from 'node:test'
import { setFlagsFromString } from 'node:v8'
import { runInNewContext } from 'node:vm'
import { Worker } from 'node:worker_threads'
import { repo, startSim, waitFor } from './sim.mjs'

const require = createRequire(import.meta.url)
const ciplink = require('../dist/index.js')
const { CipDriver, CiplinkError, LogixDriver, LogLevel, SlcDriver, setLogCallback } = ciplink
const { WRAPPER_ABI_VERSION, checkAbi } = require('../dist/native.js')

let logix
let slc
before(async () => {
  logix = await startSim('example_controller.json')
  slc = await startSim('example_slc.json')
})
after(() => {
  logix.stop()
  slc.stop()
})

async function openPlc(options) {
  const plc = new LogixDriver(logix.address, options)
  await plc.open()
  return plc
}

/** Runs `body` with every reply of the Logix simulator delayed by `ms`, then clears the fault. */
async function withDelay(ms, body) {
  await logix.command({ cmd: 'fault', fault: { delay_ms: ms } })
  try {
    await body()
  } finally {
    await logix.command({ cmd: 'clear_faults' })
  }
}

const rejectsWith = (promise, kind) =>
  assert.rejects(promise, (e) => {
    assert.ok(e instanceof CiplinkError, `not a CiplinkError: ${e}`)
    assert.equal(e.kind, kind, e.message)
    return true
  })

describe('values', () => {
  test('open connects and close disconnects', async () => {
    const plc = new LogixDriver(logix.address)
    assert.equal(plc.connected, false)
    await plc.open()
    assert.equal(plc.connected, true)
    await plc.close()
    assert.equal(plc.connected, false)
    await plc.open()
    assert.equal(plc.connected, true)
    await plc.close()
  })

  test('atomic reads are typed: 64-bit integers as bigint', async () => {
    const plc = await openPlc()
    const r = await plc.read(['dint1', 'sint1', 'lint1', 'ulint1', 'real1', 'lreal1'])
    assert.equal(r.length, 6)
    for (const t of r) assert.ok(t.ok, t.error?.message)
    assert.deepEqual(r[0], { ok: true, tag: 'dint1', value: 2147483647, type: 'DINT', error: null })
    assert.equal(typeof r[1].value, 'number')
    assert.equal(typeof r[2].value, 'bigint')
    assert.equal(typeof r[3].value, 'bigint')
    assert.equal(r[3].type, 'ULINT')
    assert.equal(typeof r[4].value, 'number')
    await plc.close()
  })

  test('writes then reads back, one or many', async () => {
    const plc = await openPlc()
    assert.ok((await plc.write('dint1', 1234)).ok)
    assert.ok((await plc.write('real1', 0.5)).ok)
    assert.ok((await plc.write('lint1', -9000000000n)).ok)
    assert.ok((await plc.write('lreal1', 2)).ok)
    assert.equal((await plc.read('dint1')).value, 1234)
    assert.equal((await plc.read('real1')).value, 0.5)
    assert.equal((await plc.read('lint1')).value, -9000000000n)
    assert.equal((await plc.read('lreal1')).value, 2)
    const batch = await plc.write([
      ['dint1', 7],
      ['int1', -1234],
    ])
    assert.deepEqual(
      batch.map((t) => [t.tag, t.ok]),
      [
        ['dint1', true],
        ['int1', true],
      ],
    )
    const byObject = await plc.write({ dint1: 8, int1: -1234 })
    assert.deepEqual(
      byObject.map((t) => t.tag),
      ['dint1', 'int1'],
    )
    await plc.close()
  })

  test('arrays, structures, strings and bits', async () => {
    const plc = await openPlc()
    assert.equal((await plc.read('dint_ary[1]{3}')).value.length, 3)
    assert.ok((await plc.write('dint_ary[0]{2}', [7, 8])).ok)
    assert.deepEqual((await plc.read('dint_ary[0]{2}')).value, [7, 8])

    const udt = await plc.read('udt1')
    assert.equal(udt.type, 'AtomicUDT')
    assert.deepEqual(Object.keys(udt.value), ['bool', 'sint', 'int', 'dint', 'lint', 'real'])
    assert.ok((await plc.write('udt1', { bool: false, sint: 1, int: 2, dint: 3, lint: 4n, real: 0.25 })).ok)
    assert.equal((await plc.read('udt1.real')).value, 0.25)
    assert.equal((await plc.read('udt1.dint')).value, 3)

    assert.equal((await plc.read('str1')).value, 'Hello Logix')
    assert.ok((await plc.write('str20', 'hi there')).ok)
    assert.equal((await plc.read('str20')).value, 'hi there')
    const tooLong = await plc.write('str20', 'x'.repeat(30))
    assert.equal(tooLong.ok, false)
    assert.equal(tooLong.error.kind, 'bad_value')

    assert.equal((await plc.read('bool1')).value, true)
    assert.ok((await plc.write('dint_ary[5].3', true)).ok)
    assert.equal((await plc.read('dint_ary[5].3')).value, true)
    assert.ok((await plc.write('dint_ary[5].3', false)).ok)
    await plc.close()
  })

  test('per-tag errors are data; whole-call failures are CiplinkErrors', async () => {
    const plc = await openPlc()
    const [missing, ok] = await plc.read(['no_such_tag', 'int1'])
    assert.equal(missing.ok, false)
    assert.equal(missing.error.kind, 'not_found')
    assert.equal(missing.value, null)
    assert.ok(ok.ok)
    assert.equal((await plc.write('sint1', 1000)).error.kind, 'bad_value')
    await rejectsWith(plc.write('dint1', () => 1), 'invalid_argument')
    await rejectsWith(plc.write('lint1', 2n ** 70n), 'invalid_argument')
    await plc.close()

    assert.throws(
      () => new LogixDriver('127.0.0.1', { connectionSize: -5 }),
      (e) => e instanceof CiplinkError && e.kind === 'invalid_argument',
    )
    const refused = new LogixDriver('127.0.0.1:1', { socketTimeout: 1000, reconnect: false })
    await assert.rejects(refused.open(), (e) => e.kind === 'comm' && e.message.length > 0)
    await rejectsWith(new CipDriver(logix.address).read('dint1'), 'unsupported')
  })

  test('tags, tag list, info and data types', async () => {
    const plc = await openPlc()
    assert.equal(plc.tags().dint1.data_type, 'DINT')
    assert.ok((await plc.tagList({ cache: false })).length > 0)
    assert.equal(plc.info().product_name, '1756-SIM/A')
    assert.equal((await plc.tagInfo('udt1.dint')).data_type, 'DINT')
    assert.ok('AtomicUDT' in plc.dataTypes())
    const program = await plc.tagList({ program: 'MainProgram', cache: false })
    assert.ok(program.length > 0 && program.every((t) => t.tag_name.startsWith('Program:MainProgram.')))
    const filtered = await plc.tagList({ cache: false, tagNamespaceFilter: 'dint' })
    assert.ok(filtered.length > 0 && filtered.every((t) => t.tag_name.startsWith('dint')))
    await plc.close()
  })

  test('PLC clock round trips as a Date; name, info, module, tag table, descriptions', async () => {
    const plc = await openPlc()
    const when = new Date(Date.UTC(2023, 10, 14, 22, 13, 20))
    assert.ok((await plc.setPlcTime(when)).ok)
    const t = await plc.getPlcTime()
    assert.ok(t.ok, t.error?.message)
    assert.ok(t.value instanceof Date && t.value >= when)
    assert.equal(typeof t.microseconds, 'bigint')
    assert.equal(await plc.getPlcName(), 'SimPLC')
    assert.equal((await plc.getPlcInfo()).keyswitch, 'REMOTE RUN')
    assert.equal((await plc.getModuleInfo(1)).product_name, '1756-EN2T/D')
    assert.equal(plc.tagTableVersion().length, 5)
    assert.equal(await plc.checkTagTable(), false)
    assert.equal((await plc.getTagDescription('dint1')).tag, 'dint1.@Description')
    assert.equal((await plc.getTagDescriptions(['dint1', 'int1'])).length, 2)
    const auth = await plc.authenticateMetadata()
    assert.deepEqual([auth.ok, auth.value], [true, true])
    await plc.close()
  })

  test('a planned read gives what a read gives', async () => {
    const plc = await openPlc()
    const tags = ['udt1.dint', 'udt1.real']
    const plain = await plc.read(tags)
    assert.deepEqual(await plc.readPlanned(tags), plain)
    assert.deepEqual(await plc.readPlanned(tags, ['udt1']), plain)
    assert.equal((await plc.readPlanned(['dint1'], ['dint1']))[0].ok, false)
    await plc.close()
  })

  test('metadata authentication with caller credentials', async () => {
    const fixture = JSON.parse(
      readFileSync(join(repo, 'crates', 'ciplink', 'tests', 'fixtures', 'logix_descriptions.json'), 'utf8'),
    )
    const cert = Buffer.from(fixture.credentials.certificate, 'hex')
    const key = Buffer.from(fixture.credentials.key, 'hex')
    const plc = await openPlc()
    const t = await plc.authenticateMetadata(cert, key)
    assert.deepEqual([t.ok, t.tag, t.value], [true, 'metadata_authentication', true])
    await rejectsWith(plc.authenticateMetadata(cert, key.subarray(0, 10)), 'request')
    await plc.close()
  })

  test('generic messages give reply bytes as a Buffer; raw sends give frames', async () => {
    const plc = await openPlc()
    const t = await plc.genericMessage({
      service: 0x0e,
      classCode: 1,
      instance: 1,
      attribute: 3,
      connected: false,
      name: 'product_code',
    })
    assert.ok(t.ok, t.error?.message)
    assert.equal(t.tag, 'product_code')
    assert.deepEqual(t.value, Buffer.from([0xa6, 0x00]))
    assert.equal((await CipDriver.listIdentity(logix.address)).product_name, '1756-SIM/A')

    const request = Buffer.from([0x0e, 0x03, 0x20, 0x01, 0x24, 0x01, 0x30, 0x03])
    const u = await plc.sendUnconnected(request)
    assert.equal(u[0], 0x6f)
    const c = await plc.sendConnected(request)
    assert.equal(c[0], 0x70)
    await plc.close()
    await rejectsWith(plc.sendUnconnected(request), 'comm')
  })

  test('connection size changes only while closed; socket timeout', async () => {
    const plc = new LogixDriver(logix.address)
    assert.equal(plc.connectionSize, 4000)
    await plc.setConnectionSize(500)
    assert.equal(plc.connectionSize, 500)
    await rejectsWith(plc.setConnectionSize(0), 'invalid_argument')
    await plc.open()
    assert.equal((await plc.read('big_ary{2000}')).value.length, 2000)
    await rejectsWith(plc.setConnectionSize(4000), 'request')
    await plc.close()
    await plc.setConnectionSize(4000)

    const s = new SlcDriver(slc.address, { socketTimeout: 3000 })
    assert.equal(s.socketTimeout, 3000)
    await s.setSocketTimeout(null)
    assert.equal(s.socketTimeout, null)
    await s.open()
    await s.setSocketTimeout(2500)
    assert.equal(s.socketTimeout, 2500)
    assert.ok((await s.read('N7:0')).ok)
    await s.close()
  })

  test('the addon has the wrapper ABI and a mismatch says so', () => {
    assert.equal(WRAPPER_ABI_VERSION, 2)
    assert.throws(
      () => checkAbi(3, 2),
      (e) => e.kind === 'unsupported' && e.message.includes('ABI version 3'),
    )
    assert.match(ciplink.version(), /^\d+\.\d+\.\d+/)
  })
})

describe('session', () => {
  test('a dropped driver is garbage-collected, connection listener and all', async () => {
    setFlagsFromString('--expose-gc')
    const gc = runInNewContext('gc')
    let finalized = 0
    const registry = new FinalizationRegistry(() => finalized++)
    ;(() => {
      for (let i = 0; i < 10; i++) {
        const plc = new LogixDriver(logix.address)
        plc.on('connection', () => {})
        registry.register(plc, i)
      }
    })()
    await waitFor(() => {
      gc()
      return finalized === 10
    }, 'the drivers to be collected')
  })

  test('reads return promises at once and concurrent reads are packed', async () => {
    const plc = await openPlc()
    await plc.write({ uint1: 11, usint1: 22 })
    await withDelay(50, async () => {
      const before = await logix.command({ cmd: 'requests' })
      let settled = 0
      const reads = []
      for (let i = 0; i < 40; i++) {
        const p = i % 2 === 0 ? plc.read(['uint1']) : plc.read(['usint1', 'uint1'])
        p.then(() => settled++)
        reads.push(p)
      }
      await new Promise((resolve) => setImmediate(resolve))
      assert.equal(settled, 0, 'a read settled before the simulator answered')
      const results = await Promise.all(reads)
      results.forEach((r, i) => assert.deepEqual(r.map((t) => t.value), i % 2 === 0 ? [11] : [22, 11]))
      const sent = (await logix.command({ cmd: 'requests' })) - before
      assert.ok(sent < 40, `40 reads queued together took ${sent} requests`)
    })
    await plc.close()
  })

  test('a write queued before a read is read back', async () => {
    const plc = await openPlc()
    for (let value = 1; value <= 3; value++) {
      const write = plc.write({ uint1: value, usint1: value + 10 })
      const read = plc.read(['uint1', 'usint1'])
      assert.ok((await write).every((t) => t.ok))
      assert.deepEqual((await read).map((t) => t.value), [value, value + 10])
    }
    await plc.close()
  })

  test('aborting rejects with the signal reason; a queued write is never sent', async () => {
    const plc = await openPlc()
    const before = (await plc.read('dint_ary[6]')).value
    await withDelay(2000, async () => {
      const sent = await logix.command({ cmd: 'requests' })
      const read = plc.read(['dint1'])
      await waitFor(async () => (await logix.command({ cmd: 'requests' })) > sent, 'the read to reach the simulator')
      // the read is in flight (held by the delay), so the write waits in the queue behind it
      const controller = new AbortController()
      const write = plc.write('dint_ary[6]', before + 1, { signal: controller.signal })
      controller.abort()
      await assert.rejects(write, { name: 'AbortError' })
      assert.ok((await read)[0].ok)
      await assert.rejects(plc.read('dint1', { signal: AbortSignal.abort() }), { name: 'AbortError' })
    })
    assert.equal((await plc.read('dint_ary[6]')).value, before)
    await plc.close()
  })

  test('subscriptions deliver only the changed tags, as events and as an async iterator', async () => {
    const plc = await openPlc()
    await plc.write({ uint1: 100, usint1: 200 })
    const sub = plc.subscribe(['uint1', 'usint1'], { interval: 50 })
    assert.deepEqual(sub.tags, ['uint1', 'usint1'])
    const batches = []
    sub.on('changes', (c) => batches.push(c))
    await waitFor(() => batches.length >= 1, 'the first batch')
    assert.deepEqual(batches[0].results.map((t) => t.value), [100, 200])
    assert.ok(batches[0].time instanceof Date)
    assert.equal(batches[0].dropped, 0)
    await plc.write('uint1', 101)
    await waitFor(() => batches.length >= 2, 'the change')
    assert.deepEqual(batches[1].results.map((t) => [t.tag, t.value]), [['uint1', 101]])
    const ended = new Promise((resolve) => sub.once('end', resolve))
    sub.close()
    await ended
    assert.equal(sub.closed, true)

    await plc.write('uint1', 1)
    const seen = []
    for await (const c of plc.subscribe('uint1', { interval: 50 })) {
      seen.push(c.results[0].value)
      if (seen.length === 1) await plc.write('uint1', 2)
      else await plc.close() // ends the subscription: the loop completes instead of waiting forever
    }
    assert.deepEqual(seen, [1, 2])
  })

  test('a busy JavaScript thread gets the latest value and a drop count, not a backlog of batches', async () => {
    const plc = await openPlc()
    const tag = 'udint1'
    const original = (await plc.read(tag)).value
    await plc.write(tag, 0)
    const sub = plc.subscribe(tag, { interval: 10 })
    const batches = []
    sub.on('changes', (c) => batches.push(c))
    await waitFor(() => batches.length === 1, 'the first value')

    // a worker thread keeps changing the tag while this thread is blocked: flags are [writes, stop, stopped]
    const flags = new Int32Array(new SharedArrayBuffer(12))
    const worker = new Worker(
      `const { workerData: d, parentPort } = require('node:worker_threads')
      const flags = new Int32Array(d.flags)
      ;(async () => {
        const w = new (require(d.lib).LogixDriver)(d.address)
        await w.open()
        parentPort.postMessage('ready')
        for (let v = 1; !Atomics.load(flags, 1); v++) {
          await w.write(d.tag, v)
          Atomics.store(flags, 0, v)
        }
        await w.close()
        Atomics.store(flags, 2, 1)
      })()`,
      {
        eval: true,
        workerData: { lib: join(repo, 'bindings', 'node', 'dist', 'index.js'), address: logix.address, tag, flags: flags.buffer },
      },
    )
    await new Promise((resolve) => worker.once('message', resolve))
    // 30 polls while the values change (bounded, so a stuck poll fails instead of hanging)
    const polled = plc.stats().replies
    const end = Date.now() + 10000
    while ((plc.stats().replies < polled + 30 || Atomics.load(flags, 0) < 30) && Date.now() < end) {}
    const blocked = { polls: plc.stats().replies - polled, writes: Atomics.load(flags, 0) }
    Atomics.store(flags, 1, 1)
    while (!Atomics.load(flags, 2) && Date.now() < end + 5000) {}
    assert.ok(blocked.polls >= 30 && blocked.writes >= 30, JSON.stringify(blocked))
    await worker.terminate()

    await plc.write(tag, 4000000000)
    await waitFor(() => batches.at(-1).results[0].value === 4000000000, 'the last write')
    const later = batches.slice(1)
    assert.ok(later.length < 10, `${later.length} batches after the block`)
    assert.ok(
      later.reduce((n, c) => n + c.dropped, 0) > 0,
      'changes replaced while the thread was blocked are counted',
    )
    sub.close()
    await plc.write(tag, original)
    await plc.close()
  })

  test('leaving a for-await loop early closes the subscription', async () => {
    const plc = await openPlc()
    const sub = plc.subscribe(['uint1'], { interval: 50 })
    const ended = new Promise((resolve) => sub.once('end', resolve))
    for await (const c of sub) {
      assert.equal(c.results.length, 1)
      break
    }
    await ended
    await plc.close()
  })

  test('connection events report a lost link and the reconnect', async () => {
    const events = []
    const plc = new LogixDriver(logix.address, { reconnectMin: 20 })
    plc.on('connection', (e) => events.push(e))
    assert.equal(plc.connectionState, 'closed')
    await plc.open()
    await waitFor(() => events.length >= 1, 'connected')
    assert.deepEqual(events[0], { event: 'connected' })
    assert.equal(plc.connectionState, 'connected')

    await logix.command({ cmd: 'fault', fault: { close_connections: true } })
    await rejectsWith(plc.read('uint1'), 'comm')
    await waitFor(() => events.length >= 4, 'disconnected, reconnecting, connected')
    assert.equal(events[1].event, 'disconnected')
    assert.equal(events[1].commKind, 'lost')
    assert.ok(events[1].error)
    assert.deepEqual([events[2].event, events[2].attempt, events[2].delay], ['reconnecting', 1, 20])
    assert.equal(events[2].error, events[1].error)
    assert.equal(events[3].event, 'connected')
    await waitFor(() => plc.connectionState === 'connected', 'connected state')
    assert.ok((await plc.read('uint1')).ok)
    await plc.close()
    assert.equal(plc.connectionState, 'closed')
  })

  test('stats count requests, a timeout and a reconnect', async () => {
    const plc = await openPlc({ socketTimeout: 300, reconnectMin: 20 })
    assert.ok((await plc.read('uint1')).ok)
    let s = plc.stats()
    assert.equal(s.state, 'connected')
    assert.ok(s.requests > 0 && s.replies === s.requests && s.bytesSent > 0)
    assert.ok(s.rttAvg <= s.rttMax)
    assert.deepEqual([s.errors, s.reconnects, s.lastError, s.oldestQueued], [0, 0, null, null])

    await logix.command({ cmd: 'fault', fault: { drop_replies: 1 } })
    const e = await plc.read('uint1').catch((err) => err)
    assert.equal(e.kind, 'comm')
    s = plc.stats()
    assert.deepEqual([s.errors, s.timeouts], [1, 1])
    assert.equal(s.lastError, e.message)
    assert.ok(s.lastErrorTime instanceof Date)
    assert.ok(s.lastReconnectCause)
    await waitFor(() => plc.stats().reconnects === 1, 'the reconnect')
    plc.resetStats()
    assert.deepEqual([plc.stats().requests, plc.stats().reconnects], [0, 0])
    await plc.close()
    assert.throws(() => new CipDriver(logix.address).stats(), (err) => err.kind === 'unsupported')
  })

  test('maxQueue and requestDeadline fail requests unsent', async () => {
    // 0 would refuse every request, open() included
    assert.throws(() => new LogixDriver(logix.address, { maxQueue: 0 }), (e) => e.kind === 'invalid_argument')
    const full = await openPlc({ maxQueue: 1 })
    await withDelay(1000, async () => {
      const before = await logix.command({ cmd: 'requests' })
      const inFlight = full.read('uint1')
      await waitFor(async () => (await logix.command({ cmd: 'requests' })) > before, 'the read to reach the simulator')
      const queued = full.write('uint1', 1)
      await assert.rejects(full.read('uint1'), (e) => e.kind === 'comm' && e.commKind === 'queue_full')
      assert.ok((await inFlight).ok && (await queued).ok)
    })
    await full.close()

    const plc = await openPlc({ requestDeadline: 200 })
    await withDelay(1000, async () => {
      const write = plc.write('uint1', 5)
      const read = plc.read('uint1')
      assert.ok((await write).ok)
      await assert.rejects(read, (e) => e.kind === 'comm' && e.message.startsWith('request waited longer than its deadline'))
    })
    await plc.close()
  })

  test('close fails the queued requests and ends subscriptions; the driver opens again', async () => {
    const plc = await openPlc()
    let sub
    await withDelay(300, async () => {
      const before = await logix.command({ cmd: 'requests' })
      const inFlight = plc.read('uint1')
      await waitFor(async () => (await logix.command({ cmd: 'requests' })) > before, 'the read to reach the simulator')
      sub = plc.subscribe(['usint1'], { interval: 10000 })
      // settled before the close rejects them, so the rejections are handled
      const queued = Promise.allSettled([plc.write('uint1', 1), plc.read('uint1')])
      await plc.close()
      assert.ok((await inFlight).ok)
      for (const r of await queued) {
        assert.equal(r.status, 'rejected')
        assert.ok(r.reason.kind === 'comm' && r.reason.message.includes('driver closed'), r.reason.message)
      }
    })
    await waitFor(() => sub.closed, 'the subscription to end')
    await plc.open()
    assert.ok((await plc.read('uint1')).ok)
    await plc.close()
  })

  test('the log callback gets the hex dump until removed', async () => {
    const lines = []
    setLogCallback((level, target, message) => {
      if (level === LogLevel.Debug && target === 'ciplink::traffic') lines.push(message)
    }, LogLevel.Debug)
    try {
      const plc = await openPlc({ hexDump: true })
      assert.ok((await plc.read('dint1')).ok)
      await waitFor(() => lines.some((l) => l.includes(logix.address) && l.includes('>>>')), 'a hex dump line')
      await plc.close()
    } finally {
      setLogCallback(null)
    }
    const count = lines.length
    const plc = await openPlc({ hexDump: true })
    assert.ok((await plc.read('dint1')).ok)
    await plc.close()
    await new Promise((resolve) => setImmediate(resolve))
    assert.equal(lines.length, count)
    assert.throws(
      () => setLogCallback(() => {}, 9),
      (e) => e.kind === 'invalid_argument',
    )
  })

  test('the plain CIP driver has no session features', () => {
    const cip = new CipDriver(logix.address)
    assert.throws(() => cip.subscribe(['uint1']), (e) => e.kind === 'unsupported')
  })
})

describe('SLC', () => {
  test('reads and writes files, async and subscribed', async () => {
    const s = new SlcDriver(slc.address)
    await s.open()
    assert.ok((await s.write('N7:1', 42)).ok)
    assert.equal((await s.read('N7:1')).value, 42)
    assert.equal((await s.read('N7:0{2}')).value.length, 2)
    assert.equal((await s.read('N99:0')).ok, false)
    const sub = s.subscribe('N7:1', { interval: 50 })
    const [first] = await new Promise((resolve) => sub.once('changes', (c) => resolve(c.results)))
    assert.equal(first.value, 42)
    sub.close()
    assert.equal(s.connectionState, 'connected')
    await s.close()
  })

  test('processor type, file directory, data log and module', async () => {
    const s = new SlcDriver(slc.address)
    await s.open()
    assert.equal(await s.getProcessorType(), '1747-L552')
    assert.ok((await s.getFileDirectory()).N7.elements > 0)
    assert.equal((await s.getDatalogQueue(2, 1)).length, 2)
    assert.ok(await s.getModuleInfo(0))
    assert.equal((await s.sendUnconnected(Buffer.from([0x0e, 0x03, 0x20, 0x01, 0x24, 0x01, 0x30, 0x03])))[0], 0x6f)
    await s.close()
  })
})

describe('browsing', () => {
  test('ports, slots and the devices on the network', async () => {
    const cip = new CipDriver(logix.address)
    await cip.open()
    assert.equal((await cip.getIdentity()).product_name, '1756-SIM/A')
    assert.equal((await cip.getIdentity('bp/1')).product_name, '1756-EN2T/D')
    assert.equal(await cip.getApp(), null)
    const ports = await cip.getPorts()
    assert.equal(ports[0].type_name, 'Backplane')
    assert.equal(ports[0].nodes.length, 10)
    assert.equal(ports[1].ip, '192.168.1.10')
    const slots = await cip.browsePort('', 1, { nodes: ['1', '2', '3'], workers: 2 })
    assert.equal(slots[0].route, '1/1')
    assert.equal(slots[1].identity.product_name, '1756-IB16/A')
    assert.equal(slots[2].identity, null)
    assert.ok(slots[2].error)
    const subnet = await cip.browsePort('', 2)
    assert.equal(subnet.length, 254)
    assert.deepEqual(
      subnet.filter((n) => n.identity).map((n) => n.route),
      ['2/192.168.1.20'],
    )
    await cip.close()
  })

  test('a scan calls back with each node until aborted', async () => {
    const plc = await openPlc()
    const controller = new AbortController()
    let seen = 0
    let first = null
    await plc.scanPort(
      '',
      2,
      (node) => {
        seen++
        if (node.identity) {
          first = node.identity.product_name
          controller.abort()
        }
      },
      { workers: 4, signal: controller.signal },
    )
    assert.equal(first, '1734-AENTR/C')
    assert.ok(seen < 254)
    await plc.close()
  })

  test('a scan whose callback throws rejects with that error; a refused scan leaves the signal alone', async () => {
    const plc = await openPlc()
    let calls = 0
    const boom = new Error('boom')
    const scan = plc.scanPort(
      '',
      1,
      () => {
        calls++
        throw boom
      },
      { nodes: ['1', '2', '3'], workers: 1 },
    )
    await assert.rejects(scan, (e) => e === boom)
    assert.equal(calls, 1)

    const controller = new AbortController()
    let listeners = 0
    const add = controller.signal.addEventListener.bind(controller.signal)
    const remove = controller.signal.removeEventListener.bind(controller.signal)
    controller.signal.addEventListener = (...args) => (listeners++, add(...args))
    controller.signal.removeEventListener = (...args) => (listeners--, remove(...args))
    await assert.rejects(
      plc.scanPort('', 70000, () => {}, { signal: controller.signal }),
      (e) => e.kind === 'invalid_argument',
    )
    assert.equal(listeners, 0)
    await plc.close()
  })
})

describe('trends', () => {
  test('a trend samples typed values until closed', async () => {
    const plc = await openPlc()
    const tags = ['sint1', 'udint1', 'timer1.ACC', 'timer1.TT', 'dint_ary[2]', 'bool_ary[5]']
    const trend = await plc.trend(tags, { period: 5 })
    assert.deepEqual(trend.pens[3], { tag: 'timer1.TT', type: 'BOOL' })
    assert.ok(trend.running)
    const samples = []
    await waitFor(() => samples.push(...trend.read()) >= 2, 'two samples', 2000)
    const reads = await plc.read(tags)
    assert.deepEqual(samples[0].values, reads.map((t) => t.value))
    assert.equal(trend.startTimeUs + samples[0].elapsedUs, samples[0].timestampUs)
    assert.ok(samples[0].time instanceof Date)
    const step = samples[1].elapsedUs - samples[0].elapsedUs
    assert.ok(step >= 5000 - 128 && step <= 5000 + 128, `${step}`)
    await trend.close()
    assert.equal(trend.running, false)
    assert.equal(trend.error, null)
    await rejectsWith(plc.trend(['lreal1']), 'request')
    await plc.close()
  })
})
