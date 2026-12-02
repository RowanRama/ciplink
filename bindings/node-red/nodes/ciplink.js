// The ciplink nodes: the config node "ciplink-plc" (one shared driver per PLC, closed on redeploy) and the
// "ciplink read", "ciplink write" and "ciplink subscribe" nodes that use it. See docs/node-red.md.
const ciplink = require('ciplink')

// how long the config node waits before trying a failed open again; a lost link reconnects in the driver itself
const RETRY_MS = 5000

const DRIVERS = {
  logix: (address, options) => new ciplink.LogixDriver(address, options),
  slc: (address, options) => new ciplink.SlcDriver(address, options),
  modbus: (address, options) => new ciplink.ModbusDriver(address.includes('://') ? address : `tcp://${address}`, options),
  s7plus: (address, options) => new ciplink.S7PlusDriver(address, options),
  s7: (address, options) => new ciplink.S7Driver(address, options),
  opcua: (address, options) =>
    new ciplink.OpcUaDriver(address.includes('://') ? address : `opc.tcp://${address}`, options),
}

const STATUS = {
  connecting: { fill: 'yellow', shape: 'ring', text: 'connecting' },
  connected: { fill: 'green', shape: 'dot', text: 'connected' },
  reconnecting: { fill: 'yellow', shape: 'ring', text: 'reconnecting' },
  disconnected: { fill: 'red', shape: 'ring', text: 'disconnected' },
  error: { fill: 'red', shape: 'dot', text: 'error' },
}

/** Tag names from a string (one per line, or comma separated) or an array. */
function tagList(value) {
  if (Array.isArray(value)) return value.map(String)
  return String(value ?? '')
    .split(/[\n,]/)
    .map((t) => t.trim())
    .filter((t) => t)
}

/** A tag's error as plain data, or null. */
function errorOf(tag) {
  return tag.error ? { message: tag.error.message, kind: tag.error.kind } : null
}

/** Per-tag errors of `results` by tag name, or undefined when every tag succeeded. */
function errorsOf(results) {
  const failed = results.filter((t) => t.error)
  return failed.length ? Object.fromEntries(failed.map((t) => [t.tag, errorOf(t)])) : undefined
}

module.exports = function (RED) {
  function PlcNode(config) {
    RED.nodes.createNode(this, config)
    const node = this
    node.users = new Set()
    node.state = 'connecting'
    node.driver = null
    node.opened = false
    let closing = false
    let opening = Promise.resolve()
    let timer = null
    const opened = [] // callbacks waiting for the first successful open

    node.setState = (state) => {
      node.state = state
      for (const user of node.users) user.status(STATUS[state])
    }

    /** Calls `fn` with the driver once it has opened (now, if it has). */
    node.whenOpen = (fn) => (node.opened ? fn(node.driver) : opened.push(fn))

    try {
      const options = config.options ? JSON.parse(config.options) : {}
      if (node.credentials?.username) {
        options.username = node.credentials.username
        options.password = node.credentials.password ?? ''
      }
      const make = DRIVERS[config.driver]
      if (!make) throw new Error(`unknown driver "${config.driver}"`)
      node.driver = make(String(config.address ?? '').trim(), options)
    } catch (e) {
      node.error(`ciplink: ${e.message}`)
      node.state = 'error'
    }

    if (node.driver) {
      node.driver.on('connection', (e) => {
        if (closing) return
        node.setState(e.event)
        if (e.event === 'disconnected') node.warn(`ciplink: connection lost: ${e.error}`)
      })
      const open = () => {
        timer = null
        opening = node.driver.open().then(
          () => {
            if (closing) return
            node.opened = true
            node.setState('connected')
            for (const fn of opened.splice(0)) fn(node.driver)
          },
          (e) => {
            if (closing) return
            node.setState('disconnected')
            node.warn(`ciplink: cannot open ${config.address}: ${e.message}`)
            timer = setTimeout(open, RETRY_MS)
          },
        )
      }
      open()
    }

    node.on('close', (removed, done) => {
      closing = true
      clearTimeout(timer)
      opening
        .then(() => node.driver?.close())
        .catch(() => {})
        .finally(done)
    })
  }
  RED.nodes.registerType('ciplink-plc', PlcNode, {
    credentials: { username: { type: 'text' }, password: { type: 'password' } },
  })

  /** Links a read, write or subscribe node to its config node: the status follows the connection. */
  function usePlc(node, config) {
    const plc = RED.nodes.getNode(config.plc)
    if (!plc) {
      node.status({ fill: 'red', shape: 'dot', text: 'no PLC' })
      return null
    }
    plc.users.add(node)
    node.status(STATUS[plc.state])
    node.on('close', () => plc.users.delete(node))
    return plc
  }

  function ReadNode(config) {
    RED.nodes.createNode(this, config)
    const node = this
    const plc = usePlc(node, config)
    const configured = tagList(config.tags)
    node.on('input', (msg, send, done) => {
      if (!plc?.driver) return done(new Error('no PLC configured'))
      const fromMsg = typeof msg.payload === 'string' || Array.isArray(msg.payload)
      const tags = fromMsg ? tagList(msg.payload) : configured
      if (tags.length === 0) return done(new Error('no tags: set them in the node or send them in msg.payload'))
      // one tag named on its own gives its value; a list gives {tag: value}
      const single = tags.length === 1 && !Array.isArray(msg.payload)
      plc.driver.read(tags).then(
        (results) => {
          msg.payload = single ? results[0].value : Object.fromEntries(results.map((t) => [t.tag, t.value]))
          msg.results = results
          msg.errors = errorsOf(results)
          send(msg)
          done()
        },
        (e) => done(e),
      )
    })
  }
  RED.nodes.registerType('ciplink read', ReadNode)

  function WriteNode(config) {
    RED.nodes.createNode(this, config)
    const node = this
    const plc = usePlc(node, config)
    const configured = String(config.tag ?? '').trim()
    node.on('input', (msg, send, done) => {
      if (!plc?.driver) return done(new Error('no PLC configured'))
      const tag = configured || (typeof msg.topic === 'string' ? msg.topic.trim() : '')
      let items
      if (tag) {
        items = [[tag, msg.payload]]
      } else if (msg.payload && typeof msg.payload === 'object' && !Array.isArray(msg.payload)) {
        items = Object.entries(msg.payload)
      } else {
        return done(new Error('no tag: set it in the node, in msg.topic, or send {tag: value} in msg.payload'))
      }
      plc.driver.write(items).then(
        (results) => {
          msg.results = results
          msg.errors = errorsOf(results)
          send(msg)
          done()
        },
        (e) => done(e),
      )
    })
  }
  RED.nodes.registerType('ciplink write', WriteNode)

  function SubscribeNode(config) {
    RED.nodes.createNode(this, config)
    const node = this
    const plc = usePlc(node, config)
    const tags = tagList(config.tags)
    const interval = Number(config.interval) > 0 ? Number(config.interval) : 1000
    const deadband = config.deadband === '' || config.deadband == null ? null : Number(config.deadband)
    let sub = null
    let closed = false
    if (plc?.driver && tags.length) {
      plc.whenOpen((driver) => {
        if (closed) return
        sub = driver.subscribe(tags, { interval, deadband })
        sub.on('changes', (c) => {
          for (const t of c.results) {
            node.send({ topic: t.tag, payload: t.value, result: t })
          }
        })
      })
    } else if (plc) {
      node.warn('ciplink: no tags to subscribe to')
    }
    node.on('close', () => {
      closed = true
      sub?.close()
    })
  }
  RED.nodes.registerType('ciplink subscribe', SubscribeNode)
}
