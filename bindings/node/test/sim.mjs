// Runs ciplink-sim for a test file, as the C# tests do: `cargo build -p ciplink-sim` once (or the executable that
// CIPLINK_SIM names, built before the tests, as CI does), then the simulator with a config from tools/sim on a free
// port. `sim.command({...})` sends one command on its standard input (see
// crates/ciplink-sim/src/main.rs) and returns its "ok" result.
import { execFileSync, spawn } from 'node:child_process'
import { join } from 'node:path'
import { createInterface } from 'node:readline'
import { fileURLToPath } from 'node:url'

export const repo = join(fileURLToPath(import.meta.url), '..', '..', '..', '..')

let built = false

function exe() {
  if (process.env.CIPLINK_SIM) return process.env.CIPLINK_SIM
  if (!built) {
    execFileSync('cargo', ['build', '-p', 'ciplink-sim'], { cwd: repo, stdio: 'inherit' })
    built = true
  }
  return join(repo, 'target', 'debug', process.platform === 'win32' ? 'ciplink-sim.exe' : 'ciplink-sim')
}

/** Starts the simulator of tools/sim/`config`; `banner` is how many lines it prints once listening. */
export async function startSim(config, { framing, banner = 1 } = {}) {
  const args = ['--config', join(repo, 'tools', 'sim', config), '--port', '0']
  if (framing) args.push('--framing', framing)
  const child = spawn(exe(), args, { stdio: ['pipe', 'pipe', 'inherit'] })
  const lines = createInterface({ input: child.stdout })
  const queued = []
  const waiting = []
  lines.on('line', (line) => (waiting.length ? waiting.shift()(line) : queued.push(line)))
  const nextLine = () =>
    queued.length ? Promise.resolve(queued.shift()) : new Promise((resolve) => waiting.push(resolve))
  const header = []
  for (let i = 0; i < banner; i++) header.push(await nextLine())
  const address = /listening on (\S+)/.exec(header[0])?.[1]
  if (!address) throw new Error(`simulator did not start: ${header[0]}`)
  let commands = Promise.resolve()
  return {
    address,
    header,
    /** One command, answered in order. */
    command(cmd) {
      const answer = commands.then(async () => {
        child.stdin.write(JSON.stringify(cmd) + '\n')
        const reply = JSON.parse(await nextLine())
        if ('error' in reply) throw new Error(`simulator ${JSON.stringify(cmd)}: ${reply.error}`)
        return reply.ok
      })
      commands = answer.catch(() => {})
      return answer
    },
    stop() {
      child.kill()
    },
  }
}

/** Polls `condition` (sync or async) every 10 ms until it is true; fails after `ms`. */
export async function waitFor(condition, what, ms = 10000) {
  const end = Date.now() + ms
  while (!(await condition())) {
    if (Date.now() > end) throw new Error(`timed out waiting for ${what}`)
    await new Promise((resolve) => setTimeout(resolve, 10))
  }
}
