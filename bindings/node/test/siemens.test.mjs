// S7Driver against the classic S7 simulator and S7PlusDriver against the S7comm-plus simulator (TLS).
import assert from 'node:assert/strict'
import { createRequire } from 'node:module'
import { after, before, describe, test } from 'node:test'
import { startSim, waitFor } from './sim.mjs'

const require = createRequire(import.meta.url)
const { S7Driver, S7PlusDriver } = require('../dist/index.js')

let s7
let s7plus
let fingerprint
before(async () => {
  s7 = await startSim('example_s7.json')
  s7plus = await startSim('example_s7plus.json', { banner: 2 })
  fingerprint = /fingerprint (\S+)/.exec(s7plus.header[1])[1]
})
after(() => {
  s7.stop()
  s7plus.stop()
})

const kindOf = (f) => {
  try {
    f()
  } catch (e) {
    return e.kind
  }
  return 'none'
}

describe('classic S7', () => {
  test('reads and writes addresses; CPU info', async () => {
    const plc = new S7Driver(s7.address)
    assert.equal(plc.pduSize, 0)
    await plc.open()
    assert.ok(plc.connected)
    assert.equal(plc.pduSize, 480)
    const r = await plc.read(['DB1.DBD0:REAL', 'DB1.DBW4:INT', 'DB1.DBB6:STRING[10]', 'MW10', 'I0.1', 'DB9.DBW0'])
    assert.deepEqual(
      r.slice(0, 5).map((t) => t.value),
      [1.5, -300, 'abc', 7, true],
    )
    assert.deepEqual([r[0].type, r[3].type, r[5].error.kind], ['REAL', 'WORD', 'not_found'])

    const w = await plc.write([
      ['DB1.DBW200:INT', -2],
      ['MW50', 'x'],
    ])
    assert.equal(w[0].error, null)
    assert.equal(w[1].error.kind, 'bad_value')
    assert.deepEqual(await s7.command({ cmd: 'bytes', area: 'DB', db: 1, start: 200, count: 2 }), [0xff, 0xfe])

    const cpu = await plc.getPlcInfo()
    assert.deepEqual([cpu.order_number, cpu.firmware, cpu.pdu_size], ['6ES7 000-0SIM0-0AB0', 'V3.2.6', 480])
    assert.equal(plc.socketTimeout, 5000)
    assert.equal(kindOf(() => new S7Driver(s7.address, { slot: 40 })), 'request')
    assert.throws(() => new S7Driver(s7.address, { pduSize: 0 }), /option pduSize must be 64 to 65535/)
    assert.throws(() => new S7Driver(s7.address, { maxQueue: 0 }), /option maxQueue must be 1 or more/)
    await plc.close()
  })

  test('promises, subscriptions and reconnect events', async () => {
    const events = []
    const plc = new S7Driver(s7.address, { reconnectMin: 50 })
    plc.on('connection', (e) => events.push(e.event))
    await plc.open()
    const read = plc.read('MW10')
    const write = plc.write('MW60', 5)
    assert.equal((await read).value, 7)
    assert.equal((await write).error, null)

    const seen = []
    const sub = plc.subscribe('MW60', { interval: 50 })
    sub.on('changes', (c) => seen.push(...c.results.filter((t) => t.ok).map((t) => t.value)))
    await waitFor(() => seen.includes(5), 'the first value')
    await s7.command({ cmd: 'set_bytes', area: 'M', start: 60, values: [0, 6] })
    await waitFor(() => seen.includes(6), 'the change')
    sub.close()

    await s7.command({ cmd: 'fault', fault: { close_connections: true } })
    await plc.read('MW10').catch(() => {})
    await waitFor(() => events.filter((e) => e === 'connected').length >= 2, 'the reconnect')
    assert.ok(events.includes('disconnected'))
    assert.equal(plc.connectionState, 'connected')
    assert.equal((await plc.read('MW60')).value, 6)
    await plc.close()
  })
})

