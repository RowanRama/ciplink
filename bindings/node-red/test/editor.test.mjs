// The package loads in a real, headless Node-RED: the runtime registers the four node types, and the editor serves
// their edit dialogs and help.
import assert from 'node:assert/strict'
import { spawn } from 'node:child_process'
import { mkdtempSync, rmSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { createInterface } from 'node:readline'
import { fileURLToPath } from 'node:url'
import vm from 'node:vm'

const here = fileURLToPath(new URL('.', import.meta.url))
const TYPES = ['ciplink-plc', 'ciplink read', 'ciplink write', 'ciplink subscribe']

describe('the Node-RED editor', function () {
  let child
  let userDir
  let base

  before(async function () {
    userDir = mkdtempSync(join(tmpdir(), 'ciplink-node-red-'))
    child = spawn(process.execPath, [join(here, 'editor-server.js'), userDir], { stdio: ['ignore', 'pipe', 'inherit'] })
    const lines = createInterface({ input: child.stdout })
    const port = await new Promise((resolve, reject) => {
      lines.on('line', (line) => {
        const m = /^listening on (\d+)/.exec(line)
        if (m) resolve(m[1])
      })
      child.on('exit', (code) => reject(new Error(`Node-RED exited with ${code}`)))
    })
    base = `http://127.0.0.1:${port}`
  })

  after(async function () {
    if (child.exitCode === null) {
      await new Promise((resolve) => {
        child.once('exit', resolve)
        child.kill()
      })
    }
    rmSync(userDir, { recursive: true, force: true })
  })

  it('registers the node types from the package', async function () {
    const sets = await (await fetch(`${base}/nodes`, { headers: { Accept: 'application/json' } })).json()
    const ours = sets.filter((s) => s.module === 'node-red-contrib-ciplink')
    assert.equal(ours.length, 1, JSON.stringify(sets.map((s) => s.module)))
    assert.equal(ours[0].err, undefined)
    assert.equal(ours[0].enabled, true)
    assert.deepEqual([...ours[0].types].sort(), [...TYPES].sort())
  })

  it('serves the edit dialogs and help of every node', async function () {
    const html = await (await fetch(`${base}/nodes`, { headers: { Accept: 'text/html' } })).text()
    for (const type of TYPES) {
      assert.ok(html.includes(`data-template-name="${type}"`), `no edit dialog for ${type}`)
      assert.ok(html.includes(`data-help-name="${type}"`), `no help for ${type}`)
    }

    // the editor script runs and registers every type: run it against a stand-in RED that records the calls
    const scripts = [...html.matchAll(/<script type="text\/javascript">([\s\S]*?)<\/script>/g)]
      .map((m) => m[1])
      .filter((js) => js.includes("registerType('ciplink-plc'"))
    assert.equal(scripts.length, 1)
    const registered = {}
    const RED = {
      nodes: { registerType: (type, def) => (registered[type] = def) },
      validators: { number: () => () => true },
    }
    vm.runInNewContext(scripts[0], { RED, $: () => ({}) })
    assert.deepEqual(Object.keys(registered).sort(), [...TYPES].sort())
    assert.equal(registered['ciplink-plc'].category, 'config')
    for (const type of TYPES.slice(1)) assert.ok(registered[type].defaults.plc, `${type} has no PLC property`)
  })
})
