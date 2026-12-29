// Reads, writes and subscribes to a Logix controller; `npm run typecheck` type-checks it against the built package.
// Run it (after `npm run build`) with a controller or `ciplink-sim` at the given path:
//   node --experimental-strip-types examples/example.ts 127.0.0.1:44818
import { CiplinkError, LogixDriver, type Changes, type Tag } from '@ciplink/node'

async function main(path: string): Promise<void> {
  const plc = new LogixDriver(path, { socketTimeout: 2000, reconnectMin: 200 })
  plc.on('connection', (e) => console.log('link', e.event, e.error ?? ''))
  await plc.open()
  try {
    // a read that gives up after a second (and is never sent if it is still queued then)
    const dint: Tag = await plc.read('dint1', { signal: AbortSignal.timeout(1000) })
    console.log(dint.tag, dint.value, dint.type)

    const results: Tag[] = await plc.write({ dint1: 42, lint1: 9_000_000_000n })
    for (const r of results) if (!r.ok) console.log(r.tag, 'failed:', r.error?.message)

    // events: listen for `error` (a server can refuse a subscription after subscribe() returned), or read
    // `sub.error` once it ends
    const sub = plc.subscribe('dint1', { interval: 100 })
    sub.on('changes', (c: Changes) => console.log('dint1 changed', c.results[0]?.value))
    sub.on('error', (e) => console.error('subscription refused:', e.message))
    sub.on('end', (e) => console.log('subscription ended', e ? `(${e.message})` : ''))
    await new Promise((resolve) => setTimeout(resolve, 300))
    sub.close()

    // a loop: a refused subscription makes the loop throw (caught below)
    let batches = 0
    for await (const changes of plc.subscribe(['dint1', 'real1'], { interval: 100 })) {
      const c: Changes = changes
      console.log(c.time.toISOString(), c.results.map((t) => `${t.tag}=${String(t.value)}`).join(' '))
      if (++batches === 3) break
    }
  } catch (e) {
    if (e instanceof CiplinkError) console.error(`${e.kind} (${e.commKind ?? '-'}): ${e.message}`)
    else throw e
  } finally {
    await plc.close()
  }
}

main(process.argv[2] ?? '127.0.0.1').catch((e) => {
  console.error(e)
  process.exitCode = 1
})