describe('S7comm-plus', () => {
  test('reads and writes with S7 types', async () => {
    const plc = new S7PlusDriver(s7plus.address)
    await plc.open()
    const r = await plc.read(['Line1.Conveyor.Speed', 'Line1.Status', 'Mode', 'Line1.Nope'])
    assert.deepEqual(
      r.slice(0, 3).map((t) => [t.value, t.type]),
      [
        [1.5, 'REAL'],
        [4660, 'WORD'],
        [3, r[2].type],
      ],
    )
    assert.equal(r[3].error.kind, 'not_found')
    assert.equal((await plc.write('Line1.Label', 'Batch7')).error, null)
    assert.equal((await plc.read('Line1.Label')).value, 'Batch7')
    const w = await plc.write([
      ['Line1.Count', 42],
      ['Line1.Count', 'x'],
    ])
    assert.equal(w[0].error, null)
    assert.equal(w[1].error.kind, 'bad_value')
    assert.equal(await s7plus.command({ cmd: 'value', path: 'Line1.Count' }), 42)
    // a write echoes the value in the form given: a number as a number (so JSON.stringify works), a bigint as one
    assert.equal(w[0].value, 42)
    assert.equal((await plc.write('Line1.Count', 7n)).value, 7n)
    assert.deepEqual((await plc.write('Line1.Recipe.Count', 3)).value, 3)
    // a Date writes as its UTC time
    const stamp = await plc.write('Line1.Stamp', new Date(Date.UTC(2031, 1, 3, 4, 5, 6, 7)))
    assert.equal(stamp.error, null)
    assert.equal(stamp.value, '2031-02-03T04:05:06.007')
    assert.equal((await plc.read('Line1.Stamp')).value, '2031-02-03T04:05:06.007000000')
    await assert.rejects(plc.write('Line1.Stamp', new Date(NaN)), /invalid Date/)
    await plc.close()
  })

  test('reads past the PLC limit are split', async () => {
    const plc = new S7PlusDriver(s7plus.address, { keepAlive: null })
    await plc.open()
    const names = Array.from({ length: 250 }, (_, i) => `Line1.Items[${i + 1}]`)
    const before = await s7plus.command({ cmd: 'requests' })
    const r = await plc.read(names)
    assert.equal(r.length, 250)
    assert.ok(r.every((t) => t.ok))
    assert.equal((await s7plus.command({ cmd: 'requests' })) - before, 3)
    await plc.close()
  })

  test('browse, symbols and CPU info', async () => {
    const plc = new S7PlusDriver(s7plus.address)
    await plc.open()
    const tags = plc.tags()
    assert.deepEqual([tags.Line1.kind, tags.Line1.description, tags.StartButton.description], ['data_block', 'Main line', null])
    assert.equal(tags.StartButton.type, 'BOOL')
    assert.ok('Recipe' in plc.dataTypes())
    assert.ok((await plc.tagList()).some((s) => s.name === 'Line1.Conveyor.Speed'))
    const info = await plc.tagInfo('Line1.Hidden')
    assert.deepEqual([info.type, info.hmi_accessible], ['INT', false])
    await assert.rejects(plc.tagInfo('Line1.Nope'), (e) => e.kind === 'request')
    const cpu = await plc.getPlcInfo()
    assert.deepEqual([cpu.name, cpu.max_read], ['PLC_Line1', 100])
    assert.equal(await plc.getPlcName(), 'PLC_Line1')
    assert.equal(plc.tagsVersion, 1)
    assert.equal(await plc.refreshTags(), false)
    assert.equal(plc.tagsVersion, 1)
    assert.equal(plc.socketTimeout, 10000)
    await plc.close()
  })

  test('the certificate fingerprint is exposed and can be pinned', async () => {
    const plc = new S7PlusDriver(s7plus.address)
    assert.equal(plc.certificateFingerprint, null)
    await plc.open()
    assert.equal(plc.certificateFingerprint, fingerprint)
    await plc.close()

    const pinned = new S7PlusDriver(s7plus.address, { tlsFingerprint: fingerprint.replaceAll(':', '').toLowerCase() })
    await pinned.open()
    assert.ok(pinned.connected)
    await pinned.close()

    const wrong = new S7PlusDriver(s7plus.address, { tlsFingerprint: '0'.repeat(64), reconnect: false })
    await assert.rejects(wrong.open(), (e) => e.kind === 'comm')
    assert.equal(wrong.certificateFingerprint, fingerprint)
    assert.equal(kindOf(() => new S7PlusDriver(s7plus.address, { tlsFingerprint: 'zz' })), 'request')
    // a misspelt option is refused, naming it, instead of opening without the pin
    assert.throws(
      () => new S7PlusDriver(s7plus.address, { tlsFingerprnt: fingerprint }),
      (e) => e.kind === 'invalid_argument' && /unknown option tlsFingerprnt \(the S7comm-plus options are /.test(e.message),
    )
  })

  test('promises, subscriptions and reconnect events', async () => {
    const events = []
    const plc = new S7PlusDriver(s7plus.address, { reconnectMin: 50 })
    plc.on('connection', (e) => events.push(e.event))
    await plc.open()
    const read = plc.read('Line1.Status')
    const write = plc.write('Line1.Count', 5)
    assert.equal((await read).value, 4660)
    assert.equal((await write).error, null)
    const seen = []
    const sub = plc.subscribe('Line1.Count', { interval: 50 })
    sub.on('changes', (c) => seen.push(...c.results.filter((t) => t.ok).map((t) => t.value)))
    await waitFor(() => seen.includes(5), 'the first value')
    await plc.write('Line1.Count', 6)
    await waitFor(() => seen.includes(6), 'the change')
    sub.close()

    await s7plus.command({ cmd: 'fault', fault: { close_connections: true } })
    await plc.read('Line1.Count').catch(() => {})
    await waitFor(() => events.filter((e) => e === 'connected').length >= 2, 'the reconnect')
    assert.ok(events.includes('disconnected') && events.includes('reconnecting'))
    assert.equal((await plc.read('Line1.Count')).value, 6)
    await plc.close()
  })
})
