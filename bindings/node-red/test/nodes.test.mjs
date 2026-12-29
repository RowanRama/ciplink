// The nodes in node-red-node-test-helper's runtime against ciplink-sim: read, write, subscribe, the status on a lost
// link, a redeploy closing the connection, and the config node for every driver.
import assert from 'node:assert/strict'
import { createRequire } from 'node:module'
import { startSim, waitFor } from '../../node/test/sim.mjs'

const require = createRequire(import.meta.url)
const helper = require('node-red-node-test-helper')
const ciplinkNodes = require('../nodes/ciplink.js')

const plcNode = (address, options = { reconnectMin: 20, reconnectMax: 100 }, driver = 'logix') => ({
  id: 'plc',
  type: 'ciplink-plc',
  driver,
  address,
  options: JSON.stringify(options),
})

/** Collects the messages a helper node receives. */
function collect(id) {
  const out = []
  helper.getNode(id).on('input', (msg) => out.push(msg))
  return out
}

/** Collects the status texts a node shows. */
function statuses(id) {
  const out = []
  helper.getNode(id).on('call:status', (call) => out.push(call.args[0].text))
  return out
}

const connected = () => waitFor(() => helper.getNode('plc').state === 'connected', 'the PLC to connect')

describe('ciplink nodes', function () {
  let logix

  before(async function () {
    logix = await startSim('example_controller.json')
  })
  after(function () {
    logix.stop()
  })
  afterEach(async function () {
    await logix.command({ cmd: 'clear_faults' })
    await helper.unload()
  })

  it('read: tags from the node or msg.payload, values with per-tag errors', async function () {
    await helper.load(ciplinkNodes, [
      plcNode(logix.address),
      { id: 'r', type: 'ciplink read', plc: 'plc', tags: 'dint1\nreal1', wires: [['out']] },
      { id: 'out', type: 'helper' },
    ])
    const out = collect('out')
    await connected()
    const read = helper.getNode('r')

    read.receive({ payload: 'dint1' })
    await waitFor(() => out.length === 1, 'one tag')
    assert.equal(out[0].payload, 2147483647)
    assert.equal(out[0].errors, undefined)

    read.receive({})
    await waitFor(() => out.length === 2, 'the configured tags')
    assert.deepEqual(out[1].payload, { dint1: 2147483647, real1: 3.25 })
    assert.equal(out[1].results.length, 2)

    read.receive({ payload: ['str1', 'No.Such'] })
    await waitFor(() => out.length === 3, 'a failed tag')
    assert.deepEqual(out[2].payload, { str1: 'Hello Logix', 'No.Such': null })
    assert.equal(out[2].errors['No.Such'].kind, 'not_found')
    assert.equal(out[2].results[1].ok, false)

    // an empty string reads the node's tags
    read.receive({ payload: '' })
    await waitFor(() => out.length === 4, 'the configured tags again')
    assert.deepEqual(out[3].payload, { dint1: 2147483647, real1: 3.25 })
  })

  it('read: a tag name with a comma is one tag, from the node or msg.payload', async function () {
    await helper.load(ciplinkNodes, [
      plcNode(logix.address),
      { id: 'r', type: 'ciplink read', plc: 'plc', tags: 'dint_2d[1,2]', wires: [['out']] },
      { id: 'out', type: 'helper' },
    ])
    const out = collect('out')
    await connected()
    const read = helper.getNode('r')

    read.receive({})
    await waitFor(() => out.length === 1, 'the configured tag')
    assert.equal(out[0].payload, 6)

    read.receive({ payload: 'dint_2d[1,2]\r\ndint_2d[2,3]' })
    await waitFor(() => out.length === 2, 'the tags from msg.payload')
    assert.deepEqual(out[1].payload, { 'dint_2d[1,2]': 6, 'dint_2d[2,3]': 11 })
  })

  it('write: the node tag, msg.topic, or an object of values', async function () {
    await helper.load(ciplinkNodes, [
      plcNode(logix.address),
      { id: 'w', type: 'ciplink write', plc: 'plc', tag: 'dint1', wires: [['out']] },
      { id: 'w2', type: 'ciplink write', plc: 'plc', tag: '', wires: [['out']] },
      { id: 'out', type: 'helper' },
    ])
    const out = collect('out')
    await connected()

    helper.getNode('w').receive({ payload: 1234 })
    await waitFor(() => out.length === 1, 'the write')
    assert.equal(out[0].payload, 1234)
    assert.equal(out[0].errors, undefined)
    // the result echoes the number as a number, not a bigint, so the message still goes through JSON
    assert.equal(out[0].results[0].value, 1234)
    assert.equal(JSON.parse(JSON.stringify(out[0])).results[0].value, 1234)
    assert.equal(await logix.command({ cmd: 'value', path: 'dint1' }), 1234)

    helper.getNode('w2').receive({ topic: 'real1', payload: 0.5 })
    await waitFor(() => out.length === 2, 'the topic write')
    assert.equal(await logix.command({ cmd: 'value', path: 'real1' }), 0.5)

    helper.getNode('w2').receive({ payload: { dint1: 7, str1: 'node-red', 'No.Such': 1 } })
    await waitFor(() => out.length === 3, 'the object write')
    assert.deepEqual(
      out[2].results.map((t) => t.ok),
      [true, true, false],
    )
    assert.equal(out[2].errors['No.Such'].kind, 'not_found')
    assert.equal(await logix.command({ cmd: 'value', path: 'str1' }), 'node-red')
  })

  it('subscribe: the current value, then each change', async function () {
    await logix.command({ cmd: 'set', path: 'int1', value: 1 })
    await helper.load(ciplinkNodes, [
      plcNode(logix.address),
      { id: 's', type: 'ciplink subscribe', plc: 'plc', tags: 'int1', interval: 20, deadband: '', wires: [['out']] },
      { id: 'out', type: 'helper' },
    ])
    const out = collect('out')
    await waitFor(() => out.length === 1, 'the first value')
    assert.deepEqual([out[0].topic, out[0].payload, out[0].result.type], ['int1', 1, 'INT'])
    await logix.command({ cmd: 'set', path: 'int1', value: 2 })
    await waitFor(() => out.some((m) => m.payload === 2), 'the change')
    assert.ok(out.every((m) => m.topic === 'int1'))

    // a lost link: the tag with its error, then the value again after the reconnect
    out.length = 0
    await logix.command({ cmd: 'fault', fault: { refuse_connections: true } })
    await logix.command({ cmd: 'fault', fault: { close_connections: true } })
    await waitFor(() => out.length > 0, 'the error')
    assert.equal(out[0].payload, null)
    assert.equal(out[0].result.error.kind, 'comm')
    await logix.command({ cmd: 'clear_faults' })
    await waitFor(() => out.at(-1).payload === 2, 'the value again')
  })

  it('subscribe: a rate that is not a usable number falls back to the default', async function () {
    await helper.load(ciplinkNodes, [
      plcNode(logix.address),
      { id: 's', type: 'ciplink subscribe', plc: 'plc', tags: 'dint1', interval: '1e400', wires: [['out']] },
      { id: 's2', type: 'ciplink subscribe', plc: 'plc', tags: 'real1', interval: '0.0000001', wires: [['out']] },
      { id: 'out', type: 'helper' },
    ])
    const out = collect('out')
    await waitFor(() => out.length === 2, 'both first values')
    assert.deepEqual(out.map((m) => m.topic).sort(), ['dint1', 'real1'])
  })

  it('subscribe: a subscribe that fails later is reported on the node, not thrown', async function () {
    const { EventEmitter } = await import('node:events')
    const { LogixDriver } = require('@ciplink/node')
    const original = LogixDriver.prototype.subscribe
    // stands in for a subscribe the PLC refuses after the call returned (an OPC UA server out of subscriptions)
    let sub = null
    LogixDriver.prototype.subscribe = function () {
      sub = new EventEmitter()
      sub.close = () => {}
      return sub
    }
    try {
      await helper.load(ciplinkNodes, [
        plcNode(logix.address),
        { id: 's', type: 'ciplink subscribe', plc: 'plc', tags: 'dint1', interval: 20, wires: [['out']] },
        { id: 'out', type: 'helper' },
      ])
      const errors = []
      helper.getNode('s').on('call:error', (call) => errors.push(call.args[0]))
      const seen = statuses('s')
      await waitFor(() => sub, 'the subscribe')
      sub.emit('error', new Error('refused')) // throws if nothing listens
      await waitFor(() => errors.length === 1 && seen.includes('subscribe failed'), 'the error and status')
      assert.equal(errors[0], 'ciplink: subscribe failed: refused')
    } finally {
      LogixDriver.prototype.subscribe = original
    }
  })

  it('status: connected, then disconnected and reconnecting while the link is down, then connected', async function () {
    await helper.load(ciplinkNodes, [
      plcNode(logix.address),
      { id: 'r', type: 'ciplink read', plc: 'plc', tags: 'dint1', wires: [['out']] },
      { id: 'out', type: 'helper' },
    ])
    const seen = statuses('r')
    await connected()
    await waitFor(() => seen.includes('connected'), 'the green status')

    await logix.command({ cmd: 'fault', fault: { refuse_connections: true } })
    await logix.command({ cmd: 'fault', fault: { close_connections: true } })
    const errors = []
    helper.getNode('r').on('call:error', (call) => errors.push(call.args[0]))
    helper.getNode('r').receive({})
    await waitFor(() => seen.includes('disconnected') && seen.includes('reconnecting'), 'the red and yellow status')
    await waitFor(() => errors.length === 1, 'the failed read reported')

    seen.length = 0
    await logix.command({ cmd: 'clear_faults' })
    await waitFor(() => seen.includes('connected'), 'the green status again')
    assert.equal(helper.getNode('plc').state, 'connected')
  })

  it('a redeploy closes the connection and opens a new one', async function () {
    const flow = [plcNode(logix.address), { id: 'r', type: 'ciplink read', plc: 'plc', tags: 'dint1', wires: [] }]
    await helper.load(ciplinkNodes, flow)
    await connected()
    const first = helper.getNode('plc').driver
    assert.equal(first.connectionState, 'connected')

    await helper._redNodes.setFlows(flow, {}, 'full')
    await waitFor(() => helper.getNode('plc')?.driver && helper.getNode('plc').driver !== first, 'the new config node')
    assert.equal(first.connectionState, 'closed')
    await connected()
    const second = helper.getNode('plc').driver
    assert.equal(second.connectionState, 'connected')

    // stopping the flows (Node-RED shutting down) closes it too
    await helper.unload()
    assert.equal(second.connectionState, 'closed')
    await helper.load(ciplinkNodes, [])
  })
})

