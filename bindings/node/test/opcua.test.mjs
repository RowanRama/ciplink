// OpcUaDriver against the OPC UA simulator: reads, writes, browse, identities, security, subscriptions.
import assert from 'node:assert/strict'
import { createRequire } from 'node:module'
import { after, before, test } from 'node:test'
import { startSim, waitFor } from './sim.mjs'

const require = createRequire(import.meta.url)
const { OpcUaDriver } = require('../dist/index.js')

let sim
let url
let ns
const node = (name) => `ns=${ns};s=${name}`
before(async () => {
  sim = await startSim('example_opcua.json', { banner: 3 })
  url = /endpoint (\S+)/.exec(sim.header[1])[1]
  ns = Number(/namespace (\d+)/.exec(sim.header[2])[1])
})
after(() => sim.stop())

test('reads, writes and browses', async () => {
  const ua = new OpcUaDriver(url, { timeout: 5000 })
  await ua.open()
  assert.ok(ua.connected)
  const r = await ua.read([node('Line1.Speed'), node('Line1.Stamp'), node('No.Such'), 'bad id'])
  assert.equal(typeof r[0].value, 'number')
  assert.equal(r[0].type, 'Double')
  assert.ok(r[1].value.startsWith('2026-11-18T16:34:46'))
  assert.equal(r[1].type, 'DateTime')
  assert.deepEqual([r[2].error.kind, r[3].error.kind], ['not_found', 'bad_request'])

  assert.equal((await ua.write(node('Line1.Name'), 'Mix9')).error, null)
  assert.equal((await ua.read(node('Line1.Name'))).value, 'Mix9')
  const w = await ua.write([
    [node('Line1.Count'), 41],
    [node('Line1.Locked'), 1],
  ])
  assert.equal(w[0].error, null)
  assert.equal(w[1].error.kind, 'access')
  assert.equal(await sim.command({ cmd: 'value', name: 'Line1.Count' }), 41)

  const speed = (await ua.browse(node('Line1'))).find((n) => n.browse_name === 'Speed')
  assert.deepEqual([speed.node_id, speed.data_type], [node('Line1.Speed'), 'Double'])
  assert.ok((await ua.browse()).some((n) => n.node_id === node('Line1')))
  assert.throws(() => ua.socketTimeout, (e) => e.kind === 'unsupported')
  assert.throws(() => new OpcUaDriver('192.0.2.1:4840'), (e) => e.kind === 'request')
  await ua.close()
})

test('identities and a signed, encrypted channel', async () => {
  const ua = new OpcUaDriver(url, {
    securityPolicy: 'Basic256Sha256',
    securityMode: 'SignAndEncrypt',
    username: 'operator',
    password: 'secret',
    trustServerCerts: true, // the simulator's self-signed certificate
  })
  await ua.open()
  assert.equal((await ua.read(node('Line1.Running'))).value, true)
  await ua.close()
  const wrong = new OpcUaDriver(url, { username: 'operator', password: 'nope', reconnect: false })
  await assert.rejects(wrong.open(), (e) => e.kind === 'comm')
})

test('promises and subscriptions (monitored items)', async () => {
  const ua = new OpcUaDriver(url)
  await ua.open()
  const recipe = node('Line1.Recipe')
  assert.equal((await ua.write(recipe, [4, 5, 6])).error, null)
  assert.equal((await ua.read(recipe)).type, 'Int16[3]')
  const seen = []
  const sub = ua.subscribe(node('Line1.Speed'), { interval: 50 })
  sub.on('changes', (c) => seen.push(...c.results.filter((t) => t.ok).map((t) => t.value)))
  await ua.write(node('Line1.Speed'), 2.5)
  await waitFor(() => seen.includes(2.5), 'the first value')
  await sim.command({ cmd: 'set', name: 'Line1.Speed', value: 3.5 })
  await waitFor(() => seen.includes(3.5), 'the change')
  sub.close()
  await waitFor(() => sub.closed, 'the subscription to end')
  assert.equal(ua.connectionState, 'connected')
  assert.ok(ua.stats().requests > 0)
  await ua.close()
})

test('a subscription closed, or its driver closed, before it was made still ends', async () => {
  const ua = new OpcUaDriver(url)
  await ua.open()
  const closed = ua.subscribe(node('Line1.Speed'), { interval: 50 })
  closed.close()
  await waitFor(() => closed.closed, 'the closed subscription to end')

  const sub = ua.subscribe(node('Line1.Speed'), { interval: 50 })
  await ua.close()
  await waitFor(() => sub.closed, 'the subscription to end with its driver')
  await ua.open()
  const live = ua.subscribe(node('Line1.Speed'), { interval: 50 })
  const seen = []
  live.on('changes', (c) => seen.push(c))
  await waitFor(() => seen.length >= 1, 'a new subscription on the reopened driver')
  assert.equal(sub.closed, true) // a subscription ended by the close does not come back
  live.close()
  await waitFor(() => live.closed, 'the new subscription to end')
  await ua.close()
})
