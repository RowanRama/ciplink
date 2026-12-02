// The Subscription wrapper on a mock native driver: a refused subscription with only a `changes` listener, the async
// iterator's rejection, coalescing while the loop is busy, and return() settling a pending step.
import assert from 'node:assert/strict'
import { createRequire } from 'node:module'
import { test } from 'node:test'

const require = createRequire(import.meta.url)
const { CiplinkError, Subscription } = require('../dist/index.js')

/** A native driver whose subscription the test drives: `push(batch | message | null)`. */
function mockDriver() {
  const m = { closed: 0 }
  m.driver = {
    subscribe(_tags, _interval, _deadband, callback) {
      m.push = callback
      return { close: () => m.closed++ }
    },
  }
  return m
}

const batch = (tag, value, dropped = 0) => ({
  time: 1_700_000_000_000 + value,
  results: [{ ok: true, tag, value, type: 'DINT', error: null }],
  dropped,
})
const REFUSED = 'ciplink:comm:refused: OPC UA: BadTooManySubscriptions'

test('a refusal with only a changes listener ends the subscription without throwing', () => {
  const m = mockDriver()
  const sub = new Subscription(m.driver, ['A'], {})
  sub.on('changes', () => {})
  let ended
  sub.on('end', (e) => (ended = e))
  m.push(REFUSED) // EventEmitter would throw an unheard `error`
  m.push(null)
  assert.ok(sub.closed)
  assert.ok(sub.error instanceof CiplinkError)
  assert.equal(sub.error.kind, 'comm')
  assert.equal(ended, sub.error)
})

test('an error listener still gets the refusal', () => {
  const m = mockDriver()
  const sub = new Subscription(m.driver, ['A'], {})
  const errors = []
  sub.on('error', (e) => errors.push(e))
  m.push(REFUSED)
  m.push(null)
  assert.equal(errors.length, 1)
  assert.equal(errors[0].commKind, 'refused')
})

test('the iterator rejects a refused subscription, then is done', async () => {
  const m = mockDriver()
  const it = new Subscription(m.driver, ['A'], {})[Symbol.asyncIterator]()
  const step = it.next()
  m.push(REFUSED)
  m.push(null)
  await assert.rejects(step, (e) => e instanceof CiplinkError && e.commKind === 'refused')
  assert.deepEqual(await it.next(), { value: undefined, done: true })
})

test('a busy loop gets the latest value per tag and the count of the ones replaced', async () => {
  const m = mockDriver()
  const it = new Subscription(m.driver, ['A', 'B'], {})[Symbol.asyncIterator]()
  for (let i = 1; i <= 1024; i++) m.push(batch('A', i))
  m.push(batch('B', 5, 2)) // the native side dropped 2 itself
  const { value } = await it.next()
  assert.deepEqual(
    value.results.map((r) => [r.tag, r.value]),
    [
      ['A', 1024],
      ['B', 5],
    ],
  )
  assert.equal(value.dropped, 1023 + 2)
  assert.equal(value.time.getTime(), 1_700_000_000_005)
  // nothing left over: the next step waits for the next batch
  const next = it.next()
  m.push(batch('A', 2000))
  assert.deepEqual((await next).value.results.map((r) => r.value), [2000])
  await it.return()
})

test('return() settles a pending step and closes the subscription', async () => {
  const m = mockDriver()
  const it = new Subscription(m.driver, ['A'], {})[Symbol.asyncIterator]()
  const pending = [it.next(), it.next()]
  assert.deepEqual(await it.return(), { value: undefined, done: true })
  assert.deepEqual(await Promise.all(pending), [
    { value: undefined, done: true },
    { value: undefined, done: true },
  ])
  assert.equal(m.closed, 1)
  m.push(batch('A', 1)) // a batch already on its way is ignored
  assert.deepEqual(await it.next(), { value: undefined, done: true })
})

test('the end of the subscription settles every pending step', async () => {
  const m = mockDriver()
  const it = new Subscription(m.driver, ['A'], {})[Symbol.asyncIterator]()
  const pending = [it.next(), it.next()]
  m.push(batch('A', 1))
  m.push(null)
  const [first, second] = await Promise.all(pending)
  assert.deepEqual(first.value.results.map((r) => r.value), [1])
  assert.deepEqual(second, { value: undefined, done: true })
})
