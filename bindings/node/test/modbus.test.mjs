// ModbusDriver against the Modbus simulator, as Modbus TCP and as RTU over TCP (so RTU is tested without a serial
// port): map tags, plain addresses, writes, device info, raw PDUs, the session.
import assert from 'node:assert/strict'
import { createRequire } from 'node:module'
import { join } from 'node:path'
import { after, before, test } from 'node:test'
import { repo, startSim, waitFor } from './sim.mjs'

const require = createRequire(import.meta.url)
const { CiplinkError, ModbusDriver } = require('../dist/index.js')

const mapFile = join(repo, 'tools', 'sim', 'example_modbus_map.csv')
let tcp
let rtu
before(async () => {
  tcp = await startSim('example_modbus.json', { framing: 'mbap' })
  rtu = await startSim('example_modbus.json', { framing: 'rtu' })
})
after(() => {
  tcp.stop()
  rtu.stop()
})

async function open(path) {
  const mb = new ModbusDriver(path, { mapFile, socketTimeout: 500 })
  await mb.open()
  return mb
}

test('reads map tags and plain addresses in both framings', async () => {
  for (const path of [`tcp://${tcp.address}`, `rtu+tcp://${rtu.address}`]) {
    const mb = await open(path)
    assert.ok(mb.connected)
    const r = await mb.read(['Pump1_Speed', 'Totals', 'Recipe', 'Tank_Level', 'Pump1_Fault', 'hr0', 'Nope'])
    assert.ok(Math.abs(r[0].value - 123.456) < 1e-4)
    assert.equal(r[0].type, 'REAL')
    assert.deepEqual(r[1].value.slice(0, 3), [120, 135, 99])
    assert.equal(r[2].value, 'MIX-A')
    assert.ok(Math.abs(r[3].value - 52.3) < 1e-9)
    assert.equal(r[4].value, true)
    assert.equal(r[5].value, 59769)
    assert.equal(r[6].error.kind, 'not_found')
    await mb.close()
  }
})

test('writes coils, registers and a register bit', async () => {
  const mb = await open(`tcp://${tcp.address}`)
  const w = await mb.write([
    ['Totals[3]', 9],
    ['Horn', true],
    ['hr710:float32:badc', 3.5],
    ['co60', true],
  ])
  for (const t of w) assert.ok(t.ok, t.error?.message)
  assert.equal((await mb.write('Drive_Status', 1)).error.kind, 'access')
  assert.equal((await mb.write('Pump1_Fault', true)).ok, false)
  const r = await mb.read(['Totals[3]', 'Horn', 'hr710:float32:badc', 'co60', 'hr301'])
  assert.deepEqual(r.slice(0, 4).map((t) => t.value), [9, true, 3.5, true])
  assert.equal(r[4].value & 0x10, 0x10)
  await mb.close()
})

test('64-bit integers: safe numbers or exact bigints, never an unsafe number', async () => {
  const mb = await open(`tcp://${tcp.address}`)
  // what the simulator holds in holding registers 800-803 (ABCD: most significant word first)
  const held = async () => {
    const words = await tcp.command({ cmd: 'registers', unit: 1, area: 'holding', address: 800, count: 4 })
    return BigInt.asIntN(64, words.reduce((n, w) => (n << 16n) | BigInt(w), 0n))
  }
  const safe = Number.MAX_SAFE_INTEGER
  for (const sign of [1, -1]) {
    // the largest safe number is exact
    let w = await mb.write('hr800:int64', sign * safe)
    assert.ok(w.ok, w.error?.message)
    assert.equal(await held(), BigInt(sign * safe))
    // one past it may already be another integer: refused, pointing to bigint, and nothing written
    for (const unsafe of [sign * (safe + 1), sign * (safe + 3)]) {
      w = await mb.write('hr800:int64', unsafe)
      assert.equal(w.ok, false)
      assert.equal(w.error.kind, 'bad_value')
      assert.match(w.error.message, /bigint/)
      assert.equal(await held(), BigInt(sign * safe))
    }
    // the same values as bigints arrive exactly
    for (const exact of [BigInt(sign) * (2n ** 53n), BigInt(sign) * (2n ** 53n + 1n), BigInt(sign) * (2n ** 62n + 3n)]) {
      w = await mb.write('hr800:int64', exact)
      assert.ok(w.ok, w.error?.message)
      assert.equal(await held(), exact)
      assert.equal((await mb.read('hr800:int64')).value, exact)
    }
  }
  // a whole number beyond the safe range is still a float for an LREAL
  const f = await mb.write('hr820:float64', 2 ** 60)
  assert.ok(f.ok, f.error?.message)
  assert.equal((await mb.read('hr820:float64')).value, 2 ** 60)
  await mb.close()
})