describe('every driver', function () {
  const sims = {}

  before(async function () {
    sims.slc = await startSim('example_slc.json')
    sims.modbus = await startSim('example_modbus.json', { framing: 'mbap' })
    sims.s7 = await startSim('example_s7.json')
    sims.s7plus = await startSim('example_s7plus.json', { banner: 2 })
    sims.opcua = await startSim('example_opcua.json', { banner: 3 })
  })
  after(function () {
    for (const sim of Object.values(sims)) sim.stop()
  })
  afterEach(() => helper.unload())

  const ns = () => Number(/namespace (\d+)/.exec(sims.opcua.header[2])[1])
  const cases = {
    slc: () => ({ address: sims.slc.address, tag: 'N7:0' }),
    // a bare host:port gets tcp://
    modbus: () => ({ address: sims.modbus.address, tag: 'hr100' }),
    s7: () => ({ address: sims.s7.address, tag: 'MW20' }),
    s7plus: () => ({ address: sims.s7plus.address, tag: 'Line1.Count' }),
    opcua: () => ({ address: /endpoint (\S+)/.exec(sims.opcua.header[1])[1], tag: `ns=${ns()};s=Line1.Count` }),
  }

  for (const [driver, make] of Object.entries(cases)) {
    it(`${driver}: writes and reads back`, async function () {
      const { address, tag } = make()
      await helper.load(ciplinkNodes, [
        plcNode(address, {}, driver),
        { id: 'w', type: 'ciplink write', plc: 'plc', tag, wires: [['r']] },
        { id: 'r', type: 'ciplink read', plc: 'plc', tags: tag, wires: [['out']] },
        { id: 'out', type: 'helper' },
      ])
      const out = collect('out')
      await connected()
      helper.getNode('w').receive({ payload: 42 })
      await waitFor(() => out.length === 1, 'the value read back')
      assert.equal(out[0].errors, undefined, JSON.stringify(out[0].errors))
      assert.equal(out[0].payload, 42)
    })
  }

  it('a bad driver option is reported, not thrown', async function () {
    await helper.load(ciplinkNodes, [
      { id: 'plc', type: 'ciplink-plc', driver: 's7', address: sims.s7.address, options: '{"slot": 40}' },
      { id: 'r', type: 'ciplink read', plc: 'plc', tags: 'MW20', wires: [] },
    ])
    assert.equal(helper.getNode('plc').state, 'error')
    assert.equal(helper.getNode('plc').driver, null)
  })

  it('a misspelt option is an error on the node, not ignored', async function () {
    await helper.load(ciplinkNodes, [
      {
        id: 'plc',
        type: 'ciplink-plc',
        driver: 's7plus',
        address: sims.s7plus.address,
        options: '{"tlsFingerprnt": "ab:cd"}',
      },
      { id: 'r', type: 'ciplink read', plc: 'plc', tags: 'Line1.Count', wires: [] },
    ])
    assert.equal(helper.getNode('plc').state, 'error')
    assert.equal(helper.getNode('plc').driver, null)
    const logged = helper.log().args.map(([m]) => String(m.msg))
    assert.ok(
      logged.some((m) => m.includes('unknown option tlsFingerprnt')),
      logged.join('\n'),
    )
  })

  it('a username is only an OPC UA option', async function () {
    await helper.load(
      ciplinkNodes,
      [
        plcNode(sims.s7.address, {}, 's7'),
        { id: 'r', type: 'ciplink read', plc: 'plc', tags: 'MW20', wires: [] },
      ],
      { plc: { username: 'left over', password: 'x' } },
    )
    await connected()
  })
})
