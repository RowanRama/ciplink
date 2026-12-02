// The adapter on 127.0.0.1 with free ports (class 1 I/O is tested in Rust, crates/ciplink-sim/tests), and the tag
// server serving a mock PLC.
import assert from 'node:assert/strict'
import { mkdtempSync, writeFileSync } from 'node:fs'
import { createRequire } from 'node:module'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { test } from 'node:test'
import { waitFor } from './sim.mjs'

const require = createRequire(import.meta.url)
const { Adapter, CipDriver, TagServer } = require('../dist/index.js')

const station = () =>
  new Adapter({
    inputs: { 100: 8 },
    outputs: { 150: 4 },
    configs: { 199: 0 },
    productName: 'Station',
    productCode: 7,
    revision: [2, 3],
    appName: 'Station',
    bind: '127.0.0.1',
    port: 0,
    ioPort: 0,
  })

test('an adapter serves its assemblies', async () => {
  const adapter = station()
  adapter.setInput(100, Buffer.from([1, 2]))
  assert.deepEqual(adapter.input(100), Buffer.from([1, 2, 0, 0, 0, 0, 0, 0]))
  const output = adapter.output(150)
  assert.equal(output.run, false)
  assert.deepEqual(output.data, Buffer.alloc(4))
  assert.equal(adapter.config(199).length, 0)
  assert.deepEqual(adapter.connections(), [])
  assert.equal(adapter.stats().produced, 0)
  assert.throws(() => adapter.setInput(101, Buffer.alloc(0)), (e) => e.kind === 'request')
  await adapter.stop()
})

test('browsers read its identity and app line', async () => {
  const adapter = station()
  adapter.setDetail('station 2')
  const browser = new CipDriver(adapter.address)
  await browser.open()
  const identity = await browser.getIdentity()
  assert.equal(identity.product_name, 'Station')
  assert.equal(identity.revision.major, 2)
  assert.equal((await browser.getApp()).summary, 'Station · station 2 · no connection')
  await browser.close()
  await adapter.stop()
})

test('a client beyond maxSessions is disconnected', async () => {
  const adapter = new Adapter({ inputs: { 100: 8 }, bind: '127.0.0.1', port: 0, ioPort: 0, maxSessions: 0, idleTimeout: 0 })
  await assert.rejects(new CipDriver(adapter.address).open(), (e) => e.kind === 'comm')
  await adapter.stop()
})

test('stop ends the events and later calls throw; a bad config is refused', async () => {
  const adapter = station()
  let ended = false
  adapter.on('end', () => (ended = true))
  await adapter.stop()
  await waitFor(() => ended, 'the end event')
  assert.throws(() => adapter.input(100), (e) => e.kind === 'invalid_argument')
  await adapter.stop() // twice is fine
  assert.throws(
    () => new Adapter({ inputs: { 100: 8 }, outputs: { 100: 4 }, port: 0, ioPort: 0 }),
    (e) => e.kind === 'request',
  )
})

test('the tag server serves until stopped', async () => {
  const dir = mkdtempSync(join(tmpdir(), 'ciplink-node-server-'))
  writeFileSync(join(dir, 'tags.json'), '{"Speed": "REAL"}')
  const config = join(dir, 'tagserver.toml')
  writeFileSync(
    config,
    '[server]\naudit_log = ""\npages_file = ""\n[plc.P]\npath = "192.0.2.1"\nmock_tags = "tags.json"\n[token.t]\nsecret = "s"\n',
  )
  const server = await TagServer.start(config, { mock: true, port: 0 })
  assert.ok(server.keepAlive.hasRef()) // a running server keeps the process alive
  assert.match(server.address, /^127\.0\.0\.1:/)
  let health = ''
  // 503, with the same body, until the PLC is connected
  await waitFor(async () => {
    health = await (await fetch(`http://${server.address}/health`)).text()
    return health.includes('"P":{"state":"connected"')
  }, 'the mock PLC to connect')
  await server.stop()
  assert.equal(server.keepAlive, null)
  await server.stop() // twice is fine
  await assert.rejects(TagServer.start('no/such/tagserver.toml'), (e) => e.kind === 'invalid_argument')
})