test('map rows, device info and raw PDUs', async () => {
  const mb = await open(`rtu+tcp://${rtu.address}`)
  const tags = mb.tags()
  assert.equal(tags.length, 10)
  assert.deepEqual(
    [tags[0].name, tags[0].description, tags[0].type, tags[0].order, tags[3].cip_type, tags[8].bit],
    ['Pump1_Speed', 'Pump 1 speed setpoint', 'float32', 'CDAB', 'LREAL', 4],
  )
  const info = await mb.deviceInfo()
  assert.deepEqual([info.vendor_name, info.product_code, info.vendor_url], ['ciplink', 'SIM-MB', null])
  await assert.rejects(mb.deviceInfo(2), (e) => e instanceof CiplinkError && e.kind === 'response')
  assert.deepEqual(await mb.sendPdu(Buffer.from([3, 0, 0, 0, 1])), Buffer.from([3, 2, 0xe9, 0x79]))
  // holding 500 is a hole: exception 02
  await assert.rejects(mb.sendPdu(Buffer.from([3, 0x01, 0xf4, 0, 1])), (e) => e.kind === 'response')
  await mb.close()
})

test('promises, subscriptions and connection events', async () => {
  const mb = new ModbusDriver(`tcp://${tcp.address}`, { mapFile })
  const events = []
  mb.on('connection', (e) => events.push(e.event))
  await mb.open()
  assert.ok((await mb.write('co70', false)).ok)
  assert.equal((await mb.read(['co70', 'Pump1_Speed']))[0].value, false)
  const seen = []
  const sub = mb.subscribe('co70', { interval: 20 })
  sub.on('changes', (c) => seen.push(...c.results.map((t) => t.value)))
  await waitFor(() => seen.includes(false), 'the first value')
  await mb.write('co70', true)
  await waitFor(() => seen.includes(true), 'the change')
  sub.close()
  await waitFor(() => events.includes('connected'), 'the connected event')
  assert.equal(mb.connectionState, 'connected')
  await mb.close()
  assert.equal(mb.connectionState, 'closed')
})

test('options are checked; socket timeout cannot block forever', async () => {
  const mb = new ModbusDriver(`tcp://${tcp.address}`)
  assert.equal(mb.socketTimeout, 1000)
  await mb.setSocketTimeout(2000)
  assert.equal(mb.socketTimeout, 2000)
  await assert.rejects(mb.setSocketTimeout(null), (e) => e.kind === 'invalid_argument')
  assert.deepEqual(mb.tags(), [])
  const kind = (f) => {
    try {
      f()
    } catch (e) {
      return e.kind
    }
    return 'none'
  }
  assert.equal(kind(() => new ModbusDriver(`tcp://${tcp.address}`, { wordOrder: 'XYZW' })), 'invalid_argument')
  assert.equal(kind(() => new ModbusDriver(`tcp://${tcp.address}`, { maxRegisters: 126 })), 'request')
  assert.equal(kind(() => new ModbusDriver('udp://127.0.0.1')), 'request')
  // keep-alive off on a serial port is the default; setting it is allowed (the port is not opened here)
  new ModbusDriver('rtu://COM9?baud=19200&parity=E', { keepAlive: null })
})
